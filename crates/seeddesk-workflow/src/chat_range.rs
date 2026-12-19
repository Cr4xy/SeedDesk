//! What one chat's own committed range is, as against what it merged in.
//!
//! A Mutator chat works on one branch and brings the rest of the project up to
//! it by merging: the canonical base branch, which is what has landed, or the
//! merge manager's integration, which is canonical plus every approved
//! proposal it is carrying. Those commits are somebody else's work, gated
//! where they were written. What this chat did is what its own line adds to
//! them — exactly what its Changes card lists — and everything that judges the
//! chat has to say the same thing about it: the preview it offers, whether
//! that preview crosses the stable boundary, and the merge manager's reading
//! of the proposal.
//!
//! The gate asks a different question of the same line: which Test Jobs are
//! pending between `git merge-base HEAD refs/heads/<base branch>` and the
//! chat's head. `scripts/gate_plan.py` resolves that base, and
//! `make gate-info` shows the answer. Imported work needs no subtraction there:
//! jobs already proven elsewhere reuse those proofs, and unproven inputs remain
//! pending. The Mutator's own workspace tests
//! hold this rule's answer over one repository:
//! `work_this_chat_merged_in_is_not_its_own_change` and
//! `a_side_line_of_this_chats_own_work_stays_in_its_range`.

use anyhow::{bail, Context, Result};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub struct GitAnswer {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
}

/// Abstracts Git reads because Mutator callers run on an event loop with bounded commands while the
/// merge-manager daemon runs classification in its own thread.
pub trait GitReads {
    /// Non-zero exit codes must return Ok(GitAnswer) (e.g. git merge-base exits 1 on unrelated
    /// histories); return Err only if git failed to run.
    fn read(&self, arguments: &[&str]) -> Result<GitAnswer>;
}

/// The ordinary reader: one `git` process per question, with Git's optional
/// locks disabled so a read never contends with a working agent's index.
pub struct RepositoryGit {
    repository: PathBuf,
}

impl RepositoryGit {
    pub fn at(repository: &Path) -> Self {
        Self {
            repository: repository.to_path_buf(),
        }
    }
}

impl GitReads for RepositoryGit {
    fn read(&self, arguments: &[&str]) -> Result<GitAnswer> {
        let output = seeddesk_agent_git::own_repository_git(&self.repository)?
            .arg("--no-optional-locks")
            .args(arguments)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .output()
            .with_context(|| format!("run git {}", arguments.join(" ")))?;
        Ok(GitAnswer {
            code: output.status.code(),
            stdout: output.stdout,
        })
    }
}

/// Exact integration snapshots published by SeedDesk, retained even after the
/// moving integration reference changes or the source branch is deleted.
/// These references account for work; they are never acceptance proofs.
pub const ACCOUNTED_REFERENCE_PREFIX: &str = "refs/seeddesk/chat-range/accounted";
pub const INTEGRATION_REFERENCE: &str = "refs/seeddesk/merge-manager/integration";

pub fn accounted_reference(oid: &str) -> Result<String> {
    anyhow::ensure!(
        oid.len() == 40
            && oid
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "accounted history needs an exact commit"
    );
    Ok(format!("{ACCOUNTED_REFERENCE_PREFIX}/{oid}"))
}

/// Whether one merged side is independently accounted for outside this chat.
/// Fork ownership proves only that work came from outside, never that it was
/// approved. A fork on the chat's own first-parent line above its base stays
/// owned by the chat, including when that side has approval elsewhere —
/// unless that fork has itself landed on canonical. A landed commit is
/// project history every later chat starts from, exactly like the base, so
/// a side parting there is read as one parting at the base: a chat whose own
/// commit landed and which then merges canonical back is not charged with
/// everything canonical gained after it.
/// That second fact is that the side was itself a state of the project: a
/// published integration state, or a commit canonical's branch stands at or
/// has stood at and still contains. Such a state accounts for itself, never
/// for other commits in its history: a merge may have left their files out.
/// An integration that contains the importing merge therefore cannot account
/// for that merge's imports.
/// Unknown or unreadable provenance always keeps the side in the range.
/// Being subtractable names only where to look: [`paths_less_merged_in`]
/// takes away just the paths the side itself changed, so a side the base
/// already contains takes away nothing.
pub fn subtractable_side(
    git: &dyn GitReads,
    base_oid: &str,
    own: &str,
    side: &str,
    canonical_reference: Option<&str>,
) -> bool {
    let known = || -> Result<bool> {
        let forks = parting_points(git, own, side)?;
        if forks.is_empty() {
            return Ok(false);
        }
        let canonical_root = match canonical_reference {
            Some(reference) => {
                let revision = format!("{reference}^{{commit}}");
                match git.read(&["rev-parse", "--verify", "--quiet", &revision]) {
                    Ok(answer) if answer.code == Some(0) => {
                        Some(String::from_utf8(answer.stdout)?.trim().to_owned())
                    }
                    _ => None,
                }
            }
            None => None,
        };
        if canonical_root.as_deref() == Some(side) {
            // Every parting point is an ancestor of `side`, so when `side` is
            // canonical's tip itself, every parting point and `side` have
            // already landed.
            return Ok(true);
        }
        let mut first_parent_line: Option<BTreeSet<String>> = None;
        for fork in &forks {
            if is_ancestor(git, fork, base_oid)? {
                continue;
            }
            // A repeated outside source can fork from work imported earlier,
            // above the base without containing a commit this chat made.
            // No parting point may lie on this chat's own first-parent line
            // above the base, unless canonical already holds that fork.
            let own_line = match &first_parent_line {
                Some(line) => line,
                None => {
                    let range = format!("{base_oid}..{own}");
                    let line = require(
                        git.read(&["log", "--first-parent", "--format=%H", &range, "--"])?,
                        "read the fork's ownership",
                    )?;
                    first_parent_line.insert(
                        String::from_utf8(line)?
                            .lines()
                            .map(ToOwned::to_owned)
                            .collect(),
                    )
                }
            };
            if own_line.contains(fork) {
                let landed = match &canonical_root {
                    Some(root) => is_ancestor(git, fork, root)?,
                    None => false,
                };
                if !landed {
                    return Ok(false);
                }
            }
        }
        let accounted = accounted_reference(side)?;
        let roots = require(
            git.read(&[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                &accounted,
                INTEGRATION_REFERENCE,
                "refs/seeddesk/merge-manager/*/integration",
            ])?,
            "read accounted merge sources",
        )?;
        let roots = String::from_utf8(roots)?;
        if roots.lines().any(|line| {
            let Some((reference, root)) = line.split_once(' ') else {
                return false;
            };
            if root != side {
                return false;
            }
            let Ok(snapshot) = accounted_reference(root) else {
                return false;
            };
            if reference == snapshot || reference == INTEGRATION_REFERENCE {
                return true;
            }
            // Asset repositories already publish an integration scoped to the
            // manager's exact key. Proposal references are not integrations.
            let Some(key) = reference
                .strip_prefix("refs/seeddesk/merge-manager/")
                .and_then(|name| name.strip_suffix("/integration"))
            else {
                return false;
            };
            key.len() == 16
                && key
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && reference == seeddesk_asset_repositories::landing::integration_reference(key)
        }) {
            return Ok(true);
        }
        let Some(canonical_reference) = canonical_reference else {
            return Ok(false);
        };
        let Some(root) = &canonical_root else {
            return Ok(false);
        };
        if !is_ancestor(git, side, root)? {
            return Ok(false);
        }
        canonical_stood_at(git, canonical_reference, side)
    };
    known().unwrap_or(false)
}

/// Whether `canonical_reference`'s branch has stood at `side`, according to
/// Git's own log of that branch.
fn canonical_stood_at(git: &dyn GitReads, canonical_reference: &str, side: &str) -> Result<bool> {
    let name = require(
        git.read(&["rev-parse", "--symbolic-full-name", canonical_reference])?,
        "name the canonical branch",
    )?;
    let name = String::from_utf8(name)?.trim().to_owned();
    if name.is_empty() {
        return Ok(false);
    }
    let states = require(
        git.read(&["log", "-g", "--format=%H", &name, "--"])?,
        "read canonical's recorded states",
    )?;
    Ok(String::from_utf8(states)?.lines().any(|oid| oid == side))
}

/// The independently accounted sides merged above the range's base, oldest
/// first. Nested merges inside unaccounted imports are inspected too, so an
/// unknown imported wrapper cannot hide either its own work or the approved
/// integration it brought in, while merges already subsumed by an accounted
/// side are not walked. A side forked from this chat's own commits always
/// remains this chat's work; a repeated source may fork above the base from
/// earlier imported work. Unreadable history conservatively subtracts nothing.
pub fn merged_in_commits(
    git: &dyn GitReads,
    base_oid: &str,
    head_oid: &str,
    canonical_reference: Option<&str>,
) -> Result<Vec<String>> {
    merged_in_commits_since(git, base_oid, base_oid, head_oid, canonical_reference)
}

/// [`merged_in_commits`], walking merges in `since_oid..head_oid` while still
/// judging fork ownership against `base_oid`.
pub fn merged_in_commits_since(
    git: &dyn GitReads,
    base_oid: &str,
    since_oid: &str,
    head_oid: &str,
    canonical_reference: Option<&str>,
) -> Result<Vec<String>> {
    let mut merged = Vec::new();
    let mut seen_sides = BTreeSet::new();
    let mut visited_merges = BTreeSet::new();
    let mut visited_tips = BTreeSet::new();
    let mut stack = vec![head_oid.to_owned()];
    while let Some(tip) = stack.pop() {
        if !visited_tips.insert(tip.clone()) {
            continue;
        }
        let range = format!("{since_oid}..{tip}");
        let Ok(line) = git
            .read(&[
                "log",
                "--first-parent",
                "--merges",
                "--format=%H %P",
                &range,
                "--",
            ])
            .and_then(|answer| require(answer, "git log merges"))
            .and_then(|bytes| {
                String::from_utf8(bytes).context("git log returned a non-UTF-8 commit line")
            })
        else {
            return Ok(Vec::new());
        };
        let mut to_inspect = Vec::new();
        for record in line.lines() {
            let oids = record.split_whitespace().collect::<Vec<_>>();
            let (Some(merge), Some(own), Some(sides)) = (oids.first(), oids.get(1), oids.get(2..))
            else {
                continue;
            };
            if !visited_merges.insert((*merge).to_owned()) {
                // Every commit beneath this merge on its first-parent line was
                // already walked when this merge was first visited.
                break;
            }
            for side in sides {
                if seen_sides.contains(*side) {
                    continue;
                }
                if subtractable_side(git, base_oid, own, side, canonical_reference) {
                    seen_sides.insert((*side).to_owned());
                    merged.push((*side).to_owned());
                } else {
                    to_inspect.push((*side).to_owned());
                }
            }
        }
        for side in to_inspect.into_iter().rev() {
            stack.push(side);
        }
    }
    merged.reverse();
    Ok(merged)
}

#[derive(Clone, Copy)]
pub enum OwnTree<'a> {
    Commit(&'a str),
    Worktree,
}

/// Removes paths matching a merged-in side where the side differs from every `merge-base --all`
/// parting point with base (restoring older pre-parting files stays chat-owned; unrelated histories
/// bring nothing). Compares each side separately so disjoint canonical and integration imports need
/// no tree merge.
pub fn paths_less_merged_in(
    git: &dyn GitReads,
    base_oid: &str,
    own: OwnTree<'_>,
    changed_paths: Vec<String>,
    merged_in: &[String],
) -> Result<Vec<String>> {
    let mut remaining = changed_paths;
    for side in merged_in {
        if remaining.is_empty() {
            break;
        }
        let differs = match own {
            OwnTree::Commit(head) => changed_between(git, side, Some(head))?,
            OwnTree::Worktree => changed_between(git, side, None)?,
        };
        let forks = parting_points(git, side, base_oid)?;
        if forks.is_empty() {
            continue;
        }
        let mut brought: Option<BTreeSet<String>> = None;
        for fork in &forks {
            let changed = changed_between(git, fork, Some(side))?;
            brought = Some(match brought {
                None => changed,
                Some(earlier) => earlier.intersection(&changed).cloned().collect(),
            });
        }
        let brought = brought.unwrap_or_default();
        remaining.retain(|path| differs.contains(path) || !brought.contains(path));
    }
    Ok(remaining)
}

fn parting_points(git: &dyn GitReads, side: &str, base: &str) -> Result<Vec<String>> {
    let answer = git.read(&["merge-base", "--all", side, base])?;
    match answer.code {
        Some(0) => Ok(String::from_utf8(answer.stdout)
            .context("git merge-base returned a non-UTF-8 commit")?
            .lines()
            .map(str::trim)
            .filter(|oid| !oid.is_empty())
            .map(ToOwned::to_owned)
            .collect()),
        Some(1) => Ok(Vec::new()),
        _ => bail!("git merge-base --all failed with {:?}", answer.code),
    }
}

fn changed_between(git: &dyn GitReads, from: &str, to: Option<&str>) -> Result<BTreeSet<String>> {
    let mut arguments = vec!["diff", "--no-renames", "--name-only", "-z", from];
    arguments.extend(to);
    arguments.push("--");
    let output = require(git.read(&arguments)?, "compare a merged-in side")?;
    output
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            std::str::from_utf8(path)
                .context("a merged-in side changed a non-UTF-8 path")
                .map(ToOwned::to_owned)
        })
        .collect()
}

fn is_ancestor(git: &dyn GitReads, ancestor: &str, descendant: &str) -> Result<bool> {
    if ancestor == descendant {
        return Ok(true);
    }
    let answer = git.read(&["merge-base", "--is-ancestor", ancestor, descendant])?;
    match answer.code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("git merge-base --is-ancestor failed with {:?}", answer.code),
    }
}

fn require(answer: GitAnswer, description: &str) -> Result<Vec<u8>> {
    if answer.code != Some(0) {
        bail!("{description} failed with {:?}", answer.code);
    }
    Ok(answer.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run(repository: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(arguments)
            .env("GIT_AUTHOR_NAME", "SeedDesk Test")
            .env("GIT_AUTHOR_EMAIL", "seeddesk-test@example.invalid")
            .env("GIT_COMMITTER_NAME", "SeedDesk Test")
            .env("GIT_COMMITTER_EMAIL", "seeddesk-test@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn commit(repository: &Path, name: &str, body: &str) -> String {
        seeddesk_atomic_file::write(repository.join(name), body).unwrap();
        run(repository, &["add", "--all"]);
        run(repository, &["commit", "--quiet", "-m", name]);
        run(repository, &["rev-parse", "HEAD"])
    }

    fn chat_repository() -> (tempfile::TempDir, PathBuf, String) {
        let temporary = tempfile::tempdir().unwrap();
        let repository = temporary.path().to_path_buf();
        run(&repository, &["init", "--quiet", "-b", "main", "."]);
        commit(&repository, "base", "base\n");
        let base = run(&repository, &["rev-parse", "HEAD"]);
        run(&repository, &["switch", "--quiet", "-c", "chat"]);
        commit(&repository, "chat", "the chat's own work\n");
        (temporary, repository, base)
    }

    fn merged_in(repository: &Path, base: &str) -> Vec<String> {
        let head = run(repository, &["rev-parse", "HEAD"]);
        merged_in_commits(
            &RepositoryGit::at(repository),
            base,
            &head,
            Some("refs/heads/main"),
        )
        .unwrap()
    }

    #[test]
    fn a_line_of_the_chats_own_commits_merged_nothing_in() {
        let (_temporary, repository, base) = chat_repository();
        assert!(merged_in(&repository, &base).is_empty());
    }

    #[test]
    fn an_unlanded_side_that_parted_at_the_base_stays_in_the_range() {
        let (_temporary, repository, base) = chat_repository();
        run(
            &repository,
            &["switch", "--quiet", "-c", "elsewhere", &base],
        );
        let elsewhere = commit(&repository, "elsewhere", "somebody else\n");
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge", "elsewhere"],
        );
        assert!(merged_in(&repository, &base).is_empty());
        run(&repository, &["branch", "-D", "elsewhere"]);
        assert!(merged_in(&repository, &base).is_empty());
        run(
            &repository,
            &[
                "update-ref",
                &accounted_reference(&elsewhere).unwrap(),
                &elsewhere,
            ],
        );
        assert_eq!(merged_in(&repository, &base), vec![elsewhere]);
    }

    #[test]
    fn a_side_that_parted_from_the_chats_own_work_is_the_chats_own() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "-c", "own-side"]);
        let own_side = commit(&repository, "own-side", "more of this chat\n");
        run(
            &repository,
            &[
                "update-ref",
                &accounted_reference(&own_side).unwrap(),
                &own_side,
            ],
        );
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge", "own-side"],
        );
        assert!(merged_in(&repository, &base).is_empty());
    }

    #[test]
    fn canonical_merged_back_over_a_landed_commit_is_not_the_chats_own() {
        let (_temporary, repository, base) = chat_repository();
        let (_landed, canonical) = land_the_chat_and_move_on(&repository);
        run(&repository, &["switch", "--quiet", "chat"]);
        commit(&repository, "more", "the chat's unlanded work\n");
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "catch up", "main"],
        );
        assert_eq!(merged_in(&repository, &base), vec![canonical.clone()]);
        let head = run(&repository, &["rev-parse", "HEAD"]);
        assert_eq!(
            own_paths(
                &repository,
                &base,
                OwnTree::Commit(&head),
                &["chat", "before", "since", "more"]
            ),
            vec!["more".to_owned()]
        );

        // A side of the chat's own work parting above the landed commit stays
        // in its range, published or not.
        run(&repository, &["switch", "--quiet", "-c", "own-side"]);
        let own_side = commit(&repository, "own-side", "more of this chat\n");
        run(
            &repository,
            &[
                "update-ref",
                &accounted_reference(&own_side).unwrap(),
                &own_side,
            ],
        );
        run(&repository, &["switch", "--quiet", "chat"]);
        commit(&repository, "last", "the chat's last commit\n");
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge", "own-side"],
        );
        assert_eq!(merged_in(&repository, &base), vec![canonical]);
    }

    /// Lands `chat` onto `main` plus one commit; canonical's landing merge stays in later chat
    /// ranges from origin and names the landed commit as its side.
    fn land_the_chat_and_move_on(repository: &Path) -> (String, String) {
        let landed = run(repository, &["rev-parse", "chat"]);
        run(repository, &["switch", "--quiet", "main"]);
        commit(repository, "before", "landed before the chat's work\n");
        run(
            repository,
            &["merge", "--quiet", "--no-ff", "-m", "land the chat", "chat"],
        );
        (landed, commit(repository, "since", "landed since\n"))
    }

    #[test]
    fn integration_merged_over_a_landed_commit_is_subtracted_only_when_published() {
        let (_temporary, repository, base) = chat_repository();
        let (_landed, _) = land_the_chat_and_move_on(&repository);
        run(
            &repository,
            &["switch", "--quiet", "-c", "integration", "main"],
        );
        let integration = commit(&repository, "approved", "approved elsewhere\n");
        run(&repository, &["switch", "--quiet", "chat"]);
        commit(&repository, "more", "the chat's unlanded work\n");
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge", "integration"],
        );
        assert!(merged_in(&repository, &base).is_empty());
        run(
            &repository,
            &[
                "update-ref",
                &accounted_reference(&integration).unwrap(),
                &integration,
            ],
        );
        assert_eq!(merged_in(&repository, &base), vec![integration]);
        let head = run(&repository, &["rev-parse", "HEAD"]);
        assert_eq!(
            own_paths(
                &repository,
                &base,
                OwnTree::Commit(&head),
                &["chat", "before", "since", "approved", "more"]
            ),
            vec!["more".to_owned()]
        );
    }

    #[test]
    fn canonical_merged_back_over_a_fast_forwarded_commit_is_not_the_chats_own() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "main"]);
        run(&repository, &["merge", "--quiet", "--ff-only", "chat"]);
        let canonical = commit(&repository, "since", "landed since\n");
        run(&repository, &["switch", "--quiet", "chat"]);
        commit(&repository, "more", "the chat's unlanded work\n");
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "catch up", "main"],
        );
        assert_eq!(merged_in(&repository, &base), vec![canonical]);
        // Without canonical to say the fork landed, it stays the chat's.
        let head = run(&repository, &["rev-parse", "HEAD"]);
        assert!(
            merged_in_commits(&RepositoryGit::at(&repository), &base, &head, None)
                .unwrap()
                .is_empty()
        );
    }

    /// Both of a chat's sources at once: the manager's integration, and newer
    /// canonical work merged in after it. Neither contains the other, and
    /// both are work this chat took in.
    #[test]
    fn every_side_the_chat_took_in_is_named_once_in_order() {
        let (_temporary, repository, base) = chat_repository();
        run(
            &repository,
            &["switch", "--quiet", "-c", "integration", &base],
        );
        let integration = commit(&repository, "integration", "approved elsewhere\n");
        run(
            &repository,
            &[
                "update-ref",
                &accounted_reference(&integration).unwrap(),
                &integration,
            ],
        );
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge", "integration"],
        );
        run(&repository, &["switch", "--quiet", "main"]);
        let canonical = commit(&repository, "landed", "landed since\n");
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge", "main"],
        );
        assert_eq!(merged_in(&repository, &base), vec![integration, canonical]);
    }
    fn own_paths(repository: &Path, base: &str, own: OwnTree<'_>, paths: &[&str]) -> Vec<String> {
        let head = run(repository, &["rev-parse", "HEAD"]);
        let git = RepositoryGit::at(repository);
        let merged = merged_in_commits(&git, base, &head, Some("refs/heads/main")).unwrap();
        paths_less_merged_in(
            &git,
            base,
            own,
            paths.iter().map(|path| (*path).to_owned()).collect(),
            &merged,
        )
        .unwrap()
    }

    #[test]
    fn a_path_is_subtracted_only_where_the_side_changed_it_itself() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "main"]);
        commit(&repository, "landed", "landed since\n");
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "catch up", "main"],
        );
        let head = run(&repository, &["rev-parse", "HEAD"]);
        assert_eq!(
            own_paths(
                &repository,
                &base,
                OwnTree::Commit(&head),
                &["chat", "landed"]
            ),
            vec!["chat".to_owned()]
        );
        seeddesk_atomic_file::write(repository.join("landed"), "changed here\n").unwrap();
        assert_eq!(
            own_paths(&repository, &base, OwnTree::Worktree, &["chat", "landed"]),
            vec!["chat".to_owned(), "landed".to_owned()]
        );
    }

    #[test]
    fn an_older_file_restored_through_a_merge_is_the_chats_own_change() {
        let temporary = tempfile::tempdir().unwrap();
        let repository = temporary.path().to_path_buf();
        run(&repository, &["init", "--quiet", "-b", "main", "."]);
        let older = commit(&repository, "Makefile", "older\n");
        commit(&repository, "Makefile", "current\n");
        let base = run(&repository, &["rev-parse", "HEAD"]);
        run(&repository, &["switch", "--quiet", "-c", "chat"]);
        seeddesk_atomic_file::write(repository.join("Makefile"), "older\n").unwrap();
        run(&repository, &["add", "--all"]);
        let tree = run(&repository, &["write-tree"]);
        let merge = run(
            &repository,
            &[
                "commit-tree",
                &tree,
                "-p",
                &base,
                "-p",
                &older,
                "-m",
                "merge",
            ],
        );
        run(&repository, &["reset", "--quiet", "--hard", &merge]);
        // Canonical holds the older commit, so it is work the chat took in;
        // only the path rule keeps the restored file the chat's own.
        assert_eq!(merged_in(&repository, &base), vec![older]);
        assert_eq!(
            own_paths(&repository, &base, OwnTree::Commit(&merge), &["Makefile"]),
            vec!["Makefile".to_owned()]
        );
        assert_eq!(
            own_paths(&repository, &base, OwnTree::Worktree, &["Makefile"]),
            vec!["Makefile".to_owned()]
        );
    }

    #[test]
    fn a_fork_below_the_base_is_not_approval_and_names_do_not_supply_it() {
        let (_temporary, repository, _base) = chat_repository();
        run(&repository, &["switch", "--quiet", "main"]);
        let base = commit(&repository, "new-base", "new canonical base\n");
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "catch up", "main"],
        );
        run(&repository, &["switch", "--quiet", "-c", "cli", "main~1"]);
        let cli = commit(&repository, "cli", "ungated CLI work\n");
        // An ordinary branch name must not impersonate published integration.
        run(&repository, &["branch", "merge-manager-integration", &cli]);
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "import", "cli"],
        );
        assert!(!merged_in(&repository, &base).contains(&cli));
    }

    #[test]
    fn published_app_integration_is_provenance_but_a_proposal_is_not() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "-c", "external", &base]);
        let side = commit(&repository, "external", "application work\n");
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "import", "external"],
        );
        run(&repository, &["branch", "-D", "external"]);
        let key = "0123456789abcdef";
        run(
            &repository,
            &[
                "update-ref",
                &format!("refs/seeddesk/merge-manager/{key}/proposals/{side}"),
                &side,
            ],
        );
        // A malformed retained snapshot must not accidentally confer provenance.
        run(
            &repository,
            &[
                "update-ref",
                &format!("{ACCOUNTED_REFERENCE_PREFIX}/unknown"),
                &side,
            ],
        );
        assert!(merged_in(&repository, &base).is_empty());
        run(
            &repository,
            &[
                "update-ref",
                &seeddesk_asset_repositories::landing::integration_reference(key),
                &side,
            ],
        );
        assert_eq!(merged_in(&repository, &base), vec![side]);
    }

    #[test]
    fn nested_imports_keep_unknown_work_and_subtract_retained_integration() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "-c", "approved", &base]);
        let approved = commit(&repository, "approved", "approved elsewhere\n");
        run(
            &repository,
            &[
                "update-ref",
                &accounted_reference(&approved).unwrap(),
                &approved,
            ],
        );
        run(&repository, &["switch", "--quiet", "-c", "external", &base]);
        commit(
            &repository,
            "external",
            "still this chat's responsibility\n",
        );
        run(
            &repository,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "take integration",
                "approved",
            ],
        );
        let external = run(&repository, &["rev-parse", "HEAD"]);
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "import", "external"],
        );
        run(&repository, &["branch", "-D", "approved", "external"]);
        assert_eq!(merged_in(&repository, &base), vec![approved]);
        assert!(!merged_in(&repository, &base).contains(&external));
    }

    #[test]
    fn integration_containing_the_proposal_cannot_erase_its_import() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "-c", "external", &base]);
        commit(&repository, "external", "CLI work\n");
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "import", "external"],
        );
        let head = run(&repository, &["rev-parse", "HEAD"]);
        run(&repository, &["update-ref", INTEGRATION_REFERENCE, &head]);
        run(
            &repository,
            &["update-ref", &accounted_reference(&head).unwrap(), &head],
        );
        assert!(merged_in(&repository, &base).is_empty());
        commit(&repository, "cleanup.md", "local cleanup\n");
        assert!(merged_in(&repository, &base).is_empty());
    }

    #[test]
    fn unreadable_history_or_provenance_subtracts_nothing() {
        struct Unreadable;
        impl GitReads for Unreadable {
            fn read(&self, _: &[&str]) -> Result<GitAnswer> {
                bail!("history unavailable")
            }
        }
        assert!(merged_in_commits(&Unreadable, "base", "head", None)
            .unwrap()
            .is_empty());
        assert!(!subtractable_side(&Unreadable, "base", "own", "side", None));
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "-c", "external", &base]);
        commit(&repository, "external", "CLI work\n");
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "import", "external"],
        );
        struct LostProvenance(RepositoryGit);
        impl GitReads for LostProvenance {
            fn read(&self, args: &[&str]) -> Result<GitAnswer> {
                if args[0] == "for-each-ref" {
                    bail!("provenance unavailable");
                }
                self.0.read(args)
            }
        }
        let head = run(&repository, &["rev-parse", "HEAD"]);
        assert!(merged_in_commits(
            &LostProvenance(RepositoryGit::at(&repository)),
            &base,
            &head,
            None
        )
        .unwrap()
        .is_empty());
    }
    #[test]
    fn repeated_integration_merges_remain_accounted_after_refs_move() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "-c", "approved", &base]);
        let first = commit(&repository, "first", "first approved work\n");
        run(
            &repository,
            &["update-ref", &accounted_reference(&first).unwrap(), &first],
        );
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "integration",
                "approved",
            ],
        );
        run(&repository, &["merge", "--quiet", "approved"]);
        run(&repository, &["switch", "--quiet", "approved"]);
        let second = commit(&repository, "second", "second approved work\n");
        run(
            &repository,
            &[
                "update-ref",
                &accounted_reference(&second).unwrap(),
                &second,
            ],
        );
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "integration again",
                "approved",
            ],
        );
        run(&repository, &["branch", "-D", "approved"]);
        run(&repository, &["update-ref", INTEGRATION_REFERENCE, &base]);
        assert_eq!(merged_in(&repository, &base), vec![first, second]);
    }

    #[test]
    fn canonical_tip_and_self_ancestry_avoid_redundant_git_reads() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "main"]);
        let canonical = commit(&repository, "canonical", "canonical work\n");
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "catch up", "main"],
        );
        let _head = run(&repository, &["rev-parse", "HEAD"]);
        let own = run(&repository, &["rev-parse", "HEAD^1"]);

        struct CountingGit {
            inner: RepositoryGit,
            commands: std::cell::RefCell<Vec<Vec<String>>>,
        }
        impl GitReads for CountingGit {
            fn read(&self, arguments: &[&str]) -> Result<GitAnswer> {
                self.commands
                    .borrow_mut()
                    .push(arguments.iter().map(|arg| (*arg).to_owned()).collect());
                self.inner.read(arguments)
            }
        }

        let git = CountingGit {
            inner: RepositoryGit::at(&repository),
            commands: std::cell::RefCell::new(Vec::new()),
        };
        assert!(subtractable_side(
            &git,
            &base,
            &own,
            &canonical,
            Some("refs/heads/main"),
        ));
        let commands = git.commands.borrow();
        assert!(
            !commands
                .iter()
                .any(|args| args.first().map(String::as_str) == Some("log")
                    || args.get(1).map(String::as_str) == Some("--is-ancestor")),
            "canonical tip side should short-circuit without log or --is-ancestor: {commands:?}"
        );
        drop(commands);

        git.commands.borrow_mut().clear();
        assert!(is_ancestor(&git, &base, &base).unwrap());
        assert!(git.commands.borrow().is_empty());
    }

    #[test]
    fn many_canonical_merges_since_base_still_subtract_canonical() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "main"]);
        let mut main_tip = commit(&repository, "canonical", "landed work\n");
        let tree = run(&repository, &["rev-parse", "HEAD^{tree}"]);
        for step in 0..270 {
            let side = run(
                &repository,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &main_tip,
                    "-m",
                    &format!("side {step}"),
                ],
            );
            let main_next = run(
                &repository,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &main_tip,
                    "-m",
                    &format!("main {step}"),
                ],
            );
            main_tip = run(
                &repository,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &main_next,
                    "-p",
                    &side,
                    "-m",
                    &format!("merge {step}"),
                ],
            );
        }
        run(&repository, &["update-ref", "refs/heads/main", &main_tip]);
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "catch up", "main"],
        );
        let head = run(&repository, &["rev-parse", "HEAD"]);
        assert_eq!(merged_in(&repository, &base), vec![main_tip]);
        assert_eq!(
            own_paths(
                &repository,
                &base,
                OwnTree::Commit(&head),
                &["chat", "canonical"]
            ),
            vec!["chat".to_owned()]
        );
    }

    #[test]
    fn many_accounted_references_still_confirm_provenance() {
        let (_temporary, repository, base) = chat_repository();
        run(
            &repository,
            &["switch", "--quiet", "-c", "elsewhere", &base],
        );
        let elsewhere = commit(&repository, "elsewhere", "approved elsewhere\n");
        let tree = run(&repository, &["rev-parse", "HEAD^{tree}"]);
        let mut tip = elsewhere.clone();
        let mut updates = String::new();
        for step in 0..270 {
            tip = run(
                &repository,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &tip,
                    "-m",
                    &format!("snapshot {step}"),
                ],
            );
            updates.push_str(&format!(
                "update {} {tip}\n",
                accounted_reference(&tip).unwrap()
            ));
        }
        let mut child = Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["update-ref", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), updates.as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());

        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge", "elsewhere"],
        );
        run(&repository, &["branch", "-D", "elsewhere"]);
        // Snapshots above `elsewhere` do not account for `elsewhere` itself.
        assert!(merged_in(&repository, &base).is_empty());
        run(
            &repository,
            &[
                "update-ref",
                &accounted_reference(&elsewhere).unwrap(),
                &elsewhere,
            ],
        );
        assert_eq!(merged_in(&repository, &base), vec![elsewhere]);
    }

    fn write_and_stage(repository: &Path, path: &str, body: &str) {
        let full = repository.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        seeddesk_atomic_file::write(full, body).unwrap();
        run(repository, &["add", "--all"]);
    }

    fn commit_tree_with_parents(
        repository: &Path,
        tree: &str,
        parents: &[&str],
        message: &str,
    ) -> String {
        let mut args = vec!["commit-tree", tree];
        for parent in parents {
            args.push("-p");
            args.push(parent);
        }
        args.push("-m");
        args.push(message);
        run(repository, &args)
    }

    /// Build the history where a merge `M1 = (A1, X)` drops `X`'s files, an
    /// integration `I1` publishes `M1`, and a later merge `M2 = (M1, X)` (or
    /// `M2' = (M1, X, Y)`) restores `X`'s files alongside a Markdown change.
    struct DroppedSideHistory {
        _temporary: tempfile::TempDir,
        repository: PathBuf,
        base: String,
        side_x: String,
        m1: String,
        m2: String,
        m2_three_parent: String,
    }

    fn build_dropped_side_history() -> DroppedSideHistory {
        let temporary = tempfile::tempdir().unwrap();
        let repository = temporary.path().to_path_buf();
        run(&repository, &["init", "--quiet", "-b", "main", "."]);
        write_and_stage(&repository, "docs/note.md", "base note\n");
        write_and_stage(&repository, "crates/app/src/lib.rs", "pub fn v() {}\n");
        write_and_stage(&repository, "root/setup.sh", "#!/bin/sh\necho base\n");
        run(&repository, &["commit", "--quiet", "-m", "base"]);
        let base = run(&repository, &["rev-parse", "HEAD"]);

        run(&repository, &["switch", "--quiet", "-c", "chat", &base]);
        write_and_stage(&repository, "docs/note.md", "a1 note\n");
        run(&repository, &["commit", "--quiet", "-m", "A1"]);
        let a1 = run(&repository, &["rev-parse", "HEAD"]);
        let a1_tree = run(&repository, &["rev-parse", "HEAD^{tree}"]);

        run(&repository, &["switch", "--quiet", "-c", "side-x", &base]);
        write_and_stage(
            &repository,
            "crates/app/src/lib.rs",
            "pub fn v() { /* side x */ }\n",
        );
        write_and_stage(&repository, "root/setup.sh", "#!/bin/sh\necho side-x\n");
        run(&repository, &["commit", "--quiet", "-m", "X"]);
        let side_x = run(&repository, &["rev-parse", "HEAD"]);
        let x_tree = run(&repository, &["rev-parse", "HEAD^{tree}"]);

        let m1 = commit_tree_with_parents(&repository, &a1_tree, &[&a1, &side_x], "M1");
        let i1 = commit_tree_with_parents(&repository, &a1_tree, &[&m1], "I1");
        run(
            &repository,
            &["update-ref", &accounted_reference(&i1).unwrap(), &i1],
        );
        run(&repository, &["update-ref", INTEGRATION_REFERENCE, &i1]);

        run(&repository, &["switch", "--quiet", "chat"]);
        run(&repository, &["reset", "--quiet", "--hard", &side_x]);
        write_and_stage(&repository, "docs/note.md", "m2 note\n");
        let m2_tree = run(&repository, &["write-tree"]);
        let m2 = commit_tree_with_parents(&repository, &m2_tree, &[&m1, &side_x], "M2");

        let side_y = commit_tree_with_parents(&repository, &x_tree, &[&base], "Y");
        let m2_three_parent =
            commit_tree_with_parents(&repository, &m2_tree, &[&m1, &side_x, &side_y], "M2'");
        run(&repository, &["reset", "--quiet", "--hard", &m2]);

        DroppedSideHistory {
            _temporary: temporary,
            repository,
            base,
            side_x,
            m1,
            m2,
            m2_three_parent,
        }
    }

    #[test]
    fn a_side_only_contained_in_a_published_state_is_not_subtracted() {
        let history = build_dropped_side_history();
        let git = RepositoryGit::at(&history.repository);
        let paths = vec![
            "crates/app/src/lib.rs".to_owned(),
            "docs/note.md".to_owned(),
            "root/setup.sh".to_owned(),
        ];

        for head in [&history.m2, &history.m2_three_parent] {
            for canonical in [Some("refs/heads/main"), None] {
                let merged = merged_in_commits(&git, &history.base, head, canonical).unwrap();
                assert!(
                    !merged.contains(&history.side_x),
                    "side X must not be subtracted for {head} with {canonical:?}: {merged:?}"
                );
                let own = paths_less_merged_in(
                    &git,
                    &history.base,
                    OwnTree::Commit(head),
                    paths.clone(),
                    &merged,
                )
                .unwrap();
                assert!(own.contains(&"crates/app/src/lib.rs".to_owned()), "{own:?}");
                assert!(own.contains(&"root/setup.sh".to_owned()), "{own:?}");
            }
        }
    }

    #[test]
    fn merging_a_side_contained_in_canonical_keeps_its_files_either_way() {
        for m1_keeps_x_files in [false, true] {
            let history = build_dropped_side_history();
            let main_merge = if m1_keeps_x_files {
                let x_tree = run(
                    &history.repository,
                    &["rev-parse", &format!("{}^{{tree}}", history.side_x)],
                );
                commit_tree_with_parents(
                    &history.repository,
                    &x_tree,
                    &[&history.base, &history.side_x],
                    "M1 keeping X",
                )
            } else {
                history.m1.clone()
            };
            run(&history.repository, &["switch", "--quiet", "main"]);
            run(
                &history.repository,
                &["merge", "--quiet", "--ff-only", &main_merge],
            );

            run(
                &history.repository,
                &["switch", "--quiet", "-c", "second-chat", &history.base],
            );
            run(
                &history.repository,
                &[
                    "merge",
                    "--quiet",
                    "--no-ff",
                    "-m",
                    "merge X",
                    &history.side_x,
                ],
            );
            let head = run(&history.repository, &["rev-parse", "HEAD"]);
            let own = own_paths(
                &history.repository,
                &history.base,
                OwnTree::Commit(&head),
                &["crates/app/src/lib.rs", "root/setup.sh"],
            );
            assert_eq!(
                own,
                vec![
                    "crates/app/src/lib.rs".to_owned(),
                    "root/setup.sh".to_owned(),
                ],
                "m1_keeps_x_files={m1_keeps_x_files}"
            );
        }
    }

    #[test]
    fn unpublished_side_under_published_state_clears_only_after_merging_that_state() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "-c", "side", &base]);
        let side = commit(&repository, "side.txt", "side work\n");
        let published = commit(&repository, "published.txt", "published work\n");
        run(
            &repository,
            &[
                "update-ref",
                &accounted_reference(&published).unwrap(),
                &published,
            ],
        );

        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge side", &side],
        );
        let head = run(&repository, &["rev-parse", "HEAD"]);
        assert!(merged_in(&repository, &base).is_empty());
        assert_eq!(
            own_paths(
                &repository,
                &base,
                OwnTree::Commit(&head),
                &["chat", "side.txt"]
            ),
            vec!["chat".to_owned(), "side.txt".to_owned()]
        );

        run(
            &repository,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "merge published",
                &published,
            ],
        );
        let head = run(&repository, &["rev-parse", "HEAD"]);
        assert_eq!(merged_in(&repository, &base), vec![published]);
        assert_eq!(
            own_paths(
                &repository,
                &base,
                OwnTree::Commit(&head),
                &["chat", "side.txt", "published.txt"]
            ),
            vec!["chat".to_owned()]
        );
    }

    #[test]
    fn published_canonical_state_stays_subtracted_after_257_later_states() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "main"]);
        let c = commit(&repository, "c.txt", "from C\n");
        run(
            &repository,
            &["update-ref", &accounted_reference(&c).unwrap(), &c],
        );
        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge C", &c],
        );

        let mut script = String::new();
        for step in 1..=257 {
            script.push_str("commit refs/heads/main\n");
            script.push_str(&format!("mark :{step}\n"));
            script.push_str(
                "committer SeedDesk Test <seeddesk-test@example.invalid> 1700000000 +0000\n",
            );
            let msg = format!("state {step}");
            script.push_str(&format!("data {}\n{msg}\n", msg.len()));
            if step == 1 {
                script.push_str(&format!("from {c}\n"));
                let body = "changed after C\n";
                script.push_str(&format!(
                    "M 100644 inline c.txt\ndata {}\n{body}\n",
                    body.len()
                ));
            }
        }
        let mut import = Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["fast-import", "--quiet"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(import.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
        assert!(import.wait().unwrap().success());

        let states = run(&repository, &["rev-list", &format!("{c}..refs/heads/main")]);
        assert_eq!(states.lines().count(), 257);
        let mut updates = String::new();
        for oid in states.lines() {
            updates.push_str(&format!(
                "update {} {oid}\n",
                accounted_reference(oid).unwrap()
            ));
        }
        let mut update = Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["update-ref", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(update.stdin.as_mut().unwrap(), updates.as_bytes()).unwrap();
        assert!(update.wait().unwrap().success());

        let head = run(&repository, &["rev-parse", "HEAD"]);
        assert_eq!(merged_in(&repository, &base), vec![c]);
        assert_eq!(
            own_paths(
                &repository,
                &base,
                OwnTree::Commit(&head),
                &["chat", "c.txt"]
            ),
            vec!["chat".to_owned()]
        );
    }

    #[test]
    fn multiple_parting_points_require_every_own_point_to_have_landed() {
        let (_temporary, repository, base) = chat_repository();
        let own_point = run(&repository, &["rev-parse", "HEAD"]);

        run(&repository, &["switch", "--quiet", "-c", "other", &base]);
        let other_point = commit(&repository, "other.txt", "other\n");

        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "take other",
                &other_point,
            ],
        );
        let own = run(&repository, &["rev-parse", "HEAD"]);

        run(
            &repository,
            &["switch", "--quiet", "-c", "side", &other_point],
        );
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "take own", &own_point],
        );
        let side = commit(&repository, "side.txt", "published side\n");
        run(
            &repository,
            &["update-ref", &accounted_reference(&side).unwrap(), &side],
        );

        let git = RepositoryGit::at(&repository);
        assert_eq!(parting_points(&git, &own, &side).unwrap().len(), 2);
        assert!(
            !subtractable_side(&git, &base, &own, &side, Some("refs/heads/main")),
            "an unlanded parting point on the chat's own line keeps the side in range"
        );

        run(&repository, &["switch", "--quiet", "main"]);
        run(
            &repository,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "land own point",
                &own_point,
            ],
        );
        assert!(
            subtractable_side(&git, &base, &own, &side, Some("refs/heads/main")),
            "once canonical holds the own parting point, the published side is subtracted"
        );
    }

    #[test]
    fn hand_made_canonical_commit_uses_branch_log_and_clears_when_reset_away() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "main"]);
        write_and_stage(&repository, "first.txt", "first from C\n");
        write_and_stage(&repository, "second.txt", "second from C\n");
        run(&repository, &["commit", "--quiet", "-m", "hand-made C"]);
        let c = run(&repository, &["rev-parse", "HEAD"]);

        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge C", &c],
        );
        let head = run(&repository, &["rev-parse", "HEAD"]);

        // Main moves on and edits one of C's files; C was never published.
        run(&repository, &["switch", "--quiet", "main"]);
        commit(&repository, "first.txt", "changed later on main\n");

        let linked_root = tempfile::tempdir().unwrap();
        let linked = linked_root.path().join("linked-chat");
        run(
            &repository,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                linked.to_str().unwrap(),
                &head,
            ],
        );
        struct LinkedWorktreeGit(PathBuf);
        impl GitReads for LinkedWorktreeGit {
            fn read(&self, arguments: &[&str]) -> Result<GitAnswer> {
                let output = Command::new("git")
                    .arg("-C")
                    .arg(&self.0)
                    .arg("--no-optional-locks")
                    .args(arguments)
                    .output()?;
                Ok(GitAnswer {
                    code: output.status.code(),
                    stdout: output.stdout,
                })
            }
        }

        let repo_git = RepositoryGit::at(&repository);
        let linked_git = LinkedWorktreeGit(linked);
        assert_eq!(
            merged_in_commits(&repo_git, &base, &head, Some("refs/heads/main")).unwrap(),
            vec![c.clone()]
        );
        assert_eq!(
            merged_in_commits(&linked_git, &base, &head, Some("main-worktree/HEAD")).unwrap(),
            vec![c]
        );
        assert!(merged_in_commits(&repo_git, &base, &head, None)
            .unwrap()
            .is_empty());

        // Resetting main back to B removes C from canonical's ancestry.
        run(&repository, &["reset", "--quiet", "--hard", &base]);
        assert!(
            merged_in_commits(&repo_git, &base, &head, Some("refs/heads/main"))
                .unwrap()
                .is_empty()
        );
        assert!(
            merged_in_commits(&linked_git, &base, &head, Some("main-worktree/HEAD"))
                .unwrap()
                .is_empty()
        );
        assert!(merged_in_commits(&repo_git, &base, &head, None)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_commit_canonical_fast_forwarded_over_in_one_step_is_not_subtracted() {
        let (_temporary, repository, base) = chat_repository();
        run(&repository, &["switch", "--quiet", "-c", "batch", &base]);
        let first = commit(&repository, "first.txt", "first\n");
        let second = commit(&repository, "second.txt", "second\n");
        run(&repository, &["switch", "--quiet", "main"]);
        run(&repository, &["merge", "--quiet", "--ff-only", &second]);
        run(&repository, &["branch", "-D", "batch"]);

        run(&repository, &["switch", "--quiet", "chat"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge first", &first],
        );
        let head = run(&repository, &["rev-parse", "HEAD"]);
        assert!(merged_in(&repository, &base).is_empty());
        assert_eq!(
            own_paths(
                &repository,
                &base,
                OwnTree::Commit(&head),
                &["chat", "first.txt"]
            ),
            vec!["chat".to_owned(), "first.txt".to_owned()]
        );
    }

    #[test]
    fn restoring_a_file_through_a_side_canonical_dropped_stays_in_range() {
        let temporary = tempfile::tempdir().unwrap();
        let repository = temporary.path().to_path_buf();
        run(&repository, &["init", "--quiet", "-b", "main", "."]);
        let base = commit(&repository, "b", "base b\n");
        let n = commit(&repository, "b", "new b on main\n");

        run(&repository, &["switch", "--quiet", "-c", "side-x", &n]);
        let side_x = commit(&repository, "b", "base b\n");

        run(&repository, &["switch", "--quiet", "main"]);
        let n_tree = run(&repository, &["rev-parse", &format!("{n}^{{tree}}")]);
        let main_drop = commit_tree_with_parents(&repository, &n_tree, &[&n, &side_x], "drop X");
        run(&repository, &["reset", "--quiet", "--hard", &main_drop]);

        run(&repository, &["switch", "--quiet", "-c", "chat", &base]);
        commit(&repository, "chat.txt", "chat work\n");
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge N", &n],
        );
        let first_parent = run(&repository, &["rev-parse", "HEAD"]);
        run(
            &repository,
            &["merge", "--quiet", "--no-ff", "-m", "merge X", &side_x],
        );
        let second_merge = run(&repository, &["rev-parse", "HEAD"]);

        let git = RepositoryGit::at(&repository);
        let merged =
            merged_in_commits(&git, &base, &second_merge, Some("refs/heads/main")).unwrap();
        assert!(!merged.contains(&side_x), "{merged:?}");
        let since_first_parent = merged_in_commits_since(
            &git,
            &base,
            &first_parent,
            &second_merge,
            Some("refs/heads/main"),
        )
        .unwrap();
        assert!(
            !since_first_parent.contains(&side_x),
            "{since_first_parent:?}"
        );
        let kept = paths_less_merged_in(
            &git,
            &first_parent,
            OwnTree::Commit(&second_merge),
            vec!["b".to_owned()],
            &since_first_parent,
        )
        .unwrap();
        assert_eq!(kept, vec!["b".to_owned()]);
    }
}

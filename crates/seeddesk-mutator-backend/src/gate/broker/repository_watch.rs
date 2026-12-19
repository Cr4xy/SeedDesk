//! Each asset repository a chat committed in, measured for the whole of one
//! acceptance, the way [`super::canonical_watch`] measures canonical.
//!
//! A chat's work in an asset repository goes back to the branch of the
//! repository's clone its worktree started from. That branch moves when work
//! lands there, and a commit of the chat's that no longer merges into it
//! cannot land as it is. So the broker refuses an acceptance outright when the
//! chat's commit in any of its asset repository worktrees does not merge into
//! that repository's branch, keeps measuring while the gate runs, and accepts
//! nothing once one stopped merging, naming the commit to merge into that
//! worktree.
//!
//! Once one stopped merging, the broker writes the gate one request
//! ([`REPOSITORY_COLLISION_ENV`] names the file) naming the repository and the
//! tree the trial merge wrote in it, as canonical's watch does for canonical.
//! The gate keys its running jobs on SeedDesk's tree composed with that merged
//! tree in place of the repository's commit, stops the ones whose key the
//! merge changes, starts nothing further, and lets the rest finish so their
//! proofs stand after the merge (`scripts/test_job_gate.py`).

use super::canonical_watch::REQUEST_DIRECTORY;
use crate::diagnostic_line;
use crate::{
    existing_commit, forecast_incoming_merge, path_count_label, short_oid, AppWorktreeWork,
    IncomingMergeForecast, MergeRefusalMoment, MergeSource,
};
use anyhow::{Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Names the file a chat's authoritative gate reads the broker's request
/// about a moved asset repository branch from. `scripts/test_job_gate.py`
/// spells it the same way.
pub const REPOSITORY_COLLISION_ENV: &str = "SEEDDESK_GATE_REPOSITORY_COLLISION";

const REQUEST_SCHEMA: u32 = 1;

/// How often a running acceptance looks at each repository's branch. Reading
/// it is one `git rev-parse`; the trial merge runs only when it moved.
/// Behaviour time, like every broker cadence.
pub const REPOSITORY_OBSERVATION_INTERVAL: Duration = Duration::from_secs(5);

const WAKE_PATHS_NAMED: usize = 5;

struct WatchedRepository {
    repository: String,
    /// The repository's clone, which shares the chat worktree's objects and
    /// references and which no agent can write: every read here names
    /// commits.
    clone: PathBuf,
    worktree: PathBuf,
    base_branch: String,
    head_oid: String,
    /// The branch commit last measured against, so an unmoved branch costs
    /// no trial merge.
    measured_oid: Option<String>,
    collision: Option<IncomingMergeForecast>,
}

pub struct AssetRepositoryWatch {
    identity: String,
    /// SeedDesk's commit the gate runs on, which the request names so the
    /// gate knows it is about its own run.
    head_oid: String,
    request: PathBuf,
    request_written: bool,
    repositories: Vec<WatchedRepository>,
    next_observation: Instant,
}

impl AssetRepositoryWatch {
    pub fn new(
        identity: &str,
        checkout: &Path,
        attempt_id: &str,
        head_oid: &str,
        work: &[AppWorktreeWork],
    ) -> Self {
        Self {
            identity: identity.to_owned(),
            head_oid: head_oid.to_owned(),
            request: checkout
                .join(REQUEST_DIRECTORY)
                .join(format!("{attempt_id}-repositories.json")),
            request_written: false,
            repositories: work
                .iter()
                .filter(|work| work.commits > 0)
                .filter_map(|work| {
                    Some(WatchedRepository {
                        repository: work.repository.clone(),
                        clone: work.clone.clone(),
                        worktree: work.path.clone(),
                        base_branch: work.base_branch.clone(),
                        head_oid: work.head_oid.clone()?,
                        measured_oid: None,
                        collision: None,
                    })
                })
                .collect(),
            next_observation: seeddesk_core::clock::behaviour() + REPOSITORY_OBSERVATION_INTERVAL,
        }
    }

    /// The gate went on with SeedDesk's commit `head_oid`, a merge of
    /// canonical it took while it ran: a request names that commit from now
    /// on, as the gate expects.
    pub fn rehead(&mut self, head_oid: &str) {
        head_oid.clone_into(&mut self.head_oid);
    }

    pub fn request_path(&self) -> Option<&Path> {
        (!self.repositories.is_empty()).then_some(self.request.as_path())
    }

    /// Why acceptance must be refused outright, or `None` while every repository commit still
    /// merges into its branch; Git measurement errors refuse nothing, matching canonical.
    pub fn refusal_before_gate(&mut self) -> Option<String> {
        self.measure_all();
        self.refusal(MergeRefusalMoment::BeforeGate)
    }

    pub fn next_observation(&self) -> Option<Instant> {
        (!self.repositories.is_empty() && !self.collided()).then_some(self.next_observation)
    }

    /// Poll on cadence and return the output line on first merge failure; writes the request file
    /// before returning that line so a reacting gate already sees it.
    pub fn watch(&mut self) -> Option<String> {
        if self.repositories.is_empty()
            || self.collided()
            || seeddesk_core::clock::behaviour() < self.next_observation
        {
            return None;
        }
        self.next_observation = seeddesk_core::clock::behaviour() + REPOSITORY_OBSERVATION_INTERVAL;
        self.measure_all();
        let repository = self
            .repositories
            .iter()
            .find(|repository| repository.collision.is_some())?;
        let forecast = repository.collision.as_ref()?;
        match write_request(&self.request, &self.head_oid, repository, forecast) {
            Ok(()) => self.request_written = true,
            // The request only spares the gate work the merge undoes; the
            // refusal stands without it.
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_gate_asset_repository_request_unwritten chat={} repository={} \
                     reason={}\n",
                    self.identity,
                    repository.repository,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        Some(format!(
            "\n{}'s {} moved to {} while this gate ran, and this chat's commit there no longer \
             merges into it ({} conflicted). The gate starts no further job, stops the jobs that \
             merge changes, and lets the others finish so their proofs count after it. It \
             accepts nothing; the merge to make follows when it ends.\n",
            repository.repository,
            repository.base_branch,
            short_oid(&forecast.incoming_oid),
            path_count_label(forecast.conflict_count),
        ))
    }

    pub fn refusal_after_gate(&mut self) -> Option<String> {
        if !self.collided() {
            self.measure_all();
        }
        self.refusal(MergeRefusalMoment::WhileGating)
    }

    pub fn wake_sentence(&self) -> Option<String> {
        let repository = self
            .repositories
            .iter()
            .find(|repository| repository.collision.is_some())?;
        let forecast = repository.collision.as_ref()?;
        let mut named = forecast
            .conflicts
            .iter()
            .take(WAKE_PATHS_NAMED)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        if forecast.conflict_count > WAKE_PATHS_NAMED.min(forecast.conflicts.len()) {
            named.push_str(", …");
        }
        Some(format!(
            "{}'s {} moved to {}, and this chat's commit {} there no longer merges into it: {} \
             conflicted ({named}). Merge it into this chat's worktree now with `git -C {} merge \
             {}`, resolve every conflict so both the repository's work and this chat's intent \
             survive, commit the merge, and run make check again. Every job this gate passed \
             keeps its proof.",
            repository.repository,
            repository.base_branch,
            forecast.incoming_oid,
            short_oid(&repository.head_oid),
            path_count_label(forecast.conflict_count),
            repository.worktree.display(),
            forecast.incoming_oid,
        ))
    }

    fn collided(&self) -> bool {
        self.repositories
            .iter()
            .any(|repository| repository.collision.is_some())
    }

    fn measure_all(&mut self) {
        for repository in &mut self.repositories {
            if repository.collision.is_some() {
                continue;
            }
            if let Some(forecast) = measure(&self.identity, repository) {
                let _ = diagnostic_line(format!(
                    "mutator_gate_asset_repository_collision chat={} repository={} revision={} \
                     incoming={} conflicts={}\n",
                    self.identity,
                    repository.repository,
                    repository.head_oid,
                    forecast.incoming_oid,
                    forecast.conflict_count
                ));
                repository.collision = Some(forecast);
            }
        }
    }

    fn refusal(&self, moment: MergeRefusalMoment) -> Option<String> {
        let refusals =
            self.repositories
                .iter()
                .filter_map(|repository| {
                    repository.collision.as_ref().map(|forecast| {
                        asset_repository_merge_refusal(repository, forecast, moment)
                    })
                })
                .collect::<Vec<_>>();
        (!refusals.is_empty()).then(|| refusals.join("\n"))
    }
}

impl Drop for AssetRepositoryWatch {
    fn drop(&mut self) {
        if self.request_written {
            let _ = std::fs::remove_file(&self.request);
        }
    }
}

/// Write the gate's request about `repository`'s branch, whole or not at
/// all: the gate polls for the name.
fn write_request(
    request: &Path,
    head_oid: &str,
    repository: &WatchedRepository,
    forecast: &IncomingMergeForecast,
) -> Result<()> {
    let directory = request
        .parent()
        .context("the asset repository request has no directory")?;
    std::fs::create_dir_all(directory)
        .with_context(|| format!("create {}", directory.display()))?;
    let document = json!({
        "schema": REQUEST_SCHEMA,
        "head": head_oid,
        "repository": repository.repository,
        "incoming": forecast.incoming_oid,
        "merged_tree": forecast.merged_tree,
        "conflicts": forecast.conflicts,
        "conflict_count": forecast.conflict_count,
    });
    seeddesk_atomic_file::write(request, format!("{document}\n"))
        .with_context(|| format!("write {}", request.display()))
}

fn measure(identity: &str, repository: &mut WatchedRepository) -> Option<IncomingMergeForecast> {
    let branch = format!("refs/heads/{}", repository.base_branch);
    let measured = existing_commit(&repository.clone, &branch).and_then(|incoming| {
        let Some(incoming) = incoming else {
            return Ok(None);
        };
        if repository.measured_oid.as_deref() == Some(incoming.as_str()) {
            return Ok(None);
        }
        // The forecast's own source names canonical or the integration, which
        // this one is neither of; the sentences here name the repository.
        let forecast = forecast_incoming_merge(
            &repository.clone,
            &repository.head_oid,
            MergeSource::Canonical,
            &incoming,
        )?;
        repository.measured_oid = Some(incoming);
        Ok(Some(forecast))
    });
    match measured {
        Ok(forecast) => forecast.filter(|forecast| !forecast.conflicts.is_empty()),
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_asset_repository_merge_forecast_failed chat={identity} repository={} \
                 reason={}\n",
                repository.repository,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            None
        }
    }
}

/// Formats a repository merge refusal naming the commit, worktree, and colliding paths, worded like
/// canonical's refusal as agent work rather than a gate note.
fn asset_repository_merge_refusal(
    repository: &WatchedRepository,
    forecast: &IncomingMergeForecast,
    moment: MergeRefusalMoment,
) -> String {
    let name = &repository.repository;
    let branch = &repository.base_branch;
    let incoming = short_oid(&forecast.incoming_oid);
    let (finding, afterwards) = match moment {
        MergeRefusalMoment::BeforeGate => (
            format!(
                "The authoritative gate refused this commit before running anything: this \
                 chat's work in {name} does not merge into {name}'s {branch} at {incoming}."
            ),
            "No gate ran, and the trial merge that found these conflicts changed nothing in \
             that worktree."
                .to_owned(),
        ),
        MergeRefusalMoment::WhileGating => (
            format!(
                "The authoritative gate did not accept this commit: {name}'s {branch} moved to \
                 {incoming} while the gate ran, and this chat's work in {name} no longer merges \
                 into it, so it cannot be accepted whatever its jobs found."
            ),
            "Every job this gate passed keeps its proof, so the next gate runs only the jobs \
             the merge changes. The trial merge that found these conflicts changed nothing in \
             that worktree."
                .to_owned(),
        ),
    };
    let mut text = format!(
        "{finding} Merge that commit into this chat's {name} worktree yourself now:\n\n\
         \x20   git -C {} merge {}\n\n\
         Resolve every conflict so both the repository's current work and this chat's intent \
         survive, stage the results, conclude the merge non-interactively, commit it, and run \
         `make check` again. Do not abort the merge, do not ask the user to synchronize the \
         branch, and do not report this work as finished while the gate is refusing it. \
         {afterwards}\n\n{} conflicted in {name}:\n",
        repository.worktree.display(),
        forecast.incoming_oid,
        path_count_label(forecast.conflict_count)
    );
    for path in &forecast.conflicts {
        text.push_str("- `");
        text.push_str(path);
        text.push_str("`\n");
    }
    let unnamed = forecast
        .conflict_count
        .saturating_sub(forecast.conflicts.len());
    if unnamed > 0 {
        text.push_str(&format!("…and {unnamed} more.\n"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(directory: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn commit(directory: &Path, path: &str, contents: &str, message: &str) -> String {
        seeddesk_atomic_file::write(directory.join(path), contents).unwrap();
        git(directory, &["add", path]);
        git(directory, &["commit", "-q", "-m", message]);
        git(directory, &["rev-parse", "HEAD"])
    }

    #[test]
    fn a_branch_that_moves_while_the_gate_runs_is_told_to_the_gate_with_its_merged_tree() {
        seeddesk_test_seal::seal_test!();
        let temporary = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let clone = temporary.path().join("our-apps");
        std::fs::create_dir(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        let base = commit(&clone, "opened.txt", "base\n", "base");
        let worktree = temporary.path().join("workspace/our-apps");
        git(
            &clone,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "chat",
                worktree.to_str().unwrap(),
                &base,
            ],
        );
        let head = commit(&worktree, "opened.txt", "the chat's\n", "chat");
        let work = AppWorktreeWork {
            manual_integration_reasons: Vec::new(),
            repository: "our-apps".to_owned(),
            commits: 1,
            uncommitted: false,
            head_oid: Some(head.clone()),
            base_oid: Some(base),
            changed_paths: vec!["opened.txt".to_owned()],
            path: worktree.clone(),
            clone: clone.clone(),
            base_branch: "main".to_owned(),
        };
        let checkout = temporary.path().join("gated");
        let seeddesk_head = "a".repeat(40);
        let mut watch =
            AssetRepositoryWatch::new("chat", &checkout, "attempt", &seeddesk_head, &[work]);
        let request = checkout
            .join(REQUEST_DIRECTORY)
            .join("attempt-repositories.json");
        assert_eq!(watch.request_path(), Some(request.as_path()));
        assert_eq!(watch.refusal_before_gate(), None);

        let incoming = commit(&clone, "opened.txt", "someone else's\n", "landed");
        assert_eq!(watch.watch(), None, "the cadence has not come round yet");
        assert!(!request.exists());
        clock.advance(REPOSITORY_OBSERVATION_INTERVAL);
        let line = watch.watch().expect("the moved branch is said");
        assert!(
            line.contains("stops the jobs that merge changes, and lets the others finish"),
            "{line}"
        );
        let document: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&request).unwrap()).unwrap();
        assert_eq!(document["schema"], 1);
        assert_eq!(document["head"], seeddesk_head.as_str());
        assert_eq!(document["repository"], "our-apps");
        assert_eq!(document["incoming"], incoming.as_str());
        assert_eq!(document["conflicts"], serde_json::json!(["opened.txt"]));
        assert_eq!(document["conflict_count"], 1);
        let tree = document["merged_tree"].as_str().unwrap();
        assert_eq!(git(&clone, &["cat-file", "-t", tree]), "tree");
        assert_eq!(watch.next_observation(), None);

        let refusal = watch.refusal_after_gate().expect("the gate is refused");
        assert!(
            refusal.contains(&format!("git -C {} merge {incoming}", worktree.display())),
            "{refusal}"
        );
        drop(watch);
        assert!(!request.exists(), "the request goes with the attempt");
    }

    #[test]
    fn a_chat_without_asset_repository_commits_names_no_request() {
        let watch =
            AssetRepositoryWatch::new("chat", Path::new("/gated"), "attempt", &"a".repeat(40), &[]);
        assert_eq!(watch.request_path(), None);
        assert_eq!(watch.next_observation(), None);
    }
}

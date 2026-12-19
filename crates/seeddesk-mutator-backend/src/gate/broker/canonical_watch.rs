//! Canonical, measured for the whole of one acceptance.
//!
//! An acceptance is refused before its gate starts when its commit does not
//! merge into canonical. Canonical moves while gates run, though, every time
//! something lands, and a commit that stops merging then cannot land as it
//! is: the merge manager would hand it back as a Conflict after approval, and
//! every job the gate is still running whose inputs that merge changes is
//! work the next gate does again. So the broker keeps measuring while the
//! gate runs and once more before it accepts.
//!
//! When the commit stops merging, the broker writes one request for the gate
//! to read ([`CANONICAL_COLLISION_ENV`] names the file). The gate keys its
//! running jobs on the tree the trial merge wrote, stops the ones whose key
//! the merge changes, starts nothing further, and lets the rest finish so
//! their proofs stand after the merge (`scripts/test_job_gate.py`). Whatever
//! the gate does with the request — a worktree whose scripts predate it
//! ignores it — the broker accepts nothing once it found the collision, and
//! the agent is told to merge canonical and gate again.
//!
//! When canonical moves and the commit still merges into it cleanly, the
//! broker offers the gate that merge instead ([`CANONICAL_REFRESH_ENV`] names
//! the directory the two exchange it in). Every job whose inputs canonical
//! and this chat both changed is work the Merge Manager would run again on
//! the merged tree, so a gate whose jobs the merge changes takes it: it stops
//! its running jobs and answers "merge", the broker merges canonical into the
//! chat's branch (`run_brokered_operation`), and the gate plans again from
//! that merge and goes on with it, which is the commit the acceptance is then
//! for. A gate whose jobs the merge leaves alone answers "unaffected" and
//! nothing changes. The broker measures that merge from the commit the gate
//! goes on with, so each later landing is offered against it.
//!
//! Canonical alone, for the reasons [`CanonicalWatch::refusal_before_gate`]
//! gives: the integration is unlanded work.
//!
//! A child chat's work goes to its parent chat rather than to canonical, so
//! for a child "canonical" here is the tip of its parent's branch
//! ([`crate::resolve_chat_merge_source`]): that is the work its parent will
//! meet when it takes the child's commit, and the work a child is told to
//! merge when it stops merging.

use crate::diagnostic_line;
use crate::{
    forecast_incoming_merge, merge_conflict_refusal, merge_conflict_refusal_at, parent_chat_of,
    path_count_label, resolve_chat_merge_source, short_oid, ChatWorkspace, IncomingMergeForecast,
    MergeRefusalMoment, MergeSource,
};
use anyhow::{Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Names the file a chat's authoritative gate reads the broker's request
/// from. `scripts/test_job_gate.py` spells it the same way.
pub const CANONICAL_COLLISION_ENV: &str = "SEEDDESK_GATE_CANONICAL_COLLISION";

/// Names the directory a chat's authoritative gate and the broker exchange a
/// clean canonical merge in: the broker's offer, the gate's answer and the
/// broker's outcome. `scripts/test_job_gate.py` spells all four the same way.
pub const CANONICAL_REFRESH_ENV: &str = "SEEDDESK_GATE_CANONICAL_REFRESH";
const REFRESH_SCHEMA: u32 = 1;
const REFRESH_OFFER: &str = "offer.json";
const REFRESH_ANSWER: &str = "answer.json";
const REFRESH_OUTCOME: &str = "outcome.json";

/// How often the broker polls for a merge answer while an offer stands (behaviour time); the gate
/// blocks waiting after stopping running jobs, so this dominates merge pause latency.
pub const REFRESH_ANSWER_INTERVAL: Duration = Duration::from_secs(1);

/// How often a running acceptance asks what canonical's commit is. Reading
/// it is one `git rev-parse`; the trial merge runs only when it moved.
/// Behaviour time, like every broker cadence.
pub const CANONICAL_OBSERVATION_INTERVAL: Duration = Duration::from_secs(5);

const REQUEST_SCHEMA: u32 = 1;

/// Below `.artifacts/` in the gated worktree, which the gate's sandbox binds
/// at the same path and Git ignores.
// gate-output: the host writes requests here; the answer is read through held folders that refuse links and never wait
pub(super) const REQUEST_DIRECTORY: &str = ".artifacts/gate-canonical";

/// How many colliding paths the sentence a parked agent wakes to names. The
/// gate's output and its retained log carry the full refusal.
const WAKE_PATHS_NAMED: usize = 5;

const MAX_ANSWER_JOBS: usize = 512;
const MAX_ANSWER_BYTES: u64 = 1 << 20;

pub struct CanonicalWatch {
    worktree: PathBuf,
    canonical_root: PathBuf,
    base_branch: String,
    identity: String,
    head_oid: String,
    request: PathBuf,
    /// The canonical commit last measured against, so an unmoved canonical
    /// costs no trial merge.
    measured_oid: Option<String>,
    next_observation: Instant,
    collision: Option<IncomingMergeForecast>,
    request_written: bool,
    /// `refresh` dir, last offer sequence, unanswered `(seq, oid)` pairs (kept because a gate
    /// stopping for an offer may answer after a newer offer superseded it), and next answer poll
    /// time.
    refresh: PathBuf,
    offered: u64,
    unanswered: Vec<(u64, String)>,
    next_answer_look: Instant,
    refresh_written: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshAnswer {
    pub sequence: u64,
    pub incoming: String,
    /// Whether the merge changes any of the gate's jobs, which it stopped so
    /// the chat takes it; otherwise it changes none and the gate went on.
    pub merge: bool,
    pub jobs: Vec<String>,
}

impl CanonicalWatch {
    pub fn new(workspace: &ChatWorkspace, attempt_id: &str, head_oid: &str) -> Self {
        Self {
            worktree: workspace.path.clone(),
            canonical_root: workspace.canonical_root.clone(),
            base_branch: workspace.base_branch.clone(),
            identity: workspace.identity.clone(),
            head_oid: head_oid.to_owned(),
            request: workspace
                .path
                .join(REQUEST_DIRECTORY)
                .join(format!("{attempt_id}.json")),
            measured_oid: None,
            next_observation: seeddesk_core::clock::behaviour() + CANONICAL_OBSERVATION_INTERVAL,
            collision: None,
            request_written: false,
            refresh: workspace
                .path
                .join(REQUEST_DIRECTORY)
                .join(format!("{attempt_id}-refresh")),
            offered: 0,
            unanswered: Vec::new(),
            next_answer_look: seeddesk_core::clock::behaviour(),
            refresh_written: false,
        }
    }

    pub fn request_path(&self) -> &Path {
        &self.request
    }

    pub fn refresh_path(&self) -> &Path {
        &self.refresh
    }

    /// The commit the gate gates now: the one it started with, or the merge
    /// it went on with.
    pub fn head(&self) -> &str {
        &self.head_oid
    }

    /// The parent's branch for a child, absent for an ordinary chat. Kept
    /// optional in the request and completion so readers of either age work.
    pub fn source_label(&self) -> Option<String> {
        parent_chat_of(&self.base_branch).map(|_| self.base_branch.clone())
    }

    /// Measures canonical, not unlanded integration; Git forecast failures log and allow the gate.
    pub fn refusal_before_gate(&mut self) -> Option<String> {
        let forecast = self.measure()?;
        let refusal = merge_conflict_refusal(&forecast, &self.base_branch);
        if refusal.is_none() {
            // Canonical moved since this commit's base and merges cleanly:
            // the gate weighs that merge as soon as it planned.
            self.offer(&forecast);
        }
        refusal
    }

    /// When the watch next measures canonical, or `None` once a collision stopped merging and there
    /// is nothing left to watch for.
    pub fn next_observation(&self) -> Option<Instant> {
        if self.collision.is_some() {
            return None;
        }
        Some(if !self.unanswered.is_empty() {
            self.next_observation.min(self.next_answer_look)
        } else {
            self.next_observation
        })
    }

    pub fn watch(&mut self) -> Option<String> {
        if self.collision.is_some() || seeddesk_core::clock::behaviour() < self.next_observation {
            return None;
        }
        self.next_observation = seeddesk_core::clock::behaviour() + CANONICAL_OBSERVATION_INTERVAL;
        let forecast = self.measure()?;
        if forecast.conflicts.is_empty() {
            self.offer(&forecast);
            return None;
        }
        self.collide(forecast);
        let forecast = self.collision.as_ref()?;
        Some(format!(
            "\n{} moved to {} while this gate ran, and this commit no longer merges into it \
             ({} conflicted). The gate starts no further job, stops the jobs that merge \
             changes, and lets the others finish so their proofs count after it. It accepts \
             nothing; the merge to make follows when it ends.\n",
            capitalized(&forecast.source.describe(&self.base_branch)),
            short_oid(&forecast.incoming_oid),
            path_count_label(forecast.conflict_count),
        ))
    }

    /// Whether the gate may still accept: measure once more unless the
    /// commit already stopped merging, and the refusal if it did.
    pub fn refusal_after_gate(&mut self) -> Option<String> {
        if self.collision.is_none() {
            if let Some(forecast) = self
                .measure()
                .filter(|forecast| !forecast.conflicts.is_empty())
            {
                self.collide(forecast);
            }
        }
        self.collision.as_ref().and_then(|forecast| {
            merge_conflict_refusal_at(forecast, &self.base_branch, MergeRefusalMoment::WhileGating)
        })
    }

    pub fn wake_sentence(&self) -> Option<String> {
        let forecast = self.collision.as_ref()?;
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
        let merge = self.source_label().map_or_else(
            || "Merge it".to_owned(),
            |_| {
                format!(
                    "Merge `{}` from your parent's branch",
                    forecast.incoming_oid
                )
            },
        );
        Some(format!(
            "{} moved to {} while this gate ran, and commit {} no longer merges into it: {} \
             conflicted ({named}). {merge} into this chat now with `git merge {}`, resolve \
             every conflict so both the project's work and this chat's intent survive, commit \
             the merge, and run make check again. Every job this gate passed keeps its proof.",
            capitalized(&forecast.source.describe(&self.base_branch)),
            forecast.incoming_oid,
            short_oid(&self.head_oid),
            path_count_label(forecast.conflict_count),
            forecast.incoming_oid,
        ))
    }

    /// Reads the gate's pending merge answer on cadence; unreadable answers leave offers standing,
    /// and once a collision stops merging no merge is taken because the collision decides the
    /// attempt.
    pub fn take_answer(&mut self) -> Option<RefreshAnswer> {
        if self.unanswered.is_empty()
            || self.collision.is_some()
            || seeddesk_core::clock::behaviour() < self.next_answer_look
        {
            return None;
        }
        self.next_answer_look = seeddesk_core::clock::behaviour() + REFRESH_ANSWER_INTERVAL;
        // At most 1 MiB, opened without waiting: the answer names jobs, and
        // every root job's name together takes about 15 KB.
        let mut text = String::new();
        std::io::Read::read_to_string(
            &mut self
                .refresh_directory(crate::Create::Never)
                .ok()?
                .open_regular(REFRESH_ANSWER, MAX_ANSWER_BYTES)
                .ok()?,
            &mut text,
        )
        .ok()?;
        let document = serde_json::from_str::<serde_json::Value>(&text).ok()?;
        let answered = document["sequence"].as_u64()?;
        let (sequence, incoming) = self
            .unanswered
            .iter()
            .find(|(sequence, _)| *sequence == answered)
            .cloned()?;
        if document["schema"] != REFRESH_SCHEMA
            || document["head"].as_str() != Some(self.head_oid.as_str())
            || document["incoming"].as_str() != Some(incoming.as_str())
        {
            return None;
        }
        let merge = match document["answer"].as_str()? {
            "merge" => true,
            "unaffected" => false,
            _ => return None,
        };
        let jobs = document["jobs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|job| job.as_str().map(str::to_owned))
            .take(MAX_ANSWER_JOBS)
            .collect();
        // Every earlier offer is answered by this one; a merge answers every
        // offer about the commit it replaces.
        self.unanswered
            .retain(|(offered, _)| !merge && *offered > sequence);
        Some(RefreshAnswer {
            sequence,
            incoming,
            merge,
            jobs,
        })
    }

    /// Reports the outcome of a requested merge (new merge commit and scheduler attempt, or decline
    /// reason so the gate continues on its existing commit/attempt); subsequent measurements use
    /// the new commit.
    pub fn conclude(&mut self, answer: &RefreshAnswer, merged: Result<(&str, &str), &str>) {
        let (outcome, head, reason, attempt) = match merged {
            Ok((merge, attempt)) => ("merged", merge.to_owned(), String::new(), Some(attempt)),
            Err(reason) => ("declined", self.head_oid.clone(), reason.to_owned(), None),
        };
        let _ = diagnostic_line(format!(
            "mutator_gate_canonical_merge chat={} revision={} canonical={} outcome={outcome} jobs={}\n",
            self.identity,
            self.head_oid,
            answer.incoming,
            answer.jobs.len()
        ));
        let mut document = json!({
            "schema": REFRESH_SCHEMA,
            "sequence": answer.sequence,
            "outcome": outcome,
            "head": head,
            "reason": reason,
        });
        if let Some(attempt) = attempt {
            document["attempt"] = json!(attempt);
        }
        if let Err(error) = self.write_refresh(REFRESH_OUTCOME, &document) {
            // The gate waits for this answer; without it the gate stays
            // stopped until it is cancelled, which the diagnostic names.
            let _ = diagnostic_line(format!(
                "mutator_gate_canonical_outcome_unwritten chat={} reason={}\n",
                self.identity,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        if merged.is_ok() {
            self.head_oid = head;
            // The merge carries canonical as it stood then; measure the new
            // commit against canonical as it stands from the next look on.
            self.measured_oid = None;
            self.next_observation = seeddesk_core::clock::behaviour();
        }
    }

    /// Offer the gate a merge that is clean, unless the commit already holds
    /// everything `forecast` would bring.
    fn offer(&mut self, forecast: &IncomingMergeForecast) {
        let head_tree = crate::checkout_git_stdout(
            &self.canonical_root,
            &[
                "rev-parse",
                "--verify",
                &format!("{}^{{tree}}", self.head_oid),
            ],
            "read the gated commit's tree",
        );
        if head_tree.is_ok_and(|tree| tree.trim() == forecast.merged_tree) {
            return;
        }
        self.offered += 1;
        let mut document = json!({
            "schema": REFRESH_SCHEMA,
            "sequence": self.offered,
            "head": self.head_oid,
            "incoming": forecast.incoming_oid,
            "merged_tree": forecast.merged_tree,
        });
        if let Some(source_label) = self.source_label() {
            document["source_label"] = json!(source_label);
        }
        match self.write_refresh(REFRESH_OFFER, &document) {
            Ok(()) => {
                self.unanswered
                    .push((self.offered, forecast.incoming_oid.clone()));
                self.next_answer_look = seeddesk_core::clock::behaviour();
            }
            // An offer only spares the Merge Manager work; the gate goes on
            // without it.
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_gate_canonical_offer_unwritten chat={} reason={}\n",
                    self.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }

    /// The folder of [`REQUEST_DIRECTORY`] in the gated checkout, held. The
    /// chat's sandboxes write the checkout, so every name below it is looked
    /// up in held folders and a link left there is never followed.
    fn request_directory(&self, create: crate::Create) -> Result<crate::HeldDirectory> {
        crate::HeldDirectory::open(&self.worktree, "gated checkout")?
            .child(REQUEST_DIRECTORY, create)
    }

    fn refresh_directory(&self, create: crate::Create) -> Result<crate::HeldDirectory> {
        self.request_directory(create)?
            .child(file_name(&self.refresh)?, create)
    }

    fn write_refresh(&mut self, name: &str, document: &serde_json::Value) -> Result<()> {
        let directory = self.refresh_directory(crate::Create::IfMissing)?;
        self.refresh_written = true;
        // Whole or not at all: the gate reads it on every tick.
        directory.replace(name, format!("{document}\n").as_bytes())
    }

    /// Resolves canonical's commit (or a child chat's parent) and trial-merges when it moved; Git
    /// failures are reported to the diagnostic stream and never refuse the gate.
    fn measure(&mut self) -> Option<IncomingMergeForecast> {
        let source = MergeSource::Canonical;
        let measured = resolve_chat_merge_source(source, &self.canonical_root, &self.base_branch)
            .and_then(|incoming_oid| {
                if self.measured_oid.as_deref() == Some(incoming_oid.as_str()) {
                    return Ok(None);
                }
                let forecast = forecast_incoming_merge(
                    &self.canonical_root,
                    &self.head_oid,
                    source,
                    &incoming_oid,
                )?;
                self.measured_oid = Some(incoming_oid);
                Ok(Some(forecast))
            });
        match measured {
            Ok(forecast) => forecast,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_incoming_merge_forecast_failed chat={} reason={}\n",
                    self.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                None
            }
        }
    }

    fn collide(&mut self, forecast: IncomingMergeForecast) {
        let _ = diagnostic_line(format!(
            "mutator_gate_canonical_collision chat={} revision={} canonical={} conflicts={}\n",
            self.identity, self.head_oid, forecast.incoming_oid, forecast.conflict_count
        ));
        match self.write_request(&forecast) {
            Ok(()) => self.request_written = true,
            // The request only spares the gate work the merge undoes; the
            // refusal stands without it.
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_gate_canonical_request_unwritten chat={} reason={}\n",
                    self.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        self.collision = Some(forecast);
    }

    fn write_request(&self, forecast: &IncomingMergeForecast) -> Result<()> {
        let directory = self.request_directory(crate::Create::IfMissing)?;
        let mut document = json!({
            "schema": REQUEST_SCHEMA,
            "head": self.head_oid,
            "incoming": forecast.incoming_oid,
            "merged_tree": forecast.merged_tree,
            "conflicts": forecast.conflicts,
            "conflict_count": forecast.conflict_count,
        });
        if let Some(source_label) = self.source_label() {
            document["source_label"] = json!(source_label);
        }
        // Whole or not at all: the gate polls for the name.
        directory.replace(
            file_name(&self.request)?,
            format!("{document}\n").as_bytes(),
        )
    }
}

impl Drop for CanonicalWatch {
    fn drop(&mut self) {
        if !self.request_written && !self.refresh_written {
            return;
        }
        let Ok(directory) = self.request_directory(crate::Create::Never) else {
            return;
        };
        if self.request_written {
            if let Ok(name) = file_name(&self.request) {
                let _ = directory.remove_file(name);
            }
        }
        if self.refresh_written {
            if let Ok(name) = file_name(&self.refresh) {
                let _ = directory.remove_tree(name);
            }
        }
    }
}

fn file_name(path: &Path) -> Result<&std::ffi::OsStr> {
    path.file_name()
        .with_context(|| format!("{} has no file name", path.display()))
}

fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    const ATTEMPT: &str = "0123456789abcdef0123456789abcdef";

    fn watch(worktree: &Path) -> CanonicalWatch {
        let directory = worktree.join(REQUEST_DIRECTORY);
        CanonicalWatch {
            worktree: worktree.to_path_buf(),
            canonical_root: worktree.to_path_buf(),
            base_branch: "main".to_owned(),
            identity: "chat".to_owned(),
            head_oid: "a".repeat(40),
            request: directory.join(format!("{ATTEMPT}.json")),
            measured_oid: None,
            next_observation: seeddesk_core::clock::behaviour(),
            collision: None,
            request_written: false,
            refresh: directory.join(format!("{ATTEMPT}-refresh")),
            offered: 0,
            unanswered: Vec::new(),
            next_answer_look: seeddesk_core::clock::behaviour(),
            refresh_written: false,
        }
    }

    fn forecast() -> IncomingMergeForecast {
        IncomingMergeForecast {
            head_oid: "a".repeat(40),
            incoming_oid: "b".repeat(40),
            source: MergeSource::Canonical,
            conflicts: vec!["src/lib.rs".to_owned()],
            conflict_count: 1,
            merged_tree: "c".repeat(40),
        }
    }

    fn outside(temporary: &Path, name: &str) -> PathBuf {
        let target = temporary.join(name);
        seeddesk_atomic_file::write(&target, "kept").unwrap();
        target
    }

    #[test]
    fn the_request_and_the_offer_replace_links_and_never_write_through_them() {
        let temporary = tempfile::tempdir().unwrap();
        let worktree = temporary.path().join("checkout");
        let mut watched = watch(&worktree);
        fs::create_dir_all(&watched.refresh).unwrap();
        let request_target = outside(temporary.path(), "request");
        let offer_target = outside(temporary.path(), "offer");
        symlink(&request_target, &watched.request).unwrap();
        symlink(&offer_target, watched.refresh.join(REFRESH_OFFER)).unwrap();

        watched.write_request(&forecast()).unwrap();
        watched
            .write_refresh(REFRESH_OFFER, &json!({"sequence": 1}))
            .unwrap();
        for (name, target) in [
            (watched.request.clone(), &request_target),
            (watched.refresh.join(REFRESH_OFFER), &offer_target),
        ] {
            assert_eq!(fs::read_to_string(target).unwrap(), "kept");
            assert!(!fs::symlink_metadata(&name)
                .unwrap()
                .file_type()
                .is_symlink());
        }
        watched.request_written = true;
        drop(watched);
        assert!(fs::read_dir(worktree.join(REQUEST_DIRECTORY))
            .unwrap()
            .next()
            .is_none());
        assert_eq!(fs::read_to_string(&request_target).unwrap(), "kept");
        assert_eq!(fs::read_to_string(&offer_target).unwrap(), "kept");
    }

    #[test]
    fn a_linked_request_folder_is_in_the_way_and_nothing_is_written_outside() {
        let temporary = tempfile::tempdir().unwrap();
        let worktree = temporary.path().join("checkout");
        let elsewhere = temporary.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(worktree.join(".artifacts")).unwrap();
        symlink(&elsewhere, worktree.join(REQUEST_DIRECTORY)).unwrap();
        let mut watched = watch(&worktree);
        let error = watched.write_request(&forecast()).unwrap_err();
        assert!(
            format!("{error:#}").contains(&format!(
                "{} is in the way",
                worktree.join(REQUEST_DIRECTORY).display()
            )),
            "{error:#}"
        );
        assert!(watched
            .write_refresh(REFRESH_OFFER, &json!({"sequence": 1}))
            .is_err());
        watched.request_written = true;
        drop(watched);
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    #[test]
    fn an_answer_is_read_only_from_a_regular_file_and_never_waits_on_a_pipe() {
        let temporary = tempfile::tempdir().unwrap();
        let worktree = temporary.path().join("checkout");
        let mut watched = watch(&worktree);
        fs::create_dir_all(&watched.refresh).unwrap();
        watched.unanswered.push((1, "b".repeat(40)));
        let answer = json!({
            "schema": REFRESH_SCHEMA,
            "sequence": 1,
            "head": "a".repeat(40),
            "incoming": "b".repeat(40),
            "answer": "unaffected",
            "jobs": [],
        });
        let target = temporary.path().join("answer");
        seeddesk_atomic_file::write(&target, answer.to_string()).unwrap();
        symlink(&target, watched.refresh.join(REFRESH_ANSWER)).unwrap();
        assert_eq!(watched.take_answer(), None);

        fs::remove_file(watched.refresh.join(REFRESH_ANSWER)).unwrap();
        let pipe = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(
            watched.refresh.join(REFRESH_ANSWER).as_os_str(),
        ))
        .unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        watched.next_answer_look = seeddesk_core::clock::behaviour();
        assert_eq!(watched.take_answer(), None);

        fs::remove_file(watched.refresh.join(REFRESH_ANSWER)).unwrap();
        seeddesk_atomic_file::write(watched.refresh.join(REFRESH_ANSWER), answer.to_string())
            .unwrap();
        watched.next_answer_look = seeddesk_core::clock::behaviour();
        assert_eq!(
            watched.take_answer(),
            Some(RefreshAnswer {
                sequence: 1,
                incoming: "b".repeat(40),
                merge: false,
                jobs: Vec::new(),
            })
        );
    }
}

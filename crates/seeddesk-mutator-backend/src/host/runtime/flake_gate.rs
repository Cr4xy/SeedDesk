//! Computes what the current revision owes the Flake Gate from `.artifacts/flake-gate/state.json`
//! (`scripts/flake_gate.py`), `SDScheduler` (`gate/flake.rs`), and
//! `WorkspaceAssessment::proposal_base_oid` (`scripts/gate_plan.py` `resolve_base`) plus asset
//! repos.
//! If landed (head == base) nothing is owed; if bases moved, `SDScheduler` replans once off-thread
//! and caches per position while emitting nothing until answered so no stale notice sticks in the
//! transcript.

use super::ChatHostRuntime;
use crate::events::mpsc::{self, Receiver, TryRecvError};
use crate::{
    diagnostic_line,
    gate::{read_flake_projection, FlakeProjection},
    ChatWorkspace, FlakeGateRunWire, FlakeGateWire, TranscriptRecord, WorkspaceAssessment,
};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

/// The projection's operation while a chat's make check makes the Flake Gate
/// runs Mutator's mid-gate merge into it made owed (`scripts/flake_gate.py`,
/// `IN_GATE_OPERATION`).
const IN_GATE_OPERATION: &str = "gate";

/// How long a plan `SDScheduler` could not make stands before the host asks
/// again for the same position.
const FLAKE_REPLAN_RETRY: Duration = Duration::from_secs(60);

/// Where a chat's committed work stands against what it lands on, as its gate
/// measures it: SeedDesk's HEAD and base, and each asset repository
/// worktree's commit and base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlakeGatePosition {
    head: String,
    base: String,
    /// Entries: (name, commit, base).
    assets: Vec<(String, String, Option<String>)>,
}

impl FlakeGatePosition {
    pub fn of(assessment: &WorkspaceAssessment) -> Self {
        Self {
            head: assessment.head_oid.clone(),
            base: assessment.proposal_base_oid.clone(),
            assets: assessment
                .app_work
                .iter()
                .filter_map(|work| {
                    Some((
                        work.repository.clone(),
                        work.head_oid.clone()?,
                        work.base_oid.clone(),
                    ))
                })
                .collect(),
        }
    }

    /// Whether every commit of the chat is in what it lands on: make check
    /// then compares each head with itself and requires no run at all.
    fn landed(&self) -> bool {
        self.base == self.head
            && self
                .assets
                .iter()
                .all(|(_, head, base)| base.as_deref() == Some(head.as_str()))
    }

    fn planned(&self, projection: &FlakeProjection) -> bool {
        projection.base.as_deref() == Some(self.base.as_str())
            && self.assets.iter().all(|(name, _, base)| {
                projection
                    .asset_bases
                    .get(name)
                    .is_some_and(|planned| planned == base)
            })
    }
}

/// The flake keys `make check` requires of a chat's position, each with
/// whether `SDScheduler` holds its five runs (`gate::plan_flake_keys`).
pub type FlakePlanner =
    Arc<dyn Fn(&ChatWorkspace, &str, &str) -> Result<BTreeMap<String, bool>> + Send + Sync>;

type FlakePlanAnswer = Option<BTreeMap<String, bool>>;

/// The plan `SDScheduler` made once a landing moved the chat's bases.
pub struct FlakeReplan {
    pub planner: FlakePlanner,
    /// Inner None marks a retryable planning failure.
    answer: Option<(FlakeGatePosition, FlakePlanAnswer, Instant)>,
    pending: Option<(FlakeGatePosition, Receiver<FlakePlanAnswer>)>,
}

impl Default for FlakeReplan {
    fn default() -> Self {
        Self {
            planner: Arc::new(|workspace, head, base| {
                crate::gate::plan_flake_keys(workspace, head, base)
            }),
            answer: None,
            pending: None,
        }
    }
}

impl FlakeReplan {
    /// Take a plan whose thread finished, whether its position is still the
    /// chat's or not. Answers whether one did.
    fn take_finished(&mut self) -> bool {
        let Some((position, receiver)) = &self.pending else {
            return false;
        };
        let answer = match receiver.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        self.answer = Some((position.clone(), answer, seeddesk_core::clock::behaviour()));
        self.pending = None;
        true
    }

    /// Forget that `SDScheduler` could not plan: nothing asks for it now.
    fn forget_failure(&mut self) {
        if matches!(&self.answer, Some((_, None, _))) {
            self.answer = None;
        }
    }

    pub fn retry_at(&self) -> Option<Instant> {
        match &self.answer {
            Some((_, None, at)) if self.pending.is_none() => Some(*at + FLAKE_REPLAN_RETRY),
            _ => None,
        }
    }

    /// The keys `make check` requires at `position`, starting its plan when
    /// none is known, running or due again. `None` until it is known.
    fn for_position(
        &mut self,
        workspace: &ChatWorkspace,
        identity: &str,
        position: &FlakeGatePosition,
    ) -> Option<&BTreeMap<String, bool>> {
        let now = seeddesk_core::clock::behaviour();
        let known = match &self.answer {
            Some((answered, answer, at)) if answered == position => {
                Some((answer.is_some(), *at + FLAKE_REPLAN_RETRY <= now))
            }
            _ => None,
        };
        let start = match known {
            Some((true, _)) => false,
            Some((false, due)) => due,
            None => true,
        };
        // Serialize planner threads: wait for an obsolete pending plan before starting the next.
        if start && self.pending.is_none() {
            let (sender, receiver) = mpsc::channel();
            let planner = self.planner.clone();
            let workspace = workspace.clone();
            let (head, base) = (position.head.clone(), position.base.clone());
            let chat = identity.to_owned();
            let started = thread::Builder::new()
                .name("mutator-flake-plan".to_owned())
                .spawn(move || {
                    let answer = match planner(&workspace, &head, &base) {
                        Ok(keys) => Some(keys),
                        Err(error) => {
                            let _ = diagnostic_line(format!(
                                "mutator_flake_replan_failed chat={chat} reason={}\n",
                                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                            ));
                            None
                        }
                    };
                    let _ = sender.send(answer);
                });
            match started {
                Ok(_) => self.pending = Some((position.clone(), receiver)),
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_flake_replan_unstarted chat={identity} error={:?}\n",
                        format!("{error:#}")
                    ));
                    self.answer = Some((position.clone(), None, now));
                }
            }
        }
        match &self.answer {
            Some((answered, Some(keys), _)) if answered == position => Some(keys),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn settle(&mut self) {
        if let Some((position, receiver)) = self.pending.take() {
            let answer = receiver.recv().ok().flatten();
            self.answer = Some((position, answer, seeddesk_core::clock::behaviour()));
        }
    }

    #[cfg(test)]
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
}

fn keep_required_rows(projection: &mut FlakeProjection, keys: &BTreeMap<String, bool>) {
    let checks = &mut projection.gate.checks;
    checks.retain(|check| keys.contains_key(&check.fingerprint));
    projection.gate.omitted = keys
        .iter()
        .filter(|(key, established)| {
            !**established && !checks.iter().any(|check| &check.fingerprint == *key)
        })
        .count();
}

impl ChatHostRuntime {
    pub fn poll_flake_gate(&mut self, force: bool) {
        // A plan that finished is shown at once: its thread's answer woke
        // this host.
        let replanned = self.flake_replan.take_finished();
        if !force
            && !replanned
            && seeddesk_core::clock::behaviour_since(self.flake_gate_polled)
                < Duration::from_secs(1)
        {
            return;
        }
        self.flake_gate_polled = seeddesk_core::clock::behaviour();
        let workspace = &self.host.session.workspace;
        let assessment = &self.host.session.workspace_assessment;
        let active = self.host.session.build_broker.active_gate();
        let position = FlakeGatePosition::of(assessment);
        let landed = position.landed();
        // A chat whose every commit landed owes nothing: make check would
        // compare each head with itself. Without a gate of its own running,
        // nothing is read, asked or recorded.
        let projection = (!assessment.dirty && (!landed || active.is_some()))
            .then(|| read_flake_projection(workspace).ok().flatten())
            .flatten()
            .filter(|projection| projection.head == assessment.head_oid);
        // The running attempt's own record is what it requires right now.
        let live = projection.as_ref().is_some_and(|projection| {
            active.as_ref().is_some_and(|active| {
                !projection.attempt.is_empty() && projection.attempt == active.attempt_id
            })
        });
        let mut replan_wanted = false;
        let projection = match projection {
            Some(projection) if live => Some(projection),
            Some(_) if landed => None,
            Some(mut projection)
                if !position.planned(&projection)
                    && (!projection.gate.checks.is_empty() || projection.gate.omitted > 0) =>
            {
                replan_wanted = true;
                self.flake_replan
                    .for_position(workspace, &workspace.identity, &position)
                    .map(|keys| {
                        keep_required_rows(&mut projection, keys);
                        projection
                    })
            }
            projection => projection,
        };
        if !replan_wanted {
            self.flake_replan.forget_failure();
        }
        // make check continues with other jobs after flake runs, so check projection too.
        let running_flake = active.as_ref().filter(|active| {
            active.flake_gate
                || projection.as_ref().is_some_and(|projection| {
                    projection.runs_inside_gate(&active.attempt_id)
                        && projection.gate.running.is_some()
                })
        });
        let mut next = None;
        if let Some(mut projection) = projection {
            let inside_gate = projection.operation == IN_GATE_OPERATION;
            if running_flake.is_some() {
                let done = projection
                    .gate
                    .checks
                    .iter()
                    .filter(|check| check.standing.established())
                    .count() as u32;
                let total = projection.gate.checks.len() as u32;
                let running = projection
                    .gate
                    .running
                    .get_or_insert_with(|| preparing_run(done, total));
                // Zeroed here and filled per snapshot so elapsed time does not trigger change diffs
                // on every poll.
                running.elapsed_millis = 0;
                // Cleared because windows read queue/repetition/finish directly from SDScheduler.
                running.queued = false;
                running.repetition = None;
                running.finish_unix_ms = None;
            } else {
                // Disk state can be stale after a killed runner; clear running unless broker
                // confirms active.
                projection.gate.running = None;
            }
            let kind = if projection.gate.running.is_some() {
                "flake-running"
            } else if projection.operation == "check" && projection.gate.required() {
                "flake-required"
            } else if projection.operation == "run" || inside_gate {
                if projection.gate.required() {
                    "flake-failed"
                } else {
                    "flake-passed"
                }
            } else {
                ""
            };
            let text = if let Some(run) = &projection.gate.running {
                let check = projection
                    .gate
                    .running_check_name()
                    .unwrap_or("preparing the selected tests");
                // Which repetition runs is the attempt's record, which the
                // window shows live; this durable notice names what the Flake
                // Gate's own record says.
                let mut header = format!("Flake Gate · {check}");
                let position = (run.tests_total > 0)
                    .then(|| run.tests_done.saturating_add(1).min(run.tests_total));
                if let Some(position) = position {
                    header.push_str(&format!(" · test {position} of {}", run.tests_total));
                }
                if run.failures == 1 {
                    header.push_str(" · 1 test already failed");
                } else if run.failures > 1 {
                    header.push_str(&format!(" · {} tests already failed", run.failures));
                }
                let detail = match position {
                    Some(position) if run.tests_done < run.tests_total => format!(
                        "Running test {position} of {} ({} already established).",
                        run.tests_total, run.tests_done
                    ),
                    Some(_) => format!(
                        "{} of {} tests established.",
                        run.tests_done, run.tests_total
                    ),
                    None => "Preparing the selected tests.".to_owned(),
                };
                format!("{header}\n\n{detail}")
            } else if kind == "flake-required" {
                format!("Flake Gate required: {} changed tests still need five passing runs or a sign-off.\n\nThe authoritative gate has not started. Run make flake-gate, then run make check again.", projection.gate.remaining())
            } else if inside_gate && kind == "flake-passed" {
                "The Flake Gate runs that Mutator's merge into this gate made necessary passed. The gate goes on with its jobs.".to_owned()
            } else if kind == "flake-exempt" {
                "The Flake Gate is satisfied with exemptions from the initial upgrade. Exempt tests were not established by five repetitions. Run make check to validate this commit.".to_owned()
            } else if kind == "flake-passed" {
                "The Flake Gate is satisfied. A test keeps its runs until its own content changes. Run make check to validate this commit.".to_owned()
            } else {
                let failed = projection
                    .gate
                    .checks
                    .iter()
                    .filter_map(|check| {
                        check
                            .standing
                            .detail_text()
                            .map(|detail| format!("{}: {detail}", check.name))
                    })
                    .take(3)
                    .collect::<Vec<_>>()
                    .join("\n");
                let next = if inside_gate {
                    " This gate stopped before its jobs; run make check again once that is resolved."
                } else {
                    ""
                };
                format!(
                    "The Flake Gate did not finish. Runs that passed are kept; a test whose run failed starts its five again once it is repaired.{next}\n\n{failed}"
                )
            };
            if !kind.is_empty() {
                let attempt = if projection.attempt.is_empty() {
                    projection.head.get(..32).unwrap_or_default()
                } else {
                    &projection.attempt
                };
                let item = format!("authoritative-gate:{attempt}:{kind}");
                let notice = (item.clone(), text.clone());
                if self.flake_gate_notice.as_ref() != Some(&notice)
                    && self.core.apply_and_record(TranscriptRecord::Notice {
                        item,
                        text,
                        at_unix_ms: None,
                    })
                {
                    self.flake_gate_notice = Some(notice);
                }
            }
            next = Some(projection.gate);
        }
        if next.is_none() && active.as_ref().is_some_and(|active| active.flake_gate) {
            next = Some(FlakeGateWire {
                required_repetitions: 5,
                checks: Vec::new(),
                omitted: 0,
                running: Some(preparing_run(0, 0)),
            });
        }
        // Ignore finish_unix_ms in change detection; it drifts with wall clock and would cause
        // self-waking poll loops.
        let changed =
            self.flake_gate.as_ref().map(reported_progress) != next.as_ref().map(reported_progress);
        self.flake_gate = next;
        if changed {
            self.revision = self.revision.wrapping_add(1).max(1);
        }
    }
}

/// What of a Flake Gate is a change worth telling a window about: everything
/// but the readings that move with the clock alone, the time it has been
/// running and the finish the Test Worker Pool estimates from now.
pub(super) fn reported_progress(gate: &FlakeGateWire) -> FlakeGateWire {
    let mut progress = gate.clone();
    if let Some(running) = progress.running.as_mut() {
        running.elapsed_millis = 0;
        running.finish_unix_ms = None;
    }
    progress
}

fn preparing_run(tests_done: u32, tests_total: u32) -> FlakeGateRunWire {
    FlakeGateRunWire {
        elapsed_millis: 0,
        queued: false,
        check: None,
        repetition: None,
        profile: None,
        tests_done,
        tests_total,
        failures: 0,
        finish_unix_ms: None,
    }
}

#[cfg(test)]
mod tests {
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;
    use crate::*;
    use std::time::Duration;

    #[track_caller]
    fn write_flake_state(worktree: &Path, document: &Value) {
        let path = worktree.join(".artifacts/flake-gate/state.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, serde_json::to_vec(document).unwrap()).unwrap();
    }

    /// A commit of the chat's own that has not landed, and its gate's base:
    /// a chat without one owes the Flake Gate nothing.
    #[track_caller]
    fn stand_on_an_unlanded_commit(runtime: &mut super::ChatHostRuntime) -> (String, String) {
        let session = &mut runtime.host.session;
        let worktree = session.workspace.path.clone();
        fs::create_dir_all(worktree.join("tests/vm")).unwrap();
        seeddesk_atomic_file::write(
            worktree.join("tests/vm/one.py"),
            "def test_one():\n    pass\n",
        )
        .unwrap();
        run_git(&worktree, &["add", "-A"]);
        run_git(&worktree, &["commit", "-q", "-m", "change a flagged test"]);
        session.workspace_assessment = session.workspace.inspect().unwrap();
        let assessment = &session.workspace_assessment;
        assert_ne!(assessment.head_oid, assessment.proposal_base_oid);
        (
            assessment.head_oid.clone(),
            assessment.proposal_base_oid.clone(),
        )
    }

    #[test]
    fn flake_projection_updates_one_running_bubble_and_never_replays_a_stale_run() {
        let mut rig = HostTestRig::single_socket(1887, "i-46-09abcdef.sock");
        let active = rig.begin_active_build();
        active.mark_flake_gate();
        let (head, base) = stand_on_an_unlanded_commit(&mut rig.runtime);
        let mut document = json!({"head": head, "base": base, "asset_bases": {},
            "attempt": active.attempt_id, "operation": "run", "required_repetitions": 5,
            "checks": [{"identity": "root:fixture::one", "name": "one", "tier": "root",
                "container": "fixture", "fingerprint": "a".repeat(64), "standing": {"standing": "outstanding"}}],
            "running": {"elapsed_millis": 0, "queued": false, "check": "root:fixture::one",
                "repetition": 1, "tests_done": 0, "tests_total": 1, "failures": 0,
                "finish_unix_ms": 1_725_000_600_000u64}});
        write_flake_state(rig.worktree(), &document);
        rig.runtime.poll_flake_gate(true);
        assert_eq!(
            rig.runtime
                .flake_gate
                .as_ref()
                .unwrap()
                .running_check_name(),
            Some("one")
        );
        // Where the run stands is its attempt's record in SDScheduler, which
        // the window reads itself: the host passes on none of it, whatever
        // the Flake Gate's own record says.
        let run = rig
            .runtime
            .flake_gate
            .as_ref()
            .and_then(|gate| gate.running.clone())
            .unwrap();
        assert_eq!(
            (run.finish_unix_ms, run.repetition, run.queued),
            (None, None, false)
        );
        document["running"]["repetition"] = json!(3);
        write_flake_state(rig.worktree(), &document);
        rig.runtime.poll_flake_gate(true);
        let running: Vec<_> = rig
            .runtime
            .core
            .messages
            .iter()
            .filter(|message| gate_bubble_kind(message) == Some(GateBubbleKind::FlakeRunning))
            .collect();
        assert_eq!(running.len(), 1);
        assert!(
            !running[0].text.contains("run 3 of 5"),
            "{}",
            running[0].text
        );
        assert!(
            running[0].text.contains("test 1 of 1"),
            "{}",
            running[0].text
        );
        assert!(
            running[0]
                .text
                .contains("Running test 1 of 1 (0 already established)."),
            "{}",
            running[0].text
        );
        drop(active);
        rig.runtime.poll_flake_gate(true);
        assert!(rig.runtime.flake_gate.as_ref().unwrap().running.is_none());
        assert!(rig
            .runtime
            .core
            .messages
            .iter()
            .any(|message| gate_bubble_kind(message) == Some(GateBubbleKind::FlakeFailed)));
    }

    #[test]
    fn a_make_check_shows_the_flake_runs_its_merge_made_owed_as_its_own_and_goes_on() {
        let mut rig = HostTestRig::single_with(
            1888,
            "11111111-2222-4333-8444-555555555556",
            "0123456789abcdef0123456789abcdee",
            "i-46-09abcdee.sock",
        );
        // An authoritative gate, never marked as a Flake Gate.
        let active = rig.begin_active_build();
        let (head, base) = stand_on_an_unlanded_commit(&mut rig.runtime);
        let mut document = json!({"head": head, "base": base, "asset_bases": {},
            "attempt": "f".repeat(32), "operation": "gate",
            "required_repetitions": 5,
            "checks": [{"identity": "root:fixture::one", "name": "one", "tier": "root",
                "container": "fixture", "fingerprint": "a".repeat(64), "standing": {"standing": "outstanding"}}],
            "running": {"elapsed_millis": 0, "queued": false, "check": "root:fixture::one",
                "repetition": 2, "tests_done": 0, "tests_total": 1, "failures": 0}});
        write_flake_state(rig.worktree(), &document);
        rig.runtime.poll_flake_gate(true);
        assert!(
            rig.runtime.flake_gate.as_ref().unwrap().running.is_none(),
            "runs another attempt names are not this gate's"
        );
        document["attempt"] = json!(active.attempt_id);
        write_flake_state(rig.worktree(), &document);
        rig.runtime.poll_flake_gate(true);
        assert_eq!(
            rig.runtime
                .flake_gate
                .as_ref()
                .unwrap()
                .running_check_name(),
            Some("one")
        );
        // This gate's own notices: the earlier attempt's runs, never live
        // here, are said as unfinished under that attempt's identity.
        let own = format!("authoritative-gate:{}:", active.attempt_id);
        let notices = |runtime: &super::ChatHostRuntime, kind: GateBubbleKind| -> Vec<String> {
            runtime
                .core
                .messages
                .iter()
                .filter(|message| gate_bubble_kind(message) == Some(kind))
                .filter(|message| {
                    message
                        .item_id
                        .as_deref()
                        .is_some_and(|item| item.starts_with(&own))
                })
                .map(|message| message.text.clone())
                .collect()
        };
        let running = notices(&rig.runtime, GateBubbleKind::FlakeRunning);
        assert_eq!(running.len(), 1);
        assert!(running[0].contains("test 1 of 1"), "{}", running[0]);
        assert!(notices(&rig.runtime, GateBubbleKind::FlakeFailed).is_empty());
        assert!(notices(&rig.runtime, GateBubbleKind::FlakeRequired).is_empty());
        // The runs are done and the gate goes on with its jobs: still the
        // same attempt, but no Flake Gate run is shown as going on.
        document["running"] = Value::Null;
        document["checks"] = json!([]);
        write_flake_state(rig.worktree(), &document);
        rig.runtime.poll_flake_gate(true);
        assert!(rig.runtime.flake_gate.as_ref().unwrap().running.is_none());
        let passed = notices(&rig.runtime, GateBubbleKind::FlakePassed);
        assert_eq!(passed.len(), 1);
        assert!(
            passed[0].contains("The gate goes on with its jobs.")
                && !passed[0].contains("Run make check"),
            "{}",
            passed[0]
        );
        drop(active);
    }

    /// What `make check` requires of a chat now, measured against the base
    /// the gate measures it from, whatever its projection planned earlier.
    mod landed {
        use super::super::ChatHostRuntime;
        use crate::tests_prelude::*;
        use std::sync::{Arc, Mutex};

        /// The planner calls a test saw: each (HEAD, base) it was asked.
        type Calls = Arc<Mutex<Vec<(String, String)>>>;

        struct Chat {
            temporary: TempDir,
            runtime: ChatHostRuntime,
            worktree: PathBuf,
            calls: Calls,
            answer: Answer,
        }

        /// The test names the planner selects, or `None` while it cannot.
        type Answer = Arc<Mutex<Option<Vec<String>>>>;

        fn git(worktree: &Path, arguments: &[&str]) -> String {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(worktree)
                .args(arguments)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {arguments:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        }

        fn key(name: &str) -> String {
            Sha256::digest(name.as_bytes())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        }

        impl Chat {
            fn open(id: u64, planned: Option<&[&str]>) -> Self {
                let (temporary, host, chat) = test_hosted_single_chat(id);
                let mut runtime = test_chat_host_runtime(
                    host,
                    chat,
                    &format!("11111111-2222-4333-8444-{id:012}"),
                    &format!("{id:032x}"),
                    &format!("i-{id}-landed.sock"),
                );
                let worktree = runtime.host.session.workspace.path.clone();
                let calls = Calls::default();
                let answer: Answer = Arc::new(Mutex::new(
                    planned.map(|names| names.iter().map(|name| key(name)).collect()),
                ));
                let (seen, answers) = (calls.clone(), answer.clone());
                runtime.flake_replan.planner = Arc::new(move |_, head, base| {
                    seen.lock()
                        .unwrap()
                        .push((head.to_owned(), base.to_owned()));
                    let keys = answers.lock().unwrap().clone();
                    keys.map(|keys| keys.into_iter().map(|key| (key, false)).collect())
                        .context("SDScheduler is not running")
                });
                Self {
                    temporary,
                    runtime,
                    worktree,
                    calls,
                    answer,
                }
            }

            fn commit(&self, name: &str) -> String {
                fs::create_dir_all(self.worktree.join("tests/vm")).unwrap();
                seeddesk_atomic_file::write(
                    self.worktree.join(format!("tests/vm/{name}.py")),
                    format!("def test_{name}():\n    pass\n"),
                )
                .unwrap();
                git(&self.worktree, &["add", "-A"]);
                git(&self.worktree, &["commit", "-q", "-m", name]);
                self.head()
            }

            fn head(&self) -> String {
                git(&self.worktree, &["rev-parse", "HEAD"])
            }

            fn land(&self, commit: &str) {
                git(&self.worktree, &["update-ref", "refs/heads/main", commit]);
            }

            fn base(&self) -> String {
                git(&self.worktree, &["rev-parse", "main"])
            }

            fn observe(&mut self) {
                self.runtime.host.session.workspace_assessment =
                    self.runtime.host.session.workspace.inspect().unwrap();
            }

            /// The projection make check wrote: one row per changed test,
            /// planned at `head` against `base` (none: before the Flake Gate
            /// recorded it).
            fn project(&self, operation: &str, head: &str, base: Option<&str>, names: &[&str]) {
                let checks = names
                    .iter()
                    .map(|name| {
                        json!({"identity": format!("tests-alpha:tests/vm/{name}.py"),
                            "name": format!("tests/vm/{name}.py"), "tier": "tests-job",
                            "container": "tests-alpha", "fingerprint": key(name),
                            "standing": {"standing": "outstanding"}})
                    })
                    .collect::<Vec<_>>();
                let mut document = json!({"head": head, "attempt": "a".repeat(32),
                    "operation": operation, "required_repetitions": 5, "checks": checks,
                    "running": null});
                if let Some(base) = base {
                    document["base"] = json!(base);
                    document["asset_bases"] = json!({});
                }
                let path = self.worktree.join(".artifacts/flake-gate/state.json");
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                seeddesk_atomic_file::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
            }

            fn poll(&mut self) {
                self.runtime.poll_flake_gate(true);
            }

            fn settle(&mut self) {
                assert!(self.runtime.flake_replan.is_pending(), "a plan is running");
                self.runtime.flake_replan.settle();
                self.poll();
            }

            /// The rows the panel lists and what the status line would count.
            fn owed(&self) -> Option<(Vec<String>, usize)> {
                self.runtime.flake_gate.as_ref().map(|gate| {
                    (
                        gate.checks.iter().map(|check| check.name.clone()).collect(),
                        gate.remaining(),
                    )
                })
            }

            fn required_notices(&self) -> Vec<String> {
                self.runtime
                    .core
                    .messages
                    .iter()
                    .filter(|message| {
                        gate_bubble_kind(message) == Some(GateBubbleKind::FlakeRequired)
                    })
                    .map(|message| message.text.clone())
                    .collect()
            }

            fn plans(&self) -> Vec<(String, String)> {
                self.calls.lock().unwrap().clone()
            }
        }

        fn rows(names: &[&str]) -> Vec<String> {
            names
                .iter()
                .map(|name| format!("tests/vm/{name}.py"))
                .collect()
        }

        /// A chat that has not landed still owes every run SDScheduler does
        /// not hold, and says so once; nothing is planned again.
        #[test]
        fn an_unlanded_chat_owes_the_runs_its_projection_planned() {
            let mut chat = Chat::open(1901, None);
            let base = chat.base();
            let head = chat.commit("alpha");
            chat.observe();
            chat.project("check", &head, Some(&base), &["alpha"]);
            chat.poll();
            assert_eq!(chat.owed(), Some((rows(&["alpha"]), 1)));
            let notices = chat.required_notices();
            assert_eq!(notices.len(), 1);
            assert!(
                notices[0].starts_with("Flake Gate required: 1 changed tests"),
                "{}",
                notices[0]
            );
            chat.poll();
            assert_eq!(chat.required_notices().len(), 1);
            assert!(chat.plans().is_empty(), "nothing moved its base");
        }

        /// Landed chats owe nothing even if SDScheduler holds no runs (no status, mark, row,
        /// notice, or replan).
        /// Also guards legacy projections recorded without bases.
        #[test]
        fn a_landed_chat_owes_nothing_and_writes_no_notice() {
            for recorded in [true, false] {
                let mut chat = Chat::open(if recorded { 1902 } else { 1903 }, None);
                let base = chat.base();
                let head = chat.commit("alpha");
                chat.project(
                    "check",
                    &head,
                    recorded.then_some(base.as_str()),
                    &["alpha"],
                );
                chat.land(&head);
                chat.observe();
                chat.poll();
                assert_eq!(chat.owed(), None);
                assert!(chat.required_notices().is_empty());
                assert!(chat.plans().is_empty(), "a landed chat needs no plan");
            }
        }

        /// Part of the chat landed while it went on: SDScheduler plans once,
        /// off the poll, nothing is said meanwhile, and only the test that
        /// has not landed stays owed. The answer is kept for that position.
        #[test]
        fn a_partial_landing_leaves_only_the_tests_not_yet_landed_owed() {
            let mut chat = Chat::open(1904, Some(&["beta"]));
            let base = chat.base();
            let landed = chat.commit("alpha");
            let head = chat.commit("beta");
            chat.project("check", &head, Some(&base), &["alpha", "beta"]);
            chat.land(&landed);
            chat.observe();
            chat.poll();
            assert_eq!(chat.owed(), None, "nothing is said while SDScheduler plans");
            assert!(chat.required_notices().is_empty());
            chat.settle();
            assert_eq!(chat.plans(), [(head.clone(), landed.clone())]);
            assert_eq!(chat.owed(), Some((rows(&["beta"]), 1)));
            let notices = chat.required_notices();
            assert_eq!(notices.len(), 1);
            assert!(notices[0].starts_with("Flake Gate required: 1 changed tests"));
            for _ in 0..3 {
                chat.poll();
            }
            assert!(!chat.runtime.flake_replan.is_pending());
            assert_eq!(chat.plans().len(), 1, "one plan for one position");
            assert_eq!(chat.owed(), Some((rows(&["beta"]), 1)));
        }

        /// While SDScheduler cannot plan, which rows landed is not known and
        /// nothing is said; it is asked again after a minute, never sooner,
        /// and not at all once the chat owes no answer.
        #[test]
        fn a_moved_base_says_nothing_until_sdscheduler_can_plan_it() {
            seeddesk_test_seal::seal_test!();
            let mut chat = Chat::open(1905, None);
            let clock = crate::hosted_hooks::harness_clock(chat.temporary.path());
            let base = chat.base();
            let landed = chat.commit("alpha");
            let head = chat.commit("beta");
            chat.project("check", &head, Some(&base), &["alpha", "beta"]);
            chat.land(&landed);
            chat.observe();
            chat.poll();
            chat.settle();
            assert_eq!(chat.owed(), None);
            assert!(chat.required_notices().is_empty());
            chat.poll();
            assert_eq!(chat.plans().len(), 1, "the retry is not due yet");
            let retry = chat.runtime.flake_replan.retry_at().unwrap();
            assert!(retry > seeddesk_core::clock::behaviour());
            *chat.answer.lock().unwrap() = Some(vec![key("beta")]);
            clock.advance(super::super::FLAKE_REPLAN_RETRY);
            chat.poll();
            chat.settle();
            assert_eq!(chat.plans().len(), 2);
            assert_eq!(chat.owed(), Some((rows(&["beta"]), 1)));
            assert_eq!(chat.runtime.flake_replan.retry_at(), None);
        }

        /// A failed plan of a chat that has since landed is not asked again,
        /// and leaves no deadline behind for its host to wake on.
        #[test]
        fn a_failed_plan_leaves_no_retry_once_the_chat_landed() {
            let mut chat = Chat::open(1908, None);
            let base = chat.base();
            let landed = chat.commit("alpha");
            let head = chat.commit("beta");
            chat.project("check", &head, Some(&base), &["alpha", "beta"]);
            chat.land(&landed);
            chat.observe();
            chat.poll();
            chat.settle();
            assert!(chat.runtime.flake_replan.retry_at().is_some());
            chat.land(&head);
            chat.observe();
            chat.poll();
            assert_eq!(chat.owed(), None);
            assert_eq!(chat.runtime.flake_replan.retry_at(), None);
            assert_eq!(chat.plans().len(), 1);
        }

        /// New commits after a landing: the old projection names another
        /// HEAD and says nothing; make check's next projection, planned
        /// against the landed base, stands without another plan.
        #[test]
        fn new_commits_after_a_landing_owe_what_their_own_projection_planned() {
            let mut chat = Chat::open(1906, None);
            let base = chat.base();
            let landed = chat.commit("alpha");
            chat.project("check", &landed, Some(&base), &["alpha"]);
            chat.land(&landed);
            let head = chat.commit("beta");
            chat.observe();
            chat.poll();
            assert_eq!(chat.owed(), None);
            assert!(chat.required_notices().is_empty());
            chat.project("check", &head, Some(&landed), &["beta"]);
            chat.poll();
            assert_eq!(chat.owed(), Some((rows(&["beta"]), 1)));
            assert_eq!(chat.required_notices().len(), 1);
            assert!(chat.plans().is_empty());
        }

        /// Guards mid-gate canonical merges where canonical landed the merge commit rather than the
        /// originally submitted commit.
        /// Once the merge lands, the gate's own merge projection owes nothing.
        #[test]
        fn a_landed_mid_gate_merge_owes_nothing() {
            let mut chat = Chat::open(1907, None);
            let base = chat.base();
            let submitted = chat.commit("alpha");
            chat.project("check", &submitted, Some(&base), &["alpha"]);
            let tree = format!("{submitted}^{{tree}}");
            let canonical = git(
                &chat.worktree,
                &["commit-tree", &tree, "-p", &base, "-m", "canonical moved"],
            );
            chat.land(&canonical);
            git(
                &chat.worktree,
                &["merge", "-q", "--no-ff", "--no-edit", &canonical],
            );
            let merged = chat.head();
            chat.observe();
            chat.poll();
            assert_eq!(
                chat.owed(),
                None,
                "the submitted commit's rows name another HEAD"
            );
            chat.project("gate", &merged, Some(&canonical), &["alpha"]);
            chat.poll();
            assert_eq!(chat.owed(), Some((rows(&["alpha"]), 1)));
            chat.land(&merged);
            chat.observe();
            chat.poll();
            assert_eq!(chat.owed(), None);
            assert!(chat.required_notices().is_empty());
            assert!(chat.plans().is_empty());
        }

        /// The same landing seen by a chat still standing on the commit it
        /// submitted: canonical holds that commit through the merge.
        #[test]
        fn a_commit_landed_through_a_mid_gate_merge_owes_nothing() {
            let mut chat = Chat::open(1909, None);
            let base = chat.base();
            let submitted = chat.commit("alpha");
            chat.project("check", &submitted, Some(&base), &["alpha"]);
            let tree = format!("{submitted}^{{tree}}");
            let canonical = git(
                &chat.worktree,
                &["commit-tree", &tree, "-p", &base, "-m", "canonical moved"],
            );
            let merged = git(
                &chat.worktree,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &submitted,
                    "-p",
                    &canonical,
                    "-m",
                    "merge",
                ],
            );
            assert_ne!(merged, submitted);
            chat.land(&merged);
            chat.observe();
            chat.poll();
            assert_eq!(chat.owed(), None);
            assert!(chat.required_notices().is_empty());
            assert!(chat.plans().is_empty());
        }
    }

    /// Runs one host loop turn (deadline, window snapshot poll, and store watch that also catches
    /// the host's own notices and triggers immediate Flake Gate read).
    /// Returns the running gate shown to the window and whether the store watch reported this chat.
    #[track_caller]
    fn look(
        rig: &mut HostTestRig,
        watch: &mut crate::events::store::StoreWatch,
    ) -> (FlakeGateRunWire, bool) {
        rig.runtime.tick();
        let request_id = uuid::Uuid::new_v4().hyphenated().to_string();
        let mut command = snapshot_command();
        if let ChatHostWireCommand::Snapshot { since_revision, .. } = &mut command {
            *since_revision = Some(rig.runtime.revision);
        }
        let reply = rig.answer(&request_id, command);
        let Some(ChatHostWirePayload::Snapshot { snapshot }) = reply.payload else {
            panic!("a window is shown a running gate whole: {reply:?}");
        };
        let running = snapshot.flake_gate.and_then(|gate| gate.running).unwrap();
        let own = watch.take().unwrap().metadata.contains(&rig.identity);
        if own {
            rig.runtime.poll_flake_gate(true);
            rig.runtime.tick();
        }
        (running, own)
    }

    /// Prevents a spin loop because Test Worker Pool sets `finish_unix_ms` relative to the moving
    /// clock while jobs wait.
    /// If counted as a state change, each poll republished the chat and the host's own store notice
    /// woke it to poll again.
    #[test]
    fn a_preparing_flake_gate_publishes_nothing_while_only_the_clock_moves() {
        seeddesk_test_seal::seal_test!();
        let (mut rig, clock) = HostTestRig::single_clocked_with(
            1889,
            "11111111-2222-4333-8444-555555555557",
            "0123456789abcdef0123456789abcded",
            "i-46-09abcded.sock",
        );
        let active = rig.begin_active_build();
        active.mark_flake_gate();
        let mut document = json!({"head": rig.runtime.host.session.workspace_assessment.head_oid,
            "attempt": active.attempt_id, "operation": "run", "required_repetitions": 5,
            "checks": [{"identity": "root:fixture::one", "name": "one", "tier": "root",
                "container": "fixture", "fingerprint": "a".repeat(64), "standing": {"standing": "outstanding"}}],
            "running": {"elapsed_millis": 0, "queued": false, "tests_done": 0, "tests_total": 1,
                "failures": 0, "finish_unix_ms": 1_725_000_000_000u64}});

        // Before its runner wrote anything, and then while its tests wait.
        for planned in [false, true] {
            if planned {
                write_flake_state(rig.worktree(), &document);
            }
            rig.runtime.poll_flake_gate(true);
            rig.runtime.tick();
            let mut watch = crate::events::store::StoreWatch::new(rig.store.clone()).unwrap();
            let revision = rig.runtime.revision;
            for second in 1..=20u64 {
                clock.advance(Duration::from_secs(1));
                let finish = 1_725_000_000_000u64 + second * 1_000;
                if planned {
                    document["running"]["finish_unix_ms"] = json!(finish);
                    document["running"]["elapsed_millis"] = json!(second * 1_000);
                    write_flake_state(rig.worktree(), &document);
                }
                let (running, own) = look(&mut rig, &mut watch);
                assert!(!own, "second {second}: nothing changed to publish");
                assert_eq!(rig.runtime.revision, revision, "second {second}");
                assert!(
                    running.elapsed_millis >= second * 1_000,
                    "a window asking reads the time since the gate began"
                );
                assert_eq!(
                    running.finish_unix_ms, None,
                    "the finish is the attempt's record, which a window reads itself"
                );
            }
        }

        // Real progress is news once: its own notice wakes the host, which
        // then finds nothing more to say.
        let mut watch = crate::events::store::StoreWatch::new(rig.store.clone()).unwrap();
        let revision = rig.runtime.revision;
        document["running"]["check"] = json!("root:fixture::one");
        document["running"]["repetition"] = json!(1);
        write_flake_state(rig.worktree(), &document);
        rig.runtime.poll_flake_gate(true);
        assert_ne!(rig.runtime.revision, revision);
        assert!(look(&mut rig, &mut watch).1);
        let revision = rig.runtime.revision;
        assert!(!look(&mut rig, &mut watch).1);
        assert_eq!(rig.runtime.revision, revision);
        drop(active);
    }
}

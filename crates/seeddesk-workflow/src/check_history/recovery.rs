//! Recover observations after the coordinator was killed before writing its
//! summary. Read only this attempt's bounded trace; never execute checkout
//! code, alter its evidence, or turn recovery into an acceptance decision.

use std::collections::VecDeque;

use super::jobs::JobTrace;
use super::*;

// The trace writer's bounds. Recovery consumes complete records in the prefix
// that fits, including when a forced stop tore the final append, and a build's
// records take the same prefix as it grows.
pub(super) const MAX_TRACE_BYTES: u64 = 32 * 1024 * 1024;
pub(super) const MAX_EVENT_BYTES: usize = 4096;
const MAX_DEPTH: usize = 64;
const MAX_QUALIFICATION: usize = 1024;
const QUALIFICATION_SPAN: &str = "admission qualification";

struct Node {
    parent: String,
    name: String,
}

struct Execution {
    check: String,
    repetition: Option<u64>,
}

struct QualificationVerdict {
    verdict: String,
    at: f64,
    attempted: Option<u64>,
    passed: Option<u64>,
}

struct Replay {
    observed: Observed,
    origin: f64,
    last: f64,
    nodes: BTreeMap<String, Node>,
    running: BTreeMap<String, VecDeque<Execution>>,
    executed: BTreeSet<String>,
    failed_nodes: BTreeMap<String, f64>,
    failed_below: BTreeSet<String>,
    selected: BTreeMap<String, String>,
    verdicts: BTreeMap<String, QualificationVerdict>,
    jobs: JobTrace,
}

pub(super) fn read(worktree: &Path, attempt: &str) -> Observation {
    let file = match crate::gate_outputs::open(worktree, &crate::gate_outputs::events(attempt)) {
        Ok((file, _)) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Observation::Absent,
        Err(error) if error.kind() == ErrorKind::InvalidInput => {
            return Observation::Invalid("trace is not a regular file");
        }
        Err(_) => return Observation::Invalid("unreadable trace"),
    };
    let mut bytes = Vec::new();
    if file.take(MAX_TRACE_BYTES).read_to_end(&mut bytes).is_err() {
        return Observation::Invalid("unreadable trace");
    }
    replay(&bytes, attempt)
}

fn replay(bytes: &[u8], attempt: &str) -> Observation {
    let mut replay = None;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        if line.last() != Some(&b'\n') || line.len() > MAX_EVENT_BYTES {
            continue;
        }
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(at) = event["at"].as_f64().filter(|at| at.is_finite()) else {
            continue;
        };
        if replay.is_none() {
            if event["event"] != "start" || event["key"] != "gate" {
                return Observation::Invalid("trace has no gate start");
            }
            replay = Some(Replay::new(attempt, at));
        }
        if let Some(replay) = &mut replay {
            replay.observe(&event, at);
        }
    }
    let Some(replay) = replay else {
        return Observation::Absent;
    };
    let mut observed = replay.finish();
    match validate_observation(&mut observed, attempt) {
        Ok(()) => Observation::Valid(Box::new(observed)),
        Err(problem) => Observation::Invalid(problem),
    }
}

impl Replay {
    fn new(attempt: &str, origin: f64) -> Self {
        Self {
            observed: Observed {
                schema: SCHEMA,
                attempt: attempt.to_owned(),
                exit_status: None,
                signal: None,
                complete: false,
                recovered_from_trace: true,
                scope: None,
                resumed: false,
                executed: Vec::new(),
                skipped: 0,
                unidentified: 0,
                failures: Vec::new(),
                failures_dropped: 0,
                failed_steps: Vec::new(),
                qualification: None,
                host: ObservedHost {
                    oom_kills: None,
                    free_bytes: None,
                    unavailable: None,
                },
                durations: None,
                jobs: None,
                estimates: None,
            },
            origin,
            last: origin,
            nodes: BTreeMap::new(),
            running: BTreeMap::new(),
            executed: BTreeSet::new(),
            failed_nodes: BTreeMap::new(),
            failed_below: BTreeSet::new(),
            selected: BTreeMap::new(),
            verdicts: BTreeMap::new(),
            jobs: JobTrace::default(),
        }
    }

    fn observe(&mut self, event: &Value, at: f64) {
        self.last = self.last.max(at);
        match event["event"].as_str().unwrap_or_default() {
            "qualification_plan" => {
                self.observed.qualification = Some(ObservedQualification {
                    comparison: event["comparison"]
                        .as_str()
                        .filter(|value| COMPARISONS.contains(value))
                        .unwrap_or("other")
                        .to_owned(),
                    repairs: event["repairs"] == true,
                    selected: BTreeMap::new(),
                    verdicts: BTreeMap::new(),
                });
            }
            "qualification_selected" if self.selected.len() < MAX_QUALIFICATION => {
                if let Some(check) = event["check"]
                    .as_str()
                    .filter(|check| valid_identity(check))
                {
                    let reason = event["reason"]
                        .as_str()
                        .filter(|reason| SELECTION_REASONS.contains(reason))
                        .unwrap_or("other");
                    self.selected.insert(check.to_owned(), reason.to_owned());
                }
            }
            "qualification_outcome" if self.verdicts.len() < MAX_QUALIFICATION => {
                if let (Some(check), Some(verdict)) = (
                    event["check"]
                        .as_str()
                        .filter(|check| valid_identity(check)),
                    event["verdict"]
                        .as_str()
                        .filter(|verdict| VERDICTS.contains(verdict)),
                ) {
                    self.verdicts.insert(
                        check.to_owned(),
                        QualificationVerdict {
                            verdict: verdict.to_owned(),
                            at,
                            attempted: event["attempted"].as_u64(),
                            passed: event["passed"].as_u64(),
                        },
                    );
                }
            }
            "host_unavailable" => {
                if self.observed.host.unavailable.is_none() {
                    self.observed.host.unavailable = event["reason"]
                        .as_str()
                        .filter(|reason| HOST_UNAVAILABLE.contains(reason))
                        .map(str::to_owned);
                }
            }
            "reused" if event["resumed"] != false => self.observed.resumed = true,
            "job_plan" | "job_planned" | "job_started" | "job_finished" | "job_measured"
            | "job_vm_run" => {
                self.jobs.observe(event);
            }
            "start" => {
                let Some(key) = event["key"].as_str() else {
                    return;
                };
                if let (Some(parent), Some(name)) =
                    (event["parent"].as_str(), event["name"].as_str())
                {
                    self.nodes.insert(
                        key.to_owned(),
                        Node {
                            parent: parent.to_owned(),
                            name: name.to_owned(),
                        },
                    );
                }
                if let Some(check) = event["check"]
                    .as_str()
                    .filter(|check| valid_identity(check))
                {
                    self.running
                        .entry(key.to_owned())
                        .or_default()
                        .push_back(Execution {
                            check: check.to_owned(),
                            repetition: event["repetition"].as_u64(),
                        });
                } else if event["kind"] == "tests"
                    && event["parent"]
                        .as_str()
                        .and_then(|parent| self.nodes.get(parent))
                        .is_some_and(|parent| parent.name.starts_with("Rust tests "))
                {
                    self.observed.unidentified += 1;
                }
            }
            "finish" => {
                let Some(key) = event["key"].as_str() else {
                    return;
                };
                let execution = self.running.get_mut(key).and_then(VecDeque::pop_front);
                if self.running.get(key).is_some_and(VecDeque::is_empty) {
                    self.running.remove(key);
                }
                if let Some(execution) = execution {
                    let outcome = event["outcome"]
                        .as_str()
                        .filter(|outcome| {
                            ["passed", "failed", "skipped", "interrupted"].contains(outcome)
                        })
                        .unwrap_or(if event["success"] == true {
                            "passed"
                        } else {
                            "failed"
                        });
                    self.ended(key, execution, outcome, at);
                } else if event["success"] == false {
                    self.failed_nodes.entry(key.to_owned()).or_insert(at);
                    self.fails_parent(key);
                }
            }
            _ => {}
        }
    }

    fn ancestors(&self, key: &str) -> Vec<&Node> {
        let mut chain = Vec::new();
        let mut parent = self.nodes.get(key).map(|node| node.parent.as_str());
        while let Some(key) = parent.filter(|key| *key != "gate") {
            if chain.len() == MAX_DEPTH {
                break;
            }
            let Some(node) = self.nodes.get(key) else {
                break;
            };
            chain.push(node);
            parent = Some(&node.parent);
        }
        chain
    }

    fn in_qualification(&self, key: &str) -> bool {
        self.nodes
            .get(key)
            .into_iter()
            .chain(self.ancestors(key))
            .any(|node| node.name.starts_with(QUALIFICATION_SPAN))
    }

    fn lane(&self, key: &str, including: bool) -> String {
        let mut chain = self.ancestors(key);
        chain.reverse();
        if including {
            chain.extend(self.nodes.get(key));
        }
        let text = chain
            .iter()
            .map(|node| lane_name(&node.name))
            .collect::<Vec<_>>()
            .join(" > ");
        text.chars()
            .filter(|character| character.is_ascii() && (' '..='~').contains(character))
            .map(|character| {
                if matches!(character, '/' | '\\') {
                    '_'
                } else {
                    character
                }
            })
            .take(MAX_LANE_BYTES)
            .collect()
    }

    fn fails_parent(&mut self, key: &str) {
        if let Some(node) = self.nodes.get(key) {
            self.failed_below.insert(node.parent.clone());
        }
    }

    fn ended(&mut self, key: &str, execution: Execution, outcome: &str, at: f64) {
        if OUTCOMES.contains(&outcome) {
            self.fails_parent(key);
        }
        if self.in_qualification(key) {
            return;
        }
        if outcome == "skipped" {
            self.observed.skipped += 1;
            return;
        }
        self.executed.insert(execution.check.clone());
        if OUTCOMES.contains(&outcome) {
            self.failure(ObservedFailure {
                check: execution.check,
                outcome: outcome.to_owned(),
                lane: self.lane(key, false),
                qualification: false,
                repetition: execution.repetition,
                attempted: None,
                passed: None,
                changed_in_range: None,
                offset_seconds: self.offset(at),
            });
        }
    }

    fn failure(&mut self, failure: ObservedFailure) {
        if self.observed.failures.len() < MAX_FAILURES {
            self.observed.failures.push(failure);
        } else {
            self.observed.failures_dropped += 1;
        }
    }

    fn offset(&self, at: f64) -> f64 {
        ((at - self.origin).max(0.0) * 1000.0).round() / 1000.0
    }

    fn finish(mut self) -> Observed {
        for (key, executions) in std::mem::take(&mut self.running) {
            for execution in executions {
                self.ended(&key, execution, "interrupted", self.last);
            }
        }
        if let Some(qualification) = &mut self.observed.qualification {
            qualification.selected = SELECTION_REASONS
                .iter()
                .map(|reason| {
                    (
                        (*reason).to_owned(),
                        self.selected
                            .values()
                            .filter(|value| value == reason)
                            .count() as u64,
                    )
                })
                .collect();
            qualification.verdicts = VERDICTS
                .iter()
                .map(|verdict| {
                    (
                        (*verdict).to_owned(),
                        self.verdicts
                            .values()
                            .filter(|value| value.verdict == *verdict)
                            .count() as u64,
                    )
                })
                .collect();
        }
        for (check, verdict) in std::mem::take(&mut self.verdicts) {
            if verdict.verdict == "failed" {
                self.failure(ObservedFailure {
                    check,
                    outcome: "failed".to_owned(),
                    lane: QUALIFICATION_SPAN.to_owned(),
                    qualification: true,
                    repetition: None,
                    attempted: verdict.attempted,
                    passed: verdict.passed,
                    changed_in_range: None,
                    offset_seconds: self.offset(verdict.at),
                });
            }
        }
        self.observed
            .failures
            .sort_by(|a, b| a.offset_seconds.total_cmp(&b.offset_seconds));
        for failure in &mut self.observed.failures {
            failure.changed_in_range = self.observed.qualification.as_ref().map(|_| {
                self.selected
                    .get(&failure.check)
                    .is_some_and(|reason| matches!(reason.as_str(), "new" | "changed"))
            });
        }
        let mut steps = self
            .failed_nodes
            .iter()
            .filter(|(key, _)| !self.failed_below.contains(*key) && !self.in_qualification(key))
            .collect::<Vec<_>>();
        steps.sort_by(|(a_key, a_at), (b_key, b_at)| a_at.total_cmp(b_at).then(a_key.cmp(b_key)));
        self.observed.failed_steps = steps
            .into_iter()
            .take(MAX_FAILED_STEPS)
            .map(|(key, _)| self.lane(key, true))
            .collect();
        self.observed.executed = self.executed.into_iter().collect();
        if !self.jobs.is_empty() {
            self.observed.jobs = Some(self.jobs.finish());
        }
        self.observed
    }
}

fn lane_name(name: &str) -> &str {
    if let Some((operation, digest)) = name.rsplit_once(' ') {
        if operation.strip_prefix("Cargo ").is_some_and(|verb| {
            !verb.is_empty() && verb.bytes().all(|byte| byte.is_ascii_lowercase())
        }) && digest.len() == 16
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return operation;
        }
    }
    name
}

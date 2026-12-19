//! A job gate's Test Jobs as its trace tells them: which it planned and why,
//! which started, what each cost besides time, and how each ended.
//!
//! `scripts/test_job_gate.py` emits one bounded event for each of these
//! (`job_plan`, `job_planned`, `job_started`, `job_measured`, `job_vm_run`,
//! `job_finished`), and `scripts/check_observation.py` reads them into the
//! summary a coordinated gate leaves. Two readers here take the same events:
//! the recovery of a summary a forced stop prevented ([`super::recovery`]),
//! which replays a whole trace, and the records of a build of an app
//! repository's apps ([`super::builds`]), written as its trace grows. Every
//! value is validated as the summary's would be; an event that names no
//! planned job, or a value that is not valid, is left out.

use super::*;

/// The jobs a trace has told of so far, in the order they were planned.
#[derive(Default)]
pub(super) struct JobTrace {
    jobs: Vec<ObservedJob>,
    /// Started and not finished since.
    started: BTreeSet<String>,
    dropped: u64,
    proven_earlier: Option<u64>,
}

/// What one event did to one planned job, by its place in the plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Moved {
    Started(usize),
    Finished(usize),
}

impl JobTrace {
    pub(super) fn observe(&mut self, event: &Value) -> Option<Moved> {
        match event["event"].as_str()? {
            "job_plan" => {
                if let Some(proven) = event["proven_earlier"]
                    .as_u64()
                    .filter(|proven| *proven <= MAX_JOBS as u64)
                {
                    self.proven_earlier = Some(proven);
                }
                None
            }
            "job_planned" => {
                self.planned(event);
                None
            }
            "job_started" => self.moved(event, false),
            "job_finished" => self.moved(event, true),
            "job_measured" => {
                self.measured(event);
                None
            }
            "job_vm_run" => {
                self.vm_run(event);
                None
            }
            _ => None,
        }
    }

    pub(super) fn job(&self, index: usize) -> &ObservedJob {
        &self.jobs[index]
    }

    /// Every planned job with its place in the plan, and whether it started
    /// without finishing.
    pub(super) fn planned_jobs(&self) -> impl Iterator<Item = (usize, &ObservedJob, bool)> {
        self.jobs
            .iter()
            .enumerate()
            .map(|(index, job)| (index, job, self.started.contains(&job.job)))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.jobs.is_empty() && self.proven_earlier.is_none()
    }

    /// The jobs as a summary keeps them: a job that started and never
    /// finished had its process stopped under it, and is interrupted.
    pub(super) fn finish(mut self) -> ObservedJobs {
        for job in &mut self.jobs {
            if self.started.contains(&job.job) {
                job.outcome = "interrupted".to_owned();
            }
        }
        ObservedJobs {
            proven_earlier: self.proven_earlier.unwrap_or(0),
            ran: self.jobs,
            dropped: self.dropped,
        }
    }

    /// One `job_planned` event, as `scripts/check_observation.py` reads it.
    fn planned(&mut self, event: &Value) {
        let (Some(job), Some(kind)) = (
            event["job"].as_str().filter(|job| valid_job(job)),
            event["kind"]
                .as_str()
                .filter(|kind| JOB_KINDS.contains(kind)),
        ) else {
            return;
        };
        let index = match self.jobs.iter().position(|planned| planned.job == job) {
            Some(index) => index,
            None if self.jobs.len() >= MAX_JOBS => {
                self.dropped += 1;
                return;
            }
            None => {
                self.jobs.push(ObservedJob {
                    job: job.to_owned(),
                    kind: kind.to_owned(),
                    outcome: "not-run".to_owned(),
                    seconds: None,
                    reasons: Vec::new(),
                    reasons_dropped: 0,
                    memory_peak_bytes: None,
                    io: None,
                    vm_runs: Vec::new(),
                    vm_runs_dropped: 0,
                    restored: None,
                });
                self.jobs.len() - 1
            }
        };
        let entry = &mut self.jobs[index];
        let mut dropped = event["reasons_dropped"].as_u64().unwrap_or(0);
        for document in event["reasons"].as_array().into_iter().flatten() {
            let reason = serde_json::from_value::<ObservedReason>(document.clone())
                .ok()
                .filter(valid_reason);
            match reason {
                Some(reason) if entry.reasons.len() < MAX_REASONS => {
                    if !entry.reasons.contains(&reason) {
                        entry.reasons.push(reason);
                    }
                }
                _ => dropped += 1,
            }
        }
        entry.reasons_dropped = entry.reasons_dropped.saturating_add(dropped);
        entry.outcome = "not-run".to_owned();
        // Measured afresh by the run this planning leads to.
        entry.memory_peak_bytes = None;
        entry.io = None;
        entry.vm_runs.clear();
        entry.vm_runs_dropped = 0;
        entry.restored = None;
        self.started.remove(job);
    }

    fn measured(&mut self, event: &Value) {
        let Some(entry) = self.entry(event) else {
            return;
        };
        entry.memory_peak_bytes = event["memory_peak_bytes"].as_u64().filter(|peak| *peak > 0);
        entry.restored = event["restored"].as_bool();
        entry.io = serde_json::from_value::<ObservedIo>(event["io"].clone())
            .ok()
            .filter(|io| *io != ObservedIo::default());
        entry.vm_runs_dropped = entry
            .vm_runs_dropped
            .saturating_add(event["vm_runs_dropped"].as_u64().unwrap_or(0));
    }

    fn vm_run(&mut self, event: &Value) {
        let Some(entry) = self.entry(event) else {
            return;
        };
        match serde_json::from_value::<ObservedVmRun>(event["run"].clone())
            .ok()
            .filter(valid_vm_run)
        {
            Some(run) if entry.vm_runs.len() < MAX_VM_RUNS => entry.vm_runs.push(run),
            _ => entry.vm_runs_dropped = entry.vm_runs_dropped.saturating_add(1),
        }
    }

    fn moved(&mut self, event: &Value, finished: bool) -> Option<Moved> {
        let job = event["job"].as_str()?;
        let index = self.jobs.iter().position(|planned| planned.job == job)?;
        if !finished {
            self.started.insert(job.to_owned());
            return Some(Moved::Started(index));
        }
        let outcome = event["outcome"]
            .as_str()
            .filter(|outcome| JOB_OUTCOMES.contains(outcome))?;
        let entry = &mut self.jobs[index];
        entry.outcome = outcome.to_owned();
        if let Some(seconds) = event["seconds"]
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        {
            entry.seconds = Some(seconds);
        }
        self.started.remove(job);
        Some(Moved::Finished(index))
    }

    fn entry(&mut self, event: &Value) -> Option<&mut ObservedJob> {
        let job = event["job"].as_str()?;
        self.jobs.iter_mut().find(|planned| planned.job == job)
    }
}

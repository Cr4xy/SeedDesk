//! The Mutator's builds of asset repositories' apps, recorded as they go.
//!
//! A build (`crates/seeddesk-mutator-backend/src/asset_repositories/builder.rs`) is not
//! a gate: it accepts nothing, and it waits in the Test Worker Pool for as
//! long as the classes ahead of it keep asking. Its records are therefore written
//! while it runs, so a chat reading the history can tell a build waiting for
//! the pool from one compiling, and see which of its jobs earlier gates had
//! already proved. Every record names the source [`BUILD_SOURCE`], the
//! repository, and the run `app-repository-build:<attempt>`:
//!
//! - `started`, as the build starts: the SeedDesk commit the apps are built
//!   against, the clone's commit that is built, and why it is built;
//! - `job-started`, as each job starts;
//! - `job`, as each job ends, shaped like a gate's job record, its reasons
//!   naming the apps the job serves (`installation`); a job an earlier gate
//!   proved ends `proven` the moment the build plans;
//! - `run`, as the build ends: its verdict, its jobs counted as a gate's are,
//!   what became of its result, and, for a build that wrote none, why
//!   (`reason`, at most [`MAX_REASON_BYTES`]): what the build script said
//!   when it stopped, or its exit status and the end of what it printed. The
//!   build's log is overwritten by the repository's next build, and this
//!   record is what keeps the cause.
//!
//! The build script runs sandboxed, so it only emits the job gate's own trace
//! events ([`super::jobs`]) into a trace in the builder's checkout; the
//! builder reads them as they come, outside every sandbox, and writes the
//! records here. Each record is filed under the UTC month it was written in.
//! A `started` build without a `run` record either still runs or ended with
//! the guardian that ran it; a later `started` record of the same repository
//! supersedes it.

use seeddesk_asset_repositories::RepositoryName;

use super::jobs::{JobTrace, Moved};
use super::recovery::{MAX_EVENT_BYTES, MAX_TRACE_BYTES};
use super::*;

pub const BUILD_SOURCE: &str = "app-repository-build";
const READ_CHUNK: usize = 64 * 1024;
pub const MAX_REASON_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildReason<'a> {
    /// Nothing was handed over for the repository before.
    FirstBuild,
    /// Canonical SeedDesk moved on from the commit the last handover was
    /// built against.
    SeedDeskMoved { from: &'a str },
    /// The clone's checked-out commit moved on from the one the last
    /// handover was built from.
    RepositoryMoved { from: &'a str },
    /// The clone held changes nobody committed when it was last handed over,
    /// and holds none now.
    RepositoryCleaned,
    /// The last build of these same commits came to no verdict; beside
    /// whatever moved since the last handover.
    Retry,
}

impl BuildReason<'_> {
    fn document(&self) -> Value {
        match self {
            Self::FirstBuild => json!({"kind": "first-build"}),
            Self::SeedDeskMoved { from } => json!({"kind": "seeddesk-moved", "from": from}),
            Self::RepositoryMoved { from } => json!({"kind": "repository-moved", "from": from}),
            Self::RepositoryCleaned => json!({"kind": "repository-cleaned"}),
            Self::Retry => json!({"kind": "retry"}),
        }
    }

    fn valid(&self) -> bool {
        match self {
            Self::SeedDeskMoved { from } | Self::RepositoryMoved { from } => {
                valid_object_name(from)
            }
            _ => true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BuildStart<'a> {
    pub attempt: &'a str,
    pub repository: &'a RepositoryName,
    /// Canonical SeedDesk's commit, which the apps are built against.
    pub commit: &'a str,
    pub repository_commit: &'a str,
    pub reasons: &'a [BuildReason<'a>],
    pub started_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handover {
    /// The installer took it: SeedDesk's user layer holds what of it can be
    /// installed.
    Settled,
    /// The installer kept it, and installs it once SeedDesk can take it.
    Waiting,
    /// The installer could not keep it, so it is built again later.
    Unkept,
    /// The installer refused it: the repository left the list, or the build
    /// is one it can never take.
    Refused,
    /// The clone moved while it was built, so it was thrown away and the
    /// commit it moved to is built instead.
    Discarded,
}

impl Handover {
    fn as_str(self) -> &'static str {
        match self {
            Self::Settled => "settled",
            Self::Waiting => "waiting",
            Self::Unkept => "unkept",
            Self::Refused => "refused",
            Self::Discarded => "discarded",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BuildEnd<'a> {
    /// `Passed` when every app built, `Failed` when the build or one of its
    /// apps did not, `Error` when it wrote no result, `Interrupted` when the
    /// guardian running it stopped.
    pub verdict: Verdict,
    pub handover: Option<Handover>,
    pub reason: Option<&'a str>,
    pub ended_unix_ms: u64,
}

pub struct BuildRecorder {
    directory: PathBuf,
    run: String,
    attempt: String,
    repository: String,
    commit: String,
    repository_commit: String,
    started_unix_ms: u64,
    trace: File,
    /// How much of the trace was read, and the line it was in the middle of:
    /// a line that cannot fit one event is skipped to its end.
    read: u64,
    partial: Vec<u8>,
    overlong: bool,
    jobs: JobTrace,
    /// The planned jobs whose `job` record is written: one each.
    recorded: BTreeSet<usize>,
}

impl BuildRecorder {
    /// Record that the build `start` describes starts, and follow the trace
    /// at `trace`, which the build writes and which exists already.
    pub fn start(
        shared_state_directory: &Path,
        start: &BuildStart<'_>,
        trace: &Path,
    ) -> Result<Self> {
        ensure!(
            valid_attempt(start.attempt),
            "a build's records need a valid attempt identity"
        );
        ensure!(
            valid_object_name(start.commit) && valid_object_name(start.repository_commit),
            "a build's records need exact commits"
        );
        ensure!(
            start.reasons.iter().all(BuildReason::valid),
            "a build's reasons name exact commits"
        );
        #[allow(clippy::disallowed_methods)]
        // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(trace)
            .with_context(|| format!("open the build's trace {}", trace.display()))?;
        ensure!(
            file.metadata()?.is_file(),
            "the build's trace {} is not a regular file",
            trace.display()
        );
        let recorder = Self {
            directory: history_directory(shared_state_directory)?,
            run: format!("{BUILD_SOURCE}:{}", start.attempt),
            attempt: start.attempt.to_owned(),
            repository: start.repository.as_str().to_owned(),
            commit: start.commit.to_owned(),
            repository_commit: start.repository_commit.to_owned(),
            started_unix_ms: start.started_unix_ms,
            trace: file,
            read: 0,
            partial: Vec::new(),
            overlong: false,
            jobs: JobTrace::default(),
            recorded: BTreeSet::new(),
        };
        let started = recorder.record(
            "started",
            json!({
                "repository_commit": recorder.repository_commit,
                "reasons": start.reasons.iter().map(BuildReason::document).collect::<Vec<_>>(),
                "started_unix_ms": start.started_unix_ms,
            }),
        );
        recorder.append(start.started_unix_ms, &[encode(&started)?])?;
        Ok(recorder)
    }

    pub fn observe(&mut self, now_unix_ms: u64) -> Result<()> {
        let events = self.read_events()?;
        let mut lines = Vec::new();
        for event in events {
            match self.jobs.observe(&event) {
                Some(Moved::Started(index)) => {
                    let job = self.jobs.job(index);
                    lines.push(encode(&self.record(
                        "job-started",
                        json!({
                            "sequence": index,
                            "job": job.job,
                            "kind": job.kind,
                            "started_unix_ms": now_unix_ms,
                        }),
                    ))?);
                }
                Some(Moved::Finished(index)) if self.recorded.insert(index) => {
                    lines.push(self.job_line(index, None, now_unix_ms)?);
                }
                _ => {}
            }
        }
        self.append(now_unix_ms, &lines)
    }

    /// Record how the build ended: whatever its trace still says, a `job`
    /// record for every planned job that has none — `interrupted` when it
    /// started, `not-run` when it never did — and the `run` record.
    pub fn end(mut self, end: &BuildEnd<'_>) -> Result<()> {
        // A trace that cannot be read any further still leaves every planned
        // job its record and the build its end.
        let observed = self.observe(end.ended_unix_ms);
        let unrecorded = self
            .jobs
            .planned_jobs()
            .filter(|(index, _, _)| !self.recorded.contains(index))
            .map(|(index, _, started)| (index, if started { "interrupted" } else { "not-run" }))
            .collect::<Vec<_>>();
        let mut lines = Vec::new();
        for (index, outcome) in unrecorded {
            lines.push(self.job_line(index, Some(outcome), end.ended_unix_ms)?);
        }
        let jobs = (!self.jobs.is_empty()).then(|| std::mem::take(&mut self.jobs).finish());
        lines.push(encode(&self.record(
            "run",
            json!({
                "repository_commit": self.repository_commit,
                "jobs": jobs.as_ref().map(job_summary),
                "started_unix_ms": self.started_unix_ms,
                "ended_unix_ms": end.ended_unix_ms,
                "verdict": end.verdict.as_str(),
                "handover": end.handover.map(Handover::as_str),
                "reason": end.reason.map(bounded_reason),
            }),
        ))?);
        self.append(end.ended_unix_ms, &lines)?;
        observed
    }

    fn record(&self, kind: &str, fields: Value) -> Value {
        let mut record = json!({
            "schema": SCHEMA,
            "record": kind,
            "run": self.run,
            "source": BUILD_SOURCE,
            "repository": self.repository,
            "attempt": self.attempt,
            "commit": self.commit,
        });
        if let (Some(record), Value::Object(fields)) = (record.as_object_mut(), fields) {
            record.extend(fields);
        }
        record
    }

    fn job_line(&self, index: usize, outcome: Option<&str>, ended_unix_ms: u64) -> Result<Vec<u8>> {
        let job = self.jobs.job(index);
        job_line(job, |vm_runs, dropped| {
            self.record(
                "job",
                json!({
                    "sequence": index,
                    "job": job.job,
                    "kind": job.kind,
                    "outcome": outcome.unwrap_or(job.outcome.as_str()),
                    "seconds": job.seconds,
                    "memory_peak_bytes": job.memory_peak_bytes,
                    "io": job.io,
                    "vm_runs": vm_runs,
                    "vm_runs_dropped": dropped,
                    "restored": job.restored,
                    "reasons": job.reasons,
                    "reasons_dropped": job.reasons_dropped,
                    "ended_unix_ms": ended_unix_ms,
                }),
            )
        })
    }

    fn append(&self, now_unix_ms: u64, lines: &[Vec<u8>]) -> Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        append(&self.directory.join(month_file(now_unix_ms)), lines)
    }

    fn read_events(&mut self) -> Result<Vec<Value>> {
        let mut events = Vec::new();
        let mut buffer = vec![0_u8; READ_CHUNK];
        while self.read < MAX_TRACE_BYTES {
            let room = usize::try_from(MAX_TRACE_BYTES - self.read)
                .unwrap_or(usize::MAX)
                .min(buffer.len());
            let count = match self.trace.read(&mut buffer[..room]) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error).context("read the build's trace"),
            };
            self.read += count as u64;
            let mut rest = &buffer[..count];
            while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
                let line = &rest[..end];
                rest = &rest[end + 1..];
                if std::mem::take(&mut self.overlong) {
                    continue;
                }
                self.partial.extend_from_slice(line);
                if self.partial.len() < MAX_EVENT_BYTES {
                    if let Ok(event) = serde_json::from_slice::<Value>(&self.partial) {
                        events.push(event);
                    }
                }
                self.partial.clear();
            }
            if !self.overlong {
                self.partial.extend_from_slice(rest);
                if self.partial.len() >= MAX_EVENT_BYTES {
                    self.partial.clear();
                    self.overlong = true;
                }
            }
        }
        Ok(events)
    }
}

fn bounded_reason(reason: &str) -> String {
    const CUT: &str = " …";
    if reason.len() <= MAX_REASON_BYTES {
        return reason.to_owned();
    }
    let mut end = MAX_REASON_BYTES - CUT.len();
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{CUT}", &reason[..end])
}

#[cfg(test)]
mod tests;

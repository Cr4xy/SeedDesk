//! SDScheduler CSV run history (`seeddesk_workflow::sdscheduler_ipc`) prepared off the window
//! thread as one row per run and a bounded envelope of one point per run at its end; never read by
//! scheduler or acceptance decisions.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use crate::gate_runners::ListedServer;
use anyhow::{Context, Result};
use seeddesk_workflow::sdscheduler_ipc::{self, HistoryRow};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const PAGE: usize = 20;
const BINS: usize = 192;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct JobKey(pub [u8; 32]);

impl JobKey {
    pub fn of(job: &str) -> Self {
        Self(Sha256::digest(job.as_bytes()).into())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Query {
    pub job: String,
    /// None means the complete retained history, without an age cutoff.
    pub days: Option<u32>,
    pub run: Option<String>,
    pub before: Option<(u64, String)>,
    pub outcome: Option<String>,
    pub host: Option<String>,
    pub window: Option<(u64, u64)>,
}

impl Query {
    pub fn new(job: String) -> Self {
        Self {
            job,
            days: Some(30),
            run: None,
            before: None,
            outcome: None,
            host: None,
            window: None,
        }
    }
    fn bounds(&self, now: u64) -> (u64, u64) {
        if self.window.is_none() && self.days.is_none() {
            return (0, u64::MAX);
        }
        self.window.unwrap_or_else(|| {
            (
                self.days
                    .map_or(0, |days| now.saturating_sub(u64::from(days) * 86_400_000)),
                now,
            )
        })
    }
    fn matches(&self, run: &Run, now: u64) -> bool {
        let (since, until) = self.bounds(now);
        run.ended >= since
            && run.ended <= until
            && self
                .outcome
                .as_ref()
                .is_none_or(|outcome| *outcome == run.outcome)
            && self.host.as_ref().is_none_or(|host| *host == run.place())
    }
}

pub fn failed(outcome: &str) -> bool {
    outcome == "failed"
}

#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub at: u64,
    pub value: f64,
    pub run: String,
    pub failed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub points: Vec<Point>,
    pub count: u64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub median: f64,
    pub p95: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub id: String,
    /// When it started and ended, each standing for the other where the row
    /// has only one, and 0 where it has neither.
    pub at: u64,
    pub ended: u64,
    /// Whether the row says when it ran: a run that does not is counted, but
    /// not charted.
    pub timed: bool,
    pub outcome: String,
    /// The host an imported run of this computer names, else its machine as
    /// the page names it: this computer or a listed server's alias.
    pub host: String,
    /// The machine it ran on.
    pub venue: String,
    pub commit: String,
    /// Whom it ran for: the requester the scheduler knows, or the words an
    /// imported run's record gave.
    pub owner: String,
    /// The chat it ran for, where its owner is a chat's identity: the page
    /// names it by the chat's title.
    pub chat: Option<String>,
    pub metrics: BTreeMap<String, f64>,
    pub raw: Value,
}

impl Run {
    pub fn place(&self) -> String {
        self.host.clone()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Index {
    #[default]
    Ready,
    NotPublished,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prepared {
    pub index: Index,
    pub series: BTreeMap<String, Arc<Series>>,
    pub runs: Vec<Run>,
    pub outcomes: BTreeMap<String, u64>,
    pub total: u64,
    pub older: bool,
    pub selected: Option<Run>,
    pub copy_text: String,
    pub hosts: BTreeSet<String>,
    pub retained_bytes: usize,
}

/// What a reading of the job's rows was made from: the History the index was
/// taken from, the pages of the job's bucket, and the servers listed, whose
/// names the runs carry. The same names hold the same rows.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Fingerprint {
    store: String,
    pages: Vec<String>,
    servers: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Cached {
    query: Query,
    /// None where the index held no rows to read.
    fingerprint: Option<Arc<Fingerprint>>,
    valid_until: u64,
    pub prepared: Arc<Prepared>,
    pub retained_bytes: usize,
}

impl Cached {
    #[cfg(test)]
    pub fn from_prepared(query: Query, prepared: Prepared) -> Self {
        Self {
            query,
            fingerprint: None,
            valid_until: u64::MAX,
            retained_bytes: prepared.retained_bytes,
            prepared: Arc::new(prepared),
        }
    }

    fn answers(&self, query: &Query, fingerprint: &Fingerprint, now: u64) -> bool {
        self.query == *query
            && self.fingerprint.as_deref() == Some(fingerprint)
            && (query.days.is_none()
                || query.window.is_some()
                || query.run.is_some()
                || now < self.valid_until)
    }
}

impl Drop for Cached {
    fn drop(&mut self) {
        if crate::cleanup::on_frontend_thread() {
            let fingerprint = self.fingerprint.take();
            let prepared = std::mem::take(&mut self.prepared);
            crate::cleanup::defer_cleanup(move || drop((fingerprint, prepared)));
        }
    }
}

struct Envelope {
    span: u64,
    bins: BTreeMap<u64, (Point, Point)>,
    count: u64,
    min: f64,
    max: f64,
    mean: f64,
    first: Option<Point>,
    last: Option<Point>,
    median: Quantile,
    p95: Quantile,
}

impl Default for Envelope {
    fn default() -> Self {
        Self {
            span: 0,
            bins: BTreeMap::new(),
            count: 0,
            min: 0.0,
            max: 0.0,
            mean: 0.0,
            first: None,
            last: None,
            median: Quantile::new(0.5),
            p95: Quantile::new(0.95),
        }
    }
}

impl Envelope {
    fn add(&mut self, point: Point) {
        if !point.value.is_finite() {
            return;
        }
        if self.count == 0 {
            self.min = point.value;
            self.max = point.value;
        }
        self.count += 1;
        if self.first.as_ref().is_none_or(|first| point.at < first.at) {
            self.first = Some(point.clone());
        }
        if self.last.as_ref().is_none_or(|last| point.at >= last.at) {
            self.last = Some(point.clone());
        }
        self.median.add(point.value);
        self.p95.add(point.value);
        self.min = self.min.min(point.value);
        self.max = self.max.max(point.value);
        self.mean += (point.value - self.mean) / self.count as f64;
        self.span = self.span.max(1);
        self.insert(point);
        while self.bins.len() > BINS {
            self.span = self.span.saturating_mul(2);
            let old = std::mem::take(&mut self.bins);
            for (_, (low, high)) in old {
                self.insert(low);
                self.insert(high);
            }
        }
    }
    fn insert(&mut self, point: Point) {
        self.bins
            .entry(point.at / self.span)
            .and_modify(|(low, high)| {
                if point.value < low.value {
                    *low = point.clone();
                }
                if point.value >= high.value {
                    *high = point.clone();
                }
            })
            .or_insert((point.clone(), point));
    }
    fn finish(self) -> Series {
        let mut points: Vec<_> = self
            .bins
            .into_values()
            .flat_map(|(a, b)| if a == b { vec![a] } else { vec![a, b] })
            .collect();
        for point in [self.first, self.last].into_iter().flatten() {
            if !points.contains(&point) {
                points.push(point);
            }
        }
        points.sort_by_key(|p| p.at);
        Series {
            points,
            count: self.count,
            min: self.min,
            max: self.max,
            mean: self.mean,
            median: self.median.value(),
            p95: self.p95.value(),
        }
    }
}

/// Five-marker streaming quantile estimator (constant memory; count, mean, and extrema are exact).
struct Quantile {
    p: f64,
    seeds: Vec<f64>,
    q: [f64; 5],
    n: [f64; 5],
    wanted: [f64; 5],
    step: [f64; 5],
}

impl Quantile {
    fn new(p: f64) -> Self {
        Self {
            p,
            seeds: Vec::new(),
            q: [0.0; 5],
            n: [1.0, 2.0, 3.0, 4.0, 5.0],
            wanted: [0.0; 5],
            step: [0.0, p / 2.0, p, (1.0 + p) / 2.0, 1.0],
        }
    }
    fn add(&mut self, value: f64) {
        if self.seeds.len() < 128 {
            self.seeds.push(value);
            if self.seeds.len() == 128 {
                self.seeds.sort_by(f64::total_cmp);
                self.wanted = self.step.map(|step| 1.0 + 127.0 * step);
                self.n = self.wanted.map(f64::round);
                self.q = std::array::from_fn(|i| self.seeds[self.n[i] as usize - 1]);
            }
            return;
        }
        let k = if value < self.q[0] {
            self.q[0] = value;
            0
        } else if value >= self.q[4] {
            self.q[4] = value;
            3
        } else {
            (0..4).find(|i| value < self.q[i + 1]).unwrap_or(3)
        };
        for i in 0..5 {
            if i > k {
                self.n[i] += 1.0;
            }
            self.wanted[i] += self.step[i];
        }
        for i in 1..4 {
            let d = self.wanted[i] - self.n[i];
            let sign = if d >= 1.0 && self.n[i + 1] - self.n[i] > 1.0 {
                1.0
            } else if d <= -1.0 && self.n[i] - self.n[i - 1] > 1.0 {
                -1.0
            } else {
                continue;
            };
            let q = self.q[i]
                + sign / (self.n[i + 1] - self.n[i - 1])
                    * ((self.n[i] - self.n[i - 1] + sign) * (self.q[i + 1] - self.q[i])
                        / (self.n[i + 1] - self.n[i])
                        + (self.n[i + 1] - self.n[i] - sign) * (self.q[i] - self.q[i - 1])
                            / (self.n[i] - self.n[i - 1]));
            self.q[i] = if q > self.q[i - 1] && q < self.q[i + 1] {
                q
            } else {
                let next = if sign > 0.0 { i + 1 } else { i - 1 };
                self.q[i] + sign * (self.q[next] - self.q[i]) / (self.n[next] - self.n[i])
            };
            self.n[i] += sign;
        }
    }
    fn value(&self) -> f64 {
        if self.n[4] > 128.0 {
            return self.q[2];
        }
        if self.seeds.is_empty() {
            return 0.0;
        }
        let mut values = self.seeds.clone();
        values.sort_by(f64::total_cmp);
        let at = self.p * (values.len() - 1) as f64;
        let first = at.floor() as usize;
        values[first] + (values[at.ceil() as usize] - values[first]) * at.fract()
    }
}

fn row_json(row: &HistoryRow, job: &str, id: &str) -> Value {
    serde_json::json!({
        "run": id,
        "job": job,
        "runner": row.runner,
        "outcome": row.outcome(),
        "timestamp_ms": row.timestamp_ms,
        "duration_seconds": row.duration_seconds,
        "cpu_avg_cores": row.cpu_avg_cores,
        "ram_peak_bytes": row.ram_peak_bytes,
        "ram_avg_bytes": row.ram_avg_bytes,
        "disk_peak_bytes": row.disk_peak_bytes,
        "exit_status": row.exit_status,
        "dirty": row.dirty,
    })
}

fn run(row: &HistoryRow, job: &str, position: usize, servers: &[ListedServer]) -> Run {
    let host = crate::test_jobs::machine_name(servers, &row.runner);
    let mut metrics = BTreeMap::new();
    if let Some(seconds) = row.duration_seconds {
        metrics.insert("seconds".to_owned(), seconds);
    }
    if let Some(cpus) = row.cpu_avg_cores {
        metrics.insert("average_cpus".to_owned(), cpus);
        metrics.insert("actual_average_cpus".to_owned(), cpus);
        if let Some(seconds) = row.duration_seconds {
            let cpu_seconds = cpus * seconds;
            if cpu_seconds.is_finite() {
                metrics.insert("cpu_seconds".to_owned(), cpu_seconds);
            }
        }
    }
    if let Some(peak) = row.ram_peak_bytes.filter(|b| *b >= 0) {
        metrics.insert("memory_peak_bytes".to_owned(), peak as f64);
    }
    if let Some(avg) = row.ram_avg_bytes.filter(|b| *b >= 0) {
        metrics.insert("memory_avg_bytes".to_owned(), avg as f64);
    }
    if let Some(disk) = row.disk_peak_bytes.filter(|b| *b >= 0) {
        metrics.insert("disk_peak_bytes".to_owned(), disk as f64);
    }
    let ended = row.timestamp_ms.and_then(|at| u64::try_from(at).ok());
    let start = match (ended, row.duration_seconds) {
        (Some(end), Some(seconds)) if seconds.is_finite() && seconds >= 0.0 => {
            Some(end.saturating_sub((seconds * 1000.0).round() as u64))
        }
        (Some(end), _) => Some(end),
        (None, _) => None,
    };
    let id = format!("sds-{}-{position}", row.timestamp_ms.unwrap_or(0));
    let raw = row_json(row, job, &id);
    Run {
        id,
        at: start.or(ended).unwrap_or(0),
        ended: ended.or(start).unwrap_or(0),
        timed: ended.is_some(),
        outcome: row.outcome().to_owned(),
        host,
        venue: row.runner.clone(),
        commit: String::new(),
        chat: None,
        owner: String::new(),
        metrics,
        raw,
    }
}

enum Reading {
    NotPublished,
    Unchanged,
    Rows(Fingerprint, Vec<HistoryRow>),
}

fn history_fingerprint(
    history_dir: &Path,
    job: &str,
    servers: &[ListedServer],
) -> Option<Fingerprint> {
    use std::os::unix::fs::MetadataExt;
    let entries = std::fs::read_dir(history_dir).ok()?;
    let filename = format!("{job}.csv");
    let mut pages = Vec::new();
    for entry in entries.flatten() {
        let runner_dir = entry.path();
        if !runner_dir.is_dir() {
            continue;
        }
        let Some(name) = runner_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let csv_path = runner_dir.join(&filename);
        if let Ok(meta) = std::fs::metadata(&csv_path) {
            pages.push(format!(
                "{name}:{}:{}:{}:{}",
                meta.len(),
                meta.mtime(),
                meta.mtime_nsec(),
                meta.ino()
            ));
        }
    }
    pages.sort();
    Some(Fingerprint {
        store: history_dir.display().to_string(),
        pages,
        servers: servers.iter().map(|server| server.alias.clone()).collect(),
    })
}

/// The rows of `job` from `SDScheduler`'s in-memory `HistoryStore` (via IPC)
/// with offline fallback to `SDScheduler`'s CSV history directory, unless
/// `unchanged` says the caller already holds what the job's rows say.
fn read_rows(
    shared: &Path,
    job: &str,
    servers: &[ListedServer],
    unchanged: impl Fn(&Fingerprint) -> bool,
) -> Result<Reading> {
    let socket = sdscheduler_ipc::socket_path(shared);
    if let Ok(reply) = sdscheduler_ipc::job_history(&socket, job, std::time::Duration::from_secs(2))
    {
        if reply.history_revision > 0 || !reply.rows.is_empty() {
            let fingerprint = Fingerprint {
                store: format!("ipc:{}", socket.display()),
                pages: vec![format!("rev:{}", reply.history_revision)],
                servers: servers.iter().map(|server| server.alias.clone()).collect(),
            };
            if unchanged(&fingerprint) {
                return Ok(Reading::Unchanged);
            }
            return Ok(Reading::Rows(fingerprint, reply.rows));
        }
    }
    let history_dir = sdscheduler_ipc::history_dir(shared);
    let Some(fingerprint) = history_fingerprint(&history_dir, job, servers) else {
        return Ok(Reading::NotPublished);
    };
    if unchanged(&fingerprint) {
        return Ok(Reading::Unchanged);
    }
    let rows = sdscheduler_ipc::read_job_history(&history_dir, job)?;
    Ok(Reading::Rows(fingerprint, rows))
}

fn without_rows(query: &Query, index: Index) -> Cached {
    let prepared = Prepared {
        index,
        copy_text: format!("{}\n0 recorded runs\n", query.job),
        ..Prepared::default()
    };
    Cached {
        query: query.clone(),
        fingerprint: None,
        valid_until: 0,
        retained_bytes: prepared.copy_text.capacity(),
        prepared: Arc::new(prepared),
    }
}

fn stop_if_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("history request superseded");
    }
    Ok(())
}

/// Reads the job's SDScheduler CSV history under `shared` with machine names from `servers`;
/// parsing, sorting, aggregation, and sampling run on the caller's history worker (never in layout
/// or paint), reusing `previous` while the CSV files and `servers` stay unchanged.
pub fn prepare(
    shared: &Path,
    query: &Query,
    servers: &[ListedServer],
    now: u64,
    cancel: &AtomicBool,
    previous: Option<Cached>,
) -> Result<Cached> {
    prepare_between(shared, query, servers, now, cancel, previous, &mut || {})
}

pub fn prepare_between(
    shared: &Path,
    query: &Query,
    servers: &[ListedServer],
    now: u64,
    cancel: &AtomicBool,
    mut previous: Option<Cached>,
    _between: &mut dyn FnMut(),
) -> Result<Cached> {
    stop_if_cancelled(cancel)?;
    let reading = read_rows(shared, &query.job, servers, |fingerprint| {
        previous
            .as_ref()
            .is_some_and(|previous| previous.answers(query, fingerprint, now))
    })?;
    stop_if_cancelled(cancel)?;
    let (fingerprint, rows) = match reading {
        Reading::NotPublished => return Ok(without_rows(query, Index::NotPublished)),
        Reading::Unchanged => return previous.take().context("the reading kept is gone"),
        Reading::Rows(fingerprint, rows) => (fingerprint, rows),
    };
    let mut prepared = Prepared::default();
    let mut series: BTreeMap<String, Envelope> = BTreeMap::new();
    let mut kept = BTreeMap::new();
    let mut valid_until = u64::MAX;
    let rolling = query
        .days
        .filter(|_| query.window.is_none() && query.run.is_none())
        .map(|d| u64::from(d) * 86_400_000);
    for (position, row) in rows.iter().enumerate() {
        let run = run(row, &query.job, position, servers);
        prepared.hosts.insert(run.place());
        if query.run.as_ref() == Some(&run.id) {
            prepared.selected = Some(run.clone());
        }
        if let (Some(duration), true) = (rolling, run.timed) {
            expires(&mut valid_until, run.ended, now, duration);
        }
        if !query.matches(&run, now) {
            continue;
        }
        prepared.total += 1;
        *prepared.outcomes.entry(run.outcome.clone()).or_default() += 1;
        // A selected run shows its own figures, and a run that says no time
        // has no place on a chart.
        if query.run.is_none() && run.timed {
            let point = |value: f64| Point {
                at: run.ended,
                value,
                run: run.id.clone(),
                failed: failed(&run.outcome),
            };
            for (key, value) in &run.metrics {
                series.entry(key.clone()).or_default().add(point(*value));
            }
            let came_out = if failed(&run.outcome) {
                "failed"
            } else {
                run.outcome.as_str()
            };
            for outcome in ["passed", "failed", "stopped"] {
                if matches!(outcome, "passed" | "failed")
                    && !matches!(came_out, "passed" | "failed")
                {
                    continue;
                }
                series
                    .entry(format!("outcome_{outcome}"))
                    .or_default()
                    .add(point(if came_out == outcome { 1.0 } else { 0.0 }));
            }
        }
        let key = (run.ended, run.id.clone());
        if query.before.as_ref().is_none_or(|before| key < *before) {
            kept.insert(key, run);
            if kept.len() > PAGE + 1 {
                kept.pop_first();
            }
        }
    }
    stop_if_cancelled(cancel)?;
    prepared.older = kept.len() > PAGE;
    prepared.runs = kept.into_values().rev().take(PAGE).collect();
    prepared.series = series
        .into_iter()
        .map(|(key, series)| (key, Arc::new(series.finish())))
        .collect();
    prepared.copy_text = format!("{}\n{} recorded runs\n", query.job, prepared.total);
    for (name, series) in &prepared.series {
        prepared.copy_text.push_str(&format!(
            "{name}: samples={} mean={} min={} max={}\n",
            series.count, series.mean, series.min, series.max
        ));
    }
    for run in &prepared.runs {
        prepared.copy_text.push_str(&format!("{}\n", run.raw));
    }
    if let Some(selected) = &prepared.selected {
        prepared.copy_text.push_str(&format!("{}\n", selected.raw));
    }
    prepared.retained_bytes = prepared.copy_text.capacity().saturating_mul(4)
        + prepared
            .series
            .iter()
            .map(|(name, series)| {
                name.len()
                    + series
                        .points
                        .iter()
                        .map(|p| std::mem::size_of::<Point>() + p.run.capacity() + 96)
                        .sum::<usize>()
            })
            .sum::<usize>();
    Ok(Cached {
        query: query.clone(),
        retained_bytes: prepared.retained_bytes
            + fingerprint.store.len()
            + fingerprint.pages.iter().map(String::len).sum::<usize>()
            + fingerprint.servers.iter().map(String::len).sum::<usize>(),
        fingerprint: Some(Arc::new(fingerprint)),
        valid_until,
        prepared: Arc::new(prepared),
    })
}

/// Exports matching rows as JSON lines (full rows, not the graph's reduced envelope), matching
/// machines by `servers` display names and publishing the destination only after the complete
/// stream is written.
pub fn export(
    shared: &Path,
    query: &Query,
    servers: &[ListedServer],
    now: u64,
    destination: &Path,
    replace: bool,
) -> Result<()> {
    use std::io::Write;
    let parent = destination.parent().context("the export needs a folder")?;
    let rows = match read_rows(shared, &query.job, servers, |_| false)? {
        Reading::NotPublished => {
            anyhow::bail!("the test scheduler has not published its run history yet")
        }
        Reading::Unchanged => Vec::new(),
        Reading::Rows(_, rows) => rows,
    };
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut output = std::io::BufWriter::new(temporary.as_file_mut());
        for (position, row) in rows.iter().enumerate() {
            let run = run(row, &query.job, position, servers);
            if !query.matches(&run, now) || query.run.as_ref().is_some_and(|id| *id != run.id) {
                continue;
            }
            serde_json::to_writer(&mut output, &run.raw)?;
            output.write_all(b"\n")?;
        }
        output.flush()?;
    }
    temporary.as_file().sync_all()?;
    if replace {
        temporary.persist(destination)?;
    } else {
        temporary.persist_noclobber(destination)?;
    }
    Ok(())
}

fn expires(next: &mut u64, at: u64, now: u64, duration: u64) {
    let event = if at > now {
        at
    } else {
        at.saturating_add(duration).saturating_add(1)
    };
    if event > now {
        *next = (*next).min(event);
    }
}

#[cfg(test)]
mod tests;

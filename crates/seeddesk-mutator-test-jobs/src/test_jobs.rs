//! Reads live `SDScheduler` status over its Unix socket, per-job CSV history
//! (`seeddesk_workflow::sdscheduler_ipc`), and jobs declared in `TestJobDefinitions.json`.
//! Declared jobs are re-read only when one of their files changes (`ReadCache`).

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use seeddesk_core::repository_apps::AssetRepositoryCheckout;
use seeddesk_workflow::sdscheduler_ipc::{self, HistoryRow, OverallStatus};
use serde::Deserialize;
use serde_json::{json, Value};

pub mod app_template;
pub mod catalog;
pub mod fleet;
pub mod history;

const SDSCHEDULER_STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// The two queues the scheduler serves: a chat is in the main queue unless
/// its reader moved it to the side queue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Queue {
    Main,
    Side,
}

/// What `SDScheduler`'s CSV history measured of one job's passing runs:
/// averages, maxima, and the latest passing run's duration, CPU time and end.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Measurement {
    /// How many passing runs the averages follow.
    #[serde(default)]
    pub runs: Option<u64>,
    /// The last passing run's duration and CPU time.
    #[serde(default)]
    pub seconds: Option<f64>,
    #[serde(default)]
    pub cpu_seconds: Option<f64>,
    /// The memory peak expected of the job's next run.
    #[serde(default)]
    pub peak: Option<u64>,
    #[serde(default)]
    pub average_cpus: Option<f64>,
    #[serde(default)]
    pub disk_rate: Option<f64>,
    /// The peak disk usage expected of the job's next run, in bytes.
    #[serde(default)]
    pub disk_peak: Option<u64>,
    /// The average over recent passing runs, and the largest any run used.
    #[serde(default)]
    pub mean_seconds: Option<f64>,
    #[serde(default)]
    pub max_seconds: Option<f64>,
    #[serde(default)]
    pub mean_average_cpus: Option<f64>,
    #[serde(default)]
    pub max_average_cpus: Option<f64>,
    #[serde(default)]
    pub mean_peak: Option<f64>,
    #[serde(default)]
    pub max_peak: Option<f64>,
    #[serde(default)]
    pub mean_disk_peak: Option<f64>,
    #[serde(default)]
    pub max_disk_peak: Option<f64>,
    #[serde(default)]
    pub mean_disk_rate: Option<f64>,
    #[serde(default)]
    pub max_disk_rate: Option<f64>,
    /// When it was last measured, in Unix seconds.
    #[serde(default)]
    pub at: Option<u64>,
}

fn bytes(value: f64) -> u64 {
    if value.is_finite() && value > 0.0 {
        value.round() as u64
    } else {
        0
    }
}

impl Measurement {
    pub fn from_history_rows(rows: &[HistoryRow]) -> Option<Self> {
        let passed: Vec<&HistoryRow> = rows.iter().filter(|row| row.passed()).collect();
        if passed.is_empty() {
            return None;
        }
        let mut measurement = Self {
            runs: Some(passed.len() as u64),
            ..Self::default()
        };

        let mut sec_sum = 0.0_f64;
        let mut sec_count = 0_u64;
        let mut sec_max = 0.0_f64;
        let mut cpu_sum = 0.0_f64;
        let mut cpu_count = 0_u64;
        let mut cpu_max = 0.0_f64;
        let mut ram_sum = 0.0_f64;
        let mut ram_count = 0_u64;
        let mut ram_max = 0.0_f64;
        let mut disk_sum = 0.0_f64;
        let mut disk_count = 0_u64;
        let mut disk_max = 0.0_f64;

        for row in &passed {
            if let Some(seconds) = row.duration_seconds.filter(|v| v.is_finite() && *v >= 0.0) {
                sec_sum += seconds;
                sec_count += 1;
                sec_max = sec_max.max(seconds);
            }
            if let Some(cpus) = row.cpu_avg_cores.filter(|v| v.is_finite() && *v >= 0.0) {
                cpu_sum += cpus;
                cpu_count += 1;
                cpu_max = cpu_max.max(cpus);
            }
            if let Some(ram) = row.ram_peak_bytes.filter(|v| *v >= 0) {
                let ram = ram as f64;
                ram_sum += ram;
                ram_count += 1;
                ram_max = ram_max.max(ram);
            }
            if let Some(disk) = row.disk_peak_bytes.filter(|v| *v >= 0) {
                let disk = disk as f64;
                disk_sum += disk;
                disk_count += 1;
                disk_max = disk_max.max(disk);
            }
        }
        if sec_count > 0 {
            measurement.mean_seconds = Some(sec_sum / sec_count as f64);
            measurement.max_seconds = Some(sec_max);
        }
        if cpu_count > 0 {
            let mean = cpu_sum / cpu_count as f64;
            measurement.average_cpus = Some(mean);
            measurement.mean_average_cpus = Some(mean);
            measurement.max_average_cpus = Some(cpu_max);
        }
        if ram_count > 0 {
            let mean = ram_sum / ram_count as f64;
            measurement.peak = Some(bytes(ram_max));
            measurement.mean_peak = Some(mean);
            measurement.max_peak = Some(ram_max);
        }
        if disk_count > 0 {
            let mean = disk_sum / disk_count as f64;
            measurement.disk_peak = Some(bytes(disk_max));
            measurement.mean_disk_peak = Some(mean);
            measurement.max_disk_peak = Some(disk_max);
        }
        if let Some(latest) = passed
            .iter()
            .max_by_key(|row| row.timestamp_ms.unwrap_or(i64::MIN))
        {
            measurement.seconds = latest.duration_seconds;
            if let (Some(cpu), Some(sec)) = (latest.cpu_avg_cores, latest.duration_seconds) {
                if (cpu * sec).is_finite() {
                    measurement.cpu_seconds = Some(cpu * sec);
                }
            }
            measurement.at = latest
                .timestamp_ms
                .and_then(|ms| u64::try_from(ms.div_euclid(1000)).ok());
        }
        Some(measurement)
    }

    pub fn from_ipc_summary(summary: &sdscheduler_ipc::JobStatsSummary) -> Self {
        Self {
            runs: summary.runs,
            seconds: summary.seconds,
            cpu_seconds: summary.cpu_seconds,
            peak: summary.peak,
            average_cpus: summary.average_cpus,
            disk_rate: None,
            disk_peak: summary.disk_peak,
            mean_seconds: summary.mean_seconds,
            max_seconds: summary.max_seconds,
            mean_average_cpus: summary.mean_average_cpus,
            max_average_cpus: summary.max_average_cpus,
            mean_peak: summary.mean_peak,
            max_peak: summary.max_peak,
            mean_disk_peak: summary.mean_disk_peak,
            max_disk_peak: summary.max_disk_peak,
            mean_disk_rate: None,
            max_disk_rate: None,
            at: summary.at,
        }
    }

    pub fn average_seconds(&self) -> Option<f64> {
        self.mean_seconds.or(self.seconds)
    }

    pub fn largest_seconds(&self) -> Option<f64> {
        self.max_seconds.or(self.seconds)
    }

    pub fn average_cpus(&self) -> Option<f64> {
        self.mean_average_cpus.or(self.average_cpus).or_else(|| {
            match (self.cpu_seconds, self.seconds) {
                (Some(cpu), Some(seconds)) if seconds > 0.0 => Some(cpu / seconds),
                _ => None,
            }
        })
    }

    pub fn largest_cpus(&self) -> Option<f64> {
        self.max_average_cpus.or_else(|| self.average_cpus())
    }

    pub fn average_peak(&self) -> Option<u64> {
        self.mean_peak.map(bytes).or(self.peak)
    }

    pub fn largest_peak(&self) -> Option<u64> {
        self.max_peak.map(bytes).or(self.peak)
    }

    pub fn average_disk_peak(&self) -> Option<u64> {
        self.mean_disk_peak.map(bytes).or(self.disk_peak)
    }

    pub fn largest_disk_peak(&self) -> Option<u64> {
        self.max_disk_peak.map(bytes).or(self.disk_peak)
    }

    pub fn average_disk_rate(&self) -> Option<f64> {
        self.mean_disk_rate.or(self.disk_rate)
    }

    pub fn largest_disk_rate(&self) -> Option<f64> {
        self.max_disk_rate.or(self.disk_rate)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Definition {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
}

#[derive(Deserialize)]
struct Definitions {
    jobs: Vec<Definition>,
}

/// Why the scheduler's measurements of the declared jobs are not shown.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum MeasurementsGap {
    NotPublished,
    Building { runs: u64 },
    Unreadable(String),
}

/// What the open page keeps between readings so unchanged definitions and CSV
/// histories are not re-read from disk on every poll.
#[derive(Default)]
pub struct ReadCache {
    definitions: Mutex<Option<(DefinitionsFingerprint, Vec<Definition>)>>,
    history: Mutex<Option<(HistoryFingerprint, Option<AggregatedMeasurements>)>>,
    ipc_history: Mutex<Option<(PathBuf, u64, Option<AggregatedMeasurements>)>>,
    #[cfg(any(test, feature = "test-support"))]
    reads: Mutex<(u64, u64)>,
}

impl ReadCache {
    #[cfg(any(test, feature = "test-support"))]
    pub fn reads(&self) -> (u64, u64) {
        *self
            .reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn count(&self, definitions: u64, summaries: u64) {
        let mut reads = self
            .reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reads.0 += definitions;
        reads.1 += summaries;
    }

    #[cfg(not(any(test, feature = "test-support")))]
    fn count(&self, _definitions: u64, _summaries: u64) {}

    /// The jobs `path` and `repositories` declare ([`read_definitions_with`]),
    /// read again only when one of the files and directories they come from
    /// changed. A failed reading is not kept.
    pub fn definitions(
        &self,
        path: &Path,
        repositories: &[AssetRepositoryCheckout],
    ) -> Result<Vec<Definition>> {
        let fingerprint = definitions_fingerprint(path, repositories);
        let mut kept = self
            .definitions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, definitions)) = kept.as_ref().filter(|(held, _)| *held == fingerprint) {
            return Ok(definitions.clone());
        }
        self.count(1, 0);
        let definitions = read_definitions_with(path, repositories);
        *kept = definitions
            .as_ref()
            .ok()
            .map(|definitions| (fingerprint, definitions.clone()));
        definitions
    }

    /// Aggregated `SDScheduler` CSV measurements, re-parsed only when any
    /// runner history directory or CSV file changes.
    pub fn measurements(&self, shared: &Path) -> Result<Option<AggregatedMeasurements>> {
        let history_dir = sdscheduler_ipc::history_dir(shared);
        if !history_dir.is_dir() {
            let mut kept = self
                .history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *kept = None;
            return Ok(None);
        }
        let fingerprint = history_fingerprint(&history_dir);
        {
            let kept = self
                .history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, cached)) = kept.as_ref().filter(|(held, _)| *held == fingerprint) {
                return Ok(cached.clone());
            }
        }
        self.count(0, 1);
        let parsed = measurements_from_sdscheduler_history(shared)?;
        let mut kept = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *kept = Some((fingerprint, parsed.clone()));
        Ok(parsed)
    }

    /// Aggregated measurements fetched from `SDScheduler`'s in-memory `HistoryStore`
    /// via `job-stats`, skipped completely when `expected_revision` already matches
    /// the cached revision (zero extra socket roundtrips and zero filesystem `stat()`).
    pub fn measurements_via_ipc(
        &self,
        socket: &Path,
        expected_revision: u64,
    ) -> Result<Option<AggregatedMeasurements>> {
        let cached_rev = {
            let kept = self
                .ipc_history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((sock, rev, cached)) = kept.as_ref() {
                if sock == socket && *rev == expected_revision && expected_revision > 0 {
                    return Ok(cached.clone());
                }
                if sock == socket {
                    Some(*rev)
                } else {
                    None
                }
            } else {
                None
            }
        };
        let reply = sdscheduler_ipc::job_stats(socket, cached_rev, SDSCHEDULER_STATUS_TIMEOUT)?;
        if reply.unchanged {
            let mut kept = self
                .ipc_history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((sock, rev, cached)) = kept.as_mut() {
                if sock == socket {
                    *rev = reply.history_revision;
                    return Ok(cached.clone());
                }
            }
        }
        self.count(0, 1);
        let parsed = if reply.jobs.is_empty() && reply.history_revision == 0 {
            None
        } else {
            let mut overall: BTreeMap<String, Measurement> = BTreeMap::new();
            let mut by_machine: BTreeMap<String, BTreeMap<String, Measurement>> = BTreeMap::new();
            for (job_id, entry) in &reply.jobs {
                if let Some(summary) = &entry.overall {
                    overall.insert(job_id.clone(), Measurement::from_ipc_summary(summary));
                }
                for (runner, summary) in &entry.by_runner {
                    by_machine
                        .entry(runner.clone())
                        .or_default()
                        .insert(job_id.clone(), Measurement::from_ipc_summary(summary));
                }
            }
            Some((overall, by_machine))
        };
        let mut kept = self
            .ipc_history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *kept = Some((socket.to_path_buf(), reply.history_revision, parsed.clone()));
        Ok(parsed)
    }
}

type Stamp = Option<(u64, i64, i64, u64, u64)>;

#[derive(Clone, Debug, PartialEq)]
struct HistoryFingerprint {
    stamps: Vec<(PathBuf, Stamp)>,
}

fn history_fingerprint(history_dir: &Path) -> HistoryFingerprint {
    let mut stamps = vec![(history_dir.to_path_buf(), stamp(history_dir))];
    let Ok(runners) = std::fs::read_dir(history_dir) else {
        return HistoryFingerprint { stamps };
    };
    let mut runner_paths: Vec<PathBuf> = runners.flatten().map(|entry| entry.path()).collect();
    runner_paths.sort();
    for runner_dir in runner_paths {
        stamps.push((runner_dir.clone(), stamp(&runner_dir)));
        let Ok(files) = std::fs::read_dir(&runner_dir) else {
            continue;
        };
        let mut csvs: Vec<PathBuf> = files
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("csv"))
            .collect();
        csvs.sort();
        for csv in csvs {
            stamps.push((csv.clone(), stamp(&csv)));
        }
    }
    HistoryFingerprint { stamps }
}

#[derive(Clone, Debug, PartialEq)]
struct DefinitionsFingerprint {
    repositories: Vec<AssetRepositoryCheckout>,
    stamps: Vec<(PathBuf, Stamp)>,
}

fn stamp(path: &Path) -> Stamp {
    let metadata = std::fs::metadata(path).ok()?;
    Some((
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ino(),
        metadata.dev(),
    ))
}

fn definitions_fingerprint(
    path: &Path,
    repositories: &[AssetRepositoryCheckout],
) -> DefinitionsFingerprint {
    let mut stamps = vec![(path.to_path_buf(), stamp(path))];
    let mut directories: Vec<PathBuf> = path
        .parent()
        .map(seeddesk_core::repository_apps::applications_directory)
        .into_iter()
        .collect();
    directories.extend(
        repositories
            .iter()
            .map(|repository| repository.checkout.clone()),
    );
    for directory in directories {
        stamps.push((directory.clone(), stamp(&directory)));
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        entries.sort();
        for entry in entries {
            let file = entry.join("TestJobDefinitions.json");
            stamps.push((entry.clone(), stamp(&entry)));
            stamps.push((file.clone(), stamp(&file)));
        }
    }
    DefinitionsFingerprint {
        repositories: repositories.to_vec(),
        stamps,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub scheduler: Option<Result<OverallStatus, String>>,
    pub scheduler_status: Option<String>,
    pub fleet: Option<fleet::Fleet>,
    pub measurements: BTreeMap<String, Measurement>,
    pub measurements_gap: Option<MeasurementsGap>,
    pub run_index_failure: Option<String>,
    pub definitions: Vec<Definition>,
    pub definitions_error: Option<String>,
    pub cpu_target_percent: Option<u8>,
    pub venue_measurements: BTreeMap<String, BTreeMap<String, Measurement>>,
    pub servers: Vec<crate::gate_runners::ListedServer>,
    pub read_unix: f64,
}

/// What the page calls the machine `venue` names: this computer, or the
/// alias of the server `servers` lists under it, or the live runner address.
pub fn machine_name(servers: &[crate::gate_runners::ListedServer], venue: &str) -> String {
    if venue == crate::gate_runners::LOCAL_VENUE {
        return "This computer".to_owned();
    }
    if let Some(server) = servers
        .iter()
        .find(|server| server.alias == venue || server.venue() == venue)
    {
        return server.alias.clone();
    }
    if !venue.is_empty() && !venue.starts_with("server:") {
        return venue.to_owned();
    }
    "A server no longer listed".to_owned()
}

impl Snapshot {
    pub fn venue_name(&self, venue: &str) -> String {
        machine_name(&self.servers, venue)
    }

    pub fn shows_the_same(&self, other: &Snapshot, scheduler_tab: bool) -> bool {
        let outcome = |snapshot: &Snapshot| {
            snapshot
                .scheduler
                .as_ref()
                .map(|result| result.as_ref().map(|_| ()).map_err(Clone::clone))
        };
        let timed = |snapshot: &Snapshot| {
            scheduler_tab
                || snapshot
                    .fleet
                    .as_ref()
                    .is_some_and(|fleet| !fleet.runs.is_empty())
        };
        let observed = if scheduler_tab {
            self.scheduler == other.scheduler
        } else {
            outcome(self) == outcome(other)
        };
        observed
            && (!(timed(self) || timed(other)) || self.read_unix == other.read_unix)
            && self.fleet == other.fleet
            && self.scheduler_status == other.scheduler_status
            && self.measurements == other.measurements
            && self.measurements_gap == other.measurements_gap
            && self.run_index_failure == other.run_index_failure
            && self.definitions == other.definitions
            && self.definitions_error == other.definitions_error
            && self.cpu_target_percent == other.cpu_target_percent
            && self.venue_measurements == other.venue_measurements
            && self.servers == other.servers
    }
}

pub fn configured_clones() -> Vec<AssetRepositoryCheckout> {
    use seeddesk_asset_repositories::{configuration, Locations};

    let Ok(locations) = Locations::of_this_user() else {
        return Vec::new();
    };
    let Ok(configured) = configuration::read(&locations) else {
        return Vec::new();
    };
    configured
        .repositories
        .iter()
        .filter_map(|entry| {
            let checkout = locations.clone_directory(&entry.name);
            checkout
                .join(".git")
                .exists()
                .then(|| AssetRepositoryCheckout {
                    name: entry.name.as_str().to_owned(),
                    checkout,
                })
        })
        .collect()
}

pub fn health_issues_from_status(status: &OverallStatus) -> Vec<&'static str> {
    let mut server_login = false;
    let mut server_down = false;
    for machine in &status.machines {
        if machine.runner == crate::gate_runners::LOCAL_VENUE || machine.state == "disabled" {
            continue;
        }
        if machine.state != "online" && machine.state != "draining" {
            if machine.login_url.is_some() {
                server_login = true;
            } else {
                server_down = true;
            }
        }
    }
    let mut issues = Vec::new();
    if server_login {
        issues.push("jobs.health.server_login");
    } else if server_down {
        issues.push("jobs.health.server");
    }
    issues
}

/// Poll `SDScheduler` health; safe to call while the panel is closed.
pub fn read_health(shared: &Path, _now: f64) -> Vec<&'static str> {
    let socket = sdscheduler_ipc::socket_path(shared);
    match sdscheduler_ipc::status(&socket, SDSCHEDULER_STATUS_TIMEOUT) {
        Ok(status) => {
            clear_service_stopped(shared);
            health_issues_from_status(&status)
        }
        Err(error) => {
            if sdscheduler_ipc::is_timeout(&error) {
                return Vec::new();
            }
            let enabled = crate::gate_runners::Locations::of_this_user(shared)
                .and_then(|locations| crate::gate_runners::read_list(&locations).ok())
                .is_some_and(|list| list.servers.iter().any(|server| server.enabled));
            if enabled || service_stopped_at(shared).is_some() {
                vec!["jobs.health.stopped"]
            } else {
                Vec::new()
            }
        }
    }
}

/// Where a guardian notes that the scheduler service ended.
const SERVICE_STOPPED_NOTE: &str = "sdscheduler/service-stopped.json";

fn clear_service_stopped(shared: &Path) {
    let _ = std::fs::remove_file(shared.join(SERVICE_STOPPED_NOTE));
}

/// Notes that `SDScheduler` is not running, for [`read_health`].
pub fn record_service_stopped(shared: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let path = shared.join(SERVICE_STOPPED_NOTE);
    if let Some(parent) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let now = seeddesk_core::clock::wall_since_epoch().as_secs_f64();
    seeddesk_atomic_file::write(
        &path,
        serde_json::to_vec(&json!({"schema": 1, "stopped_unix": now}))?,
    )?;
    Ok(())
}

fn service_stopped_at(shared: &Path) -> Option<f64> {
    let note = std::fs::read(shared.join(SERVICE_STOPPED_NOTE)).ok()?;
    serde_json::from_slice::<Value>(&note)
        .ok()?
        .get("stopped_unix")?
        .as_f64()
}

/// Per-job overall measurements and per-runner measurements aggregated from CSV history.
type AggregatedMeasurements = (
    BTreeMap<String, Measurement>,
    BTreeMap<String, BTreeMap<String, Measurement>>,
);

fn measurements_from_sdscheduler_history(shared: &Path) -> Result<Option<AggregatedMeasurements>> {
    let history_dir = sdscheduler_ipc::history_dir(shared);
    if !history_dir.is_dir() {
        return Ok(None);
    }
    let all = sdscheduler_ipc::read_all_history(&history_dir)?;
    let mut overall: BTreeMap<String, Measurement> = BTreeMap::new();
    let mut by_machine: BTreeMap<String, BTreeMap<String, Measurement>> = BTreeMap::new();
    for (job_id, runners) in all {
        let mut combined: Vec<HistoryRow> = Vec::new();
        for (runner, rows) in runners {
            if let Some(measured) = Measurement::from_history_rows(&rows) {
                by_machine
                    .entry(runner)
                    .or_default()
                    .insert(job_id.clone(), measured);
            }
            combined.extend(rows);
        }
        if let Some(measured) = Measurement::from_history_rows(&combined) {
            overall.insert(job_id, measured);
        }
    }
    Ok(Some((overall, by_machine)))
}

#[cfg(any(test, feature = "test-support"))]
pub fn read(
    shared_state_directory: &Path,
    canonical_root: &Path,
    repositories: &[AssetRepositoryCheckout],
) -> Snapshot {
    read_with(
        shared_state_directory,
        canonical_root,
        repositories,
        &ReadCache::default(),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn read_with(
    shared_state_directory: &Path,
    canonical_root: &Path,
    repositories: &[AssetRepositoryCheckout],
    cache: &ReadCache,
) -> Snapshot {
    read_with_health(shared_state_directory, canonical_root, repositories, cache).1
}

/// Read both scheduler health and the open Test Jobs overview in a single
/// `SDScheduler` status RPC, avoiding back-to-back socket roundtrips.
pub fn read_with_health(
    shared_state_directory: &Path,
    canonical_root: &Path,
    repositories: &[AssetRepositoryCheckout],
    cache: &ReadCache,
) -> (Vec<&'static str>, Snapshot) {
    let read_unix = seeddesk_core::clock::wall_since_epoch().as_secs_f64();
    let socket = sdscheduler_ipc::socket_path(shared_state_directory);
    let status = sdscheduler_ipc::status(&socket, SDSCHEDULER_STATUS_TIMEOUT);
    read_with_status(
        shared_state_directory,
        canonical_root,
        repositories,
        cache,
        status,
        read_unix,
    )
}

/// Rest of `read_with_health` once `status_result` arrives at `read_unix`; footage recordings
/// (which run no scheduler) pass scripted status here.
pub fn read_with_status(
    shared_state_directory: &Path,
    canonical_root: &Path,
    repositories: &[AssetRepositoryCheckout],
    cache: &ReadCache,
    status_result: Result<OverallStatus>,
    read_unix: f64,
) -> (Vec<&'static str>, Snapshot) {
    let mut snapshot = Snapshot {
        read_unix,
        ..Snapshot::default()
    };
    match cache.definitions(
        &canonical_root.join("TestJobDefinitions.json"),
        repositories,
    ) {
        Ok(definitions) => snapshot.definitions = definitions,
        Err(error) => snapshot.definitions_error = Some(format!("{error:#}")),
    }
    if let Some(locations) = crate::gate_runners::Locations::of_this_user(shared_state_directory) {
        snapshot.servers = crate::gate_runners::read_list(&locations)
            .map(|list| list.servers)
            .unwrap_or_default();
    }
    let socket = sdscheduler_ipc::socket_path(shared_state_directory);
    let measurements_result = match &status_result {
        Ok(status) if status.features.iter().any(|feature| feature == "job_stats") => cache
            .measurements_via_ipc(&socket, status.history_revision)
            .or_else(|_| cache.measurements(shared_state_directory)),
        _ => cache.measurements(shared_state_directory),
    };
    match measurements_result {
        Ok(Some((jobs, machines))) => {
            snapshot.measurements = jobs;
            snapshot.venue_measurements = machines;
        }
        Ok(None) => {
            snapshot.measurements_gap = Some(MeasurementsGap::NotPublished);
        }
        Err(error) => {
            snapshot.measurements_gap = Some(MeasurementsGap::Unreadable(format!("{error:#}")));
        }
    }
    let health = match status_result {
        Ok(status) => {
            clear_service_stopped(shared_state_directory);
            let health = health_issues_from_status(&status);
            snapshot.scheduler_status = Some(
                if status.draining {
                    "draining"
                } else {
                    "active"
                }
                .to_owned(),
            );
            snapshot.fleet = Some(fleet::from_sdscheduler_status(
                &status,
                snapshot.read_unix,
                &snapshot.definitions,
                &snapshot.measurements,
                &snapshot.venue_measurements,
            ));
            snapshot.scheduler = Some(Ok(status));
            health
        }
        Err(error) => {
            let timed_out = sdscheduler_ipc::is_timeout(&error);
            snapshot.scheduler_status = Some("unavailable".to_owned());
            snapshot.scheduler = Some(Err(format!("{error:#}")));
            if timed_out {
                Vec::new()
            } else {
                let enabled = snapshot.servers.iter().any(|server| server.enabled);
                if enabled || service_stopped_at(shared_state_directory).is_some() {
                    vec!["jobs.health.stopped"]
                } else {
                    Vec::new()
                }
            }
        }
    };
    (health, snapshot)
}

#[cfg(any(test, feature = "test-support"))]
pub fn read_definitions(path: &Path) -> Result<Vec<Definition>> {
    read_definitions_with(path, &[])
}

/// [`read_definitions`] and, after SeedDesk's own apps, the apps of
/// `repositories` in the order of their identifiers; a built-in app one of
/// theirs takes the place of is left out, as the gate leaves it out.
pub fn read_definitions_with(
    path: &Path,
    repositories: &[AssetRepositoryCheckout],
) -> Result<Vec<Definition>> {
    let root = read_definitions_file(path)?;
    let mut jobs = definitions_of(root.clone(), path)?;
    let Some(checkout) = path.parent() else {
        return Ok(jobs);
    };
    let mut offered = std::collections::BTreeMap::new();
    for repository in repositories {
        for app in seeddesk_core::repository_apps::repository_application_ids(&repository.checkout)?
        {
            if offered.contains_key(&app) {
                continue;
            }
            let relative = format!(
                "{}/{}/{app}/TestJobDefinitions.json",
                seeddesk_core::repository_apps::REPOSITORIES_DIRECTORY,
                repository.name
            );
            offered.insert(
                app.clone(),
                (
                    relative,
                    repository
                        .checkout
                        .join(&app)
                        .join("TestJobDefinitions.json"),
                ),
            );
        }
    }
    let apps = seeddesk_core::repository_apps::applications_directory(checkout);
    let mut app_files = match std::fs::read_dir(&apps) {
        Ok(entries) => entries
            .flatten()
            .filter(|entry| !offered.contains_key(entry.file_name().to_string_lossy().as_ref()))
            .map(|entry| entry.path().join("TestJobDefinitions.json"))
            .filter(|file| file.is_file())
            .map(|file| {
                let relative = file
                    .strip_prefix(checkout)
                    .unwrap_or(&file)
                    .to_string_lossy()
                    .into_owned();
                (relative, file)
            })
            .collect::<Vec<_>>(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error).with_context(|| format!("list {}", apps.display())),
    };
    app_files.sort();
    app_files.extend(offered.into_values().filter(|(_, file)| file.is_file()));
    for repository in repositories {
        for id in seeddesk_core::repository_apps::repository_theme_ids(&repository.checkout)? {
            let file = repository
                .checkout
                .join(&id)
                .join("TestJobDefinitions.json");
            if file.is_file() {
                app_files.push((
                    format!(
                        "app-repositories/{}/{id}/TestJobDefinitions.json",
                        repository.name
                    ),
                    file,
                ));
            }
        }
    }
    for (relative, file) in app_files {
        let app = app_template::expanded(&root, &relative, read_definitions_file(&file)?)?;
        jobs.extend(definitions_of(app, &file)?);
    }
    Ok(jobs)
}

fn read_definitions_file(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
}

fn definitions_of(document: Value, path: &Path) -> Result<Vec<Definition>> {
    let definitions: Definitions =
        serde_json::from_value(document).with_context(|| format!("parse {}", path.display()))?;
    Ok(definitions.jobs)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "test-support"))]
pub use test_support::{
    new_run_row as new_test_run_row, publish_run_index as publish_test_run_index,
    serve_sdscheduler_status as serve_test_sdscheduler_status, SdSchedulerTestServer,
};

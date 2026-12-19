//! Synthesizes SDScheduler status JSON and CSV history from script pool lines without a live
//! scheduler, feeding read_with_status, SEEDDESK_FOOTAGE_SOURCE, and take_test_jobs_reading.
//! Reads the catalog synchronously when first shown and waits for background history-read threads
//! before answering so every recording shows the same instant.

use super::super::test_jobs::TEST_JOBS_REFRESH_INTERVAL;
use super::*;
use crate::events::mpsc;
use crate::test_jobs::catalog::Catalog;
use seeddesk_workflow::sdscheduler_ipc::{
    self, row_rank, APP_TIER_MUTATOR, HISTORY_CSV_HEADER, MAIN_QUEUE, SIDE_QUEUE,
    TIER_HIGH_PRIORITY, TIER_MERGE_MANAGER, TIER_NORMAL,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MANAGER: &str = "merge-manager";
const RUN_MS: u64 = 45_000;
const ARRIVED_BEFORE_MS: u64 = 15_000;
const HISTORY_QUIET_MS: u64 = 120_000;
const HISTORY_SPACING_MS: u64 = 600_000;
const LOCAL_CPUS: u64 = 16;
const LOCAL_MEMORY: u64 = 64 << 30;
const SERVER_CPUS: u64 = 32;
const SERVER_MEMORY: u64 = 128 << 30;
/// What a machine's own programs use besides the pool's jobs.
const LOCAL_BUSY_CPUS: f64 = 1.5;
const LOCAL_BUSY_MEMORY: u64 = 12 << 30;
const SERVER_BUSY_MEMORY: u64 = 4 << 30;
const DEFAULT_ESTIMATE_MIB: u64 = 1024;

#[derive(Clone, Debug, Deserialize)]
pub(super) struct PoolLine {
    what: String,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    job: Option<String>,
    #[serde(default)]
    server: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    passed: Option<bool>,
    #[serde(default)]
    millis: Option<u64>,
    #[serde(default)]
    line: usize,
}

#[derive(Clone, Debug, PartialEq)]
enum Whose {
    Chat { identity: String, row: u32 },
    Manager,
}

struct Request {
    whose: Whose,
    priority: bool,
    side: bool,
    runs: Vec<PoolLine>,
    waits: Vec<PoolLine>,
}

pub(super) struct Pool {
    requests: Vec<Request>,
    servers: Vec<String>,
    /// Each declared job's kind and memory estimate in MiB.
    jobs: BTreeMap<String, (String, u64)>,
    source: PathBuf,
    shared: PathBuf,
    began_ms: u64,
    catalog: Option<Result<Catalog, String>>,
}

impl Pool {
    /// Builds the pool from script lines for chats ((title, identity) in list order), writing
    /// SDScheduler CSV history to shared.
    /// Marks Priority and side-queue chats in both the store and window, and fails naming any line
    /// whose job is undeclared.
    pub(super) fn prepare(
        lines: Vec<PoolLine>,
        chats: &[(String, String)],
        mutator: &mut Mutator,
        began_ms: u64,
    ) -> Result<Self, String> {
        let source = std::env::var_os("SEEDDESK_FOOTAGE_SOURCE")
            .map(PathBuf::from)
            .ok_or("SEEDDESK_FOOTAGE_SOURCE names the checkout recorded")?;
        let shared = mutator.chat_store.shared_state_directory.clone();
        let jobs = declared_jobs(&source)?;
        for pooled in &lines {
            if let Some(job) = pooled
                .job
                .iter()
                .chain(&pooled.after)
                .find(|job| !jobs.contains_key(*job))
            {
                return Err(format!(
                    "line {}: no job {job:?} is declared in TestJobDefinitions.json",
                    pooled.line
                ));
            }
        }
        let whose = |owner: &str, line: usize| -> Result<Whose, String> {
            if owner == MANAGER && !chats.iter().any(|(title, _)| title == owner) {
                return Ok(Whose::Manager);
            }
            chats
                .iter()
                .position(|(title, _)| title == owner)
                .map(|row| Whose::Chat {
                    identity: chats[row].1.clone(),
                    row: u32::try_from(row).unwrap_or(u32::MAX),
                })
                .ok_or_else(|| format!("line {line}: no chat {owner:?}"))
        };
        let marked = |what: &str, identity: &str| {
            lines.iter().any(|pooled| {
                pooled.what == what
                    && pooled.owner.as_deref().is_some_and(|owner| {
                        chats
                            .iter()
                            .any(|(title, made)| title == owner && made == identity)
                    })
            })
        };
        let mut requests: Vec<Request> = Vec::new();
        for pooled in &lines {
            if pooled.what != "run" && pooled.what != "wait" {
                continue;
            }
            let owner = pooled.owner.as_deref().unwrap_or_default();
            let whose = whose(owner, pooled.line)?;
            let index = match requests.iter().position(|request| request.whose == whose) {
                Some(index) => index,
                None => {
                    let (priority, side) = match &whose {
                        Whose::Chat { identity, .. } => {
                            (marked("priority", identity), marked("side-queue", identity))
                        }
                        Whose::Manager => (false, false),
                    };
                    requests.push(Request {
                        whose,
                        priority,
                        side,
                        runs: Vec::new(),
                        waits: Vec::new(),
                    });
                    requests.len() - 1
                }
            };
            let request = &mut requests[index];
            if pooled.what == "run" {
                request.runs.push(pooled.clone());
            } else {
                request.waits.push(pooled.clone());
            }
        }
        for pooled in &lines {
            let Some(owner) = pooled.owner.as_deref() else {
                continue;
            };
            let Ok(Whose::Chat { identity, .. }) = whose(owner, pooled.line) else {
                continue;
            };
            let store = &mutator.chat_store;
            let written = match pooled.what.as_str() {
                "priority" => store.write_chat_high_priority(&identity, true),
                "side-queue" => store.write_chat_side_queue(&identity, true),
                _ => continue,
            };
            written.map_err(|error| {
                format!(
                    "line {}: mark {owner:?} in the chat store: {error:#}",
                    pooled.line
                )
            })?;
            let Some(entry) = mutator
                .chats
                .iter_mut()
                .find(|entry| entry.identity() == identity)
            else {
                continue;
            };
            if pooled.what == "priority" {
                entry.chat.high_priority = true;
            } else {
                entry.chat.side_queue = true;
            }
            entry.chat.bump_sidecar_revision();
        }
        let servers = lines
            .iter()
            .filter(|pooled| pooled.what == "server")
            .filter_map(|pooled| pooled.server.clone())
            .collect();
        let pool = Self {
            requests,
            servers,
            jobs,
            source,
            shared,
            began_ms,
            catalog: None,
        };
        pool.write_history(&lines)?;
        mutator.frames.invalidate();
        Ok(pool)
    }

    pub(super) fn show(&mut self, mutator: &mut Mutator) {
        let Some(panel) = mutator.test_jobs.as_ref() else {
            return;
        };
        // Drops the page's async catalog read against the temporary recording repo (which would
        // arrive non-deterministically) and injects the recorded checkout's catalog synchronously
        // instead.
        if panel.tab.reads_catalog() && panel.catalog.is_none() {
            let source = &self.source;
            let catalog = self
                .catalog
                .get_or_insert_with(|| {
                    crate::test_jobs::catalog::read_catalog_with(source, &[])
                        .map_err(|error| format!("{error:#}"))
                })
                .clone();
            if let Some(panel) = mutator.test_jobs.as_mut() {
                panel.catalog_read = None;
                panel.adopt_catalog(catalog);
            }
            mutator.frames.invalidate();
        }
        let now = seeddesk_core::clock::behaviour();
        if now >= mutator.next_test_jobs_refresh {
            self.read(mutator);
            mutator.next_test_jobs_refresh = now + TEST_JOBS_REFRESH_INTERVAL;
        }
        settle_history(mutator);
    }

    fn read(&self, mutator: &mut Mutator) {
        let Some(panel) = mutator.test_jobs.as_ref() else {
            return;
        };
        let scheduler_tab = panel.tab == crate::TestJobsTab::Scheduler;
        let cache = std::sync::Arc::clone(&panel.scheduler_cache);
        let now = seeddesk_core::clock::wall_since_epoch();
        let status =
            serde_json::from_value(self.status(u64::try_from(now.as_millis()).unwrap_or(u64::MAX)))
                .map_err(anyhow::Error::from);
        let (health, mut snapshot) = crate::test_jobs::read_with_status(
            &self.shared,
            &self.source,
            &[],
            &cache,
            status,
            now.as_secs_f64(),
        );
        snapshot.servers = self
            .servers
            .iter()
            .map(|alias| crate::gate_runners::ListedServer::new(alias))
            .collect();
        mutator.take_test_jobs_reading(health, Some(snapshot), scheduler_tab);
    }

    fn status(&self, now_ms: u64) -> Value {
        let since = now_ms.saturating_sub(self.began_ms);
        let seconds = |millis: u64| (millis + since) as f64 / 1000.0;
        let mut active = Vec::new();
        let mut runs = Vec::new();
        let mut queues: BTreeMap<&str, (u64, u64, f64)> = [MAIN_QUEUE, SIDE_QUEUE]
            .into_iter()
            .map(|queue| (queue, (0, 0, 0.0)))
            .collect();
        let mut busy: BTreeMap<String, (u64, f64, u64)> = BTreeMap::new();
        for (index, request) in self.requests.iter().enumerate() {
            let id = 101 + index as u64;
            let queue = if request.side { SIDE_QUEUE } else { MAIN_QUEUE };
            let longest = request
                .runs
                .iter()
                .map(|run| run.millis.unwrap_or(RUN_MS))
                .max()
                .unwrap_or(0);
            let mut cpu = 0.0;
            for run in &request.runs {
                let job = run.job.clone().unwrap_or_default();
                let (cpus, memory) = self.uses(&job);
                let runner = run
                    .server
                    .clone()
                    .unwrap_or_else(|| crate::gate_runners::LOCAL_VENUE.to_owned());
                let held = busy.entry(runner.clone()).or_default();
                held.0 += 1;
                held.1 += cpus;
                held.2 += memory;
                cpu += cpus;
                runs.push(json!({
                    "request": id,
                    "job": job,
                    "run": format!("footage-run-{}", run.line),
                    "runner": runner,
                    "seconds": seconds(run.millis.unwrap_or(RUN_MS)),
                    "cpu": cpus,
                    "ram": memory,
                }));
            }
            let held = queues.entry(queue).or_default();
            held.0 += 1;
            held.1 += request.waits.len() as u64;
            held.2 += cpu;
            let (priority, chat, kind, worktree) = match &request.whose {
                Whose::Chat { identity, row } => (
                    vec![
                        APP_TIER_MUTATOR,
                        if request.priority {
                            TIER_HIGH_PRIORITY
                        } else {
                            TIER_NORMAL
                        },
                        row_rank(Some(*row)),
                    ],
                    Some(identity.clone()),
                    "authoritative_gate",
                    format!("chat-{}-{identity}.gate", row + 1),
                ),
                Whose::Manager => (
                    vec![APP_TIER_MUTATOR, TIER_MERGE_MANAGER],
                    None,
                    "merge_manager",
                    MANAGER.to_owned(),
                ),
            };
            let wait_reasons: serde_json::Map<String, Value> = request
                .waits
                .iter()
                .filter_map(|wait| {
                    let after = wait.after.as_ref()?;
                    Some((
                        wait.job.clone().unwrap_or_default(),
                        json!({"code": "dependency", "blocker_job": after}),
                    ))
                })
                .collect();
            active.push(json!({
                "id": id,
                "worktree": worktree,
                "commit": format!("{:040x}", 0xc0ffee_u64 * id),
                "seconds": seconds(longest + ARRIVED_BEFORE_MS),
                "jobs": {"running": request.runs.len(), "waiting": request.waits.len()},
                "priority": priority,
                "queue": queue,
                "queued_jobs": request
                    .waits
                    .iter()
                    .map(|wait| wait.job.clone().unwrap_or_default())
                    .collect::<Vec<_>>(),
                "wait_reasons": wait_reasons,
                "request_kind": kind,
                "chat_id": chat,
            }));
        }
        let machine = |runner: &str, cpus: u64, memory: u64, own: (f64, u64)| {
            let (running, cpu, ram) = busy.get(runner).copied().unwrap_or_default();
            json!({
                "runner": runner,
                "running": running,
                "state": "online",
                "free": {
                    "cpu": (cpus as f64 - cpu - own.0).max(0.0),
                    "cpuCount": cpus,
                    "ram": memory.saturating_sub(ram + own.1),
                    "ramTotal": memory,
                    "swap": 0,
                },
            })
        };
        let machines: Vec<Value> = std::iter::once(machine(
            crate::gate_runners::LOCAL_VENUE,
            LOCAL_CPUS,
            LOCAL_MEMORY,
            (LOCAL_BUSY_CPUS, LOCAL_BUSY_MEMORY),
        ))
        .chain(
            self.servers
                .iter()
                .map(|alias| machine(alias, SERVER_CPUS, SERVER_MEMORY, (0.0, SERVER_BUSY_MEMORY))),
        )
        .collect();
        json!({
            "protocol_version": 1,
            "revision": 1 + since / TEST_JOBS_REFRESH_INTERVAL.as_millis().max(1) as u64,
            "slots": LOCAL_CPUS,
            "draining": false,
            "active": active,
            "waiting": [],
            "queues": queues
                .into_iter()
                .map(|(queue, (active, waiting, cpu))| {
                    (queue.to_owned(), json!({"active": active, "waiting": waiting, "cpu": cpu}))
                })
                .collect::<serde_json::Map<_, _>>(),
            "runs": runs,
            "machines": machines,
        })
    }

    /// The CPUs and bytes of memory `job` uses while it runs: by its kind,
    /// and a share of the memory its definition estimates.
    fn uses(&self, job: &str) -> (f64, u64) {
        let (kind, estimate) = self
            .jobs
            .get(job)
            .map_or(("other", DEFAULT_ESTIMATE_MIB), |(kind, mib)| {
                (kind.as_str(), *mib)
            });
        (cpus_of(kind), estimate * (1 << 20) * 5 / 8)
    }

    /// Writes finished done runs as per-job/per-machine SDScheduler CSV files ending
    /// HISTORY_QUIET_MS before began_ms.
    /// Writes nothing when there are no done lines, matching a pool that has published no history.
    fn write_history(&self, lines: &[PoolLine]) -> Result<(), String> {
        let done: Vec<&PoolLine> = lines
            .iter()
            .filter(|pooled| pooled.what == "done")
            .collect();
        if done.is_empty() {
            return Ok(());
        }
        let newest = self.began_ms.saturating_sub(HISTORY_QUIET_MS);
        let mut files: BTreeMap<PathBuf, String> = BTreeMap::new();
        let history = sdscheduler_ipc::history_dir(&self.shared);
        for (index, run) in done.iter().enumerate() {
            let job = run.job.as_deref().unwrap_or_default();
            let (kind, estimate) = self
                .jobs
                .get(job)
                .map_or(("other", DEFAULT_ESTIMATE_MIB), |(kind, mib)| {
                    (kind.as_str(), *mib)
                });
            let ended = newest.saturating_sub((done.len() - 1 - index) as u64 * HISTORY_SPACING_MS);
            let took = run.millis.unwrap_or_else(|| took_of(kind));
            let runner = match &run.server {
                Some(alias) => format!("server`{alias}`"),
                None => crate::gate_runners::LOCAL_VENUE.to_owned(),
            };
            let file = history.join(runner).join(format!("{job}.csv"));
            let rows = files
                .entry(file)
                .or_insert_with(|| format!("{HISTORY_CSV_HEADER}\n"));
            rows.push_str(&format!(
                "{ended},{},{},{},{},{},{},0\n",
                cpus_of(kind),
                estimate * (1 << 20) * 4 / 5,
                estimate * (1 << 20) / 2,
                64_u64 << 20,
                took as f64 / 1000.0,
                u8::from(run.passed != Some(true)),
            ));
        }
        for (file, rows) in files {
            if let Some(directory) = file.parent() {
                std::fs::create_dir_all(directory)
                    .map_err(|error| format!("make {}: {error}", directory.display()))?;
            }
            seeddesk_atomic_file::write(&file, rows)
                .map_err(|error| format!("write {}: {error:#}", file.display()))?;
        }
        Ok(())
    }
}

fn cpus_of(kind: &str) -> f64 {
    match kind {
        "build" => 7.5,
        "check" => 3.25,
        "tests" => 2.5,
        "vm" => 1.75,
        "format" => 0.5,
        _ => 1.0,
    }
}

fn took_of(kind: &str) -> u64 {
    match kind {
        "build" => 240_000,
        "check" => 95_000,
        "vm" => 310_000,
        "format" => 8_000,
        _ => 62_000,
    }
}

fn declared_jobs(source: &Path) -> Result<BTreeMap<String, (String, u64)>, String> {
    let file = source.join("TestJobDefinitions.json");
    let definitions = crate::test_jobs::read_definitions_with(&file, &[])
        .map_err(|error| format!("read the jobs {} declares: {error:#}", file.display()))?;
    #[derive(Deserialize)]
    struct Estimated {
        id: String,
        #[serde(default)]
        estimated_ram_mib: Option<u64>,
    }
    #[derive(Deserialize)]
    struct Estimates {
        jobs: Vec<Estimated>,
    }
    let estimates: BTreeMap<String, u64> = std::fs::read(&file)
        .ok()
        .and_then(|text| serde_json::from_slice::<Estimates>(&text).ok())
        .map(|estimates| {
            estimates
                .jobs
                .into_iter()
                .filter_map(|job| Some((job.id, job.estimated_ram_mib?)))
                .collect()
        })
        .unwrap_or_default();
    Ok(definitions
        .into_iter()
        .map(|definition| {
            let estimate = estimates
                .get(&definition.id)
                .copied()
                .unwrap_or(DEFAULT_ESTIMATE_MIB);
            (definition.id, (definition.kind, estimate))
        })
        .collect())
}

/// Drains background job-history read threads synchronously so playback does not depend on thread
/// arrival timing.
/// Loops because taking in a read may trigger the next; terminates because a page only re-reads
/// histories marked to read again.
fn settle_history(mutator: &mut Mutator) {
    loop {
        mutator.poll_test_jobs_history();
        // Looked at without counting a change to the page, which would lay
        // it out again for every time the recorder tells.
        if !mutator
            .test_jobs
            .as_ref()
            .is_some_and(|panel| panel.history_read.is_some())
        {
            return;
        }
        let Some(reading) = mutator
            .test_jobs
            .as_mut()
            .and_then(|panel| panel.history_read.as_mut())
        else {
            return;
        };
        // Wait for the answer, and hand it to the next poll as if it had
        // just arrived.
        let (sender, receiver) = mpsc::sync_channel(1);
        let finished = std::mem::replace(&mut reading.receiver, receiver).recv();
        let _ = sender.send(
            finished.unwrap_or_else(|_| Err("the reading stopped before it finished".to_owned())),
        );
    }
}

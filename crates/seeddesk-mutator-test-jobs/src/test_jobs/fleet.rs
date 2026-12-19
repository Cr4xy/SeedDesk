//! `SDScheduler`'s live work as the Test Jobs page shows it: what runs and
//! whose it is, what waits, and what each machine has, built on the reading
//! thread from `SDScheduler`'s JSON status reply so that a frame only draws it.

use std::collections::{BTreeMap, HashMap};

use super::{Definition, Measurement};

/// The row an owner link of the scheduler's work names, beside the hash of
/// the requester it was drawn for.
pub const FLEET_LINK_ROW: u64 = 1 << 40;

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum OwnerKind {
    Chat(String),
    MergeManager,
    FlakeHunt,
    ReleaseGate,
    /// A build of an asset repository's apps.
    AppBuild,
    TerminalGate,
    TerminalCommand,
    /// The scheduler's own upkeep, which no gate asked for.
    Upkeep,
    Other,
}

pub fn chat_identity(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The standing category of an unchanged app's rebuild for a new canonical
/// commit, served after the chats.
pub const APP_REBUILD: i64 = 3;

/// The standing category of the Release Gate's checks, served after the
/// chats and app rebuilds and before the Flake Hunt.
pub const RELEASE_GATE: i64 = 4;

impl OwnerKind {
    pub fn of(requester: Option<&str>) -> Self {
        let Some(requester) = requester else {
            return Self::Upkeep;
        };
        if chat_identity(requester) {
            Self::Chat(requester.to_owned())
        } else if requester == "merge-manager" || requester.starts_with("merge-manager:") {
            Self::MergeManager
        } else if requester.starts_with("hunt:") {
            Self::FlakeHunt
        } else if requester.starts_with("release-gate:") {
            Self::ReleaseGate
        } else if requester.starts_with("app-repository-build:") {
            Self::AppBuild
        } else if requester.starts_with("canonical:") {
            Self::TerminalGate
        } else if requester.starts_with("host-manual-") {
            Self::TerminalCommand
        } else {
            Self::Other
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum RunState {
    Starting,
    Running,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FleetRun {
    /// Its owner, by place in [`Fleet::owners`].
    pub owner: usize,
    pub name: String,
    pub kind: String,
    /// Where it runs: `local` or a server's address/alias.
    pub machine: String,
    pub state: RunState,
    /// When its machine was granted, in Unix seconds.
    pub started_unix: Option<f64>,
    pub cpus: Option<f64>,
    pub memory: Option<u64>,
    /// How long its passing runs take on its machine, or anywhere.
    pub typical: Option<f64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum Waits {
    Next,
    Ready,
    NoMachine,
    Held,
    Earlier,
    After(String),
    NotYet,
    Unknown,
}

impl Waits {
    /// Whether it starts once a machine has room.
    pub fn ready(&self) -> bool {
        matches!(self, Self::Next | Self::Ready)
    }
}

/// One waiting job.
#[derive(Clone, Debug, PartialEq)]
pub struct FleetJob {
    pub name: String,
    pub kind: String,
    pub waits: Waits,
    pub machines: Vec<String>,
}

impl FleetJob {
    pub fn local_only(&self) -> bool {
        !self.machines.is_empty()
            && self
                .machines
                .iter()
                .all(|machine| machine == crate::gate_runners::LOCAL_VENUE)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FleetOwner {
    pub requester: String,
    pub kind: OwnerKind,
    pub label: Option<String>,
    pub standing: Option<(i64, Option<u64>)>,
    pub revision: Option<String>,
    pub repositories: Vec<String>,
    pub arrived: Option<f64>,
    pub running: usize,
    pub waiting: Vec<FleetJob>,
    pub held_captures: usize,
    pub possible_copies: usize,
    pub possible_rebuilds: usize,
    pub refusals: Vec<(String, String, Option<String>)>,
}

impl FleetOwner {
    pub fn ready_count(&self) -> usize {
        self.waiting.iter().filter(|job| job.waits.ready()).count()
    }

    pub fn has_preparations(&self) -> bool {
        self.possible_copies != 0 || self.possible_rebuilds != 0
    }

    pub fn local_only(&self) -> bool {
        !self.waiting.is_empty() && self.waiting.iter().all(FleetJob::local_only)
    }

    pub fn high_priority(&self) -> bool {
        self.standing.is_some_and(|(category, _)| category == 0)
    }

    /// What a press on its name finds it by: the hash of its requester.
    pub fn link(&self) -> (u64, i64) {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        self.requester.hash(&mut hash);
        (FLEET_LINK_ROW, hash.finish() as i64)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FleetMachine {
    pub venue: String,
    pub ready: bool,
    pub failed_checks: Vec<String>,
    pub state: Option<String>,
    pub unusable: Option<String>,
    pub holds: Vec<String>,
    pub lock_screen: bool,
    pub runs: usize,
    pub cpus_busy: Option<f64>,
    pub cpus: Option<f64>,
    pub memory_used: Option<u64>,
    pub memory_total: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fleet {
    pub room_queue_complete: bool,
    pub owners: Vec<FleetOwner>,
    pub runs: Vec<FleetRun>,
    pub machines: Vec<FleetMachine>,
    pub granted: Option<usize>,
}

impl Fleet {
    pub fn ready_count(&self) -> usize {
        self.owners.iter().map(FleetOwner::ready_count).sum()
    }

    pub fn waiting_count(&self) -> usize {
        self.owners.iter().map(|owner| owner.waiting.len()).sum()
    }

    pub fn owner_by_link(&self, link: (u64, i64)) -> Option<&FleetOwner> {
        self.owners.iter().find(|owner| owner.link() == link)
    }
}

pub fn from_sdscheduler_status(
    status: &seeddesk_workflow::sdscheduler_ipc::OverallStatus,
    read_unix: f64,
    definitions: &[Definition],
    measurements: &BTreeMap<String, Measurement>,
    machine_measurements: &BTreeMap<String, BTreeMap<String, Measurement>>,
) -> Fleet {
    use seeddesk_workflow::sdscheduler_ipc::{
        mutator_tier, row_from_rank, TIER_APP_REBUILD, TIER_FLAKE_HUNT, TIER_HIGH_PRIORITY,
        TIER_MERGE_MANAGER, TIER_RELEASE_GATE,
    };
    let declared: HashMap<&str, &str> = definitions
        .iter()
        .map(|definition| (definition.id.as_str(), definition.kind.as_str()))
        .collect();
    let standing_of = |priority: &[i64], request_kind: Option<&str>| -> (i64, Option<u64>) {
        let rank = match mutator_tier(priority) {
            Some(tier) if tier >= TIER_HIGH_PRIORITY => 0,
            Some(tier) if tier >= TIER_MERGE_MANAGER => 1,
            Some(tier) if tier <= TIER_FLAKE_HUNT => 5,
            Some(tier) if tier <= TIER_RELEASE_GATE => RELEASE_GATE,
            Some(tier) if tier <= TIER_APP_REBUILD => APP_REBUILD,
            _ => match request_kind {
                Some("merge_manager") => 1,
                Some("release_gate") => RELEASE_GATE,
                Some("flake_hunt") => 5,
                _ => 2,
            },
        };
        let row = priority.get(2).copied().and_then(row_from_rank);
        (rank, row)
    };
    let app_build_repos = |attempt_id: Option<&str>, queue: &str| -> Vec<String> {
        if let Some(rest) = attempt_id.and_then(|id| id.strip_prefix("asset-build:")) {
            let repo = rest.split(':').next().unwrap_or("");
            if !repo.is_empty() {
                return vec![repo.to_owned()];
            }
        }
        queue
            .strip_prefix("asset-")
            .filter(|name| !name.is_empty())
            .map(|name| vec![name.to_owned()])
            .unwrap_or_default()
    };
    let owner_kind_of = |chat_id: Option<&str>,
                         request_kind: Option<&str>,
                         attempt_id: Option<&str>,
                         queue: &str,
                         worktree: &str|
     -> (String, OwnerKind, Vec<String>) {
        if let Some(chat) = chat_id.filter(|id| chat_identity(id)) {
            return (
                chat.to_owned(),
                OwnerKind::Chat(chat.to_owned()),
                Vec::new(),
            );
        }
        match request_kind {
            Some("merge_manager") => (
                "merge-manager".to_owned(),
                OwnerKind::MergeManager,
                Vec::new(),
            ),
            Some("app_build") => {
                let repos = app_build_repos(attempt_id, queue);
                let key = if let Some(repo) = repos.first() {
                    format!("app-repository-build:{repo}")
                } else {
                    format!("app-repository-build:{worktree}")
                };
                (key, OwnerKind::AppBuild, repos)
            }
            Some("flake_hunt") => (format!("hunt:{worktree}"), OwnerKind::FlakeHunt, Vec::new()),
            Some("release_gate") => (
                format!("release-gate:{worktree}"),
                OwnerKind::ReleaseGate,
                Vec::new(),
            ),
            Some("diagnostic" | "adhoc") => (
                format!("host-manual-{worktree}"),
                OwnerKind::TerminalCommand,
                Vec::new(),
            ),
            Some("unconfirmed") => (
                format!("unconfirmed:{worktree}"),
                OwnerKind::Other,
                Vec::new(),
            ),
            _ => (
                format!("canonical:{worktree}"),
                OwnerKind::TerminalGate,
                Vec::new(),
            ),
        }
    };

    let mut owners: Vec<FleetOwner> = Vec::new();
    let mut requester_to_owner: HashMap<String, usize> = HashMap::new();
    let mut request_to_owner: HashMap<u64, usize> = HashMap::new();
    let mut request_counts: Vec<usize> = Vec::new();
    let better_standing = |current: Option<(i64, Option<u64>)>,
                           candidate: (i64, Option<u64>)|
     -> Option<(i64, Option<u64>)> {
        match current {
            None => Some(candidate),
            Some(existing) if candidate < existing => Some(candidate),
            Some(existing) => Some(existing),
        }
    };
    let online_runners: Vec<&str> = status
        .machines
        .iter()
        .filter(|machine| machine.state == "online")
        .map(|machine| machine.runner.as_str())
        .collect();
    let is_ineligible = |code: &str| matches!(code, "capability" | "capacity_memory");
    let is_redirect = |code: &str| matches!(code, "only_on" | "build_group");
    for active in &status.active {
        let (requester, kind, repos) = owner_kind_of(
            active.chat_id.as_deref(),
            active.request_kind.as_deref(),
            active.attempt_id.as_deref(),
            &active.queue,
            &active.worktree,
        );
        let standing = standing_of(&active.priority, active.request_kind.as_deref());
        let waiting_count = active.jobs.get("waiting").copied().unwrap_or(0) as usize;
        let running_count = active.jobs.get("running").copied().unwrap_or(0) as usize;
        let arrived = (read_unix - active.seconds).max(0.0);
        let idx = if let Some(&existing) = requester_to_owner.get(&requester) {
            existing
        } else {
            let idx = owners.len();
            requester_to_owner.insert(requester.clone(), idx);
            request_counts.push(0);
            owners.push(FleetOwner {
                requester,
                kind,
                label: Some(format!("request #{}", active.id)),
                standing: Some(standing),
                revision: (!active.commit.is_empty()).then(|| active.commit.clone()),
                repositories: repos,
                arrived: Some(arrived),
                running: 0,
                waiting: Vec::new(),
                held_captures: 0,
                possible_copies: 0,
                possible_rebuilds: 0,
                refusals: Vec::new(),
            });
            idx
        };
        request_to_owner.insert(active.id, idx);
        request_counts[idx] += 1;
        let owner = &mut owners[idx];
        owner.standing = better_standing(owner.standing, standing);
        if owner.revision.is_none() && !active.commit.is_empty() {
            owner.revision = Some(active.commit.clone());
        }
        owner.arrived = Some(owner.arrived.map_or(arrived, |prev| prev.min(arrived)));
        if request_counts[idx] > 1 {
            owner.label = Some(format!("{} requests", request_counts[idx]));
        }
        let mut saw_ready = owner.waiting.iter().any(|job| job.waits.ready());
        let push_refusal = |refusals: &mut Vec<(String, String, Option<String>)>,
                            venue: &str,
                            cause: &str,
                            reason: Option<&str>| {
            let entry = (
                venue.to_owned(),
                cause.to_owned(),
                reason.map(str::to_owned),
            );
            if !refusals.contains(&entry) {
                refusals.push(entry);
            }
        };
        if !active.queued_jobs.is_empty() {
            for job_name in &active.queued_jobs {
                let kind = active
                    .queued_job_kinds
                    .get(job_name)
                    .map(String::as_str)
                    .or_else(|| declared.get(job_name.as_str()).copied())
                    .unwrap_or("other")
                    .to_owned();
                let mut machines = Vec::new();
                let waits = if let Some(wr) = active.wait_reasons.get(job_name) {
                    let all_ineligible = !wr.machines.is_empty()
                        && if online_runners.is_empty() {
                            wr.machines.iter().all(|m| is_ineligible(&m.code))
                        } else {
                            online_runners.iter().all(|runner| {
                                wr.machines
                                    .iter()
                                    .any(|m| m.runner == *runner && is_ineligible(&m.code))
                            })
                        };
                    if all_ineligible {
                        Waits::NoMachine
                    } else {
                        for m in &wr.machines {
                            if !is_ineligible(&m.code) && !machines.contains(&m.runner) {
                                machines.push(m.runner.clone());
                            }
                        }
                        let (effective_code, effective_blocker) =
                            if !is_ineligible(&wr.code) && !is_redirect(&wr.code) {
                                (wr.code.as_str(), wr.blocker_job.as_deref())
                            } else if let Some(m) = wr
                                .machines
                                .iter()
                                .find(|m| !is_ineligible(&m.code) && !is_redirect(&m.code))
                            {
                                (m.code.as_str(), m.blocker_job.as_deref())
                            } else {
                                ("ready", None)
                            };
                        match effective_code {
                            "dependency" | "workspace_lock" => Waits::After(
                                effective_blocker
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| "prerequisite".to_owned()),
                            ),
                            "queue_fairness" | "home" => Waits::Earlier,
                            "preparing_workspace" => Waits::Held,
                            _ => {
                                if !saw_ready {
                                    saw_ready = true;
                                    Waits::Next
                                } else {
                                    Waits::Ready
                                }
                            }
                        }
                    }
                } else if !saw_ready {
                    saw_ready = true;
                    Waits::Next
                } else {
                    Waits::Ready
                };
                if waits.ready() {
                    if let Some(wr) = active.wait_reasons.get(job_name) {
                        for m in &wr.machines {
                            match m.code.as_str() {
                                "cpu" => {
                                    push_refusal(
                                        &mut owner.refusals,
                                        &m.runner,
                                        "resource_fit",
                                        Some("cpu"),
                                    );
                                }
                                "memory" => {
                                    push_refusal(
                                        &mut owner.refusals,
                                        &m.runner,
                                        "resource_fit",
                                        Some("memory"),
                                    );
                                }
                                "memory_reserved" => {
                                    push_refusal(
                                        &mut owner.refusals,
                                        &m.runner,
                                        "resource_fit",
                                        Some("memory_reserved"),
                                    );
                                }
                                "cpu_and_memory" => {
                                    push_refusal(
                                        &mut owner.refusals,
                                        &m.runner,
                                        "resource_fit",
                                        Some("cpu"),
                                    );
                                    push_refusal(
                                        &mut owner.refusals,
                                        &m.runner,
                                        "resource_fit",
                                        Some("memory"),
                                    );
                                }
                                "cpu_and_memory_reserved" => {
                                    push_refusal(
                                        &mut owner.refusals,
                                        &m.runner,
                                        "resource_fit",
                                        Some("cpu"),
                                    );
                                    push_refusal(
                                        &mut owner.refusals,
                                        &m.runner,
                                        "resource_fit",
                                        Some("memory_reserved"),
                                    );
                                }
                                "disk" => {
                                    push_refusal(
                                        &mut owner.refusals,
                                        &m.runner,
                                        "resource_fit",
                                        Some("disk"),
                                    );
                                }
                                "exclusive"
                                | "backfill"
                                | "preparing_workspace"
                                | "queue_fairness"
                                | "home"
                                | "probe" => {
                                    push_refusal(&mut owner.refusals, &m.runner, &m.code, None);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                owner.waiting.push(FleetJob {
                    name: job_name.clone(),
                    kind,
                    waits,
                    machines,
                });
            }
        } else {
            let base_idx = owner.waiting.len();
            for index in 0..waiting_count.min(64) {
                owner.waiting.push(FleetJob {
                    name: format!("request #{} queued job {}", active.id, index + 1),
                    kind: "other".to_owned(),
                    waits: if base_idx + index == 0 && !saw_ready {
                        saw_ready = true;
                        Waits::Next
                    } else {
                        Waits::Ready
                    },
                    machines: Vec::new(),
                });
            }
        }
        let _ = running_count;
    }
    for waiting in &status.waiting {
        let (requester, kind, repos) = owner_kind_of(
            waiting.chat_id.as_deref(),
            waiting.request_kind.as_deref(),
            waiting.attempt_id.as_deref(),
            &waiting.queue,
            &waiting.worktree,
        );
        let standing = standing_of(&waiting.priority, waiting.request_kind.as_deref());
        let arrived = (read_unix - waiting.seconds).max(0.0);
        let idx = if let Some(&existing) = requester_to_owner.get(&requester) {
            existing
        } else {
            let idx = owners.len();
            requester_to_owner.insert(requester.clone(), idx);
            request_counts.push(0);
            owners.push(FleetOwner {
                requester,
                kind,
                label: Some(format!("request #{}", waiting.id)),
                standing: Some(standing),
                revision: None,
                repositories: repos,
                arrived: Some(arrived),
                running: 0,
                waiting: Vec::new(),
                held_captures: 0,
                possible_copies: 0,
                possible_rebuilds: 0,
                refusals: Vec::new(),
            });
            idx
        };
        request_to_owner.insert(waiting.id, idx);
        request_counts[idx] += 1;
        let owner = &mut owners[idx];
        owner.standing = better_standing(owner.standing, standing);
        owner.arrived = Some(owner.arrived.map_or(arrived, |prev| prev.min(arrived)));
        if request_counts[idx] > 1 {
            owner.label = Some(format!("{} requests", request_counts[idx]));
        }
        if !waiting.queued_jobs.is_empty() {
            for job_name in &waiting.queued_jobs {
                let kind = waiting
                    .queued_job_kinds
                    .get(job_name)
                    .map(String::as_str)
                    .or_else(|| declared.get(job_name.as_str()).copied())
                    .unwrap_or("other")
                    .to_owned();
                owner.waiting.push(FleetJob {
                    name: job_name.clone(),
                    kind,
                    waits: Waits::Ready,
                    machines: Vec::new(),
                });
            }
        } else {
            let room = 64usize.saturating_sub(owner.waiting.len());
            for index in 0..(waiting.jobs as usize).min(room) {
                owner.waiting.push(FleetJob {
                    name: format!("request #{} queued job {}", waiting.id, index + 1),
                    kind: "other".to_owned(),
                    waits: Waits::Ready,
                    machines: Vec::new(),
                });
            }
        }
    }

    let mut runs = Vec::new();
    for run in &status.runs {
        let owner = *request_to_owner.entry(run.request).or_insert_with(|| {
            let idx = owners.len();
            owners.push(FleetOwner {
                requester: format!("request:{}", run.request),
                kind: OwnerKind::Other,
                label: Some(format!("request #{}", run.request)),
                standing: None,
                revision: None,
                repositories: Vec::new(),
                arrived: None,
                running: 0,
                waiting: Vec::new(),
                held_captures: 0,
                possible_copies: 0,
                possible_rebuilds: 0,
                refusals: Vec::new(),
            });
            idx
        });
        let decl_lookup = run.base_job.as_deref().unwrap_or(run.job.as_str());
        let history_lookup = run.history_key.as_deref().unwrap_or(decl_lookup);
        let kind = run
            .kind
            .as_deref()
            .or_else(|| declared.get(decl_lookup).copied())
            .unwrap_or("other")
            .to_owned();
        let typical = machine_measurements
            .get(&run.runner)
            .and_then(|jobs| jobs.get(history_lookup))
            .or_else(|| measurements.get(history_lookup))
            .and_then(Measurement::average_seconds);
        runs.push(FleetRun {
            owner,
            name: run.job.clone(),
            kind,
            machine: run.runner.clone(),
            state: RunState::Running,
            started_unix: Some((read_unix - run.seconds).max(0.0)),
            cpus: run.cpu,
            memory: run.ram,
            typical,
        });
        owners[owner].running += 1;
    }
    // Surface preparing_workspace requests so the Running tab does not falsely show idle before the
    // first job starts.
    for active in &status.active {
        if active.phase.as_deref() != Some("preparing_workspace") {
            continue;
        }
        let Some(&owner) = request_to_owner.get(&active.id) else {
            continue;
        };
        if runs.iter().any(|r| r.owner == owner) {
            continue;
        }
        let machine = active
            .preparing_runners
            .first()
            .cloned()
            .unwrap_or_else(|| crate::gate_runners::LOCAL_VENUE.to_owned());
        runs.push(FleetRun {
            owner,
            name: format!("Preparing workspace (request #{})", active.id),
            kind: "build".to_owned(),
            machine,
            state: RunState::Starting,
            started_unix: Some((read_unix - active.seconds).max(0.0)),
            cpus: None,
            memory: None,
            typical: None,
        });
        owners[owner].running += 1;
    }

    let mut machines: Vec<FleetMachine> = status
        .machines
        .iter()
        .map(|machine| {
            let (cpus_busy, cpus, memory_used, memory_total) = match &machine.free {
                Some(free) => {
                    let total_cpus = free.cpu_count as f64;
                    let busy = (total_cpus - free.cpu).clamp(0.0, total_cpus);
                    let (used, total) = match free.ram_total {
                        Some(ram_total) if ram_total >= free.ram => {
                            (Some(ram_total - free.ram), Some(ram_total))
                        }
                        Some(ram_total) => (Some(0), Some(ram_total)),
                        None => (None, None),
                    };
                    (Some(busy), Some(total_cpus), used, total)
                }
                None => (None, None, None, None),
            };
            let ready = machine.state == "online";
            let unusable = (!ready && machine.state != "disabled").then(|| {
                machine
                    .reason
                    .clone()
                    .unwrap_or_else(|| machine.state.clone())
            });
            FleetMachine {
                venue: machine.runner.clone(),
                ready,
                failed_checks: Vec::new(),
                state: Some(machine.state.clone()),
                unusable,
                holds: Vec::new(),
                lock_screen: false,
                runs: machine.running as usize,
                cpus_busy,
                cpus,
                memory_used,
                memory_total,
            }
        })
        .collect();
    machines.sort_by_key(|machine| machine.venue != crate::gate_runners::LOCAL_VENUE);

    Fleet {
        room_queue_complete: true,
        owners,
        runs,
        machines,
        granted: None,
    }
}

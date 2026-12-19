//! Running/Queue pages and summary tiles for crate::test_jobs::fleet plus off-scheduler machine
//! work.
//! Wait/hold reasons map scheduler codes directly (nothing is reordered, fitted, or forecast), and
//! raw identities never appear (chats use titles, servers use aliases, jobs use declared names).

use super::*;
use crate::test_jobs::fleet::{Fleet, FleetOwner, OwnerKind, RunState, Waits};

/// One row of the Running page's table: a running job, or a process
/// outside the scheduler.
#[derive(Clone, Debug, PartialEq)]
pub struct FleetRunLine {
    pub name: String,
    pub kind: String,
    pub machine: String,
    pub remote: bool,
    /// Where it is in its run, said in place of its usual time, while it is
    /// not simply running.
    pub state: Option<String>,
    pub elapsed: Option<f64>,
    pub typical: Option<f64>,
    pub cpus: Option<f64>,
    pub memory: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OwnerTitleLine {
    pub owner: Owner,
    pub summary: String,
}

pub(super) const FLEET_RUNNING_COLUMNS: [ColumnSpec; 5] = [
    column("p0381", 0, false, None),
    column("fleet.column.machine", 170, false, None),
    column("p0383", 0, false, None),
    column("column.cpus", 70, true, None),
    column("fleet.column.memory", 120, true, None),
];

fn text(key: &'static str) -> &'static str {
    panel_text(key)
}

/// What an owner of `kind` is called, a chat by its title, and whether
/// its name leads to it.
pub(super) fn owner_words(
    kind: &OwnerKind,
    chat_title: &dyn Fn(&str) -> Option<String>,
) -> (String, bool) {
    match kind {
        OwnerKind::Chat(identity) => (
            chat_title(identity)
                .unwrap_or_else(|| panel_format("p0351", &[("value0", &identity[..8])])),
            true,
        ),
        OwnerKind::MergeManager => (text("p0349").to_owned(), true),
        OwnerKind::FlakeHunt => (text("p0350").to_owned(), false),
        OwnerKind::ReleaseGate => (text("release_gate.title").to_owned(), false),
        OwnerKind::AppBuild => (text("fleet.owner.app_build").to_owned(), false),
        OwnerKind::TerminalGate => (text("fleet.owner.terminal_gate").to_owned(), false),
        OwnerKind::TerminalCommand => (text("fleet.owner.terminal_command").to_owned(), false),
        OwnerKind::Upkeep => (text("fleet.owner.upkeep").to_owned(), false),
        OwnerKind::Other => (text("p0352").to_owned(), false),
    }
}

pub(super) fn fleet_owner(
    owner: &FleetOwner,
    chat_title: &dyn Fn(&str) -> Option<String>,
) -> Owner {
    if owner.kind == OwnerKind::AppBuild {
        return app_build_owner(owner);
    }
    let (name, link) = owner_words(&owner.kind, chat_title);
    Owner {
        name,
        label: owner.label.clone().unwrap_or_default(),
        high_priority: owner.high_priority(),
        link: link.then(|| owner.link()),
    }
}

/// A build of an asset repository's apps: an unchanged app's rebuild for a
/// new canonical commit, served after the chats, or the repository's own
/// new commit, served with the Merge Manager, each with its repository.
fn app_build_owner(owner: &FleetOwner) -> Owner {
    let repositories = owner.repositories.join(", ");
    let (name, label) = match owner.standing.map(|(category, _)| category) {
        Some(crate::test_jobs::fleet::APP_REBUILD) | None => (
            text("fleet.owner.app_build").to_owned(),
            [
                repositories,
                owner
                    .revision
                    .as_deref()
                    .map(|revision| revision.chars().take(10).collect())
                    .unwrap_or_default(),
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · "),
        ),
        Some(_) => (
            text("p0346").to_owned(),
            if repositories.is_empty() {
                String::new()
            } else {
                panel_format("p0347", &[("repository", &repositories)])
            },
        ),
    };
    Owner {
        name,
        label,
        high_priority: owner.high_priority(),
        link: None,
    }
}

fn owner_summary(owner: &FleetOwner) -> String {
    let mut parts = Vec::new();
    if owner.running > 0 {
        parts.push(panel_format(
            "p0360",
            &[("value0", &owner.running.to_string())],
        ));
    }
    if !owner.waiting.is_empty() {
        parts.push(panel_format(
            "fleet.summary.waiting",
            &[("value0", &owner.waiting.len().to_string())],
        ));
    }
    parts.join(" · ")
}

fn age(snapshot: &Snapshot, measured_unix: f64) -> f64 {
    (snapshot.read_unix - measured_unix).max(0.0)
}

pub(super) fn running_lines(
    snapshot: &Snapshot,
    fleet: &Fleet,
    chat_title: &dyn Fn(&str) -> Option<String>,
    _font: &Font,
    _width: i32,
) -> Vec<TestJobsLine> {
    let mut lines = Vec::new();
    if fleet.runs.is_empty() {
        let waiting = fleet.waiting_count() as u64;
        lines.push(TestJobsLine::Empty {
            title: text("fleet.empty.running").to_owned(),
            detail: if waiting > 0 {
                crate::panels_localization::count("queue.unstarted", waiting)
            } else {
                text("fleet.empty.running.idle").to_owned()
            },
        });
    }
    for (index, owner) in fleet.owners.iter().enumerate() {
        let runs: Vec<_> = fleet.runs.iter().filter(|run| run.owner == index).collect();
        if runs.is_empty() {
            continue;
        }
        lines.push(TestJobsLine::OwnerTitle(OwnerTitleLine {
            owner: fleet_owner(owner, chat_title),
            summary: owner_summary(owner),
        }));
        for run in runs {
            lines.push(TestJobsLine::FleetRun(FleetRunLine {
                name: run.name.clone(),
                kind: run.kind.clone(),
                machine: snapshot.venue_name(&run.machine),
                remote: run.machine != LOCAL_VENUE,
                state: match run.state {
                    RunState::Running => None,
                    RunState::Starting => Some(text("fleet.state.starting").to_owned()),
                },
                elapsed: run.started_unix.map(|started| age(snapshot, started)),
                typical: run.typical,
                cpus: run.cpus,
                memory: run.memory,
            }));
        }
        lines.push(TestJobsLine::Gap);
    }
    lines
}

pub(super) fn queue_lines(
    fleet: &Fleet,
    snapshot: &Snapshot,
    chat_title: &dyn Fn(&str) -> Option<String>,
    font: &Font,
    width: i32,
    columns: usize,
) -> Vec<TestJobsLine> {
    use crate::panels_localization::count;
    let ready = fleet.ready_count() as u64;
    let headline = match (fleet.room_queue_complete, ready) {
        (true, 0) => text("queue.none").to_owned(),
        (false, 0) => text("queue.unconfirmed").to_owned(),
        (true, _) => count("queue.ready", ready),
        (false, _) => count("queue.at_least", ready),
    };
    let waiting = fleet.waiting_count();
    let held_captures: usize = fleet.owners.iter().map(|owner| owner.held_captures).sum();
    if waiting == 0 && held_captures == 0 && !fleet.owners.iter().any(FleetOwner::has_preparations)
    {
        let running = fleet.runs.len() as u64;
        return vec![TestJobsLine::Empty {
            title: headline,
            detail: if running > 0 {
                count("fleet.empty.queue.running", running)
            } else {
                text("fleet.empty.queue.idle").to_owned()
            },
        }];
    }
    let mut lines = catalog::wrapped(font, width, &headline, TestJobsLine::Prose);
    let mut reasons = [0_u64; 6];
    reasons[1] = held_captures as u64;
    for job in fleet.owners.iter().flat_map(|owner| &owner.waiting) {
        let index = match job.waits {
            Waits::Next | Waits::Ready => continue,
            Waits::After(_) => 0,
            Waits::Held => 1,
            Waits::Earlier => 2,
            Waits::NotYet => 3,
            Waits::NoMachine => 4,
            Waits::Unknown => 5,
        };
        reasons[index] += 1;
    }
    for (key, number) in [
        "queue.after",
        "queue.held",
        "queue.earlier",
        "queue.not_yet",
        "queue.no_machine",
        "queue.unknown",
    ]
    .into_iter()
    .zip(reasons)
    {
        if number > 0 {
            lines.extend(catalog::wrapped(
                font,
                width,
                &count(key, number),
                TestJobsLine::Prose,
            ));
        }
    }
    lines.push(TestJobsLine::Gap);
    if waiting > 0 {
        lines.push(TestJobsLine::FleetLegend);
    }
    let mut position = 0;
    for (index, owner) in fleet.owners.iter().enumerate() {
        if owner.waiting.is_empty() && !owner.has_preparations() && owner.held_captures == 0 {
            continue;
        }
        position += 1;
        lines.push(TestJobsLine::Card(CardLine {
            position: Some(position),
            owner: fleet_owner(owner, chat_title),
            running: owner.running,
            queued: owner.waiting.len() as u64,
        }));
        if owner.held_captures > 0 {
            lines.extend(catalog::wrapped(
                font,
                width,
                &count("queue.held", owner.held_captures as u64),
                TestJobsLine::Status,
            ));
        }
        if owner.has_preparations() {
            let words = match (owner.possible_copies, owner.possible_rebuilds) {
                (copies @ 1.., rebuilds @ 1..) => panel_format(
                    "queue.both_kinds",
                    &[
                        ("copies", &count("queue.copies", copies as u64)),
                        ("rebuilds", &count("queue.rebuilds", rebuilds as u64)),
                    ],
                ),
                (copies, rebuilds) => {
                    let (key, number) = if copies > 0 {
                        ("queue.copies", copies)
                    } else {
                        ("queue.rebuilds", rebuilds)
                    };
                    crate::panels_localization::plural(
                        "queue.one_kind",
                        number as u64,
                        &[("work", &count(key, number as u64))],
                    )
                }
            };
            lines.extend(catalog::wrapped(font, width, &words, TestJobsLine::Status));
        }
        if owner.waiting.is_empty() {
            lines.push(TestJobsLine::Gap);
            continue;
        }
        let status = owner_status(fleet, owner, fleet.granted == Some(index), snapshot);
        if !status.is_empty() {
            lines.push(TestJobsLine::Status(status));
        }
        // Jobs no server can take say so, or an idle server beside a long
        // queue reads as a fault.
        if owner.local_only() {
            lines.push(TestJobsLine::Status(
                text(if owner.kind == OwnerKind::AppBuild {
                    "fleet.status.local_only.app_build"
                } else {
                    "fleet.status.local_only"
                })
                .to_owned(),
            ));
        }
        let mut cells = owner
            .waiting
            .iter()
            .map(|job| JobCell::Job {
                job: match &job.waits {
                    Waits::After(after) => {
                        panel_format("fleet.cell.after", &[("job", &job.name), ("after", after)])
                    }
                    Waits::Held => panel_format("fleet.cell.held", &[("job", &job.name)]),
                    Waits::Earlier => panel_format("fleet.cell.earlier", &[("job", &job.name)]),
                    Waits::Unknown => panel_format("queue.cell_unknown", &[("job", &job.name)]),
                    _ => job.name.clone(),
                },
                kind: job.kind.clone(),
                state: match job.waits {
                    Waits::Next => CellState::Next,
                    Waits::Ready => CellState::Ready,
                    Waits::Unknown => CellState::Unknown,
                    Waits::After(_) | Waits::Held | Waits::Earlier | Waits::NotYet => {
                        CellState::After
                    }
                    Waits::NoMachine => CellState::Elsewhere,
                },
            })
            .peekable();
        let shown = columns * 3;
        let mut row = 0;
        while cells.peek().is_some() && row < 3 {
            lines.push(TestJobsLine::Cells(cells.by_ref().take(columns).collect()));
            row += 1;
        }
        let more = owner.waiting.len().saturating_sub(shown) as u64;
        if more > 0 {
            lines.push(TestJobsLine::Cells(vec![JobCell::More(more)]));
        }
        lines.push(TestJobsLine::Gap);
    }
    lines
}

/// Why an owner's next job has not started, in a sentence: why its ready
/// jobs wait for room, else why the rest are not ready, as the scheduler's
/// lists say. `granted` says that the last decision started one of its jobs.
fn owner_status(fleet: &Fleet, owner: &FleetOwner, granted: bool, snapshot: &Snapshot) -> String {
    let has = |matches: fn(&Waits) -> bool| {
        owner
            .waiting
            .iter()
            .filter(|job| matches(&job.waits))
            .count() as u64
    };
    if has(Waits::ready) > 0 {
        // Only the machines that could run its jobs keep them waiting.
        let local_only = owner.local_only();
        let reasons: Vec<String> = fleet
            .machines
            .iter()
            .filter(|machine| !local_only || machine.venue == LOCAL_VENUE)
            .filter_map(|machine| {
                let words = machine_words(owner, machine, granted)?;
                Some(format!("{}: {words}", snapshot.venue_name(&machine.venue)))
            })
            .collect();
        if !reasons.is_empty() {
            return panel_format("fleet.status.room", &[("reasons", &reasons.join("; "))]);
        }
        return text(if granted {
            "fleet.status.starting"
        } else {
            "fleet.status.waiting_room"
        })
        .to_owned();
    }
    let no_machine = has(|waits| matches!(waits, Waits::NoMachine));
    if no_machine == owner.waiting.len() as u64 {
        return crate::panels_localization::count("fleet.status.no_machine", no_machine);
    }
    let key = if has(|waits| *waits == Waits::Held) == owner.waiting.len() as u64 {
        "fleet.status.held"
    } else if has(|waits| *waits == Waits::Earlier) == owner.waiting.len() as u64 {
        "fleet.status.earlier"
    } else if has(|waits| matches!(waits, Waits::After(_))) == owner.waiting.len() as u64 {
        "p0377"
    } else if has(|waits| *waits == Waits::NotYet) == owner.waiting.len() as u64 {
        "fleet.status.not_yet"
    } else if has(|waits| *waits == Waits::Unknown) == owner.waiting.len() as u64 {
        "queue.unknown_owner"
    } else {
        return String::new();
    };
    text(key).to_owned()
}

/// Why `machine` started none of `owner`'s ready jobs, as the last decision
/// said: what it refused its jobs for there, else why the machine took
/// nothing. `None` where it started one.
fn machine_words(
    owner: &FleetOwner,
    machine: &crate::test_jobs::fleet::FleetMachine,
    granted: bool,
) -> Option<String> {
    let refusals: Vec<_> = owner
        .refusals
        .iter()
        .filter(|(venue, _, _)| *venue == machine.venue)
        .map(|(_, cause, reason)| cause_words(cause, reason.as_deref()))
        .collect();
    if !refusals.is_empty() {
        return Some(refusals.join(", "));
    }
    if !machine.ready {
        return Some(checks_words(&machine.failed_checks));
    }
    if machine.unusable.is_some() {
        return Some(text("fleet.cause.machine_unusable").to_owned());
    }
    if let Some(hold) = machine.holds.first() {
        return Some(hold_words(hold));
    }
    Some(
        match machine.state.as_deref() {
            // The machine started a job: this owner's, or another's first.
            Some("grant") if granted => return None,
            Some("grant") => text("fleet.machine.not_evaluated"),
            Some("online") => return None,
            Some("draining") => text("fleet.machine.held"),
            Some("disabled") => text("fleet.machine.cannot"),
            Some("not_evaluated") => text("fleet.machine.not_evaluated"),
            Some("evaluated_holds") => text("fleet.machine.held"),
            Some("no_ready_placement") => text("fleet.machine.cannot"),
            _ => text("fleet.machine.unknown"),
        }
        .to_owned(),
    )
}

fn as_words(code: &str) -> String {
    code.replace('_', " ")
}

fn cause_words(cause: &str, reason: Option<&str>) -> String {
    let key = match cause {
        "cpu_busy_target" => "fleet.cause.cpu_busy_target",
        "resource_fit" => match reason.and_then(|resource| resource.split('/').next()) {
            Some("cpu") => "queue.room_cpu",
            Some("ram" | "memory") => "queue.room_memory",
            Some("memory_reserved") => "queue.room_memory_reserved",
            Some("disk") => "queue.room_disk",
            _ => "queue.room_unspecified",
        },
        "machine_unusable" => "fleet.cause.machine_unusable",
        "cpu_observation_missing" | "endpoint_cpu_metadata_missing" => {
            "fleet.cause.cpu_observation_missing"
        }
        "cpu_raw_demand_unknown" | "cpu_raw_infeasible" | "cpu_raw_forecast_inconsistent" => {
            "fleet.cause.cpu_raw"
        }
        "start_hold" | "resource_unusable" => {
            return reason.map_or_else(|| text("fleet.cause.start_hold").to_owned(), hold_words)
        }
        "prerequisite_unforecastable"
        | "admission_forecast_missing"
        | "delivery_unforecastable"
        | "alternate_evaluation_not_authorized" => "fleet.cause.plan",
        "preparing_workspace" => return "preparing its workspace".to_owned(),
        "exclusive" => return "waiting for an idle machine (unmeasured job)".to_owned(),
        "backfill" => return "held for an earlier waiting job".to_owned(),
        "queue_fairness" => return "saving queue fairness credit".to_owned(),
        "home" => return "held for another request's home job".to_owned(),
        "capacity_memory" => return "machine does not have enough total memory".to_owned(),
        "capability" => return "machine does not meet job requirements".to_owned(),
        "probe" => return "waiting for a fresh resource reading".to_owned(),
        other => return as_words(other),
    };
    text(key).to_owned()
}

fn hold_words(reason: &str) -> String {
    let key = match reason {
        "person_network_active" => "fleet.hold.person_network_active",
        "person_network_settling" => "fleet.hold.person_network_settling",
        "person_network_unknown" => "fleet.hold.person_network_unknown",
        "build_transfers_off" => "fleet.hold.build_transfers_off",
        "build_transfers_unknown" => "fleet.hold.build_transfers_unknown",
        "disk_smaller_than_job"
        | "disk_held_by_live_work"
        | "disk_held_by_planned_work"
        | "disk_held_by_live_and_planned_work" => "fleet.hold.disk",
        "desktop_pressure_cpu" => "fleet.hold.desktop_pressure_cpu",
        "desktop_pressure_memory" => "fleet.hold.desktop_pressure_memory",
        "desktop_pressure_io" => "fleet.hold.desktop_pressure_io",
        "desktop_pressure_unknown" => "fleet.hold.desktop_pressure_unknown",
        other => return as_words(other),
    };
    text(key).to_owned()
}

fn checks_words(checks: &[String]) -> String {
    let words: Vec<String> = checks
        .iter()
        .map(|check| {
            let key = match check.as_str() {
                "copying_history" => "fleet.check.copying_history",
                "disabled" => "fleet.check.disabled",
                "discovery_failed" => "fleet.check.discovery_failed",
                "background_work_starting" => "fleet.check.background_work_starting",
                "ssh_unreachable" => "fleet.check.ssh_unreachable",
                "ssh_timeout" => "fleet.check.ssh_timeout",
                other => return as_words(other),
            };
            text(key).to_owned()
        })
        .collect();
    if words.is_empty() {
        text("fleet.machine.not_ready").to_owned()
    } else {
        panel_format(
            "fleet.machine.not_ready_because",
            &[("why", &words.join(", "))],
        )
    }
}

/// The tiles above the pages: what runs, what waits, and each machine's
/// load, as many machines as four tiles hold.
pub(super) fn tiles(snapshot: &Snapshot, fleet: &Fleet) -> Vec<TileSpec> {
    let owners_running = fleet
        .owners
        .iter()
        .filter(|owner| owner.running > 0)
        .count();
    let owners_waiting = fleet
        .owners
        .iter()
        .filter(|owner| !owner.waiting.is_empty())
        .count();
    let waiting = fleet.waiting_count();
    let mut tiles = vec![
        TileSpec::plain(
            fleet.runs.len().to_string(),
            if fleet.runs.is_empty() {
                text("p0394").to_owned()
            } else {
                panel_format(
                    "p0400",
                    &[("value0", &plural(owners_running, "count.requesters"))],
                )
            },
        ),
        TileSpec::plain(
            match (fleet.room_queue_complete, waiting) {
                (true, _) => waiting.to_string(),
                (false, 0) => "–".to_owned(),
                (false, _) => panel_format("queue.lower_bound", &[("count", &waiting.to_string())]),
            },
            if !fleet.room_queue_complete {
                text("queue.tile_partial").to_owned()
            } else if waiting == 0 {
                text("p0395").to_owned()
            } else {
                panel_format(
                    "p0403",
                    &[("value0", &plural(owners_waiting, "count.requesters"))],
                )
            },
        ),
    ];
    const MACHINE_TILES: usize = 4;
    let (shown, folded) = if fleet.machines.len() > MACHINE_TILES {
        fleet.machines.split_at(MACHINE_TILES - 1)
    } else {
        (&fleet.machines[..], &[][..])
    };
    // A server that runs nothing while only jobs it cannot run wait says
    // why it stands idle.
    // A job no machine offers keeps no machine idle, and says so itself.
    let mut offered = fleet
        .owners
        .iter()
        .flat_map(|owner| &owner.waiting)
        .filter(|job| !job.machines.is_empty())
        .peekable();
    let only_local_waits =
        offered.peek().is_some() && offered.all(crate::test_jobs::fleet::FleetJob::local_only);
    tiles.extend(
        shown
            .iter()
            .map(|machine| machine_tile(snapshot, machine, only_local_waits)),
    );
    if !folded.is_empty() {
        tiles.push(TileSpec::plain(
            plural(folded.len(), "count.servers"),
            plural(
                folded.iter().map(|machine| machine.runs).sum(),
                "count.jobs",
            ),
        ));
    }
    tiles
}

fn machine_tile(
    snapshot: &Snapshot,
    machine: &crate::test_jobs::fleet::FleetMachine,
    only_local_waits: bool,
) -> TileSpec {
    let name = snapshot.venue_name(&machine.venue);
    if !machine.ready {
        return TileSpec {
            value: text("fleet.tile.not_ready").to_owned(),
            caption: format!("{name} · {}", checks_words(&machine.failed_checks)),
            attention: true,
        };
    }
    let jobs = plural(machine.runs, "count.jobs");
    let load = machine.cpus_busy.zip(machine.cpus);
    let value = match load {
        Some((busy, cpus)) => panel_format(
            "fleet.tile.cpus",
            &[
                ("busy", &describe_cpus(busy)),
                ("cpus", &describe_cpus(cpus)),
            ],
        ),
        None => jobs.clone(),
    };
    let mut caption = vec![name];
    if only_local_waits && machine.runs == 0 && machine.venue != LOCAL_VENUE {
        caption.push(text("fleet.tile.idle_local_only").to_owned());
    } else if load.is_some() {
        caption.push(jobs);
    }
    match (machine.memory_used, machine.memory_total) {
        (Some(used), Some(total)) => caption.push(panel_format(
            "fleet.tile.memory",
            &[
                ("used", &describe_bytes(used)),
                ("total", &describe_bytes(total)),
            ],
        )),
        _ if load.is_none() => caption.push(text("fleet.tile.unmeasured").to_owned()),
        _ => {}
    }
    if machine.lock_screen {
        // Behind its lock screen this computer's work may use every processor;
        // when the person comes back the newest runs give them back.
        caption.push(text("fleet.tile.lock_screen").to_owned());
    }
    TileSpec::plain(value, caption.join(" · "))
}

#[derive(Clone, Debug, PartialEq)]
pub struct TileSpec {
    pub value: String,
    pub caption: String,
    pub attention: bool,
}

impl TileSpec {
    pub(super) fn plain(value: String, caption: String) -> Self {
        Self {
            value,
            caption,
            attention: false,
        }
    }
}

pub(super) fn render_empty(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: &Area,
    title: &str,
    detail: &str,
) {
    let title_size = themed_text(|typography| typography.test_jobs.card_name);
    let size = test_jobs_text_size();
    let room = (area.width - 2 * content_inset()).max(1);
    let middle = area.x + area.width / 2;
    draw_centered_text(
        canvas,
        font,
        middle,
        area.y + area.height / 2 - metric(4),
        &fit_text_prefix(font, title, room, title_size),
        title_size,
        text_color(),
    );
    draw_centered_text(
        canvas,
        font,
        middle,
        area.y + area.height / 2 + metric(22),
        &fit_text_prefix(font, detail, room, size),
        size,
        muted_color(),
    );
}

pub(super) fn owner_title_name_left(area: &Area) -> i32 {
    area.x + content_inset()
}

pub(super) fn render_owner_title(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: &Area,
    line: &OwnerTitleLine,
) {
    let size = themed_text(|typography| typography.test_jobs.card_name);
    let small = small_text_size();
    let middle = area.y + area.height / 2 + metric(3);
    let text_y = middle + metric(5);
    let right = area.x + area.width - content_inset();
    fill_rect(
        canvas,
        area.x,
        area.y + area.height - 1,
        area.width,
        1,
        track_color(),
    );
    let summary_width = text_width(font, &line.summary, small).ceil() as i32;
    draw_text_right_aligned(
        canvas,
        font,
        right,
        text_y - metric(1),
        &line.summary,
        small,
        muted_color(),
    );
    let left = owner_title_name_left(area);
    let room = (right - summary_width - metric(16) - left).max(1);
    let name = fit_text_prefix(font, &line.owner.name, room.min(area.width / 2), size);
    draw_text(
        canvas,
        font,
        left,
        text_y,
        &name,
        size,
        if line.owner.link.is_some() {
            link_color()
        } else {
            text_color()
        },
    );
    let mut x = left + text_width(font, &name, size).ceil() as i32 + metric(10);
    let limit = left + room;
    if line.owner.high_priority && x + metric(70) < limit {
        x += high_priority_tag(canvas, font, x, middle) + metric(8);
    }
    if !line.owner.label.is_empty() && x + metric(40) < limit {
        draw_text(
            canvas,
            font,
            x,
            text_y - metric(1),
            &fit_text_prefix(font, &line.owner.label, limit - x, small),
            small,
            muted_color(),
        );
    }
}

pub(super) fn render_fleet_run(
    canvas: &mut Canvas<'_>,
    font: &Font,
    columns: &[(i32, i32)],
    area: &Area,
    line: &FleetRunLine,
) {
    let size = test_jobs_text_size();
    let text_y = baseline(area);
    let middle = area.y + area.height / 2;
    let inset = content_inset();
    let edge = area.x + area.width;
    let Some(&(left, right)) = columns.first() else {
        return;
    };
    let tag = kind_tag(canvas, font, left + inset, middle, &line.kind);
    let name_left = left + inset + tag + metric(10);
    draw_text(
        canvas,
        font,
        name_left,
        text_y,
        &fit_text_prefix(font, &line.name, (right - name_left - inset).max(1), size),
        size,
        text_color(),
    );
    if let Some(&(left, right)) = columns.get(1) {
        if left < edge {
            draw_text(
                canvas,
                font,
                left + inset,
                text_y,
                &fit_text_prefix(font, &line.machine, (right - left - 2 * inset).max(1), size),
                size,
                if line.remote {
                    text_color()
                } else {
                    muted_color()
                },
            );
        }
    }
    if let Some(&(left, right)) = columns.get(2) {
        if left < edge {
            let room = (right - left - 2 * inset).max(1);
            let typical = line
                .typical
                .filter(|typical| *typical > 0.0 && line.state.is_none());
            let raised = typical.is_some();
            let words = line
                .elapsed
                .map_or_else(|| "–".to_owned(), describe_seconds);
            let text_at = if raised {
                area.y + area.height / 2 + metric(2)
            } else {
                text_y
            };
            draw_text(
                canvas,
                font,
                left + inset,
                text_at,
                &fit_text_prefix(font, &words, room, size),
                size,
                text_color(),
            );
            let aside = match (&line.state, typical) {
                (Some(state), _) => Some(state.clone()),
                (None, Some(typical)) => Some(panel_format(
                    "p0446",
                    &[("value0", &describe_roughly(typical))],
                )),
                (None, None) => None,
            };
            if let Some(aside) = aside {
                let words_width = text_width(font, &words, size).ceil() as i32 + metric(12);
                let aside_room = (room - words_width).max(1);
                draw_text_right_aligned(
                    canvas,
                    font,
                    right - inset,
                    text_at,
                    &fit_text_prefix(font, &aside, aside_room, small_text_size()),
                    small_text_size(),
                    muted_color(),
                );
            }
            if let (Some(typical), Some(elapsed)) = (typical, line.elapsed) {
                let share = (elapsed / typical) as f32;
                meter(
                    canvas,
                    left + inset,
                    area.y + area.height - metric(9),
                    room,
                    metric(4),
                    share,
                    if share > 1.0 {
                        overrun_color()
                    } else {
                        link_color()
                    },
                );
            }
        }
    }
    let figures = [
        line.cpus.map_or_else(|| "–".to_owned(), describe_cpus),
        line.memory.map_or_else(|| "–".to_owned(), describe_bytes),
    ];
    for (figure, &(left, right)) in figures.iter().zip(columns.iter().skip(3)) {
        if left >= edge {
            break;
        }
        draw_text_right_aligned(
            canvas,
            font,
            right - inset,
            text_y,
            &fit_text_prefix(font, figure, (right - left - inset).max(1), size),
            size,
            text_color(),
        );
    }
}

pub(super) fn render_legend(canvas: &mut Canvas<'_>, font: &Font, area: &Area) {
    let size = small_text_size();
    let mut x = area.x + content_inset();
    let middle = area.y + area.height / 2;
    for (state, words) in [
        (CellState::Next, text("fleet.legend.next")),
        (CellState::Ready, text("p0443")),
        (CellState::After, text("fleet.legend.not_ready")),
        (CellState::Elsewhere, text("fleet.legend.no_machine")),
    ] {
        let chip = metric(16);
        let (fill, _, _) = cell_colors(state);
        rounded_rect(
            canvas,
            x,
            middle - chip / 2,
            chip,
            chip,
            metric(themed_radius(|shape| shape.test_jobs.legend_chip)),
            fill,
        );
        x += chip + metric(6);
        draw_text(
            canvas,
            font,
            x,
            middle + metric(4),
            words,
            size,
            muted_color(),
        );
        x += text_width(font, words, size).ceil() as i32 + metric(18);
        if x >= area.x + area.width {
            break;
        }
    }
}

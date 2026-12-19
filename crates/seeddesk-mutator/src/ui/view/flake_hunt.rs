//! Flake hunt panel: fixed head (summary tiles and controls) above a scrolling body (attention
//! items, repair chats, explore-only reports, and job streaks). Repair model selection reuses New
//! Chat's picker rather than keeping a separate list.

use super::*;
use crate::flake_hunt::{Claim, ClaimState, HuntMode, HuntStatus, HuntView, ReportKind};
use crate::ui::view::panels_localization::{
    format as panel_format, plural as panel_plural, text as panel_text,
};
use seeddesk_ui::appearance::metric;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FlakeHuntAction {
    Start,
    StartWithoutRepairs,
    ChooseModel,
    Stop,
    /// Every streak back to zero: the hunt stops and a fresh one starts.
    ResetStreaks,
    /// One job's streak back to zero, and the job run again if it is parked.
    /// The position indexes the layout's own job list.
    ResetJob(usize),
    /// Open the repair chat at this position of the layout's chat list.
    OpenChat(usize),
}

/// What the panel keeps between frames: how far its body is scrolled and the
/// model the next hunt repairs with. The hunt itself is read every couple of
/// seconds while the panel is open.
#[derive(Clone, Debug, Default)]
pub(crate) struct FlakeHuntPanel {
    pub(crate) scroll: usize,
    pub(crate) repair_model: Option<AgentModel>,
    /// Whether `repair_model` was settled, by the person or by the first
    /// read of the hunt, so a later read leaves it alone.
    pub(crate) selection_initialized: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FlakeHuntRowStyle {
    Heading,
    Columns,
    Plain,
    Subdued,
    /// Something only the person can settle, in the failure colour.
    Attention,
    Link,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FlakeHuntCell {
    pub(crate) area: Area,
    pub(crate) text: String,
    pub(crate) style: FlakeHuntRowStyle,
    pub(crate) right: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FlakeHuntRow {
    pub(crate) area: Area,
    /// The whole row's words, its cells joined: what a reader announces.
    pub(crate) text: String,
    pub(crate) style: FlakeHuntRowStyle,
    pub(crate) cells: Vec<FlakeHuntCell>,
    /// Whether the band stands behind it: a table's column heads and every
    /// other row of a table.
    pub(crate) band: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FlakeHuntTile {
    pub(crate) area: Area,
    pub(crate) value: String,
    pub(crate) caption: String,
    pub(crate) caption_style: FlakeHuntRowStyle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Table {
    Chats,
    Reports,
    Jobs,
}

impl Table {
    /// Each fixed column's width in logical pixels, and whether its figures
    /// stand right. The first column is not listed: it is the rest.
    fn fixed(self) -> &'static [(i32, bool)] {
        match self {
            Self::Chats => &[(260, false), (300, false)],
            Self::Reports => &[(220, false), (400, false)],
            Self::Jobs => &[(90, true), (90, true), (90, true), (250, false)],
        }
    }

    fn heads(self) -> Vec<&'static str> {
        match self {
            Self::Chats => vec![
                panel_text("flake_hunt.column.job"),
                panel_text("flake_hunt.column.state"),
                panel_text("flake_hunt.column.chat"),
            ],
            Self::Reports => vec![
                panel_text("flake_hunt.column.report"),
                panel_text("flake_hunt.column.job"),
                panel_text("flake_hunt.column.reason"),
            ],
            Self::Jobs => vec![
                panel_text("flake_hunt.column.job"),
                panel_text("flake_hunt.column.streak"),
                panel_text("flake_hunt.column.runs"),
                panel_text("flake_hunt.column.failed"),
                panel_text("flake_hunt.column.status"),
            ],
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Line {
    kind: LineKind,
    style: FlakeHuntRowStyle,
    chat: Option<usize>,
    job: Option<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum LineKind {
    Text(String),
    Row {
        table: Table,
        cells: Vec<(String, FlakeHuntRowStyle)>,
        band: bool,
    },
    /// A line of its own under a table's row, set in with the row's cells.
    Note(String),
    Gap,
}

impl Line {
    fn text(text: impl Into<String>, style: FlakeHuntRowStyle) -> Self {
        Self {
            kind: LineKind::Text(text.into()),
            style,
            chat: None,
            job: None,
        }
    }

    fn gap() -> Self {
        Self {
            kind: LineKind::Gap,
            style: FlakeHuntRowStyle::Plain,
            chat: None,
            job: None,
        }
    }

    fn joined(&self) -> String {
        match &self.kind {
            LineKind::Text(text) | LineKind::Note(text) => text.clone(),
            LineKind::Row { cells, .. } => cells
                .iter()
                .map(|(text, _)| text.as_str())
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
            LineKind::Gap => String::new(),
        }
    }
}

struct TableLines<'a> {
    lines: &'a mut Vec<Line>,
    table: Table,
    rows: usize,
}

impl<'a> TableLines<'a> {
    fn open(lines: &'a mut Vec<Line>, heading: &str, table: Table) -> Self {
        lines.push(Line::gap());
        lines.push(Line::text(heading, FlakeHuntRowStyle::Heading));
        lines.push(Line {
            kind: LineKind::Row {
                table,
                cells: table
                    .heads()
                    .into_iter()
                    .map(|head| (head.to_owned(), FlakeHuntRowStyle::Columns))
                    .collect(),
                band: true,
            },
            style: FlakeHuntRowStyle::Columns,
            chat: None,
            job: None,
        });
        Self {
            lines,
            table,
            rows: 0,
        }
    }

    fn row(
        &mut self,
        cells: Vec<(String, FlakeHuntRowStyle)>,
        chat: Option<usize>,
        job: Option<usize>,
    ) {
        self.rows += 1;
        self.lines.push(Line {
            kind: LineKind::Row {
                table: self.table,
                cells,
                // The column heads wear the band, so the first row does not.
                band: self.rows.is_multiple_of(2),
            },
            style: FlakeHuntRowStyle::Plain,
            chat,
            job,
        });
    }

    fn note(&mut self, text: String, style: FlakeHuntRowStyle) {
        self.lines.push(Line {
            kind: LineKind::Note(text),
            style,
            chat: None,
            job: None,
        });
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FlakeHuntFreshness {
    pub(crate) last_success: Option<u64>,
    pub(crate) failure: Option<(u64, String)>,
}
impl FlakeHuntFreshness {
    pub(crate) fn success(&mut self, now: u64) -> bool {
        self.last_success = Some(now);
        self.failure.take().is_some()
    }
    pub(crate) fn failed(&mut self, now: u64, reason: &str) -> bool {
        let since = self.failure.as_ref().map_or(now, |(since, _)| *since);
        let reason: String = reason
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(240)
            .collect();
        let failure = Some((since, format!("{}.", reason.trim_end_matches('.'))));
        let changed = self.failure != failure;
        self.failure = failure;
        changed
    }
    fn time(at: u64, now: u64) -> String {
        match (crate::local_civil_time(at), crate::local_civil_time(now)) {
            (Some(at), Some(now)) => crate::message_time_label(at, now),
            _ => panel_text("p0551").into(),
        }
    }
    fn warning(&self, now: u64) -> Option<String> {
        let (since, reason) = self.failure.as_ref()?;
        Some(self.last_success.map_or_else(
            || panel_format("p0552", &[("reason", reason)]),
            |last| {
                panel_format(
                    "p0553",
                    &[
                        ("value0", &Self::time(*since, now)),
                        ("reason", reason),
                        ("value1", &Self::time(last, now)),
                    ],
                )
            },
        ))
    }
}

pub(crate) struct FlakeHuntLayout {
    pub(crate) inactive: Vec<Area>,
    /// Every control: the page's own, each row's Reset, and each repair
    /// chat's row, which opens it.
    pub(crate) buttons: Vec<(FlakeHuntAction, Area, String)>,
    pub(crate) tiles: Vec<FlakeHuntTile>,
    /// What stands beside the controls while the hunt runs: what it repairs
    /// with.
    pub(crate) mode: Option<(Area, String)>,
    pub(crate) rows: Vec<FlakeHuntRow>,
    pub(crate) capacity: usize,
    pub(crate) total: usize,
    pub(crate) max_scroll: usize,
    /// The scrollbar at the right edge of the body, counting what `scroll`
    /// counts: the body's lines.
    pub(crate) scrollbar: Scrollbar,
    jobs: Vec<String>,
    chats: Vec<String>,
}

impl FlakeHuntLayout {
    pub(crate) fn action_at(&self, at: (f64, f64)) -> Option<FlakeHuntAction> {
        if self.inactive.iter().any(|area| area.contains(at.0, at.1)) {
            return None;
        }
        self.buttons
            .iter()
            .rev()
            .find(|(_, area, _)| area.contains(at.0, at.1))
            .map(|(action, _, _)| *action)
    }
    pub(crate) fn job(&self, index: usize) -> Option<String> {
        self.jobs.get(index).cloned()
    }

    pub(crate) fn chat(&self, index: usize) -> Option<String> {
        self.chats.get(index).cloned()
    }
}

pub(crate) fn flake_hunt_duration_text(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    match (hours, minutes) {
        (0, 0) => panel_text("p0554").to_owned(),
        (0, 1) => panel_text("p0555").to_owned(),
        (0, minutes) => panel_format("p0556", &[("minutes", &format!("{}", minutes))]),
        (hours, minutes) => format!("{hours} h {minutes:02} min"),
    }
}

fn status_tile(view: &HuntView, now_unix_ms: u64) -> (String, String, FlakeHuntRowStyle) {
    use FlakeHuntRowStyle::{Attention, Subdued};
    match view.status {
        HuntStatus::Running => {
            let started = view
                .state
                .as_ref()
                .map_or(0, |state| (state.started_at.max(0.0) * 1000.0) as u64);
            (
                panel_text("flake_hunt.status.running").to_owned(),
                panel_format(
                    "flake_hunt.status.for",
                    &[(
                        "duration",
                        &flake_hunt_duration_text(now_unix_ms.saturating_sub(started) / 1000),
                    )],
                ),
                Subdued,
            )
        }
        HuntStatus::Stopping => (
            panel_text("flake_hunt.status.stopping").to_owned(),
            String::new(),
            Subdued,
        ),
        HuntStatus::NeverStarted => (
            panel_text("flake_hunt.status.not_running").to_owned(),
            String::new(),
            Subdued,
        ),
        HuntStatus::Stopped => (
            panel_text("flake_hunt.status.stopped").to_owned(),
            String::new(),
            Subdued,
        ),
        HuntStatus::EndedWithSession => (
            panel_text("flake_hunt.status.stopped").to_owned(),
            panel_text("flake_hunt.status.after_restart").to_owned(),
            Subdued,
        ),
        HuntStatus::Ended => (
            panel_text("flake_hunt.status.stopped").to_owned(),
            panel_text("flake_hunt.status.ended").to_owned(),
            Attention,
        ),
    }
}

fn running_mode_text(view: &HuntView) -> String {
    let Some(state) = view.state.as_ref() else {
        return String::new();
    };
    if state.options.mode == HuntMode::ExploreOnly {
        return panel_text("flake_hunt.reports_only").to_owned();
    }
    state.options.repair_model.map_or_else(
        || panel_text("flake_hunt.repairs_automatically").to_owned(),
        |model| panel_format("flake_hunt.repairs_with", &[("model", &model.full_label())]),
    )
}

pub(crate) fn flake_hunt_claim_text(claim: &Claim) -> String {
    match claim.state {
        ClaimState::Investigating if claim.automatic => panel_text("p0567").to_owned(),
        ClaimState::Investigating => panel_text("p0568").to_owned(),
        ClaimState::Landed => panel_format(
            "p0569",
            &[(
                "value0",
                claim
                    .landed_oid
                    .as_deref()
                    .map_or("canonical", |oid| &oid[..9.min(oid.len())]),
            )],
        ),
        ClaimState::Released => panel_text("p0571").to_owned(),
    }
}

fn count_text(key: &str, count: usize) -> String {
    let count = count as u64;
    panel_plural(key, count, &[("count", &count.to_string())])
}

fn summary_tiles(view: &HuntView) -> Vec<(String, String, FlakeHuntRowStyle)> {
    use FlakeHuntRowStyle::Subdued;
    let Some(state) = &view.state else {
        return Vec::new();
    };
    let explore_only = state.options.mode == HuntMode::ExploreOnly;
    let mut tiles = Vec::new();
    if explore_only {
        let saved = saved_reports(view).count();
        tiles.push((
            saved.to_string(),
            count_text("flake_hunt.tile.reports", saved),
            Subdued,
        ));
    } else {
        let working = flake_hunt_row_status(Some(view)).repairing;
        tiles.push((
            working.to_string(),
            count_text("flake_hunt.tile.repairs", working),
            Subdued,
        ));
    }
    let failed = state
        .lanes
        .values()
        .filter(|lane| lane.failures > 0)
        .count();
    tiles.push((
        panel_format(
            "flake_hunt.tile.failed_value",
            &[
                ("failed", &failed.to_string()),
                ("total", &state.lanes.len().to_string()),
            ],
        ),
        panel_text("flake_hunt.tile.failed").to_owned(),
        Subdued,
    ));
    let lowest = state
        .lanes
        .values()
        .map(|lane| lane.streak)
        .min()
        .unwrap_or(0);
    tiles.push((
        lowest.to_string(),
        panel_text("flake_hunt.tile.streak").to_owned(),
        Subdued,
    ));
    tiles
}

fn saved_reports(view: &HuntView) -> impl Iterator<Item = &crate::flake_hunt::Report> {
    view.reports
        .iter()
        .filter(|report| report.mode == HuntMode::ExploreOnly && report.kind != ReportKind::Host)
}

fn body_lines(
    view: Option<&HuntView>,
    freshness: &FlakeHuntFreshness,
    names: &BTreeMap<String, String>,
    control: Option<&str>,
    jobs: &mut Vec<String>,
    chats: &mut Vec<String>,
) -> Vec<Line> {
    use FlakeHuntRowStyle::{Attention, Link, Plain, Subdued};
    let mut lines = Vec::new();
    match control {
        Some("start") => lines.push(Line::text(panel_text("p0573"), Plain)),
        Some("explore") => lines.push(Line::text(panel_text("p0575"), Plain)),
        Some("stop") => lines.push(Line::text(panel_text("p0577"), Plain)),
        Some(_) => lines.push(Line::text(panel_text("p0578"), Plain)),
        None if view.is_none() && freshness.failure.is_some() => {
            lines.push(Line::text(panel_text("p0579"), Plain))
        }
        None if view.is_none() => lines.push(Line::text(panel_text("p0557"), Plain)),
        None => {}
    }
    if let Some(warning) = freshness.warning(crate::now_unix_ms()) {
        lines.push(Line::text(warning, Attention));
    }
    let Some(view) = view else {
        return lines;
    };
    if view.status == HuntStatus::NeverStarted && control.is_none() {
        lines.push(Line::text(panel_text("flake_hunt.about"), Subdued));
    }
    let Some(state) = &view.state else {
        return lines;
    };
    let explore_only = state.options.mode == HuntMode::ExploreOnly;
    if let Some(condition) = &state.host_condition {
        lines.push(Line::text(
            panel_format("p0585", &[("value0", &condition.reason)]),
            Attention,
        ));
    }
    let waiting = view
        .reports
        .iter()
        .filter(|report| report.kind != ReportKind::Host)
        .filter(|report| report.mode == HuntMode::Repair)
        .filter(|report| {
            report.job.as_deref().is_none_or(|job| {
                view.claim_of_job(job)
                    .is_none_or(|claim| !claim.handled(&report.key))
            })
        })
        .count();
    if waiting > 0 {
        lines.push(Line::text(
            count_text("flake_hunt.waiting", waiting),
            Subdued,
        ));
    }

    // Repairs, the chat that last worked on each job first.
    let mut claims = view
        .claims
        .iter()
        .filter(|claim| !claim.attempts.is_empty())
        .collect::<Vec<_>>();
    claims.sort_by_key(|claim| {
        std::cmp::Reverse(
            claim
                .attempts
                .last()
                .map_or(0, |attempt| attempt.started_unix_ms),
        )
    });
    if !claims.is_empty() {
        let mut table = TableLines::open(
            &mut lines,
            panel_text("flake_hunt.section.chats"),
            Table::Chats,
        );
        for claim in claims {
            let Some(attempt) = claim.attempts.last() else {
                continue;
            };
            let name = names
                .get(&attempt.chat)
                .cloned()
                .unwrap_or_else(|| format!("chat {}", &attempt.chat[..8.min(attempt.chat.len())]));
            chats.push(attempt.chat.clone());
            let doing = flake_hunt_claim_text(claim);
            let needs_person = claim.state == ClaimState::Investigating && !claim.automatic;
            table.row(
                vec![
                    (claim.job.clone(), Plain),
                    (doing, if needs_person { Attention } else { Subdued }),
                    (format!("{name} ↗"), Link),
                ],
                Some(chats.len() - 1),
                None,
            );
            let did_not_hold = claim.repairs_that_did_not_hold();
            if did_not_hold > 0 {
                table.note(count_text("flake_hunt.did_not_hold", did_not_hold), Subdued);
            }
            if needs_person {
                if let Some(attention) = &claim.attention {
                    table.note(attention.clone(), Attention);
                }
            }
        }
    }

    if explore_only && saved_reports(view).next().is_some() {
        let mut table = TableLines::open(
            &mut lines,
            panel_text("flake_hunt.section.reports"),
            Table::Reports,
        );
        for report in saved_reports(view) {
            table.row(
                vec![
                    (format!("#{}", report.number), Plain),
                    (report.job.clone().unwrap_or_default(), Plain),
                    (report.reason.clone(), Subdued),
                ],
                None,
                None,
            );
        }
    }

    // Every job: the builds that failed, then the jobs that failed, then the
    // least proven. Only a job that failed carries its own Reset; Reset
    // streaks above starts every job over.
    let resettable = view.status == HuntStatus::Running && control.is_none();
    let mut table = TableLines::open(
        &mut lines,
        panel_text("flake_hunt.section.jobs"),
        Table::Jobs,
    );
    for (identity, build) in &state.builds {
        if build.status != "failed" {
            continue;
        }
        let job = resettable.then(|| {
            jobs.push(identity.clone());
            jobs.len() - 1
        });
        table.row(
            vec![
                (identity.clone(), Plain),
                (String::new(), Plain),
                (build.runs.to_string(), Plain),
                (build.failures.to_string(), Plain),
                (panel_text("flake_hunt.build_failed").to_owned(), Attention),
            ],
            None,
            job,
        );
    }
    let mut lanes = state.lanes.iter().collect::<Vec<_>>();
    lanes.sort_by(|(left_id, left), (right_id, right)| {
        (right.failures > 0)
            .cmp(&(left.failures > 0))
            .then_with(|| left.streak.cmp(&right.streak))
            .then_with(|| left_id.cmp(right_id))
    });
    for (identity, lane) in lanes {
        let stuck = lane.status == "running"
            && state
                .running
                .get(identity)
                .is_some_and(|record| record.stuck_report.is_some());
        let status = match lane.status.as_str() {
            "parked" if explore_only => {
                panel_format("p0607", &[("value0", &format!("{}", lane.last_report))])
            }
            "parked" => panel_text("p0608").to_owned(),
            "running" if stuck => panel_text("p0609").to_owned(),
            "running" => panel_text("p0200").to_owned(),
            "done" => panel_text("p0611").to_owned(),
            _ if lane.runs == 0 => panel_text("p0612").to_owned(),
            _ => panel_text("p0613").to_owned(),
        };
        let status_style = match lane.status.as_str() {
            "parked" => Attention,
            _ if stuck => Attention,
            "running" => Plain,
            _ => Subdued,
        };
        let job = (resettable && (lane.failures > 0 || lane.status == "parked")).then(|| {
            jobs.push(identity.clone());
            jobs.len() - 1
        });
        table.row(
            vec![
                (identity.clone(), Plain),
                (lane.streak.to_string(), Plain),
                (lane.runs.to_string(), Plain),
                (
                    lane.failures.to_string(),
                    if lane.failures > 0 { Attention } else { Plain },
                ),
                (status, status_style),
            ],
            None,
            job,
        );
    }
    lines
}

/// Computes (x, width) per column of table from x across width minus trailing (for a row's Reset).
/// The first column takes remaining space, shrinking only down to one third of the available row
/// width.
fn columns(table: Table, x: i32, width: i32, trailing: i32) -> Vec<(i32, i32)> {
    let gap = metric(16);
    let room = (width - trailing).max(1);
    let fixed = table
        .fixed()
        .iter()
        .map(|(width, _)| metric(*width))
        .collect::<Vec<_>>();
    let wanted = fixed.iter().sum::<i32>() + gap * fixed.len() as i32;
    let first = (room - wanted).max(room / 3);
    let left = (room - first - gap * fixed.len() as i32).max(1);
    let scale = f64::from(left) / f64::from(fixed.iter().sum::<i32>().max(1));
    let mut edges = vec![(x, first)];
    let mut at = x + first;
    for width in fixed {
        let width = if scale < 1.0 {
            (f64::from(width) * scale) as i32
        } else {
            width
        }
        .max(1);
        at += gap;
        edges.push((at, width));
        at += width;
    }
    edges
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn flake_hunt_layout(
    panel: &FlakeHuntPanel,
    view: Option<&HuntView>,
    freshness: &FlakeHuntFreshness,
    names: &BTreeMap<String, String>,
    control: Option<&str>,
    sidebar: i32,
    width: u32,
    height: u32,
    top: i32,
) -> FlakeHuntLayout {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let x = sidebar + 22;
    let room = (width - x - 22).max(1);
    // The body's rows and their Reset controls stop short of the scrollbar's
    // column, by more than its grip reaches, so a press on a row is never
    // taken for a press on the scrollbar.
    let body_room = (room - scrollbar_width() - crate::SCROLLBAR_GRIP * 2).max(1);
    let mut layout = FlakeHuntLayout {
        inactive: Vec::new(),
        buttons: Vec::new(),
        tiles: Vec::new(),
        mode: None,
        rows: Vec::new(),
        capacity: 1,
        total: 0,
        max_scroll: 0,
        // Nothing to measure yet, which draws nothing and takes no press.
        scrollbar: Scrollbar {
            x: x + room - scrollbar_width(),
            track_top: top,
            track_height: 0,
            total: 0,
            visible: 0,
            offset: 0,
        },
        jobs: Vec::new(),
        chats: Vec::new(),
    };
    let gap = metric(12);

    // The tiles: the status first, then the figures, four abreast where they
    // fit and two where they do not.
    let mut y = top + metric(44);
    if let Some(view) = view {
        let now = if freshness.failure.is_some() {
            freshness.last_success.unwrap_or_else(crate::now_unix_ms)
        } else {
            crate::now_unix_ms()
        };
        let tiles = std::iter::once(status_tile(view, now))
            .chain(summary_tiles(view))
            .collect::<Vec<_>>();
        let across = if room >= metric(4 * 190) + 3 * gap {
            4
        } else {
            2
        };
        let tile_width = ((room - (across - 1) * gap) / across).max(1);
        let tile_height = metric(64);
        for (index, (value, caption, caption_style)) in tiles.into_iter().enumerate() {
            let (row, column) = (index as i32 / across, index as i32 % across);
            layout.tiles.push(FlakeHuntTile {
                area: Area {
                    x: x + column * (tile_width + gap),
                    y: y + row * (tile_height + gap),
                    width: tile_width,
                    height: tile_height,
                },
                value,
                caption,
                caption_style,
            });
        }
        if let Some(last) = layout.tiles.last() {
            y = last.area.y + last.area.height + gap;
        }
    }

    let control_height = metric(34);
    let mut controls_x = x;
    let mut button = |layout: &mut FlakeHuntLayout, action, label: String, wanted: i32| {
        let width = metric(wanted).min((x + room - controls_x).max(1));
        layout.buttons.push((
            action,
            Area {
                x: controls_x,
                y,
                width,
                height: control_height,
            },
            label,
        ));
        controls_x += width + metric(8);
    };
    if control.is_none() {
        match view.map(|view| view.status) {
            Some(HuntStatus::Running) => {
                button(
                    &mut layout,
                    FlakeHuntAction::Stop,
                    panel_text("p0615").to_owned(),
                    150,
                );
                button(
                    &mut layout,
                    FlakeHuntAction::ResetStreaks,
                    panel_text("p0616").to_owned(),
                    210,
                );
                if let Some(view) = view {
                    layout.mode = Some((
                        Area {
                            x: controls_x + metric(8),
                            y,
                            width: (x + room - controls_x - metric(8)).max(1),
                            height: control_height,
                        },
                        running_mode_text(view),
                    ));
                }
            }
            Some(HuntStatus::Stopping) | None => {}
            Some(_) => {
                button(
                    &mut layout,
                    FlakeHuntAction::Start,
                    panel_text("p0617").to_owned(),
                    150,
                );
                button(
                    &mut layout,
                    FlakeHuntAction::ChooseModel,
                    format!(
                        "{} ▾",
                        panel.repair_model.map_or_else(
                            || panel_text("flake_hunt.choose_model").to_owned(),
                            |model| panel_format(
                                "flake_hunt.repairs_with",
                                &[("model", &model.full_label())]
                            ),
                        )
                    ),
                    330,
                );
                button(
                    &mut layout,
                    FlakeHuntAction::StartWithoutRepairs,
                    panel_text("flake_hunt.start_without_repairs").to_owned(),
                    230,
                );
            }
        }
    }
    let controls_shown = !layout.buttons.is_empty();
    let body_top = if controls_shown {
        y + control_height + metric(8)
    } else {
        y
    };

    let mut jobs = Vec::new();
    let mut chats = Vec::new();
    let lines = body_lines(view, freshness, names, control, &mut jobs, &mut chats);
    let theme = mutator_theme();
    let line_height = theme.metric(theme.spacing().flake_hunt.line_height);
    let bottom = (height - metric(16)).max(body_top);
    layout.jobs = jobs;
    layout.chats = chats;
    layout.total = lines.len();
    layout.capacity = usize::try_from((bottom - body_top) / line_height)
        .unwrap_or(1)
        .max(1);
    layout.max_scroll = layout.total.saturating_sub(layout.capacity);
    let scroll = panel.scroll.min(layout.max_scroll);
    layout.scrollbar = Scrollbar {
        track_top: body_top,
        track_height: (bottom - body_top).max(0),
        total: i64::try_from(layout.total).unwrap_or(i64::MAX),
        // The final screenful is what one screen holds, so a thumb carried
        // to the track's end lands exactly on the furthest the body scrolls.
        visible: i64::try_from(layout.total - layout.max_scroll).unwrap_or(i64::MAX),
        offset: i64::try_from(scroll).unwrap_or(i64::MAX),
        ..layout.scrollbar
    };
    let reset_width = metric(110);
    for (row, line) in lines
        .into_iter()
        .skip(scroll)
        .take(layout.capacity)
        .enumerate()
    {
        let y = body_top + i32::try_from(row).unwrap_or(i32::MAX) * line_height;
        let area = Area {
            x,
            y,
            width: body_room,
            height: line_height,
        };
        let text = line.joined();
        if let Some(chat) = line.chat {
            layout
                .buttons
                .push((FlakeHuntAction::OpenChat(chat), area, text.clone()));
        }
        if let Some(job) = line.job {
            // The row's own control stands at its trailing edge and is laid
            // out after the row, so a press there answers it.
            layout.buttons.push((
                FlakeHuntAction::ResetJob(job),
                Area {
                    x: x + body_room - reset_width + metric(8),
                    y: y + 2,
                    width: reset_width - metric(16),
                    height: line_height - 4,
                },
                panel_text("p0619").to_owned(),
            ));
        }
        let (cells, band) = match line.kind {
            LineKind::Row { table, cells, band } => {
                let trailing = if table == Table::Jobs { reset_width } else { 0 };
                let inset = metric(10);
                let edges = columns(table, x + inset, body_room - 2 * inset, trailing);
                let rights = std::iter::once(false)
                    .chain(table.fixed().iter().map(|(_, right)| *right))
                    .collect::<Vec<_>>();
                let cells = cells
                    .into_iter()
                    .zip(edges)
                    .zip(rights)
                    .map(
                        |(((text, style), (cell_x, cell_width)), right)| FlakeHuntCell {
                            area: Area {
                                x: cell_x,
                                y,
                                width: cell_width,
                                height: line_height,
                            },
                            text,
                            style,
                            right,
                        },
                    )
                    .collect();
                (cells, band)
            }
            LineKind::Note(_) => {
                let inset = metric(10);
                let area = Area {
                    x: x + inset,
                    width: (body_room - inset).max(1),
                    ..area
                };
                layout.rows.push(FlakeHuntRow {
                    area,
                    text,
                    style: line.style,
                    cells: Vec::new(),
                    band: false,
                });
                continue;
            }
            LineKind::Text(_) | LineKind::Gap => (Vec::new(), false),
        };
        layout.rows.push(FlakeHuntRow {
            area,
            text,
            style: if line.style == FlakeHuntRowStyle::Plain && line.chat.is_some() {
                FlakeHuntRowStyle::Link
            } else {
                line.style
            },
            cells,
            band,
        });
    }
    layout
}

pub(crate) fn render_flake_hunt(
    canvas: &mut Canvas<'_>,
    width: u32,
    font: &Font,
    sidebar: i32,
    top: i32,
    layout: &FlakeHuntLayout,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().flake_hunt;
    let text_size = theme.text(typography.text);
    let value_size = theme.text(typography.title);
    let room = (i32::try_from(width).unwrap_or(i32::MAX) - sidebar - 44).max(1);
    let color = |style: FlakeHuntRowStyle| {
        theme.color(match style {
            FlakeHuntRowStyle::Heading => palette.flake_hunt.heading,
            FlakeHuntRowStyle::Plain => palette.flake_hunt.text,
            FlakeHuntRowStyle::Columns | FlakeHuntRowStyle::Subdued => palette.flake_hunt.subdued,
            FlakeHuntRowStyle::Attention => palette.flake_hunt.attention,
            FlakeHuntRowStyle::Link => palette.flake_hunt.chat_link_label,
        })
    };
    draw_fitted_text(
        canvas,
        font,
        sidebar + 22,
        top + metric(28),
        panel_text("p0350"),
        room,
        theme.text(typography.title),
        theme.color(palette.flake_hunt.title),
    );
    let inset = metric(14);
    for tile in &layout.tiles {
        skins::on(canvas).button(tile.area, &looks::flake_hunt::band(), State::REST);
        draw_fitted_text(
            canvas,
            font,
            tile.area.x + inset,
            tile.area.y + metric(30),
            &tile.value,
            (tile.area.width - 2 * inset).max(1),
            value_size,
            color(FlakeHuntRowStyle::Plain),
        );
        draw_fitted_text(
            canvas,
            font,
            tile.area.x + inset,
            tile.area.y + metric(52),
            &tile.caption,
            (tile.area.width - 2 * inset).max(1),
            text_size,
            color(tile.caption_style),
        );
    }
    if let Some((area, text)) = &layout.mode {
        draw_fitted_text(
            canvas,
            font,
            area.x,
            area.y + (area.height + metric(12)) / 2,
            text,
            area.width,
            text_size,
            color(FlakeHuntRowStyle::Subdued),
        );
    }
    let baseline = |area: &Area| area.y + (area.height + metric(11)) / 2;
    for row in &layout.rows {
        if row.band {
            skins::on(canvas).button(row.area, &looks::flake_hunt::band(), State::REST);
        }
        if row.cells.is_empty() {
            draw_fitted_text(
                canvas,
                font,
                row.area.x,
                baseline(&row.area),
                &row.text,
                (row.area.width - 20).max(1),
                if row.style == FlakeHuntRowStyle::Heading {
                    value_size
                } else {
                    text_size
                },
                color(row.style),
            );
            continue;
        }
        for cell in &row.cells {
            let fitted = fit_text_prefix(font, &cell.text, cell.area.width, text_size);
            if cell.right {
                draw_text_right_aligned(
                    canvas,
                    font,
                    cell.area.x + cell.area.width,
                    baseline(&cell.area),
                    &fitted,
                    text_size,
                    color(cell.style),
                );
            } else {
                draw_text(
                    canvas,
                    font,
                    cell.area.x,
                    baseline(&cell.area),
                    &fitted,
                    text_size,
                    color(cell.style),
                );
            }
        }
    }
    let disabled = theme.color(palette.button.on_disabled);
    for (action, area, label) in &layout.buttons {
        // A repair chat's row is the control that opens it: its name is
        // drawn as the link, and the row needs no face of its own.
        if matches!(action, FlakeHuntAction::OpenChat(_)) {
            continue;
        }
        let main = matches!(action, FlakeHuntAction::Start | FlakeHuntAction::Stop);
        skins::on(canvas).button(*area, &looks::flake_hunt::button(main), State::REST);
        draw_centered_text(
            canvas,
            font,
            area.x + area.width / 2,
            area.y + (area.height + metric(11)) / 2,
            &fit_text_prefix(font, label, (area.width - 20).max(1), text_size),
            text_size,
            if layout.inactive.contains(area) {
                disabled
            } else if main {
                theme.color(palette.button.on_action)
            } else {
                theme.color(palette.button.on_plain)
            },
        );
    }
    let bar = layout.scrollbar;
    let area = Area {
        x: bar.x,
        y: bar.track_top,
        width: scrollbar_width(),
        height: bar.track_height,
    };
    crate::paint_area_with_opacity(
        canvas,
        area,
        if layout.inactive.contains(&area) {
            110
        } else {
            255
        },
        |canvas| draw_scrollbar(canvas, bar),
    );
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FlakeHuntRowStatus {
    pub(crate) running: bool,
    pub(crate) repairing: usize,
}

impl FlakeHuntRowStatus {
    /// The button's second line, longest first. The disc beside it already
    /// says whether the hunt runs, so a sidebar too narrow for the whole line
    /// says that part more briefly, or leaves it to the disc.
    pub(crate) fn lines(self) -> [String; 2] {
        match (self.running, self.repairing) {
            (false, 0) => [
                panel_text("p0205").to_owned(),
                panel_text("p0206").to_owned(),
            ],
            (true, 0) => [
                panel_text("p0200").to_owned(),
                panel_text("p0200").to_owned(),
            ],
            (running, repairing) => {
                let repairs = panel_format("p0620", &[("repairing", &format!("{}", repairing))]);
                if running {
                    [panel_format("p0621", &[("repairs", &repairs)]), repairs]
                } else {
                    [repairs.clone(), repairs]
                }
            }
        }
    }
}

pub(crate) fn flake_hunt_row_status(view: Option<&HuntView>) -> FlakeHuntRowStatus {
    view.map_or_else(FlakeHuntRowStatus::default, |view| FlakeHuntRowStatus {
        running: view.status.is_running(),
        // One repair per chat, however many jobs it carries.
        repairing: view
            .claims
            .iter()
            .filter(|claim| claim.state == ClaimState::Investigating)
            .filter_map(|claim| claim.chat.as_deref())
            .collect::<BTreeSet<_>>()
            .len(),
    })
}

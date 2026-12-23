//! Release Gate page: one card per check declared on canonical's newest commit, in the colour of its
//! standing: green if it only passed there, orange if it both passed and failed there, red if it
//! only failed, yellow if it last passed on an older commit, grey if it never finished.
//!
//! A card keeps one height whatever its check is doing, so a loop's changes never move a control
//! under the pointer. Its strip draws the last runs as marks told apart by shape as well as colour:
//! up passed, down failed, both for a run that did both, a disc for the one under way; a line under
//! the marks of canonical's newest commit, a divider between any two commits. Runs opens the kept
//! runs below the card.
//!
//! Below the cards stands what real hardware showed ([`hardware`]), which changes none of them.

use super::*;
use crate::hardware_evidence::HardwareEvidence;
use crate::release_checks::{
    Colour, HistoryDot, LoopPhase, ReleaseGateView, Run, RunState, Standing, INTERRUPTED_DETAIL,
};
use crate::ui::view::panels_localization::{
    format as panel_format, plural as panel_plural, text as panel_text,
};
use seeddesk_mutator_paint::CanvasPainter;
use seeddesk_ui::appearance::skin::{Painter, Shaped};
use seeddesk_ui::appearance::{metric, Ink};
use std::collections::BTreeMap;

mod hardware;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use hardware::observed_hardware;
use hardware::{evidence_lines, EvidenceLine};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum ReleaseGateAction {
    Start(usize),
    Stop(usize),
    /// Switch the check's loop on, or off once its current run ends.
    Loop(usize),
    /// Start the run a loop waits with after failures.
    RunNow(usize),
    Fewer(usize),
    More(usize),
    Runs(usize),
    /// Ask a chat about every failed run on canonical's newest commit.
    AskFailures(usize),
    /// Ask a chat about one kept run.
    AskChat(usize),
}

impl ReleaseGateAction {
    /// The same control on the check or run at `index`.
    pub(crate) fn at(self, index: usize) -> Self {
        match self {
            Self::Start(_) => Self::Start(index),
            Self::Stop(_) => Self::Stop(index),
            Self::Loop(_) => Self::Loop(index),
            Self::RunNow(_) => Self::RunNow(index),
            Self::Fewer(_) => Self::Fewer(index),
            Self::More(_) => Self::More(index),
            Self::Runs(_) => Self::Runs(index),
            Self::AskFailures(_) => Self::AskFailures(index),
            Self::AskChat(_) => Self::AskChat(index),
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Start(index)
            | Self::Stop(index)
            | Self::Loop(index)
            | Self::RunNow(index)
            | Self::Fewer(index)
            | Self::More(index)
            | Self::Runs(index)
            | Self::AskFailures(index)
            | Self::AskChat(index) => index,
        }
    }
}

/// What a press asked of a check that its record does not show yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReleaseGateControl {
    Start,
    Stop,
    LoopOn,
    LoopOff,
    RunNow,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReleaseGatePanel {
    /// How many of the page's blocks are scrolled past.
    pub(crate) scroll: usize,
    /// How many runs the next press of each check asks for, by check.
    pub(crate) runs: BTreeMap<String, u32>,
    pub(crate) open_runs: Option<String>,
}

impl ReleaseGatePanel {
    pub(crate) fn runs_for(&self, check: &str) -> u32 {
        self.runs.get(check).copied().unwrap_or(1)
    }
}

pub(crate) struct ReleaseGateInput<'a> {
    pub(crate) view: Option<&'a ReleaseGateView>,
    pub(crate) problem: Option<&'a str>,
    /// The press under way for each check.
    pub(crate) control: &'a BTreeMap<String, ReleaseGateControl>,
    /// The runs a stop was asked of that have not ended yet.
    pub(crate) stopping: &'a std::collections::BTreeSet<String>,
    pub(crate) language: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReleaseGateTone {
    Heading,
    Plain,
    Subdued,
    Attention,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReleaseGateText {
    pub(crate) area: Area,
    pub(crate) text: String,
    pub(crate) tone: ReleaseGateTone,
}

/// The disc beside a check's name: what it is doing now, or its standing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReleaseGateDisc {
    Standing,
    Running,
    /// Hollow in the running colour: a loop waits before its next run.
    Waiting,
    /// Hollow in the quiet colour: no run ever finished.
    Never,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReleaseGateCard {
    pub(crate) area: Area,
    pub(crate) colour: Colour,
    pub(crate) disc: ReleaseGateDisc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReleaseGateMarkKind {
    Passed,
    Failed,
    /// A run of several that both passed and failed.
    Mixed,
    Running,
}

/// One run on a card's strip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReleaseGateMark {
    pub(crate) area: Area,
    pub(crate) kind: ReleaseGateMarkKind,
    /// When the run ended, and what the card raised on it says.
    pub(crate) when: String,
    pub(crate) detail: String,
}

pub(crate) struct ReleaseGateLayout {
    pub(crate) cards: Vec<ReleaseGateCard>,
    /// The bands behind every other kept run.
    pub(crate) bands: Vec<Area>,
    pub(crate) texts: Vec<ReleaseGateText>,
    pub(crate) buttons: Vec<(ReleaseGateAction, Area, String)>,
    /// Each card's loop switch, and whether it stands on.
    pub(crate) switches: Vec<(ReleaseGateAction, Area, bool)>,
    pub(crate) marks: Vec<ReleaseGateMark>,
    /// The lines under the marks of canonical's newest commit.
    pub(crate) newest: Vec<Area>,
    /// The dividers between the marks of two commits.
    pub(crate) dividers: Vec<Area>,
    /// What each whole strip says, for a reader that cannot see its marks.
    pub(crate) strips: Vec<(Area, String)>,
    /// The disc of each area of the hardware evidence, in its verdict's colour.
    pub(crate) evidence: Vec<(Area, Colour)>,
    /// The key to the marks, beside the page's title.
    pub(crate) key: Vec<(Area, ReleaseGateMarkKind)>,
    /// How many blocks one screen shows.
    pub(crate) capacity: usize,
    pub(crate) max_scroll: usize,
    pub(crate) scrollbar: Scrollbar,
    checks: Vec<String>,
    runs: Vec<Run>,
}

impl ReleaseGateLayout {
    pub(crate) fn action_at(&self, at: (f64, f64)) -> Option<ReleaseGateAction> {
        self.buttons
            .iter()
            .rev()
            .find(|(_, area, _)| area.contains(at.0, at.1))
            .map(|(action, _, _)| *action)
    }

    pub(crate) fn check(&self, index: usize) -> Option<&str> {
        self.checks.get(index).map(String::as_str)
    }

    pub(crate) fn run(&self, index: usize) -> Option<&Run> {
        self.runs.get(index)
    }

    /// The identity of the check, or of the run, that `action` acts on.
    pub(crate) fn subject(&self, action: ReleaseGateAction) -> Option<&str> {
        match action {
            ReleaseGateAction::AskChat(index) => self.run(index).map(|run| run.run_id.as_str()),
            _ => self.check(action.index()),
        }
    }

    /// The control like `action` on `subject`, while the page offers it.
    pub(crate) fn action_on(
        &self,
        action: ReleaseGateAction,
        subject: &str,
    ) -> Option<ReleaseGateAction> {
        self.buttons
            .iter()
            .map(|(offered, _, _)| *offered)
            .find(|offered| {
                offered.at(0) == action.at(0) && self.subject(*offered) == Some(subject)
            })
    }

    pub(crate) fn mark_at(&self, at: (f64, f64)) -> Option<usize> {
        self.marks
            .iter()
            .position(|mark| mark.area.contains(at.0, at.1))
    }

    /// Whether the switch `action` presses stands on; `None` for any other
    /// control.
    pub(crate) fn switched_on(&self, action: ReleaseGateAction) -> Option<bool> {
        self.switches
            .iter()
            .find(|(candidate, _, _)| *candidate == action)
            .map(|(_, _, on)| *on)
    }
}

/// A moment as the page writes it: always with its date.
pub(crate) fn release_gate_time(unix_ms: u64) -> String {
    crate::local_civil_time(unix_ms).map_or_else(
        || panel_text("p0551").to_owned(),
        |at| {
            format!(
                "{:02}.{:02}.{} {:02}:{:02}",
                at.day, at.month, at.year, at.hour, at.minute
            )
        },
    )
}

fn short(commit: &str) -> &str {
    commit.get(..10).unwrap_or(commit)
}

pub(crate) fn release_gate_status(standing: &Standing) -> String {
    let Some(last) = &standing.last else {
        return panel_text("release_gate.status.grey").to_owned();
    };
    let when = release_gate_time(last.when_unix_ms());
    let counts = standing.head_counts;
    let counted = |key, count: u64| {
        let count = count.max(1);
        panel_plural(
            key,
            count,
            &[("count", &count.to_string()), ("when", &when)],
        )
    };
    match standing.colour {
        Colour::Green => counted("release_gate.status.green", counts.passed),
        Colour::Yellow => panel_format(
            "release_gate.status.yellow",
            &[("commit", short(&last.commit)), ("when", &when)],
        ),
        Colour::Orange => panel_format(
            "release_gate.status.orange",
            &[
                ("passed", &counts.passed.to_string()),
                ("failed", &counts.failed.to_string()),
                ("verdict", verdict(last.state)),
                ("when", &when),
            ],
        ),
        Colour::Red if counts.failed > 0 => {
            counted("release_gate.status.red_newest", counts.failed)
        }
        Colour::Red => panel_format(
            "release_gate.status.red",
            &[("commit", short(&last.commit)), ("when", &when)],
        ),
        Colour::Grey => panel_text("release_gate.status.grey").to_owned(),
    }
}

fn running_text(run: &Run, phase: LoopPhase) -> String {
    let when = release_gate_time(run.started_unix_ms.unwrap_or(run.requested_unix_ms));
    match phase {
        LoopPhase::StoppingAfterRun => {
            return panel_format("release_gate.loop_last", &[("when", &when)]);
        }
        LoopPhase::Running | LoopPhase::Backoff => {
            return panel_format("release_gate.looping", &[("when", &when)]);
        }
        LoopPhase::Off => {}
    }
    if run.runs > 1 {
        let current = run.attempts.len().max(1).to_string();
        panel_format(
            "release_gate.running_of",
            &[
                ("when", &when),
                ("current", &current),
                ("total", &run.runs.to_string()),
            ],
        )
    } else {
        panel_format("release_gate.running", &[("when", &when)])
    }
}

/// What the check is doing now, beside its strip.
fn release_gate_now(standing: &Standing) -> Option<(String, ReleaseGateTone)> {
    let status = &standing.loop_status;
    let plain = |text: String| Some((text, ReleaseGateTone::Plain));
    if let Some(run) = &standing.active {
        return plain(running_text(run, status.phase));
    }
    match status.phase {
        LoopPhase::Running => plain(panel_text("release_gate.loop_next").to_owned()),
        LoopPhase::StoppingAfterRun => plain(panel_text("release_gate.loop_ending").to_owned()),
        LoopPhase::Backoff => {
            let Some(next) = status.next_run_unix_ms else {
                return plain(panel_text("release_gate.loop_next").to_owned());
            };
            let failures = u64::from(status.consecutive_failures.max(1));
            plain(panel_plural(
                "release_gate.backoff",
                failures,
                &[
                    ("count", &failures.to_string()),
                    ("when", &release_gate_time(next)),
                ],
            ))
        }
        LoopPhase::Off => status.detail.as_deref().map(|detail| {
            let text = if detail == INTERRUPTED_DETAIL {
                panel_text("release_gate.stopped_unexpectedly").to_owned()
            } else {
                panel_format("release_gate.stopped_because", &[("reason", detail)])
            };
            (text, ReleaseGateTone::Attention)
        }),
    }
}

fn verdict(state: RunState) -> &'static str {
    panel_text(match state {
        RunState::Running => "release_gate.verdict.running",
        RunState::Passed => "release_gate.verdict.passed",
        RunState::Failed => "release_gate.verdict.failed",
        RunState::Cancelled => "release_gate.verdict.cancelled",
        RunState::Interrupted => "release_gate.verdict.interrupted",
    })
}

pub(crate) fn release_gate_failure(run: &Run) -> Option<String> {
    run.failed_step()
        .and_then(|step| step.failures.first().cloned())
        .or_else(|| run.detail.clone())
}

/// The failure a card keeps showing: the newest one on canonical's newest
/// commit, whatever passed since, or else the last run's own.
pub(crate) fn release_gate_shown_failure(standing: &Standing) -> Option<&Run> {
    standing.last_failed_on_head.as_ref().or_else(|| {
        standing
            .last
            .as_ref()
            .filter(|run| run.state == RunState::Failed)
    })
}

fn failure_text(standing: &Standing, run: &Run) -> String {
    let line = release_gate_failure(run)
        .unwrap_or_else(|| panel_text("release_gate.no_failure_line").to_owned());
    if standing
        .last
        .as_ref()
        .is_some_and(|last| last.run_id == run.run_id)
    {
        panel_format("release_gate.failed_because", &[("line", &line)])
    } else {
        panel_format(
            "release_gate.failed_earlier",
            &[
                ("when", &release_gate_time(run.when_unix_ms())),
                ("line", &line),
            ],
        )
    }
}

pub(crate) fn release_gate_run_asks(run: &Run) -> bool {
    matches!(run.state, RunState::Failed | RunState::Interrupted)
        || (run.state != RunState::Running && run.failed_step().is_some())
}

/// How a kept run was asked for and what is left of it, beside its verdict.
fn run_kind(run: &Run) -> String {
    let (passed, failed) = run.outcome_counts();
    let mut parts = Vec::new();
    if run.continuous {
        parts.push(panel_text("release_gate.loop").to_owned());
    }
    if run.runs > 1 {
        let total = run.runs.to_string();
        parts.push(if failed > 0 {
            panel_format(
                "release_gate.failed_of",
                &[
                    ("failed", &failed.to_string()),
                    ("total", &(passed + failed).to_string()),
                ],
            )
        } else {
            let done = run.attempts.len().to_string();
            panel_format(
                "release_gate.of_runs",
                &[("done", &done), ("total", &total)],
            )
        });
    }
    // Every passed run but the newest loses its files too, which nobody
    // looks for; a failure without them has only its output to go by.
    if run.artifacts_pruned && run.state == RunState::Failed {
        parts.push(panel_text("release_gate.only_logs").to_owned());
    }
    parts.join(" · ")
}

/// One block of the page, before it is placed: a block scrolls as a whole.
enum Block<'a> {
    Card(usize, &'a Standing),
    RunsHeading(&'a Standing),
    /// What the check does, where a failure took its place on the card.
    Description(&'a Standing),
    /// The heading over the runs of canonical's newest commit, or of older ones.
    RunsOn(bool),
    Run(&'a Run, bool),
    NoRuns,
    /// One line of the hardware evidence.
    Evidence(EvidenceLine),
}

pub(crate) fn release_gate_layout(
    panel: &ReleaseGatePanel,
    input: &ReleaseGateInput<'_>,
    sidebar: i32,
    width: u32,
    height: u32,
    top: i32,
) -> ReleaseGateLayout {
    let theme = mutator_theme();
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let x = sidebar + 22;
    let room = (width - x - 22).max(1);
    // Cards and rows stop short of the scrollbar, by more than its grip
    // reaches, so a press on them is never taken for one on the scrollbar.
    let body_room = (room - scrollbar_width() - crate::SCROLLBAR_GRIP * 2).max(1);
    let line = theme.metric(theme.spacing().flake_hunt.line_height);
    let mut layout = ReleaseGateLayout {
        cards: Vec::new(),
        bands: Vec::new(),
        texts: Vec::new(),
        buttons: Vec::new(),
        switches: Vec::new(),
        marks: Vec::new(),
        newest: Vec::new(),
        dividers: Vec::new(),
        strips: Vec::new(),
        evidence: Vec::new(),
        key: Vec::new(),
        capacity: 1,
        max_scroll: 0,
        scrollbar: Scrollbar {
            x: x + room - scrollbar_width(),
            track_top: top,
            track_height: 0,
            total: 0,
            visible: 0,
            offset: 0,
        },
        checks: Vec::new(),
        runs: Vec::new(),
    };

    let lead = Area {
        x,
        y: top + metric(44),
        width: room,
        height: line,
    };
    let (lead_text, lead_tone) = match (input.view, input.problem) {
        (_, Some(problem)) => (
            panel_format("release_gate.unreadable", &[("reason", problem)]),
            ReleaseGateTone::Attention,
        ),
        // The evidence stands below the cards, where a short window hides it.
        (Some(view), None)
            if view
                .hardware
                .as_ref()
                .is_some_and(HardwareEvidence::has_problem) =>
        {
            (
                panel_text("release_gate.hardware.lead").to_owned(),
                ReleaseGateTone::Attention,
            )
        }
        (Some(view), None) => (
            panel_format(
                "release_gate.canonical",
                &[("commit", view.canonical.as_deref().map_or("?", short))],
            ),
            ReleaseGateTone::Subdued,
        ),
        (None, None) => (
            panel_text("release_gate.reading").to_owned(),
            ReleaseGateTone::Subdued,
        ),
    };
    layout.texts.push(ReleaseGateText {
        area: lead,
        text: lead_text,
        tone: lead_tone,
    });
    let Some(view) = input.view else {
        return layout;
    };

    place_key(&mut layout, x, top, room, line);

    let mut blocks = Vec::new();
    for (index, standing) in view.checks.iter().enumerate() {
        layout.checks.push(standing.check.id.clone());
        blocks.push(Block::Card(index, standing));
        if panel.open_runs.as_deref() == Some(standing.check.id.as_str()) {
            blocks.push(Block::RunsHeading(standing));
            if release_gate_shown_failure(standing).is_some() {
                blocks.push(Block::Description(standing));
            }
            if standing.history.is_empty() {
                blocks.push(Block::NoRuns);
            }
            let mut group = None;
            for (row, run) in standing.history.iter().enumerate() {
                if let Some(newest) = view.canonical.as_deref() {
                    let on_newest = run.commit == newest;
                    if group.replace(on_newest) != Some(on_newest) {
                        blocks.push(Block::RunsOn(on_newest));
                    }
                }
                blocks.push(Block::Run(run, row % 2 == 0));
            }
        }
    }
    let inset = metric(16);
    blocks.extend(
        evidence_lines(
            view.hardware.as_ref(),
            body_room - metric(CARD_TEXT) - inset,
        )
        .into_iter()
        .map(Block::Evidence),
    );
    let card_height = CardRows::of(
        Area {
            x,
            y: 0,
            width: body_room,
            height: 0,
        },
        line,
    )
    .bottom;
    let gap = metric(12);
    let block_height = |block: &Block<'_>| match block {
        Block::Card(..) => card_height + gap,
        Block::Evidence(evidence) if evidence.heads_section => line + gap,
        _ => line,
    };
    let body_top = lead.y + lead.height + metric(10);
    let bottom = (height - metric(16)).max(body_top);
    let available = bottom - body_top;
    // The furthest the page scrolls: the first block from which the rest
    // fits on one screen.
    let mut rest = 0;
    let mut max_scroll = blocks.len();
    for (index, block) in blocks.iter().enumerate().rev() {
        rest += block_height(block);
        if rest > available {
            break;
        }
        max_scroll = index;
    }
    // A last block taller than the page still scrolls into sight.
    let max_scroll = max_scroll.min(blocks.len().saturating_sub(1));
    layout.max_scroll = max_scroll;
    let scroll = panel.scroll.min(max_scroll);

    let mut y = body_top;
    let mut shown = 0;
    for block in blocks.iter().skip(scroll) {
        let height = block_height(block);
        if y + height > bottom + gap && shown > 0 {
            break;
        }
        shown += 1;
        let row = |text: String, tone| ReleaseGateText {
            area: Area {
                x: x + inset,
                y,
                width: body_room - inset,
                height: line,
            },
            text,
            tone,
        };
        match block {
            Block::Card(index, standing) => {
                let area = Area {
                    x,
                    y,
                    width: body_room,
                    height: card_height,
                };
                place_card(&mut layout, panel, input, *index, standing, area, line);
            }
            Block::RunsHeading(standing) => layout.texts.push(row(
                panel_format(
                    "release_gate.runs_heading",
                    &[("check", standing.check.name(input.language))],
                ),
                ReleaseGateTone::Heading,
            )),
            Block::Description(standing) => layout.texts.push(row(
                standing.check.description(input.language).to_owned(),
                ReleaseGateTone::Subdued,
            )),
            Block::RunsOn(newest) => layout.texts.push(row(
                panel_text(if *newest {
                    "release_gate.newest_runs"
                } else {
                    "release_gate.older_runs"
                })
                .to_owned(),
                ReleaseGateTone::Plain,
            )),
            Block::NoRuns => layout.texts.push(row(
                panel_text("release_gate.no_runs").to_owned(),
                ReleaseGateTone::Subdued,
            )),
            Block::Run(run, band) => {
                let area = Area {
                    x,
                    y,
                    width: body_room,
                    height: line,
                };
                if *band {
                    layout.bands.push(area);
                }
                place_run(&mut layout, run, area, inset, line);
            }
            Block::Evidence(evidence) => {
                let area = Area {
                    x,
                    y: y + height - line,
                    width: body_room,
                    height: line,
                };
                place_evidence(&mut layout, evidence, area, inset);
            }
        }
        y += height;
    }
    layout.capacity = shown.max(1);
    let total = i64::try_from(blocks.len()).unwrap_or(i64::MAX);
    layout.scrollbar = Scrollbar {
        track_top: body_top,
        track_height: (bottom - body_top).max(0),
        total,
        visible: total - i64::try_from(max_scroll).unwrap_or(0),
        offset: i64::try_from(scroll).unwrap_or(i64::MAX),
        ..layout.scrollbar
    };
    layout
}

/// One line of the hardware evidence: an area's heading on a band beside its disc, every other
/// line in step with it, and the section's own heading where the page's other headings stand.
fn place_evidence(layout: &mut ReleaseGateLayout, line: &EvidenceLine, area: Area, inset: i32) {
    if let Some(colour) = line.colour {
        layout.bands.push(area);
        let side = metric(14);
        layout.evidence.push((
            Area {
                x: area.x + inset,
                y: area.y + (area.height - side) / 2,
                width: side,
                height: side,
            },
            colour,
        ));
    }
    let text_x = area.x
        + if line.heads_section {
            inset
        } else {
            metric(CARD_TEXT)
        };
    layout.texts.push(ReleaseGateText {
        area: Area {
            x: text_x,
            width: (area.x + area.width - text_x).max(1),
            ..area
        },
        text: line.text.clone(),
        tone: line.tone,
    });
}

/// Where a card's rows stand.
struct CardRows {
    /// The check's name, and its controls beside it.
    name: i32,
    /// The controls but the main one: the name's own row, or one of their
    /// own on a card too narrow to hold them all beside the name.
    controls: i32,
    status: i32,
    /// The strip of runs, and what the check is doing now.
    strip: i32,
    /// The failure the card keeps showing, or what the check does.
    detail: i32,
    bottom: i32,
}

impl CardRows {
    fn of(card: Area, line: i32) -> Self {
        let name = card.y + metric(10);
        let controls = if card_is_narrow(card.width) {
            name + control_height() + metric(6)
        } else {
            name
        };
        let status = controls + control_height() + metric(2);
        let strip = status + line + metric(2);
        let detail = strip + line + metric(4);
        Self {
            name,
            controls,
            status,
            strip,
            detail,
            bottom: detail + line + metric(8),
        }
    }
}

fn control_height() -> i32 {
    metric(32)
}

/// A card's padding to its controls, and to its text past the status disc.
const CARD_INSET: i32 = 16;
const CARD_TEXT: i32 = 42;
/// How wide each control is, right to left: Start or Stop, the loop switch,
/// Runs, and the count of runs to start.
const MAIN_CONTROL: i32 = 130;
const LOOP_CONTROL: i32 = 130;
const RUNS_CONTROL: i32 = 150;
const COUNT_CONTROL: i32 = 154;
const CONTROL_GAP: i32 = 8;
/// The least a check's name keeps beside its controls.
const NAME_ROOM: i32 = 190;

/// Whether a card `width` wide gives its controls a row of their own. It
/// asks for every control a card can have, so a card keeps its height
/// whatever its check offers at the moment.
fn card_is_narrow(width: i32) -> bool {
    width
        < metric(
            CARD_TEXT
                + NAME_ROOM
                + MAIN_CONTROL
                + LOOP_CONTROL
                + RUNS_CONTROL
                + COUNT_CONTROL
                + 4 * CONTROL_GAP
                + CARD_INSET,
        )
}

/// Places a card's controls from its right edge leftwards.
struct CardControls {
    y: i32,
    left: i32,
    right: i32,
}

impl CardControls {
    /// The next control, narrowed to the room left in its row.
    fn place(&mut self, width: i32) -> Area {
        let width = metric(width).min((self.right - self.left).max(1));
        self.right -= width;
        let area = Area {
            x: self.right,
            y: self.y,
            width,
            height: control_height(),
        };
        self.right -= metric(CONTROL_GAP);
        area
    }

    fn has_room(&self, width: i32) -> bool {
        self.right - self.left >= metric(width)
    }
}

fn place_card(
    layout: &mut ReleaseGateLayout,
    panel: &ReleaseGatePanel,
    input: &ReleaseGateInput<'_>,
    index: usize,
    standing: &Standing,
    area: Area,
    line: i32,
) {
    let id = standing.check.id.as_str();
    let phase = standing.loop_status.phase;
    let pending = input.control.get(id).copied();
    let active = standing.active.as_ref();
    let running = active.is_some() || standing.loop_status.is_active();
    // A loop switched off while it waited has nothing left to finish, and
    // ends as soon as its supervisor hears of it.
    let stopping = active.map_or(phase == LoopPhase::StoppingAfterRun, |run| {
        input.stopping.contains(&run.run_id)
    });
    let starting = !running
        && matches!(
            pending,
            Some(ReleaseGateControl::Start | ReleaseGateControl::LoopOn)
        );
    layout.cards.push(ReleaseGateCard {
        area,
        colour: standing.colour,
        disc: if active.is_some() || phase == LoopPhase::Running {
            ReleaseGateDisc::Running
        } else if phase == LoopPhase::Backoff {
            ReleaseGateDisc::Waiting
        } else if standing.colour == Colour::Grey {
            ReleaseGateDisc::Never
        } else {
            ReleaseGateDisc::Standing
        },
    });

    let rows = CardRows::of(area, line);
    let text_x = area.x + metric(CARD_TEXT);
    let right = area.x + area.width - metric(CARD_INSET);
    let half = (right - text_x).max(2) / 2;
    let mut controls = CardControls {
        y: rows.name,
        left: text_x + half,
        right,
    };
    // Start, Loop and Runs stand in the same place on every card, whatever
    // else a check offers at the moment.
    let (action, label) = if starting {
        (ReleaseGateAction::Start(index), "release_gate.starting")
    } else if stopping || pending == Some(ReleaseGateControl::Stop) {
        (ReleaseGateAction::Stop(index), "release_gate.stopping")
    } else if running {
        (ReleaseGateAction::Stop(index), "release_gate.stop")
    } else {
        (ReleaseGateAction::Start(index), "release_gate.start")
    };
    let main = controls.place(MAIN_CONTROL);
    let mut name_right = controls.right;
    layout
        .buttons
        .push((action, main, panel_text(label).to_owned()));

    let looping = match pending {
        Some(ReleaseGateControl::LoopOn) => true,
        Some(ReleaseGateControl::LoopOff | ReleaseGateControl::Stop) => false,
        _ => standing.loop_status.enabled,
    };
    let narrow = rows.controls != rows.name;
    controls.y = rows.controls;
    controls.left = text_x;
    if narrow {
        controls.right = right;
    }
    let switch = controls.place(LOOP_CONTROL);
    layout.buttons.push((
        ReleaseGateAction::Loop(index),
        switch,
        panel_text("release_gate.loop").to_owned(),
    ));
    let knob_height = metric(22).min(switch.height);
    layout.switches.push((
        ReleaseGateAction::Loop(index),
        Area {
            x: switch.x + metric(6),
            y: switch.y + (switch.height - knob_height) / 2,
            width: metric(38),
            height: knob_height,
        },
        looping,
    ));

    let open = panel.open_runs.as_deref() == Some(id);
    let runs = controls.place(RUNS_CONTROL);
    layout.buttons.push((
        ReleaseGateAction::Runs(index),
        runs,
        panel_text(if open {
            "release_gate.hide_runs"
        } else {
            "release_gate.show_runs"
        })
        .to_owned(),
    ));
    if standing.check.repeatable && !running && !starting && controls.has_room(COUNT_CONTROL) {
        let count = panel.runs_for(id);
        let stepper = controls.place(COUNT_CONTROL);
        let end = metric(34);
        layout.buttons.push((
            ReleaseGateAction::Fewer(index),
            Area {
                width: end,
                ..stepper
            },
            "−".to_owned(),
        ));
        layout.buttons.push((
            ReleaseGateAction::More(index),
            Area {
                x: stepper.x + stepper.width - end,
                width: end,
                ..stepper
            },
            "+".to_owned(),
        ));
        layout.texts.push(ReleaseGateText {
            area: Area {
                x: stepper.x + end + metric(8),
                width: stepper.width - 2 * (end + metric(8)),
                ..stepper
            },
            text: panel_plural(
                "release_gate.count",
                u64::from(count),
                &[("count", &count.to_string())],
            ),
            tone: ReleaseGateTone::Plain,
        });
    }
    if !narrow {
        name_right = controls.right;
    }
    let mut strip_right = right;
    if phase == LoopPhase::Backoff && looping {
        let width = metric(140).min(half);
        let now = Area {
            x: right - width,
            y: rows.strip,
            width,
            height: line,
        };
        strip_right = now.x - metric(CONTROL_GAP);
        layout.buttons.push((
            ReleaseGateAction::RunNow(index),
            now,
            panel_text(if pending == Some(ReleaseGateControl::RunNow) {
                "release_gate.starting"
            } else {
                "release_gate.run_now"
            })
            .to_owned(),
        ));
    }

    let mut text = |y: i32, height: i32, until: i32, text: String, tone| {
        layout.texts.push(ReleaseGateText {
            area: Area {
                x: text_x,
                y,
                width: (until - text_x).max(1),
                height,
            },
            text,
            tone,
        });
    };
    text(
        rows.name,
        control_height(),
        name_right,
        standing.check.name(input.language).to_owned(),
        ReleaseGateTone::Heading,
    );
    text(
        rows.status,
        line,
        right,
        release_gate_status(standing),
        ReleaseGateTone::Plain,
    );
    let mut detail_right = right;
    let detail = if let Some(run) = release_gate_shown_failure(standing) {
        let failed = standing.failed_on_head.len().max(1);
        let width = metric(if failed > 1 { 270 } else { 170 }).min(half);
        let ask = Area {
            x: right - width,
            y: rows.detail,
            width,
            height: line,
        };
        detail_right = ask.x - metric(CONTROL_GAP);
        let failed = u64::try_from(failed).unwrap_or(u64::MAX);
        layout.buttons.push((
            ReleaseGateAction::AskFailures(index),
            ask,
            if width < metric(270) && failed > 1 {
                format!("{} ({failed})", panel_text("release_gate.ask_chat"))
            } else {
                panel_plural(
                    "release_gate.ask_chat_all",
                    failed,
                    &[("count", &failed.to_string())],
                )
            },
        ));
        (failure_text(standing, run), ReleaseGateTone::Attention)
    } else {
        (
            standing.check.description(input.language).to_owned(),
            ReleaseGateTone::Subdued,
        )
    };
    layout.texts.push(ReleaseGateText {
        area: Area {
            x: text_x,
            y: rows.detail,
            width: (detail_right - text_x).max(1),
            height: line,
        },
        text: detail.0,
        tone: detail.1,
    });
    let strip_end = place_strip(layout, standing, text_x, rows.strip);
    if let Some((now, tone)) = release_gate_now(standing) {
        layout.texts.push(ReleaseGateText {
            area: Area {
                x: strip_end,
                y: rows.strip,
                width: (strip_right - strip_end).max(1),
                height: line,
            },
            text: now,
            tone,
        });
    }
}

/// The room one mark stands in, the mark's own width and height, and the gap
/// a divider between two commits stands in.
fn mark_pitch() -> i32 {
    metric(13)
}
fn mark_height() -> i32 {
    metric(19)
}
fn commit_gap() -> i32 {
    metric(9)
}

const fn mark_kind(dot: &HistoryDot) -> ReleaseGateMarkKind {
    match dot.state {
        RunState::Running => ReleaseGateMarkKind::Running,
        _ if dot.mixed => ReleaseGateMarkKind::Mixed,
        RunState::Passed => ReleaseGateMarkKind::Passed,
        _ => ReleaseGateMarkKind::Failed,
    }
}

/// Draw `standing`'s last runs as marks from `x` on, oldest first, and answer
/// where the text beside them starts.
fn place_strip(layout: &mut ReleaseGateLayout, standing: &Standing, x: i32, y: i32) -> i32 {
    let dots = &standing.recent_history;
    if dots.is_empty() {
        return x;
    }
    let mut at = x;
    let mut earlier: Option<&HistoryDot> = None;
    let mut line_from = None;
    let underline = |from: i32, to: i32| Area {
        x: from,
        y: y + mark_height() + metric(2),
        width: to - from,
        height: metric(2).max(1),
    };
    for dot in dots {
        if earlier.is_some_and(|earlier| earlier.commit != dot.commit) {
            if let Some(from) = line_from.take() {
                layout.newest.push(underline(from, at));
            }
            layout.dividers.push(Area {
                x: at + commit_gap() / 2,
                y,
                width: metric(1).max(1),
                height: mark_height(),
            });
            at += commit_gap();
        }
        if dot.on_canonical {
            line_from.get_or_insert(at);
        }
        let run = standing.history.iter().find(|run| run.run_id == dot.run_id);
        let mut detail = panel_format(
            if dot.on_canonical {
                "release_gate.mark.newest"
            } else {
                "release_gate.mark.older"
            },
            &[
                ("verdict", verdict(dot.state)),
                ("commit", short(&dot.commit)),
            ],
        );
        for more in run
            .map(run_kind)
            .filter(|kind| !kind.is_empty())
            .into_iter()
            .chain(run.and_then(release_gate_failure))
        {
            detail.push('\n');
            detail.push_str(&more);
        }
        layout.marks.push(ReleaseGateMark {
            area: Area {
                x: at,
                y,
                width: mark_pitch(),
                height: mark_height(),
            },
            kind: mark_kind(dot),
            when: release_gate_time(dot.when_unix_ms),
            detail,
        });
        at += mark_pitch();
        earlier = Some(dot);
    }
    if let Some(from) = line_from {
        layout.newest.push(underline(from, at));
    }
    let count = |state| dots.iter().filter(|dot| dot.state == state).count();
    layout.strips.push((
        Area {
            x,
            y,
            width: at - x,
            height: mark_height(),
        },
        panel_format(
            "release_gate.strip",
            &[
                ("total", &dots.len().to_string()),
                ("passed", &count(RunState::Passed).to_string()),
                ("failed", &count(RunState::Failed).to_string()),
            ],
        ),
    ));
    at + metric(14)
}

/// The key to the strips' marks, on the title's row where it fits beside it.
fn place_key(layout: &mut ReleaseGateLayout, x: i32, top: i32, room: i32, line: i32) {
    let entries = [
        (Some(ReleaseGateMarkKind::Passed), "release_gate.key.passed"),
        (Some(ReleaseGateMarkKind::Failed), "release_gate.key.failed"),
        (Some(ReleaseGateMarkKind::Mixed), "release_gate.key.mixed"),
        (
            Some(ReleaseGateMarkKind::Running),
            "release_gate.key.running",
        ),
        (None, "release_gate.key.newest"),
    ]
    .map(|(kind, key)| {
        let text = panel_text(key);
        let letters = i32::try_from(text.chars().count()).unwrap_or(0);
        (kind, text, metric(34 + 9 * letters))
    });
    let wanted = entries.iter().map(|(_, _, width)| width).sum::<i32>();
    if room < wanted + metric(180) {
        return;
    }
    let y = top + metric(10);
    let mut at = x + room - wanted;
    for (kind, text, width) in entries {
        let sample = Area {
            x: at,
            y: y + (line - mark_height()) / 2,
            width: mark_pitch(),
            height: mark_height(),
        };
        if let Some(kind) = kind {
            layout.key.push((sample, kind));
        } else {
            layout.newest.push(Area {
                y: sample.y + mark_height() - metric(4),
                height: metric(2).max(1),
                ..sample
            });
        }
        let text_x = at + mark_pitch() + metric(5);
        layout.texts.push(ReleaseGateText {
            area: Area {
                x: text_x,
                y,
                width: at + width - text_x,
                height: line,
            },
            text: text.to_owned(),
            tone: ReleaseGateTone::Subdued,
        });
        at += width;
    }
}

fn place_run(layout: &mut ReleaseGateLayout, run: &Run, area: Area, inset: i32, line: i32) {
    let index = layout.runs.len();
    layout.runs.push(run.clone());
    let ask = metric(170);
    let mut cell_x = area.x + inset;
    let trailing = if release_gate_run_asks(run) { ask } else { 0 };
    let room = (area.width - 2 * inset - trailing).max(1);
    let cells = [
        (
            release_gate_time(run.when_unix_ms()),
            metric(150),
            ReleaseGateTone::Plain,
        ),
        (
            verdict(run.state).to_owned(),
            metric(125),
            if run.state == RunState::Failed {
                ReleaseGateTone::Attention
            } else {
                ReleaseGateTone::Plain
            },
        ),
        (
            short(&run.commit).to_owned(),
            metric(105),
            ReleaseGateTone::Subdued,
        ),
        (run_kind(run), metric(170), ReleaseGateTone::Subdued),
    ];
    let mut used = 0;
    for (text, width, tone) in cells {
        let width = width.min((room - used).max(1));
        if !text.is_empty() {
            layout.texts.push(ReleaseGateText {
                area: Area {
                    x: cell_x,
                    y: area.y,
                    width: (width - metric(6)).max(1),
                    height: line,
                },
                text,
                tone,
            });
        }
        cell_x += width;
        used += width;
    }
    if let Some(failure) = release_gate_failure(run) {
        layout.texts.push(ReleaseGateText {
            area: Area {
                x: cell_x,
                y: area.y,
                width: (room - used).max(1),
                height: line,
            },
            text: failure,
            tone: ReleaseGateTone::Subdued,
        });
    }
    if trailing > 0 {
        layout.buttons.push((
            ReleaseGateAction::AskChat(index),
            Area {
                x: area.x + area.width - inset - ask + metric(8),
                y: area.y + 2,
                width: ask - metric(8),
                height: line - 4,
            },
            panel_text("release_gate.ask_chat").to_owned(),
        ));
    }
}

fn colour_of(colour: Colour) -> Color {
    let theme = mutator_theme();
    let palette = theme.palette();
    theme.color(match colour {
        Colour::Green => palette.status.landed,
        Colour::Yellow => palette.status.attention,
        Colour::Orange => palette.status.mixed,
        Colour::Red => palette.status.failed,
        Colour::Grey => palette.flake_hunt.subdued,
    })
}

fn pill(canvas: &mut Canvas<'_>, area: Area, color: Color) {
    let radius = area.width.min(area.height) / 2;
    rounded_rect(
        canvas,
        area.x,
        area.y,
        area.width,
        area.height,
        radius,
        color,
    );
}

/// One run's mark inside `area`: a bar up for passed, down for failed, both
/// ways for a run that did both, and a disc for the one under way.
fn draw_mark(canvas: &mut Canvas<'_>, area: Area, kind: ReleaseGateMarkKind) {
    let theme = mutator_theme();
    let status = &theme.palette().status;
    let color = theme.color(match kind {
        ReleaseGateMarkKind::Passed => status.landed,
        ReleaseGateMarkKind::Failed => status.failed,
        ReleaseGateMarkKind::Mixed => status.mixed,
        ReleaseGateMarkKind::Running => status.running,
    });
    let width = area.width - metric(4);
    let x = area.x + (area.width - width) / 2;
    if kind == ReleaseGateMarkKind::Running {
        let disc = Area {
            x,
            y: area.y + (area.height - width) / 2,
            width,
            height: width,
        };
        pill(canvas, disc, color);
        return;
    }
    let half = (area.height - metric(1).max(1)) / 2;
    if kind != ReleaseGateMarkKind::Failed {
        fill_rect(canvas, x, area.y, width, half, color);
    }
    if kind != ReleaseGateMarkKind::Passed {
        fill_rect(canvas, x, area.y + area.height - half, width, half, color);
    }
}

/// The card raised on a mark: no wider than what it says, and from the mark
/// on, so it never reaches back over the sidebar.
fn mark_card(
    font: &Font,
    (width, height): (u32, u32),
    mark: &ReleaseGateMark,
) -> (Area, Vec<String>) {
    let (card, lines) = hover_detail_card_layout(font, width, height, &mark.detail, mark.area);
    let widest = lines
        .iter()
        .chain(std::iter::once(&mark.when))
        .map(|line| text_width(font, line, hover_card_text_size()).ceil() as i32)
        .max()
        .unwrap_or(0);
    let fitted = (widest + 2 * HOVER_CARD_PADDING).min(card.width);
    let right = i32::try_from(width).unwrap_or(i32::MAX) - HOVER_CARD_PADDING;
    let card = Area {
        x: mark.area.x.min(right - fitted),
        width: fitted,
        ..card
    };
    (card, lines)
}

/// A status disc, drawn as an edge so high contrast brightens it; hollow ones show the band behind.
fn draw_disc(canvas: &mut Canvas<'_>, disc: Area, color: Color, hollow: bool) {
    canvas.inked(Ink::Edge, |canvas| pill(canvas, disc, color));
    if hollow {
        let theme = mutator_theme();
        let rim = metric(3).max(1);
        pill(
            canvas,
            Area {
                x: disc.x + rim,
                y: disc.y + rim,
                width: disc.width - 2 * rim,
                height: disc.height - 2 * rim,
            },
            theme.color(theme.palette().flake_hunt.heading_band),
        );
    }
}

fn draw_card(canvas: &mut Canvas<'_>, card: &ReleaseGateCard, line: i32) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let colour = colour_of(card.colour);
    let area = card.area;
    let face = looks::flake_hunt::band();
    let rim = metric(2);
    // High contrast darkens a surface and brightens an edge. The status
    // colours are all that says how the check stands, so each is drawn as an
    // edge: the rim, the bar, the disc and every mark.
    canvas.inked(Ink::Edge, |canvas| {
        CanvasPainter::new(canvas).shaped(&Shaped {
            corners: face.corners,
            ..Shaped::plain(skins::skin_area(area), looks::color(colour))
        });
    });
    skins::on(canvas).button(
        Area {
            x: area.x + rim,
            y: area.y + rim,
            width: area.width - 2 * rim,
            height: area.height - 2 * rim,
        },
        &face,
        State::REST,
    );
    let bar = Area {
        x: area.x + metric(7),
        y: area.y + metric(10),
        width: metric(6),
        height: area.height - metric(20),
    };
    canvas.inked(Ink::Edge, |canvas| pill(canvas, bar, colour));
    let side = metric(14);
    let rows = CardRows::of(area, line);
    let disc = Area {
        x: area.x + metric(21),
        y: rows.name + (control_height() - side) / 2,
        width: side,
        height: side,
    };
    let running = theme.color(palette.status.running);
    let (color, hollow) = match card.disc {
        ReleaseGateDisc::Standing => (colour, false),
        ReleaseGateDisc::Running => (running, false),
        ReleaseGateDisc::Waiting => (running, true),
        ReleaseGateDisc::Never => (colour, true),
    };
    draw_disc(canvas, disc, color, hollow);
}

pub(crate) fn render_release_gate(
    canvas: &mut Canvas<'_>,
    (width, height): (u32, u32),
    font: &Font,
    sidebar: i32,
    top: i32,
    layout: &ReleaseGateLayout,
    hovered: Option<usize>,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().flake_hunt;
    let text_size = theme.text(typography.text);
    let line = theme.metric(theme.spacing().flake_hunt.line_height);
    let room = (i32::try_from(width).unwrap_or(i32::MAX) - sidebar - 44).max(1);
    let tone_color = |tone: ReleaseGateTone| {
        theme.color(match tone {
            ReleaseGateTone::Heading => palette.flake_hunt.heading,
            ReleaseGateTone::Plain => palette.flake_hunt.text,
            ReleaseGateTone::Subdued => palette.flake_hunt.subdued,
            ReleaseGateTone::Attention => palette.flake_hunt.attention,
        })
    };
    draw_fitted_text(
        canvas,
        font,
        sidebar + 22,
        top + metric(28),
        panel_text("release_gate.title"),
        room,
        theme.text(typography.title),
        theme.color(palette.flake_hunt.title),
    );
    for card in &layout.cards {
        draw_card(canvas, card, line);
    }
    for band in &layout.bands {
        skins::on(canvas).button(*band, &looks::flake_hunt::band(), State::REST);
    }
    for (area, colour) in &layout.evidence {
        draw_disc(canvas, *area, colour_of(*colour), *colour == Colour::Grey);
    }
    for (area, kind) in layout
        .key
        .iter()
        .map(|(area, kind)| (*area, *kind))
        .chain(layout.marks.iter().map(|mark| (mark.area, mark.kind)))
    {
        canvas.inked(Ink::Edge, |canvas| draw_mark(canvas, area, kind));
    }
    for (areas, color) in [
        (&layout.newest, palette.flake_hunt.text),
        (&layout.dividers, palette.flake_hunt.subdued),
    ] {
        for area in areas {
            fill_rect(
                canvas,
                area.x,
                area.y,
                area.width,
                area.height,
                theme.color(color),
            );
        }
    }
    let baseline = |area: &Area| area.y + (area.height + metric(11)) / 2;
    for text in &layout.texts {
        draw_text(
            canvas,
            font,
            text.area.x,
            baseline(&text.area),
            &fit_text_prefix(font, &text.text, text.area.width, text_size),
            text_size,
            tone_color(text.tone),
        );
    }
    for (action, area, label) in &layout.buttons {
        if let Some((_, track, on)) = layout
            .switches
            .iter()
            .find(|(candidate, _, _)| candidate == action)
        {
            skins::on(canvas).switch(
                *track,
                &looks::overlays::coordinator_switch(*on, false, false, track.height / 2),
                State::REST.selected(*on),
            );
            let x = track.x + track.width + metric(8);
            draw_text(
                canvas,
                font,
                x,
                baseline(area),
                &fit_text_prefix(font, label, area.x + area.width - x, text_size),
                text_size,
                tone_color(ReleaseGateTone::Plain),
            );
            continue;
        }
        let main = matches!(
            action,
            ReleaseGateAction::Start(_) | ReleaseGateAction::Stop(_)
        );
        skins::on(canvas).button(*area, &looks::flake_hunt::button(main), State::REST);
        draw_centered_text(
            canvas,
            font,
            area.x + area.width / 2,
            baseline(area),
            &fit_text_prefix(font, label, (area.width - 16).max(1), text_size),
            text_size,
            if main {
                theme.color(palette.button.on_action)
            } else {
                theme.color(palette.button.on_plain)
            },
        );
    }
    draw_scrollbar(canvas, layout.scrollbar);
    if let Some(mark) = hovered.and_then(|index| layout.marks.get(index)) {
        let (card, lines) = mark_card(font, (width, height), mark);
        render_hover_card(canvas, font, card, &mark.when, &lines);
    }
}

//! The list scrolls by line, so the chart is sliced into line-height bands that each draw the
//! clipped chart.

use super::*;
use crate::events::mpsc;
use crate::test_jobs::history::{Cached, Index, JobKey, Prepared, Query, Series};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

/// The lines as laid out last, and what they were laid out for: the width,
/// the text's size, the language and whom each run ran for.
type CachedLines = Option<(
    i32,
    i32,
    seeddesk_locale::Language,
    Vec<String>,
    Vec<TestJobsLine>,
)>;
pub(super) const CHART_BANDS: u8 = 7;
pub type ExportRead = (
    JobKey,
    mpsc::Receiver<Result<Option<std::path::PathBuf>, String>>,
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryAction {
    Toggle,
    Range(u16),
    Run(u8),
    Point(u16),
    OpenPoint,
    Back,
    Older,
    Newest,
    Refresh,
    Copy,
    Export,
    Outcome,
    Host,
    Zoom(i8),
    Pan(i8),
    PointStep(i8),
    Baseline,
    ClearBaseline,
    Measurements,
    Measurement(JobKey),
}

pub struct Detail {
    pub query: Query,
    pub cache: Option<Cached>,
    pub error: Option<String>,
    pub dirty: bool,
    pub checked_at: u64,
    pub metric: String,
    pub selected: Option<usize>,
    pub export_note: String,
    pub deferred: seeddesk_ui::StableList<Cached>,
    pub requested: seeddesk_ui::StableList<Cached>,
    show_measurements: bool,
    baseline: Option<(String, crate::test_jobs::history::Point)>,
    lines: std::sync::Mutex<CachedLines>,
}

impl Detail {
    pub fn new(job: String) -> Self {
        Self {
            query: Query::new(job),
            cache: None,
            error: None,
            dirty: true,
            checked_at: 0,
            metric: "seconds".to_owned(),
            selected: None,
            export_note: String::new(),
            deferred: seeddesk_ui::StableList::default(),
            requested: seeddesk_ui::StableList::press_only(),
            show_measurements: false,
            baseline: None,
            lines: std::sync::Mutex::new(None),
        }
    }
    pub fn prepared(&self) -> Option<&Arc<Prepared>> {
        self.cache.as_ref().map(|cache| &cache.prepared)
    }
    pub fn metric(&self) -> Option<(&String, &Arc<Series>)> {
        let data = self.prepared()?;
        data.series
            .get_key_value(&self.metric)
            .or_else(|| data.series.first_key_value())
    }
    pub fn invalidate_lines(&mut self) {
        *self
            .lines
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
    pub fn copy_details(&self) -> Option<String> {
        if self.dirty {
            return None;
        }
        let mut text = self.prepared()?.copy_text.clone();
        if let Some((name, series)) = self.metric() {
            if let Some(point) = self.selected.and_then(|i| series.points.get(i)) {
                text.push_str(&format!(
                    "selected_metric={name}\nat_unix_ms={}\nvalue={}\nrun={}\n",
                    point.at, point.value, point.run
                ));
            }
        }
        if !self.export_note.is_empty() {
            text.push_str(&self.export_note);
        }
        Some(text)
    }
    pub fn change(&mut self, action: HistoryAction) {
        self.invalidate_lines();
        self.deferred.reset();
        self.requested.reset();
        match action {
            HistoryAction::Measurements => {
                self.show_measurements = !self.show_measurements;
                return;
            }
            HistoryAction::Measurement(key) => {
                if let Some(data) = self.prepared() {
                    if let Some(name) = data.series.keys().find(|name| JobKey::of(name) == key) {
                        self.metric = name.clone();
                    }
                }
                self.show_measurements = false;
                self.selected = None;
                return;
            }
            HistoryAction::Baseline => {
                if let Some((name, series)) = self.metric() {
                    if let Some(point) = self.selected.and_then(|i| series.points.get(i)) {
                        self.baseline = Some((name.clone(), point.clone()));
                    }
                }
                return;
            }
            HistoryAction::ClearBaseline => {
                self.baseline = None;
                return;
            }
            HistoryAction::Range(days) => {
                self.query.days = (days != 0).then_some(u32::from(days));
                self.query.window = None;
                self.query.before = None;
                self.query.run = None;
            }
            HistoryAction::Outcome => {
                const NAMES: [&str; 4] = ["passed", "failed", "stopped", "host-unavailable"];
                self.query.outcome = match self
                    .query
                    .outcome
                    .as_ref()
                    .and_then(|current| NAMES.iter().position(|n| *n == current))
                {
                    None => Some(NAMES[0].to_owned()),
                    Some(i) => NAMES.get(i + 1).map(|s| (*s).to_owned()),
                };
                self.query.before = None;
            }
            HistoryAction::Host => {
                if let Some(data) = self.prepared() {
                    let next = match &self.query.host {
                        None => data.hosts.first().cloned(),
                        Some(current) => data
                            .hosts
                            .range((
                                std::ops::Bound::Excluded(current.clone()),
                                std::ops::Bound::Unbounded,
                            ))
                            .next()
                            .cloned(),
                    };
                    self.query.host = next;
                }
                self.query.before = None;
            }
            HistoryAction::Zoom(by) | HistoryAction::Pan(by) => {
                let Some((_, series)) = self.metric() else {
                    return;
                };
                let Some(first) = series.points.first() else {
                    return;
                };
                let Some(last) = series.points.last() else {
                    return;
                };
                let (start, end) = self.query.window.unwrap_or((first.at, last.at));
                let width = end.saturating_sub(start).max(1000);
                let middle = self
                    .selected
                    .and_then(|i| series.points.get(i))
                    .map_or(start + width / 2, |p| p.at);
                let window = Some(if matches!(action, HistoryAction::Zoom(_)) {
                    let half = if by > 0 { width / 4 } else { width };
                    (middle.saturating_sub(half), middle.saturating_add(half))
                } else if by > 0 {
                    (
                        start.saturating_add(width / 2),
                        end.saturating_add(width / 2),
                    )
                } else {
                    (
                        start.saturating_sub(width / 2),
                        end.saturating_sub(width / 2),
                    )
                });
                self.query.window = window;
                self.query.days = None;
                self.query.before = None;
            }
            HistoryAction::PointStep(by) => {
                let count = self.metric().map_or(0, |(_, s)| s.points.len());
                if count > 0 {
                    self.selected = Some(
                        self.selected
                            .map_or(if by >= 0 { 0 } else { count - 1 }, |index| {
                                index.saturating_add_signed(isize::from(by)).min(count - 1)
                            }),
                    );
                }
                return;
            }
            HistoryAction::Run(index) => {
                if let Some(run) = self.prepared().and_then(|p| p.runs.get(usize::from(index))) {
                    self.query.run = Some(run.id.clone());
                }
            }
            HistoryAction::Point(index) => {
                self.selected = Some(usize::from(index));
                return;
            }
            HistoryAction::OpenPoint => {
                if let Some(point) = self
                    .metric()
                    .and_then(|(_, s)| self.selected.and_then(|i| s.points.get(i)))
                {
                    self.query.run = Some(point.run.clone());
                }
            }
            HistoryAction::Back => self.query.run = None,
            HistoryAction::Older => {
                if let Some(last) = self.prepared().and_then(|p| p.runs.last()) {
                    self.query.before = Some((last.ended, last.id.clone()));
                }
            }
            HistoryAction::Newest => {
                self.query.before = None;
            }
            HistoryAction::Refresh => self.cache = None,
            HistoryAction::Toggle | HistoryAction::Copy | HistoryAction::Export => return,
        }
        self.selected = None;
        self.dirty = true;
    }
}

pub struct HistoryRead {
    pub key: JobKey,
    pub query: Query,
    pub receiver: mpsc::Receiver<Result<Cached, String>>,
    pub cancel: Arc<AtomicBool>,
}

impl Drop for HistoryRead {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlStyle {
    Segment,
    Pill,
    Quiet,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    pub key: JobKey,
    pub action: HistoryAction,
    /// What the control is called, for Point at... and assistive technology.
    pub label: String,
    /// What it shows, where a sign says it in less room than its name.
    pub shown: String,
    pub selected: bool,
    pub style: ControlStyle,
    pub x: i32,
    pub width: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tone {
    Plain,
    Muted,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub label: String,
    pub value: String,
    pub caption: String,
    pub tone: Tone,
    /// Passed and failed runs out of all, drawn as one bar along the foot.
    pub split: Option<(u64, u64, u64)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Field {
    When,
    Result,
    Time,
    Where,
    Memory,
    Cpus,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub field: Field,
    pub title: String,
    pub left: i32,
    pub right: i32,
    pub numeric: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub words: String,
    pub tone: Tone,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunCells {
    pub when: String,
    pub outcome: Outcome,
    pub time: String,
    /// Its time against the longest the table shows.
    pub share: Option<f32>,
    pub cpus: String,
    pub memory: String,
    pub place: String,
    pub columns: Arc<Vec<Column>>,
}

/// One measurement drawn against time, with everything its axes say worked
/// out once for every band that draws it.
#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub name: String,
    pub series: Arc<Series>,
    pub selected: Option<usize>,
    pub low: f64,
    pub high: f64,
    /// Each gridline's value and label.
    pub values: Vec<(f64, String)>,
    /// Each time label, and where it stands across the plot from 0 to 1.
    pub times: Vec<(f32, String)>,
    pub median: Option<f64>,
    /// The point the reader chose to compare with, where it is of this
    /// measurement.
    pub baseline: Option<f64>,
    /// What each point is, for Point at...
    pub labels: Arc<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HistoryLine {
    Toolbar {
        lead: String,
        controls: Vec<Control>,
    },
    Title {
        back: Control,
        outcome: Option<Outcome>,
        title: String,
        detail: String,
    },
    Heading {
        title: String,
        detail: String,
    },
    Note {
        text: String,
        tone: Tone,
    },
    Tiles(Vec<Tile>),
    Chart {
        key: JobKey,
        chart: Arc<Chart>,
        band: u8,
    },
    Columns(Arc<Vec<Column>>),
    Run {
        key: JobKey,
        index: u8,
        label: String,
        cells: RunCells,
    },
    Gap,
}

impl HistoryLine {
    pub(super) fn height(&self) -> i32 {
        metric(match self {
            Self::Toolbar { .. } | Self::Title { .. } => 36,
            Self::Heading { .. } => 30,
            Self::Note { .. } => 24,
            Self::Tiles(_) => 84,
            Self::Chart { .. } => BAND,
            Self::Columns(_) => 26,
            Self::Run { .. } => 30,
            Self::Gap => 10,
        })
    }
}

/// One band of the chart, before scaling.
const BAND: i32 = 28;

pub fn lines(
    key: JobKey,
    detail: &Detail,
    chat_title: &dyn Fn(&str) -> Option<String>,
    font: &Font,
    width: i32,
) -> Vec<TestJobsLine> {
    let language = seeddesk_locale::presentation::preferences().language;
    // A chat's title can change while its runs are shown.
    let owners: Vec<String> = detail
        .prepared()
        .map(|data| {
            data.runs
                .iter()
                .chain(&data.selected)
                .map(|run| owner_of(run, chat_title))
                .collect()
        })
        .unwrap_or_default();
    let mut cache = detail
        .lines
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.as_ref().is_none_or(|(w, pitch, l, named, _)| {
        *w != width || *pitch != metric(140) || *l != language || *named != owners
    }) {
        let lines = uncached_lines(key, detail, chat_title, font, width)
            .into_iter()
            .map(|line| TestJobsLine::History(Arc::new(line)))
            .collect();
        *cache = Some((width, metric(140), language, owners, lines));
    }
    cache.as_ref().expect("history lines cached").4.clone()
}

/// Resolves `run`'s owner like the Running page (chat title, Merge Manager, etc.); unknown or
/// imported requester strings stay verbatim.
fn owner_of(
    run: &crate::test_jobs::history::Run,
    chat_title: &dyn Fn(&str) -> Option<String>,
) -> String {
    use crate::test_jobs::fleet::OwnerKind;
    match OwnerKind::of(Some(run.owner.as_str())) {
        OwnerKind::Other => run.owner.clone(),
        kind => fleet::owner_words(&kind, chat_title).0,
    }
}

struct Item {
    action: HistoryAction,
    label: String,
    shown: Option<&'static str>,
    selected: bool,
    style: ControlStyle,
}

fn item(action: HistoryAction, label: &str, selected: bool, style: ControlStyle) -> Item {
    Item {
        action,
        label: label.to_owned(),
        shown: None,
        selected,
        style,
    }
}

fn sign(action: HistoryAction, label: &str, shown: &'static str) -> Item {
    Item {
        action,
        label: label.to_owned(),
        shown: Some(shown),
        selected: false,
        style: ControlStyle::Quiet,
    }
}

fn control_height() -> i32 {
    metric(26)
}

fn control_width(font: &Font, item: &Item, room: i32) -> i32 {
    let shown = item.shown.unwrap_or(&item.label);
    let pad = metric(match item.style {
        ControlStyle::Segment | ControlStyle::Pill => 12,
        ControlStyle::Quiet => 7,
    });
    (text_width(font, shown, small_text_size()).ceil() as i32 + 2 * pad).clamp(1, room.max(1))
}

fn placed(key: JobKey, font: &Font, item: Item, x: i32, room: i32) -> Control {
    let width = control_width(font, &item, room);
    Control {
        key,
        action: item.action,
        shown: item.shown.map_or_else(|| item.label.clone(), str::to_owned),
        label: item.label,
        selected: item.selected,
        style: item.style,
        x,
        width,
    }
}

fn toolbar(
    key: JobKey,
    font: &Font,
    width: i32,
    lead: String,
    left: Vec<Item>,
    right: Vec<Item>,
) -> Vec<HistoryLine> {
    let inset = content_inset();
    let end = (width - inset).max(inset + 1);
    let room = end - inset;
    let gap = metric(6);
    let mut lines = Vec::new();
    let mut controls: Vec<Control> = Vec::new();
    let mut lead = lead;
    let mut x = inset;
    if !lead.is_empty() {
        x += text_width(font, &lead, small_text_size()).ceil() as i32 + metric(12);
    }
    let place = |item: Item, x: i32, width: i32| Control {
        width,
        ..placed(key, font, item, x, room)
    };
    let mut previous: Option<ControlStyle> = None;
    for item in left {
        let width = control_width(font, &item, room);
        let spacing = match (previous, item.style) {
            (None, _) => 0,
            (Some(ControlStyle::Segment), ControlStyle::Segment) => 0,
            _ => gap,
        };
        if x + spacing + width > end && (!controls.is_empty() || x > inset) {
            lines.push(HistoryLine::Toolbar {
                lead: std::mem::take(&mut lead),
                controls: std::mem::take(&mut controls),
            });
            x = inset;
        } else {
            x += spacing;
        }
        previous = Some(item.style);
        controls.push(place(item, x, width));
        x += width;
    }
    let widths: Vec<i32> = right
        .iter()
        .map(|item| control_width(font, item, room))
        .collect();
    let together = widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1).max(0);
    if !right.is_empty() && x + metric(16) + together > end && x > inset {
        lines.push(HistoryLine::Toolbar {
            lead: std::mem::take(&mut lead),
            controls: std::mem::take(&mut controls),
        });
    }
    if together <= room {
        let mut x = end - together;
        for (item, width) in right.into_iter().zip(widths) {
            controls.push(place(item, x, width));
            x += width + gap;
        }
    } else {
        let mut x = inset;
        for (item, width) in right.into_iter().zip(widths) {
            if x + width > end && !controls.is_empty() {
                lines.push(HistoryLine::Toolbar {
                    lead: std::mem::take(&mut lead),
                    controls: std::mem::take(&mut controls),
                });
                x = inset;
            }
            controls.push(place(item, x, width));
            x += width + gap;
        }
    }
    if !controls.is_empty() || !lead.is_empty() {
        lines.push(HistoryLine::Toolbar { lead, controls });
    }
    lines
}

fn uncached_lines(
    key: JobKey,
    detail: &Detail,
    chat_title: &dyn Fn(&str) -> Option<String>,
    font: &Font,
    width: i32,
) -> Vec<HistoryLine> {
    use ControlStyle::{Pill, Quiet, Segment};
    let mut lines = Vec::new();
    let in_run = detail.query.run.is_some();
    if !in_run {
        let ranges = [
            (1, "jobs.history.day", detail.query.days == Some(1)),
            (7, "jobs.history.week", detail.query.days == Some(7)),
            (30, "jobs.history.month", detail.query.days == Some(30)),
            (
                0,
                "jobs.history.all",
                detail.query.days.is_none() && detail.query.window.is_none(),
            ),
        ]
        .into_iter()
        .map(|(days, label, selected)| {
            item(
                HistoryAction::Range(days),
                panel_text(label),
                selected,
                Segment,
            )
        })
        .collect();
        let outcome = detail
            .query
            .outcome
            .as_deref()
            .map(outcome_label)
            .unwrap_or_else(|| panel_text("jobs.history.all_outcomes").to_owned());
        let host = detail
            .query
            .host
            .as_ref()
            .map(|host| {
                if host.is_empty() {
                    panel_text("jobs.history.unknown_host").to_owned()
                } else {
                    host.clone()
                }
            })
            .unwrap_or_else(|| panel_text("jobs.history.all_hosts").to_owned());
        let filters = vec![
            item(
                HistoryAction::Outcome,
                &outcome,
                detail.query.outcome.is_some(),
                Pill,
            ),
            item(
                HistoryAction::Host,
                &host,
                detail.query.host.is_some(),
                Pill,
            ),
        ];
        lines.extend(toolbar(key, font, width, String::new(), ranges, filters));
    }
    if let Some(error) = &detail.error {
        lines.push(HistoryLine::Note {
            text: panel_format("jobs.history.error", &[("error", error)]),
            tone: Tone::Failed,
        });
    }
    let actions = || {
        vec![
            item(
                HistoryAction::Copy,
                panel_text("jobs.history.copy"),
                false,
                Quiet,
            ),
            item(
                HistoryAction::Export,
                panel_text("jobs.history.export"),
                false,
                Quiet,
            ),
            item(
                HistoryAction::Refresh,
                panel_text("jobs.history.refresh"),
                false,
                Quiet,
            ),
        ]
    };
    if detail.dirty {
        lines.push(HistoryLine::Note {
            text: panel_text("jobs.history.loading").to_owned(),
            tone: Tone::Muted,
        });
        lines.push(HistoryLine::Gap);
        return lines;
    }
    let Some(data) = detail.prepared() else {
        lines.push(HistoryLine::Gap);
        return lines;
    };
    let unavailable = match data.index {
        Index::Ready => None,
        Index::NotPublished => Some(panel_text("jobs.history.not_published").to_owned()),
    };
    if let Some(text) = unavailable {
        lines.push(HistoryLine::Note {
            text,
            tone: Tone::Muted,
        });
        lines.extend(toolbar(
            key,
            font,
            width,
            String::new(),
            Vec::new(),
            vec![item(
                HistoryAction::Refresh,
                panel_text("jobs.history.refresh"),
                false,
                Quiet,
            )],
        ));
        lines.push(HistoryLine::Gap);
        return lines;
    }
    let fit = usize::try_from((width - 2 * content_inset()) / metric(140).max(1))
        .unwrap_or(1)
        .clamp(2, 6);
    if in_run {
        let mut back = item(
            HistoryAction::Back,
            panel_text("jobs.history.all_runs"),
            false,
            Quiet,
        );
        back.shown = Some(panel_text("jobs.history.all_runs_shown"));
        let back = placed(key, font, back, content_inset(), width);
        let (outcome, title, detail_text) = match &data.selected {
            Some(run) => (
                Some(outcome_of(&run.outcome)),
                panel_format("jobs.history.run_title", &[("when", &when_of(run))]),
                [
                    run.place(),
                    owner_of(run, chat_title),
                    run.commit.chars().take(12).collect(),
                ]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
            ),
            None => (None, String::new(), String::new()),
        };
        lines.push(HistoryLine::Title {
            back,
            outcome,
            title,
            detail: detail_text,
        });
        match &data.selected {
            Some(run) => {
                let tiles = run_tiles(run);
                if !tiles.is_empty() {
                    lines.push(HistoryLine::Tiles(tiles.into_iter().take(fit).collect()));
                }
            }
            None => lines.push(HistoryLine::Note {
                text: panel_text("jobs.history.empty").to_owned(),
                tone: Tone::Muted,
            }),
        }
        lines.extend(toolbar(
            key,
            font,
            width,
            String::new(),
            Vec::new(),
            actions(),
        ));
        if !detail.export_note.is_empty() {
            lines.push(HistoryLine::Note {
                text: detail.export_note.clone(),
                tone: Tone::Muted,
            });
        }
        lines.push(HistoryLine::Gap);
        return lines;
    }
    if data.total == 0 {
        lines.push(HistoryLine::Note {
            text: panel_text("jobs.history.empty").to_owned(),
            tone: Tone::Muted,
        });
        lines.extend(toolbar(
            key,
            font,
            width,
            String::new(),
            Vec::new(),
            actions(),
        ));
        lines.push(HistoryLine::Gap);
        return lines;
    }

    let tiles = history_tiles(data);
    if !tiles.is_empty() {
        lines.push(HistoryLine::Tiles(tiles.into_iter().take(fit).collect()));
    }

    let choices: [(&str, &str); 5] = [
        ("seconds", "jobs.history.chart.time"),
        ("queue_seconds", "jobs.history.chart.queue"),
        (cpus_series(data), "jobs.history.chart.cpus"),
        ("memory_peak_bytes", "jobs.history.chart.memory"),
        ("disk_rate", "jobs.history.chart.disk"),
    ];
    if let Some((name, series)) = detail.metric() {
        let mut picks: Vec<Item> = choices
            .iter()
            .filter(|(series, _)| data.series.contains_key(*series))
            .map(|&(series, label)| {
                item(
                    HistoryAction::Measurement(JobKey::of(series)),
                    panel_text(label),
                    series == name.as_str(),
                    Segment,
                )
            })
            .collect();
        let chosen_elsewhere = !choices.iter().any(|(series, _)| *series == name.as_str());
        if data.series.len() > picks.len() {
            picks.push(item(
                HistoryAction::Measurements,
                panel_text("jobs.history.measurements"),
                detail.show_measurements || (chosen_elsewhere && !picks.is_empty()),
                Pill,
            ));
        }
        let navigation = vec![
            sign(
                HistoryAction::Zoom(-1),
                panel_text("jobs.history.zoom_out"),
                "−",
            ),
            sign(
                HistoryAction::Zoom(1),
                panel_text("jobs.history.zoom_in"),
                "+",
            ),
            sign(
                HistoryAction::Pan(-1),
                panel_text("jobs.history.earlier"),
                "←",
            ),
            sign(HistoryAction::Pan(1), panel_text("jobs.history.later"), "→"),
        ];
        lines.extend(toolbar(key, font, width, String::new(), picks, navigation));
        if detail.show_measurements {
            let every = data
                .series
                .keys()
                .map(|metric| {
                    item(
                        HistoryAction::Measurement(JobKey::of(metric)),
                        &metric_name(metric),
                        metric == name,
                        Pill,
                    )
                })
                .collect();
            lines.extend(toolbar(key, font, width, String::new(), every, Vec::new()));
        }
        lines.push(HistoryLine::Heading {
            title: metric_name(name),
            detail: panel_format(
                "jobs.history.chart_detail",
                &[
                    ("count", &series.count.to_string()),
                    ("median", &value(name, series.median)),
                    ("p95", &value(name, series.p95)),
                    ("max", &value(name, series.max)),
                ],
            ),
        });
        let baseline = detail
            .baseline
            .as_ref()
            .filter(|(baseline, _)| baseline == name)
            .map(|(_, point)| point.value);
        let chart = Arc::new(chart(name, series, detail.selected, baseline));
        for band in 0..CHART_BANDS {
            lines.push(HistoryLine::Chart {
                key,
                chart: chart.clone(),
                band,
            });
        }
        if let Some(point) = detail.selected.and_then(|i| series.points.get(i)) {
            let mut lead = format!("{} · {}", when(point.at), value(name, point.value));
            if point.failed {
                lead.push_str(&format!(" · {}", outcome_label("failed")));
            }
            let right = vec![
                sign(
                    HistoryAction::PointStep(-1),
                    panel_text("jobs.history.previous_point"),
                    "‹",
                ),
                sign(
                    HistoryAction::PointStep(1),
                    panel_text("jobs.history.next_point"),
                    "›",
                ),
                item(
                    HistoryAction::Baseline,
                    panel_text("jobs.history.baseline"),
                    false,
                    Pill,
                ),
                item(
                    HistoryAction::OpenPoint,
                    panel_text("jobs.history.open_run"),
                    false,
                    Pill,
                ),
            ];
            lines.extend(toolbar(key, font, width, lead, Vec::new(), right));
            if let Some((baseline_name, baseline)) = &detail.baseline {
                if baseline_name == name {
                    let difference = point.value - baseline.value;
                    let delta = format!(
                        "{}{}",
                        if difference < 0.0 { "−" } else { "+" },
                        value(name, difference.abs())
                    );
                    let percent = if baseline.value > 0.0 {
                        format!(" ({:+.1}%)", difference / baseline.value * 100.0)
                    } else {
                        String::new()
                    };
                    let comparison = panel_format(
                        "jobs.history.comparison",
                        &[
                            ("at", &when(baseline.at)),
                            ("value", &value(name, baseline.value)),
                            ("change", &format!("{delta}{percent}")),
                        ],
                    );
                    lines.extend(toolbar(
                        key,
                        font,
                        width,
                        comparison,
                        Vec::new(),
                        vec![item(
                            HistoryAction::ClearBaseline,
                            panel_text("jobs.history.clear_baseline"),
                            false,
                            Quiet,
                        )],
                    ));
                }
            }
        } else {
            lines.push(HistoryLine::Note {
                text: panel_text("jobs.history.hint").to_owned(),
                tone: Tone::Muted,
            });
        }
        lines.push(HistoryLine::Gap);
    }

    if !data.runs.is_empty() {
        lines.push(HistoryLine::Heading {
            title: panel_text("jobs.history.runs").to_owned(),
            detail: panel_text("jobs.history.runs_detail").to_owned(),
        });
        let columns = Arc::new(run_columns(width));
        lines.push(HistoryLine::Columns(columns.clone()));
        let longest = data
            .runs
            .iter()
            .filter_map(|run| run.metrics.get("seconds").copied())
            .fold(0.0, f64::max);
        for (index, run) in data.runs.iter().enumerate() {
            let seconds = run.metrics.get("seconds").copied();
            let time = seconds.map_or_else(|| "–".to_owned(), |v| value("seconds", v));
            let place = run.place();
            let owner = owner_of(run, chat_title);
            let whom: Vec<String> = [place.clone(), owner.clone()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect();
            let cpus = run
                .metrics
                .get("actual_average_cpus")
                .or_else(|| run.metrics.get("average_cpus"))
                .map_or_else(|| "–".to_owned(), |v| describe_cpus(*v));
            lines.push(HistoryLine::Run {
                key,
                index: index as u8,
                label: format!(
                    "{} · {} · {} · {}",
                    when_of(run),
                    outcome_label(&run.outcome),
                    time,
                    if place.is_empty() { &owner } else { &place }
                ),
                cells: RunCells {
                    when: when_of(run),
                    outcome: outcome_of(&run.outcome),
                    time,
                    share: seconds
                        .filter(|_| longest > 0.0)
                        .map(|v| (v / longest) as f32),
                    cpus,
                    memory: run
                        .metrics
                        .get("memory_peak_bytes")
                        .map_or_else(|| "–".to_owned(), |v| describe_bytes(*v as u64)),
                    place: whom.join(" · "),
                    columns: columns.clone(),
                },
            });
        }
    }
    let mut pages = Vec::new();
    if detail.query.before.is_some() {
        pages.push(item(
            HistoryAction::Newest,
            panel_text("jobs.history.newest"),
            false,
            Pill,
        ));
    }
    if data.older {
        pages.push(item(
            HistoryAction::Older,
            panel_text("jobs.history.older"),
            false,
            Pill,
        ));
    }
    lines.extend(toolbar(key, font, width, String::new(), pages, actions()));
    if !detail.export_note.is_empty() {
        lines.push(HistoryLine::Note {
            text: detail.export_note.clone(),
            tone: Tone::Muted,
        });
    }
    lines.push(HistoryLine::Gap);
    lines
}

fn when_of(run: &crate::test_jobs::history::Run) -> String {
    if run.timed {
        when(run.ended)
    } else {
        "–".to_owned()
    }
}

fn cpus_series(data: &Prepared) -> &'static str {
    if data.series.contains_key("actual_average_cpus") {
        "actual_average_cpus"
    } else {
        "average_cpus"
    }
}

fn tile(label: &str, value: String, caption: String) -> Tile {
    Tile {
        label: label.to_owned(),
        value,
        caption,
        tone: Tone::Plain,
        split: None,
    }
}

fn history_tiles(data: &Prepared) -> Vec<Tile> {
    let passed = data.outcomes.get("passed").copied().unwrap_or(0);
    let failed: u64 = data
        .outcomes
        .iter()
        .filter(|(outcome, _)| crate::test_jobs::history::failed(outcome))
        .map(|(_, count)| count)
        .sum();
    let mut tiles = vec![Tile {
        split: Some((passed, failed, data.total)),
        tone: if failed > 0 {
            Tone::Failed
        } else {
            Tone::Plain
        },
        ..tile(
            panel_text("jobs.history.tile.runs"),
            data.total.to_string(),
            panel_format(
                "jobs.history.tile.runs_caption",
                &[
                    ("passed", &passed.to_string()),
                    ("failed", &failed.to_string()),
                ],
            ),
        )
    }];
    let series = |name: &str| data.series.get(name).filter(|series| series.count > 0);
    if let Some(time) = series("seconds") {
        tiles.push(tile(
            panel_text("jobs.history.tile.typical"),
            value("seconds", time.median),
            panel_format("jobs.history.tile.p95", &[("value", &roughly(time.p95))]),
        ));
    }
    if let Some(cpus) = series(cpus_series(data)) {
        tiles.push(tile(
            panel_text("jobs.history.tile.cpus"),
            describe_cpus(cpus.median),
            series("cpu_seconds").map_or_else(String::new, |cpu| {
                panel_format(
                    "jobs.history.tile.cpu_time",
                    &[("value", &roughly(cpu.median))],
                )
            }),
        ));
    }
    if let Some(memory) = series("memory_peak_bytes") {
        tiles.push(tile(
            panel_text("jobs.history.tile.memory"),
            value("memory_peak_bytes", memory.median),
            panel_format(
                "jobs.history.tile.largest",
                &[("value", &value("memory_peak_bytes", memory.max))],
            ),
        ));
    }
    if let Some(disk) = series("disk_rate") {
        tiles.push(tile(
            panel_text("jobs.history.tile.disk"),
            value("disk_rate", disk.median),
            panel_format(
                "jobs.history.tile.largest",
                &[("value", &value("disk_rate", disk.max))],
            ),
        ));
    }
    if let Some(queue) = series("queue_seconds") {
        tiles.push(tile(
            panel_text("jobs.history.tile.queue"),
            value("queue_seconds", queue.median),
            panel_format(
                "jobs.history.tile.longest",
                &[("value", &roughly(queue.max))],
            ),
        ));
    }
    tiles
}

fn run_tiles(run: &crate::test_jobs::history::Run) -> Vec<Tile> {
    let figure = |name: &str| run.metrics.get(name).copied();
    let mut tiles = Vec::new();
    if let Some(seconds) = figure("seconds") {
        tiles.push(tile(
            panel_text("jobs.history.tile.time"),
            value("seconds", seconds),
            figure("queue_seconds").map_or_else(String::new, |queue| {
                panel_format("jobs.history.tile.queued", &[("value", &roughly(queue))])
            }),
        ));
    }
    if let Some(cpus) = figure("actual_average_cpus").or_else(|| figure("average_cpus")) {
        tiles.push(tile(
            panel_text("jobs.history.tile.cpus"),
            describe_cpus(cpus),
            figure("cpu_seconds").map_or_else(String::new, |cpu| {
                panel_format("jobs.history.tile.cpu_time", &[("value", &roughly(cpu))])
            }),
        ));
    }
    if let Some(memory) = figure("memory_peak_bytes") {
        tiles.push(tile(
            panel_text("jobs.history.tile.memory"),
            value("memory_peak_bytes", memory),
            String::new(),
        ));
    }
    if let Some(read) = figure("read_bytes") {
        tiles.push(tile(
            panel_text("jobs.history.tile.read"),
            value("read_bytes", read),
            figure("written_bytes").map_or_else(String::new, |written| {
                panel_format(
                    "jobs.history.tile.written",
                    &[("value", &value("written_bytes", written))],
                )
            }),
        ));
    }
    if let Some(executed) = figure("executed_checks") {
        let failed = figure("checks_failed").unwrap_or(0.0);
        tiles.push(Tile {
            tone: if failed > 0.0 {
                Tone::Failed
            } else {
                Tone::Plain
            },
            ..tile(
                panel_text("jobs.history.tile.checks"),
                panel_format(
                    "jobs.history.tile.checks_value",
                    &[
                        (
                            "passed",
                            &format!("{:.0}", figure("checks_passed").unwrap_or(0.0)),
                        ),
                        ("executed", &format!("{executed:.0}")),
                    ],
                ),
                panel_format(
                    "jobs.history.tile.checks_caption",
                    &[("failed", &format!("{failed:.0}"))],
                ),
            )
        });
    }
    tiles
}

/// Columns from fixed widths, the flexible one taking what is left; the
/// columns listed last give way first where the line is too narrow.
fn columns(width: i32, specs: &[(Field, &'static str, i32, bool)], flexible: usize) -> Vec<Column> {
    let inset = content_inset();
    let room = (width - 2 * inset).max(1);
    let floor = metric(120);
    let mut kept: Vec<usize> = (0..specs.len()).collect();
    let fixed = |kept: &[usize]| {
        kept.iter()
            .filter(|index| **index != flexible)
            .map(|index| metric(specs[*index].2))
            .sum::<i32>()
    };
    while fixed(&kept) + floor > room && kept.len() > 2 {
        let drop = kept
            .iter()
            .rposition(|index| *index != flexible && *index != 0)
            .unwrap_or(kept.len() - 1);
        kept.remove(drop);
    }
    let spare = (room - fixed(&kept)).max(1);
    let mut left = inset;
    kept.into_iter()
        .map(|index| {
            let (field, title, width, numeric) = specs[index];
            let span = if index == flexible {
                spare
            } else {
                metric(width)
            };
            let column = Column {
                field,
                title: panel_text(title).to_owned(),
                left,
                right: left + span,
                numeric,
            };
            left += span;
            column
        })
        .collect()
}

fn run_columns(width: i32) -> Vec<Column> {
    columns(
        width,
        &[
            (Field::When, "jobs.history.column.when", 128, false),
            (Field::Result, "jobs.history.column.result", 96, false),
            (Field::Time, "jobs.history.column.time", 176, true),
            (Field::Where, "jobs.history.column.where", 0, false),
            (Field::Memory, "jobs.history.column.memory", 104, true),
            (Field::Cpus, "jobs.history.column.cpus", 64, true),
        ],
        3,
    )
}

fn outcome_of(outcome: &str) -> Outcome {
    Outcome {
        words: outcome_label(outcome),
        tone: match outcome {
            "passed" => Tone::Plain,
            outcome if crate::test_jobs::history::failed(outcome) => Tone::Failed,
            _ => Tone::Muted,
        },
    }
}

fn axis_unit(name: &str, high: f64) -> (f64, &'static str) {
    let bytes = name.ends_with("bytes") || name == "peak";
    if bytes || name.ends_with("rate") && !name.ends_with("iops") {
        let units = ["B", "KiB", "MiB", "GiB", "TiB"];
        let mut size = 1.0;
        let mut index = 0;
        while high / size >= 1024.0 && index + 1 < units.len() {
            size *= 1024.0;
            index += 1;
        }
        return (size, units[index]);
    }
    if name.ends_with("seconds") {
        return if high >= 7200.0 {
            (3600.0, "h")
        } else if high >= 120.0 {
            (60.0, "min")
        } else if high >= 1.0 || high <= 0.0 {
            (1.0, "s")
        } else {
            (0.001, "ms")
        };
    }
    (1.0, "")
}

/// A step of 1, 2, 2.5 or 5 times a power of ten near `raw`.
fn nice(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        return 1.0;
    }
    let power = 10f64.powf(raw.log10().floor());
    let fraction = raw / power;
    power
        * if fraction <= 1.0 {
            1.0
        } else if fraction <= 2.0 {
            2.0
        } else if fraction <= 2.5 {
            2.5
        } else if fraction <= 5.0 {
            5.0
        } else {
            10.0
        }
}

/// The values the vertical axis spans and labels: from zero where the
/// values vary a lot, and closely round them where they vary little, so a
/// change of a few percent still shows.
fn value_axis(name: &str, low: f64, high: f64) -> (f64, f64, Vec<(f64, String)>) {
    let (unit, suffix) = axis_unit(name, high);
    let (a, b) = (low / unit, high / unit);
    let start = if a < 0.6 * b || b <= 0.0 { 0.0 } else { a };
    let step = nice(((b - start).max(b.abs() * 0.04)).max(1e-9) / 4.0);
    let bottom = (start / step).floor() * step;
    let mut top = (b / step).ceil() * step;
    if top <= bottom {
        top = bottom + step;
    }
    let places = (0..4)
        .find(|places| {
            let scaled = step * 10f64.powi(*places);
            (scaled - scaled.round()).abs() < 1e-6
        })
        .unwrap_or(4) as usize;
    let rate = name.ends_with("rate") && !suffix.is_empty() && !name.ends_with("seconds");
    let mut ticks = Vec::new();
    let mut tick = bottom;
    while tick <= top + step * 0.001 && ticks.len() < 12 {
        let label = format!("{tick:.places$}");
        let label = match (suffix.is_empty(), rate) {
            (true, _) => label,
            (false, false) => format!("{label} {suffix}"),
            (false, true) => format!("{label} {suffix}/s"),
        };
        ticks.push((tick * unit, label));
        tick += step;
    }
    (bottom * unit, top * unit, ticks)
}

/// Where the time labels stand, from 0 to 1 across the plot, and what they
/// say: the clock within a day, and the date across days.
fn time_axis(first: u64, last: u64) -> Vec<(f32, String)> {
    let span = last.saturating_sub(first);
    if span == 0 {
        return vec![(0.5, when(first))];
    }
    let within_day = span <= 36 * 3_600_000;
    let count = 5_u64;
    (0..count)
        .map(|index| {
            let at = first + span * index / (count - 1);
            (
                index as f32 / (count - 1) as f32,
                if within_day { clock(at) } else { day(at) },
            )
        })
        .collect()
}

pub(super) fn chart(
    name: &str,
    series: &Arc<Series>,
    selected: Option<usize>,
    baseline: Option<f64>,
) -> Chart {
    let low = series.min.min(baseline.unwrap_or(series.min));
    let high = series.max.max(baseline.unwrap_or(series.max));
    let (low, high, values) = value_axis(name, low, high);
    let first = series.points.first().map_or(0, |p| p.at);
    let last = series.points.last().map_or(first, |p| p.at);
    Chart {
        name: name.to_owned(),
        series: series.clone(),
        selected,
        low,
        high,
        values,
        times: time_axis(first, last),
        median: (series.count >= 3).then_some(series.median),
        baseline,
        labels: Arc::new(
            series
                .points
                .iter()
                .map(|point| {
                    format!(
                        "{} · {} · {}",
                        metric_name(name),
                        when(point.at),
                        value(name, point.value)
                    )
                })
                .collect(),
        ),
    }
}

struct Plot {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
}

impl Plot {
    fn of(chart: &Area) -> Self {
        let left = chart.x + content_inset() + metric(72).min(chart.width / 3);
        let right = (chart.x + chart.width - content_inset() - metric(16)).max(left);
        let top = chart.y + metric(14);
        let bottom = (chart.y + chart.height - metric(30)).max(top + 1);
        Self {
            left,
            right,
            top,
            bottom,
        }
    }
    fn x(&self, chart: &Chart, at: u64) -> f32 {
        let first = chart.series.points.first().map_or(0, |p| p.at);
        let last = chart.series.points.last().map_or(first, |p| p.at);
        let share = if last > first {
            at.saturating_sub(first) as f64 / (last - first) as f64
        } else {
            0.5
        };
        self.left as f32 + (share * f64::from(self.right - self.left)) as f32
    }
    fn y(&self, chart: &Chart, value: f64) -> f32 {
        let share = if chart.high > chart.low {
            (value - chart.low) / (chart.high - chart.low)
        } else {
            0.5
        };
        self.bottom as f32 - (share.clamp(0.0, 1.0) * f64::from(self.bottom - self.top)) as f32
    }
}

fn chart_area(area: &Area, band: u8) -> Area {
    Area {
        x: area.x,
        y: area.y - i32::from(band) * area.height,
        width: area.width,
        height: i32::from(CHART_BANDS) * area.height,
    }
}

fn control_area(area: &Area, control: &Control) -> Area {
    let height = control_height().min(area.height);
    Area {
        x: area.x + control.x,
        y: area.y + (area.height - height) / 2,
        width: control.width,
        height,
    }
}

pub fn buttons(
    line: &HistoryLine,
    area: &Area,
    list: &Area,
) -> Vec<(TestJobsAction, Area, String)> {
    let press = |control: &Control| {
        (
            TestJobsAction::History(control.key, control.action),
            control_area(area, control),
            control.label.clone(),
        )
    };
    match line {
        HistoryLine::Toolbar { controls, .. } => controls.iter().map(press).collect(),
        HistoryLine::Title { back, .. } => vec![press(back)],
        HistoryLine::Run {
            key, index, label, ..
        } => vec![(
            TestJobsAction::History(*key, HistoryAction::Run(*index)),
            *area,
            label.clone(),
        )],
        HistoryLine::Chart { key, chart, band } => {
            let whole = chart_area(area, *band);
            let plot = Plot::of(&whole);
            let reach = metric(6);
            let top = whole.y.max(list.y);
            let bottom = (whole.y + whole.height).min(list.y + list.height);
            let mut buttons = Vec::new();
            for (index, point) in chart.series.points.iter().enumerate() {
                let x = plot.x(chart, point.at).round() as i32;
                let y = plot.y(chart, point.value).round() as i32;
                if y < area.y || y >= area.y + area.height {
                    continue;
                }
                let left = (x - reach).max(list.x);
                let upper = (y - reach).max(top);
                let width = (x + reach).min(list.x + list.width) - left;
                let height = (y + reach).min(bottom) - upper;
                if width > 0 && height > 0 {
                    buttons.push((
                        TestJobsAction::History(*key, HistoryAction::Point(index as u16)),
                        Area {
                            x: left,
                            y: upper,
                            width,
                            height,
                        },
                        chart.labels[index].clone(),
                    ));
                }
            }
            buttons
        }
        HistoryLine::Heading { .. }
        | HistoryLine::Note { .. }
        | HistoryLine::Tiles(_)
        | HistoryLine::Columns(_)
        | HistoryLine::Gap => Vec::new(),
    }
}

fn tone_color(tone: Tone) -> Color {
    match tone {
        Tone::Plain => text_color(),
        Tone::Muted => muted_color(),
        Tone::Failed => failed_color(),
    }
}

fn line_color() -> Color {
    mix_color(surface_color(), muted_color(), 0.35)
}

pub fn render(canvas: &mut Canvas<'_>, font: &Font, area: &Area, line: &HistoryLine) {
    let size = small_text_size();
    let inset = content_inset();
    let room = (area.width - 2 * inset).max(1);
    match line {
        HistoryLine::Toolbar { lead, controls } => {
            if !lead.is_empty() {
                let first = controls
                    .first()
                    .map_or(area.width - inset, |control| control.x - metric(12));
                draw_text(
                    canvas,
                    font,
                    area.x + inset,
                    baseline(area),
                    &fit_text_prefix(font, lead, (first - inset).max(1), size),
                    size,
                    text_color(),
                );
            }
            render_controls(canvas, font, area, controls);
        }
        HistoryLine::Title {
            back,
            outcome,
            title,
            detail,
        } => {
            render_controls(canvas, font, area, std::slice::from_ref(back));
            let mut x = area.x + back.x + back.width + metric(10);
            let middle = area.y + area.height / 2;
            let text = test_jobs_text_size();
            if let Some(outcome) = outcome {
                dot(
                    canvas,
                    x + metric(4),
                    middle,
                    metric(4) as f32,
                    outcome_dot(outcome.tone),
                );
                x += metric(14);
                draw_text(
                    canvas,
                    font,
                    x,
                    baseline(area),
                    &outcome.words,
                    text,
                    tone_color(outcome.tone),
                );
                x += text_width(font, &outcome.words, text).ceil() as i32 + metric(10);
            }
            let right = area.x + area.width - inset;
            let detail_width = if detail.is_empty() {
                0
            } else {
                (text_width(font, detail, size).ceil() as i32).min((right - x) / 2)
            };
            draw_text(
                canvas,
                font,
                x,
                baseline(area),
                &fit_text_prefix(
                    font,
                    title,
                    (right - x - detail_width - metric(12)).max(1),
                    text,
                ),
                text,
                text_color(),
            );
            if detail_width > 0 {
                draw_text_right_aligned(
                    canvas,
                    font,
                    right,
                    baseline(area),
                    &fit_text_prefix(font, detail, detail_width, size),
                    size,
                    muted_color(),
                );
            }
        }
        HistoryLine::Heading { title, detail } => {
            let text = test_jobs_text_size();
            let at = area.y + area.height - metric(9);
            draw_text(
                canvas,
                font,
                area.x + inset,
                at,
                &fit_text_prefix(font, title, room, text),
                text,
                text_color(),
            );
            let used = text_width(font, title, text).ceil() as i32 + metric(12);
            if used < room && !detail.is_empty() {
                draw_text(
                    canvas,
                    font,
                    area.x + inset + used,
                    at,
                    &fit_text_prefix(font, detail, room - used, size),
                    size,
                    muted_color(),
                );
            }
        }
        HistoryLine::Note { text, tone } => draw_text(
            canvas,
            font,
            area.x + inset,
            baseline(area),
            &fit_text_prefix(font, text, room, size),
            size,
            tone_color(*tone),
        ),
        HistoryLine::Tiles(tiles) => render_tiles(canvas, font, area, tiles),
        HistoryLine::Chart { chart, band, .. } => {
            canvas.clipped(*area, |canvas| {
                render_chart(canvas, font, &chart_area(area, *band), area, chart);
            });
        }
        HistoryLine::Columns(columns) => {
            let at = area.y + area.height - metric(8);
            for column in columns.iter() {
                let title = fit_text_prefix(
                    font,
                    &column.title,
                    (column.right - column.left - metric(8)).max(1),
                    size,
                );
                if column.numeric {
                    draw_text_right_aligned(
                        canvas,
                        font,
                        area.x + column.right - metric(8),
                        at,
                        &title,
                        size,
                        muted_color(),
                    );
                } else {
                    draw_text(
                        canvas,
                        font,
                        area.x + column.left,
                        at,
                        &title,
                        size,
                        muted_color(),
                    );
                }
            }
            fill_rect(
                canvas,
                area.x + inset,
                area.y + area.height - 1,
                room,
                1,
                track_color(),
            );
        }
        HistoryLine::Run { cells, .. } => {
            let drawn: Vec<_> = cells
                .columns
                .iter()
                .map(|column| {
                    let cell = match column.field {
                        Field::When => Cell::Text(&cells.when),
                        Field::Result => Cell::Outcome(&cells.outcome),
                        Field::Time => Cell::Bar(&cells.time, cells.share, cells.outcome.tone),
                        Field::Cpus => Cell::Number(&cells.cpus),
                        Field::Memory => Cell::Number(&cells.memory),
                        Field::Where => Cell::Quiet(&cells.place),
                    };
                    (column, cell)
                })
                .collect();
            render_row(canvas, font, area, &drawn);
        }
        HistoryLine::Gap => {}
    }
}

fn outcome_dot(tone: Tone) -> Color {
    match tone {
        Tone::Plain => running_color(),
        Tone::Muted => muted_color(),
        Tone::Failed => failed_color(),
    }
}

fn render_controls(canvas: &mut Canvas<'_>, font: &Font, area: &Area, controls: &[Control]) {
    let size = small_text_size();
    let segment_corner = themed_radius(|shape| shape.test_jobs.tab);
    let mut index = 0;
    while index < controls.len() {
        if controls[index].style != ControlStyle::Segment {
            index += 1;
            continue;
        }
        let start = index;
        while index + 1 < controls.len()
            && controls[index + 1].style == ControlStyle::Segment
            && controls[index + 1].x == controls[index].x + controls[index].width
        {
            index += 1;
        }
        let first = control_area(area, &controls[start]);
        let last = control_area(area, &controls[index]);
        rounded_rect(
            canvas,
            first.x,
            first.y,
            last.x + last.width - first.x,
            first.height,
            metric(segment_corner),
            raised_color(),
        );
        index += 1;
    }
    for control in controls {
        let rect = control_area(area, control);
        let middle_x = rect.x + rect.width / 2;
        let text = fit_text_prefix(font, &control.shown, (rect.width - metric(6)).max(1), size);
        let label_color = match control.style {
            ControlStyle::Segment | ControlStyle::Pill if control.selected => {
                skins::on(canvas).tab(
                    if control.style == ControlStyle::Segment {
                        Area {
                            x: rect.x + metric(2),
                            y: rect.y + metric(2),
                            width: (rect.width - metric(4)).max(1),
                            height: (rect.height - metric(4)).max(1),
                        }
                    } else {
                        rect
                    },
                    &looks::test_jobs::tab(),
                    State::REST.selected(true),
                );
                themed(|palette| palette.test_jobs.active_tab_label)
            }
            ControlStyle::Segment => text_color(),
            ControlStyle::Pill => {
                rounded_rect(
                    canvas,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    rect.height / 2,
                    raised_color(),
                );
                text_color()
            }
            ControlStyle::Quiet => link_color(),
        };
        let quiet_sign = control.style == ControlStyle::Quiet && control.shown != control.label;
        let shown_size = if quiet_sign {
            test_jobs_text_size()
        } else {
            size
        };
        draw_centered_text(
            canvas,
            font,
            middle_x,
            rect.y + rect.height / 2 + metric(4),
            &text,
            shown_size,
            label_color,
        );
    }
}

fn render_tiles(canvas: &mut Canvas<'_>, font: &Font, area: &Area, tiles: &[Tile]) {
    let inset = content_inset();
    let gap = metric(8);
    let count = tiles.len().max(1) as i32;
    let room = (area.width - 2 * inset).max(1);
    let width = ((room - gap * (count - 1)) / count).max(1);
    let height = area.height - metric(12);
    let pad = metric(12);
    for (index, tile) in tiles.iter().enumerate() {
        let rect = Area {
            x: area.x + inset + index as i32 * (width + gap),
            y: area.y + metric(4),
            width,
            height,
        };
        skins::on(canvas).card(rect, &looks::test_jobs::stat(), State::REST);
        let inner = (width - 2 * pad).max(1);
        let small = small_text_size();
        let figure = themed_text(|typography| typography.test_jobs.section);
        draw_text(
            canvas,
            font,
            rect.x + pad,
            rect.y + metric(18),
            &fit_text_prefix(font, &tile.label, inner, small),
            small,
            muted_color(),
        );
        draw_text(
            canvas,
            font,
            rect.x + pad,
            rect.y + metric(41),
            &fit_text_prefix(font, &tile.value, inner, figure),
            figure,
            if tile.tone == Tone::Failed && tile.split.is_none() {
                failed_color()
            } else {
                text_color()
            },
        );
        if let Some((passed, failed, total)) = tile.split {
            let bar = Area {
                x: rect.x + pad,
                y: rect.y + metric(47),
                width: inner,
                height: metric(3),
            };
            let total = total.max(1) as f64;
            let passed_width = (f64::from(inner) * passed as f64 / total).round() as i32;
            let failed_width = (f64::from(inner) * failed as f64 / total).round() as i32;
            rounded_rect(
                canvas,
                bar.x,
                bar.y,
                bar.width,
                bar.height,
                bar.height / 2,
                track_color(),
            );
            if passed_width > 0 {
                rounded_rect(
                    canvas,
                    bar.x,
                    bar.y,
                    passed_width.max(bar.height),
                    bar.height,
                    bar.height / 2,
                    running_color(),
                );
            }
            if failed_width > 0 {
                rounded_rect(
                    canvas,
                    bar.x + passed_width,
                    bar.y,
                    failed_width.max(bar.height),
                    bar.height,
                    bar.height / 2,
                    failed_color(),
                );
            }
        }
        draw_text(
            canvas,
            font,
            rect.x + pad,
            rect.y + rect.height - metric(7),
            &fit_text_prefix(font, &tile.caption, inner, small),
            small,
            if tile.split.is_some() && tile.tone == Tone::Failed {
                failed_color()
            } else {
                muted_color()
            },
        );
    }
}

enum Cell<'a> {
    Text(&'a str),
    Quiet(&'a str),
    Number(&'a str),
    Outcome(&'a Outcome),
    Bar(&'a str, Option<f32>, Tone),
}

fn render_row(canvas: &mut Canvas<'_>, font: &Font, area: &Area, cells: &[(&Column, Cell<'_>)]) {
    let size = small_text_size();
    let text = test_jobs_text_size();
    let at = baseline(area);
    let middle = area.y + area.height / 2;
    let pad = metric(8);
    let end = area.x + area.width - content_inset();
    for (column, cell) in cells {
        let left = area.x + column.left;
        let right = (area.x + column.right).min(end - metric(16));
        let room = (right - left - pad).max(1);
        match cell {
            Cell::Text(words) => draw_text(
                canvas,
                font,
                left,
                at,
                &fit_text_prefix(font, words, room, size),
                size,
                text_color(),
            ),
            Cell::Quiet(words) => draw_text(
                canvas,
                font,
                left,
                at,
                &fit_text_prefix(font, words, room, size),
                size,
                muted_color(),
            ),
            Cell::Number(words) => draw_text_right_aligned(
                canvas,
                font,
                right - pad,
                at,
                &fit_text_prefix(font, words, room, size),
                size,
                text_color(),
            ),
            Cell::Outcome(outcome) => {
                dot(
                    canvas,
                    left + metric(4),
                    middle,
                    metric(4) as f32,
                    outcome_dot(outcome.tone),
                );
                draw_text(
                    canvas,
                    font,
                    left + metric(14),
                    at,
                    &fit_text_prefix(font, &outcome.words, (room - metric(14)).max(1), size),
                    size,
                    tone_color(outcome.tone),
                );
            }
            Cell::Bar(words, share, tone) => {
                let figure = metric(84).min(room);
                draw_text_right_aligned(
                    canvas,
                    font,
                    right - pad,
                    at,
                    &fit_text_prefix(font, words, figure, text),
                    size,
                    text_color(),
                );
                let bar = right - pad - figure - left - metric(6);
                if let (Some(share), true) = (share, bar > metric(12)) {
                    meter(
                        canvas,
                        left,
                        middle - metric(2),
                        bar,
                        metric(4),
                        *share,
                        if *tone == Tone::Failed {
                            failed_color()
                        } else {
                            themed(|palette| palette.test_jobs.meter)
                        },
                    );
                }
            }
        }
    }
    draw_text_right_aligned(canvas, font, end, at, "›", text, muted_color());
    fill_rect(
        canvas,
        area.x + content_inset(),
        area.y + area.height - 1,
        (area.width - 2 * content_inset()).max(1),
        1,
        mix_color(surface_color(), track_color(), 0.6),
    );
}

fn segment_distance(x: f32, y: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        (((x - a.0) * dx + (y - a.1) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (x - (a.0 + t * dx)).hypot(y - (a.1 + t * dy))
}

fn dashes(canvas: &mut Canvas<'_>, plot: &Plot, y: f32, band: &Area, color: Color) {
    let left = plot.left as f32;
    let dash = metric(5) as f32;
    blend_shape(
        canvas,
        Area {
            x: plot.left,
            y: y.floor() as i32 - 1,
            width: plot.right - plot.left,
            height: 3,
        },
        band.y,
        band.y + band.height,
        color,
        &[left, y, dash],
        |px, py| {
            if ((px - left) / dash) as i32 % 2 == 1 {
                1.0
            } else {
                (py - y).abs() - 0.5
            }
        },
    );
}

fn render_chart(canvas: &mut Canvas<'_>, font: &Font, whole: &Area, band: &Area, chart: &Chart) {
    let plot = Plot::of(whole);
    let size = small_text_size();
    let points: Vec<(f32, f32)> = chart
        .series
        .points
        .iter()
        .map(|point| (plot.x(chart, point.at), plot.y(chart, point.value)))
        .collect();
    let clip = (band.y, band.y + band.height);
    let shape: Vec<f32> = points
        .iter()
        .flat_map(|(x, y)| [*x, *y])
        .chain([plot.bottom as f32])
        .collect();

    if points.len() > 1 {
        let bottom = plot.bottom as f32;
        let fill = mix_color(surface_color(), link_color(), 0.16);
        blend_shape(
            canvas,
            Area {
                x: plot.left,
                y: plot.top,
                width: plot.right - plot.left,
                height: plot.bottom - plot.top,
            },
            clip.0,
            clip.1,
            fill,
            &shape,
            |x, y| {
                let (first, last) = (points[0], points[points.len() - 1]);
                if x < first.0 || x > last.0 {
                    return 1.0;
                }
                let index = points
                    .partition_point(|p| p.0 < x)
                    .clamp(1, points.len() - 1);
                let (a, b) = (points[index - 1], points[index]);
                let t = if b.0 > a.0 {
                    (x - a.0) / (b.0 - a.0)
                } else {
                    1.0
                };
                let level = a.1 + (b.1 - a.1) * t;
                (level - y).max(y - bottom)
            },
        );
    }

    for (value, label) in &chart.values {
        let y = plot.y(chart, *value).round() as i32;
        fill_rect(
            canvas,
            plot.left,
            y,
            plot.right - plot.left,
            1,
            if y >= plot.bottom {
                line_color()
            } else {
                track_color()
            },
        );
        draw_text_right_aligned(
            canvas,
            font,
            plot.left - metric(10),
            y + metric(4),
            &fit_text_prefix(
                font,
                label,
                (plot.left - whole.x - content_inset() - metric(10)).max(1),
                size,
            ),
            size,
            muted_color(),
        );
    }

    if let Some(median) = chart.median {
        let y = plot.y(chart, median);
        dashes(canvas, &plot, y, band, muted_color());
    }
    if let Some(baseline) = chart.baseline {
        let y = plot.y(chart, baseline);
        dashes(canvas, &plot, y, band, overrun_color());
        draw_text(
            canvas,
            font,
            plot.left + metric(6),
            y.round() as i32 - metric(4),
            panel_text("jobs.history.baseline_line"),
            size,
            overrun_color(),
        );
    }

    // The guide down to the chosen point, behind the line.
    let selected = chart.selected.and_then(|index| {
        points
            .get(index)
            .copied()
            .zip(chart.series.points.get(index))
    });
    if let Some(((x, _), _)) = selected {
        fill_rect(
            canvas,
            x.round() as i32,
            plot.top,
            1,
            plot.bottom - plot.top,
            mix_color(surface_color(), text_color(), 0.35),
        );
    }

    let half = metric(2) as f32 * 0.75;
    if points.len() > 1 {
        let reach = half + 2.0;
        blend_shape(
            canvas,
            Area {
                x: plot.left - 2,
                y: plot.top - 2,
                width: plot.right - plot.left + 4,
                height: plot.bottom - plot.top + 4,
            },
            clip.0,
            clip.1,
            link_color(),
            &shape,
            |x, y| {
                let start = points
                    .partition_point(|p| p.0 < x - reach)
                    .saturating_sub(1);
                let mut nearest = f32::MAX;
                for index in start..points.len() - 1 {
                    if points[index].0 > x + reach {
                        break;
                    }
                    nearest = nearest.min(segment_distance(x, y, points[index], points[index + 1]));
                }
                nearest - half
            },
        );
    }

    // Points: each one where there are few, and the failed ones always.
    let few = points.len() <= 48;
    let radius = metric(3) as f32;
    for ((x, y), point) in points.iter().zip(&chart.series.points) {
        let (cx, cy) = (x.round() as i32, y.round() as i32);
        if cy + metric(8) < band.y || cy - metric(8) > band.y + band.height {
            continue;
        }
        if point.failed {
            dot(canvas, cx, cy, radius + 2.0, surface_color());
            dot(canvas, cx, cy, radius + 0.5, failed_color());
        } else if few {
            dot(canvas, cx, cy, radius + 1.5, surface_color());
            dot(canvas, cx, cy, radius, link_color());
        }
    }
    if let Some(((x, y), point)) = selected {
        let (cx, cy) = (x.round() as i32, y.round() as i32);
        dot(canvas, cx, cy, radius + 4.0, text_color());
        dot(canvas, cx, cy, radius + 2.0, surface_color());
        dot(
            canvas,
            cx,
            cy,
            radius + 0.5,
            if point.failed {
                failed_color()
            } else {
                link_color()
            },
        );
    }

    // The median's name, on a patch of the card so the line passes under it.
    if let Some(median) = chart.median {
        let words = panel_text("jobs.history.median_line");
        let width = text_width(font, words, size).ceil() as i32 + metric(10);
        let height = metric(16);
        let y = plot.y(chart, median).round() as i32;
        let right = plot.right;
        rounded_rect(
            canvas,
            right - width,
            y - height / 2,
            width,
            height,
            height / 2,
            raised_color(),
        );
        draw_centered_text(
            canvas,
            font,
            right - width / 2,
            y + metric(4),
            words,
            size,
            muted_color(),
        );
    }

    let foot = plot.bottom + metric(19);
    let span = plot.right - plot.left;
    let count = chart.times.len();
    for (index, (share, label)) in chart.times.iter().enumerate() {
        let x = plot.left + (share * span as f32).round() as i32;
        let fitted = fit_text_prefix(font, label, metric(120), size);
        if count > 1 && index == 0 && *share <= 0.0 {
            draw_text(canvas, font, x, foot, &fitted, size, muted_color());
        } else if count > 1 && index == count - 1 && *share >= 1.0 {
            draw_text_right_aligned(canvas, font, x, foot, &fitted, size, muted_color());
        } else {
            draw_centered_text(canvas, font, x, foot, &fitted, size, muted_color());
        }
    }
}

pub type Details = BTreeMap<JobKey, Detail>;

pub fn metric_name(name: &str) -> String {
    let key = match name {
        "seconds" => "jobs.metric.seconds",
        "queue_seconds" => "jobs.metric.queue",
        "check_seconds" => "jobs.metric.check_total",
        "cpu_seconds" => "jobs.metric.cpu",
        "cpus" => "jobs.metric.cpus",
        "average_cpus" => "jobs.metric.average_cpus",
        "cpu_wait_seconds" => "jobs.metric.cpu_wait",
        "memory_bytes" => "jobs.metric.memory",
        "memory_avg_bytes" => "jobs.metric.memory_avg",
        "memory_peak_bytes" => "jobs.metric.peak",
        "disk_peak_bytes" => "jobs.metric.disk_peak",
        "read_bytes" => "jobs.metric.read",
        "written_bytes" => "jobs.metric.written",
        "disk_bytes" => "jobs.metric.disk",
        "disk_rate" => "jobs.metric.disk_rate",
        "executed_checks" => "jobs.metric.checks",
        "actual_average_cpus" => "jobs.metric.actual_average_cpus",
        "cpu_wait_cpus" => "jobs.metric.cpu_wait_cpus",
        "elapsed_seconds" => "jobs.metric.elapsed_seconds",
        "read_rate" => "jobs.metric.read_rate",
        "write_rate" => "jobs.metric.write_rate",
        "start_disk_rate" => "jobs.metric.start_disk_rate",
        "read_operations" => "jobs.metric.read_operations",
        "write_operations" => "jobs.metric.write_operations",
        "flush_operations" => "jobs.metric.flush_operations",
        "read_iops" => "jobs.metric.read_iops",
        "write_iops" => "jobs.metric.write_iops",
        "io_some_ms" => "jobs.metric.io_some_ms",
        "io_full_ms" => "jobs.metric.io_full_ms",
        "dirty_bytes" => "jobs.metric.dirty_bytes",
        "checks_passed" => "jobs.metric.checks_passed",
        "checks_failed" => "jobs.metric.checks_failed",
        "checks_skipped" => "jobs.metric.checks_skipped",
        "checks_other" => "jobs.metric.checks_other",
        "exit_status" => "jobs.metric.exit_status",
        "signal_number" => "jobs.metric.signal_number",
        "outcome_passed" => "jobs.metric.outcome_passed",
        "outcome_failed" => "jobs.metric.outcome_failed",
        "outcome_stopped" => "jobs.metric.outcome_stopped",
        _ => return name.replace('_', " "),
    };
    panel_text(key).to_owned()
}

fn roughly(seconds: f64) -> String {
    if seconds < 10.0 {
        value("seconds", seconds)
    } else {
        describe_roughly(seconds)
    }
}

pub fn value(name: &str, n: f64) -> String {
    if name.ends_with("bytes") || name == "peak" {
        return describe_bytes(n.max(0.0) as u64);
    }
    if name.ends_with("iops") {
        return format!("{n:.0}/s");
    }
    if name.ends_with("rate") {
        return describe_rate(n);
    }
    if name.ends_with("seconds") {
        if n > 0.0 && n < 0.001 {
            return format!("{:.0} µs", n * 1e6);
        }
        if n > 0.0 && n < 1.0 {
            return format!("{:.0} ms", n * 1e3);
        }
        return describe_seconds(n);
    }
    if name.ends_with("_ms") {
        return format!("{n:.0} ms");
    }
    if name.ends_with("cpus") {
        return describe_cpus(n);
    }
    if n.fract() == 0.0 {
        return format!("{n:.0}");
    }
    format!("{n:.2}")
}

fn civil(at: u64) -> Option<seeddesk_locale::Civil> {
    let time = crate::local_civil_time(at)?;
    Some(seeddesk_locale::Civil {
        year: time.year,
        month: time.month,
        day: time.day,
        hour: time.hour,
        minute: time.minute,
        second: (at / 1000 % 60) as u8,
    })
}

/// The day and the clock: "18 Oct 21:51".
fn when(at: u64) -> String {
    civil(at).map_or_else(
        || at.to_string(),
        |civil| {
            let preferences = seeddesk_locale::presentation::preferences();
            format!(
                "{} {}",
                preferences.named_date(civil, seeddesk_locale::formatting::DateStyle::DayMonth),
                preferences.display_time(civil, false)
            )
        },
    )
}

fn day(at: u64) -> String {
    civil(at).map_or_else(String::new, |civil| {
        seeddesk_locale::presentation::preferences()
            .named_date(civil, seeddesk_locale::formatting::DateStyle::DayMonth)
    })
}

fn clock(at: u64) -> String {
    civil(at).map_or_else(String::new, |civil| {
        seeddesk_locale::presentation::preferences().display_time(civil, false)
    })
}

fn outcome_label(outcome: &str) -> String {
    match outcome {
        "passed" => panel_text("jobs.outcome.passed").to_owned(),
        "failed" => panel_text("jobs.outcome.failed").to_owned(),
        "stopped" => panel_text("jobs.outcome.stopped").to_owned(),
        "host-unavailable" => panel_text("jobs.outcome.host-unavailable").to_owned(),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod tests;

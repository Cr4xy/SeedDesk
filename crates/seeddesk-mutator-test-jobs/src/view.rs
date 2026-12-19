//! Read-only Test Jobs panel (delegates Running/Queue to `fleet.rs`, Files/Definitions to
//! `catalog.rs`).
//! Lines rebuild from the latest snapshot on layout and carry its owner link, so clicks on lines
//! that changed hands since draw are no-ops.

use crate::gate_runners::LOCAL_VENUE;
use crate::panels_localization::{format as panel_format, text as panel_text};
use crate::test_jobs::catalog::Catalog;
use crate::test_jobs::{Measurement, MeasurementsGap, Snapshot};
use crate::*;
use crate::{themed, themed_metric, themed_radius, themed_text};
use seeddesk_ui::appearance::metric;

mod catalog;
mod fleet;
mod history;
pub use catalog::{definition_line, DefinitionLine, FileLine, FileOrder, JobChip};
pub use fleet::{FleetRunLine, OwnerTitleLine, TileSpec};
pub use history::{
    Detail as TestJobDetail, ExportRead as TestJobsExportRead, HistoryAction,
    HistoryRead as TestJobsHistoryRead,
};

#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
mod tests;
/// Test fixtures: panel with Priority chat, Merge Manager, `TEST_JOBS_FIXTURE_CHAT`, Flake hunt,
/// and catalog; `test_jobs_with_chat_runs` adds runs.
#[cfg(any(test, feature = "test-support"))]
pub use fixtures::{
    window_fixture as test_jobs_fixture, with_chat_runs as test_jobs_with_chat_runs,
    CHAT_IDENTITY as TEST_JOBS_FIXTURE_CHAT,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TestJobsTab {
    #[default]
    Running,
    Queue,
    Jobs,
    Files,
    Definitions,
    /// What the fleet scheduler published, record by record, for whoever
    /// needs its arithmetic and sources.
    Scheduler,
}

impl TestJobsTab {
    pub const ALL: [Self; 6] = [
        Self::Running,
        Self::Queue,
        Self::Jobs,
        Self::Files,
        Self::Definitions,
        Self::Scheduler,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Running => panel_text("p0298"),
            Self::Queue => panel_text("p0299"),
            Self::Jobs => panel_text("p0300"),
            Self::Files => panel_text("p0301"),
            Self::Definitions => panel_text("p0302"),
            Self::Scheduler => panel_text("jobs.tab.scheduler"),
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|each| *each == self).unwrap_or(0)
    }

    pub fn reads_catalog(self) -> bool {
        matches!(self, Self::Files | Self::Definitions)
    }
}

/// A requester a line links to: its row and when it joined, which together
/// name one requester however rows are reused, and the line it was drawn on,
/// which tells two links to the same requester apart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OwnerLink {
    pub row: u64,
    pub since_ns: i64,
    pub line: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchedulerSection {
    Machines,
    Runs,
    Active,
    Waiting,
    Queues,
}

/// Stable 64-bit identity for one row on the Scheduler tab so expanding a row
/// survives live refreshes even as other rows come and go.
pub fn scheduler_item_key(id: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TestJobsAction {
    History(crate::test_jobs::history::JobKey, HistoryAction),
    SchedulerDetail(SchedulerSection, u64),
    Tab(TestJobsTab),
    SortBy(TestJobsOrder),
    Owner(OwnerLink),
    SortFilesBy(FileOrder),
    /// Unfold or fold one file's jobs, by its place in the catalog.
    File(usize),
    /// Go to one job's card on the Definitions page, by its place in the
    /// catalog.
    Definition(usize),
}

/// The order the declared jobs stand in: by name, or by one measured figure,
/// largest first.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TestJobsOrder {
    #[default]
    Name,
    Runs,
    Longest,
    MostCpu,
    MostMemory,
    MostDisk,
}

impl TestJobsOrder {
    /// The figure a job is ranked by, largest first; `None` ranks last.
    fn key(self, measurement: Option<&Measurement>) -> Option<f64> {
        let measurement = measurement?;
        match self {
            Self::Name => None,
            Self::Runs => measurement.runs.map(|runs| runs as f64),
            Self::Longest => measurement.average_seconds(),
            Self::MostCpu => measurement.average_cpus(),
            Self::MostMemory => measurement.largest_peak().map(|bytes| bytes as f64),
            Self::MostDisk => measurement
                .largest_disk_peak()
                .map(|bytes| bytes as f64)
                .or_else(|| measurement.largest_disk_rate())
                .or_else(|| measurement.average_disk_rate()),
        }
    }
}

#[derive(Default)]
pub struct TestJobsPanel {
    /// What the declared jobs and history gave, kept while unchanged, shared
    /// across readings on the reading thread.
    pub scheduler_cache: std::sync::Arc<crate::test_jobs::ReadCache>,
    pub scheduler_detail: Option<(SchedulerSection, u64)>,
    pub health: Vec<&'static str>,
    pub snapshot: Option<Snapshot>,
    pub details: history::Details,
    pub history_read: Option<TestJobsHistoryRead>,
    pub history_export: Option<TestJobsExportRead>,
    pub declared_cache: std::sync::Mutex<Option<(TestJobsOrder, Vec<TestJobsLine>)>>,
    pub tab: TestJobsTab,
    pub order: TestJobsOrder,
    /// The first line shown, counted in lines of the open page.
    pub scroll: usize,
    /// Where each page was scrolled when the reader left it, so a jump to a
    /// definition and back finds the files where they were.
    pub scrolls: [usize; TestJobsTab::ALL.len()],
    /// Every tracked file's jobs and every job's definition, read once the
    /// Files or Definitions page is first shown; `None` until it arrives.
    pub catalog: Option<Result<Catalog, String>>,
    pub catalog_read: Option<crate::events::mpsc::Receiver<Result<Catalog, String>>>,
    pub file_order: FileOrder,
    /// The files whose jobs show beneath them, by their place in the catalog.
    pub unfolded: std::collections::BTreeSet<usize>,
    /// The job whose card the last jump went to, drawn outlined.
    pub highlighted: Option<usize>,
    pub descriptions: std::sync::Mutex<catalog::WrappedDescriptions>,
}

impl TestJobsPanel {
    pub fn adopt_catalog(&mut self, reading: Result<Catalog, String>) {
        self.catalog = Some(reading);
        self.unfolded.clear();
        self.highlighted = None;
        *self
            .descriptions
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            catalog::WrappedDescriptions::default();
    }

    pub fn retained_bytes(&self) -> usize {
        let catalog = match &self.catalog {
            Some(Ok(catalog)) => catalog.retained_bytes(),
            Some(Err(error)) => error.len(),
            None => 0,
        };
        catalog
            + self
                .details
                .values()
                .map(|detail| {
                    detail
                        .cache
                        .as_ref()
                        .map_or(0, |cache| cache.retained_bytes)
                        + detail
                            .deferred
                            .pending()
                            .map_or(0, |cache| cache.retained_bytes)
                        + detail
                            .requested
                            .pending()
                            .map_or(0, |cache| cache.retained_bytes)
                })
                .sum::<usize>()
            + self.snapshot.as_ref().map_or(0, |snapshot| {
                snapshot.definitions.len() * 64
                    + snapshot.measurements.len() * (std::mem::size_of::<Measurement>() + 48)
            })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    pub name: String,
    /// What the requester calls itself — "gate 0123456789ab" — where that
    /// adds to its name.
    pub label: String,
    pub high_priority: bool,
    /// The row and arrival a press on the name opens, for a chat or the
    /// Merge Manager; `None` for work nothing in this window stands for.
    pub link: Option<(u64, i64)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellState {
    Unknown,
    /// The job it offers the pool now.
    Next,
    Ready,
    /// It waits for a job it depends on.
    After,
    /// Another requester is running the same work.
    Elsewhere,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JobCell {
    Job {
        job: String,
        kind: String,
        state: CellState,
    },
    /// Queued jobs past what the requester's record had room to name.
    More(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardLine {
    /// Its place among the owners with work waiting, first served first.
    pub position: Option<usize>,
    pub owner: Owner,
    pub running: usize,
    pub queued: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeclaredLine {
    pub job: String,
    pub kind: String,
    pub measured: Option<Box<Measurement>>,
    /// Each figure's average against the largest average any job has, for
    /// the bars beneath time, CPUs, memory and disk.
    pub shares: [Option<f32>; 4],
    pub expanded: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TestJobsLine {
    SchedulerLink(String, TestJobsAction),
    History(std::sync::Arc<history::HistoryLine>),
    /// A sentence: why nothing shows, or what a page's figures mean.
    Note(String),
    Alert(String),
    Card(CardLine),
    /// Why its next job has not started.
    Status(String),
    Cells(Vec<JobCell>),
    /// The space after a card.
    Gap,
    Declared(DeclaredLine),
    File(FileLine),
    Heading(String),
    /// A row of jobs, each a link to its definition.
    Chips(Vec<JobChip>),
    /// How many jobs of each kind are declared, as one bar.
    Kinds(Vec<(String, usize)>),
    Section {
        kind: String,
        title: String,
        count: usize,
        about: String,
    },
    DefinitionTitle(DefinitionLine),
    Description(String),
    Tags(Vec<String>),
    /// One line of a page's introduction.
    Prose(String),
    /// The space at the foot of a card, inside it.
    Pad,
    Empty {
        title: String,
        detail: String,
    },
    OwnerTitle(OwnerTitleLine),
    /// A running job, or a process outside the scheduler.
    FleetRun(FleetRunLine),
    FleetLegend,
}

impl TestJobsLine {
    fn height(&self) -> i32 {
        if let Self::History(line) = self {
            return line.height();
        }
        metric(match self {
            Self::History(_) => unreachable!("history has scaled height"),
            Self::SchedulerLink(_, _) => 28,
            Self::Note(_) | Self::Alert(_) => 28,
            Self::Declared(_) | Self::File(_) => 32,
            Self::Card(_) => 40,
            Self::Status(_) => 24,
            Self::Cells(_) | Self::Chips(_) => 30,
            Self::Gap => 12,
            Self::Heading(_) => 26,
            Self::Kinds(_) => 56,
            Self::Section { .. } => 48,
            Self::DefinitionTitle(_) => 40,
            Self::Description(_) | Self::Prose(_) => 20,
            Self::Tags(_) => 30,
            Self::Pad => 8,
            Self::Empty { .. } => 120,
            Self::OwnerTitle(_) => 42,
            Self::FleetRun(_) => 32,
            Self::FleetLegend => 28,
        })
    }

    fn in_card(&self) -> bool {
        match self {
            Self::History(_) => true,
            Self::Card(_)
            | Self::Status(_)
            | Self::Cells(_)
            | Self::Heading(_)
            | Self::Chips(_)
            | Self::DefinitionTitle(_)
            | Self::Description(_)
            | Self::Tags(_)
            | Self::Pad => true,
            Self::File(file) => file.unfolded,
            Self::SchedulerLink(_, _) => false,
            Self::Note(_)
            | Self::Alert(_)
            | Self::Gap
            | Self::Declared(_)
            | Self::Kinds(_)
            | Self::Section { .. }
            | Self::Prose(_)
            | Self::Empty { .. }
            | Self::OwnerTitle(_)
            | Self::FleetRun(_)
            | Self::FleetLegend => false,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn describe(&self) -> String {
        match self {
            Self::History(line) => format!("{line:?}"),
            Self::SchedulerLink(text, _) => text.clone(),
            Self::Note(text) | Self::Alert(text) | Self::Status(text) => text.clone(),
            Self::Gap => String::new(),
            Self::Card(card) => {
                let mut parts = Vec::new();
                if let Some(position) = card.position {
                    parts.push(format!("#{position}"));
                }
                parts.push(card.owner.name.clone());
                if card.owner.high_priority {
                    parts.push("Priority".to_owned());
                }
                if !card.owner.label.is_empty() {
                    parts.push(card.owner.label.clone());
                }
                let summary = card_summary(card);
                if !summary.is_empty() {
                    parts.push(summary);
                }
                parts.join(" | ")
            }
            Self::Cells(cells) => cells
                .iter()
                .map(|cell| match cell {
                    JobCell::Job { job, state, .. } => format!("{job} ({state:?})"),
                    JobCell::More(count) => format!("+{count} more"),
                })
                .collect::<Vec<_>>()
                .join(", "),
            Self::Declared(line) => {
                let mut cells = vec![line.job.clone(), line.kind.clone()];
                cells.extend(declared_figures(line));
                cells.join(" | ")
            }
            Self::File(line) => format!(
                "{} {} | {}{}{}",
                if line.unfolded { "v" } else { ">" },
                line.path,
                line.count.map_or_else(
                    || {
                        if line.configuration {
                            "depends on the edit".to_owned()
                        } else {
                            "no entry".to_owned()
                        }
                    },
                    |count| count.to_string()
                ),
                if line.hub { " | hub" } else { "" },
                if line.test { " | test" } else { "" },
            ),
            Self::Heading(text) | Self::Description(text) | Self::Prose(text) => text.clone(),
            Self::Chips(chips) => chips
                .iter()
                .map(|chip| chip.id.clone())
                .collect::<Vec<_>>()
                .join(", "),
            Self::Kinds(kinds) => kinds
                .iter()
                .map(|(kind, count)| format!("{count} {kind}"))
                .collect::<Vec<_>>()
                .join(" · "),
            Self::Section {
                title,
                count,
                about,
                ..
            } => format!("{title} · {count} | {about}"),
            Self::DefinitionTitle(line) => format!(
                "{} | {} | named by {} | started by {}",
                line.id, line.kind, line.named_by, line.started_by
            ),
            Self::Tags(tags) => tags.join(", "),
            Self::Pad => String::new(),
            Self::Empty { title, detail } => format!("{title} | {detail}"),
            Self::OwnerTitle(line) => {
                let mut parts = vec![line.owner.name.clone()];
                if line.owner.high_priority {
                    parts.push("Priority".to_owned());
                }
                if !line.owner.label.is_empty() {
                    parts.push(line.owner.label.clone());
                }
                parts.push(line.summary.clone());
                parts.join(" | ")
            }
            Self::FleetRun(line) => [
                line.name.clone(),
                line.kind.clone(),
                line.machine.clone(),
                line.elapsed
                    .map_or_else(|| "–".to_owned(), describe_seconds),
                line.state.clone().unwrap_or_else(|| {
                    line.typical
                        .map(|typical| format!("usually {}", describe_roughly(typical)))
                        .unwrap_or_default()
                }),
                line.cpus.map_or_else(|| "–".to_owned(), describe_cpus),
                line.memory.map_or_else(|| "–".to_owned(), describe_bytes),
            ]
            .join(" | "),
            Self::FleetLegend => "Legend".to_owned(),
        }
    }
}

pub fn describe_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

pub fn describe_seconds(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "–".to_owned();
    }
    if seconds < 10.0 {
        return format!("{seconds:.1} s");
    }
    let whole = seconds.round() as u64;
    if whole < 60 {
        format!("{whole} s")
    } else if whole < 3600 {
        format!("{} min {:02} s", whole / 60, whole % 60)
    } else {
        format!("{} h {:02} min", whole / 3600, whole % 3600 / 60)
    }
}

/// A duration to the nearest unit that matters, for a figure set beside
/// another one.
fn describe_roughly(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "–".to_owned();
    }
    let whole = seconds.round() as u64;
    if whole < 90 {
        format!("{whole} s")
    } else if whole < 5400 {
        format!("{} min", (whole + 30) / 60)
    } else {
        format!("{} h {:02} min", whole / 3600, whole % 3600 / 60)
    }
}

pub fn describe_rate(rate: f64) -> String {
    if !rate.is_finite() || rate < 0.0 {
        return "–".to_owned();
    }
    format!("{}/s", describe_bytes(rate.round() as u64))
}

fn describe_cpus(cpus: f64) -> String {
    if cpus < 10.0 {
        format!("{cpus:.1}")
    } else {
        format!("{cpus:.0}")
    }
}

fn pair<T>(average: Option<T>, largest: Option<T>, describe: impl Fn(T) -> String) -> String {
    match (average, largest) {
        (Some(average), Some(largest)) => format!("{} / {}", describe(average), describe(largest)),
        (Some(value), None) | (None, Some(value)) => describe(value),
        (None, None) => "–".to_owned(),
    }
}

/// A declared job's runs, time, CPUs, memory and disk cells.
fn declared_figures(line: &DeclaredLine) -> [String; 5] {
    let Some(measured) = &line.measured else {
        return [
            "–".to_owned(),
            panel_text("p0344").to_owned(),
            String::new(),
            String::new(),
            String::new(),
        ];
    };
    [
        measured
            .runs
            .map_or_else(|| "–".to_owned(), |runs| runs.to_string()),
        pair(
            measured.average_seconds(),
            measured.largest_seconds(),
            describe_seconds,
        ),
        pair(
            measured.average_cpus(),
            measured.largest_cpus(),
            describe_cpus,
        ),
        pair(
            measured.average_peak(),
            measured.largest_peak(),
            describe_bytes,
        ),
        if measured.average_disk_peak().is_some() || measured.largest_disk_peak().is_some() {
            pair(
                measured.average_disk_peak(),
                measured.largest_disk_peak(),
                describe_bytes,
            )
        } else {
            pair(
                measured.average_disk_rate(),
                measured.largest_disk_rate(),
                describe_rate,
            )
        },
    ]
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OwnerTarget {
    Chat(String),
    MergeManager,
}

/// What the owner a link was drawn for works for, if the reading still
/// shows it.
pub fn owner_target(snapshot: &Snapshot, link: OwnerLink) -> Option<OwnerTarget> {
    use crate::test_jobs::fleet::OwnerKind;
    if link.row != crate::test_jobs::fleet::FLEET_LINK_ROW {
        return None;
    }
    let owner = snapshot
        .fleet
        .as_ref()?
        .owner_by_link((link.row, link.since_ns))?;
    match &owner.kind {
        OwnerKind::Chat(identity) => Some(OwnerTarget::Chat(identity.clone())),
        OwnerKind::MergeManager => Some(OwnerTarget::MergeManager),
        _ => None,
    }
}

/// Every chat the open page names by its title: the page is laid out again
/// whenever one of them is renamed, and for nothing else in the window.
pub fn test_jobs_named_chats(panel: &TestJobsPanel) -> Vec<String> {
    let Some(snapshot) = &panel.snapshot else {
        return Vec::new();
    };
    let mut chats: Vec<String> = snapshot
        .fleet
        .iter()
        .flat_map(|fleet| &fleet.owners)
        .filter_map(|owner| match &owner.kind {
            crate::test_jobs::fleet::OwnerKind::Chat(identity) => Some(identity.clone()),
            _ => None,
        })
        .collect();
    // The Scheduler tab names active/waiting requests by their chat's title.
    if panel.tab == TestJobsTab::Scheduler {
        if let Some(Ok(status)) = &snapshot.scheduler {
            chats.extend(
                status
                    .active
                    .iter()
                    .filter_map(|req| req.chat_id.as_deref())
                    .chain(
                        status
                            .waiting
                            .iter()
                            .filter_map(|req| req.chat_id.as_deref()),
                    )
                    .filter(|id| crate::test_jobs::fleet::chat_identity(id))
                    .map(str::to_owned),
            );
        }
    }
    // A job's history names the chats its runs ran for by their titles.
    chats.extend(
        panel
            .details
            .values()
            .filter_map(history::Detail::prepared)
            .flat_map(|data| data.runs.iter().chain(&data.selected))
            .filter_map(|run| run.chat.clone()),
    );
    chats.sort();
    chats.dedup();
    chats
}

pub fn test_jobs_lines(
    panel: &TestJobsPanel,
    chat_title: &dyn Fn(&str) -> Option<String>,
    font: &Font,
    width: i32,
) -> Vec<TestJobsLine> {
    let mut lines: Vec<_> = panel
        .health
        .iter()
        .map(|key| TestJobsLine::Alert(panel_text(key).to_owned()))
        .collect();
    lines.extend(test_jobs_page_lines(panel, chat_title, font, width));
    lines
}

fn test_jobs_page_lines(
    panel: &TestJobsPanel,
    chat_title: &dyn Fn(&str) -> Option<String>,
    font: &Font,
    width: i32,
) -> Vec<TestJobsLine> {
    match panel.tab {
        TestJobsTab::Files => return catalog::files_lines(panel, font, width),
        TestJobsTab::Definitions => return catalog::definitions_lines(panel, font, width),
        TestJobsTab::Running | TestJobsTab::Queue | TestJobsTab::Jobs | TestJobsTab::Scheduler => {}
    }
    let columns = cell_columns(width);
    let Some(snapshot) = &panel.snapshot else {
        return vec![TestJobsLine::Note(panel_text("p0353").to_owned())];
    };
    if panel.tab == TestJobsTab::Scheduler {
        if snapshot.scheduler.is_none() {
            return catalog::wrapped(
                font,
                width,
                panel_text("fleet.scheduler.not_selected"),
                TestJobsLine::Prose,
            );
        }
        return scheduler_lines(panel, snapshot, chat_title, font, width);
    }
    if matches!(panel.tab, TestJobsTab::Running | TestJobsTab::Queue)
        && snapshot.scheduler.is_some()
    {
        if let Some(lines) = scheduler_unavailable(snapshot, false, font, width) {
            return lines;
        }
        let mut lines = scheduler_state_lines(snapshot, font, width);
        let Some(fleet) = &snapshot.fleet else {
            return lines;
        };
        lines.extend(if panel.tab == TestJobsTab::Running {
            fleet::running_lines(snapshot, fleet, chat_title, font, width)
        } else {
            fleet::queue_lines(fleet, snapshot, chat_title, font, width, columns.max(1))
        });
        return lines;
    }
    match panel.tab {
        // Before the fleet scheduler is selected nothing publishes the work
        // the Running and Queue pages show.
        TestJobsTab::Running | TestJobsTab::Queue => catalog::wrapped(
            font,
            width,
            panel_text("fleet.scheduler.not_selected"),
            TestJobsLine::Prose,
        ),
        TestJobsTab::Jobs
        | TestJobsTab::Files
        | TestJobsTab::Definitions
        | TestJobsTab::Scheduler => {
            let mut cached = panel
                .declared_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cached
                .as_ref()
                .is_none_or(|(order, _)| *order != panel.order)
            {
                *cached = Some((panel.order, declared_lines(snapshot, panel.order)));
            }
            let mut lines = measurement_sentences(snapshot, font, width);
            for line in &cached.as_ref().expect("declared lines cached").1 {
                let mut line = line.clone();
                let detail = if let TestJobsLine::Declared(job) = &mut line {
                    let key = crate::test_jobs::history::JobKey::of(&job.job);
                    job.expanded = panel.details.contains_key(&key);
                    panel.details.get(&key).map(|detail| (key, detail))
                } else {
                    None
                };
                lines.push(line);
                if let Some((key, detail)) = detail {
                    lines.extend(history::lines(key, detail, chat_title, font, width));
                }
            }
            lines
        }
    }
}

pub fn scheduler_has_detail(
    status: &seeddesk_workflow::sdscheduler_ipc::OverallStatus,
    section: SchedulerSection,
    key: u64,
) -> bool {
    match section {
        SchedulerSection::Machines => status
            .machines
            .iter()
            .any(|m| scheduler_item_key(&m.runner) == key),
        SchedulerSection::Runs => status
            .runs
            .iter()
            .any(|r| scheduler_item_key(&format!("{}/{}", r.request, r.job)) == key),
        SchedulerSection::Active => status.active.iter().any(|r| r.id == key),
        SchedulerSection::Waiting => status.waiting.iter().any(|r| r.id == key),
        SchedulerSection::Queues => status
            .queues
            .keys()
            .any(|name| scheduler_item_key(name) == key),
    }
}

impl TestJobsPanel {
    /// Keep an expanded Scheduler row open across live refreshes only while
    /// that same item still exists in the latest `SDScheduler` snapshot.
    pub fn retain_scheduler_detail(&mut self, next: &Snapshot) {
        let Some((section, key)) = self.scheduler_detail else {
            return;
        };
        let still_present = next
            .scheduler
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .is_some_and(|status| scheduler_has_detail(status, section, key));
        if !still_present {
            self.scheduler_detail = None;
        }
    }
}

/// What a page of the fleet scheduler's says while its status cannot be read.
/// Only the Scheduler tab (`details`) says what went wrong in the reader's own
/// words. `None` while it can be read.
fn scheduler_unavailable(
    snapshot: &Snapshot,
    details: bool,
    font: &Font,
    width: i32,
) -> Option<Vec<TestJobsLine>> {
    if let Some(Ok(_)) = &snapshot.scheduler {
        return None;
    }
    let error = snapshot
        .scheduler
        .as_ref()
        .and_then(|result| result.as_ref().err())
        .map(String::as_str);
    Some(catalog::wrapped(
        font,
        width,
        &match error {
            Some(error) if details => {
                panel_format("fleet.read.unavailable_because", &[("error", error)])
            }
            Some(_) => panel_text("fleet.read.unavailable").to_owned(),
            None => panel_text("fleet.read.nothing_yet").to_owned(),
        },
        TestJobsLine::Alert,
    ))
}

/// What the Running and Queue pages say first while the scheduler is not
/// simply active: that it is stopping, or that it is unavailable and what
/// shows may be older than it.
fn scheduler_state_lines(snapshot: &Snapshot, font: &Font, width: i32) -> Vec<TestJobsLine> {
    match snapshot.scheduler_status.as_deref() {
        Some("unavailable") => catalog::wrapped(
            font,
            width,
            panel_text("fleet.state.unavailable"),
            TestJobsLine::Alert,
        ),
        Some("draining") => catalog::wrapped(
            font,
            width,
            panel_text("fleet.state.draining"),
            TestJobsLine::Prose,
        ),
        _ => Vec::new(),
    }
}

fn scheduler_lines(
    panel: &TestJobsPanel,
    snapshot: &Snapshot,
    chat_title: &dyn Fn(&str) -> Option<String>,
    font: &Font,
    width: i32,
) -> Vec<TestJobsLine> {
    if let Some(lines) = scheduler_unavailable(snapshot, true, font, width) {
        return lines;
    }
    let Some(Ok(status)) = &snapshot.scheduler else {
        return Vec::new();
    };
    let state = snapshot.scheduler_status.as_deref().unwrap_or("active");
    let activity = if status.draining {
        "draining"
    } else if !status.runs.is_empty() {
        "work assigned"
    } else if !status.active.is_empty() || !status.waiting.is_empty() {
        "waiting"
    } else {
        "idle"
    };
    let mut lines = catalog::wrapped(
        font,
        width,
        &format!(
            "SDScheduler · {activity} · slots: {} · {} running · {} active · {} queued",
            status.slots,
            status.runs.len(),
            status.active.len(),
            status.waiting.len()
        ),
        TestJobsLine::Prose,
    );
    lines.extend(catalog::wrapped(
        font,
        width,
        "Select any row to inspect its live SDScheduler fields.",
        TestJobsLine::Prose,
    ));
    if state != "active" {
        lines.extend(catalog::wrapped(
            font,
            width,
            &format!("SDScheduler state: {state}."),
            if state == "unavailable" {
                TestJobsLine::Alert
            } else {
                TestJobsLine::Prose
            },
        ));
    }

    let push_detail = |lines: &mut Vec<TestJobsLine>, text: String| {
        lines.extend(catalog::wrapped(font, width, &text, TestJobsLine::Prose));
    };
    let owner_label = |chat_id: Option<&str>, worktree: &str| -> String {
        chat_id
            .filter(|id| crate::test_jobs::fleet::chat_identity(id))
            .and_then(chat_title)
            .unwrap_or_else(|| worktree.to_owned())
    };

    lines.push(TestJobsLine::Heading(format!(
        "Machines · {}",
        status.machines.len()
    )));
    if status.machines.is_empty() {
        lines.push(TestJobsLine::Note("No machines reported".to_owned()));
    } else {
        for machine in &status.machines {
            let key = scheduler_item_key(&machine.runner);
            let mut label = format!(
                "{} · state: {} · running: {}",
                snapshot.venue_name(&machine.runner),
                machine.state,
                machine.running
            );
            if let Some(free) = &machine.free {
                label.push_str(&format!(
                    " · free CPU: {:.1}/{} · free RAM: {}",
                    free.cpu,
                    free.cpu_count,
                    describe_bytes(free.ram)
                ));
            }
            if let Some(reason) = &machine.reason {
                label.push_str(&format!(" · {reason}"));
            }
            lines.push(TestJobsLine::SchedulerLink(
                label,
                TestJobsAction::SchedulerDetail(SchedulerSection::Machines, key),
            ));
            if panel.scheduler_detail == Some((SchedulerSection::Machines, key)) {
                push_detail(&mut lines, format!("runner: {}", machine.runner));
                push_detail(&mut lines, format!("state: {}", machine.state));
                push_detail(&mut lines, format!("running: {}", machine.running));
                if let Some(arch) = &machine.arch {
                    push_detail(&mut lines, format!("arch: {arch}"));
                }
                if let Some(profile) = &machine.host_profile {
                    push_detail(&mut lines, format!("host profile: {profile}"));
                }
                if let Some(backend) = &machine.backend {
                    push_detail(&mut lines, format!("backend: {backend}"));
                }
                if let Some(vm_jobs) = machine.vm_jobs {
                    push_detail(&mut lines, format!("vm jobs: {vm_jobs}"));
                }
                if let Some(vm_reason) = &machine.vm_reason {
                    push_detail(&mut lines, format!("vm reason: {vm_reason}"));
                }
                if let Some(reason) = &machine.reason {
                    push_detail(&mut lines, format!("reason: {reason}"));
                }
                if let Some(login_url) = &machine.login_url {
                    push_detail(&mut lines, format!("login url: {login_url}"));
                }
                if let Some(free) = &machine.free {
                    push_detail(
                        &mut lines,
                        format!("free cpu: {:.2} / {}", free.cpu, free.cpu_count),
                    );
                    if let Some(limit) = free.cpu_limit {
                        push_detail(&mut lines, format!("cpu limit: {limit:.2}"));
                    }
                    let ram_line = match free.ram_total {
                        Some(total) => format!(
                            "free ram: {} / {}",
                            describe_bytes(free.ram),
                            describe_bytes(total)
                        ),
                        None => format!("free ram: {}", describe_bytes(free.ram)),
                    };
                    push_detail(&mut lines, ram_line);
                    push_detail(
                        &mut lines,
                        format!("free swap: {}", describe_bytes(free.swap)),
                    );
                    for (mount, free_bytes) in &free.disks {
                        let disk_line = match free.disk_total.get(mount) {
                            Some(total) => format!(
                                "disk {mount}: {} free / {}",
                                describe_bytes(*free_bytes),
                                describe_bytes(*total)
                            ),
                            None => format!("disk {mount}: {} free", describe_bytes(*free_bytes)),
                        };
                        push_detail(&mut lines, disk_line);
                    }
                }
            }
        }
    }
    lines.push(TestJobsLine::Gap);

    lines.push(TestJobsLine::Heading(format!(
        "Running jobs · {}",
        status.runs.len()
    )));
    if status.runs.is_empty() {
        lines.push(TestJobsLine::Note("No running jobs".to_owned()));
    } else {
        for run in &status.runs {
            let key = scheduler_item_key(&format!("{}/{}", run.request, run.job));
            let mut label = format!(
                "{} · #{} · {} · {}",
                run.job,
                run.request,
                snapshot.venue_name(&run.runner),
                describe_seconds(run.seconds.max(0.0))
            );
            if let Some(cpu) = run.cpu {
                label.push_str(&format!(" · {:.1} CPU", cpu));
            }
            if let Some(ram) = run.ram {
                label.push_str(&format!(" · {}", describe_bytes(ram)));
            }
            lines.push(TestJobsLine::SchedulerLink(
                label,
                TestJobsAction::SchedulerDetail(SchedulerSection::Runs, key),
            ));
            if panel.scheduler_detail == Some((SchedulerSection::Runs, key)) {
                push_detail(&mut lines, format!("request: #{}", run.request));
                push_detail(&mut lines, format!("job: {}", run.job));
                if let Some(base_job) = &run.base_job {
                    push_detail(&mut lines, format!("base job: {base_job}"));
                }
                push_detail(&mut lines, format!("run: {}", run.run));
                push_detail(&mut lines, format!("runner: {}", run.runner));
                push_detail(
                    &mut lines,
                    format!("elapsed: {}", describe_seconds(run.seconds.max(0.0))),
                );
                if let Some(remaining) = run.remaining {
                    push_detail(
                        &mut lines,
                        format!("remaining: {}", describe_seconds(remaining.max(0.0))),
                    );
                }
                if let Some(cpu) = run.cpu {
                    push_detail(&mut lines, format!("cpu: {cpu:.2}"));
                }
                if let Some(ram) = run.ram {
                    push_detail(&mut lines, format!("ram: {}", describe_bytes(ram)));
                }
                if let Some(swap) = run.swap {
                    push_detail(&mut lines, format!("swap: {}", describe_bytes(swap)));
                }
                if run.extra {
                    push_detail(&mut lines, "extra build: true".to_owned());
                }
                if run.on_luck {
                    push_detail(&mut lines, "on luck: true".to_owned());
                }
            }
        }
    }
    lines.push(TestJobsLine::Gap);

    lines.push(TestJobsLine::Heading(format!(
        "Active requests · {}",
        status.active.len()
    )));
    if status.active.is_empty() {
        lines.push(TestJobsLine::Note("No active requests".to_owned()));
    } else {
        for req in &status.active {
            let priority = seeddesk_workflow::sdscheduler_ipc::format_priority(&req.priority);
            let mut label = format!(
                "#{} · {} · queue: {} · priority: {}",
                req.id,
                owner_label(req.chat_id.as_deref(), &req.worktree),
                req.queue,
                priority
            );
            if let Some(phase) = &req.phase {
                label.push_str(&format!(" · {}", phase.replace('_', " ")));
            }
            if req.cancelling {
                label.push_str(" · cancelling");
            }
            lines.push(TestJobsLine::SchedulerLink(
                label,
                TestJobsAction::SchedulerDetail(SchedulerSection::Active, req.id),
            ));
            if panel.scheduler_detail == Some((SchedulerSection::Active, req.id)) {
                push_detail(&mut lines, format!("id: #{}", req.id));
                push_detail(&mut lines, format!("worktree: {}", req.worktree));
                if !req.commit.is_empty() {
                    push_detail(&mut lines, format!("commit: {}", req.commit));
                }
                if !req.base.is_empty() {
                    push_detail(&mut lines, format!("base: {}", req.base));
                }
                push_detail(
                    &mut lines,
                    format!(
                        "queue: {} · priority: {} · home: {}",
                        req.queue, priority, req.home
                    ),
                );
                push_detail(
                    &mut lines,
                    format!("elapsed: {}", describe_seconds(req.seconds.max(0.0))),
                );
                if let Some(remaining) = req.remaining_seconds {
                    push_detail(
                        &mut lines,
                        format!("remaining: {}", describe_seconds(remaining.max(0.0))),
                    );
                }
                if let Some(phase) = &req.phase {
                    push_detail(&mut lines, format!("phase: {phase}"));
                }
                if !req.preparing_runners.is_empty() {
                    push_detail(
                        &mut lines,
                        format!("preparing runners: {}", req.preparing_runners.join(", ")),
                    );
                }
                if !req.jobs.is_empty() {
                    let counts: Vec<String> = req
                        .jobs
                        .iter()
                        .map(|(state, count)| format!("{state}: {count}"))
                        .collect();
                    push_detail(&mut lines, format!("jobs: {}", counts.join(", ")));
                }
                if !req.queued_jobs.is_empty() {
                    push_detail(
                        &mut lines,
                        format!("queued jobs: {}", req.queued_jobs.join(", ")),
                    );
                }
                if let Some(attempt_id) = &req.attempt_id {
                    push_detail(&mut lines, format!("attempt: {attempt_id}"));
                }
                if req.cancelling {
                    push_detail(&mut lines, "cancelling: true".to_owned());
                }
            }
        }
    }
    lines.push(TestJobsLine::Gap);

    lines.push(TestJobsLine::Heading(format!(
        "Queued requests · {}",
        status.waiting.len()
    )));
    if status.waiting.is_empty() {
        lines.push(TestJobsLine::Note("No queued requests".to_owned()));
    } else {
        for req in &status.waiting {
            let priority = seeddesk_workflow::sdscheduler_ipc::format_priority(&req.priority);
            let label = format!(
                "#{} · {} · {} jobs · queue: {} · priority: {}",
                req.id,
                owner_label(req.chat_id.as_deref(), &req.worktree),
                req.jobs,
                req.queue,
                priority
            );
            lines.push(TestJobsLine::SchedulerLink(
                label,
                TestJobsAction::SchedulerDetail(SchedulerSection::Waiting, req.id),
            ));
            if panel.scheduler_detail == Some((SchedulerSection::Waiting, req.id)) {
                push_detail(&mut lines, format!("id: #{}", req.id));
                push_detail(&mut lines, format!("worktree: {}", req.worktree));
                push_detail(&mut lines, format!("jobs: {}", req.jobs));
                push_detail(
                    &mut lines,
                    format!("queue: {} · priority: {}", req.queue, priority),
                );
                push_detail(
                    &mut lines,
                    format!("waiting: {}", describe_seconds(req.seconds.max(0.0))),
                );
                if !req.queued_jobs.is_empty() {
                    push_detail(
                        &mut lines,
                        format!("queued jobs: {}", req.queued_jobs.join(", ")),
                    );
                }
                if let Some(attempt_id) = &req.attempt_id {
                    push_detail(&mut lines, format!("attempt: {attempt_id}"));
                }
            }
        }
    }
    lines.push(TestJobsLine::Gap);

    lines.push(TestJobsLine::Heading(format!(
        "Queues · {}",
        status.queues.len()
    )));
    if status.queues.is_empty() {
        lines.push(TestJobsLine::Note("No queues reported".to_owned()));
    } else {
        for (name, queue) in &status.queues {
            let key = scheduler_item_key(name);
            let label = if queue.spent_core_seconds > 0.0 {
                format!(
                    "{name} · active: {} · waiting: {} · cpu: {:.2} · spent: {:.0} core-s",
                    queue.active, queue.waiting, queue.cpu, queue.spent_core_seconds
                )
            } else {
                format!(
                    "{name} · active: {} · waiting: {} · cpu: {:.2}",
                    queue.active, queue.waiting, queue.cpu
                )
            };
            lines.push(TestJobsLine::SchedulerLink(
                label,
                TestJobsAction::SchedulerDetail(SchedulerSection::Queues, key),
            ));
            if panel.scheduler_detail == Some((SchedulerSection::Queues, key)) {
                push_detail(&mut lines, format!("queue: {name}"));
                push_detail(&mut lines, format!("active: {}", queue.active));
                push_detail(&mut lines, format!("waiting: {}", queue.waiting));
                push_detail(&mut lines, format!("cpu: {:.2}", queue.cpu));
                if queue.spent_core_seconds > 0.0 {
                    push_detail(
                        &mut lines,
                        format!("spent: {:.1} core-s", queue.spent_core_seconds),
                    );
                }
            }
        }
    }
    lines.push(TestJobsLine::Gap);
    lines
}

fn card_summary(card: &CardLine) -> String {
    let mut parts = Vec::new();
    if card.running > 0 {
        parts.push(panel_format(
            "p0360",
            &[("value0", &format!("{}", card.running))],
        ));
    }
    if card.queued > 0 {
        parts.push(panel_format(
            "fleet.summary.waiting",
            &[("value0", &card.queued.to_string())],
        ));
    }
    parts.join(" · ")
}

/// Header note above declared jobs when the fleet scheduler is selected, explaining run coverage or
/// why none exist.
/// Wrapped rather than truncated so the end of a sentence or reason is never cut off.
fn measurement_sentences(snapshot: &Snapshot, font: &Font, width: i32) -> Vec<TestJobsLine> {
    if snapshot.definitions.is_empty() {
        return Vec::new();
    }
    let mut lines = match &snapshot.measurements_gap {
        Some(MeasurementsGap::NotPublished) => catalog::wrapped(
            font,
            width,
            panel_text("jobs.measurements.not_published"),
            TestJobsLine::Prose,
        ),
        Some(MeasurementsGap::Building { runs }) => catalog::wrapped(
            font,
            width,
            &panel_format(
                "jobs.measurements.building",
                &[("count", &runs.to_string())],
            ),
            TestJobsLine::Prose,
        ),
        Some(MeasurementsGap::Unreadable(error)) => catalog::wrapped(
            font,
            width,
            &panel_format("jobs.measurements.unreadable", &[("error", error)]),
            TestJobsLine::Alert,
        ),
        None if snapshot.scheduler.is_some() => catalog::wrapped(
            font,
            width,
            panel_text("jobs.measurements.recent"),
            TestJobsLine::Prose,
        ),
        None => Vec::new(),
    };
    // The figures and every history come from the run index: one the
    // scheduler cannot update is no longer current.
    if let Some(error) = &snapshot.run_index_failure {
        lines.extend(catalog::wrapped(
            font,
            width,
            &panel_format("jobs.measurements.not_updated", &[("error", error)]),
            TestJobsLine::Alert,
        ));
    }
    lines
}

fn declared_lines(snapshot: &Snapshot, order: TestJobsOrder) -> Vec<TestJobsLine> {
    let definitions = &snapshot.definitions;
    let mut lines = Vec::new();
    if let Some(error) = &snapshot.definitions_error {
        lines.push(TestJobsLine::Note(panel_format(
            "p0380",
            &[("error", error)],
        )));
    }
    if definitions.is_empty() {
        return lines;
    }
    let figure = |measurement: &Measurement, index: usize| -> Option<f64> {
        match index {
            0 => measurement.average_seconds(),
            1 => measurement.average_cpus(),
            2 => measurement.average_peak().map(|bytes| bytes as f64),
            _ => measurement
                .average_disk_peak()
                .map(|bytes| bytes as f64)
                .or_else(|| measurement.average_disk_rate()),
        }
    };
    let largest: [f64; 4] = std::array::from_fn(|index| {
        definitions
            .iter()
            .filter_map(|definition| snapshot.measurements.get(&definition.id))
            .filter_map(|measurement| figure(measurement, index))
            .fold(0.0, f64::max)
    });
    let mut ordered: Vec<_> = definitions.iter().collect();
    ordered.sort_by(|left, right| {
        let ranked = |definition: &crate::test_jobs::Definition| {
            order.key(snapshot.measurements.get(&definition.id))
        };
        match (ranked(left), ranked(right)) {
            (Some(left), Some(right)) => right.total_cmp(&left),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| left.id.cmp(&right.id))
    });
    lines.extend(ordered.into_iter().map(|definition| {
        let measured = snapshot
            .measurements
            .get(&definition.id)
            .cloned()
            .map(Box::new);
        let shares = std::array::from_fn(|index| {
            let value = figure(measured.as_deref()?, index)?;
            (largest[index] > 0.0).then(|| (value / largest[index]).clamp(0.0, 1.0) as f32)
        });
        TestJobsLine::Declared(DeclaredLine {
            job: definition.id.clone(),
            kind: definition.kind.clone(),
            measured,
            shares,
            expanded: false,
        })
    }));
    lines
}

/// A table's columns, each after the first two flexible ones: its title,
/// width at the default scale, whether its figures align right, and the
/// order a press on its title puts the lines in.
struct ColumnSpec {
    title: &'static str,
    /// Zero for a flexible column, which shares what the fixed ones leave.
    width: i32,
    right: bool,
    sort: Option<TestJobsAction>,
}

const fn column(
    title: &'static str,
    width: i32,
    right: bool,
    sort: Option<TestJobsAction>,
) -> ColumnSpec {
    ColumnSpec {
        title,
        width,
        right,
        sort,
    }
}

const fn sorts_by(order: TestJobsOrder) -> Option<TestJobsAction> {
    Some(TestJobsAction::SortBy(order))
}

const DECLARED_COLUMNS: [ColumnSpec; 6] = [
    column("p0381", 0, false, sorts_by(TestJobsOrder::Name)),
    column("p0388", 70, true, sorts_by(TestJobsOrder::Runs)),
    column("p0389", 250, false, sorts_by(TestJobsOrder::Longest)),
    column("column.cpus", 120, false, sorts_by(TestJobsOrder::MostCpu)),
    column("p0390", 170, false, sorts_by(TestJobsOrder::MostMemory)),
    column("p0386", 190, false, sorts_by(TestJobsOrder::MostDisk)),
];

const FILE_COLUMNS: [ColumnSpec; 3] = [
    column("column.rank", 70, true, None),
    column(
        "p0391",
        0,
        false,
        Some(TestJobsAction::SortFilesBy(FileOrder::Path)),
    ),
    column(
        "p0392",
        320,
        false,
        Some(TestJobsAction::SortFilesBy(FileOrder::Jobs)),
    ),
];

fn table_columns(panel: &TestJobsPanel) -> &'static [ColumnSpec] {
    // The Running table stands above rows only: nothing running is a
    // sentence, not an empty table.
    let rows = panel.snapshot.as_ref().is_some_and(|snapshot| {
        matches!(snapshot.scheduler, Some(Ok(_)))
            && snapshot
                .fleet
                .as_ref()
                .is_some_and(|fleet| !fleet.runs.is_empty())
    });
    match panel.tab {
        TestJobsTab::Running if rows => &fleet::FLEET_RUNNING_COLUMNS,
        TestJobsTab::Running
        | TestJobsTab::Queue
        | TestJobsTab::Definitions
        | TestJobsTab::Scheduler => &[],
        TestJobsTab::Jobs => &DECLARED_COLUMNS,
        TestJobsTab::Files => &FILE_COLUMNS,
    }
}

fn current_sort(panel: &TestJobsPanel) -> Option<TestJobsAction> {
    match panel.tab {
        TestJobsTab::Jobs => Some(TestJobsAction::SortBy(panel.order)),
        TestJobsTab::Files => Some(TestJobsAction::SortFilesBy(panel.file_order)),
        TestJobsTab::Running
        | TestJobsTab::Queue
        | TestJobsTab::Definitions
        | TestJobsTab::Scheduler => None,
    }
}

/// Left/right edges of `specs` across `x..x + width`: flexible columns split remaining space 2:1
/// above a minimum readable width.
/// Narrow windows let trailing columns overflow rather than shrinking flexible columns below that
/// floor.
fn column_edges(specs: &[ColumnSpec], x: i32, width: i32) -> Vec<(i32, i32)> {
    let fixed: i32 = specs.iter().map(|spec| metric(spec.width)).sum();
    let flexible: Vec<usize> = (0..specs.len())
        .filter(|index| specs[*index].width == 0)
        .collect();
    let weights: i32 = (0..flexible.len())
        .map(|rank| if rank == 0 { 3 } else { 2 })
        .sum();
    let spare = (width - fixed).max(0);
    let mut edges = Vec::with_capacity(specs.len());
    let mut left = x;
    for (index, spec) in specs.iter().enumerate() {
        let span = match flexible.iter().position(|each| *each == index) {
            Some(rank) => {
                let weight = if rank == 0 { 3 } else { 2 };
                (spare * weight / weights.max(1)).max(metric(150))
            }
            None => metric(spec.width),
        };
        edges.push((left, left + span));
        left += span;
    }
    edges
}

fn content_inset() -> i32 {
    themed_metric(|spacing| spacing.test_jobs.content_inset)
}

fn tile_value_size() -> f32 {
    themed_text(|typography| typography.test_jobs.tile_value)
}

fn tile_inset() -> i32 {
    themed_metric(|spacing| spacing.test_jobs.tile_inset)
}

fn test_jobs_text_size() -> f32 {
    themed_text(|typography| typography.test_jobs.text)
}

fn small_text_size() -> f32 {
    themed_text(|typography| typography.test_jobs.detail)
}

/// The first line a page that scrolls by `scroll` shows, kept so that the
/// last screenful stays full, and the most it may scroll.
fn clamp_scroll(heights: &[i32], room: i32, scroll: usize) -> (usize, usize) {
    let mut used = 0;
    let mut max_scroll = heights.len();
    for (index, height) in heights.iter().enumerate().rev() {
        used += height;
        if used > room {
            break;
        }
        max_scroll = index;
    }
    let max_scroll = max_scroll.min(heights.len().saturating_sub(1));
    (scroll.min(max_scroll), max_scroll)
}

pub struct TestJobsTile {
    pub area: Area,
    pub value: String,
    pub caption: String,
    pub attention: bool,
}

/// The narrowest a fleet scheduler's tile stands in one row with the others:
/// room for a machine's "12.5 of 32 CPUs" in the tile's figure size.
const FLEET_TILE_WIDTH: i32 = 230;

pub struct TestJobsLayout {
    pub tiles: Vec<TestJobsTile>,
    /// Every control: the tabs, the sortable column titles, and the owner
    /// links of the lines showing, each with what it says.
    pub buttons: Vec<(TestJobsAction, Area, String)>,
    /// The column titles standing above a table's lines, which stay put
    /// while the lines scroll.
    pub header: Option<Area>,
    /// Each column's left and right edge, for the open page's table.
    pub columns: Vec<(i32, i32)>,
    pub lines: Vec<(Area, TestJobsLine)>,
    /// Every card's whole box, which may reach past the list's edges.
    pub cards: Vec<Area>,
    /// The box of the card a jump went to, where it is showing.
    pub highlight: Option<Area>,
    pub list: Area,
    /// How many lines a page key moves by.
    pub page: usize,
    pub max_scroll: usize,
    pub scrollbar: Scrollbar,
}

fn tab_label(tab: TestJobsTab, panel: &TestJobsPanel) -> String {
    let catalog = match &panel.catalog {
        Some(Ok(catalog)) => Some(catalog),
        Some(Err(_)) | None => None,
    };
    let count = match tab {
        TestJobsTab::Files => catalog.map(|catalog| catalog.files.len() as u64),
        TestJobsTab::Definitions => catalog.map(|catalog| catalog.jobs.len() as u64),
        TestJobsTab::Jobs => panel
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.definitions.len() as u64),
        TestJobsTab::Scheduler => None,
        TestJobsTab::Running | TestJobsTab::Queue => panel
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.fleet.as_ref())
            .and_then(|fleet| {
                if tab == TestJobsTab::Running {
                    Some(fleet.runs.len() as u64)
                } else {
                    fleet
                        .room_queue_complete
                        .then(|| fleet.waiting_count() as u64)
                }
            }),
    };
    match count {
        Some(count) => format!("{}  {count}", tab.title()),
        None => tab.title().to_owned(),
    }
}

/// The tiles above the pages: the fleet scheduler's. Before it is selected,
/// and while its work cannot be read, there are none; the page says why.
fn tiles(snapshot: Option<&Snapshot>) -> Vec<TileSpec> {
    snapshot
        .filter(|snapshot| snapshot.scheduler.is_some())
        .and_then(|snapshot| {
            snapshot
                .fleet
                .as_ref()
                .map(|fleet| fleet::tiles(snapshot, fleet))
        })
        .unwrap_or_default()
}

fn plural(count: usize, key: &str) -> String {
    crate::panels_localization::count(key, count as u64)
}

fn cell_columns(width: i32) -> usize {
    usize::try_from((width - 2 * content_inset()) / metric(250))
        .unwrap_or(1)
        .max(1)
}

/// How wide a page's lines are in a window `width` wide beside a sidebar
/// `sidebar` wide: what the lines are laid out across, the scrollbar beside
/// them left out.
pub fn test_jobs_page_width(sidebar: i32, width: u32) -> i32 {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let room = (width - (sidebar + 22) - 22).max(1);
    (room - scrollbar_width() - crate::SCROLLBAR_GRIP * 2).max(1)
}

/// Omit changing durations from reading names so identifiers stay stable across refreshes.
pub fn test_jobs_readings(layout: &TestJobsLayout) -> Vec<(Area, &'static str, String)> {
    let mut readings: Vec<(Area, &'static str, String)> = layout
        .tiles
        .iter()
        .map(|tile| {
            (
                tile.area,
                "text",
                panel_format(
                    "jobs.reading.tile",
                    &[("caption", &tile.caption), ("value", &tile.value)],
                ),
            )
        })
        .collect();
    let owned = |owner: &Owner, summary: &str| {
        if summary.is_empty() {
            owner.name.clone()
        } else {
            panel_format(
                "jobs.reading.owner",
                &[("owner", &owner.name), ("summary", summary)],
            )
        }
    };
    for (area, line) in &layout.lines {
        match line {
            TestJobsLine::FleetRun(run) => readings.push((
                *area,
                "list_item",
                match &run.state {
                    Some(state) => panel_format(
                        "jobs.reading.run_state",
                        &[
                            ("job", &run.name),
                            ("machine", &run.machine),
                            ("state", state),
                        ],
                    ),
                    None => panel_format(
                        "jobs.reading.run",
                        &[("job", &run.name), ("machine", &run.machine)],
                    ),
                },
            )),
            TestJobsLine::OwnerTitle(title) => {
                readings.push((*area, "text", owned(&title.owner, &title.summary)));
            }
            TestJobsLine::Card(card) => {
                let named = owned(&card.owner, &card_summary(card));
                readings.push((
                    *area,
                    "text",
                    match card.position {
                        Some(position) => panel_format(
                            "jobs.reading.card",
                            &[("position", &position.to_string()), ("owner", &named)],
                        ),
                        None => named,
                    },
                ));
            }
            TestJobsLine::Status(text) => readings.push((*area, "text", text.clone())),
            TestJobsLine::Cells(cells) => {
                // Where `render_cells` draws each cell.
                let inset = content_inset();
                let columns = cell_columns(area.width);
                let pitch = (area.width - 2 * inset) / i32::try_from(columns).unwrap_or(1).max(1);
                let height = metric(24);
                let middle = area.y + area.height / 2;
                for (index, cell) in cells.iter().enumerate() {
                    let place = Area {
                        x: area.x + inset + i32::try_from(index).unwrap_or(0) * pitch,
                        y: middle - height / 2,
                        width: (pitch - metric(6)).max(1),
                        height,
                    };
                    let name = match cell {
                        JobCell::More(count) => {
                            panel_format("p0451", &[("count", &count.to_string())])
                        }
                        JobCell::Job { job, state, .. } => {
                            let stands = match state {
                                CellState::Next => panel_text("fleet.legend.next"),
                                CellState::Ready => panel_text("p0443"),
                                CellState::After => panel_text("fleet.legend.not_ready"),
                                CellState::Elsewhere => panel_text("fleet.legend.no_machine"),
                                CellState::Unknown => "",
                            };
                            if stands.is_empty() {
                                job.clone()
                            } else {
                                panel_format(
                                    "jobs.reading.cell",
                                    &[("job", job), ("state", stands)],
                                )
                            }
                        }
                    };
                    readings.push((place, "list_item", name));
                }
            }
            _ => {}
        }
    }
    readings
}

#[allow(clippy::too_many_arguments)]
pub fn test_jobs_layout(
    panel: &TestJobsPanel,
    chat_title: &dyn Fn(&str) -> Option<String>,
    font: &Font,
    sidebar: i32,
    width: u32,
    height: u32,
    top: i32,
) -> TestJobsLayout {
    let body_room = test_jobs_page_width(sidebar, width);
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let x = sidebar + 22;
    let room = (width - x - 22).max(1);
    let snapshot = panel.snapshot.as_ref();

    let gap = metric(10);
    let tile_top = top + metric(46);
    let tile_height = metric(64);
    let specs = tiles(snapshot);
    let count = i32::try_from(specs.len()).unwrap_or(6);
    // The fleet scheduler's tiles stand in one row where each is wide enough
    // for a machine's load, and in two rows otherwise.
    let per_row = if count == 0 || (room - (count - 1) * gap) / count >= metric(FLEET_TILE_WIDTH) {
        count.max(1)
    } else {
        (count + 1) / 2
    };
    let tile_width = ((room - (per_row - 1) * gap) / per_row).max(1);
    let tiles = specs
        .into_iter()
        .enumerate()
        .map(
            |(
                index,
                TileSpec {
                    value,
                    caption,
                    attention,
                },
            )| {
                let index = i32::try_from(index).unwrap_or(0);
                TestJobsTile {
                    area: Area {
                        x: x + index % per_row * (tile_width + gap),
                        y: tile_top + index / per_row * (tile_height + gap),
                        width: tile_width,
                        height: tile_height,
                    },
                    value,
                    caption,
                    attention,
                }
            },
        )
        .collect::<Vec<_>>();
    let tile_rows = (count + per_row - 1) / per_row;
    let tiles_bottom = if tile_rows == 0 {
        tile_top - metric(16)
    } else {
        tile_top + tile_rows * tile_height + (tile_rows - 1) * gap
    };
    // The tabs' block: one row, or three where their names do not fit.
    let tab_height = metric(34);
    let tab_gap = metric(6);
    // Counts change the label, never the positions of the tabs. Where the
    // roomy tabs do not fit one row, tighter ones may, before they wrap.
    let preferred_with = |pad: i32, least: i32| -> Vec<i32> {
        TestJobsTab::ALL
            .iter()
            .map(|tab| {
                (text_width(font, tab.title(), test_jobs_text_size()).ceil() as i32 + metric(pad))
                    .max(metric(least))
            })
            .collect()
    };
    let gaps = tab_gap * (TestJobsTab::ALL.len() as i32 - 1);
    let fits = |widths: &[i32]| widths.iter().sum::<i32>() + gaps <= room;
    let mut preferred = preferred_with(84, 110);
    if !fits(&preferred) {
        let tight = preferred_with(44, 90);
        if fits(&tight) {
            preferred = tight;
        }
    }
    let wraps = !fits(&preferred);

    let mut buttons = Vec::new();
    let tab_top = tiles_bottom + metric(16);
    let column_width = ((room - tab_gap) / 2).max(1);
    let mut tab_x = x;
    for (index, tab) in TestJobsTab::ALL.into_iter().enumerate() {
        let tab_width = if wraps {
            column_width
        } else {
            preferred[index]
        };
        buttons.push((
            TestJobsAction::Tab(tab),
            Area {
                x: if wraps {
                    x + (index % 2) as i32 * (column_width + tab_gap)
                } else {
                    tab_x
                },
                y: tab_top
                    + if wraps {
                        (index / 2) as i32 * (tab_height + tab_gap)
                    } else {
                        0
                    },
                width: tab_width,
                height: tab_height,
            },
            tab_label(tab, panel),
        ));
        tab_x += tab_width + tab_gap;
    }
    let body_top = tab_top
        + if wraps {
            3 * tab_height + 2 * tab_gap
        } else {
            tab_height
        }
        + metric(14);
    let specs = table_columns(panel);
    let columns = column_edges(specs, x, body_room);
    let has_lines = if panel.tab.reads_catalog() {
        matches!(panel.catalog, Some(Ok(_)))
    } else {
        panel.snapshot.is_some()
    };
    let header = (!specs.is_empty() && has_lines).then_some(Area {
        x,
        y: body_top,
        width: body_room,
        height: metric(30),
    });
    if let Some(header) = header {
        for (spec, (left, right)) in specs.iter().zip(&columns) {
            let Some(order) = spec.sort else {
                continue;
            };
            buttons.push((
                order,
                Area {
                    x: *left,
                    y: header.y + metric(2),
                    width: (right - left - metric(6)).max(1),
                    height: header.height - metric(4),
                },
                panel_text(match order {
                    TestJobsAction::SortBy(TestJobsOrder::Name) => "sort.name",
                    TestJobsAction::SortBy(TestJobsOrder::Runs) => "sort.runs",
                    TestJobsAction::SortBy(TestJobsOrder::Longest) => "sort.time",
                    TestJobsAction::SortBy(TestJobsOrder::MostCpu) => "sort.cpus",
                    TestJobsAction::SortBy(TestJobsOrder::MostMemory) => "sort.memory",
                    TestJobsAction::SortBy(TestJobsOrder::MostDisk) => "sort.disk",
                    TestJobsAction::SortFilesBy(FileOrder::Path) => "sort.file",
                    TestJobsAction::SortFilesBy(FileOrder::Jobs) => "sort.file_jobs",
                    _ => unreachable!("table column has no sort caption"),
                })
                .to_owned(),
            ));
        }
    }
    let list_top = header.map_or(body_top, |header| header.y + header.height + metric(4));
    let list_bottom = (height - metric(16)).max(list_top + metric(28));
    let list = Area {
        x,
        y: list_top,
        width: body_room,
        height: list_bottom - list_top,
    };

    let all = test_jobs_lines(panel, chat_title, font, body_room);
    let heights: Vec<i32> = all.iter().map(TestJobsLine::height).collect();
    let (scroll, max_scroll) = clamp_scroll(&heights, list.height, panel.scroll);

    // Where every line stands at this scroll, the ones above the list
    // included, so a card cut by the list's top keeps its real shape.
    let mut tops = vec![0; all.len()];
    let mut y = list_top;
    for index in scroll..all.len() {
        tops[index] = y;
        y += heights[index];
    }
    let mut y = list_top;
    for index in (0..scroll).rev() {
        y -= heights[index];
        tops[index] = y;
    }
    let mut cards = Vec::new();
    let mut highlight = None;
    let mut index = 0;
    while index < all.len() {
        if all[index].in_card() {
            let start = index;
            while index < all.len() && all[index].in_card() {
                index += 1;
            }
            let bottom = tops[index - 1] + heights[index - 1];
            if bottom > list_top && tops[start] < list_bottom {
                let card = Area {
                    x,
                    y: tops[start],
                    width: body_room,
                    height: bottom - tops[start],
                };
                cards.push(card);
                let jumped_to = panel.highlighted.is_some_and(|job| {
                    all[start..index].iter().any(|line| {
                        matches!(line, TestJobsLine::DefinitionTitle(title) if title.job == job)
                    })
                });
                if jumped_to {
                    highlight = Some(card);
                }
            }
        } else {
            index += 1;
        }
    }

    let mut lines = Vec::new();
    for (index, line) in all.into_iter().enumerate().skip(scroll) {
        let area = Area {
            x,
            y: tops[index],
            width: body_room,
            height: heights[index],
        };
        if area.y + area.height > list_bottom {
            break;
        }
        if let Some((name, link, cell)) = owner_link_place(&line, &area, font) {
            let (row, since_ns) = link;
            buttons.push((
                TestJobsAction::Owner(OwnerLink {
                    row,
                    since_ns,
                    line: index,
                }),
                cell,
                name,
            ));
        }
        buttons.extend(catalog::line_buttons(&line, &area));
        match &line {
            TestJobsLine::Declared(job) => buttons.push((
                TestJobsAction::History(
                    crate::test_jobs::history::JobKey::of(&job.job),
                    HistoryAction::Toggle,
                ),
                area,
                job.job.clone(),
            )),
            TestJobsLine::History(line) => buttons.extend(history::buttons(line, &area, &list)),
            TestJobsLine::SchedulerLink(text, action) => {
                buttons.push((*action, area, text.clone()))
            }
            _ => {}
        }
        lines.push((area, line));
    }
    let page = lines.len().max(1);
    let total = heights.len();
    TestJobsLayout {
        tiles,
        buttons,
        header,
        columns,
        lines,
        cards,
        highlight,
        list,
        page,
        max_scroll,
        scrollbar: Scrollbar {
            x: x + room - scrollbar_width(),
            track_top: list_top,
            track_height: list.height,
            total: i64::try_from(total).unwrap_or(i64::MAX),
            visible: i64::try_from(total - max_scroll).unwrap_or(i64::MAX),
            offset: i64::try_from(scroll).unwrap_or(i64::MAX),
        },
    }
}

fn owner_link_place(
    line: &TestJobsLine,
    area: &Area,
    font: &Font,
) -> Option<(String, (u64, i64), Area)> {
    let (owner, left, room) = match line {
        TestJobsLine::Card(card) => {
            let left = card_name_left(area, card);
            (&card.owner, left, area.x + area.width / 2 - left)
        }
        TestJobsLine::OwnerTitle(title) => {
            let left = fleet::owner_title_name_left(area);
            (&title.owner, left, area.x + area.width / 2 - left)
        }
        _ => return None,
    };
    let link = owner.link?;
    let width = (text_width(font, &owner.name, test_jobs_text_size()).ceil() as i32)
        .min(room)
        .max(1);
    let pad = metric(4);
    Some((
        owner.name.clone(),
        link,
        Area {
            x: left - pad,
            y: area.y + metric(5),
            width: width + 2 * pad,
            height: area.height - metric(10),
        },
    ))
}

fn card_name_left(area: &Area, card: &CardLine) -> i32 {
    area.x
        + content_inset()
        + if card.position.is_some() {
            metric(46)
        } else {
            0
        }
}

fn text_color() -> Color {
    themed(|palette| palette.test_jobs.text)
}
fn muted_color() -> Color {
    themed(|palette| palette.test_jobs.muted)
}
fn link_color() -> Color {
    themed(|palette| palette.test_jobs.link)
}
fn surface_color() -> Color {
    themed(|palette| palette.test_jobs.surface)
}
fn raised_color() -> Color {
    themed(|palette| palette.test_jobs.raised)
}
fn track_color() -> Color {
    themed(|palette| palette.test_jobs.track)
}
fn running_color() -> Color {
    themed(|palette| palette.test_jobs.running)
}
fn overrun_color() -> Color {
    themed(|palette| palette.test_jobs.overrun)
}
fn failed_color() -> Color {
    themed(|palette| palette.test_jobs.failed)
}

fn kind_color(kind: &str) -> Color {
    match kind {
        "build" => themed(|palette| palette.test_jobs.kind_build),
        "tests" => themed(|palette| palette.test_jobs.kind_tests),
        "vm" => themed(|palette| palette.test_jobs.kind_vm),
        "check" => themed(|palette| palette.test_jobs.kind_check),
        "format" => themed(|palette| palette.test_jobs.kind_format),
        _ => themed(|palette| palette.test_jobs.kind_other),
    }
}

fn dot(canvas: &mut Canvas<'_>, center_x: i32, center_y: i32, radius: f32, color: Color) {
    let (cx, cy) = (center_x as f32, center_y as f32);
    let reach = radius.ceil() as i32 + 1;
    blend_shape(
        canvas,
        Area {
            x: center_x - reach,
            y: center_y - reach,
            width: reach * 2,
            height: reach * 2,
        },
        i32::MIN,
        i32::MAX,
        color,
        &[cx, cy, radius],
        |x, y| circle_distance(x, y, cx, cy, radius),
    );
}

fn kind_tag_width() -> i32 {
    metric(50)
}

/// A rounded tag naming a job's kind, in that kind's colour; how wide it was.
fn kind_tag(canvas: &mut Canvas<'_>, font: &Font, x: i32, middle: i32, kind: &str) -> i32 {
    let width = kind_tag_width();
    let height = metric(18);
    let color = kind_color(kind);
    rounded_rect(
        canvas,
        x,
        middle - height / 2,
        width,
        height,
        height / 2,
        mix_color(surface_color(), color, 0.28),
    );
    let size = themed_text(|typography| typography.test_jobs.tag);
    draw_centered_text(
        canvas,
        font,
        x + width / 2,
        middle + metric(4),
        &fit_text_prefix(font, kind, width - metric(6), size),
        size,
        mix_color(color, text_color(), 0.35),
    );
    width
}

/// A thin bar filled to `share` of its width.
#[allow(clippy::too_many_arguments)]
fn meter(
    canvas: &mut Canvas<'_>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    share: f32,
    color: Color,
) {
    if width <= 0 {
        return;
    }
    let filled = (width as f32 * share.clamp(0.0, 1.0)).round() as i32;
    skins::on(canvas).progress(
        Area {
            x,
            y,
            width,
            height,
        },
        if filled > 0 { filled.max(height) } else { 0 },
        &looks::test_jobs::meter(color, height),
    );
}

fn baseline(area: &Area) -> i32 {
    area.y + area.height / 2 + metric(5)
}

pub fn render_test_jobs(
    canvas: &mut Canvas<'_>,
    dimensions: (u32, u32),
    font: &Font,
    sidebar: i32,
    top: i32,
    panel: &TestJobsPanel,
    layout: &TestJobsLayout,
) {
    let (width, _) = dimensions;
    let room = (i32::try_from(width).unwrap_or(i32::MAX) - sidebar - 44).max(1);
    draw_text(
        canvas,
        font,
        sidebar + 22,
        top + metric(28),
        &fit_text_prefix(
            font,
            panel_text("p0441"),
            room,
            themed_text(|typography| typography.test_jobs.title),
        ),
        themed_text(|typography| typography.test_jobs.title),
        text_color(),
    );
    let size = test_jobs_text_size();

    for tile in &layout.tiles {
        let area = tile.area;
        skins::on(canvas).card(area, &looks::test_jobs::tile(), State::REST);
        let inner = (area.width - 2 * tile_inset()).max(1);
        let (value_size, value_baseline, caption_size, caption_baseline) =
            (tile_value_size(), metric(30), small_text_size(), metric(52));
        draw_text(
            canvas,
            font,
            area.x + tile_inset(),
            area.y + value_baseline,
            &fit_text_prefix(font, &tile.value, inner, value_size),
            value_size,
            text_color(),
        );
        draw_text(
            canvas,
            font,
            area.x + tile_inset(),
            area.y + caption_baseline,
            &fit_text_prefix(font, &tile.caption, inner, caption_size),
            caption_size,
            if tile.attention {
                themed(|palette| palette.sidebar.workspace_space_critical)
            } else {
                muted_color()
            },
        );
    }

    for (action, area, label) in &layout.buttons {
        match action {
            TestJobsAction::Tab(tab) => {
                let active = *tab == panel.tab;
                skins::on(canvas).tab(
                    *area,
                    &looks::test_jobs::tab(),
                    State::REST.selected(active),
                );
                draw_centered_text(
                    canvas,
                    font,
                    area.x + area.width / 2,
                    area.y + area.height / 2 + metric(5),
                    &fit_text_prefix(font, label, (area.width - 12).max(1), size),
                    size,
                    if active {
                        themed(|palette| palette.test_jobs.active_tab_label)
                    } else {
                        text_color()
                    },
                );
            }
            TestJobsAction::SortBy(_)
            | TestJobsAction::SchedulerDetail(_, _)
            | TestJobsAction::History(_, _)
            | TestJobsAction::Owner(_)
            | TestJobsAction::SortFilesBy(_)
            | TestJobsAction::File(_)
            | TestJobsAction::Definition(_) => {}
        }
    }

    if let Some(header) = layout.header {
        render_header(canvas, font, panel, layout, header);
    }

    if let Some(card) = layout.highlight {
        // The card a jump went to stands in a ring of the link colour.
        let ring = metric(2);
        rounded_rect_clipped(
            canvas,
            card.x - ring,
            card.y - ring,
            card.width + 2 * ring,
            card.height + 2 * ring,
            metric(10) + ring,
            link_color(),
            layout.list.y,
            layout.list.y + layout.list.height,
        );
    }
    for card in &layout.cards {
        skins::on(canvas)
            .rows(layout.list.y, layout.list.y + layout.list.height)
            .card(*card, &looks::test_jobs::card(), State::REST);
    }

    let mut stripe = false;
    for (area, line) in &layout.lines {
        match line {
            TestJobsLine::History(line) => history::render(canvas, font, area, line),
            TestJobsLine::SchedulerLink(text, _) => draw_text(
                canvas,
                font,
                area.x + content_inset(),
                baseline(area),
                &fit_text_prefix(
                    font,
                    text,
                    (area.width - 2 * content_inset()).max(1),
                    small_text_size(),
                ),
                small_text_size(),
                link_color(),
            ),
            TestJobsLine::Note(text) | TestJobsLine::Alert(text) => draw_text(
                canvas,
                font,
                area.x + content_inset(),
                baseline(area),
                &fit_text_prefix(font, text, (area.width - 2 * content_inset()).max(1), size),
                size,
                if matches!(line, TestJobsLine::Alert(_)) {
                    themed(|palette| palette.sidebar.workspace_space_critical)
                } else {
                    muted_color()
                },
            ),
            TestJobsLine::Gap => {}
            TestJobsLine::Declared(declared) => {
                if stripe {
                    rounded_rect(
                        canvas,
                        area.x,
                        area.y,
                        area.width,
                        area.height,
                        themed_radius(|shape| shape.test_jobs.stripe),
                        surface_color(),
                    );
                }
                stripe = !stripe;
                render_declared(canvas, font, &layout.columns, area, declared, panel.order);
            }
            TestJobsLine::Card(card) => render_card(canvas, font, area, card),
            TestJobsLine::Status(text) => draw_text(
                canvas,
                font,
                area.x + content_inset(),
                area.y + area.height / 2 + metric(4),
                &fit_text_prefix(
                    font,
                    text,
                    (area.width - 2 * content_inset()).max(1),
                    themed_text(|typography| typography.test_jobs.card_status),
                ),
                themed_text(|typography| typography.test_jobs.card_status),
                muted_color(),
            ),
            TestJobsLine::Cells(cells) => render_cells(canvas, font, area, cells),
            TestJobsLine::File(file) => {
                if !file.unfolded {
                    if stripe {
                        rounded_rect(
                            canvas,
                            area.x,
                            area.y,
                            area.width,
                            area.height,
                            themed_radius(|shape| shape.test_jobs.stripe),
                            surface_color(),
                        );
                    }
                    stripe = !stripe;
                }
                catalog::render_file(canvas, font, &layout.columns, area, file);
            }
            TestJobsLine::Heading(text) => catalog::render_heading(canvas, font, area, text),
            TestJobsLine::Chips(chips) => catalog::render_chips(canvas, font, area, chips),
            TestJobsLine::Kinds(kinds) => catalog::render_kinds(canvas, font, area, kinds),
            TestJobsLine::Section {
                kind,
                title,
                count,
                about,
            } => catalog::render_section(canvas, font, area, kind, title, *count, about),
            TestJobsLine::DefinitionTitle(title) => {
                catalog::render_definition_title(canvas, font, area, title);
            }
            TestJobsLine::Description(text) => catalog::render_text(
                canvas,
                font,
                area,
                text,
                themed(|palette| palette.test_jobs.description),
            ),
            TestJobsLine::Prose(text) => {
                catalog::render_text(canvas, font, area, text, muted_color())
            }
            TestJobsLine::Tags(tags) => catalog::render_tags(canvas, font, area, tags),
            TestJobsLine::Pad => {}
            TestJobsLine::Empty { title, detail } => {
                fleet::render_empty(canvas, font, area, title, detail);
            }
            TestJobsLine::OwnerTitle(title) => {
                // Each owner's rows start unstriped.
                stripe = false;
                fleet::render_owner_title(canvas, font, area, title);
            }
            TestJobsLine::FleetRun(run) => {
                if stripe {
                    rounded_rect(
                        canvas,
                        area.x,
                        area.y,
                        area.width,
                        area.height,
                        themed_radius(|shape| shape.test_jobs.stripe),
                        surface_color(),
                    );
                }
                stripe = !stripe;
                fleet::render_fleet_run(canvas, font, &layout.columns, area, run);
            }
            TestJobsLine::FleetLegend => fleet::render_legend(canvas, font, area),
        }
    }
    draw_scrollbar(canvas, layout.scrollbar);
}

fn render_header(
    canvas: &mut Canvas<'_>,
    font: &Font,
    panel: &TestJobsPanel,
    layout: &TestJobsLayout,
    header: Area,
) {
    let size = small_text_size();
    let specs = table_columns(panel);
    fill_rect(
        canvas,
        header.x,
        header.y + header.height - 1,
        header.width,
        1,
        track_color(),
    );
    let sorted_by = current_sort(panel);
    for (spec, (left, right)) in specs.iter().zip(&layout.columns) {
        let sorted = spec.sort.is_some() && spec.sort == sorted_by;
        let color = if sorted { link_color() } else { muted_color() };
        let cell_left = left + content_inset();
        let cell_room = (right - left - 2 * content_inset() - metric(12)).max(1);
        if cell_left >= header.x + header.width {
            continue;
        }
        let title = fit_text_prefix(font, panel_text(spec.title), cell_room, size);
        let title_width = text_width(font, &title, size).ceil() as i32;
        let title_left = if spec.right {
            right - content_inset() - title_width
        } else {
            cell_left
        };
        draw_text(
            canvas,
            font,
            title_left,
            baseline(&header),
            &title,
            size,
            color,
        );
        if sorted {
            // A small triangle pointing down, largest first, on the side of
            // the title away from its figures' edge.
            let half = metric(4) as f32;
            let x = if spec.right {
                (title_left - metric(6)) as f32 - half * 2.0
            } else {
                (title_left + title_width + metric(6)) as f32
            };
            let y = (header.y + header.height / 2) as f32;
            let corners = [
                (x, y - half / 2.0),
                (x + half * 2.0, y - half / 2.0),
                (x + half, y + half),
            ];
            blend_shape(
                canvas,
                Area {
                    x: x as i32 - 1,
                    y: (y - half) as i32 - 1,
                    width: (half * 2.0) as i32 + 3,
                    height: (half * 2.0) as i32 + 3,
                },
                i32::MIN,
                i32::MAX,
                color,
                &[x, y, half],
                |px, py| triangle_distance(px, py, corners),
            );
        }
    }
}

/// The red tag beside a Priority chat's name; how wide it was.
fn high_priority_tag(canvas: &mut Canvas<'_>, font: &Font, x: i32, middle: i32) -> i32 {
    owner_tag(
        canvas,
        font,
        (x, middle),
        panel_text("p0289"),
        mix_color(surface_color(), failed_color(), 0.35),
        themed(|palette| palette.test_jobs.high_priority_label),
    )
}

fn owner_tag_width(font: &Font, label: &str) -> i32 {
    let size = themed_text(|typography| typography.test_jobs.tag);
    text_width(font, label, size).ceil() as i32 + metric(14)
}

fn owner_tag(
    canvas: &mut Canvas<'_>,
    font: &Font,
    (x, middle): (i32, i32),
    label: &str,
    fill: Color,
    text: Color,
) -> i32 {
    let size = themed_text(|typography| typography.test_jobs.tag);
    let width = owner_tag_width(font, label);
    let height = metric(18);
    rounded_rect(
        canvas,
        x,
        middle - height / 2,
        width,
        height,
        height / 2,
        fill,
    );
    draw_centered_text(
        canvas,
        font,
        x + width / 2,
        middle + metric(4),
        label,
        size,
        text,
    );
    width
}

fn render_card(canvas: &mut Canvas<'_>, font: &Font, area: &Area, card: &CardLine) {
    let size = themed_text(|typography| typography.test_jobs.card_name);
    let middle = area.y + area.height / 2;
    let text = middle + metric(5);
    let inset = content_inset();
    if let Some(position) = card.position {
        let badge = metric(36);
        let height = metric(22);
        rounded_rect(
            canvas,
            area.x + inset,
            middle - height / 2,
            badge,
            height,
            height / 2,
            if position == 1 {
                themed(|palette| palette.test_jobs.first_place)
            } else {
                track_color()
            },
        );
        draw_centered_text(
            canvas,
            font,
            area.x + inset + badge / 2,
            middle + metric(4),
            &format!("#{position}"),
            small_text_size(),
            text_color(),
        );
    }
    // What it has running and waiting at the right, which the name and label
    // give way to.
    let small = small_text_size();
    let place = card_summary_place(font, area, card);
    let summary = place.text;
    let summary_left = place.right;
    let summary_width = text_width(font, &summary, small).ceil() as i32;
    draw_text_right_aligned(
        canvas,
        font,
        summary_left,
        text - metric(1),
        &summary,
        small,
        muted_color(),
    );
    let name_left = card_name_left(area, card);
    let name_room = (summary_left - summary_width - metric(16) - name_left).max(1);
    let name = fit_text_prefix(font, &card.owner.name, name_room.min(area.width / 2), size);
    draw_text(
        canvas,
        font,
        name_left,
        text,
        &name,
        size,
        if card.owner.link.is_some() {
            link_color()
        } else {
            text_color()
        },
    );
    let mut x = name_left + text_width(font, &name, size).ceil() as i32 + metric(10);
    let limit = name_left + name_room;
    if card.owner.high_priority && x + metric(70) < limit {
        high_priority_tag(canvas, font, x, middle);
        x += metric(78);
    }
    if !card.owner.label.is_empty() && x + metric(40) < limit {
        draw_text(
            canvas,
            font,
            x,
            text - metric(1),
            &fit_text_prefix(font, &card.owner.label, limit - x, small),
            small,
            muted_color(),
        );
    }
}

/// Where a card's summary stands: its text, fitted to the room the card
/// leaves it, and the right edge it is drawn against.
pub struct CardSummaryPlace {
    pub text: String,
    pub right: i32,
}

/// The summary of `card`, drawn in `area`: right of the owner's name, which
/// keeps a readable stretch, and fitted to that room.
pub fn card_summary_place(font: &Font, area: &Area, card: &CardLine) -> CardSummaryPlace {
    let right = area.x + area.width - content_inset();
    let room = (right - card_name_left(area, card) - metric(96)).max(0);
    let text = if room == 0 {
        String::new()
    } else {
        fit_text_prefix(font, &card_summary(card), room, small_text_size())
    };
    CardSummaryPlace { text, right }
}

/// A cell's fill, its text colour, and whether its kind mark is drawn full.
fn cell_colors(state: CellState) -> (Color, Color, bool) {
    match state {
        CellState::Next => (
            themed(|palette| palette.test_jobs.cell_next),
            text_color(),
            true,
        ),
        CellState::Ready => (raised_color(), text_color(), true),
        CellState::Unknown => (raised_color(), muted_color(), false),
        CellState::After => (
            themed(|palette| palette.test_jobs.cell_waiting),
            muted_color(),
            false,
        ),
        CellState::Elsewhere => (
            themed(|palette| palette.test_jobs.cell_elsewhere),
            themed(|palette| palette.test_jobs.cell_elsewhere_text),
            false,
        ),
    }
}

fn render_cells(canvas: &mut Canvas<'_>, font: &Font, area: &Area, cells: &[JobCell]) {
    let inset = content_inset();
    let columns = cell_columns(area.width);
    let pitch = (area.width - 2 * inset) / i32::try_from(columns).unwrap_or(1).max(1);
    let height = metric(24);
    let middle = area.y + area.height / 2;
    let size = themed_text(|typography| typography.test_jobs.cell);
    for (index, cell) in cells.iter().enumerate() {
        let x = area.x + inset + i32::try_from(index).unwrap_or(0) * pitch;
        let width = pitch - metric(6);
        match cell {
            JobCell::More(count) => {
                draw_text(
                    canvas,
                    font,
                    x + metric(8),
                    middle + metric(4),
                    &panel_format("p0451", &[("count", &format!("{}", count))]),
                    size,
                    muted_color(),
                );
            }
            JobCell::Job { job, kind, state } => {
                let (fill, text, solid) = cell_colors(*state);
                rounded_rect(
                    canvas,
                    x,
                    middle - height / 2,
                    width,
                    height,
                    metric(themed_radius(|shape| shape.test_jobs.cell)),
                    fill,
                );
                let color = kind_color(kind);
                // A job that cannot start yet is marked by a ring rather
                // than a full dot of its kind's colour.
                let mark_x = x + metric(12);
                dot(canvas, mark_x, middle, metric(4) as f32, color);
                if !solid {
                    dot(canvas, mark_x, middle, metric(2) as f32, fill);
                }
                let name_left = mark_x + metric(10);
                if *state == CellState::Next {
                    let next = panel_text("p0452");
                    let small = themed_text(|typography| typography.test_jobs.next_label);
                    draw_text_right_aligned(
                        canvas,
                        font,
                        x + width - metric(8),
                        middle + metric(4),
                        next,
                        small,
                        link_color(),
                    );
                }
                let reserve = match state {
                    CellState::Next => metric(40),
                    _ => metric(8),
                };
                draw_text(
                    canvas,
                    font,
                    name_left,
                    middle + metric(5),
                    &fit_text_prefix(font, job, (x + width - reserve - name_left).max(1), size),
                    size,
                    text,
                );
            }
        }
    }
}

fn render_declared(
    canvas: &mut Canvas<'_>,
    font: &Font,
    columns: &[(i32, i32)],
    area: &Area,
    line: &DeclaredLine,
    order: TestJobsOrder,
) {
    let size = test_jobs_text_size();
    let text = baseline(area);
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
        text,
        &fit_text_prefix(
            font,
            &format!("{} {}", if line.expanded { "▾" } else { "▸" }, line.job),
            (right - name_left - inset).max(1),
            size,
        ),
        size,
        text_color(),
    );
    let figures = declared_figures(line);
    let sorted = [
        TestJobsOrder::Longest,
        TestJobsOrder::MostCpu,
        TestJobsOrder::MostMemory,
        TestJobsOrder::MostDisk,
    ];
    for (index, (figure, &(left, right))) in figures.iter().zip(columns.iter().skip(1)).enumerate()
    {
        if left >= edge {
            break;
        }
        let room = (right - left - 2 * inset).max(1);
        let fitted = fit_text_prefix(font, figure, room, size);
        let muted = line.measured.is_none();
        let color = if muted { muted_color() } else { text_color() };
        if index == 0 {
            draw_text_right_aligned(canvas, font, right - inset, text, &fitted, size, color);
            continue;
        }
        let bar_index = index - 1;
        let shown_text_y = if line.shares[bar_index].is_some() {
            middle + metric(2)
        } else {
            text
        };
        draw_text(
            canvas,
            font,
            left + inset,
            shown_text_y,
            &fitted,
            size,
            color,
        );
        if let Some(share) = line.shares[bar_index] {
            meter(
                canvas,
                left + inset,
                area.y + area.height - metric(8),
                room,
                metric(3),
                share,
                if order == sorted[bar_index] {
                    link_color()
                } else {
                    themed(|palette| palette.test_jobs.meter)
                },
            );
        }
    }
}

/// What Test Jobs' half of its row says: its whole name where the sidebar is
/// wide enough, then a shortened name, then its initials, so a narrow sidebar
/// still names the button instead of cutting the name off mid-word.
pub fn test_jobs_button_label(font: &Font, room: i32) -> &'static str {
    sidebar_button_label(
        font,
        room,
        &[
            panel_text("p0441"),
            panel_text("sidebar.test_jobs.short"),
            panel_text("sidebar.test_jobs.initials"),
        ],
    )
}

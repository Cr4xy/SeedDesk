//! What the window knows, and what using it does.
//!
//! Nothing in here needs a compositor. The state is plain values, every gesture
//! is a method that answers whether the window has to be painted again, and the
//! process table is the same ordered list the painter walks and the hit test
//! reads — so a test can click a column heading, watch the rows reorder, select
//! one, and end it, without a screen anywhere.
//!
//! Three decisions in here are worth knowing before reading the rest:
//!
//! - **A selection is a process or an app, not a row.** The list is read again
//!   every second and reordered by whatever column is sorted, so a selected row
//!   index would quietly become a different process between one frame and the
//!   next — and the button under the list ends whatever is selected. A
//!   [`RowId`] is what is remembered, and it is looked up again each time. It
//!   keeps an app's own row apart from the process heading the app, whose
//!   number both carry.
//! - **Ending a task always asks first.** The button arms a question rather
//!   than a signal. Windows has always asked, and the reason is the same here:
//!   the row under the pointer moves once a second. The question remembers the
//!   process's start time too, so reusing its number cannot redirect the answer.
//! - **A right click's menu belongs to the process it opened on.** It keeps
//!   that process's number and start time, so a choice made a second later,
//!   with the list reordered under it, still reaches the same process, and a
//!   process that ended meanwhile takes its menu with it. What it offers of
//!   **Dedicated cores** is what SeedDesk said when the menu opened: how many
//!   the process has, and how many it could have.
//! - **This window takes no historical measurement of the machine.** Every
//!   performance graph, the CPU and memory graphs' process attribution, and
//!   every machine-wide figure on the Performance page come from the background
//!   measurement in [`crate::record`]. That is why a newly opened window can
//!   explain a spike from while it was closed. The window reads only its live
//!   Processes-page table for itself, along with the current process and thread
//!   counts; what each process uses of the graphics adapter comes from the
//!   measurement's newest reading.

use seeddesk_app_drawing::widget_source;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::text::Align;
use seeddesk_app_services::localtime::TimeZone;
use seeddesk_app_ui::combobox::{self, Combobox};
use seeddesk_app_widgets::scroll_view::ScrollView;
use seeddesk_app_widgets::status_line::{Status, Words};
use seeddesk_app_widgets::table::{self, Part, Widths};
use seeddesk_app_widgets::tabs;
use seeddesk_ui::{ButtonInteraction, ButtonState, StableList, TextFieldKey, TextFieldModifiers};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use crate::disks;
use crate::disks::Disk;
use crate::ending::{self, Danger, Ending, Suspension};
use crate::geom::{whole_pixel, Rect};
use crate::layout;
use crate::locale;
use crate::preferences::{Change, Preferences};
use crate::priority::{Cores, Priority};
#[cfg(test)]
use crate::record::Record;
use crate::record::{self, HistoricalProcess, Sample};
#[cfg(test)]
use crate::stalls::Record as StallRecord;
use crate::stalls::{Clearing, Row as StallRow, RowKey};
#[cfg(test)]
use crate::system::Monitor;
use crate::system::{Machine, ProcessNetwork, ProcessReading, Reading};
use crate::text::Text;
use crate::theme;
use crate::titles::Titles;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_ui::search::Query;
use seeddesk_app_widgets::field::SearchField;

mod arrangement;
mod columns;
mod machine_choice;
mod timeline;
pub use arrangement::{Arrangement, RowId, Shape};
pub(crate) use columns::COLUMN_MINIMUM;
pub use columns::{default_columns, sort_among, Column, ColumnChoice, ColumnMenu, Shown};
pub use machine_choice::{AddMachine, AddPart, Marker};
use seeddesk_app_widgets::outline::{self, Branch};
pub use timeline::{TimeWindow, Timeline};

/// Consecutive missed readings tolerated before reporting a measurement as not running; avoids
/// false errors while a newly started recorder publishes its first reading or two.
pub const MISSING_READINGS: u8 = 4;

/// How long a message stays up for after it appears. A refusal has to be
/// readable, and the status bar it stands in is redrawn with every reading,
/// once a second, so this is eight of them.
const NOTICE_LIFE: Duration = Duration::from_secs(8);

/// How many seconds the recorder's newest reading and the figures beside it may
/// be apart and still describe the same moment.
const GRAPHICS_AGE: u64 = 5;

pub const WHEEL_ROWS: usize = 3;

/// How many individual processes a graph's hover legend names before rolling
/// the rest up into one line.
pub const PROCESS_LEGEND_LIMIT: usize = record::PROCESS_SAMPLE_LIMIT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Processes,
    Performance,
    Stalls,
}

/// Which per-process measurement a historical graph column explains while the
/// pointer is over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessMetric {
    Cpu,
    Memory,
    Gpu,
    Vram,
    Network,
    /// The disk the disk graph is drawing. No process is recorded with it:
    /// its legend explains the disk's own figures for that second.
    Disk,
    /// Time everything waited on disks, which belongs to the whole machine.
    DiskWait,
}

impl ProcessMetric {
    pub const ALL: [Self; 7] = [
        Self::Cpu,
        Self::Memory,
        Self::Gpu,
        Self::Vram,
        Self::Network,
        Self::Disk,
        Self::DiskWait,
    ];

    pub fn title(self) -> &'static str {
        locale::text(match self {
            Self::Cpu => "CPU usage",
            Self::Memory => "Physical memory",
            Self::Gpu => "GPU usage",
            Self::Vram => "Graphics memory",
            Self::Network => "Network traffic",
            Self::Disk => "Disk activity",
            Self::DiskWait => "Waiting on disks",
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskChoice {
    /// Whichever disk was busiest over the last minute, followed as that
    /// changes. [`crate::disks::busiest`] says how it is decided.
    #[default]
    MostBusy,
    /// One disk, by the kernel's name for it.
    Disk(String),
}

/// One recorded reading of one graph, which its breakdown explains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistorySelection {
    pub metric: ProcessMetric,
    /// When the reading was taken, which stays its own while others arrive.
    pub taken: u64,
    /// When the first and the last reading of its column were taken, where the
    /// column stands for several and this one is the highest of them.
    pub among: Option<(u64, u64)>,
}

impl HistorySelection {
    #[cfg(test)]
    pub const fn at(metric: ProcessMetric, taken: u64) -> Self {
        Self {
            metric,
            taken,
            among: None,
        }
    }
}

/// A breakdown the person pinned by pressing its column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pinned {
    selection: HistorySelection,
    /// How far along its graph the column stood then, in pixels: the box stays
    /// beside that place while the column moves on, so its text holds still
    /// under the pointer that is selecting it.
    along: i32,
}

/// What the window goes on showing while the person holds the view still.
struct Frozen {
    /// When the view was frozen, by the window's clock.
    at: u64,
    /// The readings the graphs show, apart from those still being recorded.
    samples: VecDeque<Arc<Sample>>,
    measuring: bool,
    /// The newest reading that came in since, which resuming shows at once.
    latest: Option<Live>,
}

/// The part of a reading that the window shows as figures and rows.
struct Live {
    /// Nothing where the recorder has gone quiet: what it said last stays.
    machine: Option<Machine>,
    busiest: Option<usize>,
    table: Option<crate::system::ProcessTable>,
    stalls: Option<Vec<StallRow>>,
}

/// Hours of readings are thousands of them with dozens of processes each, and
/// whoever lets go of one last takes it apart: never the window's own thread.
pub(crate) fn retire_samples(samples: VecDeque<Arc<Sample>>) {
    if !samples.is_empty() {
        seeddesk_app_storage::owned_work::retire(samples);
    }
}

impl Tab {
    pub const ALL: [Self; 3] = [Self::Processes, Self::Performance, Self::Stalls];

    pub const fn index(self) -> usize {
        match self {
            Self::Processes => 0,
            Self::Performance => 1,
            Self::Stalls => 2,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Processes => crate::locale::text("Processes"),
            Self::Performance => crate::locale::text("Performance"),
            Self::Stalls => crate::locale::text("Frame stalls"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StallColumn {
    Component,
    LastStall,
    Occurrences,
    P99,
    WorstFrame,
    Diagnosis,
    FrameSite,
}

impl StallColumn {
    pub const ALL: [Self; layout::STALL_COLUMNS] = [
        Self::Component,
        Self::LastStall,
        Self::Occurrences,
        Self::P99,
        Self::WorstFrame,
        Self::Diagnosis,
        Self::FrameSite,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Component => crate::locale::text("Component"),
            Self::LastStall => crate::locale::text("Last stall"),
            Self::Occurrences => crate::locale::text("Missed / frames"),
            Self::P99 => crate::locale::text("P99 frame"),
            Self::WorstFrame => crate::locale::text("Worst / target"),
            Self::Diagnosis => crate::locale::text("Worst-frame diagnosis"),
            Self::FrameSite => crate::locale::text("Site / process"),
        }
    }

    /// The column as the shared table lays it out: the component's name
    /// takes what the figures leave, and the words of the diagnosis and the
    /// site are read from the left like it.
    pub fn spec(self) -> table::Column<'static> {
        let column = match self {
            Self::Component => table::Column::fill(self.title(), 130),
            Self::LastStall => table::Column::fixed(self.title(), 140, FIGURE_MINIMUM),
            Self::Occurrences => table::Column::fixed(self.title(), 125, FIGURE_MINIMUM),
            Self::P99 => table::Column::fixed(self.title(), 75, FIGURE_MINIMUM),
            Self::WorstFrame => table::Column::fixed(self.title(), 115, FIGURE_MINIMUM),
            Self::Diagnosis => {
                table::Column::fixed(self.title(), 310, FIGURE_MINIMUM).aligned(Align::Left)
            }
            Self::FrameSite => {
                table::Column::fixed(self.title(), 130, FIGURE_MINIMUM).aligned(Align::Left)
            }
        };
        column.unsorted()
    }
}

pub(crate) const FIGURE_MINIMUM: i32 = 42;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageColumn {
    Drive,
    LifetimeWrites,
    RatedLifeLeft,
    WritesPerPoweredDay,
    AtLifetimeRate,
    SpareLeft,
    Temperature,
    Status,
}

impl StorageColumn {
    pub const ALL: [Self; layout::STORAGE_COLUMNS] = [
        Self::Drive,
        Self::LifetimeWrites,
        Self::RatedLifeLeft,
        Self::WritesPerPoweredDay,
        Self::AtLifetimeRate,
        Self::SpareLeft,
        Self::Temperature,
        Self::Status,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Drive => crate::locale::text("Drive"),
            Self::LifetimeWrites => crate::locale::text("Lifetime writes"),
            Self::RatedLifeLeft => crate::locale::text("Rated life left"),
            Self::WritesPerPoweredDay => crate::locale::text("Writes / powered day"),
            Self::AtLifetimeRate => crate::locale::text("At lifetime rate"),
            Self::SpareLeft => crate::locale::text("Spare left"),
            Self::Temperature => crate::locale::text("Temperature"),
            Self::Status => crate::locale::text("Status"),
        }
    }
}

pub type Sort = table::Sort<Column>;

pub const BUSIEST_FIRST: Sort = Sort::new(Column::Cpu, false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Page(Tab),
    Heading(Column),
    ColumnDivider(usize),
    Row(RowId),
    Filter,
    ScrollThumb,
    ScrollTrack,
    StorageScrollbar,
    StallScrollbar,
    /// The Performance page's own scrollbar, beside the page.
    PageScrollbar,
    DiskChooser,
    /// One option of its open list: 0 is crate::locale::text("Most busy"), then one per disk.
    DiskOption(usize),
    FindWindow,
    EndTask,
    /// One row of the Frame stalls table, by its place. A press selects what
    /// the row is about as it begins, and holds nothing.
    StallRow(usize),
    CopyDiagnosis,
    JumpToProcess,
    ClearStalls,
    MachineChooser,
    /// One option of its open list, in [`App::machine_options`]'s order.
    MachineOption(usize),
    Adding(AddPart),
    /// The line beside the machine picker, where it offers the history
    /// service or another try at a machine that cannot be reached.
    Marker(Marker),

    MenuItem(MenuItem),
    /// One choice of the menu that shows and hides columns.
    ColumnChoice(ColumnChoice),
    Arrangement(Arrangement),
    TimeWindow(TimeWindow),
    /// Holds the view still, or lets it follow the machine again.
    Freeze,
    /// The arrow before a branch of the list, by the row heading it.
    Disclosure(RowId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuItem {
    Priority(Priority),
    /// Opens the list of how many cores to give the process of its own.
    DedicatedCores,
    Cores(u8),
    /// The first choice of that list for a process that has cores of its own.
    GiveBackCores,
    Pause,
    Resume,
    CopyName,
    CopyPid,
    CopyCommand,
    EndTask,
    EndBranch,
}

impl MenuItem {
    /// Every choice of the menu itself, in the order it lists them. The
    /// choices of how many cores are in the list **Dedicated cores** opens, and
    /// [`ProcessMenu::items`] says which of these one menu has.
    pub const ALL: [Self; 11] = [
        Self::DedicatedCores,
        Self::Priority(Priority::High),
        Self::Priority(Priority::Normal),
        Self::Priority(Priority::Low),
        Self::Pause,
        Self::Resume,
        Self::CopyName,
        Self::CopyPid,
        Self::CopyCommand,
        Self::EndTask,
        Self::EndBranch,
    ];

    pub fn label(self) -> Cow<'static, str> {
        match self {
            Self::Priority(priority) => Cow::Borrowed(priority.label()),
            Self::DedicatedCores => Cow::Borrowed(crate::locale::text("Dedicated cores")),
            Self::Cores(1) => Cow::Borrowed(crate::locale::text("1 core")),
            Self::Cores(count) => Cow::Owned(crate::locale::message(
                "{count} cores",
                &[("count", &(count).to_string())],
            )),
            Self::GiveBackCores => Cow::Borrowed(crate::locale::text("Give back dedicated cores")),
            Self::CopyName => Cow::Borrowed(crate::locale::text("Copy name")),
            Self::CopyPid => Cow::Borrowed(crate::locale::text("Copy PID")),
            Self::CopyCommand => Cow::Borrowed(crate::locale::text("Copy command")),
            Self::Pause => Cow::Borrowed(crate::locale::text("Pause")),
            Self::Resume => Cow::Borrowed(crate::locale::text("Resume")),
            // The dots say that a question comes before anything is ended.
            Self::EndTask => Cow::Borrowed(crate::locale::text("End task…")),
            Self::EndBranch => {
                Cow::Borrowed(crate::locale::text("End with everything it started…"))
            }
        }
    }

    pub fn caveat(self) -> &'static str {
        match self {
            Self::Pause => {
                crate::locale::text("Keeps its memory, files and locks; work waiting on it stalls.")
            }
            Self::Resume => crate::locale::text("Lets a stopped process run again."),
            Self::Priority(_)
            | Self::DedicatedCores
            | Self::Cores(_)
            | Self::GiveBackCores
            | Self::CopyName
            | Self::CopyPid
            | Self::CopyCommand
            | Self::EndTask
            | Self::EndBranch => "",
        }
    }

    /// Whether a line sets this choice apart from the ones above it: pausing,
    /// copying and ending a task are each a different kind of thing to do than
    /// reprioritising it.
    pub const fn starts_group(self) -> bool {
        matches!(self, Self::Pause | Self::CopyName | Self::EndTask)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessMenu {
    /// The row it was opened on. `pid` and `start_ticks` are that process, or
    /// the one heading that app.
    pub row: RowId,
    pub pid: i32,
    pub start_ticks: u64,
    pub name: String,
    pub command: String,
    /// Whether the process is another machine's, which is only watched: what
    /// its row says can be copied, and nothing done to it.
    pub remote: bool,
    /// Whether the process heading an app started all of the app, so that
    /// cores given to it are the whole app's.
    pub heads_everything: bool,
    /// Where it was opened: its top left corner, unless an edge of the window
    /// is in the way.
    pub anchor: (i32, i32),
    /// The choice the keys walk and the pointer lights, by its place in
    /// [`Self::items`].
    pub highlighted: Option<usize>,
    pub scroll: seeddesk_app_widgets::menu::Viewport,
    pub cores: CoresOffer,
    pub cores_open: bool,
    pub cores_highlighted: Option<usize>,
    pub core_scroll: seeddesk_app_widgets::menu::Viewport,
    /// The exact process **Pause** and **Resume** act on, frozen when the
    /// menu opened: a later reading, filter or selection never retargets it.
    pub suspension: Option<SuspensionTarget>,
    /// The process and everything under it in the list's branches, as they
    /// stood when the menu opened, which **End with everything it
    /// started…** asks about.
    pub branch: Vec<(i32, u64)>,
}

impl ProcessMenu {
    /// The choices this menu has, in the order it lists them. A priority and a
    /// pause are one process's, so an app's own row has neither.
    pub fn items(&self) -> Vec<MenuItem> {
        let app = matches!(self.row, RowId::App(_));
        MenuItem::ALL
            .into_iter()
            .filter(|item| match item {
                MenuItem::CopyName | MenuItem::CopyCommand => true,
                MenuItem::CopyPid => !app,
                MenuItem::EndTask => !self.remote,
                MenuItem::DedicatedCores => !self.remote && (!app || self.heads_everything),
                _ => !self.remote && !app,
            })
            .collect()
    }

    fn item(&self, place: Option<usize>) -> Option<MenuItem> {
        self.items().get(place?).copied()
    }

    fn place(&self, item: MenuItem) -> Option<usize> {
        self.items().iter().position(|each| *each == item)
    }

    /// The choices of the list **Dedicated cores** opens. Giving back comes
    /// first, where there is anything to give back.
    pub fn core_choices(&self) -> Vec<MenuItem> {
        match self.cores {
            CoresOffer::Offered(Cores { held, most }) => (held > 0)
                .then_some(MenuItem::GiveBackCores)
                .into_iter()
                .chain((1..=most).map(MenuItem::Cores))
                .collect(),
            CoresOffer::Asking | CoresOffer::Refused(_) => Vec::new(),
        }
    }

    /// The choice the keys start from in that list: the one the process has
    /// now, so a stray Enter changes nothing.
    fn first_core_choice(&self) -> Option<usize> {
        let choices = self.core_choices();
        let held = MenuItem::Cores(self.cores_held());
        choices
            .iter()
            .position(|each| *each == held)
            .or_else(|| (!choices.is_empty()).then_some(0))
    }

    pub fn cores_note(&self) -> Option<Cow<'_, str>> {
        match &self.cores {
            CoresOffer::Asking => Some(Cow::Borrowed(crate::locale::text("Asking SeedDesk…"))),
            CoresOffer::Offered(Cores { most: 0, .. }) => {
                Some(Cow::Borrowed(crate::locale::text("No cores are free.")))
            }
            CoresOffer::Offered(_) => None,
            CoresOffer::Refused(reason) => Some(Cow::Owned(crate::locale::owned_error(reason))),
        }
    }

    pub const fn cores_held(&self) -> u8 {
        match self.cores {
            CoresOffer::Offered(Cores { held, .. }) => held,
            CoresOffer::Asking | CoresOffer::Refused(_) => 0,
        }
    }
}

type MenuList<'a> = (
    &'a mut seeddesk_app_widgets::menu::Viewport,
    &'a seeddesk_app_widgets::menu::Placed,
    &'a [seeddesk_app_widgets::menu::Row<MenuItem>],
);

impl ProcessMenu {
    /// How far each list of the menu is scrolled, with the list as it is laid
    /// out: the list of cores, which stands in front where it is open, then
    /// the menu itself.
    fn lists<'a>(&'a mut self, placed: &'a layout::ProcessMenu) -> [Option<MenuList<'a>>; 2] {
        let Self {
            scroll,
            core_scroll,
            ..
        } = self;
        [
            placed
                .cores
                .as_ref()
                .map(|list| (core_scroll, &list.placed, list.rows.as_slice())),
            Some((scroll, &placed.placed, placed.rows.as_slice())),
        ]
    }

    fn scrollbar_held(&self) -> bool {
        self.scroll.held() || self.core_scroll.held()
    }
}

/// What the pointer over the open menu lights: the choice under it, and the
/// list of how many cores while the pointer is on **Dedicated cores** or in
/// that list. Another choice of the menu closes the list again.
fn menu_hovered(menu: &mut ProcessMenu, hovered: Option<Control>) {
    let dedicated = menu.place(MenuItem::DedicatedCores);
    match hovered {
        Some(Control::MenuItem(item @ (MenuItem::Cores(_) | MenuItem::GiveBackCores))) => {
            menu.highlighted = dedicated;
            menu.cores_open = true;
            menu.cores_highlighted = menu.core_choices().iter().position(|each| *each == item);
        }
        Some(Control::MenuItem(item)) => {
            menu.highlighted = menu.place(item);
            let opens = item == MenuItem::DedicatedCores;
            if opens != menu.cores_open {
                menu.cores_highlighted = None;
                menu.core_scroll.reset();
            }
            menu.cores_open = opens;
        }
        // Off every choice the light goes out, but an open list stays open
        // and keeps **Dedicated cores** lit, so the way to it is not lost.
        _ => {
            if !menu.cores_open {
                menu.highlighted = None;
            }
            menu.cores_highlighted = None;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoresOffer {
    Asking,
    Offered(Cores),
    Refused(crate::locale::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheduling {
    Priority(Priority),
    /// This many whole cores of its own, and high priority on them.
    DedicatedCores(u8),
}

impl Scheduling {
    pub fn message(self) -> seeddesk_app_services::regional::OwnedMessage {
        match self {
            Self::Priority(Priority::High) => crate::locale::owned("high priority", &[], None),
            Self::Priority(Priority::Normal) => crate::locale::owned("normal priority", &[], None),
            Self::Priority(Priority::Low) => crate::locale::owned("low priority", &[], None),
            Self::DedicatedCores(1) => crate::locale::owned("a dedicated core", &[], None),
            Self::DedicatedCores(count) => crate::locale::owned(
                "{count} dedicated cores",
                &[("count", &count.to_string())],
                None,
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriorityChange {
    pub pid: i32,
    pub start_ticks: u64,
    pub name: String,
    pub scheduling: Scheduling,
    /// Whether the process has cores of its own, which a priority gives back.
    pub gives_back_cores: bool,
}

/// One process the question was answered to end, which the event loop carries
/// out on the scheduling lane: which process it is gets checked first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessEnd {
    pub pid: i32,
    pub start_ticks: u64,
    pub name: String,
    pub ending: Ending,
}

/// A whole branch the question was answered to end, which the event loop
/// carries out on the scheduling lane: a branch can be hundreds of processes,
/// and each is checked before it is signalled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchEnd {
    pub pid: i32,
    pub start_ticks: u64,
    pub name: String,
    pub members: Vec<(i32, u64)>,
    pub ending: Ending,
}

/// Capture on press/menu opening, not by looking up the selected PID after a
/// refresh. A remembered paused target remains available when filtered out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuspensionTarget {
    pub pid: i32,
    pub start_ticks: u64,
    pub name: String,
    /// Sampled hint for the menu; the worker checks live state.
    pub state: crate::system::State,
}

/// Retired command identities are never reused during this window's lifetime.
const FIRST_RESUME_COMMAND: u32 = 0x4000_0000;

impl SuspensionTarget {
    pub const fn identity(&self) -> (i32, u64) {
        (self.pid, self.start_ticks)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuspensionChange {
    pub target: SuspensionTarget,
    pub action: Suspension,
}

/// What one answer ends: all of what the row stands for or its one process,
/// and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndAnswer {
    pub whole: bool,
    pub ending: Ending,
}

pub type EndQuestionView = seeddesk_app_documents::document::question::Question<Option<EndAnswer>>;

/// What a question before ending something offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asks {
    /// One process, and what goes with it. `row` counts the processes of the
    /// row it was asked on where those cannot be ended together, and is one
    /// for an ordinary row.
    One { danger: Option<Danger>, row: usize },
    /// The process and everything under it, and nothing less.
    Together { others: usize },
    /// Everything the row stands for, or its one process.
    Either { processes: usize },
}

#[derive(Clone, Debug)]
pub struct Question {
    pub pid: i32,
    pub start_ticks: u64,
    /// What the row is called, which for an app is not what its one process is
    /// called.
    pub name: String,
    pub process: String,
    pub asks: Asks,
    /// Every process the answer for the whole ends, each before those it
    /// started; empty when there is no such answer.
    pub branch: Vec<(i32, u64)>,
    pub view: EndQuestionView,
}

impl Question {
    /// Whether the question is about the process `process`.
    fn concerns(&self, process: (i32, u64)) -> bool {
        process == (self.pid, self.start_ticks)
            || matches!(self.asks, Asks::Either { .. }) && self.branch.contains(&process)
    }
}

/// The process rows retained with one historical graph sample, ranked for the
/// graph being inspected.
pub struct ProcessBreakdown<'a> {
    pub sample: &'a Sample,
    pub rows: Vec<&'a HistoricalProcess>,
    pub remaining: usize,
    /// Adapter traffic unmatched to any running or just-finished cgroup workload; kept separate
    /// because protocol overhead, forwarded packets, inaccessible groups, and map pressure carry no
    /// truthful process identity.
    pub unassigned_network: Option<ProcessNetwork>,
    /// Whether this sample actually carried process attribution. Old or
    /// damaged history still draws its truthful machine total, but must not be
    /// explained using a different moment's process table.
    pub recorded: bool,
}

/// One key, as every repository window understands it. F5 measures again
/// at once; F2 means nothing here.
pub use seeddesk_app_widgets::keys::Key;

/// Snapshot of visible text that depends purely on wall-clock passage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VisibleClockState {
    measurement_stale: bool,
    hovered_history_ago: Option<String>,
    storage_freshness_day: Option<String>,
}

pub struct App {
    pub text: Text,
    /// The reader's wall-clock zone, captured once so every launch time in one
    /// window is written consistently.
    pub(crate) time_zone: TimeZone,
    pub width: i32,
    pub height: i32,
    pub tab: Tab,
    #[cfg(test)]
    test_worker: Option<crate::worker::Reader>,
    pub reading: Reading,
    /// The processes to show, filtered and in the sorted order. This is the one
    /// list the painter, the hit test, and the keyboard all walk. A row that
    /// stands for a closed branch carries the whole branch's figures.
    pub view: Vec<ProcessReading>,
    /// How each row of `view` stands in its outline, row for row.
    pub shapes: Vec<Shape>,
    pub arrangement: Arrangement,
    opened: arrangement::Opened,
    /// A branch the question was answered to end, until the event loop takes
    /// it, and the one being ended.
    branch_end_request: Option<(u64, BranchEnd)>,
    branch_end_active: Option<u64>,
    branch_end_epoch: u64,
    /// The one process the question was answered to end, until the event loop
    /// takes it, and every one whose end is still unanswered.
    end_request: Option<(u64, ProcessEnd)>,
    end_active: BTreeMap<(i32, u64), u64>,
    end_epoch: u64,
    /// This window's own process, which the question before ending it or
    /// anything it runs on warns about.
    pub own_pid: i32,
    /// What the catalog calls each app, once the desktop has said.
    titles: Titles,
    copy_request: Option<String>,
    pub filter: SearchField,
    pub sort: Sort,
    pub selected: Option<RowId>,
    /// How far the process list is scrolled, counted in rows of `view`.
    pub scroll: ScrollView,
    pub storage_scroll: ScrollView,
    /// How far the whole Performance page is scrolled, in pixels: a window
    /// too short for every reading shows the rest further down.
    pub performance_scroll: ScrollView,
    /// Whether the keys move the SSD table's rows rather than the page.
    pub storage_focused: bool,
    disk_wheel: ScrollView,
    wheel_target: Option<(Tab, bool)>,
    pub stall_scroll: ScrollView,
    pub stall_findings: Vec<StallRow>,
    /// Holds the rows where they are while the pointer is over them: they
    /// change order less often than a person gets used to.
    stall_list: StableList<Vec<StallRow>>,
    pub selected_stall: Option<RowKey>,
    pub pointer: Option<(i32, i32)>,
    pub buttons: ButtonInteraction<Control>,
    /// The widths a person gave the process columns by dragging the lines
    /// between their headings. The name stays the column that fills.
    pub widths: Widths,
    process_base: Vec<table::Column<'static>>,
    /// The columns the list shows, in their order.
    pub columns: Vec<Column>,
    pub column_reorder: seeddesk_app_widgets::reorder::Reorder,
    pub question: Option<Question>,
    pub menu: Option<ProcessMenu>,
    pub column_menu: Option<ColumnMenu>,
    /// The other machines the person added, in the order they added them.
    pub machines: Vec<String>,
    /// The machine this window shows: this one, or another by its SSH alias.
    pub machine: Option<String>,
    /// How the machine shown is reached, as the last reading said, when it is
    /// not this one.
    pub remote: Option<crate::worker::RemoteView>,
    machines_request: crate::worker::MachinesRequest,
    pub machine_chooser: Combobox,
    /// A saved remote machine waiting for the initial machine list to finish
    /// loading before we know whether it is still on the person's list.
    pending_startup_machine: Option<machine_choice::PendingStartupMachine>,
    pub adding: Option<AddMachine>,
    /// The machine whose history service installer SeedTerm is to open with,
    /// until the next reading takes the request.
    install_request: Option<String>,
    /// Whether the person asked for another connection to the machine shown,
    /// until the next reading takes the request.
    retry_request: bool,
    priority_request: Option<PriorityChange>,
    /// The process whose cores a menu that just opened asks SeedDesk about,
    /// until the event loop takes the question.
    cores_question: Option<(i32, u64)>,
    /// Transient status shown along the bottom in place of figures for [`NOTICE_LIFE`]. Only
    /// failures get error styling; task-closed notices are not warnings.
    pub status: Status,
    held_clock: Option<Instant>,
    #[cfg(test)]
    held_wall_seconds: Option<u64>,
    /// Whether the desktop-wide window picker is standing. Kept separate from
    /// the one-shot request so the button stays unavailable until its
    /// asynchronous result or cancellation arrives.
    pub finding_window: bool,
    window_process_pick_requested: bool,
    /// In-flight state for clearing frame stalls, kept separate from the one-shot request so the
    /// button stays unavailable until the background answer arrives.
    pub clearing_stalls: bool,
    stall_clear_requested: bool,
    /// How much time every performance graph shows.
    pub time_window: TimeWindow,
    /// How the list and the graphs are to be shown, as this window last read
    /// it or handed it over to be kept.
    kept: Preferences,
    /// Whether what an earlier window kept is still to be read.
    preferences_request: bool,
    pinned: Option<Pinned>,
    frozen: Option<Frozen>,
    /// Which disk the disk graph draws, as the person chose it.
    pub disk_choice: DiskChoice,
    pub disk_chooser: Combobox,
    /// Which of the measured disks crate::locale::text("Most busy") resolves to, by its place in
    /// the machine's disk list.
    busiest_disk: Option<usize>,
    /// What the performance graphs draw: every reading with its time and its
    /// bounded historical process attribution, oldest first.
    pub(crate) history_samples: VecDeque<Arc<Sample>>,
    history_revision: u64,
    measurement_taken: Option<u64>,
    pub sampling_fault: Option<String>,
    sampling_message: Option<seeddesk_app_services::regional::OwnedMessage>,
    /// Fault that stopped the scheduling lane. Only this—never a measurement failure—disables
    /// priority, core, and pause controls, because SeedDesk rechecks each process's identity before
    /// acting.
    control_fault: Option<crate::locale::Error>,
    /// Age of the broker's stale per-process disk census at the last reading; while set, no disk
    /// activity is attributed to any process (the recorder reads the same census), while all other
    /// figures stay current.
    disk_stale: Option<std::time::Duration>,
    sample_epoch: u64,
    sample_requested: bool,
    sample_active: Option<u64>,
    deferred_pick: Option<(u64, i32, u64)>,
    pick_epoch: u64,
    menu_epoch: u64,
    pending_cores: Option<(u64, i32, u64, Result<Cores, crate::locale::Error>)>,
    scheduling_epoch: u64,
    scheduling_active: BTreeMap<(i32, u64), u64>,
    suspension_epoch: u64,
    suspension_requests: BTreeMap<(i32, u64), (u64, SuspensionChange)>,
    suspension_active: BTreeMap<(i32, u64), (u64, SuspensionChange)>,
    /// Successful Pause requests retain a return path independently of the
    /// selection and filter. This records signal acceptance, not stopped state.
    pub resume_targets: BTreeMap<(i32, u64), SuspensionTarget>,
    resume_commands: seeddesk_app_widgets::commands::Identities<(i32, u64)>,
    /// The GUI consumes this result and chooses its presentation. No success
    /// may claim observed stop/progress; the existing samples establish state.
    pub suspension_result: Option<(SuspensionChange, Result<(), crate::locale::Error>)>,

    /// How many readings in a row have found nothing published, and why the
    /// last attempt to start the measurement failed if one did.
    missing: u8,
    fault: Option<String>,
    /// Whether the machine's figures are the recorder's last and it has gone
    /// quiet since.
    quiet: bool,
}

/// The first of the commands that choose how much time the graphs show.
const TIME_WINDOW_COMMANDS: u32 = 20;

impl App {
    fn table_key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        // The table names these two for the shortcut sheet. The list answers
        // them, and says what to do first where nothing is selected; in the
        // filter Delete edits what is typed.
        if matches!(key, Key::Delete | Key::Menu) {
            return false;
        }
        let (press, symbol) = seeddesk_app_widgets::commands::press(key, typed, modifiers);
        if let Some(entry) = self.command_table().matching(&press, symbol) {
            if entry.enabled {
                self.run_table_command(entry.action);
            }
            return true;
        }
        false
    }
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        use seeddesk_app_drawing::icon::{CommandIcon, Common};
        use seeddesk_app_widgets::commands::{Command, Shortcut, Table};
        let mut table = Table::new([
            Command::new(1, crate::locale::text("Refresh"), Common::Redo)
                .enabled(self.question.is_none() && !self.is_frozen())
                .shortcut(Shortcut::named(seeddesk_app_widgets::keys::Key::F5)),
            Command::new(2, crate::locale::text("Filter processes"), Common::Open)
                .enabled(self.question.is_none() && self.tab == Tab::Processes)
                .shortcut(Shortcut::letter('f').ctrl()),
            Command::new(3, crate::locale::text("Find window"), Common::Open)
                .enabled(self.enabled(Control::FindWindow)),
            Command::new(4, crate::locale::text("End task"), Common::Delete)
                .enabled(self.enabled(Control::EndTask))
                .shortcut(Shortcut::named(Key::Delete)),
            Command::new(5, crate::locale::text("Clear frame stalls"), Common::Close)
                .enabled(self.enabled(Control::ClearStalls)),
            Command::new(6, crate::locale::text("Process actions"), Common::Grip)
                .enabled(
                    self.selected.is_some()
                        && self.question.is_none()
                        && self.tab == Tab::Processes,
                )
                .shortcut(Shortcut::named(Key::Menu)),
        ]);
        let copy = Command::new(12, crate::locale::text("Copy command"), Common::Copy)
            .detail(crate::locale::text(
                "Copies how the selected process was started, or its name when that is not known.",
            ))
            .enabled(
                self.selected.is_some()
                    && self.question.is_none()
                    && !self.menu_open()
                    && self.tab == Tab::Processes,
            );
        // In the filter the same keys copy what is selected there.
        table
            .commands
            .push(if self.filter.focused() || self.tab == Tab::Stalls {
                copy
            } else {
                copy.shortcut(Shortcut::letter('c').ctrl())
            });
        let on_stalls = self.tab == Tab::Stalls && self.question.is_none();
        let diagnosis = Command::new(13, crate::locale::text("Copy diagnosis"), Common::Copy)
            .detail(crate::locale::text(
                "Copies everything the selected frame-stall row says.",
            ))
            .enabled(on_stalls && self.enabled(Control::CopyDiagnosis));
        table.commands.push(if self.tab == Tab::Stalls {
            diagnosis.shortcut(Shortcut::letter('c').ctrl())
        } else {
            diagnosis
        });
        table.commands.push(
            Command::new(
                17,
                crate::locale::text("Jump to process"),
                Common::ChevronRight,
            )
            .detail(crate::locale::text(
                "Shows the process that drew the selected row's slowest frame, while it runs.",
            ))
            .enabled(on_stalls && self.enabled(Control::JumpToProcess)),
        );
        table
            .commands
            .extend(
                Arrangement::ALL
                    .into_iter()
                    .zip(7..)
                    .map(|(arrangement, action)| {
                        Command::new(action, arrangement.command(), Common::Grip)
                            .checked(self.arrangement == arrangement)
                            .enabled(self.question.is_none() && self.tab == Tab::Processes)
                    }),
            );
        table
            .commands
            .extend(TimeWindow::ALL.into_iter().zip(TIME_WINDOW_COMMANDS..).map(
                |(window, action)| {
                    Command::new(
                        action,
                        window.command(),
                        Common::Command(CommandIcon::Clock),
                    )
                    .checked(self.time_window == window)
                    .enabled(self.question.is_none() && self.tab == Tab::Performance)
                },
            ));
        let freeze = if self.is_frozen() {
            Command::new(
                18,
                crate::locale::text("Resume updates"),
                Common::Command(CommandIcon::Play),
            )
        } else {
            Command::new(
                18,
                crate::locale::text("Freeze view"),
                Common::Command(CommandIcon::Pause),
            )
        }
        .detail(crate::locale::text(
            "Holds the lists and graphs still to be read. Readings go on being recorded.",
        ))
        .enabled(self.question.is_none() && self.adding.is_none() && !self.menu_open());
        // The space bar types into the filter, and chooses in an open list.
        table
            .commands
            .push(if self.filter.focused() || self.disk_chooser.is_open() {
                freeze
            } else {
                freeze.shortcut(Shortcut::named(Key::Space))
            });
        table.commands.extend(
            [
                Command::new(10, crate::locale::text("Next tab"), Common::ChevronRight)
                    .shortcut(Shortcut::named(Key::Tab).ctrl())
                    .shortcut(Shortcut::named(Key::PageDown).ctrl())
                    .shortcut(Shortcut::named(Key::PageDown).ctrl().shift()),
                Command::new(11, crate::locale::text("Previous tab"), Common::ChevronLeft)
                    .shortcut(Shortcut::named(Key::Tab).ctrl().shift())
                    .shortcut(Shortcut::named(Key::PageUp).ctrl())
                    .shortcut(Shortcut::named(Key::PageUp).ctrl().shift()),
            ]
            .map(|entry| entry.enabled(self.question.is_none() && !self.menu_open())),
        );
        if let Some(question) = &self.question {
            table.commands.extend(
                question
                    .view
                    .commands()
                    .map(|index| 50 + index as u32)
                    .commands,
            );
        }
        table.commands.extend(
            self.menu_command_table()
                .commands
                .into_iter()
                .enumerate()
                .map(|(i, c)| Table::new([c]).map(|_| 100 + i as u32).commands.remove(0)),
        );
        table
            .commands
            .extend(self.resume_targets.values().filter_map(|target| {
                let action = self.resume_commands.action(&target.identity())?;
                Some(
                    Command::new(
                        action,
                        crate::locale::message(
                            "Resume {name} (process {pid})",
                            &[("name", &target.name), ("pid", &target.pid.to_string())],
                        ),
                        Common::Redo,
                    )
                    .detail(crate::locale::text(
                        "Paused from this window. Lets it run again, even while the list hides it.",
                    ))
                    .enabled(
                        self.question.is_none()
                            && self.control_fault.is_none()
                            && !self.suspension_pending(target),
                    ),
                )
            }));
        // The strip has no room for the marker in a narrow window, and the
        // keys never reach it: both of what it offers stand here too.
        let free = self.question.is_none() && self.adding.is_none() && !self.menu_open();
        table
            .commands
            .push(Command::new(14, locale::text("Choose a machine…"), Common::Open).enabled(free));
        if let Some(machine) = self.remote_machine() {
            table.commands.push(
                Command::new(
                    15,
                    locale::msg1("Connect to {name} again", "name", machine),
                    Common::Redo,
                )
                .enabled(free && self.failure().is_some()),
            );
            let installs = self.history_marker().and_then(Marker::installs);
            table.commands.push(
                Command::new(
                    16,
                    installs.unwrap_or_else(|| locale::text("Install history service…")),
                    Common::Open,
                )
                .enabled(free && installs.is_some()),
            );
        }
        table.commands.extend(self.column_commands().commands);
        let index = self.columns.iter().position(|c| *c == self.sort.column);
        table.commands.extend(
            seeddesk_app_widgets::commands::ordering::commands(
                seeddesk_app_widgets::reorder::Axis::Horizontal,
                index.filter(|_| {
                    self.question.is_none()
                        && !self.menu_open()
                        && !self.filter.focused()
                        && self.tab == Tab::Processes
                }),
                self.columns.len(),
                "column",
            )
            .commands,
        );
        table
    }
    pub fn menu_command_table(&self) -> seeddesk_app_widgets::commands::Table<MenuItem> {
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::commands::{Command, Table};
        let actions = MenuItem::ALL
            .into_iter()
            .chain(self.menu.iter().flat_map(ProcessMenu::core_choices));
        Table::new(actions.map(|item| {
            Command::new(
                item,
                item.label(),
                match item {
                    MenuItem::EndTask | MenuItem::EndBranch => Common::Delete,
                    MenuItem::CopyName | MenuItem::CopyPid | MenuItem::CopyCommand => Common::Copy,
                    _ => Common::Grip,
                },
            )
            .detail(item.caveat())
            .checked(self.menu_marks(item))
            .enabled(self.menu.is_some() && self.enabled(Control::MenuItem(item)))
        }))
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        self.column_menu = None;
        let index = self
            .columns
            .iter()
            .position(|c| *c == self.sort.column)
            .unwrap_or(0);
        if let Some(movement) = seeddesk_app_widgets::commands::ordering::movement(
            action,
            seeddesk_app_widgets::reorder::Axis::Horizontal,
            index,
            self.columns.len(),
        ) {
            self.reorder_columns(movement);
            return true;
        }
        match action {
            1 => {
                self.refresh();
            }
            2 => {
                self.filter.set_focused(true);
                // What is typed next replaces the filter that stands there.
                self.filter.field_mut().select_all();
            }
            3 => self.activate(Control::FindWindow),
            4 => self.activate(Control::EndTask),
            5 => self.activate(Control::ClearStalls),
            6 => {
                self.open_menu_on_selection();
            }
            7..=9 => self.arrange(Arrangement::ALL[(action - 7) as usize]),
            12 => self.copy_selected(),
            13 => self.copy_diagnosis(),
            17 => self.activate(Control::JumpToProcess),
            14 => {
                if !self.machine_chooser.is_open() {
                    self.activate(Control::MachineChooser);
                }
            }
            18 => self.activate(Control::Freeze),
            id if (TIME_WINDOW_COMMANDS..TIME_WINDOW_COMMANDS + TimeWindow::ALL.len() as u32)
                .contains(&id) =>
            {
                self.show_time_window(TimeWindow::ALL[(id - TIME_WINDOW_COMMANDS) as usize]);
            }
            id if Self::column_command(id).is_some() => {
                if let Some(choice) = Self::column_command(id) {
                    self.choose_columns(choice);
                }
            }
            15 => self.retry_machine(),
            16 => self.install_history_service(),
            50..=54 => {
                let Some(question) = &self.question else {
                    return false;
                };
                let outcome = question.view.command((action - 50) as usize);
                self.answer_end_question(outcome);
            }
            10 | 11 => {
                self.disk_chooser.close();
                let step = if action == 10 {
                    tabs::Step::Next
                } else {
                    tabs::Step::Previous
                };
                self.show_tab(Tab::ALL[tabs::stepped(self.tab.index(), Tab::ALL.len(), step)]);
            }
            id if id >= FIRST_RESUME_COMMAND => {
                let Some(target) = self
                    .resume_commands
                    .key(id)
                    .and_then(|identity| self.resume_targets.get(identity))
                    .cloned()
                else {
                    return false;
                };
                self.suspend(target, Suspension::Resume);
            }
            id if id >= 100 => {
                let Some(c) = self
                    .menu_command_table()
                    .commands
                    .get((id - 100) as usize)
                    .cloned()
                else {
                    return false;
                };
                self.activate(Control::MenuItem(c.action));
            }
            _ => return false,
        }
        true
    }

    pub fn empty(text: Text) -> Self {
        Self {
            text,
            time_zone: TimeZone::local(),
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            tab: Tab::Processes,
            #[cfg(test)]
            test_worker: None,
            reading: Reading::default(),
            view: Vec::new(),
            shapes: Vec::new(),
            arrangement: Arrangement::List,
            opened: arrangement::Opened::default(),
            branch_end_request: None,
            branch_end_active: None,
            branch_end_epoch: 0,
            end_request: None,
            end_active: BTreeMap::new(),
            end_epoch: 0,
            own_pid: 0,
            titles: Titles::default(),
            copy_request: None,
            filter: SearchField::new(),
            sort: BUSIEST_FIRST,
            selected: None,
            scroll: ScrollView::new(),
            storage_scroll: ScrollView::new(),
            performance_scroll: ScrollView::new(),
            storage_focused: false,
            disk_wheel: ScrollView::new(),
            wheel_target: None,
            stall_scroll: ScrollView::new(),
            stall_findings: Vec::new(),
            stall_list: StableList::default(),
            selected_stall: None,
            pointer: None,
            buttons: ButtonInteraction::new(),
            widths: Widths::new(),
            process_base: layout::process_columns().to_vec(),
            columns: Column::DEFAULT.to_vec(),
            column_reorder: Default::default(),
            question: None,
            menu: None,
            column_menu: None,
            priority_request: None,
            suspension_epoch: 0,
            suspension_requests: BTreeMap::new(),
            suspension_active: BTreeMap::new(),
            resume_targets: BTreeMap::new(),
            resume_commands: seeddesk_app_widgets::commands::Identities::with_start(
                FIRST_RESUME_COMMAND,
            ),
            suspension_result: None,
            cores_question: None,
            status: Status::new(),
            held_clock: None,
            #[cfg(test)]
            held_wall_seconds: None,
            finding_window: false,
            window_process_pick_requested: false,
            clearing_stalls: false,
            stall_clear_requested: false,
            time_window: TimeWindow::default(),
            kept: Preferences::default(),
            preferences_request: true,
            pinned: None,
            frozen: None,
            disk_choice: DiskChoice::MostBusy,
            disk_chooser: Combobox::new(),
            busiest_disk: None,
            history_samples: VecDeque::new(),
            history_revision: 0,
            measurement_taken: None,
            sampling_fault: None,
            sampling_message: None,
            control_fault: None,
            disk_stale: None,
            sample_epoch: 0,
            sample_requested: true,
            sample_active: None,
            deferred_pick: None,
            pick_epoch: 0,
            menu_epoch: 0,
            pending_cores: None,
            scheduling_epoch: 0,
            scheduling_active: BTreeMap::new(),
            missing: 0,
            quiet: false,
            fault: None,
            machines: Vec::new(),
            machine: None,
            remote: None,
            machines_request: crate::worker::MachinesRequest {
                load: true,
                ..Default::default()
            },
            machine_chooser: Combobox::new(),
            pending_startup_machine: None,
            adding: None,
            install_request: None,
            retry_request: false,
        }
    }

    /// Fixture readers are driven explicitly; production creates them only
    /// inside its worker thread.
    #[cfg(test)]
    pub fn new(text: Text, monitor: Monitor, record: Record, stall_record: StallRecord) -> Self {
        let mut app = Self::empty(text);
        app.test_worker = Some(
            crate::worker::Reader::with_sources(monitor, record, stall_record)
                .with_stand_ins(crate::worker::Outside::stand_ins()),
        );
        app.refresh_now();
        app
    }

    /// Read through `reader` from now on, as a test window's worker. Nothing
    /// asked of an earlier worker is waited for.
    #[cfg(test)]
    pub fn read_with(&mut self, reader: crate::worker::Reader) {
        self.test_worker = Some(reader);
        self.sample_active = None;
    }

    #[cfg(test)]
    pub fn refresh_now(&mut self) {
        self.refresh();
        if let Some(request) = self.take_sample() {
            let result = self.test_worker.as_mut().unwrap().sample(request.clone());
            self.sample_finished(result);
        }
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.clamp_scroll();
        self.clamp_storage_scroll();
        self.clamp_stall_scroll();
        self.reveal_menu();
        self.reveal_column_menu();
        self.place_end_question();
        self.stand_pin_by_its_column();
    }

    /// The desktop has said what the catalog calls its apps.
    pub fn titles_learned(&mut self, titles: Titles) {
        self.titles = titles;
        self.rebuild();
    }

    /// Requests a refresh and returns whether a timed status notice expired. Totals, history, and
    /// historical attribution come from the background measurement (capturing activity while
    /// closed), while the live process table is read directly.
    pub fn refresh(&mut self) -> bool {
        self.sample_requested = true;
        self.status.tick(self.now())
    }

    #[must_use]
    pub fn sample_in_flight(&self) -> bool {
        self.sample_active.is_some()
    }

    pub fn invalidate_sample(&mut self) {
        self.sample_epoch = self.sample_epoch.wrapping_add(1);
        self.refresh();
    }

    pub fn take_sample(&mut self) -> Option<crate::worker::SampleRequest> {
        if !self.sample_requested || self.sample_active.is_some() {
            return None;
        }
        self.sample_requested = false;
        self.sample_active = Some(self.sample_epoch);
        Some(crate::worker::SampleRequest {
            epoch: self.sample_epoch,
            history_base: self.history_revision,
            machine: self.machine.clone(),
            machines: self.machines_request.clone(),
            install: self.install_request.take(),
            retry: std::mem::take(&mut self.retry_request),
            preferences: self.preferences_request,
        })
    }

    pub fn sampling_stopped_owned(
        &mut self,
        message: seeddesk_app_services::regional::OwnedMessage,
    ) {
        let english = message
            .render(seeddesk_app_services::regional::Language::English)
            .expect("owned sampling failure");
        self.sampling_stopped(english);
        self.sampling_message = Some(message);
    }
    /// The reader has gone. Scheduling runs on a lane of its own and is
    /// untouched: its pending work goes on and its controls stay usable.
    pub fn sampling_stopped(&mut self, reason: String) {
        self.pending_startup_machine = None;
        self.sampling_message = None;
        self.sample_active = None;
        self.sample_requested = false;
        self.missing = MISSING_READINGS;
        self.sampling_fault = Some(reason.clone());
        self.fault = Some(reason);
    }

    /// The scheduling lane has gone: nothing it was asked will be answered.
    /// Measuring goes on.
    pub fn control_stopped_owned(
        &mut self,
        message: seeddesk_app_services::regional::OwnedMessage,
    ) {
        let reason = crate::locale::Error::from_owned(message.clone());
        let interrupted = !self.scheduling_active.is_empty() || !self.suspension_active.is_empty();
        self.scheduling_active.clear();
        self.suspension_requests.clear();
        if let Some((_, (_, change))) = self.suspension_active.pop_last() {
            self.suspension_result = Some((change, Err(reason.clone())));
        }
        self.suspension_active.clear();
        self.priority_request = None;
        self.cores_question = None;
        self.pending_cores = None;
        let interrupted = interrupted
            | self.end_request.take().is_some()
            | !std::mem::take(&mut self.end_active).is_empty()
            | self.branch_end_request.take().is_some()
            | self.branch_end_active.take().is_some();
        if let Some(menu) = &mut self.menu {
            menu.cores = CoresOffer::Refused(reason.clone());
        }
        if interrupted || self.control_fault.is_none() {
            self.say_owned(message, true);
        }
        self.control_fault = Some(reason);
    }

    pub fn sample_finished(&mut self, mut result: crate::worker::Snapshot) {
        if self.sample_active != Some(result.request.epoch) {
            return;
        }
        self.sample_active = None;
        // What became of the machine list counts whichever reading it came
        // with: the list was read or written all the same.
        if let Some(kept) = result.preferences.take() {
            self.preferences_loaded(kept);
        }
        self.machines_answered(std::mem::take(&mut result.machines));
        if let Some(outcome) = result.installer.take() {
            self.installer_answered(outcome);
        }
        if result.request.epoch != self.sample_epoch {
            return;
        }
        if result.request.machine != self.machine {
            self.refresh();
            return;
        }
        self.remote = result.remote;
        // The last reading stays only where this window was given it.
        let heard = result.machine.is_some() || self.measurement_taken.is_some();
        self.measurement_taken = result.taken.filter(|_| heard);
        let measured = result.machine.is_some().then_some(result.taken).flatten();
        self.quiet = result.machine.is_none() && self.measurement_taken.is_some();
        if result.machine.is_some() {
            self.missing = 0;
            self.fault = None;
        } else {
            self.missing = self.missing.saturating_add(1);
            self.fault = result.fault;
        }
        if result.history.reset || result.history.base == self.history_revision {
            self.apply_history(result.history);
        } else {
            self.history_revision = 0;
            self.refresh();
        }
        // The newest reading says what each process used of the adapter, as
        // long as it describes the same moment as the list does.
        let newest = self
            .history_samples
            .back()
            .filter(|sample| measured.is_some_and(|at| sample.taken.abs_diff(at) <= GRAPHICS_AGE))
            .cloned();
        columns::attribute_graphics(&mut result.table.rows, newest.as_deref());
        if result.table_available {
            self.sampling_message = None;
            self.sampling_fault = None;
            self.disk_stale = result.table.disk_stale;
            self.resume_targets.retain(|identity, _| {
                result
                    .table
                    .rows
                    .iter()
                    .any(|row| (row.process.pid, row.process.start_ticks) == *identity)
            });
            self.resume_commands
                .reconcile(self.resume_targets.keys().copied());
        } else {
            const UNAVAILABLE: &str =
                "The process list could not be read. Showing its last reading.";
            self.sampling_fault = Some(UNAVAILABLE.into());
            self.sampling_message = Some(crate::locale::owned(UNAVAILABLE, &[], None));
        }
        self.show_reading(Live {
            machine: if self.quiet {
                None
            } else {
                Some(result.machine.unwrap_or_default())
            },
            busiest: result.busiest,
            table: result.table_available.then_some(result.table),
            stalls: result.stalls,
        });
        // The window being picked may have opened after the view was frozen,
        // and choosing its process is asking to see it.
        if self
            .deferred_pick
            .is_some_and(|(_, pid, ticks)| self.arrived_while_frozen((pid, ticks)))
        {
            self.resume_updates();
        }
        if result.table_available {
            if let Some((pick, pid, ticks)) = self.deferred_pick.take() {
                if pick == self.pick_epoch {
                    if self
                        .reading
                        .processes
                        .iter()
                        .any(|row| row.process.pid == pid && row.process.start_ticks == ticks)
                    {
                        self.select_window_process(pid as u32, ticks);
                    } else {
                        self.finding_window = false;
                        self.selected = None;
                        self.question = None;
                        self.say_owned(
                            crate::locale::owned(
                                "That window's process ended before it could be selected.",
                                &[],
                                None,
                            ),
                            true,
                        );
                    }
                }
            }
        }
        self.status.tick(self.now());
    }

    /// Show `live`, or keep it for later while the view is held still.
    fn show_reading(&mut self, live: Live) {
        if let Some(frozen) = &mut self.frozen {
            let before = frozen.latest.take();
            frozen.latest = Some(match before {
                None => live,
                Some(before) => {
                    let (machine, busiest) = match live.machine {
                        Some(machine) => (Some(machine), live.busiest),
                        None => (before.machine, before.busiest),
                    };
                    Live {
                        machine,
                        busiest,
                        table: live.table.or(before.table),
                        stalls: live.stalls.or(before.stalls),
                    }
                }
            });
            return;
        }
        if let Some(machine) = live.machine {
            self.reading.machine = machine;
            self.busiest_disk = live.busiest;
        }
        if let Some(table) = live.table {
            self.reading.processes = table.rows;
            self.reading.threads = table.threads;
        }
        self.rebuild();
        self.clamp_storage_scroll();
        if let Some(findings) = live.stalls {
            self.stalls_read(findings);
        }
    }

    fn arrived_while_frozen(&self, process: (i32, u64)) -> bool {
        self.frozen
            .as_ref()
            .and_then(|frozen| frozen.latest.as_ref()?.table.as_ref())
            .is_some_and(|table| {
                table
                    .rows
                    .iter()
                    .any(|row| arrangement::identity(row) == process)
            })
    }

    #[must_use]
    pub const fn is_frozen(&self) -> bool {
        self.frozen.is_some()
    }

    /// When the view was frozen, while it is.
    #[must_use]
    pub fn frozen_at(&self) -> Option<u64> {
        self.frozen.as_ref().map(|frozen| frozen.at)
    }

    /// Hold everything the window shows still. Readings go on being taken and
    /// recorded behind it.
    pub fn freeze_view(&mut self) {
        if self.frozen.is_none() {
            self.frozen = Some(Frozen {
                at: self.wall_seconds(),
                samples: self.history_samples.clone(),
                measuring: self.measuring(),
                latest: None,
            });
        }
    }

    /// Follow the machine again, starting from the newest reading there is.
    pub fn resume_updates(&mut self) {
        let Some(frozen) = self.frozen.take() else {
            return;
        };
        retire_samples(frozen.samples);
        if let Some(latest) = frozen.latest {
            self.show_reading(latest);
        }
        self.forget_lost_pin();
        self.refresh();
    }

    fn apply_history(&mut self, change: record::HistoryChange) {
        self.history_revision = change.revision;
        if change.reset {
            let samples = std::mem::replace(&mut self.history_samples, change.appended.into());
            retire_samples(samples);
        } else {
            let evicted = change.evicted.len().min(self.history_samples.len());
            self.history_samples.drain(..evicted);
            self.history_samples.extend(change.appended);
        }
        self.forget_lost_pin();
    }

    /// The readings the graphs draw: those recorded, or those there were when
    /// the view was frozen.
    #[must_use]
    pub fn shown_samples(&self) -> &VecDeque<Arc<Sample>> {
        self.frozen
            .as_ref()
            .map_or(&self.history_samples, |frozen| &frozen.samples)
    }

    /// The time every performance graph shows, which ends at the newest
    /// reading shown.
    #[must_use]
    pub fn timeline(&self) -> Timeline {
        Timeline {
            end: self
                .shown_samples()
                .back()
                .map_or_else(|| self.wall_seconds(), |sample| sample.taken),
            span: self.time_window.seconds(),
        }
    }

    pub fn show_time_window(&mut self, window: TimeWindow) {
        self.time_window = window;
        self.stand_pin_by_its_column();
    }

    /// What the graph of `metric` draws for one reading, as a share of its
    /// height; for the network, the busier direction in bytes per second.
    fn drawn_reading(&self, metric: ProcessMetric, sample: &Sample) -> Option<f64> {
        let share = match metric {
            ProcessMetric::Cpu => sample.cpu,
            ProcessMetric::Memory => Some(sample.memory),
            ProcessMetric::Gpu => sample.gpu,
            ProcessMetric::Vram => sample.vram,
            ProcessMetric::Network => {
                return sample.received.max(sample.sent).map(|rate| rate as f64)
            }
            ProcessMetric::Disk => shown_disk_busy(sample, &self.shown_disk()?.name),
            ProcessMetric::DiskWait => sample.pressure,
        }?;
        Some(if share.is_finite() {
            share.clamp(0.0, 1.0)
        } else {
            0.0
        })
    }

    /// The points of the graph of `metric` in a plot `width` pixels wide.
    #[must_use]
    pub fn graph_points(&self, metric: ProcessMetric, width: i32) -> Vec<(f64, f64)> {
        let columns = self.timeline().across(width);
        columns.points(&columns.peaks(self.shown_samples(), |sample| {
            self.drawn_reading(metric, sample)
        }))
    }

    /// The points received and the points sent of the network graph, each
    /// column with the highest of either direction.
    #[must_use]
    pub fn network_points(&self, width: i32) -> [Vec<(f64, f64)>; 2] {
        let columns = self.timeline().across(width);
        [
            |sample: &Sample| sample.received,
            |sample: &Sample| sample.sent,
        ]
        .map(|rate| {
            columns
                .points(&columns.peaks(self.shown_samples(), |sample| Some(rate(sample)? as f64)))
        })
    }

    fn readings_in_sight(&self) -> impl Iterator<Item = &Sample> {
        let timeline = self.timeline();
        self.shown_samples()
            .iter()
            .map(Arc::as_ref)
            .filter(move |sample| timeline.shows(sample.taken))
    }

    /// How many readings the graph of `metric` draws.
    #[must_use]
    pub fn history_readings(&self, metric: ProcessMetric) -> usize {
        self.readings_in_sight()
            .filter(|sample| self.drawn_reading(metric, sample).is_some())
            .count()
    }

    /// The fastest either direction was in the time the graphs show.
    #[must_use]
    pub fn network_peak(&self) -> u64 {
        self.readings_in_sight()
            .filter_map(|sample| sample.received.max(sample.sent))
            .max()
            .unwrap_or(0)
    }

    /// What time it is on this window's clock, which a notice is timed on:
    /// the shared toolkit's, which is the footage recorder's in a recording.
    fn now(&self) -> Instant {
        self.held_clock
            .unwrap_or_else(seeddesk_ui::clock::behaviour)
    }

    #[cfg(test)]
    pub fn hold_clock(&mut self, now: Instant) {
        self.held_clock = Some(now);
    }

    /// Wall-clock seconds for time-dependent text such as stale-reading notices,
    /// hovered graph ages and storage freshness day rollovers.
    pub(crate) fn wall_seconds(&self) -> u64 {
        #[cfg(test)]
        if let Some(seconds) = self.held_wall_seconds {
            return seconds;
        }
        crate::record::now_seconds()
    }

    #[cfg(test)]
    pub fn hold_wall_seconds(&mut self, seconds: u64) {
        self.held_wall_seconds = Some(seconds);
    }

    /// Snapshot of visible strings that depend purely on wall-clock time so
    /// the periodic refresh timer redraws only when one actually changed while
    /// no fresh reading is on its way.
    #[must_use]
    pub fn visible_clock_state(&self) -> VisibleClockState {
        let now = self.wall_seconds();
        let measurement_stale = self.waiting_for_a_reading(now);
        let hovered_history_ago = (self.tab == Tab::Performance)
            .then(|| self.hovered_history_selection())
            .flatten()
            .and_then(|selection| self.process_breakdown(selection))
            .map(|breakdown| crate::format::ago(breakdown.sample.taken, now));
        let freshness = self.reading.machine.storage_freshness;
        let has_storage_timestamp = freshness.last_success.is_some()
            || freshness.failed_since.is_some()
            || freshness.stopped_at.is_some();
        let storage_freshness_day =
            (self.tab == Tab::Performance && has_storage_timestamp).then(|| {
                let now_i64 = i64::try_from(now).unwrap_or(i64::MAX);
                seeddesk_app_services::localtime::format_day_fixed(now_i64, &self.time_zone)
            });
        VisibleClockState {
            measurement_stale,
            hovered_history_ago,
            storage_freshness_day,
        }
    }

    #[cfg(test)]
    fn replace_history(&mut self, samples: Vec<Sample>) {
        self.busiest_disk = disks::busiest(&self.reading.machine.disks, samples.iter(), None);
        self.history_samples = samples.into_iter().map(Arc::new).collect();
    }

    #[must_use]
    pub fn shown_disk(&self) -> Option<&Disk> {
        let disks = &self.reading.machine.disks;
        match &self.disk_choice {
            DiskChoice::MostBusy => disks.get(self.busiest_disk?),
            DiskChoice::Disk(name) => disks.iter().find(|disk| &disk.name == name),
        }
    }

    #[must_use]
    pub fn busiest_disk(&self) -> Option<&Disk> {
        self.reading.machine.disks.get(self.busiest_disk?)
    }

    #[must_use]
    pub fn disk_option_count(&self) -> usize {
        1 + self.reading.machine.disks.len()
    }

    /// The option that stands for the current choice. A chosen disk that is
    /// no longer connected has no option, and opening the list starts at the
    /// top of it.
    #[must_use]
    pub fn selected_disk_option(&self) -> usize {
        match &self.disk_choice {
            DiskChoice::MostBusy => 0,
            DiskChoice::Disk(name) => self.reading.machine.disk_number(name).unwrap_or(0),
        }
    }

    #[must_use]
    pub fn disk_option_label(&self, option: usize) -> String {
        let disks = &self.reading.machine.disks;
        if option == 0 {
            return match self
                .busiest_disk
                .filter(|index| disks.get(*index).is_some())
            {
                Some(index) => locale::msg1(
                    "Most busy (Disk {number})",
                    "number",
                    &(index + 1).to_string(),
                ),
                None => locale::text("Most busy").to_owned(),
            };
        }
        disks.get(option - 1).map_or_else(String::new, |disk| {
            let opt = option.to_string();
            let desc = disk.description();
            locale::bounded_with(
                desc,
                || {
                    locale::message(
                        "Disk {option} · {name}",
                        &[("option", &opt), ("name", desc)],
                    )
                },
                || locale::msg1("Disk {number}", "number", &opt),
            )
        })
    }

    /// What the closed combobox says: the chosen option, or that the chosen
    /// disk has gone.
    #[must_use]
    pub fn disk_chooser_text(&self) -> String {
        match &self.disk_choice {
            DiskChoice::MostBusy => self.disk_option_label(0),
            DiskChoice::Disk(name) => match self.reading.machine.disk_number(name) {
                Some(number) => self.disk_option_label(number),
                None => locale::bounded(
                    name,
                    "{name} (not connected)",
                    "name",
                    "The selected disk is not connected.",
                ),
            },
        }
    }

    pub fn choose_disk_option(&mut self, option: usize) {
        let choice = match option {
            0 => Some(DiskChoice::MostBusy),
            number => self
                .reading
                .machine
                .disks
                .get(number - 1)
                .map(|disk| DiskChoice::Disk(disk.name.clone())),
        };
        if let Some(choice) = choice {
            self.disk_choice = choice;
        }
    }

    fn machine_list(&self) -> Option<combobox::List> {
        self.machine_chooser
            .is_open()
            .then(|| layout::machine_list(self))
    }

    fn disk_list(&self) -> Option<combobox::List> {
        self.disk_chooser.is_open().then(|| layout::disk_list(self))
    }

    #[cfg(test)]
    pub fn recorded_history(&mut self, samples: Vec<Sample>) {
        self.replace_history(samples);
    }

    /// Persistent status about the measurement itself (`None` while running). Unlike transient
    /// notices that expire, this remains active for as long as nothing is measuring the machine.
    #[must_use]
    pub fn measurement_notice(&self) -> Option<String> {
        if let Some(notice) = self.remote_notice() {
            return Some(notice);
        }
        if let Some(reason) = &self.sampling_fault {
            return Some(
                self.sampling_message
                    .as_ref()
                    .map_or_else(|| reason.clone(), crate::locale::render),
            );
        }
        // Figures held still on purpose are not waited for.
        if !self.is_frozen() && self.waiting_for_a_reading(self.wall_seconds()) {
            if let Some(name) = self.remote_machine() {
                return Some(crate::locale::msg1(
                    "{name} has not sent a new reading. The figures shown are its last ones.",
                    "name",
                    name,
                ));
            }
            let waiting = crate::locale::text("Waiting for a new reading. The displayed machine figures are from the last reading.");
            return Some(
                match self
                    .fault
                    .as_ref()
                    .filter(|_| self.missing >= MISSING_READINGS)
                {
                    Some(fault) => format!("{waiting}\n{fault}"),
                    None => waiting.to_owned(),
                },
            );
        }
        if self.missing < MISSING_READINGS {
            return self.disk_stale.map(|age| {
                crate::locale::message(
                    "Disk activity per process has not updated for {duration}, so none is recorded.",
                    &[("duration", &crate::format::duration(age.as_secs()))],
                )
            });
        }
        Some(match &self.fault {
            Some(fault) => format!(
                "{}\n{fault}",
                crate::locale::text("Nothing is measuring this machine.")
            ),
            None => crate::locale::text("Nothing is measuring this machine.").to_owned(),
        })
    }

    /// Whether the figures on the screen are older than they should be by now.
    fn waiting_for_a_reading(&self, now: u64) -> bool {
        self.quiet
            || self
                .measurement_taken
                .is_some_and(|taken| now.saturating_sub(taken) > 5)
    }

    /// Marks the current machine state as measured (`missing = 0`) for tests that inject machine
    /// state directly without going through [`crate::record`].
    #[cfg(test)]
    pub fn measured(&mut self) {
        self.missing = 0;
    }

    /// Whether machine-wide figures came from a measurement: the newest, or the last of a recorder
    /// that has gone quiet. Everything on
    /// Performance except process/thread counts reads as unavailable rather than zero when
    /// unmeasured.
    #[must_use]
    pub fn measuring(&self) -> bool {
        self.frozen
            .as_ref()
            .map_or(self.missing == 0 || self.quiet, |frozen| frozen.measuring)
    }

    /// How full the machine's memory is, or nothing when no measurement has
    /// said. An unmeasured machine is not an empty one, so the meter reads as
    /// having nothing to say rather than as nothing being used.
    #[must_use]
    pub fn memory_fraction(&self) -> Option<f64> {
        let memory = self.reading.machine.memory;
        (memory.total > 0).then(|| memory.fraction())
    }

    /// How full the dedicated graphics memory is, or nothing when no driver
    /// reports dedicated memory for an adapter.
    #[must_use]
    pub fn vram_fraction(&self) -> Option<f64> {
        let memory = self.reading.machine.graphics.memory;
        (memory.total > 0).then(|| memory.fraction())
    }

    fn say_owned(&mut self, message: seeddesk_app_services::regional::OwnedMessage, trouble: bool) {
        self.say_owned_with_detail(message, String::new(), trouble);
    }
    fn say_owned_with_detail(
        &mut self,
        message: seeddesk_app_services::regional::OwnedMessage,
        detail: String,
        trouble: bool,
    ) {
        let now = self.now();
        let tone = if trouble {
            seeddesk_app_widgets::status_line::Tone::Trouble
        } else {
            seeddesk_app_widgets::status_line::Tone::Plain
        };
        let (component, key) = (message.component(), message.key());
        self.status
            .say_owned_with_detail_for(message, tone, detail, now, NOTICE_LIFE)
            .unwrap_or_else(|_| panic!("invalid {component} message: {key}"));
    }
    fn say_for_process(
        &mut self,
        name: &str,
        inline_key: &'static str,
        long_key: &'static str,
        extra: Option<(&'static str, seeddesk_app_services::regional::OwnedMessage)>,
        trouble: bool,
    ) {
        let attach = |mut message: seeddesk_app_services::regional::OwnedMessage| {
            if let Some((arg, source)) = extra {
                message = message.with_message_argument(arg, source);
            }
            message
        };
        if name.len() > 4096 {
            self.say_owned_with_detail(
                attach(locale::owned_text(long_key)),
                name.to_owned(),
                trouble,
            );
        } else {
            self.say_owned(
                attach(locale::owned(inline_key, &[("name", name)], None)),
                trouble,
            );
        }
    }
    fn say_process_error(
        &mut self,
        name: &str,
        reason: locale::Error,
        inline_key: &'static str,
        long_with_reason: &'static str,
        long_plain: &'static str,
        extra: Option<(&'static str, seeddesk_app_services::regional::OwnedMessage)>,
    ) {
        if name.len() <= 4096 && reason.len() <= 4096 {
            let sources = extra.as_slice();
            self.say_owned(
                reason
                    .context_sources(inline_key, &[("name", name)], sources)
                    .into_message(),
                true,
            );
            return;
        }
        let (source, raw) = reason.into_parts();
        let mut message = match source {
            Some(source) => {
                locale::owned_text(long_with_reason).with_message_argument("reason", source)
            }
            None => locale::owned_text(long_plain),
        };
        if let Some((arg, source)) = extra {
            message = message.with_message_argument(arg, source);
        }
        let detail = if raw.is_empty() {
            name.to_owned()
        } else {
            format!("{name}\n{raw}")
        };
        self.say_owned_with_detail(message, detail, true);
    }
    /// The title, the words under it, and the answers of a question before
    /// ending `pid`, the process `process`, in the row called `name`.
    fn end_question_words(
        asks: Asks,
        pid: i32,
        name: &str,
        process: &str,
    ) -> (String, String, Vec<String>) {
        let number = pid.to_string();
        let long = name.len() > 4096;
        let mut title = if long {
            locale::text("End this process?").into()
        } else {
            locale::msg1("End {name}?", "name", name)
        };
        let mut labels = vec![Ending::Asked.label().into(), Ending::Forced.label().into()];
        let mut detail = match asks {
            Asks::One { danger, row } => {
                let mut detail = locale::msg1(
                    match danger {
                        None => "Process {pid}\nAnything it has not saved will be lost.",
                        Some(Danger::Session) => "Process {pid}\nThe SeedDesk session runs on this process. Ending it can close the whole session and every open window, and anything not saved will be lost.",
                        Some(Danger::Window) => "Process {pid}\nTask Manager itself runs on this process. Ending it closes this window.",
                    },
                    "pid",
                    &number,
                );
                if row > 1 {
                    detail.push('\n');
                    detail.push_str(&locale::plural(
                        "The {count} processes of this row cannot be ended together: Task Manager or the desktop runs on one of them.",
                        row as u64,
                        &[],
                    ));
                }
                detail
            }
            Asks::Together { others } => {
                let others = Some(others as u64);
                title = locale::render(&if long {
                    locale::owned("End this process and {count} others?", &[], others)
                } else {
                    locale::owned("End {name} and {count} others?", &[("name", name)], others)
                });
                locale::msg1(
                    "Process {pid} and everything under it in the list\nAnything they have not saved will be lost.",
                    "pid",
                    &number,
                )
            }
            Asks::Either { processes } => {
                labels = vec![
                    locale::text("End all").into(),
                    locale::text("Force end all").into(),
                    locale::msg1("End only {pid}", "pid", &number),
                    locale::msg1("Force end only {pid}", "pid", &number),
                ];
                // A name past what a line can hold is left to its number.
                let process = if process.len() > 4096 {
                    &number
                } else {
                    process
                };
                locale::plural(
                    "This row stands for {count} processes. You can end all of them, or only process {pid}, {process}.\nAnything they have not saved will be lost.",
                    processes as u64,
                    &[("pid", &number), ("process", process)],
                )
            }
        };
        if long {
            detail.push('\n');
            detail.push_str(name);
        }
        labels.push(locale::text("Cancel").into());
        (title, detail, labels)
    }
    pub fn language_changed(&mut self) {
        for (base, column) in self.process_base.iter_mut().zip(&self.columns) {
            base.heading = column.title();
        }
        let _ = self.status.refresh_language();
        if let Some(question) = &mut self.question {
            let (title, detail, labels) = Self::end_question_words(
                question.asks,
                question.pid,
                &question.name,
                &question.process,
            );
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            question.view.reword(title, detail, &labels);
        }
        self.resized(self.width, self.height);
    }
    #[cfg(test)]
    fn say(&mut self, text: impl Into<String>) {
        let now = self.now();
        self.status.say_for(Words::plain(text), now, NOTICE_LIFE);
    }

    fn warn(&mut self, text: impl Into<String>) {
        let now = self.now();
        self.status.say_for(Words::trouble(text), now, NOTICE_LIFE);
    }

    pub fn rebuild(&mut self) {
        // Check before re-sorting (once per second on changing metrics) whether the selected row is
        // visible so it can be kept in sight instead of sliding off-screen.
        let followed = self
            .selected_index()
            .is_some_and(|index| self.in_view(index));
        let search = Query::new(self.filter.text());
        let previous = std::mem::take(&mut self.view);
        let running: std::collections::HashSet<(i32, u64)> = self
            .reading
            .processes
            .iter()
            .map(arrangement::identity)
            .collect();
        self.opened.retain(|process| running.contains(process));
        let sort = self.sort;
        let arranged = arrangement::arrange(
            self.arrangement,
            &self.reading.processes,
            !self.filter.is_empty(),
            |reading, title| matches_filter(reading, title, &search),
            &self.opened,
            &self.titles,
            |left, right| columns::compare(sort, left, right),
        );
        self.view = arranged.rows;
        self.shapes = arranged.shapes;
        if previous.len() != self.view.len()
            || previous.iter().zip(&self.view).any(|(left, right)| {
                (left.process.pid, left.process.start_ticks)
                    != (right.process.pid, right.process.start_ticks)
            })
        {
            self.scroll.reset_wheel();
        }
        // A process that has ended, or that the filter now hides, is not
        // something the button under the list may still be pointed at.
        self.selected = self.selected.and_then(|row| self.still_listed(row));
        let view = &self.view;
        let hidden = self.question.take_if(|question| {
            !view
                .iter()
                .any(|row| question.concerns(arrangement::identity(row)))
        });
        if let Some(question) = hidden {
            if !self
                .reading
                .processes
                .iter()
                .any(|row| question.concerns(arrangement::identity(row)))
            {
                self.say_for_process(
                    &question.name,
                    "{name} has already ended.",
                    "The process has already ended.",
                    None,
                    false,
                );
            }
        }
        if self
            .menu
            .as_ref()
            .is_some_and(|menu| self.menu_row(menu).is_none())
        {
            self.menu = None;
        }
        self.clamp_scroll();
        // A row that was in sight before the reordering is put back in sight
        // after it, moving the list as little as that takes. A row the reader
        // has scrolled away from is left where they left it.
        if followed {
            if let Some(index) = self.selected_index().filter(|index| !self.in_view(*index)) {
                self.scroll_to(index);
            }
        }
    }

    /// What the row at `index` stands for.
    pub fn row_id(&self, index: usize) -> Option<RowId> {
        let pid = self.view.get(index)?.process.pid;
        Some(match self.shapes.get(index).and_then(|shape| shape.app) {
            Some(_) => RowId::App(pid),
            None => RowId::Process(pid),
        })
    }

    pub fn index_of(&self, row: RowId) -> Option<usize> {
        (0..self.view.len()).find(|index| self.row_id(*index) == Some(row))
    }

    /// What stands for `row` in the list as it is now. An app that came to
    /// have several processes, or was left with one, or an app the list no
    /// longer groups, goes on under the process heading it, and the other way
    /// round. A process that stands hidden beside a row of its app is no reason
    /// to turn to the whole app.
    fn still_listed(&self, row: RowId) -> Option<RowId> {
        if self.index_of(row).is_some() {
            return Some(row);
        }
        let other = match row {
            RowId::App(pid) => RowId::Process(pid),
            RowId::Process(pid) => RowId::App(pid),
        };
        self.index_of(other)
            .filter(|index| {
                matches!(other, RowId::Process(_))
                    || matches!(self.shapes[*index].branch, Branch::Closed { .. })
            })
            .map(|_| other)
    }

    /// The row an open menu is about, while its process runs and is listed.
    fn menu_row(&self, menu: &ProcessMenu) -> Option<&ProcessReading> {
        self.index_of(menu.row)
            .map(|index| &self.view[index])
            .filter(|row| row.process.start_ticks == menu.start_ticks)
    }

    /// How many processes of a filtered list are there for matching, rather
    /// than to say where a match stands.
    pub fn matches(&self) -> usize {
        self.shapes
            .iter()
            .filter(|shape| !shape.context && shape.app.is_none())
            .count()
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.index_of(self.selected?)
    }

    pub fn selected_row(&self) -> Option<&ProcessReading> {
        self.selected_index().map(|index| &self.view[index])
    }

    fn history_sample(&self, selection: HistorySelection) -> Option<&Sample> {
        self.shown_samples()
            .iter()
            .map(Arc::as_ref)
            .filter(|sample| sample.taken == selection.taken)
            .filter_map(|sample| {
                let reading = self.drawn_reading(selection.metric, sample)?;
                Some((sample, reading))
            })
            .max_by(|(_, left), (_, right)| left.total_cmp(right))
            .map(|(sample, _)| sample)
    }

    /// The processes responsible for one historical graph column, busiest
    /// first for the resource whose graph is being inspected.
    pub fn process_breakdown(&self, selection: HistorySelection) -> Option<ProcessBreakdown<'_>> {
        let sample = self.history_sample(selection)?;
        let history = sample.processes.as_ref();
        let opt_total = |value: Option<u32>| value.map_or((false, 0), |total| (true, total));
        let (recorded, total) = match selection.metric {
            ProcessMetric::Cpu | ProcessMetric::Memory => (
                history.is_some(),
                history.map_or(0, |history| history.total),
            ),
            ProcessMetric::Gpu => opt_total(history.and_then(|h| h.gpu_total)),
            ProcessMetric::Vram => opt_total(history.and_then(|h| h.vram_total)),
            ProcessMetric::Network => opt_total(history.and_then(|h| h.network_total)),
            ProcessMetric::Disk => opt_total(history.and_then(|h| h.disk_total)),
            ProcessMetric::DiskWait => opt_total(history.and_then(|h| h.disk_wait_total)),
        };
        let sum_opt = |a: Option<u64>, b: Option<u64>| a.zip(b).map(|(x, y)| x.saturating_add(y));
        let sum_or_zero =
            |a: Option<u64>, b: Option<u64>| a.unwrap_or(0).saturating_add(b.unwrap_or(0));
        let mut rows = if recorded {
            history
                .map(|history| {
                    history
                        .processes
                        .iter()
                        .filter(|process| match selection.metric {
                            ProcessMetric::Gpu => {
                                record::include_in_gpu_breakdown(process.gpu, process.vram)
                            }
                            ProcessMetric::Vram => process.vram.is_some_and(|bytes| bytes > 0),
                            ProcessMetric::Network => {
                                sum_opt(process.received, process.sent).is_some_and(|n| n > 0)
                            }
                            ProcessMetric::Cpu | ProcessMetric::Memory => true,
                            ProcessMetric::Disk => sum_opt(process.disk_read, process.disk_written)
                                .is_some_and(|n| n > 0),
                            ProcessMetric::DiskWait => {
                                process.disk_waited.is_some_and(|waited| waited > 0.0)
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        rows.sort_by(|left, right| {
            let usage = match selection.metric {
                ProcessMetric::Cpu => match (left.cpu, right.cpu) {
                    (Some(left), Some(right)) => right.total_cmp(&left),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                },
                ProcessMetric::Memory => right.memory.cmp(&left.memory),
                ProcessMetric::Gpu => right.gpu.unwrap_or(0.0).total_cmp(&left.gpu.unwrap_or(0.0)),
                ProcessMetric::Vram => right.vram.unwrap_or(0).cmp(&left.vram.unwrap_or(0)),
                ProcessMetric::Network => sum_or_zero(right.received, right.sent)
                    .cmp(&sum_or_zero(left.received, left.sent)),
                ProcessMetric::Disk => sum_or_zero(right.disk_read, right.disk_written)
                    .cmp(&sum_or_zero(left.disk_read, left.disk_written)),
                ProcessMetric::DiskWait => right
                    .disk_waited
                    .unwrap_or(0.0)
                    .total_cmp(&left.disk_waited.unwrap_or(0.0)),
            };
            usage.then_with(|| left.pid.cmp(&right.pid))
        });
        rows.truncate(PROCESS_LEGEND_LIMIT);
        let total = usize::try_from(total).unwrap_or(usize::MAX);
        let unassigned_network = (selection.metric == ProcessMetric::Network)
            .then(|| {
                let history = history?;
                Some(ProcessNetwork {
                    received_per_second: history.network_unassigned_received?,
                    sent_per_second: history.network_unassigned_sent?,
                })
            })
            .flatten()
            .filter(|network| network.total_per_second() > 0);
        Some(ProcessBreakdown {
            sample,
            remaining: total.saturating_sub(rows.len()),
            rows,
            unassigned_network,
            recorded,
        })
    }

    #[cfg(test)]
    pub fn visible_rows(&self) -> usize {
        layout::processes(self).table.visible
    }

    fn clamp_scroll(&mut self) {
        let extent = layout::processes(self).table.extent();
        self.scroll.clamp(extent);
    }

    pub const SCROLL_ACTION: WidgetSource = widget_source!(Action);

    pub fn scroll_wheel(&mut self, wheel: seeddesk_app_widgets::scroll_view::Wheel) -> bool {
        if let Some((list, menu)) = layout::process_menu(self).zip(self.menu.as_mut()) {
            let window = Rect::new(0, 0, self.width, self.height);
            let over = self.pointer.and_then(|(x, y)| {
                menu.lists(&list)
                    .into_iter()
                    .flatten()
                    .find(|(_, placed, _)| placed.holds(f64::from(x), f64::from(y)))
            });
            if let Some((scroll, _, rows)) = over {
                self.wheel_target = None;
                let moved = scroll.wheel(rows, window, &layout::menu_style(), wheel);
                if moved {
                    self.buttons.cancel();
                }
                return moved;
            }
        }
        if let Some((placed, menu)) = layout::column_menu(self).zip(self.column_menu.as_mut()) {
            let over = self
                .pointer
                .is_some_and(|(x, y)| placed.placed.holds(f64::from(x), f64::from(y)));
            if over {
                let window = Rect::new(0, 0, self.width, self.height);
                self.wheel_target = None;
                let moved = menu
                    .scroll
                    .wheel(&placed.rows, window, &layout::menu_style(), wheel);
                if moved {
                    self.buttons.cancel();
                }
                return moved;
            }
        }
        let disk = self.disk_list().filter(|list| {
            self.pointer
                .is_some_and(|(x, y)| Rect::from(list.frame).holds(f64::from(x), f64::from(y)))
        });
        let target = (self.tab, disk.is_some());
        if self.wheel_target != Some(target) {
            self.scroll.reset_wheel();
            self.storage_scroll.reset_wheel();
            self.performance_scroll.reset_wheel();
            self.stall_scroll.reset_wheel();
            self.disk_wheel.reset_wheel();
            self.wheel_target = Some(target);
        }
        if let Some(list) = disk {
            let extent = seeddesk_app_widgets::scroll_view::Extent::new(list.count(), list.rows);
            if self.disk_wheel.offset() != list.first {
                self.disk_wheel.set(list.first, extent);
            }
            let height = list
                .option(list.first)
                .map_or(theme::row_height(), |row| row.height);
            let moved = self
                .disk_wheel
                .wheel(wheel, WHEEL_ROWS, f64::from(height), extent);
            let delta = self.disk_wheel.offset() as isize - list.first as isize;
            self.disk_chooser.scroll(delta, list.count(), list.rows);
            return moved;
        }
        let extent = match self.tab {
            Tab::Processes => layout::processes(self).table.extent(),
            Tab::Performance => return self.performance_wheel(wheel),
            Tab::Stalls => layout::stalls(self).table.extent(),
        };
        match self.tab {
            Tab::Processes => {
                self.scroll
                    .wheel(wheel, WHEEL_ROWS, f64::from(theme::row_height()), extent)
            }
            Tab::Performance => false,
            Tab::Stalls => {
                self.stall_scroll
                    .wheel(wheel, WHEEL_ROWS, f64::from(theme::row_height()), extent)
            }
        }
    }

    /// The wheel on the Performance page. Over the SSD table's rows it moves
    /// them, and once they can go no further that way, the page; anywhere
    /// else it moves the page.
    fn performance_wheel(&mut self, wheel: seeddesk_app_widgets::scroll_view::Wheel) -> bool {
        let page = layout::performance(self);
        let over_rows = self.pointer.is_some_and(|(x, y)| {
            let (x, y) = (f64::from(x), f64::from(y));
            page.sees(x, y) && page.storage.table.body.holds(x, y)
        });
        let towards_end = if wheel.notches != 0 {
            wheel.notches > 0
        } else {
            wheel.pixels > 0.0
        };
        if over_rows {
            let rows = page.storage.table.extent();
            let at_end = if towards_end {
                self.storage_scroll.within(rows) >= rows.furthest()
            } else {
                self.storage_scroll.within(rows) == 0
            };
            if !at_end {
                self.performance_scroll.reset_wheel();
                return self.storage_scroll.wheel(
                    wheel,
                    WHEEL_ROWS,
                    f64::from(theme::row_height()),
                    rows,
                );
            }
            self.storage_scroll.reset_wheel();
        }
        let notch = WHEEL_ROWS * usize::try_from(theme::row_height()).unwrap_or(1);
        let moved = self
            .performance_scroll
            .wheel(wheel, notch, 1.0, page.extent);
        if moved {
            // The list hangs from its field, which has moved.
            self.disk_chooser.close();
        }
        moved
    }

    fn clamp_storage_scroll(&mut self) {
        let extent = layout::performance(self).storage.table.extent();
        self.storage_scroll.clamp(extent);
        self.clamp_performance_scroll();
    }

    fn clamp_performance_scroll(&mut self) {
        let extent = layout::performance(self).extent;
        self.performance_scroll.clamp(extent);
    }

    fn reveal_storage(&mut self) -> bool {
        let page = layout::performance(self);
        // Where the table stands on the whole page, however it is scrolled.
        let offset = i64::try_from(self.performance_scroll.within(page.extent)).unwrap_or(0);
        let start = i64::from(page.storage.frame.y - page.viewport.y) + offset;
        let start = usize::try_from(start).unwrap_or(0);
        let length = usize::try_from(page.storage.frame.height).unwrap_or(0);
        self.performance_scroll.reveal(start, length, page.extent)
    }

    /// Take in the rows as they are now. Under the pointer every row keeps its
    /// place and only its figures follow, until the pointer leaves.
    fn stalls_read(&mut self, findings: Vec<StallRow>) {
        let over = self.over_stall_rows();
        // Leaving one tab for another moves no pointer: what still waited for
        // it to leave is older than what was just read.
        self.stall_list.pointer(over);
        if over {
            for row in &mut self.stall_findings {
                let key = row.key();
                if let Some(now) = findings.iter().find(|now| now.key() == key) {
                    *row = now.clone();
                }
            }
        }
        if let Some(findings) = self.stall_list.offer(findings) {
            self.show_stalls(findings);
        }
    }

    fn show_stalls(&mut self, findings: Vec<StallRow>) {
        let extent = layout::stalls(self).table.extent();
        let followed = self
            .selected_stall_index()
            .is_some_and(|index| self.stall_scroll.shows(index, 1, extent));
        self.stall_findings = findings;
        self.clamp_stall_scroll();
        match self.selected_stall_index() {
            None => self.selected_stall = None,
            Some(index) if followed => self.reveal_stall(index),
            Some(_) => {}
        }
    }

    /// Whether the pointer is over the rows of the Frame stalls table.
    fn over_stall_rows(&self) -> bool {
        matches!(self.hovered(), Some(Control::StallRow(_)))
    }

    /// Let the rows take their new order once the pointer is off them.
    fn settle_stalls(&mut self) -> bool {
        let over = self.over_stall_rows();
        let Some(findings) = self.stall_list.pointer(over) else {
            return false;
        };
        self.show_stalls(findings);
        true
    }

    fn reveal_stall(&mut self, index: usize) {
        let extent = layout::stalls(self).table.extent();
        self.stall_scroll.reveal(index, 1, extent);
    }

    #[must_use]
    pub fn selected_stall_index(&self) -> Option<usize> {
        let selected = self.selected_stall.as_ref()?;
        self.stall_findings
            .iter()
            .position(|row| row.key() == *selected)
    }

    fn selected_stall_row(&self) -> Option<&StallRow> {
        self.stall_findings.get(self.selected_stall_index()?)
    }

    fn select_stall(&mut self, index: usize) -> bool {
        let Some(key) = self.stall_findings.get(index).map(StallRow::key) else {
            return false;
        };
        let changed = self.selected_stall.as_ref() != Some(&key);
        self.selected_stall = Some(key);
        let before = self.stall_scroll.offset();
        self.reveal_stall(index);
        changed || self.stall_scroll.offset() != before
    }

    /// The listed process that drew the selected row's worst frame. The
    /// record outlives its processes, and their numbers are given out again:
    /// one that started after that frame is another process.
    fn stall_process(&self) -> Option<(i32, u64)> {
        if self.machine.is_some() {
            return None;
        }
        let (pid, drawn_at) = self.selected_stall_row()?.process()?;
        self.reading
            .processes
            .iter()
            .map(|row| &row.process)
            .find(|process| {
                process.pid == pid && process.started_at.is_none_or(|at| at <= drawn_at + 1)
            })
            .map(|process| (process.pid, process.start_ticks))
    }

    fn copy_diagnosis(&mut self) {
        self.copy_request = self
            .selected_stall_row()
            .map(|row| crate::paint::stall_diagnosis(self, row));
    }

    fn clamp_stall_scroll(&mut self) {
        let extent = layout::stalls(self).table.extent();
        self.stall_scroll.clamp(extent);
    }

    /// Whether one place in the list is a whole row on the screen. The row
    /// the bottom of the list cuts in half is drawn but is not in sight.
    fn in_view(&self, index: usize) -> bool {
        let extent = layout::processes(self).table.extent();
        self.scroll.shows(index, 1, extent)
    }

    fn scroll_to(&mut self, index: usize) {
        let extent = layout::processes(self).table.extent();
        self.scroll.reveal(index, 1, extent);
    }

    fn select_at(&mut self, index: usize) -> bool {
        let Some(row) = self.row_id(index) else {
            return false;
        };
        let changed = self.selected != Some(row);
        self.selected = Some(row);
        self.scroll_to(index);
        changed
    }

    fn move_selection(&mut self, key: Key) -> bool {
        let Some(target) = layout::processes(self)
            .table
            .moved(key, self.selected_index())
        else {
            return false;
        };
        let before = self.scroll.offset();
        self.select_at(target) || self.scroll.offset() != before
    }

    pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

    /// Single source of truth for surface-local hit-testing, shared by painting, hovering,
    /// clicking, and **Point at...** so they cannot disagree.
    pub fn control_at(&self, x: f64, y: f64) -> Option<Control> {
        if let Some(hit) = self.covering_at(x, y) {
            return hit;
        }
        let frame = layout::frame(self);
        self.strip_control(&frame, x, y)
            .or_else(|| self.page_control(&layout::page(self, frame.body), x, y))
    }

    /// The same answer from a window already laid out, for a pass that asks
    /// about many places in it.
    pub fn control_on(&self, laid: &layout::Laid, x: f64, y: f64) -> Option<Control> {
        self.covering_at(x, y).unwrap_or_else(|| {
            self.strip_control(&laid.frame, x, y)
                .or_else(|| self.page_control(&laid.page, x, y))
        })
    }

    /// What a question, a dialog or an open menu answers for a place: the
    /// control on it, or none for a place it only covers. Nothing at all
    /// leaves the place to the window underneath.
    #[allow(clippy::option_option)]
    fn covering_at(&self, x: f64, y: f64) -> Option<Option<Control>> {
        // A question is a question: nothing behind it can be pressed until it
        // has been answered.
        if self.question.is_some() {
            return Some(None);
        }
        if self.adding.is_some() {
            return Some(
                layout::add_machine(self)
                    .and_then(|dialog| dialog.part_at(x, y))
                    .map(Control::Adding),
            );
        }
        if let Some(hit) = hit_combobox_list(self.machine_list(), x, y, Control::MachineOption) {
            return Some(hit);
        }
        if let Some(menu) = layout::process_menu(self) {
            if let Some(item) = menu.item_at(x, y) {
                return Some(Some(Control::MenuItem(item)));
            }
            if menu.holds(x, y) {
                return Some(None);
            }
        }
        if let Some(menu) = layout::column_menu(self) {
            if let Some(choice) = menu.placed.action_at(&menu.rows, x, y) {
                return Some(Some(Control::ColumnChoice(choice)));
            }
            if menu.placed.holds(x, y) {
                return Some(None);
            }
        }
        None
    }

    /// The control of the strip above the page.
    fn strip_control(&self, frame: &layout::Frame, x: f64, y: f64) -> Option<Control> {
        if let Some(tabs::Part::Tab(index)) = frame.tabs.part_at(x, y) {
            return Tab::ALL.get(index).map(|tab| Control::Page(*tab));
        }
        if frame.machine_chooser.holds(x, y) {
            return Some(Control::MachineChooser);
        }
        if frame.freeze.holds(x, y) {
            return Some(Control::Freeze);
        }
        if frame.marker.holds(x, y) {
            if let Some(marker) = self.remote_marker().filter(|marker| marker.pressable()) {
                return Some(Control::Marker(marker));
            }
        }
        None
    }

    fn page_control(&self, page: &layout::Page, x: f64, y: f64) -> Option<Control> {
        match page {
            layout::Page::Processes(page) => self.processes_control(page, x, y),
            layout::Page::Performance(page) => self.performance_control(page, x, y),
            layout::Page::Stalls(page) => Self::stalls_control(page, x, y),
        }
    }

    fn performance_control(&self, page: &layout::Performance, x: f64, y: f64) -> Option<Control> {
        if let Some(hit) = hit_combobox_list(self.disk_list(), x, y, Control::DiskOption) {
            return hit;
        }
        // The pinned breakdown covers what is under it, and is text to
        // select rather than a control.
        if self.over_pinned_legend(x, y) {
            return None;
        }
        if let Some(index) = seeddesk_app_widgets::choice::hit(&page.time_windows, x, y) {
            return TimeWindow::ALL
                .get(index)
                .map(|each| Control::TimeWindow(*each));
        }
        // An empty gutter, on a page with nothing to scroll, is no control.
        if page.bar.is_shown() && page.bar.track.holds(x, y) {
            return Some(Control::PageScrollbar);
        }
        // What the page has scrolled out of sight cannot be pressed.
        if !page.sees(x, y) {
            return None;
        }
        if page.disk_chooser.holds(x, y) {
            return Some(Control::DiskChooser);
        }
        page.storage
            .table
            .bar
            .track
            .holds(x, y)
            .then_some(Control::StorageScrollbar)
    }

    fn stalls_control(page: &layout::Stalls, x: f64, y: f64) -> Option<Control> {
        for (area, control) in [
            (page.copy, Control::CopyDiagnosis),
            (page.jump, Control::JumpToProcess),
            (page.clear, Control::ClearStalls),
        ] {
            if area.holds(x, y) {
                return Some(control);
            }
        }
        if page.table.bar.track.holds(x, y) {
            return Some(Control::StallScrollbar);
        }
        page.table.row_at(x, y).map(Control::StallRow)
    }

    fn processes_control(&self, page: &layout::Processes, x: f64, y: f64) -> Option<Control> {
        if page.filter.holds(x, y) {
            return Some(Control::Filter);
        }
        if let Some(index) = seeddesk_app_widgets::choice::hit(&page.arrangements, x, y) {
            return Arrangement::ALL
                .get(index)
                .map(|each| Control::Arrangement(*each));
        }
        if page.find_window.holds(x, y) {
            return Some(Control::FindWindow);
        }
        if page.end_task.holds(x, y) {
            return Some(Control::EndTask);
        }
        match page.table.part_at(&self.process_columns(), x, y)? {
            Part::Divider(index) => Some(Control::ColumnDivider(index)),
            Part::Heading(index) => self
                .columns
                .get(index)
                .map(|column| Control::Heading(*column)),
            Part::Thumb => Some(Control::ScrollThumb),
            Part::Track => Some(Control::ScrollTrack),
            Part::Row(index) => {
                let row = self.row_id(index)?;
                let on_arrow = self
                    .shapes
                    .get(index)
                    .is_some_and(|shape| shape.branch.has_children())
                    && layout::disclosure(self, &page.table, index)
                        .is_some_and(|area| area.holds(x, y));
                Some(if on_arrow {
                    Control::Disclosure(row)
                } else {
                    Control::Row(row)
                })
            }
            Part::AcrossThumb | Part::AcrossTrack | Part::Empty => None,
        }
    }

    pub fn hovered(&self) -> Option<Control> {
        let (x, y) = self.pointer?;
        self.control_at(f64::from(x), f64::from(y))
    }

    pub fn hovered_on(&self, laid: &layout::Laid) -> Option<Control> {
        let (x, y) = self.pointer?;
        self.control_on(laid, f64::from(x), f64::from(y))
    }

    pub const HISTORY_HIT_TEST: WidgetSource = widget_source!(HitTest);

    /// Which recorded reading the pointer is asking to have explained: the
    /// highest of the column it is over. Blank columns have none, and while a
    /// breakdown is pinned the pointer asks for no other.
    pub fn hovered_history_selection(&self) -> Option<HistorySelection> {
        if self.pinned.is_some() {
            return None;
        }
        self.pointed_history_column()
            .map(|(selection, _)| selection)
    }

    /// The breakdown on a `page` laid out already: the one pinned, or else the
    /// one hovered.
    pub fn shown_history_selection_on(
        &self,
        page: &layout::Performance,
    ) -> Option<HistorySelection> {
        if self.pinned.is_some() {
            return self.pinned_history();
        }
        self.pointed_history_column_on(page)
            .map(|(selection, _)| selection)
    }

    #[cfg(test)]
    pub fn shown_history_selection(&self) -> Option<HistorySelection> {
        self.shown_history_selection_on(&layout::performance(self))
    }

    pub fn pinned_history(&self) -> Option<HistorySelection> {
        Some(
            self.pinned
                .filter(|_| self.tab == Tab::Performance)?
                .selection,
        )
    }

    /// How far along its graph the pinned breakdown's box stands.
    pub fn pinned_along(&self) -> Option<i32> {
        Some(self.pinned?.along)
    }

    /// Whether the pointer can be asking a graph anything at all.
    fn pointing_at_the_page(&self) -> bool {
        self.pointer.is_some()
            && self.tab == Tab::Performance
            && self.question.is_none()
            && self.adding.is_none()
            && !self.disk_chooser.is_open()
            && !self.machine_chooser.is_open()
    }

    fn pointed_history_column(&self) -> Option<(HistorySelection, i32)> {
        self.pointing_at_the_page()
            .then(|| self.pointed_history_column_on(&layout::performance(self)))?
    }

    fn pointed_history_column_on(
        &self,
        page: &layout::Performance,
    ) -> Option<(HistorySelection, i32)> {
        if !self.pointing_at_the_page() {
            return None;
        }
        let (x, y) = self.pointer?;
        if !page.sees(f64::from(x), f64::from(y)) {
            return None;
        }
        let (metric, plot) = ProcessMetric::ALL
            .into_iter()
            .map(|metric| (metric, page.meter(metric).plot))
            .find(|(_, plot)| plot.holds(f64::from(x), f64::from(y)))?;
        let columns = self.timeline().across(plot.width);
        let column = columns.at_pixel(x - plot.x)?;
        let peak = columns.peak_sample(self.shown_samples(), column, |sample| {
            let total = match metric {
                ProcessMetric::Network => {
                    sample.received.unwrap_or(0) as f64 + sample.sent.unwrap_or(0) as f64
                }
                _ => 0.0,
            };
            Some((self.drawn_reading(metric, sample)?, total))
        })?;
        Some((
            HistorySelection {
                metric,
                taken: peak.sample.taken,
                among: (peak.first < peak.last).then_some((peak.first, peak.last)),
            },
            columns.pixels(column).0,
        ))
    }

    /// Stand the pinned box beside its column again, where the graphs under it
    /// were laid out anew.
    fn stand_pin_by_its_column(&mut self) {
        let Some(selection) = self.pinned_history() else {
            return;
        };
        let plot = layout::performance(self).meter(selection.metric).plot;
        let columns = self.timeline().across(plot.width);
        if let Some(pinned) = &mut self.pinned {
            // One that is further back than the graphs go stands at their edge.
            pinned.along = columns
                .of(selection.taken)
                .map_or(0, |column| columns.pixels(column).0);
        }
    }

    /// A pinned reading that is no longer kept has nothing left to say.
    fn forget_lost_pin(&mut self) {
        if self
            .pinned
            .is_some_and(|pinned| self.history_sample(pinned.selection).is_none())
        {
            self.pinned = None;
        }
    }

    /// Whether a point is on the pinned breakdown, unless a dialog stands in
    /// front of it.
    fn over_pinned_legend(&self, x: f64, y: f64) -> bool {
        self.pinned_history()
            .filter(|_| self.question.is_none() && self.adding.is_none())
            .and_then(|selection| layout::process_legend(self, selection))
            .is_some_and(|legend| legend.area.holds(x, y))
    }

    fn show_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.pinned = None;
            // A heading or a divider still held is on the page that is left.
            self.column_reorder.cancel();
            self.widths.release();
        }
    }

    pub fn tab_strip(&self) -> [tabs::Tab<'static>; 3] {
        Tab::ALL.map(|tab| tabs::Tab::new(tab.title()).chosen(self.tab == tab))
    }

    #[cfg(test)]
    pub fn button_state(&self, control: Control) -> ButtonState {
        self.button_state_under(control, self.hovered())
    }

    /// The state of `control` while the pointer is on `hovered`, for a pass
    /// that has found that out once for every control it draws.
    pub fn button_state_under(&self, control: Control, hovered: Option<Control>) -> ButtonState {
        self.buttons
            .state(&control, hovered.as_ref(), self.enabled(control))
    }

    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        if let Some(question) = &self.question {
            return question
                .view
                .hovered()
                .map(|index| question.view.state(index));
        }
        let control = self.hovered()?;
        match control {
            Control::FindWindow
            | Control::EndTask
            | Control::CopyDiagnosis
            | Control::JumpToProcess
            | Control::ClearStalls
            | Control::DiskChooser
            | Control::DiskOption(_)
            | Control::MachineChooser
            | Control::MachineOption(_)
            | Control::Marker(_)
            | Control::Arrangement(_)
            | Control::TimeWindow(_)
            | Control::Freeze
            | Control::Adding(_) => Some(self.button_state_under(control, Some(control))),
            Control::MenuItem(_)
            | Control::ColumnChoice(_)
            | Control::Disclosure(_)
            | Control::Page(_)
            | Control::Heading(_)
            | Control::ColumnDivider(_)
            | Control::Row(_)
            | Control::StallRow(_)
            | Control::Filter
            | Control::ScrollThumb
            | Control::ScrollTrack
            | Control::StorageScrollbar
            | Control::StallScrollbar
            | Control::PageScrollbar => None,
        }
    }

    pub fn wants_column_resize_cursor(&self) -> bool {
        self.widths.resizing().is_some()
            || matches!(self.hovered(), Some(Control::ColumnDivider(_)))
    }

    pub fn enabled(&self, control: Control) -> bool {
        match control {
            Control::EndTask => {
                self.selected.is_some() && self.machine.is_none() && self.control_fault.is_none()
            }
            Control::FindWindow => !self.finding_window && self.machine.is_none(),
            Control::CopyDiagnosis => self.selected_stall_index().is_some(),
            Control::JumpToProcess => self.stall_process().is_some(),
            Control::ClearStalls => {
                !self.stall_findings.is_empty() && !self.clearing_stalls && self.machine.is_none()
            }
            Control::MenuItem(item) => self
                .menu
                .as_ref()
                .is_some_and(|menu| self.menu_enables(menu, item)),
            _ => true,
        }
    }

    fn menu_enables(&self, menu: &ProcessMenu, item: MenuItem) -> bool {
        match item {
            MenuItem::CopyName => return true,
            MenuItem::CopyPid => return matches!(menu.row, RowId::Process(_)),
            MenuItem::CopyCommand => return !menu.command.is_empty(),
            MenuItem::Cores(_) | MenuItem::GiveBackCores => {}
            _ if menu.place(item).is_none() => return false,
            _ => {}
        }
        // Everything else is done on the scheduling lane.
        if menu.remote || self.control_fault.is_some() {
            return false;
        }
        match item {
            MenuItem::Pause | MenuItem::Resume => {
                let Some(target) = menu.suspension.as_ref() else {
                    return false;
                };
                // Stopped is what the last reading saw; a pause this window
                // sent counts as well, so Resume never waits for a reading.
                let stopped = target.state == crate::system::State::Stopped
                    || self.resume_targets.contains_key(&target.identity());
                !self.suspension_pending(target) && (item == MenuItem::Resume) == stopped
            }
            MenuItem::EndBranch => self.branch_end_active.is_none() && menu.branch.len() > 1,
            MenuItem::EndTask => true,
            _ => !self
                .scheduling_active
                .contains_key(&(menu.pid, menu.start_ticks)),
        }
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        if self.menu.as_ref().is_some_and(ProcessMenu::scrollbar_held) {
            if let Some((placed, menu)) = layout::process_menu(self).zip(self.menu.as_mut()) {
                let window = Rect::new(0, 0, self.width, self.height);
                for (scroll, placed, rows) in menu.lists(&placed).into_iter().flatten() {
                    if scroll.held() {
                        scroll.drag(placed, rows, window, &layout::menu_style(), x, y);
                    }
                }
                self.buttons.cancel();
                self.pointer = Some((whole_pixel(x), whole_pixel(y)));
                return true;
            }
        }
        if let Some((placed, menu)) = layout::column_menu(self)
            .zip(self.column_menu.as_mut())
            .filter(|(_, menu)| menu.scroll.held())
        {
            let window = Rect::new(0, 0, self.width, self.height);
            menu.scroll.drag(
                &placed.placed,
                &placed.rows,
                window,
                &layout::menu_style(),
                x,
                y,
            );
            self.buttons.cancel();
            self.pointer = Some((whole_pixel(x), whole_pixel(y)));
            return true;
        }
        let position = Some((whole_pixel(x), whole_pixel(y)));
        if position == self.pointer {
            return false;
        }
        let before = self.hovered();
        let breakdown_before = self.hovered_history_selection();
        self.pointer = position;
        if self.question.is_some() {
            self.place_end_question();
            return self.question.as_mut().unwrap().view.pointer_moved(position);
        }
        // Lighting an option of an open list moves nothing under the pointer.
        let hovered = self.hovered();
        if let Some(Control::DiskOption(option)) = hovered {
            self.disk_chooser
                .highlight(option, self.disk_option_count());
        }
        if let Some(Control::MachineOption(option)) = hovered {
            self.machine_chooser
                .highlight(option, self.machine_options().len());
        }
        if let Some(menu) = &mut self.menu {
            menu_hovered(menu, hovered);
        }
        self.column_menu_hovered(hovered);
        // The headings and their dividers stand on this one page.
        if self.tab == Tab::Processes {
            let table = layout::processes(self).table;
            let rows = self.column_rows(&table);
            let reordering = self.column_reorder.motion(
                seeddesk_app_widgets::reorder::Axis::Horizontal,
                table.header,
                &rows,
                x,
                y,
            );
            if self.column_reorder.dragging() {
                self.buttons.cancel();
                return reordering;
            }
        }
        let dragged = self.drag_thumb(x, y)
            || (self.tab == Tab::Processes && {
                let columns = self.process_columns();
                self.widths.drag(&columns, whole_pixel(x))
            });
        let settled = self.settle_stalls();
        dragged
            || settled
            || before != self.hovered()
            || breakdown_before != self.hovered_history_selection()
    }

    pub fn pointer_left(&mut self) -> bool {
        let hovered = self.hovered().is_some() || self.hovered_history_selection().is_some();
        let armed = self.buttons.cancel() | self.column_reorder.cancel();
        self.pointer = None;
        if let Some(question) = &mut self.question {
            question.view.pointer_moved(None);
            question.view.press();
        }
        // A drag keeps its grip: a pointer that slid out of the window while
        // moving a scrollbar or column divider has not let go of it.
        hovered | armed | self.settle_stalls()
    }

    pub fn press(&mut self) -> bool {
        self.wheel_target = None;
        if self.question.is_some() {
            self.place_end_question();
            let question = &mut self.question.as_mut().unwrap().view;
            question.pointer_moved(self.pointer);
            question.press();
            return true;
        }
        if let (Some(placed), Some(menu), Some((x, y))) =
            (layout::process_menu(self), self.menu.as_mut(), self.pointer)
        {
            let window = Rect::new(0, 0, self.width, self.height);
            let style = layout::menu_style();
            let (x, y) = (f64::from(x), f64::from(y));
            if menu
                .lists(&placed)
                .into_iter()
                .flatten()
                .any(|(scroll, placed, rows)| scroll.press(placed, rows, window, &style, x, y))
            {
                self.buttons.cancel();
                return true;
            }
        }
        if let (Some(placed), Some(menu), Some((x, y))) = (
            layout::column_menu(self),
            self.column_menu.as_mut(),
            self.pointer,
        ) {
            let window = Rect::new(0, 0, self.width, self.height);
            let (x, y) = (f64::from(x), f64::from(y));
            let style = layout::menu_style();
            if menu
                .scroll
                .press(&placed.placed, &placed.rows, window, &style, x, y)
            {
                self.buttons.cancel();
                return true;
            }
        }
        let control = self.hovered();
        // Dismissing the open disk chooser consumes the press so widgets underneath are not
        // activated.
        if self.disk_chooser.is_open()
            && !matches!(control, Some(Control::DiskOption(_) | Control::DiskChooser))
        {
            self.disk_chooser.close();
            self.buttons.press(None);
            return true;
        }
        if self.machine_chooser.is_open()
            && !matches!(
                control,
                Some(Control::MachineOption(_) | Control::MachineChooser)
            )
        {
            self.machine_chooser.close();
            self.buttons.press(None);
            return true;
        }
        if self.menu.is_some() && !matches!(control, Some(Control::MenuItem(_))) {
            self.menu = None;
            self.buttons.press(None);
            return true;
        }
        if self.column_menu.is_some() && !matches!(control, Some(Control::ColumnChoice(_))) {
            self.column_menu = None;
            self.buttons.press(None);
            return true;
        }
        let mut unpinned = false;
        if self.tab == Tab::Performance {
            // Nothing here reacts to a press on the pinned breakdown, which is
            // what lets the press select its text.
            if self
                .pointer
                .is_some_and(|(x, y)| self.over_pinned_legend(f64::from(x), f64::from(y)))
            {
                self.buttons.press(None);
                return false;
            }
            if let Some((selection, along)) = self.pointed_history_column() {
                self.pinned = Some(Pinned { selection, along });
                self.storage_focused = false;
                self.buttons.press(None);
                return true;
            }
            unpinned = self.pinned.take().is_some();
        }
        // Pressing outside the filter returns keyboard focus to the list; an active modal question
        // blocks presses behind it.
        let mut changed = unpinned
            | (self.question.is_none()
                && self.filter.set_focused(control == Some(Control::Filter)));
        if self.tab == Tab::Performance && self.question.is_none() {
            let page = layout::performance(self);
            let on_table = self.pointer.is_some_and(|(x, y)| {
                let (x, y) = (f64::from(x), f64::from(y));
                page.sees(x, y) && page.storage.frame.holds(x, y)
            });
            changed |= self.storage_focused != on_table;
            self.storage_focused = on_table;
        }
        match control {
            Some(Control::Row(row)) => {
                changed |= self.selected != Some(row);
                self.selected = Some(row);
                changed |= self.buttons.press(None);
            }
            Some(Control::StallRow(index)) => {
                changed |= self.select_stall(index);
                changed |= self.buttons.press(None);
            }
            Some(Control::Disclosure(row)) => {
                // The branch looked into is the one chosen, which is also what
                // keeps it in sight as the list moves.
                changed |= self.selected != Some(row);
                self.selected = Some(row);
                changed |= self.toggle_branch(row);
                changed |= self.buttons.press(None);
            }
            Some(Control::ScrollThumb | Control::ScrollTrack) => {
                self.hold_scrollbar(Control::ScrollThumb);
                self.buttons.press(None);
                changed = true;
            }
            Some(Control::ColumnDivider(divider)) => {
                if let Some((x, _)) = self.pointer {
                    let columns = self.process_columns();
                    self.widths
                        .press(&layout::processes(self).table, &columns, divider, x);
                }
                self.buttons.press(None);
                changed = true;
            }
            Some(
                control @ (Control::StorageScrollbar
                | Control::StallScrollbar
                | Control::PageScrollbar),
            ) => {
                self.hold_scrollbar(control);
                self.buttons.press(None);
                changed = true;
            }
            Some(Control::Heading(column)) => {
                if let (Some(index), Some((x, y))) =
                    (self.columns.iter().position(|c| *c == column), self.pointer)
                {
                    self.column_reorder.press(
                        index,
                        self.columns.len(),
                        f64::from(x),
                        f64::from(y),
                    );
                }
                changed |= self.buttons.press(Some(Control::Heading(column)));
            }
            other => changed |= self.buttons.press(other),
        }
        changed
    }

    pub fn release(&mut self) -> bool {
        if self.question.is_some() {
            self.place_end_question();
            let question = &mut self.question.as_mut().unwrap().view;
            question.pointer_moved(self.pointer);
            let outcome = question.release();
            self.answer_end_question(outcome);
            return true;
        }
        if self
            .menu
            .as_mut()
            .is_some_and(|menu| menu.scroll.release() | menu.core_scroll.release())
        {
            self.buttons.cancel();
            return true;
        }
        if self
            .column_menu
            .as_mut()
            .is_some_and(|menu| menu.scroll.release())
        {
            self.buttons.cancel();
            return true;
        }
        let reordered = self.column_reorder.dragging();
        if let Some(m) = self.column_reorder.release(self.columns.len()) {
            self.reorder_columns(m);
        }
        if reordered {
            self.buttons.cancel();
            return true;
        }
        let dragged = self.scroll.release()
            | self.storage_scroll.release()
            | self.stall_scroll.release()
            | self.performance_scroll.release()
            | self.widths.release();
        if dragged {
            return true;
        }
        let hovered = self.hovered();
        let Some(control) = self.buttons.release(hovered.as_ref()) else {
            return false;
        };
        if !self.enabled(control) {
            return true;
        }
        self.activate(control);
        true
    }

    pub fn secondary_press(&mut self) -> bool {
        if self.question.is_some() {
            return false;
        }
        if self.adding.is_some() {
            return false;
        }
        let closed = self.menu.take().is_some()
            | self.column_menu.take().is_some()
            | self.disk_chooser.close()
            | self.machine_chooser.close();
        let Some(anchor) = self.pointer else {
            return closed;
        };
        let row = match self.hovered() {
            Some(Control::Row(row)) => row,
            Some(Control::Heading(_) | Control::ColumnDivider(_)) => {
                self.buttons.cancel();
                self.column_reorder.cancel();
                self.filter.set_focused(false);
                self.open_column_menu(anchor);
                return true;
            }
            _ => return closed,
        };
        // A primary press still held is not one this menu may complete.
        self.buttons.cancel();
        self.selected = Some(row);
        self.filter.set_focused(false);
        self.open_menu(row, anchor);
        true
    }

    fn open_menu(&mut self, id: RowId, anchor: (i32, i32)) {
        let Some(row) = self.index_of(id).map(|index| &self.view[index]) else {
            return;
        };
        let (pid, start_ticks) = arrangement::identity(row);
        let processes = &self.reading.processes;
        let branch = arrangement::branch(processes, (pid, start_ticks)).unwrap_or_default();
        let remote = self.machine.is_some();
        self.menu_epoch = self.menu_epoch.wrapping_add(1);
        self.pending_cores = None;
        self.cores_question = None;
        self.menu = Some(ProcessMenu {
            row: id,
            pid,
            start_ticks,
            name: row.process.name.clone(),
            command: row.process.command.clone(),
            remote,
            heads_everything: matches!(id, RowId::App(_))
                && arrangement::members(processes, (pid, start_ticks))
                    .iter()
                    .all(|member| branch.contains(member)),
            anchor,
            highlighted: None,
            scroll: seeddesk_app_widgets::menu::Viewport::new(),
            cores: CoresOffer::Asking,
            cores_open: false,
            cores_highlighted: None,
            core_scroll: seeddesk_app_widgets::menu::Viewport::new(),
            suspension: None,
            branch,
        });
        let target = self.capture_suspension_target();
        let Some(menu) = &mut self.menu else {
            return;
        };
        menu.suspension = target;
        // A stopped scheduling lane would never answer the question.
        if let Some(reason) = &self.control_fault {
            menu.cores = CoresOffer::Refused(reason.clone());
        } else if menu.place(MenuItem::DedicatedCores).is_some() {
            self.cores_question = Some((pid, start_ticks));
        }
    }

    /// Scroll each list of the open menu as little as keeps its lit choice in
    /// sight.
    fn reveal_menu(&mut self) {
        let window = Rect::new(0, 0, self.width, self.height);
        let Some((placed, menu)) = layout::process_menu(self).zip(self.menu.as_mut()) else {
            return;
        };
        let lit = [menu.cores_highlighted, menu.highlighted];
        for (list, lit) in menu.lists(&placed).into_iter().zip(lit) {
            let Some((scroll, _, rows)) = list else {
                continue;
            };
            if let Some(index) = layout::nth_choice(rows, lit) {
                scroll.reveal(rows, index, window, &layout::menu_style());
            }
        }
    }

    pub fn take_cores_question(&mut self) -> Option<(i32, u64)> {
        self.cores_question.take()
    }

    pub fn take_cores_request(&mut self) -> Option<(u64, i32, u64)> {
        self.take_cores_question()
            .map(|(pid, ticks)| (self.menu_epoch, pid, ticks))
    }

    pub fn cores_finished(
        &mut self,
        menu: u64,
        pid: i32,
        ticks: u64,
        outcome: Result<Cores, crate::locale::Error>,
    ) {
        // An answer queued before the scheduling lane stopped cannot offer
        // cores that lane will never dedicate.
        if menu != self.menu_epoch
            || self.control_fault.is_some()
            || !self
                .menu
                .as_ref()
                .is_some_and(|open| open.pid == pid && open.start_ticks == ticks)
        {
            return;
        }
        self.pending_cores = Some((menu, pid, ticks, outcome));
        self.settle_cores();
    }

    /// Show the cores answer unless a button press or scroll is active; pointer hover does not
    /// block replacing the asking placeholder (explicit DESIGN_PHILOSOPHY.md exception).
    pub fn settle_cores(&mut self) -> bool {
        if self.buttons.armed().is_some()
            || self.menu.as_ref().is_some_and(ProcessMenu::scrollbar_held)
        {
            return false;
        }
        let Some((menu, pid, ticks, outcome)) = self.pending_cores.take() else {
            return false;
        };
        if menu == self.menu_epoch {
            self.cores_answered(pid, ticks, outcome);
        }
        true
    }

    pub fn cores_answered(
        &mut self,
        pid: i32,
        start_ticks: u64,
        answer: Result<Cores, crate::locale::Error>,
    ) {
        let Some(menu) = &mut self.menu else {
            return;
        };
        if menu.pid != pid || menu.start_ticks != start_ticks {
            return;
        }
        menu.cores = match answer {
            Ok(cores) => CoresOffer::Offered(cores),
            Err(reason) => CoresOffer::Refused(reason),
        };
        let offered = menu.core_choices().len();
        if menu.cores_highlighted.is_some_and(|lit| lit >= offered) {
            menu.cores_highlighted = offered.checked_sub(1);
        }
        menu.core_scroll.reset();
        self.reveal_menu();
    }

    /// The priority the menu's process has now, when it is one the menu
    /// offers. It is read from the list as it stands rather than from when
    /// the menu opened, because the list is read again every second.
    pub fn menu_priority(&self) -> Option<Priority> {
        let menu = self.menu.as_ref()?;
        Priority::of(self.menu_row(menu)?.process.nice)
    }

    pub fn menu_marks(&self, item: MenuItem) -> bool {
        let Some(menu) = &self.menu else {
            return false;
        };
        let held = menu.cores_held();
        match item {
            MenuItem::DedicatedCores => held > 0,
            MenuItem::Cores(count) => held > 0 && count == held,
            MenuItem::Priority(priority) => held == 0 && self.menu_priority() == Some(priority),
            MenuItem::GiveBackCores
            | MenuItem::Pause
            | MenuItem::Resume
            | MenuItem::CopyName
            | MenuItem::CopyPid
            | MenuItem::CopyCommand
            | MenuItem::EndTask
            | MenuItem::EndBranch => false,
        }
    }

    pub const PRESS_ACTION: WidgetSource = widget_source!(Action);

    fn activate(&mut self, control: Control) {
        match control {
            Control::Page(tab) => {
                self.show_tab(tab);
                self.disk_chooser.close();
                self.machine_chooser.close();
            }
            Control::MachineChooser => {
                let count = self.machine_options().len();
                let visible = layout::machine_list_rows(self);
                self.disk_chooser.close();
                self.machine_chooser
                    .toggle(self.selected_machine_option(), count, visible);
            }
            Control::MachineOption(option) => {
                self.machine_chooser.close();
                self.choose_machine_option(option);
            }
            Control::Adding(part) => self.press_adding(part),
            Control::Marker(marker) => self.press_marker(marker),
            Control::DiskChooser => {
                let count = self.disk_option_count();
                let visible = layout::disk_list_rows(self);
                self.disk_chooser
                    .toggle(self.selected_disk_option(), count, visible);
            }
            Control::DiskOption(option) => {
                self.disk_chooser.close();
                self.choose_disk_option(option);
            }
            Control::Heading(column) => self.sort_by(column),
            Control::Filter => {
                self.filter.set_focused(true);
                if let Some((x, _)) = self.pointer {
                    let text_area = layout::processes(self).filter_text;
                    let index = self.text.index_at_offset(
                        self.filter.text(),
                        theme::text_size(),
                        x - text_area.x,
                    );
                    self.filter.place_caret(index);
                }
            }
            Control::EndTask => self.ask_to_end(),
            Control::CopyDiagnosis => self.copy_diagnosis(),
            Control::JumpToProcess => {
                if let Some(process) = self.stall_process() {
                    self.show_process(process);
                }
            }
            Control::ClearStalls => self.ask_to_clear_stalls(),
            Control::FindWindow => {
                self.pick_epoch = self.pick_epoch.wrapping_add(1);
                self.deferred_pick = None;
                self.finding_window = true;
                self.window_process_pick_requested = true;
            }
            Control::MenuItem(item) => self.choose(item),
            Control::ColumnChoice(choice) => self.choose_columns(choice),
            Control::Arrangement(arrangement) => self.arrange(arrangement),
            Control::TimeWindow(window) => self.show_time_window(window),
            Control::Freeze => {
                if self.is_frozen() {
                    self.resume_updates();
                } else {
                    self.freeze_view();
                }
            }
            // A row is selected the moment it is pressed, and a branch's
            // arrow turns it over the moment it is pressed, while thumbs,
            // tracks, and dividers begin drags: none has work left to do here.
            Control::Row(_)
            | Control::StallRow(_)
            | Control::Disclosure(_)
            | Control::ColumnDivider(_)
            | Control::ScrollThumb
            | Control::ScrollTrack
            | Control::StorageScrollbar
            | Control::StallScrollbar
            | Control::PageScrollbar => {}
        }
    }

    /// Take the one request raised by the compositor-free button model.
    /// Keeping protocol objects out of `App` leaves all selection behavior
    /// directly testable without a Wayland connection.
    pub fn take_window_process_pick_request(&mut self) -> bool {
        std::mem::take(&mut self.window_process_pick_requested)
    }

    /// Select the live process authenticated for a picked desktop window.
    /// Both the PID and its kernel start tick must match: a PID handed out
    /// again after the selected process exits is a different task.
    pub fn select_window_process(&mut self, pid: u32, start_ticks: u64) -> bool {
        self.window_process_pick_requested = false;
        let Ok(pid) = i32::try_from(pid) else {
            self.say_owned(
                crate::locale::owned(
                    "That window no longer has a process in this list.",
                    &[],
                    None,
                ),
                true,
            );
            self.selected = None;
            return false;
        };
        let matches =
            |row: &ProcessReading| row.process.pid == pid && row.process.start_ticks == start_ticks;
        if !self.reading.processes.iter().any(matches) {
            self.finding_window = true;
            self.selected = None;
            self.deferred_pick = Some((self.pick_epoch, pid, start_ticks));
            self.invalidate_sample();
            return false;
        }
        self.deferred_pick = None;
        self.finding_window = false;
        self.question = None;
        self.status.clear();
        self.show_process((pid, start_ticks));
        true
    }

    /// Select one running process in the list, opening whatever hides it.
    fn show_process(&mut self, process: (i32, u64)) {
        self.show_tab(Tab::Processes);
        self.filter.clear();
        self.filter.set_focused(false);
        self.reveal(process);
        self.rebuild();
        if let Some(index) = self.index_of(RowId::Process(process.0)) {
            self.select_at(index);
        }
    }

    /// End the visible pending state, saying something only when the desktop
    /// could not carry out the interaction. Escape and a secondary click are
    /// ordinary cancellations and need no error line.
    pub fn cancel_window_process_pick_owned(
        &mut self,
        message: seeddesk_app_services::regional::OwnedMessage,
    ) {
        self.cancel_window_process_pick("cancelled");
        self.say_owned(message, true);
    }
    pub fn cancel_window_process_pick(&mut self, reason: &str) {
        self.pick_epoch = self.pick_epoch.wrapping_add(1);
        self.deferred_pick = None;
        self.finding_window = false;
        self.window_process_pick_requested = false;
        if reason != "cancelled" {
            self.warn(reason);
        }
    }

    pub fn sort_by(&mut self, column: Column) {
        self.sort = self.sort.toggled(column, !column.descending_first());
        self.rebuild();
        if let Some(index) = self.selected_index() {
            self.scroll_to(index);
        }
    }

    /// How the list and the graphs are shown now, as a later window is to
    /// show them. The disk another machine's graph draws is that machine's.
    #[must_use]
    fn preferences(&self) -> Preferences {
        Preferences {
            arrangement: self.arrangement,
            sort: self.sort.into(),
            columns: self.shown_columns(),
            disk: if self.machine.is_some() {
                self.kept.disk.clone()
            } else {
                self.disk_choice.clone()
            },
            time_window: self.time_window,
        }
    }

    /// What the person has changed since the last call, to be kept for later
    /// windows; nothing while a column is still being dragged wider.
    pub fn take_preference_change(&mut self) -> Option<Change> {
        if self.widths.resizing().is_some() {
            return None;
        }
        let after = self.preferences();
        (after != self.kept).then(|| Change {
            before: std::mem::replace(&mut self.kept, after.clone()),
            after,
        })
    }

    /// Show the list and the graphs as an earlier window was left. Whatever
    /// the person has already changed in this one stays as they chose it.
    fn preferences_loaded(&mut self, kept: Preferences) {
        self.preferences_request = false;
        let chosen = |after: Preferences, over: &Preferences| {
            let mut whole = over.clone();
            Change {
                before: Preferences::default(),
                after,
            }
            .apply(&mut whole);
            whole
        };
        let now = self.preferences();
        self.kept = chosen(self.kept.clone(), &kept);
        let shown = chosen(now.clone(), &self.kept);
        if shown == now {
            return;
        }
        self.arrangement = shown.arrangement;
        self.show_columns(&shown.columns);
        self.sort = sort_among(shown.sort.into(), &self.columns);
        if self.machine.is_none() {
            self.disk_choice = shown.disk;
        }
        self.time_window = shown.time_window;
        self.rebuild();
    }

    pub fn arrange(&mut self, arrangement: Arrangement) {
        if self.arrangement == arrangement {
            return;
        }
        self.arrangement = arrangement;
        self.menu = None;
        if let Some(process) = self.selected_row().map(arrangement::identity) {
            self.reveal(process);
        }
        self.rebuild();
        if let Some(index) = self.selected_index() {
            self.scroll_to(index);
        }
    }

    fn reveal(&mut self, process: (i32, u64)) {
        for ancestor in arrangement::ancestors(self.arrangement, &self.reading.processes, process) {
            self.opened.set(self.arrangement, ancestor, true);
        }
    }

    fn toggle_branch(&mut self, row: RowId) -> bool {
        let Some(index) = self.index_of(row) else {
            return false;
        };
        let open = self.shapes.get(index).map(|shape| shape.branch) != Some(Branch::Open);
        self.set_branch(index, open)
    }

    /// Open or close a branch; filtered lists have no collapsible branches, and closing the branch
    /// holding the selection moves selection to its head so it never vanishes.
    fn set_branch(&mut self, index: usize, open: bool) -> bool {
        let (Some(row), Some(shape)) = (self.view.get(index), self.shapes.get(index).copied())
        else {
            return false;
        };
        if !shape.branch.has_children()
            || !self.filter.is_empty()
            || (shape.branch == Branch::Open) == open
        {
            return false;
        }
        let process = arrangement::identity(row);
        if !open {
            let inside = self.selected_index().is_some_and(|selected| {
                selected > index
                    && self.shapes[index + 1..=selected]
                        .iter()
                        .all(|each| each.depth > shape.depth)
            });
            if inside {
                self.selected = self.row_id(index);
            }
        }
        self.opened.set(self.arrangement, process, open);
        self.rebuild();
        true
    }

    fn step_outline(&mut self, key: Key) -> bool {
        let Some(index) = self.selected_index() else {
            return false;
        };
        let rows: Vec<outline::Row> = self
            .shapes
            .iter()
            .enumerate()
            .map(|(item, shape)| outline::Row {
                item,
                depth: shape.depth,
                branch: shape.branch,
            })
            .collect();
        match outline::step(&rows, index, key) {
            Some(outline::Step::Open(at)) => self.set_branch(at, true),
            Some(outline::Step::Close(at)) => self.set_branch(at, false),
            Some(outline::Step::Select(at)) => self.select_at(at),
            None => false,
        }
    }

    fn ask_to_end_branch(
        &mut self,
        pid: i32,
        start_ticks: u64,
        name: String,
        branch: Vec<(i32, u64)>,
    ) {
        if self.machine.is_some() || branch.len() < 2 {
            return;
        }
        let asks = Asks::Together {
            others: branch.len() - 1,
        };
        self.arm_end_question((pid, start_ticks), name.clone(), name, asks, branch);
    }

    fn arm_end_question(
        &mut self,
        (pid, start_ticks): (i32, u64),
        name: String,
        process: String,
        asks: Asks,
        branch: Vec<(i32, u64)>,
    ) {
        self.question = Some(Question {
            pid,
            start_ticks,
            view: Self::end_question_view(asks, pid, &name, &process),
            name,
            process,
            asks,
            branch,
        });
        self.buttons.cancel();
        self.place_end_question();
    }

    pub fn take_branch_end_request(&mut self) -> Option<(u64, BranchEnd)> {
        self.branch_end_request.take()
    }

    pub fn branch_end_finished(
        &mut self,
        operation: u64,
        change: BranchEnd,
        outcome: Result<ending::BranchEnded, crate::locale::Error>,
    ) {
        if self.branch_end_active != Some(operation) {
            return;
        }
        self.branch_end_active = None;
        let others = change.members.len().saturating_sub(1) as u64;
        // A name past what a line can hold is named by its number instead.
        let name = if change.name.len() > 4096 {
            change.pid.to_string()
        } else {
            change.name.clone()
        };
        match outcome {
            Ok(ended) if ended.failed == 0 => {
                self.say_owned(
                    crate::locale::owned(
                        match change.ending {
                            Ending::Asked => "{name} and {count} others were asked to close.",
                            Ending::Forced => "{name} and {count} others were stopped.",
                        },
                        &[("name", &name)],
                        Some(others),
                    ),
                    false,
                );
            }
            Ok(ended) => {
                let reason = ended.first_failure.unwrap_or_else(|| {
                    crate::locale::error("The machine could not end this task. Try again.", &[])
                });
                self.say_owned(
                    reason
                        .context(
                            "Only {done} of {total} processes could be ended. {reason}",
                            &[
                                ("done", &(ended.signalled + ended.gone).to_string()),
                                ("total", &change.members.len().to_string()),
                            ],
                        )
                        .into_message(),
                    true,
                );
            }
            Err(reason) => {
                self.say_owned(
                    reason
                        .context(
                            "{name} and everything under it were not ended. {reason}",
                            &[("name", &name)],
                        )
                        .into_message(),
                    true,
                );
            }
        }
        // Signal acceptance is not observed exit: the next reading says what
        // is still running.
        self.invalidate_sample();
    }

    fn scrollbar_geometry(
        &self,
        target: ScrollTarget,
    ) -> (
        seeddesk_app_widgets::scrollbar::Scrollbar,
        seeddesk_app_widgets::scroll_view::Extent,
    ) {
        match target {
            ScrollTarget::Processes => {
                let table = layout::processes(self).table;
                (table.bar, table.extent())
            }
            ScrollTarget::Storage => {
                let table = layout::performance(self).storage.table;
                (table.bar, table.extent())
            }
            ScrollTarget::Stalls => {
                let table = layout::stalls(self).table;
                (table.bar, table.extent())
            }
            ScrollTarget::Page => {
                let page = layout::performance(self);
                (page.bar, page.extent)
            }
        }
    }

    const fn scroll_view(&self, target: ScrollTarget) -> &ScrollView {
        match target {
            ScrollTarget::Processes => &self.scroll,
            ScrollTarget::Storage => &self.storage_scroll,
            ScrollTarget::Stalls => &self.stall_scroll,
            ScrollTarget::Page => &self.performance_scroll,
        }
    }

    const fn scroll_view_mut(&mut self, target: ScrollTarget) -> &mut ScrollView {
        match target {
            ScrollTarget::Processes => &mut self.scroll,
            ScrollTarget::Storage => &mut self.storage_scroll,
            ScrollTarget::Stalls => &mut self.stall_scroll,
            ScrollTarget::Page => &mut self.performance_scroll,
        }
    }

    fn hold_scrollbar(&mut self, control: Control) {
        let Some((x, y)) = self.pointer else {
            return;
        };
        let target = match control {
            Control::StorageScrollbar => ScrollTarget::Storage,
            Control::StallScrollbar => ScrollTarget::Stalls,
            Control::PageScrollbar => ScrollTarget::Page,
            _ => ScrollTarget::Processes,
        };
        let (bar, extent) = self.scrollbar_geometry(target);
        let moved = self
            .scroll_view_mut(target)
            .press(bar, f64::from(x), f64::from(y), extent);
        if target == ScrollTarget::Page && moved {
            // The list hangs from its field, which is moving.
            self.disk_chooser.close();
        }
    }

    fn drag_thumb(&mut self, x: f64, y: f64) -> bool {
        let Some(target) = ScrollTarget::ALL
            .into_iter()
            .find(|target| self.scroll_view(*target).held())
        else {
            return false;
        };
        let (bar, extent) = self.scrollbar_geometry(target);
        self.scroll_view_mut(target).drag(bar, x, y, extent)
    }

    #[cfg(test)]
    pub const fn dragging(&self) -> bool {
        self.scroll.held()
            || self.storage_scroll.held()
            || self.stall_scroll.held()
            || self.performance_scroll.held()
    }

    pub const TYPING_ACTION: WidgetSource = widget_source!(Action);

    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        if key == Key::Escape {
            self.column_reorder.cancel();
            if self.deferred_pick.is_some() {
                self.cancel_window_process_pick("cancelled");
                return true;
            }
        }

        if let Some(question) = &mut self.question {
            let outcome = question.view.key(key, modifiers);
            self.answer_end_question(outcome);
            return true;
        }
        if self.adding.is_some() {
            return self.adding_key(key);
        }
        if self.machine_chooser.is_open() {
            return self.machine_list_key(key, typed);
        }
        if self.menu.is_some() {
            return self.menu_key(key);
        }
        if self.column_menu.is_some() {
            return self.column_menu_key(key);
        }
        if key == Key::Escape && self.pinned.take().is_some() {
            return true;
        }
        if self.table_key(key, modifiers, typed) {
            return true;
        }
        if self.tab == Tab::Performance && self.disk_chooser.is_open() {
            return self.disk_list_key(key, typed);
        }
        if self.tab == Tab::Performance {
            return self.performance_key(key, modifiers);
        }
        if self.tab == Tab::Stalls {
            return self.stalls_key(key);
        }

        if self.filter.focused() {
            return self.filter_key(key, modifiers, typed);
        }
        self.list_key(key, modifiers, typed)
    }

    fn disk_list_key(&mut self, key: Key, typed: Option<&str>) -> bool {
        let Some(key) = seeddesk_app_widgets::combobox::key(key, typed) else {
            return false;
        };
        let count = self.disk_option_count();
        let visible = layout::disk_list_rows(self);
        self.disk_wheel.reset_wheel();
        self.wheel_target = None;
        match self.disk_chooser.key(key, count, visible) {
            combobox::Response::Chosen(option) => self.choose_disk_option(option),
            combobox::Response::Moved | combobox::Response::Closed => {}
            combobox::Response::Unhandled => return false,
        }
        true
    }

    fn performance_key(&mut self, key: Key, modifiers: TextFieldModifiers) -> bool {
        match key {
            Key::Tab if !modifiers.control && !modifiers.alt && !modifiers.logo => {
                self.storage_focused = !self.storage_focused;
                if self.storage_focused {
                    self.reveal_storage();
                }
                return true;
            }
            Key::Escape if self.storage_focused => {
                self.storage_focused = false;
                return true;
            }
            _ => {}
        }
        let page = layout::performance(self);
        if self.storage_focused {
            let Some(moved) = self.storage_scroll.key(key, 1, page.storage.table.extent()) else {
                return false;
            };
            return self.reveal_storage() | moved;
        }
        let step = usize::try_from(theme::row_height()).unwrap_or(1);
        let moved = self
            .performance_scroll
            .key(key, step, page.extent)
            .unwrap_or(false);
        if moved {
            self.disk_chooser.close();
        }
        moved
    }

    fn stalls_key(&mut self, key: Key) -> bool {
        layout::stalls(self)
            .table
            .moved(key, self.selected_stall_index())
            .is_some_and(|index| self.select_stall(index))
    }

    fn filter_key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        let field_key = match key {
            Key::Backspace => Some(TextFieldKey::Backspace),
            Key::Delete => Some(TextFieldKey::Delete),
            Key::Left => Some(TextFieldKey::Left),
            Key::Right => Some(TextFieldKey::Right),
            Key::Home => Some(TextFieldKey::Home),
            Key::End => Some(TextFieldKey::End),
            // Ctrl+U empties a line everywhere else on a Unix machine.
            Key::Character
                if modifiers.control
                    && typed.is_some_and(|typed| typed.eq_ignore_ascii_case("u")) =>
            {
                Some(TextFieldKey::Clear)
            }
            _ => None,
        };
        if let Some(field_key) = field_key {
            if self.filter.key(field_key, modifiers) {
                self.rebuild();
                return true;
            }
            return false;
        }
        match key {
            Key::Escape => {
                if self.filter.clear() {
                    self.rebuild();
                    true
                } else {
                    self.filter.set_focused(false)
                }
            }
            Key::Enter | Key::Tab => self.filter.set_focused(false),
            // Forward list navigation and Menu keys to the list even while the filter box has
            // focus.
            Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Menu => {
                self.list_key(key, modifiers, typed)
            }
            Key::Character => {
                let Some(typed) = typed.filter(|_| !modifiers.control) else {
                    return false;
                };
                if self.filter.insert(typed) {
                    self.rebuild();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn list_key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        match key {
            Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End => {
                self.move_selection(key)
            }
            Key::Delete => {
                self.ask_to_end();
                true
            }
            Key::Menu => self.open_menu_on_selection(),
            Key::Left | Key::Right => self.step_outline(key),
            Key::Tab => self.filter.set_focused(true),
            Key::Escape => {
                if self.filter.clear() {
                    self.rebuild();
                    true
                } else {
                    false
                }
            }
            Key::Character => {
                let Some(typed) = typed.filter(|_| !modifiers.control) else {
                    return false;
                };
                self.filter.set_focused(true);
                if self.filter.insert(typed) {
                    self.rebuild();
                }
                true
            }
            _ => false,
        }
    }

    fn open_menu_on_selection(&mut self) -> bool {
        let Some(index) = self.selected_index() else {
            self.say_owned(
                locale::owned_text("Choose a process in the list first, then open its menu."),
                false,
            );
            return true;
        };
        self.scroll_to(index);
        let area = layout::processes(self).table.row(index);
        if let Some(row) = self.row_id(index) {
            self.open_menu(row, (area.x + theme::role_padding() * 4, area.bottom()));
        }
        if let Some(menu) = &mut self.menu {
            menu.highlighted = Some(0);
        }
        true
    }

    fn menu_key(&mut self, key: Key) -> bool {
        let Some(menu) = &mut self.menu else {
            return false;
        };
        if menu.cores_open {
            let choices = menu.core_choices();
            if let Some(lit) = step_menu_index(key, menu.cores_highlighted, choices.len()) {
                menu.cores_highlighted = lit;
                self.reveal_menu();
                return true;
            }
            match key {
                Key::Enter => {
                    if let Some(item) = menu.cores_highlighted.and_then(|lit| choices.get(lit)) {
                        self.choose(*item);
                    }
                }
                Key::Left | Key::Escape => {
                    menu.cores_open = false;
                    menu.cores_highlighted = None;
                    menu.core_scroll.reset();
                }
                Key::Menu => self.menu = None,
                Key::Right => {}
                _ => return false,
            }
            return true;
        }
        if let Some(lit) = step_menu_index(key, menu.highlighted, menu.items().len()) {
            menu.highlighted = lit;
            self.reveal_menu();
            return true;
        }
        match key {
            Key::Enter => {
                if let Some(item) = menu.item(menu.highlighted) {
                    self.choose(item);
                }
            }
            Key::Right => {
                if menu.item(menu.highlighted) == Some(MenuItem::DedicatedCores) {
                    self.choose(MenuItem::DedicatedCores);
                }
            }
            Key::Escape | Key::Menu => self.menu = None,
            _ => return false,
        }
        true
    }

    /// Execute a menu choice and close the menu, except DedicatedCores which keeps the menu open to
    /// show the core-count submenu.
    fn choose(&mut self, item: MenuItem) {
        if !self.enabled(Control::MenuItem(item)) {
            return;
        }
        if item == MenuItem::DedicatedCores {
            if let Some(menu) = &mut self.menu {
                menu.highlighted = menu.place(MenuItem::DedicatedCores);
                menu.cores_open = true;
                menu.cores_highlighted = menu.first_core_choice();
                menu.core_scroll.reset();
            }
            self.reveal_menu();
            return;
        }
        let Some(menu) = self.menu.take() else {
            return;
        };
        let held = menu.cores_held();
        let scheduling = match item {
            MenuItem::Priority(priority) => Scheduling::Priority(priority),
            MenuItem::Cores(count) => Scheduling::DedicatedCores(count),
            // Cores come with high priority on them, so a process without them
            // goes back to the ordinary one.
            MenuItem::GiveBackCores => Scheduling::Priority(Priority::Normal),
            MenuItem::DedicatedCores => return,
            MenuItem::CopyName => {
                self.copy_request = Some(menu.name);
                return;
            }
            MenuItem::CopyPid => {
                self.copy_request = Some(menu.pid.to_string());
                return;
            }
            MenuItem::CopyCommand => {
                self.copy_request = Some(menu.command);
                return;
            }
            MenuItem::Pause | MenuItem::Resume => {
                if let Some(target) = menu.suspension {
                    let action = if item == MenuItem::Pause {
                        Suspension::Pause
                    } else {
                        Suspension::Resume
                    };
                    self.suspend(target, action);
                }
                return;
            }
            MenuItem::EndTask => {
                self.selected = Some(menu.row);
                self.ask_to_end();
                return;
            }
            MenuItem::EndBranch => {
                self.selected = Some(menu.row);
                self.ask_to_end_branch(menu.pid, menu.start_ticks, menu.name, menu.branch);
                return;
            }
        };
        self.priority_request = Some(PriorityChange {
            pid: menu.pid,
            start_ticks: menu.start_ticks,
            name: menu.name,
            scheduling,
            gives_back_cores: held > 0 && matches!(scheduling, Scheduling::Priority(_)),
        });
    }

    /// Copy what the line under the list says of the selected row: how it was
    /// started, or its name where that is not known.
    fn copy_selected(&mut self) {
        self.copy_request = self.selected_row().map(|row| {
            let process = &row.process;
            if process.command.is_empty() {
                process.name.clone()
            } else {
                process.command.clone()
            }
        });
    }

    pub fn take_copy_request(&mut self) -> Option<String> {
        self.copy_request.take()
    }

    pub fn take_priority_request(&mut self) -> Option<PriorityChange> {
        self.priority_request.take()
    }

    pub fn take_scheduling_request(&mut self) -> Option<(u64, PriorityChange)> {
        let change = self.take_priority_request()?;
        self.scheduling_epoch = self.scheduling_epoch.wrapping_add(1);
        self.scheduling_active
            .insert((change.pid, change.start_ticks), self.scheduling_epoch);
        self.say_for_process(
            &change.name,
            "Changing {name}…",
            "Changing this process…",
            None,
            false,
        );
        Some((self.scheduling_epoch, change))
    }

    fn apply_scheduling_nice(&mut self, change: &PriorityChange) {
        let priority = match change.scheduling {
            Scheduling::Priority(chosen) => chosen,
            Scheduling::DedicatedCores(_) => Priority::High,
        };
        let identity = (change.pid, change.start_ticks);
        let waiting = self
            .frozen
            .as_mut()
            .and_then(|frozen| frozen.latest.as_mut()?.table.as_mut())
            .into_iter()
            .flat_map(|table| &mut table.rows);
        for row in self.reading.processes.iter_mut().chain(waiting) {
            if (row.process.pid, row.process.start_ticks) == identity {
                row.process.nice = priority.nice();
            }
        }
        self.rebuild();
    }

    pub fn scheduling_finished(
        &mut self,
        operation: u64,
        change: &PriorityChange,
        outcome: Result<(), locale::Error>,
    ) {
        let identity = (change.pid, change.start_ticks);
        if self.scheduling_active.get(&identity) != Some(&operation) {
            return;
        }
        self.scheduling_active.remove(&identity);
        if operation == self.scheduling_epoch || outcome.is_err() {
            self.priority_changed(change, outcome);
        } else if outcome.is_ok() {
            self.apply_scheduling_nice(change);
        }
        self.invalidate_sample();
    }

    /// Apply a priority change's new niceness to the row immediately rather than waiting up to 1s
    /// for the next process reading.
    pub fn priority_changed(
        &mut self,
        change: &PriorityChange,
        outcome: Result<(), locale::Error>,
    ) {
        match outcome {
            Ok(()) => {
                self.apply_scheduling_nice(change);
                self.say_for_process(
                    &change.name,
                    "{name} now has {scheduling}.",
                    "The process now has {scheduling}.",
                    Some(("scheduling", change.scheduling.message())),
                    false,
                );
            }
            Err(reason) => self.say_process_error(
                &change.name,
                reason,
                "{name} could not be given {scheduling}. {reason}",
                "The process could not be given {scheduling}. {reason}",
                "The process could not be given {scheduling}.",
                Some(("scheduling", change.scheduling.message())),
            ),
        }
    }

    /// The menu already retained its process identity; a reused PID is never
    /// allowed to supply a replacement target. Call at the start of the action.
    pub fn capture_suspension_target(&self) -> Option<SuspensionTarget> {
        let (row, reading) = match &self.menu {
            Some(menu) => (menu.row, self.menu_row(menu)?),
            None => (self.selected?, self.selected_row()?),
        };
        if matches!(row, RowId::App(_)) {
            return None;
        }
        let process = &reading.process;
        Some(SuspensionTarget {
            pid: process.pid,
            start_ticks: process.start_ticks,
            name: process.name.clone(),
            state: process.state,
        })
    }

    pub fn suspension_pending(&self, target: &SuspensionTarget) -> bool {
        self.suspension_active.contains_key(&target.identity())
    }

    /// Only a deliberate action queues work. Eligibility and credentials are
    /// rechecked on the worker; no /proc or signal operation happens here.
    pub fn request_suspension(&mut self, target: SuspensionTarget, action: Suspension) -> bool {
        if self.control_fault.is_some() || self.suspension_pending(&target) {
            return false;
        }
        self.suspension_epoch = self
            .suspension_epoch
            .checked_add(1)
            .expect("suspension identity exhausted");
        let change = SuspensionChange { target, action };
        let request = (self.suspension_epoch, change);
        self.suspension_requests
            .insert(request.1.target.identity(), request.clone());
        self.suspension_active
            .insert(request.1.target.identity(), request);
        self.suspension_result = None;
        true
    }

    pub fn take_suspension_request(&mut self) -> Option<(u64, SuspensionChange)> {
        self.suspension_requests
            .pop_first()
            .map(|(_, request)| request)
    }

    pub fn suspension_finished(
        &mut self,
        operation: u64,
        change: SuspensionChange,
        outcome: Result<(), crate::locale::Error>,
    ) {
        let identity = change.target.identity();
        if self.suspension_active.get(&identity) != Some(&(operation, change.clone())) {
            return;
        }
        self.suspension_active.remove(&identity);
        if outcome.is_ok() {
            match change.action {
                Suspension::Pause => {
                    self.resume_targets.insert(identity, change.target.clone());
                }
                Suspension::Resume => {
                    self.resume_targets.remove(&identity);
                }
            }
        }
        self.resume_commands
            .reconcile(self.resume_targets.keys().copied());
        // Keep sampled state honest. Acceptance of STOP/CONT is not an
        // observed state transition, and an in-flight old sample is discarded.
        self.invalidate_sample();
        self.suspension_result = Some((change, outcome));
    }

    fn suspend(&mut self, target: SuspensionTarget, action: Suspension) {
        let name = target.name.clone();
        let accepted = self.request_suspension(target, action);
        let key = match (action, accepted) {
            (Suspension::Pause, true) => "Pausing {name}…",
            (Suspension::Resume, true) => "Resuming {name}…",
            (_, false) => "{name} cannot be paused or resumed right now. Try again in a moment.",
        };
        self.say_suspension(key, &name, !accepted);
    }

    pub fn present_suspension_result(&mut self) -> bool {
        let Some((change, outcome)) = self.suspension_result.take() else {
            return false;
        };
        let name = &change.target.name;
        match (change.action, outcome) {
            (Suspension::Pause, Ok(())) => self.say_suspension(
                "{name} was told to pause. Its Status column shows Stopped once it has.",
                name,
                false,
            ),
            (Suspension::Resume, Ok(())) => {
                self.say_suspension("{name} was told to continue.", name, false);
            }
            (action, Err(reason)) => {
                let key = match action {
                    Suspension::Pause => "{name} could not be paused. {reason}",
                    Suspension::Resume => "{name} could not be resumed. {reason}",
                };
                if name.len() <= 4096 {
                    self.say_owned(reason.context(key, &[("name", name)]).into_message(), true);
                } else {
                    let reason = crate::locale::owned_error(&reason);
                    self.say_owned_with_detail(
                        crate::locale::owned(
                            key,
                            &[
                                ("name", crate::locale::text("This process")),
                                ("reason", &reason),
                            ],
                            None,
                        ),
                        name.clone(),
                        true,
                    );
                }
            }
        }
        true
    }

    fn say_suspension(&mut self, key: &'static str, name: &str, trouble: bool) {
        if name.len() > 4096 {
            self.say_owned_with_detail(
                crate::locale::owned(key, &[("name", crate::locale::text("This process"))], None),
                name.to_owned(),
                trouble,
            );
        } else {
            self.say_owned(crate::locale::owned(key, &[("name", name)], None), trouble);
        }
    }

    pub fn ask_to_end(&mut self) {
        if self.machine.is_some() {
            self.say_owned(
                locale::owned_text(
                    "Task Manager only watches another machine's processes. It cannot end them.",
                ),
                false,
            );
            return;
        }
        if let Some(reason) = &self.control_fault {
            self.say_owned(reason.clone().into_message(), true);
            return;
        }
        let Some(index) = self.selected_index() else {
            self.say_owned(
                locale::owned_text("Choose a process in the list first, then end it."),
                false,
            );
            return;
        };
        let name = self.view[index].process.name.clone();
        let identity = arrangement::identity(&self.view[index]);
        let processes = &self.reading.processes;
        // A row that stands for several processes asks which of them is meant.
        let branch = match (self.shapes[index].app, self.shapes[index].branch) {
            (Some(_), _) => arrangement::members(processes, identity),
            (None, Branch::Closed { .. }) => {
                arrangement::branch(processes, identity).unwrap_or_default()
            }
            (None, Branch::Open | Branch::Leaf) => Vec::new(),
        };
        let process = processes
            .iter()
            .find(|row| arrangement::identity(row) == identity)
            .map_or_else(|| name.clone(), |row| row.process.name.clone());
        let danger = |pid: i32| ending::danger(processes, self.own_pid, pid);
        let together = branch.len() > 1 && branch.iter().all(|(pid, _)| danger(*pid).is_none());
        let asks = if together {
            Asks::Either {
                processes: branch.len(),
            }
        } else {
            Asks::One {
                danger: danger(identity.0),
                row: branch.len().max(1),
            }
        };
        let branch = if together { branch } else { Vec::new() };
        self.arm_end_question(identity, name, process, asks, branch);
    }

    /// The question before ending something. It starts on **Cancel** where the
    /// desktop or this window goes with the process.
    pub fn end_question_view(asks: Asks, pid: i32, name: &str, process: &str) -> EndQuestionView {
        use seeddesk_app_documents::document::question::Choice;
        use seeddesk_app_widgets::controls::Look;
        use seeddesk_app_widgets::dialog::{Buttons, DialogStyle};
        let (title, detail, labels) = Self::end_question_words(asks, pid, name, process);
        let answer = |whole, ending| Some(EndAnswer { whole, ending });
        let answers = match asks {
            Asks::One { .. } => vec![answer(false, Ending::Asked), answer(false, Ending::Forced)],
            Asks::Together { .. } => {
                vec![answer(true, Ending::Asked), answer(true, Ending::Forced)]
            }
            Asks::Either { .. } => vec![
                answer(true, Ending::Asked),
                answer(true, Ending::Forced),
                answer(false, Ending::Asked),
                answer(false, Ending::Forced),
            ],
        };
        let cancel = answers.len();
        let choices = answers
            .into_iter()
            .chain([None])
            .zip(labels)
            .map(|(answer, label)| {
                let look = if answer.is_some() {
                    Look::Danger
                } else {
                    Look::Plain
                };
                Choice::new(answer, label, look)
            })
            .collect();
        let dangerous = matches!(
            asks,
            Asks::One {
                danger: Some(_),
                ..
            }
        );
        EndQuestionView::new(title, detail, choices, cancel)
            .initially_focused(if dangerous { cancel } else { 0 })
            .styled(DialogStyle {
                // Raised buttons do not show which one Enter presses, and that
                // is what starting on Cancel is for.
                buttons: Buttons::Standard,
                ..DialogStyle::bevelled()
            })
    }

    fn place_end_question(&mut self) {
        if let Some(question) = &mut self.question {
            question
                .view
                .lay_out(Rect::new(0, 0, self.width, self.height), &self.text);
        }
    }

    pub fn laid_out_question(&self) -> Option<EndQuestionView> {
        let mut question = self.question.as_ref()?.view.clone();
        question.lay_out(Rect::new(0, 0, self.width, self.height), &self.text);
        Some(question)
    }

    fn answer_end_question(
        &mut self,
        outcome: seeddesk_app_documents::document::question::Outcome<Option<EndAnswer>>,
    ) {
        if let seeddesk_app_documents::document::question::Outcome::Answered(answer) = outcome {
            match answer {
                Some(answer) => self.end_selected(answer),
                None => self.question = None,
            }
        }
    }

    fn end_selected(&mut self, EndAnswer { whole, ending }: EndAnswer) {
        let Some(question) = self.question.take() else {
            return;
        };
        // The scheduling lane may have gone while the question stood.
        if let Some(reason) = &self.control_fault {
            self.say_owned(reason.clone().into_message(), true);
            return;
        }
        if whole {
            self.branch_end_epoch = self.branch_end_epoch.wrapping_add(1);
            self.branch_end_active = Some(self.branch_end_epoch);
            self.branch_end_request = Some((
                self.branch_end_epoch,
                BranchEnd {
                    pid: question.pid,
                    start_ticks: question.start_ticks,
                    name: question.name,
                    members: question.branch,
                    ending,
                },
            ));
            return;
        }
        // An app's row and its one process are called differently, and it is
        // the process that ends.
        let name = if matches!(question.asks, Asks::One { row: 1, .. }) {
            question.name
        } else {
            question.process
        };
        self.end_epoch = self.end_epoch.wrapping_add(1);
        self.end_active
            .insert((question.pid, question.start_ticks), self.end_epoch);
        self.say_for_process(&name, "Ending {name}…", "Ending this process…", None, false);
        self.end_request = Some((
            self.end_epoch,
            ProcessEnd {
                pid: question.pid,
                start_ticks: question.start_ticks,
                name,
                ending,
            },
        ));
    }

    pub fn take_end_request(&mut self) -> Option<(u64, ProcessEnd)> {
        self.end_request.take()
    }

    pub fn end_finished(
        &mut self,
        operation: u64,
        change: &ProcessEnd,
        outcome: Result<(), locale::Error>,
    ) {
        let identity = (change.pid, change.start_ticks);
        // Answered for a process that was asked again since: the newer answer
        // is the one to tell.
        if self.end_active.get(&identity) != Some(&operation) {
            return;
        }
        self.end_active.remove(&identity);
        match outcome {
            Ok(()) => {
                let (inline, long) = match change.ending {
                    Ending::Asked => (
                        "{name} was asked to close.",
                        "The process was asked to close.",
                    ),
                    Ending::Forced => ("{name} was stopped.", "The process was stopped."),
                };
                self.say_for_process(&change.name, inline, long, None, false);
            }
            Err(reason) => self.say_process_error(
                &change.name,
                reason,
                "{name} could not be ended. {reason}",
                "The process could not be ended. {reason}",
                "The process could not be ended.",
                None,
            ),
        }
        // Signal acceptance is not observed exit. The last row stays until a
        // new reading says whether the process is still there.
        self.invalidate_sample();
    }

    /// Request the background worker to clear frame stalls; the UI cannot write the file directly
    /// and disables the button until the event loop answers so one press is one request.
    fn ask_to_clear_stalls(&mut self) {
        self.clearing_stalls = true;
        self.stall_clear_requested = true;
    }

    pub fn take_stall_clear_request(&mut self) -> bool {
        std::mem::take(&mut self.stall_clear_requested)
    }

    pub fn stall_clear_finished(&mut self, outcome: Result<Clearing, String>) {
        self.clearing_stalls = false;
        self.stall_clear_requested = false;
        match outcome {
            Ok(Clearing::Cleared) => {
                self.forget_stalls();
                self.say_owned(
                    locale::owned_text("Frame stalls cleared. The record starts again from now."),
                    false,
                );
            }
            // The record in memory is gone, so what the page would read next
            // is only what is measured from now on; the file catches up with
            // the next report.
            Ok(Clearing::NotRewritten) => {
                self.forget_stalls();
                self.say_owned(
                    locale::owned_text("Frame stalls cleared, but the record on disk could not be rewritten; the next report rewrites it."),
                    true,
                );
            }
            Ok(Clearing::Unanswered) => self.say_owned(
                locale::owned_text("The measurement running now is an older Task Manager and cannot clear frame stalls. It will after SeedDesk starts again."),
                true,
            ),
            Err(reason) => self.say_owned_with_detail(
                locale::owned_text("Frame stalls could not be cleared."),
                reason,
                true,
            ),
        }
    }

    fn forget_stalls(&mut self) {
        if let Some(latest) = self.frozen.as_mut().and_then(|it| it.latest.as_mut()) {
            latest.stalls = None;
        }
        self.stall_findings.clear();
        self.stall_list.reset();
        self.selected_stall = None;
        self.stall_scroll.reset();
    }

    fn filter_available(&self) -> bool {
        self.tab == Tab::Processes && self.question.is_none() && !self.menu_open()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrollTarget {
    Processes,
    Storage,
    Stalls,
    Page,
}

impl ScrollTarget {
    const ALL: [Self; 4] = [Self::Processes, Self::Storage, Self::Stalls, Self::Page];
}

fn hit_combobox_list(
    list: Option<combobox::List>,
    x: f64,
    y: f64,
    option: fn(usize) -> Control,
) -> Option<Option<Control>> {
    let list = list?;
    if let Some(index) = list.option_at(x, y) {
        return Some(Some(option(index)));
    }
    Rect::from(list.frame).holds(x, y).then_some(None)
}

fn step_menu_index(key: Key, current: Option<usize>, len: usize) -> Option<Option<usize>> {
    let last = len.checked_sub(1);
    Some(match key {
        Key::Up => last.map(|last| current.map_or(last, |lit| lit.saturating_sub(1))),
        Key::Down => last.map(|last| current.map_or(0, |lit| (lit + 1).min(last))),
        Key::Home | Key::PageUp => last.map(|_| 0),
        Key::End | Key::PageDown => last,
        _ => return None,
    })
}

pub fn shown_disk_busy(sample: &Sample, name: &str) -> Option<f64> {
    sample
        .disks
        .iter()
        .find(|disk| disk.name == name)
        .and_then(|disk| disk.busy)
}

/// Whether a process is one the filter asks for, by anything its row says of
/// it: `title` is what the app it belongs to is called, where the list shows
/// that. A state and dedicated cores match in the language shown and in
/// English, the words for them everywhere else.
fn matches_filter(reading: &ProcessReading, title: Option<&str>, search: &Query) -> bool {
    let process = &reading.process;
    let dedicated = reading.dedicated_cores.then_some("dedicated cores");
    let state = process.state.label();
    search.matches_any(
        [
            process.name.as_str(),
            process.command.as_str(),
            process.user.as_str(),
            &process.pid.to_string(),
            state,
            locale::text(state),
        ]
        .into_iter()
        .chain(title)
        .chain(dedicated)
        .chain(dedicated.map(locale::text)),
    )
}

impl seeddesk_app_widgets::field_input::Host for App {
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        if let Some(adding) = &self.adding {
            let dialog = crate::layout::add_machine(self)?;
            return Some(seeddesk_app_widgets::text_field_view!(
                adding.field.field(),
                &self.text,
                dialog.field_text,
                theme::text_size()
            ));
        }
        if !(self.filter_available() && self.filter.focused()) {
            return None;
        }
        let area = crate::layout::processes(self).filter_text;
        Some(seeddesk_app_widgets::text_field_view!(
            self.filter.field(),
            &self.text,
            area,
            theme::text_size()
        ))
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if self.adding.is_some() {
            return crate::layout::add_machine(self).is_some_and(|dialog| dialog.field.holds(x, y));
        }
        if self.filter_available() && crate::layout::processes(self).filter.holds(x, y) {
            self.filter.set_focused(true);
            true
        } else {
            false
        }
    }
    fn text_field_mut(&mut self) -> Option<&mut seeddesk_app_widgets::field::Field> {
        if self.adding.is_some() {
            return self.adding_field_mut();
        }
        (self.filter_available() && self.filter.focused()).then(|| self.filter.field_mut())
    }
    fn text_field_changed(&mut self) {
        self.rebuild();
    }
}

#[cfg(test)]
mod watching_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn what_a_reading_lacks_stays_blank_on_the_clock_the_graphs_share() {
        let mut app = sample();
        app.time_window = TimeWindow::FiveMinutes;
        let reading = |taken, cpu, memory, gpu, received| Sample {
            taken,
            cpu,
            memory,
            gpu,
            received,
            ..Sample::default()
        };
        let raw = vec![
            reading(1_000, Some(0.1), 0.2, None, None),
            reading(1_001, None, 0.4, Some(0.3), Some(7)),
            reading(1_002, Some(0.8), 0.6, Some(0.5), Some(9)),
        ];
        app.recorded_history(raw.clone());
        app.apply_history(crate::record::HistoryChange {
            base: 0,
            revision: 1,
            reset: false,
            evicted: vec![std::sync::Arc::new(raw[0].clone())],
            appended: vec![std::sync::Arc::new(reading(
                1_003,
                None,
                0.7,
                Some(0.6),
                None,
            ))],
        });
        let drawn = |points: Vec<(f64, f64)>| {
            points
                .into_iter()
                .filter(|(_, value)| value.is_finite())
                .map(|(at, value)| (at.round() as i64 + 1, value))
                .collect::<Vec<_>>()
        };
        // One pixel for each second, whose points stand where it begins.
        assert_eq!(
            drawn(app.graph_points(ProcessMetric::Cpu, 300)),
            [(1_002, 0.8)]
        );
        assert_eq!(
            drawn(app.graph_points(ProcessMetric::Memory, 300)),
            [(1_001, 0.4), (1_002, 0.6), (1_003, 0.7)]
        );
        assert_eq!(
            drawn(app.graph_points(ProcessMetric::Gpu, 300)),
            [(1_001, 0.3), (1_002, 0.5), (1_003, 0.6)]
        );
        let [received, sent] = app.network_points(300);
        assert_eq!(drawn(received), [(1_001, 7.0), (1_002, 9.0)]);
        assert_eq!(drawn(sent), []);
        assert_eq!(app.history_readings(ProcessMetric::Cpu), 1);
        assert_eq!(app.history_readings(ProcessMetric::Memory), 3);
        assert_eq!(app.history_readings(ProcessMetric::Network), 2);
        let explained = |taken| app.history_sample(HistorySelection::at(ProcessMetric::Cpu, taken));
        assert_eq!(explained(1_002).unwrap().memory, 0.6);
        assert!(explained(1_003).is_none());
    }

    #[test]
    fn a_delta_with_a_missing_base_requires_a_full_reset() {
        let mut app = sample();
        app.recorded_history(vec![Sample {
            cpu: Some(0.2),
            memory: 0.4,
            ..Sample::default()
        }]);
        app.history_revision = 7;
        app.refresh();
        let request = app.take_sample().unwrap();
        let mut answer = finished_sample(request, app.reading.processes.clone());
        answer.history.reset = false;
        answer.history.base = 900;
        app.sample_finished(answer);
        assert_eq!(app.history_readings(ProcessMetric::Cpu), 1);
        let request = app.take_sample().unwrap();
        assert_eq!(request.history_base, 0);
    }

    fn finished_sample(
        request: crate::worker::SampleRequest,
        rows: Vec<ProcessReading>,
    ) -> crate::worker::Snapshot {
        crate::worker::Snapshot {
            request,
            machine: Some(Machine::default()),
            taken: Some(crate::record::now_seconds()),
            table_available: true,
            history: crate::record::HistoryChange {
                base: 0,
                revision: 1,
                reset: true,
                appended: Vec::new(),
                evicted: Vec::new(),
            },
            busiest: None,
            table: crate::system::ProcessTable {
                rows,
                ..Default::default()
            },
            stalls: None,
            fault: None,
            remote: None,
            machines: crate::worker::MachinesAnswer::default(),
            installer: None,
            preferences: None,
        }
    }
    #[test]
    fn pending_samples_coalesce_without_blocking_input_and_invalidated_samples_cannot_replace_rows()
    {
        let mut app = sample();
        app.refresh();
        let request = app.take_sample().unwrap();
        for _ in 0..100 {
            app.refresh();
        }
        assert!(app.take_sample().is_none());
        app.filter.insert("firefox");
        app.rebuild();
        app.sort_by(Column::Pid);
        app.invalidate_sample();
        let rows = app.reading.processes.clone();
        app.sample_finished(finished_sample(request, Vec::new()));
        assert_eq!(app.reading.processes, rows);
        let fresh = app.take_sample().unwrap();
        app.sample_finished(finished_sample(fresh, rows));
        assert_eq!(app.filter.text(), "firefox");
        assert_eq!(app.view.len(), 1);
        assert!(app.take_sample().is_none());
    }
    #[test]
    fn a_missing_pick_waits_for_a_fresh_identity_and_escape_cancels_that_interest() {
        let mut app = sample();
        let target = app.reading.processes[0].clone();
        app.reading.processes.clear();
        assert!(!app.select_window_process(target.process.pid as u32, target.process.start_ticks));
        assert!(app.finding_window);
        assert!(app.status.is_empty());
        let request = app.take_sample().unwrap();
        app.sample_finished(finished_sample(request, vec![target.clone()]));
        assert_eq!(app.selected, Some(RowId::Process(target.process.pid)));
        assert!(!app.finding_window);
        app.reading.processes.clear();
        app.select_window_process(target.process.pid as u32, target.process.start_ticks);
        let request = app.take_sample().unwrap();
        assert!(app.key(Key::Escape, Default::default(), None));
        app.sample_finished(finished_sample(request, vec![target]));
        assert_eq!(app.selected, None);
        assert!(!app.finding_window);
    }
    #[test]
    fn a_late_core_query_cannot_change_a_reopened_menu() {
        let mut app = sample();
        app.selected = Some(RowId::Process(11));
        app.open_menu_on_selection();
        let (old, pid, ticks) = app.take_cores_request().unwrap();
        app.menu = None;
        app.open_menu_on_selection();
        app.cores_finished(old, pid, ticks, Ok(Cores { held: 1, most: 2 }));
        assert_eq!(app.menu.as_ref().unwrap().cores, CoresOffer::Asking);
        let (current, pid, ticks) = app.take_cores_request().unwrap();
        app.cores_finished(current, pid, ticks, Ok(Cores { held: 1, most: 2 }));
        assert_eq!(
            app.menu.as_ref().unwrap().cores,
            CoresOffer::Offered(Cores { held: 1, most: 2 })
        );
    }

    #[test]
    fn cores_answered_while_the_pointer_rests_on_their_list_are_offered_at_once() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        right_click(&mut app, x, y);
        let (menu, pid, ticks) = app.take_cores_request().unwrap();
        let (x, y) = menu_item_centre(&app, MenuItem::DedicatedCores);
        app.pointer_moved(x, y);
        assert!(cores_list(&app).note().is_some(), "the list stands open");
        assert_eq!(
            app.menu.as_ref().and_then(|menu| menu.cores_note()),
            Some("Asking SeedDesk…".into())
        );
        app.cores_finished(menu, pid, ticks, Ok(Cores { held: 0, most: 3 }));
        assert_eq!(
            app.menu.as_ref().unwrap().cores,
            CoresOffer::Offered(Cores { held: 0, most: 3 }),
            "resting on the menu does not hold the answer back"
        );
        assert_eq!(cores_list(&app).items().len(), 3);
        assert!(!app.settle_cores(), "nothing is left waiting");
    }

    #[test]
    fn end_task_answers_use_shared_keyboard_traversal_and_palette_commands() {
        let mut app = sample();
        app.selected = Some(RowId::Process(11));
        app.ask_to_end();
        let plain = TextFieldModifiers::default();
        assert_eq!(app.question.as_ref().unwrap().view.focused(), 0);
        app.key(Key::Tab, plain, None);
        assert_eq!(app.question.as_ref().unwrap().view.focused(), 1);
        let force = app.command_table().get(51).unwrap().clone();
        assert_eq!(force.name, "Force end");
        let enter = seeddesk_app_widgets::commands::press(Key::Enter, None, plain);
        assert_eq!(
            app.command_table()
                .matching(&enter.0, enter.1)
                .unwrap()
                .action,
            51
        );
        app.key(
            Key::Tab,
            TextFieldModifiers {
                shift: true,
                ..plain
            },
            None,
        );
        assert_eq!(app.question.as_ref().unwrap().view.focused(), 0);
        app.key(Key::Right, plain, None);
        assert_eq!(app.question.as_ref().unwrap().view.focused(), 1);
        app.key(Key::Left, plain, None);
        assert_eq!(app.question.as_ref().unwrap().view.focused(), 0);
        app.run_table_command(52);
        assert!(app.question.is_none());
        app.ask_to_end();
        assert!(app.run_table_command(51));
        assert!(app.question.is_none());
    }

    #[test]
    fn an_end_task_question_declares_its_answers_and_disables_refresh() {
        let mut app = sample();
        app.selected = app.row_id(0);
        app.ask_to_end();
        let plain = TextFieldModifiers::default();
        let enter = seeddesk_app_widgets::commands::press(Key::Enter, None, plain);
        assert_eq!(
            app.command_table()
                .matching(&enter.0, enter.1)
                .unwrap()
                .action,
            50
        );
        assert!(!app.command_table().get(1).unwrap().enabled);
        assert!(app.key(Key::Escape, plain, None));
        assert!(app.question.is_none());
        assert!(
            !app.run_table_command(50),
            "the dismissed question cannot end a task"
        );
    }

    use super::{
        columns::{compare, ignoring_case},
        matches_filter, App, Arrangement, Asks, BranchEnd, Column, Control, CoresOffer, DiskChoice,
        EndAnswer, HistorySelection, Key, MenuItem, PriorityChange, ProcessMetric, RowId,
        Scheduling, Shape, Sort, Tab, TimeWindow, MISSING_READINGS, PROCESS_LEGEND_LIMIT,
    };
    use crate::disks::DiskSample;
    use crate::ending::{self, Ending, Suspension};
    use crate::geom::Rect;
    use crate::history::ProcessHistory;
    use crate::layout;
    use crate::priority::{Cores, Priority};
    use crate::record::{HistoricalProcess, Record, Sample};
    use crate::stalls::{Clearing, Finding as StallFinding, Row as StallRow, RowKey};
    use crate::storage::SolidStateDrive;
    use crate::system::{Machine, Memory, Process, ProcessReading, State};
    use crate::test_support::{
        app_with_processes as app, centre, click, click_rect, disk, nvme_drive_smart, open_window,
        right_click, text, AppearanceGuard,
    };
    use crate::theme;
    use seeddesk_app_storage::test_support::Directory;
    use seeddesk_app_ui::search::Query;
    use seeddesk_app_widgets::outline::Branch;
    use seeddesk_app_widgets::scroll_view::ScrollView;
    use seeddesk_app_widgets::table;
    use seeddesk_ui::{ButtonState, TextFieldModifiers};
    use std::cmp::Ordering;
    use std::time::{Duration, Instant};

    fn sample() -> App {
        app(&[
            (11, "firefox", 0.30, 900 << 20, 40),
            (2, "seeddesk-desktop", 0.10, 300 << 20, 12),
            (7, "bash", 0.00, 4 << 20, 1),
        ])
    }

    #[test]
    fn suspension_requests_keep_exact_targets_and_return_paths_without_inventing_state() {
        let mut app = sample();
        app.selected = Some(RowId::Process(11));
        let target = app.capture_suspension_target().unwrap();
        assert_eq!(target.identity(), (11, 1100));
        assert!(app.request_suspension(target.clone(), Suspension::Pause));
        assert!(app.suspension_pending(&target));
        assert!(!app.request_suspension(target.clone(), Suspension::Resume));
        let (operation, change) = app.take_suspension_request().unwrap();
        assert!(app.take_suspension_request().is_none());
        app.selected = Some(RowId::Process(2));
        app.filter.insert("does not match");
        app.rebuild();
        app.suspension_finished(operation.wrapping_add(1), change.clone(), Ok(()));
        assert!(app.suspension_pending(&target));
        assert!(app.resume_targets.is_empty());
        app.suspension_finished(operation, change.clone(), Ok(()));
        assert!(!app.suspension_pending(&target));
        assert_eq!(app.resume_targets.get(&target.identity()), Some(&target));
        assert_eq!(
            app.reading
                .processes
                .iter()
                .find(|row| row.process.pid == 11)
                .unwrap()
                .process
                .state,
            State::Sleeping
        );
        assert!(app.request_suspension(target.clone(), Suspension::Resume));
        let (resume, resuming) = app.take_suspension_request().unwrap();
        // A delayed duplicate answer for the earlier operation cannot clear
        // this pending Resume, even though it names the same exact process.
        app.suspension_finished(operation, change, Ok(()));
        assert!(app.suspension_pending(&target));
        app.suspension_finished(resume, resuming, Err("fixture refusal".into()));
        assert!(app.resume_targets.contains_key(&target.identity()));
        assert!(app.suspension_result.as_ref().unwrap().1.is_err());
        assert!(app.request_suspension(target.clone(), Suspension::Resume));
        let (resume, resuming) = app.take_suspension_request().unwrap();
        app.suspension_finished(resume, resuming, Ok(()));
        assert!(app.resume_targets.is_empty());
    }

    #[test]
    fn a_retired_resume_command_never_targets_a_new_birth_with_the_same_pid_and_name() {
        let mut app = sample();
        app.selected = Some(RowId::Process(11));
        let original = app.capture_suspension_target().unwrap();
        assert!(app.request_suspension(original.clone(), Suspension::Pause));
        let (operation, change) = app.take_suspension_request().unwrap();
        app.suspension_finished(operation, change, Ok(()));
        let old_command = app.resume_commands.action(&original.identity()).unwrap();

        assert!(app.run_table_command(old_command));
        let (operation, change) = app.take_suspension_request().unwrap();
        app.suspension_finished(operation, change, Ok(()));
        app.reading
            .processes
            .iter_mut()
            .find(|row| row.process.pid == original.pid)
            .unwrap()
            .process
            .start_ticks += 1;
        app.rebuild();
        let replacement = app.capture_suspension_target().unwrap();
        assert_eq!(replacement.name, original.name);
        assert_ne!(replacement.identity(), original.identity());
        assert!(app.request_suspension(replacement.clone(), Suspension::Pause));
        let (operation, change) = app.take_suspension_request().unwrap();
        app.suspension_finished(operation, change, Ok(()));
        let new_command = app.resume_commands.action(&replacement.identity()).unwrap();
        assert_ne!(new_command, old_command);

        app.filter.insert("a filter that hides the process");
        app.rebuild();
        assert!(app.view.is_empty());
        assert!(!app.run_table_command(old_command));
        assert!(app.take_suspension_request().is_none());
        assert!(app.run_table_command(new_command));
        let (_, resumed) = app.take_suspension_request().unwrap();
        assert_eq!(resumed.action, Suspension::Resume);
        assert_eq!(resumed.target.identity(), replacement.identity());
    }

    #[test]
    fn a_stale_menu_never_captures_the_new_process_at_its_pid_and_worker_loss_clears_pending() {
        let mut app = sample();
        app.open_menu(RowId::Process(11), (10, 10));
        let target = app.capture_suspension_target().unwrap();
        app.reading
            .processes
            .iter_mut()
            .find(|row| row.process.pid == 11)
            .unwrap()
            .process
            .start_ticks += 1;
        app.rebuild();
        assert!(app.capture_suspension_target().is_none());
        assert!(app.request_suspension(target.clone(), Suspension::Pause));
        let (operation, change) = app.take_suspension_request().unwrap();
        app.sampling_stopped("reader unavailable".into());
        assert!(
            app.suspension_pending(&target),
            "only the scheduling lane carries it"
        );
        app.control_stopped_owned(crate::worker::stopped_message(crate::worker::Lane::Control));
        assert!(!app.suspension_pending(&target));
        assert!(app.suspension_result.as_ref().unwrap().1.is_err());
        app.suspension_finished(operation, change, Ok(()));
        assert!(app.resume_targets.is_empty());
        assert!(!app.request_suspension(target, Suspension::Resume));
    }

    fn performance_page(width: i32, height: i32) -> App {
        let mut app = sample();
        app.reading.machine.solid_state_drives = Some(drives(8));
        app.reading.machine.core_load = vec![Some(0.5); 24];
        app.measured();
        app.tab = Tab::Performance;
        app.resized(width, height);
        app
    }

    fn readings(page: &layout::Performance) -> Vec<(&'static str, Rect)> {
        let mut boxes = vec![
            ("CPU", page.cpu.graph),
            ("memory", page.memory.graph),
            ("disk", page.disk.graph),
            ("waiting", page.waiting.graph),
            ("GPU", page.gpu.graph),
            ("VRAM", page.vram.graph),
            ("network", page.network.graph),
            ("processors", page.cores),
            ("storage", page.storage.frame),
            ("storage freshness", page.storage.freshness),
        ];
        for figures in &page.figures {
            boxes.push(("figures", figures.frame));
        }
        boxes
    }

    fn whole_in_sight(page: &layout::Performance, area: Rect) -> bool {
        page.viewport.intersect(area) == area
    }

    #[test]
    fn every_performance_reading_scrolls_into_sight_by_keys_wheel_and_scrollbar() {
        let plain = TextFieldModifiers::default();
        for (width, height) in [(720, 560), (560, 380)] {
            let mut app = performance_page(width, height);
            assert!(layout::performance(&app).extent.scrolls());
            let mut seen = std::collections::BTreeSet::new();
            loop {
                let page = layout::performance(&app);
                for (index, (_, area)) in readings(&page).into_iter().enumerate() {
                    if whole_in_sight(&page, area) {
                        seen.insert(index);
                    }
                }
                if !app.key(Key::Down, plain, None) {
                    break;
                }
            }
            let page = layout::performance(&app);
            for (index, (name, _)) in readings(&page).into_iter().enumerate() {
                assert!(
                    seen.contains(&index),
                    "{name} never came into sight in {width}x{height}"
                );
            }
            assert_eq!(app.performance_scroll.offset(), page.extent.furthest());
            assert!(app.key(Key::Home, plain, None));
            assert_eq!(app.performance_scroll.offset(), 0);
            assert!(app.key(Key::End, plain, None));
            let end = layout::performance(&app);
            assert!(whole_in_sight(&end, end.storage.freshness));
            assert!(app.key(Key::PageUp, plain, None));
            assert!(app.performance_scroll.offset() < end.extent.furthest());

            let mut app = performance_page(width, height);
            let page = layout::performance(&app);
            app.pointer_moved(
                f64::from(page.cpu.graph.centre_x()),
                f64::from(page.cpu.graph.centre_y()),
            );
            let wheel = |notches| seeddesk_app_widgets::scroll_view::Wheel {
                notches,
                pixels: 0.0,
            };
            for _ in 0..100 {
                app.scroll_wheel(wheel(1));
            }
            let end = layout::performance(&app);
            assert_eq!(app.performance_scroll.offset(), end.extent.furthest());
            assert!(whole_in_sight(&end, end.storage.frame));

            // Wheel over the SSD table scrolls it until its limit, then chains to the page; reset
            // storage_scroll because the fixed pointer may have crossed the table during earlier
            // page scrolling.
            app.storage_scroll.reset();
            let rows = end.storage.table.body;
            app.pointer_moved(f64::from(rows.centre_x()), f64::from(rows.centre_y()));
            let furthest = end.extent.furthest();
            assert!(app.scroll_wheel(wheel(1)));
            assert_eq!(
                app.storage_scroll.offset(),
                super::WHEEL_ROWS.min(end.storage.table.extent().furthest())
            );
            assert_eq!(app.performance_scroll.offset(), furthest);
            while app.storage_scroll.offset() > 0 {
                assert!(app.scroll_wheel(wheel(-1)));
                assert_eq!(app.performance_scroll.offset(), furthest);
            }
            assert!(app.scroll_wheel(wheel(-1)));
            assert!(
                app.performance_scroll.offset() < furthest,
                "the page took the turn"
            );

            let mut app = performance_page(width, height);
            let page = layout::performance(&app);
            let thumb = page.bar.thumb;
            app.pointer_moved(f64::from(thumb.centre_x()), f64::from(thumb.centre_y()));
            assert_eq!(app.hovered(), Some(Control::PageScrollbar));
            app.press();
            assert!(app.dragging());
            app.pointer_moved(
                f64::from(thumb.centre_x()),
                f64::from(page.bar.track.bottom() + 50),
            );
            app.release();
            assert!(!app.dragging());
            assert_eq!(app.performance_scroll.offset(), page.extent.furthest());
        }
    }

    #[test]
    fn what_the_page_scrolled_out_of_sight_cannot_be_pressed_or_explained() {
        let mut app = performance_page(560, 380);
        let top = layout::performance(&app);
        app.performance_scroll
            .set(top.extent.furthest(), top.extent);
        let end = layout::performance(&app);
        // Whichever end hides the chooser: its laid-out place is outside the
        // viewport, over the tabs or the status bar, and is not the chooser.
        let hidden = if end.shows(end.disk_chooser) {
            app.performance_scroll.reset();
            top
        } else {
            end
        };
        assert!(!hidden.shows(hidden.disk_chooser));
        let chooser = hidden.disk_chooser;
        assert_ne!(
            app.control_at(f64::from(chooser.centre_x()), f64::from(chooser.centre_y())),
            Some(Control::DiskChooser)
        );
        // Nor is a graph's reading explained where the graph is out of sight.
        let plot = [
            hidden.cpu.plot,
            hidden.memory.plot,
            hidden.disk.plot,
            hidden.waiting.plot,
            hidden.gpu.plot,
            hidden.vram.plot,
            hidden.network.plot,
        ]
        .into_iter()
        .find(|plot| !hidden.shows(*plot))
        .expect("a short window hides at least one graph");
        app.pointer_moved(f64::from(plot.right() - 1), f64::from(plot.centre_y()));
        assert!(app.hovered_history_selection().is_none());
    }

    #[test]
    fn tab_gives_the_keys_to_the_ssd_table_and_brings_it_into_sight() {
        let plain = TextFieldModifiers::default();
        let mut app = performance_page(720, 560);
        assert!(app.key(Key::Tab, plain, None));
        assert!(app.storage_focused);
        let page = layout::performance(&app);
        assert!(whole_in_sight(&page, page.storage.frame));
        let offset = app.performance_scroll.offset();
        assert!(app.key(Key::Down, plain, None));
        assert_eq!(app.storage_scroll.offset(), 1, "the rows moved");
        assert_eq!(app.performance_scroll.offset(), offset, "the page did not");
        assert!(app.key(Key::End, plain, None));
        assert_eq!(
            app.storage_scroll.offset(),
            page.storage.table.extent().furthest()
        );
        app.performance_scroll.reset();
        assert!(app.key(Key::Up, plain, None));
        let page = layout::performance(&app);
        assert!(whole_in_sight(&page, page.storage.frame));
        assert!(app.key(Key::Escape, plain, None));
        assert!(!app.storage_focused);
        assert!(app.key(Key::Home, plain, None));
        assert_eq!(app.performance_scroll.offset(), 0);
    }

    #[test]
    fn the_page_keeps_its_place_through_new_readings_and_clamps_on_resize() {
        let mut app = performance_page(720, 560);
        let page = layout::performance(&app);
        let middle = page.extent.furthest() / 2;
        app.performance_scroll.set(middle, page.extent);
        let rows = app.reading.processes.clone();
        for _ in 0..3 {
            app.refresh();
            let request = app.take_sample().unwrap();
            let mut answer = finished_sample(request, rows.clone());
            answer.machine = Some(app.reading.machine.clone());
            app.sample_finished(answer);
            assert_eq!(app.performance_scroll.offset(), middle);
        }
        app.resized(1000, 760);
        let tall = layout::performance(&app);
        assert!(app.performance_scroll.offset() <= tall.extent.furthest());
        app.resized(720, 560);
        let short = layout::performance(&app);
        assert!(app.performance_scroll.offset() <= short.extent.furthest());
    }

    #[test]
    fn larger_text_still_reaches_every_reading() {
        let _guard = AppearanceGuard::with(|appearance| {
            appearance.preferences.text_size = seeddesk_ui::appearance::TextSize::LARGEST;
        });
        let mut app = performance_page(720, 560);
        let page = layout::performance(&app);
        assert!(page.extent.scrolls());
        app.performance_scroll
            .set(page.extent.furthest(), page.extent);
        let end = layout::performance(&app);
        assert!(whole_in_sight(&end, end.storage.freshness));
    }

    #[test]
    fn a_stale_disk_census_is_said_apart_from_the_current_figures() {
        let mut app = sample();
        let rows = app.reading.processes.clone();
        app.refresh();
        let request = app.take_sample().unwrap();
        let mut answer = finished_sample(request, rows.clone());
        answer.table.disk_stale = Some(Duration::from_secs(125));
        app.sample_finished(answer);
        assert_eq!(
            app.measurement_notice().as_deref(),
            Some("Disk activity per process has not updated for 0:02:05, so none is recorded.")
        );
        assert!(app.measuring(), "the machine's own figures are current");
        assert_eq!(app.reading.processes.len(), rows.len());
        app.refresh();
        let request = app.take_sample().unwrap();
        app.sample_finished(finished_sample(request, rows));
        assert_eq!(app.measurement_notice(), None);
    }

    #[test]
    fn a_stalled_sample_neither_holds_back_nor_rolls_back_scheduling() {
        let mut app = sample();
        app.refresh();
        let stalled = app.take_sample().unwrap();
        let old_rows = app.reading.processes.clone();
        app.open_menu(RowId::Process(11), (10, 10));
        let (menu, pid, ticks) = app.take_cores_request().unwrap();
        app.cores_finished(menu, pid, ticks, Ok(Cores { held: 0, most: 2 }));
        let high = Control::MenuItem(MenuItem::Priority(Priority::High));
        assert!(app.enabled(high));
        assert!(app.enabled(Control::MenuItem(MenuItem::Pause)));
        app.choose(MenuItem::Priority(Priority::High));
        let (operation, change) = app.take_scheduling_request().unwrap();
        assert!(app.take_sample().is_none());
        app.scheduling_finished(operation, &change, Ok(()));
        let nice = |app: &App| {
            app.reading
                .processes
                .iter()
                .find(|row| row.process.pid == 11)
                .unwrap()
                .process
                .nice
        };
        assert_eq!(nice(&app), Priority::High.nice());
        // The stalled read finally answers with what it saw before the
        // change. It frees the reader but cannot undo the new priority.
        app.sample_finished(finished_sample(stalled.clone(), old_rows));
        assert_eq!(nice(&app), Priority::High.nice());
        let fresh = app.take_sample().unwrap();
        assert!(fresh.epoch > stalled.epoch);
    }

    #[test]
    fn each_lane_failure_takes_away_only_what_ran_on_it() {
        let mut app = sample();
        app.sampling_stopped_owned(crate::worker::stopped_message(crate::worker::Lane::Sample));
        app.open_menu(RowId::Process(11), (10, 10));
        assert!(app.take_cores_request().is_some());
        for item in [
            MenuItem::Priority(Priority::Normal),
            MenuItem::DedicatedCores,
            MenuItem::Pause,
        ] {
            assert!(app.enabled(Control::MenuItem(item)), "{item:?}");
        }

        let mut app = sample();
        app.open_menu(RowId::Process(11), (10, 10));
        let asked = app.take_cores_request().unwrap();
        app.selected = Some(RowId::Process(11));
        let target = app.capture_suspension_target().unwrap();
        app.control_stopped_owned(crate::worker::stopped_message(crate::worker::Lane::Control));
        assert!(matches!(
            app.menu.as_ref().unwrap().cores,
            CoresOffer::Refused(_)
        ));
        app.cores_finished(asked.0, asked.1, asked.2, Ok(Cores { held: 0, most: 2 }));
        assert!(!app.settle_cores());
        assert!(matches!(
            app.menu.as_ref().unwrap().cores,
            CoresOffer::Refused(_)
        ));
        for item in [
            MenuItem::Priority(Priority::Normal),
            MenuItem::DedicatedCores,
            MenuItem::Pause,
        ] {
            assert!(!app.enabled(Control::MenuItem(item)), "{item:?}");
        }
        assert!(!app.enabled(Control::MenuItem(MenuItem::EndTask)));
        assert!(app.enabled(Control::MenuItem(MenuItem::CopyCommand)));
        assert!(!app.request_suspension(target, Suspension::Pause));
        app.open_menu(RowId::Process(2), (10, 10));
        assert!(app.take_cores_request().is_none());
        assert!(matches!(
            app.menu.as_ref().unwrap().cores,
            CoresOffer::Refused(_)
        ));
        app.refresh();
        assert!(app.take_sample().is_some());
        assert!(app.sampling_fault.is_none());
    }

    fn drives(count: usize) -> Vec<SolidStateDrive> {
        (0..count)
            .map(|index| {
                nvme_drive_smart(
                    index,
                    format!("SSD {index}"),
                    1_000_000_000_000,
                    10_000_000_000,
                    10,
                    86_400,
                    100,
                )
            })
            .collect()
    }

    fn history_sample(
        taken: u64,
        cpu: Option<f64>,
        memory: f64,
        total: u32,
        processes: Vec<HistoricalProcess>,
    ) -> Sample {
        Sample {
            taken,
            cpu,
            memory,
            processes: Some(ProcessHistory {
                total,
                processes,
                ..ProcessHistory::default()
            }),
            ..Sample::default()
        }
    }

    fn measured(scratch: &Directory) -> App {
        App::new(
            text(),
            crate::system::Monitor::new(),
            Record::at(scratch.path.as_path().to_owned(), None),
            crate::stalls::Record::unmeasured(),
        )
    }

    #[test]
    fn heading_drag_reorders_columns_and_the_name_remains_flexible() {
        use seeddesk_app_window::shell::BTN_LEFT;
        let app = app(&[(41, "worker", 12., 1024, 2)]);
        let mut window = open_window(app.width, app.height, app);
        let app = &window.app().app;
        let header = crate::layout::processes(app).table.header;
        let rows = app.column_rows(&crate::layout::processes(app).table);
        let cpu = app
            .columns
            .iter()
            .position(|c| *c == super::Column::Cpu)
            .unwrap();
        window.move_to(
            f64::from(rows[cpu].centre_x()),
            f64::from(header.centre_y()),
        );
        window.press(BTN_LEFT);
        window.move_to(f64::from(header.x + 2), f64::from(header.centre_y()));
        let marker = seeddesk_app_widgets::reorder::marker(
            seeddesk_app_widgets::reorder::Axis::Horizontal,
            header,
            &rows,
            window.app().app.column_reorder.before().unwrap(),
        )
        .unwrap();
        assert_eq!(
            window.frame().at(marker.centre_x(), marker.centre_y()),
            seeddesk_app_widgets::tabs::accent()
        );
        window.release(BTN_LEFT);
        let app = &window.app().app;
        assert_eq!(app.columns[0], super::Column::Cpu);
        let name = app
            .columns
            .iter()
            .position(|c| *c == super::Column::Name)
            .unwrap();
        assert!(app.process_columns()[name].width.fills());
        // The columns fill what the scrollbar's own room leaves of the header.
        let table = layout::processes(app).table;
        assert_eq!(
            table.spans.iter().map(|s| s.1).sum::<i32>(),
            table.body.width
        );
        assert_eq!(app.view[0].process.pid, 41);
    }

    #[test]
    fn a_window_draws_the_measurement_rather_than_one_of_its_own() {
        let scratch = Directory::new("app-measured");
        let mut app = measured(&scratch);
        assert_eq!(
            app.reading.machine,
            Machine::default(),
            "nothing has measured this machine yet, so there is nothing to draw"
        );
        assert_eq!(app.memory_fraction(), None);
        assert_eq!(app.history_readings(ProcessMetric::Cpu), 0);

        let mut recorder = crate::record::Log::new(scratch.path.as_path().to_owned());
        let machine = Machine {
            uptime: 60,
            load_average: [1.0, 0.5, 0.25],
            busy_ticks: 4200,
            running: 2,
            memory: Memory {
                total: 1000,
                available: 250,
                ..Memory::default()
            },
            cpu_load: Some(0.5),
            core_load: vec![Some(0.5), Some(0.5)],
            ..Machine::default()
        };
        recorder.publish(
            machine.clone(),
            &[],
            &[],
            false,
            crate::record::Moment::now(),
        );
        app.refresh_now();

        assert_eq!(
            app.reading.machine, machine,
            "a window opened onto a machine something was already measuring \
             shows what was measured"
        );
        assert_eq!(app.memory_fraction(), Some(0.75));
        assert_eq!(app.reading.machine.processors(), 2);
        assert_eq!(
            app.history_readings(ProcessMetric::Memory),
            1,
            "and the graph is the measurement's history, not a graph this \
             window has been filling in since it opened"
        );
        assert_eq!(app.measurement_notice(), None);
    }

    #[test]
    fn a_window_with_nothing_measuring_says_so_rather_than_drawing_zeros() {
        let scratch = Directory::new("app-unmeasured");
        let mut app = measured(&scratch);
        assert_eq!(
            app.measurement_notice(),
            None,
            "a measurement that is only just starting is not one that has stopped"
        );
        for _ in 0..MISSING_READINGS {
            app.refresh_now();
        }
        let notice = app
            .measurement_notice()
            .expect("a window that has found nothing for this long says so");
        assert!(
            notice.starts_with("Nothing is measuring this machine"),
            "{notice}"
        );
        assert_eq!(
            app.memory_fraction(),
            None,
            "an unmeasured machine is not an empty one"
        );
        assert_eq!(app.reading.machine.cpu_load, None);
        assert!(
            !app.reading.processes.is_empty(),
            "and the process table is this window's own to read, so it is still there"
        );
    }

    #[test]
    fn a_measurement_that_stopped_being_taken_is_not_shown_as_the_present() {
        let scratch = Directory::new("app-stale");
        let mut recorder = crate::record::Log::new(scratch.path.as_path().to_owned());
        recorder.publish(
            Machine {
                cpu_load: Some(0.5),
                memory: Memory {
                    total: 1000,
                    available: 500,
                    ..Memory::default()
                },
                ..Machine::default()
            },
            &[],
            &[],
            false,
            crate::record::Moment {
                wall: crate::record::now_seconds() - 600,
                // Later than now: from before the machine started again.
                monotonic_ms: u64::MAX,
            },
        );
        let mut app = measured(&scratch);
        app.refresh_now();
        assert_eq!(
            app.reading.machine.cpu_load, None,
            "a reading taken ten minutes ago is not what this machine is doing now"
        );
        assert_eq!(app.memory_fraction(), None);
        assert_eq!(app.history_readings(ProcessMetric::Cpu), 0);
    }

    fn row_centre(app: &App, index: usize) -> (f64, f64) {
        centre(layout::processes(app).table.row(index))
    }

    #[test]
    fn the_list_starts_with_the_busiest_process_at_the_top() {
        let app = sample();
        assert_eq!(app.sort, super::BUSIEST_FIRST);
        assert_eq!(
            app.view
                .iter()
                .map(|row| row.process.pid)
                .collect::<Vec<_>>(),
            vec![11, 2, 7]
        );
    }

    #[test]
    fn pressing_a_column_heading_orders_by_it_and_pressing_it_again_turns_it_round() {
        let mut app = sample();
        app.sort_by(Column::Name);
        assert!(app.sort.ascending, "a name is looked up alphabetically");
        assert_eq!(
            app.view
                .iter()
                .map(|row| row.process.name.as_str())
                .collect::<Vec<_>>(),
            vec!["bash", "firefox", "seeddesk-desktop"]
        );
        app.sort_by(Column::Name);
        assert!(!app.sort.ascending);
        assert_eq!(app.view[0].process.name, "seeddesk-desktop");

        for row in &mut app.reading.processes {
            row.process.nice = match row.process.pid {
                2 => -5,
                7 => 0,
                _ => 10,
            };
        }
        app.rebuild();
        app.sort_by(Column::Nice);
        assert!(app.sort.ascending, "lower nice values are favoured first");
        assert_eq!(
            app.view
                .iter()
                .map(|row| row.process.pid)
                .collect::<Vec<_>>(),
            vec![2, 7, 11]
        );

        app.sort_by(Column::Memory);
        assert!(
            !app.sort.ascending,
            "a measurement is looked at largest first"
        );
        assert_eq!(app.view[0].process.pid, 11);

        app.sort_by(Column::Launched);
        assert!(
            !app.sort.ascending,
            "launch times are first looked at newest-first"
        );
        assert_eq!(
            app.view
                .iter()
                .map(|row| row.process.pid)
                .collect::<Vec<_>>(),
            vec![11, 7, 2]
        );
        app.sort_by(Column::Launched);
        assert_eq!(
            app.view
                .iter()
                .map(|row| row.process.pid)
                .collect::<Vec<_>>(),
            vec![2, 7, 11],
            "pressing the launch-time heading again puts the oldest first"
        );
    }

    #[test]
    fn a_heading_is_pressed_by_clicking_where_it_is_drawn() {
        let mut app = sample();
        let page = layout::processes(&app);
        let network = app
            .columns
            .iter()
            .position(|column| *column == Column::Network)
            .expect("the network column");
        let cell = page.table.headings[network];
        assert_eq!(
            app.control_at(f64::from(cell.x + 6), f64::from(cell.centre_y())),
            Some(Control::Heading(Column::Network))
        );
        click(&mut app, f64::from(cell.x + 6), f64::from(cell.centre_y()));
        assert_eq!(app.sort.column, Column::Network);
    }

    #[test]
    fn dragging_a_heading_divider_resizes_the_columns_beside_it() {
        let mut app = sample();
        let page = layout::processes(&app);
        let before = page.table.spans.clone();
        let divider = 1; // PID / User
        let x = page.table.body.x + before[divider].0 + before[divider].1;
        let y = page.table.header.centre_y();

        assert!(!app.wants_column_resize_cursor());
        app.pointer_moved(f64::from(x), f64::from(y));
        assert_eq!(app.hovered(), Some(Control::ColumnDivider(divider)));
        assert!(app.wants_column_resize_cursor());
        app.press();
        assert_eq!(app.widths.resizing(), Some(divider));
        assert!(app.pointer_moved(f64::from(x + 20), f64::from(y)));

        let after = layout::processes(&app).table.spans;
        assert_eq!(after[divider].1, before[divider].1 + 20);
        assert_eq!(after[divider + 1].1, before[divider + 1].1 - 20);
        assert_eq!(
            after.iter().map(|(_, width)| width).sum::<i32>(),
            page.table.body.width,
            "resizing does not leave a gap or overflow the table"
        );

        app.pointer_moved(f64::from(x + 1000), f64::from(y));
        assert!(
            app.wants_column_resize_cursor(),
            "the resize cursor stays while a divider is carried past its limit"
        );
        assert_eq!(
            layout::processes(&app).table.spans[divider + 1].1,
            super::COLUMN_MINIMUM,
            "the column on the right stays usable"
        );
        app.pointer_moved(f64::from(x - 1000), f64::from(y));
        assert_eq!(
            layout::processes(&app).table.spans[divider].1,
            super::COLUMN_MINIMUM,
            "the column on the left stays usable"
        );
        app.release();
        assert_eq!(app.widths.resizing(), None);
        assert!(!app.wants_column_resize_cursor());
    }

    #[test]
    fn dragging_the_first_divider_resizes_the_flexible_name_column() {
        let mut app = sample();
        let page = layout::processes(&app);
        let before = page.table.spans.clone();
        let x = page.table.body.x + before[0].1;
        let y = page.table.header.centre_y();

        app.pointer_moved(f64::from(x), f64::from(y));
        app.press();
        app.pointer_moved(f64::from(x + 20), f64::from(y));
        let after = layout::processes(&app).table.spans;
        assert_eq!(after[0].1, before[0].1 + 20);
        assert_eq!(after[1].1, before[1].1 - 20);
        app.release();
    }

    #[test]
    fn find_window_starts_one_pick_and_stays_disabled_until_it_finishes() {
        let mut app = sample();
        let button = layout::processes(&app).find_window;
        assert_eq!(
            app.control_at(f64::from(button.x + 2), f64::from(button.centre_y())),
            Some(Control::FindWindow)
        );
        click(
            &mut app,
            f64::from(button.x + 2),
            f64::from(button.centre_y()),
        );
        assert!(app.finding_window);
        assert!(!app.enabled(Control::FindWindow));
        assert!(app.take_window_process_pick_request());
        assert!(
            !app.take_window_process_pick_request(),
            "one click raises exactly one protocol request"
        );

        app.cancel_window_process_pick("cancelled");
        assert!(!app.finding_window);
        assert!(app.enabled(Control::FindWindow));
        assert!(app.status.is_empty(), "leaving the picker is not a failure");
    }

    #[test]
    fn a_picked_window_reveals_and_selects_only_the_same_process_instance() {
        let mut app = sample();
        app.tab = Tab::Performance;
        app.filter.set_focused(true);
        app.filter.insert("firefox");
        app.rebuild();
        assert_eq!(app.view.len(), 1);

        app.finding_window = true;
        assert!(app.select_window_process(7, 700));
        assert_eq!(app.tab, Tab::Processes);
        assert!(app.filter.is_empty());
        assert!(!app.filter.focused());
        assert_eq!(app.selected, Some(RowId::Process(7)));
        assert_eq!(app.selected_row().unwrap().process.name, "bash");
        assert!(!app.finding_window);
        assert!(app.status.is_empty());

        let mut reused = sample();
        reused.selected = Some(RowId::Process(11));
        assert!(!reused.select_window_process(7, u64::MAX));
        let request = reused.take_sample().unwrap();
        let rows = reused.reading.processes.clone();
        reused.sample_finished(finished_sample(request, rows));
        assert_eq!(reused.selected, None);
        let notice = reused
            .status
            .words()
            .cloned()
            .expect("a stale process identity is explained");
        assert!(notice.is_trouble());
        assert!(notice.text.contains("process ended"), "{notice:?}");
    }

    #[track_caller]
    fn workers(count: i32) -> App {
        let many: Vec<(i32, &str, f64, u64, u32)> = (0..count)
            .map(|index| (index + 2, "worker", 0.0, 1 << 20, 1))
            .collect();
        app(&many)
    }

    fn crowded() -> App {
        let names: Vec<String> = (1..=200).map(|pid| format!("p{pid}")).collect();
        let rows: Vec<(i32, &str, f64, u64, u32)> = names
            .iter()
            .enumerate()
            .map(|(index, name)| (index as i32 + 1, name.as_str(), 0.0, 0, 1))
            .collect();
        app(&rows)
    }

    fn only_busy(app: &mut App, pid: i32) {
        for reading in &mut app.reading.processes {
            reading.load = Some(if reading.process.pid == pid { 0.9 } else { 0.0 });
        }
    }

    #[test]
    fn a_picked_row_is_revealed_and_stays_in_sight_as_the_order_moves_it() {
        let mut app = crowded();
        let visible = app.visible_rows();
        assert!(
            app.view.len() > visible * 2,
            "the list is longer than the window"
        );

        app.finding_window = true;
        assert!(app.select_window_process(150, 15_000));
        let revealed = app
            .selected_index()
            .expect("the picked process is in the list");
        assert!(
            revealed >= visible,
            "and it is far enough down to need revealing"
        );
        assert!(app.in_view(revealed), "so the pick scrolled the list to it");

        only_busy(&mut app, 150);
        app.rebuild();
        assert_eq!(app.selected_index(), Some(0));
        assert!(
            app.in_view(0),
            "the row the reader is watching came with it"
        );

        only_busy(&mut app, 1);
        app.rebuild();
        let index = app.selected_index().expect("the process is still running");
        assert!(index >= visible, "the row moved well down the list");
        assert!(app.in_view(index), "and the list followed it there");
    }

    #[test]
    fn a_selected_row_scrolled_out_of_sight_leaves_the_list_where_the_reader_put_it() {
        let mut app = crowded();
        app.finding_window = true;
        assert!(app.select_window_process(150, 15_000));

        app.scroll = ScrollView::new();
        let index = app.selected_index().expect("the process is in the list");
        assert!(!app.in_view(index));

        only_busy(&mut app, 1);
        app.rebuild();
        assert_eq!(
            app.scroll.offset(),
            0,
            "a reading does not drag the list back"
        );
        assert_eq!(
            app.selected,
            Some(RowId::Process(150)),
            "and it is still what is selected"
        );
    }

    #[test]
    fn a_selection_is_a_process_and_survives_the_list_being_reordered() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 2);
        click(&mut app, x, y);
        assert_eq!(
            app.selected,
            Some(RowId::Process(7)),
            "the third row is bash"
        );

        app.sort_by(Column::Name);
        assert_eq!(
            app.selected,
            Some(RowId::Process(7)),
            "and bash is still what is selected"
        );
        assert_eq!(
            app.selected_index(),
            Some(0),
            "even though it is now the first row"
        );
    }

    #[test]
    fn a_process_that_ends_is_no_longer_selected() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        click(&mut app, x, y);
        assert_eq!(app.selected, Some(RowId::Process(11)));
        app.reading.processes.retain(|row| row.process.pid != 11);
        app.rebuild();
        assert_eq!(
            app.selected, None,
            "the button under the list has nothing to point at"
        );
        assert_eq!(
            app.button_state(Control::EndTask),
            ButtonState::Disabled,
            "and it says so"
        );
    }

    #[test]
    fn the_button_ends_nothing_until_the_question_has_been_answered() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        click(&mut app, x, y);
        let page = layout::processes(&app);
        click(
            &mut app,
            f64::from(page.end_task.x + 4),
            f64::from(page.end_task.centre_y()),
        );
        let question = app.question.clone().expect("a question was asked");
        assert_eq!(question.pid, 11);
        assert_eq!(question.start_ticks, 1100);
        assert_eq!(question.name, "firefox");

        assert_eq!(app.control_at(x, y), None);
        let dialog = app
            .laid_out_question()
            .expect("question")
            .placed()
            .unwrap()
            .clone();
        assert_eq!(
            app.control_at(
                f64::from(dialog.buttons[2].x + 2),
                f64::from(dialog.buttons[2].centre_y())
            ),
            None
        );
        assert_eq!(
            app.control_at(
                f64::from(dialog.buttons[1].x + 2),
                f64::from(dialog.buttons[1].centre_y())
            ),
            None
        );

        click(
            &mut app,
            f64::from(dialog.buttons[2].x + 2),
            f64::from(dialog.buttons[2].centre_y()),
        );
        assert!(app.question.is_none(), "and cancelling ends nothing");
    }

    #[test]
    fn the_confirmation_goes_away_when_the_chosen_process_ends_or_its_number_is_reused() {
        for reused in [false, true] {
            let mut app = sample();
            app.selected = Some(RowId::Process(11));
            app.ask_to_end();
            let chosen = app.question.clone().expect("the chosen task");
            app.rebuild();
            assert_eq!(
                app.question.as_ref().map(|question| (
                    question.pid,
                    question.start_ticks,
                    &question.name
                )),
                Some((chosen.pid, chosen.start_ticks, &chosen.name)),
                "the same task still stands"
            );
            if reused {
                let row = app
                    .reading
                    .processes
                    .iter_mut()
                    .find(|row| row.process.pid == 11)
                    .expect("the replaced row");
                row.process.start_ticks += 1;
                row.process.name = "replacement".to_owned();
            } else {
                app.reading.processes.retain(|row| row.process.pid != 11);
            }
            app.rebuild();
            assert!(
                app.question.is_none(),
                "a replacement is never the confirmed task"
            );
            let notice = app
                .status
                .words()
                .cloned()
                .expect("why the question closed");
            assert_eq!(notice.text, "firefox has already ended.");
            app.end_selected(EndAnswer {
                whole: false,
                ending: Ending::Forced,
            });
            assert_eq!(
                app.status.words(),
                Some(&notice),
                "a dismissed confirmation does nothing"
            );
        }
    }

    #[test]
    fn hiding_a_live_task_dismisses_its_question_without_saying_it_ended() {
        let mut app = sample();
        app.selected = Some(RowId::Process(11));
        app.ask_to_end();
        app.filter.field_mut().set("bash");
        app.rebuild();
        assert_eq!(app.view.len(), 1);
        assert_eq!(app.view[0].process.pid, 7);
        assert!(app.question.is_none());
        assert!(app.status.words().is_none());
    }

    fn stall(application: &str, at: u64) -> StallRow {
        crate::stalls::MeasuredApplication {
            application: application.to_owned(),
            last_stall_at_ms: Some(at),
            ..crate::stalls::MeasuredApplication::late_without_reporting()
        }
        .into()
    }

    fn stall_names(app: &App) -> Vec<String> {
        app.stall_findings
            .iter()
            .map(|row| match row.key() {
                RowKey::Measured(name) => name,
                RowKey::Reported(component, _) => component.id().to_owned(),
            })
            .collect()
    }

    #[test]
    fn a_frame_stall_row_is_selected_by_the_pointer_and_walked_by_the_keys() {
        let mut app = sample();
        app.tab = Tab::Stalls;
        app.resized(1000, 400);
        app.stall_findings = (0..40).map(|row| stall(&format!("app-{row}"), 1)).collect();
        assert!(!app.enabled(Control::CopyDiagnosis));
        let row = layout::stalls(&app).table.row(2);
        click(
            &mut app,
            f64::from(row.centre_x()),
            f64::from(row.centre_y()),
        );
        assert_eq!(app.selected_stall_index(), Some(2));
        assert!(app.enabled(Control::CopyDiagnosis));
        app.pointer_left();
        let page = layout::stalls(&app).table.page();
        for (key, index) in [
            (Key::Down, 3),
            (Key::Up, 2),
            (Key::PageDown, 2 + page),
            (Key::PageUp, 2),
            (Key::End, 39),
            (Key::Home, 0),
        ] {
            assert!(app.key(key, TextFieldModifiers::default(), None));
            assert_eq!(app.selected_stall_index(), Some(index), "{key:?}");
            let table = layout::stalls(&app).table;
            assert!(
                app.stall_scroll.shows(index, 1, table.extent()),
                "the selected row is in sight"
            );
        }
    }

    #[test]
    fn frame_stall_rows_hold_still_under_the_pointer_and_keep_their_selection() {
        let mut app = sample();
        app.tab = Tab::Stalls;
        app.stalls_read(vec![stall("alpha", 20), stall("beta", 10)]);
        let row = layout::stalls(&app).table.row(1);
        click(
            &mut app,
            f64::from(row.centre_x()),
            f64::from(row.centre_y()),
        );
        app.stalls_read(vec![
            stall("new", 40),
            stall("beta", 30),
            stall("alpha", 20),
        ]);
        assert_eq!(stall_names(&app), ["alpha", "beta"]);
        assert_eq!(
            app.stall_findings[1].last_stall_at_ms(),
            Some(30),
            "a row's own figures follow at once"
        );
        assert!(app.pointer_left(), "the rows move and are drawn again");
        assert_eq!(stall_names(&app), ["new", "beta", "alpha"]);
        assert_eq!(app.selected_stall_index(), Some(1), "beta, where it is now");
        app.stalls_read(vec![stall("alpha", 50)]);
        assert_eq!(app.selected_stall, None, "what it was about has gone");
    }

    #[test]
    fn jumping_from_a_stall_finds_the_process_that_drew_it_and_no_later_one() {
        let mut app = sample();
        let process = app.reading.processes[0].process.clone();
        let started = process.started_at.unwrap_or(1_700_000_000);
        app.reading.processes[0].process.started_at = Some(started);
        app.filter.field_mut().set("no such process");
        app.rebuild();
        app.tab = Tab::Stalls;
        let pid = u32::try_from(process.pid).unwrap();
        let drawn = |at: i64| StallFinding::missed_by(pid, u64::try_from(at * 1_000).unwrap());
        app.stall_findings = vec![drawn(started - 60).into()];
        assert!(app.key(Key::Home, TextFieldModifiers::default(), None));
        assert!(
            !app.enabled(Control::JumpToProcess),
            "this number was another process's then"
        );
        app.stall_findings = vec![stall("calculator", 1), drawn(started + 60).into()];
        app.key(Key::End, TextFieldModifiers::default(), None);
        assert_eq!(app.selected_stall_index(), Some(1));
        assert!(app.enabled(Control::JumpToProcess));
        app.machine = Some("nas".to_owned());
        assert!(
            !app.enabled(Control::JumpToProcess),
            "the list shows another machine's processes"
        );
        app.machine = None;
        let jump = layout::stalls(&app).jump;
        click(
            &mut app,
            f64::from(jump.centre_x()),
            f64::from(jump.centre_y()),
        );
        assert_eq!(app.tab, Tab::Processes);
        assert!(app.filter.is_empty());
        assert_eq!(app.selected, Some(RowId::Process(process.pid)));
        assert!(app.in_view(app.selected_index().expect("listed")));

        app.tab = Tab::Stalls;
        app.reading.processes.clear();
        app.rebuild();
        assert!(!app.command_table().get(17).expect("the command").enabled);
    }

    #[test]
    fn no_graph_is_explained_behind_an_open_list_or_question() {
        let mut app = sample();
        app.tab = Tab::Performance;
        app.resized(1000, 760);
        app.recorded_history(vec![
            Sample {
                taken: 1,
                cpu: Some(0.5),
                ..Sample::default()
            };
            400
        ]);
        let plot = layout::performance(&app).cpu.plot;
        app.pointer_moved(f64::from(plot.right() - 2), f64::from(plot.centre_y()));
        assert!(app.hovered_history_selection().is_some());
        app.activate(Control::MachineChooser);
        assert!(app.machine_chooser.is_open());
        assert_eq!(app.hovered_history_selection(), None);
        app.machine_chooser.close();
        assert!(app.hovered_history_selection().is_some());
        app.open_add_machine();
        assert_eq!(app.hovered_history_selection(), None);
        app.cancel_add_machine();
        assert!(app.hovered_history_selection().is_some());
    }

    #[test]
    fn the_clear_button_asks_the_measurement_and_empties_the_page_when_it_answers() {
        let mut app = sample();
        app.tab = Tab::Stalls;
        assert_eq!(
            app.button_state(Control::ClearStalls),
            ButtonState::Disabled,
            "a page with no stalls has nothing to clear"
        );
        app.stall_findings = vec![StallFinding::missed_once().into()];
        assert_eq!(app.button_state(Control::ClearStalls), ButtonState::Idle);
        let page = layout::stalls(&app);
        let (x, y) = (
            f64::from(page.clear.x + 4),
            f64::from(page.clear.centre_y()),
        );
        assert_eq!(app.control_at(x, y), Some(Control::ClearStalls));
        click(&mut app, x, y);
        assert!(
            app.take_stall_clear_request(),
            "the press asks the background half"
        );
        assert!(!app.take_stall_clear_request(), "once");
        assert_eq!(
            app.stall_findings.len(),
            1,
            "nothing is discarded before the measurement answers"
        );
        assert_eq!(
            app.button_state(Control::ClearStalls),
            ButtonState::Disabled,
            "and the button waits for the answer"
        );
        click(&mut app, x, y);
        assert!(
            !app.take_stall_clear_request(),
            "a press while it waits asks nothing more"
        );

        app.stall_clear_finished(Ok(Clearing::Cleared));
        assert!(app.stall_findings.is_empty());
        assert_eq!(app.stall_scroll.offset(), 0);
        let notice = app
            .status
            .words()
            .cloned()
            .expect("the page says what happened");
        assert!(!notice.is_trouble(), "{}", notice.text);
        assert_eq!(
            app.button_state(Control::ClearStalls),
            ButtonState::Disabled
        );
    }

    #[test]
    fn a_record_the_measurement_could_not_clear_stays_on_the_page() {
        let mut app = sample();
        app.tab = Tab::Stalls;
        app.stall_findings = vec![StallFinding::missed_once().into()];
        let page = layout::stalls(&app);
        click(
            &mut app,
            f64::from(page.clear.x + 4),
            f64::from(page.clear.centre_y()),
        );
        assert!(app.take_stall_clear_request());
        app.stall_clear_finished(Err("the background measurement is not receiving".to_owned()));
        assert_eq!(app.stall_findings.len(), 1);
        let notice = app.status.words().cloned().expect("a warning");
        assert!(notice.is_trouble());
        assert!(notice.text.contains("not receiving"), "{}", notice.text);
        assert_ne!(
            app.button_state(Control::ClearStalls),
            ButtonState::Disabled,
            "and the button can be tried again"
        );

        app.stall_clear_finished(Ok(Clearing::Unanswered));
        assert_eq!(
            app.stall_findings.len(),
            1,
            "an older receiver clears nothing"
        );
        assert!(app.status.is_trouble(), "{:?}", app.status);
    }

    #[test]
    fn the_question_is_answered_by_the_keyboard_too() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        click(&mut app, x, y);
        app.ask_to_end();
        assert!(app.question.is_some());
        assert!(app.key(Key::Escape, TextFieldModifiers::default(), None));
        assert!(app.question.is_none());
    }

    #[test]
    fn asking_to_end_nothing_says_what_to_do_instead() {
        let mut app = sample();
        app.selected = None;
        app.ask_to_end();
        assert!(app.question.is_none());
        let notice = app.status.words().cloned().expect("something to read");
        assert!(notice.text.contains("Choose a process"), "{notice:?}");
    }

    #[test]
    fn a_message_goes_away_on_its_own_after_it_has_been_read() {
        let mut app = sample();
        let said = Instant::now();
        app.hold_clock(said);
        app.say("something happened");
        // However often the window looks again meanwhile, and F5 looks again
        // at once, the message stands for as long as it takes to read.
        for second in 1..super::NOTICE_LIFE.as_secs() {
            app.hold_clock(said + Duration::from_secs(second));
            app.refresh_now();
            app.refresh_now();
            assert!(!app.status.is_empty(), "and stays up long enough to read");
        }
        app.hold_clock(said + super::NOTICE_LIFE + Duration::from_millis(1));
        app.refresh_now();
        assert!(app.status.is_empty());
    }

    #[test]
    fn the_keyboard_walks_the_list_and_stops_at_both_ends() {
        let mut app = sample();
        let keys = TextFieldModifiers::default();
        assert!(app.key(Key::Down, keys, None));
        assert_eq!(
            app.selected,
            Some(RowId::Process(11)),
            "the first row is taken first"
        );
        assert!(app.key(Key::Down, keys, None));
        assert_eq!(app.selected, Some(RowId::Process(2)));
        assert!(app.key(Key::End, keys, None));
        assert_eq!(app.selected, Some(RowId::Process(7)));
        assert!(!app.key(Key::Down, keys, None), "the last row is the last");
        assert!(app.key(Key::Home, keys, None));
        assert_eq!(app.selected, Some(RowId::Process(11)));
        assert!(!app.key(Key::Up, keys, None));
    }

    #[test]
    fn typing_at_the_list_goes_into_the_filter() {
        let mut app = sample();
        let keys = TextFieldModifiers::default();
        assert!(app.key(Key::Character, keys, Some("f")));
        assert!(app.filter.focused(), "looking for one is what typing means");
        assert_eq!(app.filter.text(), "f");
        assert_eq!(app.view.len(), 1);
        assert_eq!(app.view[0].process.name, "firefox");

        assert!(app.key(Key::Down, keys, None));
        assert_eq!(app.selected, Some(RowId::Process(11)));

        assert!(app.key(Key::Escape, keys, None), "the filter is emptied");
        assert_eq!(app.view.len(), 3);
        assert!(app.filter.focused());
        assert!(app.key(Key::Escape, keys, None));
        assert!(!app.filter.focused(), "and then given back to the list");
    }

    #[test]
    fn a_filter_takes_every_term_and_searches_what_a_person_would_type() {
        let process = |name: &str, command: &str, pid: i32| ProcessReading {
            process: Process {
                pid,
                name: name.to_owned(),
                command: command.to_owned(),
                user: "seeddesk".to_owned(),
                state: State::Sleeping,
                ..Process::default()
            },
            ..ProcessReading::default()
        };
        let matches_filter =
            |reading: &ProcessReading, search: &Query| super::matches_filter(reading, None, search);
        let firefox = process("Web Content", "/usr/lib/firefox/firefox -contentproc", 4242);
        let terms = Query::new;
        assert!(matches_filter(&firefox, &terms("")));
        assert!(matches_filter(&firefox, &terms("FIREFOX")));
        assert!(matches_filter(&firefox, &terms("content")));
        assert!(
            matches_filter(&firefox, &terms("firefox content")),
            "every term has to match something"
        );
        assert!(
            matches_filter(&firefox, &terms("4242")),
            "a PID is typed too"
        );
        assert!(matches_filter(&firefox, &terms("seeddesk")));
        assert!(!matches_filter(&firefox, &terms("firefox thunderbird")));
        assert!(
            matches_filter(&firefox, &terms("contéñt")),
            "a letter's accent is no part of what it searches for"
        );
    }

    #[test]
    fn a_filter_finds_a_state_dedicated_cores_and_an_apps_title() {
        use seeddesk_app_services::regional::{self, Language, Preferences, Region};
        let mut reading = ProcessReading {
            process: Process {
                state: State::Zombie,
                ..Process::default()
            },
            ..ProcessReading::default()
        };
        let matches = |reading: &ProcessReading, typed: &str| {
            matches_filter(reading, Some("Calculator"), &Query::new(typed))
        };
        assert!(matches(&reading, "zombie") && !matches(&reading, "stopped"));
        assert!(matches(&reading, "calculator zombie"));
        assert!(!matches(&reading, "dedicated"));
        reading.dedicated_cores = true;
        reading.process.state = State::Stopped;
        assert!(matches(&reading, "dedicated") && matches(&reading, "stopped"));
        let german = Preferences {
            language: Language::German,
            language_selected: true,
            region: Some(Region::Germany),
            ..Preferences::default()
        };
        regional::with_preferences(&german, || {
            for typed in ["angehalten", "stopped", "dedizierte", "dedicated"] {
                assert!(matches(&reading, typed), "{typed}");
            }
        });
    }

    #[test]
    fn a_filter_that_hides_the_selection_drops_it() {
        let mut app = sample();
        app.selected = Some(RowId::Process(7));
        app.filter.set_focused(true);
        app.filter.insert("firefox");
        app.rebuild();
        assert_eq!(app.selected, None);
    }

    fn disks() -> App {
        let mut app = sample();
        app.tab = Tab::Performance;
        app.reading.machine.disks = [
            ("nvme0n1", "Acme SSD Rapid 9000 2TB", 0.03),
            ("nvme1n1", "Example NVMe SSD 2TB", 0.97),
            ("nvme2n1", "Acme SSD Rapid 9000 2TB", 0.0),
            ("sda", "Acme Disk 4000HD", 0.11),
        ]
        .iter()
        .map(|(name, model, busy)| {
            disk(
                name,
                *model,
                2_000_000_000_000,
                name.starts_with("sd"),
                *busy,
                Some((1024, 2048)),
            )
        })
        .collect();
        app.recorded_history(disk_history(&[
            ("nvme0n1", 0.03),
            ("nvme1n1", 0.97),
            ("nvme2n1", 0.0),
            ("sda", 0.11),
        ]));
        app
    }

    /// The height of the right-hand edge of one graph.
    fn newest_drawn(app: &App, metric: ProcessMetric) -> Option<f64> {
        let (_, value) = *app.graph_points(metric, 300).last()?;
        value.is_finite().then_some(value)
    }

    fn disk_history(busy: &[(&str, f64)]) -> Vec<Sample> {
        (0..60)
            .map(|taken| Sample {
                taken,
                memory: 0.5,
                pressure: Some(0.33),
                disks: busy
                    .iter()
                    .map(|(name, busy)| DiskSample {
                        name: (*name).to_owned(),
                        busy: Some(*busy),
                        read: Some(1024),
                        written: Some(2048),
                    })
                    .collect(),
                ..Sample::default()
            })
            .collect()
    }

    #[test]
    fn most_busy_draws_the_busiest_disk_and_says_which_it_is() {
        let app = disks();
        assert_eq!(app.disk_choice, DiskChoice::MostBusy);
        assert_eq!(app.disk_chooser_text(), "Most busy (Disk 2)");
        assert_eq!(
            app.shown_disk().map(|disk| disk.name.as_str()),
            Some("nvme1n1")
        );
        assert_eq!(app.history_readings(ProcessMetric::Disk), 60);
        assert_eq!(newest_drawn(&app, ProcessMetric::Disk), Some(0.97));
        assert_eq!(app.history_readings(ProcessMetric::DiskWait), 60);
        assert_eq!(app.disk_option_count(), 5);
        assert_eq!(
            (0..5)
                .map(|option| app.disk_option_label(option))
                .collect::<Vec<_>>(),
            [
                "Most busy (Disk 2)",
                "Disk 1 \u{b7} Acme SSD Rapid 9000 2TB",
                "Disk 2 \u{b7} Example NVMe SSD 2TB",
                "Disk 3 \u{b7} Acme SSD Rapid 9000 2TB",
                "Disk 4 \u{b7} Acme Disk 4000HD",
            ]
        );
    }

    #[test]
    fn the_disk_combobox_opens_highlights_and_chooses_by_pointer() {
        let mut app = disks();
        let field = layout::performance(&app).disk_chooser;
        let (x, y) = centre(field);
        assert_eq!(app.control_at(x, y), Some(Control::DiskChooser));
        click(&mut app, x, y);
        assert!(
            app.disk_chooser.is_open(),
            "a click on the field opens its list"
        );
        assert_eq!(
            app.disk_chooser.highlighted(),
            0,
            "the current choice first"
        );

        let list = layout::disk_list(&app);
        let row = list.option(4).map(Rect::from).expect("the hard disk's row");
        let (x, y) = centre(row);
        assert_eq!(app.control_at(x, y), Some(Control::DiskOption(4)));
        app.pointer_moved(x, y);
        assert_eq!(app.disk_chooser.highlighted(), 4, "the pointer highlights");
        app.press();
        app.release();
        assert!(!app.disk_chooser.is_open());
        assert_eq!(app.disk_choice, DiskChoice::Disk("sda".to_owned()));
        assert_eq!(app.disk_chooser_text(), "Disk 4 \u{b7} Acme Disk 4000HD");
        assert_eq!(
            newest_drawn(&app, ProcessMetric::Disk),
            Some(0.11),
            "the graph is the chosen disk's at once"
        );

        let chooser = layout::performance(&app).disk_chooser;
        click_rect(&mut app, chooser);
        assert_eq!(
            app.disk_chooser.highlighted(),
            4,
            "the current choice first"
        );
        let row = layout::disk_list(&app).option(0).map(Rect::from);
        click_rect(&mut app, row.expect("the Most busy row"));
        assert_eq!(app.disk_choice, DiskChoice::MostBusy);
        assert_eq!(newest_drawn(&app, ProcessMetric::Disk), Some(0.97));
    }

    #[test]
    fn a_click_outside_the_open_list_only_closes_it() {
        let mut app = disks();
        let chooser = layout::performance(&app).disk_chooser;
        click_rect(&mut app, chooser);
        assert!(app.disk_chooser.is_open());
        let tab = layout::frame(&app).pages()[0].1;
        click_rect(&mut app, tab);
        assert!(!app.disk_chooser.is_open());
        assert_eq!(app.tab, Tab::Performance);
        assert_eq!(app.disk_choice, DiskChoice::MostBusy);

        let chooser = layout::performance(&app).disk_chooser;
        click_rect(&mut app, chooser);
        click_rect(&mut app, chooser);
        assert!(!app.disk_chooser.is_open());

        click_rect(&mut app, chooser);
        let list = Rect::from(layout::disk_list(&app).frame);
        let covered = layout::performance(&app).gpu.plot.intersect(list);
        if !covered.is_empty() {
            let (x, y) = centre(covered);
            app.pointer_moved(x, y);
            assert_eq!(app.hovered_history_selection(), None);
        }
    }

    #[test]
    fn the_open_disk_list_is_walked_and_chosen_with_the_keyboard() {
        let mut app = disks();
        let none = TextFieldModifiers::default();
        assert!(
            !app.key(Key::Enter, none, None),
            "a closed list takes no keys from the page"
        );
        let (x, y) = centre(layout::performance(&app).disk_chooser);
        click(&mut app, x, y);
        assert!(app.key(Key::Down, none, None));
        assert!(app.key(Key::Down, none, None));
        assert!(app.key(Key::Down, none, None));
        assert_eq!(app.disk_chooser.highlighted(), 3);
        assert!(app.key(Key::Enter, none, None));
        assert!(!app.disk_chooser.is_open());
        assert_eq!(app.disk_choice, DiskChoice::Disk("nvme2n1".to_owned()));

        click(&mut app, x, y);
        assert!(app.key(Key::End, none, None));
        assert!(app.key(Key::Escape, none, None));
        assert!(!app.disk_chooser.is_open());
        assert_eq!(
            app.disk_choice,
            DiskChoice::Disk("nvme2n1".to_owned()),
            "Escape chooses nothing"
        );
        click(&mut app, x, y);
        assert!(app.key(Key::Home, none, None));
        assert!(app.key(Key::Character, none, Some(" ")));
        assert_eq!(app.disk_choice, DiskChoice::MostBusy);
    }

    #[test]
    fn a_chosen_disk_that_goes_away_is_said_to_be_gone_rather_than_replaced() {
        let mut app = disks();
        app.choose_disk_option(4);
        app.reading.machine.disks.pop();
        app.recorded_history(disk_history(&[
            ("nvme0n1", 0.03),
            ("nvme1n1", 0.97),
            ("nvme2n1", 0.0),
        ]));
        assert_eq!(app.disk_choice, DiskChoice::Disk("sda".to_owned()));
        assert!(app.shown_disk().is_none());
        assert_eq!(app.disk_chooser_text(), "sda (not connected)");
        assert_eq!(
            app.history_readings(ProcessMetric::Disk),
            0,
            "an empty graph, not another disk's"
        );
        assert_eq!(app.selected_disk_option(), 0);
    }

    #[test]
    fn most_busy_follows_the_busiest_disk_when_it_changes() {
        let mut app = disks();
        let mut history = disk_history(&[
            ("nvme0n1", 0.03),
            ("nvme1n1", 0.97),
            ("nvme2n1", 0.0),
            ("sda", 0.11),
        ]);
        let later = disk_history(&[
            ("nvme0n1", 0.0),
            ("nvme1n1", 0.0),
            ("nvme2n1", 0.0),
            ("sda", 1.0),
        ]);
        history.extend(later.into_iter().map(|sample| Sample {
            taken: sample.taken + 60,
            ..sample
        }));
        app.recorded_history(history);
        assert_eq!(app.disk_chooser_text(), "Most busy (Disk 4)");
        assert_eq!(newest_drawn(&app, ProcessMetric::Disk), Some(1.0));
    }

    #[test]
    fn the_disk_graphs_explain_the_second_under_the_pointer() {
        let mut app = disks();
        let page = layout::performance(&app);
        let disk = (
            f64::from(page.disk.plot.right() - 1),
            f64::from(page.disk.plot.centre_y()),
        );
        app.pointer_moved(disk.0, disk.1);
        let selection = app.hovered_history_selection().expect("a disk sample");
        assert_eq!(selection.metric, ProcessMetric::Disk);
        let breakdown = app.process_breakdown(selection).expect("its sample");
        assert!(!breakdown.recorded, "no process is recorded with a disk");
        assert_eq!(breakdown.sample.taken, 59);
        let waiting = (
            f64::from(page.waiting.plot.right() - 5),
            f64::from(page.waiting.plot.centre_y()),
        );
        app.pointer_moved(waiting.0, waiting.1);
        let selection = app.hovered_history_selection().expect("a waiting sample");
        assert_eq!(selection.metric, ProcessMetric::DiskWait);
        let column = layout::history_column(&app, selection);
        assert!(column.holds(waiting.0, waiting.1), "{column:?}");
    }

    #[test]
    fn the_disk_graphs_name_the_processes_that_used_and_waited_for_storage() {
        let mut app = disks();
        let mut history = disk_history(&[
            ("nvme0n1", 0.03),
            ("nvme1n1", 0.97),
            ("nvme2n1", 0.0),
            ("sda", 0.11),
        ]);
        let process =
            |pid: i32, name: &str, read: u64, written: u64, waited: f64| HistoricalProcess {
                pid,
                name: name.into(),
                disk_read: Some(read),
                disk_written: Some(written),
                disk_waited: Some(waited),
                ..HistoricalProcess::default()
            };
        for sample in &mut history {
            sample.processes = Some(ProcessHistory {
                total: 3,
                disk_total: Some(2),
                disk_wait_total: Some(2),
                processes: vec![
                    process(7, "compiler", 1 << 20, 40 << 20, 0.1),
                    process(8, "journal", 0, 4 << 20, 0.9),
                    process(9, "idle", 0, 0, 0.0),
                ],
                ..ProcessHistory::default()
            });
        }
        app.recorded_history(history);
        let page = layout::performance(&app);

        app.pointer_moved(
            f64::from(page.disk.plot.right() - 1),
            f64::from(page.disk.plot.centre_y()),
        );
        let selection = app.hovered_history_selection().expect("a disk sample");
        assert_eq!(selection.metric, ProcessMetric::Disk);
        let breakdown = app.process_breakdown(selection).expect("its sample");
        assert!(breakdown.recorded);
        assert_eq!(
            breakdown.rows.iter().map(|row| row.pid).collect::<Vec<_>>(),
            [7, 8],
            "busiest first, and a process that used no storage is not listed"
        );

        app.pointer_moved(
            f64::from(page.waiting.plot.right() - 1),
            f64::from(page.waiting.plot.centre_y()),
        );
        let selection = app.hovered_history_selection().expect("a waiting sample");
        assert_eq!(selection.metric, ProcessMetric::DiskWait);
        let breakdown = app.process_breakdown(selection).expect("its sample");
        assert!(breakdown.recorded);
        assert_eq!(
            breakdown.rows.iter().map(|row| row.pid).collect::<Vec<_>>(),
            [8, 7],
            "the longest waiter first"
        );
    }

    #[test]
    fn the_tabs_are_pressed_and_switched_with_the_keyboard() {
        let mut app = sample();
        let frame = layout::frame(&app);
        let (tab, area) = frame.pages()[1];
        assert_eq!(tab, Tab::Performance);
        click(&mut app, f64::from(area.x + 4), f64::from(area.centre_y()));
        assert_eq!(app.tab, Tab::Performance);
        assert_eq!(
            app.control_at(10.0, f64::from(app.height - 40)),
            None,
            "and the process table is not there to be clicked"
        );

        let control = TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        };
        assert!(app.key(Key::Tab, control, None));
        assert_eq!(app.tab, Tab::Stalls);
        assert!(app.key(Key::Tab, control, None));
        assert_eq!(app.tab, Tab::Processes);
        assert!(app.key(Key::Tab, control, None));
        assert_eq!(app.tab, Tab::Performance);

        let backwards = TextFieldModifiers {
            control: true,
            shift: true,
            ..TextFieldModifiers::default()
        };
        assert!(app.key(Key::Tab, backwards, None));
        assert_eq!(app.tab, Tab::Processes);
    }

    #[test]
    fn moving_across_history_selects_the_exact_sample_under_each_graph_column() {
        let mut app = sample();
        app.tab = Tab::Performance;
        app.recorded_history(vec![
            history_sample(100, None, 0.2, 0, Vec::new()),
            history_sample(101, Some(0.8), 0.3, 0, Vec::new()),
            history_sample(102, Some(0.1), 0.4, 0, Vec::new()),
        ]);
        for (metric, taken) in [
            (ProcessMetric::Cpu, 102),
            (ProcessMetric::Cpu, 101),
            (ProcessMetric::Memory, 100),
        ] {
            let wanted = HistorySelection::at(metric, taken);
            let (x, y) = centre(layout::history_column(&app, wanted));
            assert!(app.pointer_moved(x, y));
            assert_eq!(app.hovered_history_selection(), Some(wanted));
            let breakdown = app.process_breakdown(wanted).expect("its sample");
            assert_eq!(breakdown.sample.taken, taken);
        }
        let cpu = layout::performance(&app).cpu.plot;
        let missing =
            layout::history_column(&app, HistorySelection::at(ProcessMetric::Memory, 100));
        app.pointer_moved(f64::from(missing.x), f64::from(cpu.centre_y()));
        assert_eq!(
            app.hovered_history_selection(),
            None,
            "the second whose load nobody measured is blank in that graph alone"
        );
        app.pointer_moved(f64::from(cpu.right() - 1), f64::from(cpu.centre_y()));
        assert!(app.pointer_left(), "the visible legend has to be erased");
        assert_eq!(app.hovered_history_selection(), None);
    }

    #[test]
    fn graphics_and_network_histories_rank_their_recorded_applications() {
        let mut app = sample();
        app.tab = Tab::Performance;
        app.recorded_history(vec![Sample {
            taken: 200,
            gpu: Some(0.7),
            vram: Some(0.5),
            received: Some(4 << 20),
            sent: Some(1 << 20),
            processes: Some(ProcessHistory {
                total: 2,
                gpu_total: Some(2),
                vram_total: Some(2),
                network_total: Some(2),
                network_unassigned_received: Some(1 << 20),
                network_unassigned_sent: Some(0),
                disk_total: None,
                disk_wait_total: None,
                processes: vec![
                    HistoricalProcess {
                        pid: 20,
                        name: "renderer".into(),
                        gpu: Some(0.65),
                        vram: Some(3 << 30),
                        received: Some(2 << 20),
                        sent: Some(1 << 20),
                        ..HistoricalProcess::default()
                    },
                    HistoricalProcess {
                        pid: 30,
                        name: "browser".into(),
                        gpu: Some(0.2),
                        vram: Some(1 << 30),
                        received: Some(1 << 20),
                        sent: Some(0),
                        ..HistoricalProcess::default()
                    },
                ],
            }),
            ..Sample::default()
        }]);
        let page = layout::performance(&app);
        for (metric, plot) in [
            (ProcessMetric::Gpu, page.gpu.plot),
            (ProcessMetric::Vram, page.vram.plot),
            (ProcessMetric::Network, page.network.plot),
        ] {
            assert!(app.pointer_moved(f64::from(plot.right() - 1), f64::from(plot.centre_y())));
            let selection = HistorySelection::at(metric, 200);
            assert_eq!(app.hovered_history_selection(), Some(selection));
            let breakdown = app.process_breakdown(selection).expect("the exact sample");
            assert!(breakdown.recorded);
            assert_eq!(breakdown.rows[0].pid, 20);
            assert_eq!(breakdown.remaining, 0);
            assert_eq!(
                breakdown.unassigned_network.is_some(),
                metric == ProcessMetric::Network
            );
        }
    }

    #[test]
    fn gpu_history_shows_a_zero_percent_graphics_memory_holder_without_showing_every_idle_process()
    {
        let mut app = sample();
        app.recorded_history(vec![Sample {
            taken: 200,
            gpu: Some(0.25),
            processes: Some(ProcessHistory {
                total: 3,
                gpu_total: Some(2),
                vram_total: Some(1),
                processes: vec![
                    HistoricalProcess {
                        pid: 10,
                        name: "busy-renderer".into(),
                        gpu: Some(0.25),
                        vram: Some(0),
                        ..HistoricalProcess::default()
                    },
                    HistoricalProcess {
                        pid: 20,
                        name: "small-viewport".into(),
                        gpu: Some(0.0),
                        vram: Some(64 << 20),
                        ..HistoricalProcess::default()
                    },
                    HistoricalProcess {
                        pid: 30,
                        name: "ordinary-process".into(),
                        gpu: Some(0.0),
                        vram: Some(0),
                        ..HistoricalProcess::default()
                    },
                ],
                ..ProcessHistory::default()
            }),
            ..Sample::default()
        }]);

        let breakdown = app
            .process_breakdown(HistorySelection::at(ProcessMetric::Gpu, 200))
            .expect("the GPU sample");
        assert_eq!(
            breakdown
                .rows
                .iter()
                .map(|process| process.pid)
                .collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert_eq!(breakdown.remaining, 0);
    }

    #[test]
    fn historical_breakdowns_rank_recorded_processes_and_roll_up_after_ten() {
        let processes = (0_i32..12)
            .map(|index| HistoricalProcess {
                pid: index + 20,
                name: "worker".into(),
                cpu: Some(f64::from(index) / 100.0),
                memory: u64::try_from(12 - index).unwrap_or(0) << 20,
                ..HistoricalProcess::default()
            })
            .collect::<Vec<_>>();
        let mut app = sample();
        app.recorded_history(vec![history_sample(100, Some(0.5), 0.5, 12, processes)]);
        app.sort_by(Column::Memory);
        app.filter.set_focused(true);
        app.filter.insert("nothing matches");
        app.rebuild();
        assert!(app.view.is_empty());

        let cpu = app
            .process_breakdown(HistorySelection::at(ProcessMetric::Cpu, 100))
            .expect("the retained CPU sample");
        assert_eq!(cpu.rows.len(), PROCESS_LEGEND_LIMIT);
        assert_eq!(cpu.remaining, 2);
        assert_eq!(
            cpu.rows.iter().map(|row| row.pid).collect::<Vec<_>>(),
            (22..=31).rev().collect::<Vec<_>>(),
            "CPU is busiest-first regardless of the table's sort and filter"
        );

        let memory = app
            .process_breakdown(HistorySelection::at(ProcessMetric::Memory, 100))
            .expect("the retained memory sample");
        assert_eq!(
            memory.rows.iter().map(|row| row.pid).collect::<Vec<_>>(),
            (20..=29).collect::<Vec<_>>(),
            "resident physical memory is largest-first"
        );
        assert_eq!(memory.remaining, 2);
    }

    #[test]
    fn a_process_that_has_exited_is_still_the_culprit_in_its_old_graph_column() {
        let mut app = sample();
        assert!(app
            .reading
            .processes
            .iter()
            .all(|row| row.process.pid != 4242));
        app.recorded_history(vec![history_sample(
            100,
            Some(0.9),
            0.5,
            1,
            vec![HistoricalProcess {
                pid: 4242,
                name: "finished-render".into(),
                cpu: Some(0.9),
                memory: 800 << 20,
                ..HistoricalProcess::default()
            }],
        )]);

        let culprit = app
            .process_breakdown(HistorySelection::at(ProcessMetric::Cpu, 100))
            .expect("the spike's sample");
        assert_eq!(&*culprit.rows[0].name, "finished-render");
        assert_eq!(culprit.rows[0].pid, 4242);
        assert!(culprit.recorded);
    }

    #[test]
    fn a_list_longer_than_the_window_scrolls_and_never_past_its_ends() {
        use seeddesk_app_widgets::scroll_view::Wheel;

        let mut app = workers(500);
        let visible = app.visible_rows();
        assert!(visible > 0 && visible < 500);

        assert!(app.scroll_wheel(Wheel::notches(1)));
        assert_eq!(app.scroll.offset(), 3);
        assert!(app.scroll_wheel(Wheel::notches(-33)));
        assert_eq!(app.scroll.offset(), 0, "and stops at the top");
        assert!(app.scroll_wheel(Wheel::notches(3333)));
        assert_eq!(
            app.scroll.offset(),
            500 - visible,
            "and at the last full page"
        );
        assert!(!app.scroll_wheel(Wheel::notches(1)));

        app.resized(theme::INITIAL_WIDTH, 2000);
        assert!(app.visible_rows() > visible);
        assert_eq!(app.scroll.offset(), 500 - app.visible_rows());
    }

    #[test]
    fn the_scrollbar_thumb_is_dragged_and_keeps_its_grip_outside_the_window() {
        let mut app = workers(500);
        let page = layout::processes(&app);
        assert!(page.table.bar.is_shown(), "a long list has a scrollbar");
        let thumb = page.table.bar.thumb;
        app.pointer_moved(f64::from(thumb.x + 2), f64::from(thumb.y + 2));
        assert_eq!(app.hovered(), Some(Control::ScrollThumb));
        app.press();
        assert!(app.dragging());
        app.pointer_moved(
            f64::from(thumb.x + 2),
            f64::from(page.table.bar.track.bottom()),
        );
        assert_eq!(
            app.scroll.offset(),
            500 - app.visible_rows(),
            "dragging to the bottom is the bottom"
        );
        app.pointer_left();
        assert!(
            app.dragging(),
            "letting the pointer leave is not letting go"
        );
        app.release();
        assert!(!app.dragging());
    }

    #[test]
    fn pressing_the_empty_scrollbar_track_jumps_the_thumb_to_that_position() {
        let mut app = workers(500);
        let page = layout::processes(&app);
        let track = page.table.bar.track;
        let x = f64::from(track.x + 2);
        let y = track.y + track.height * 3 / 4;
        assert!(!page.table.bar.thumb.holds(x, f64::from(y)));

        app.pointer_moved(x, f64::from(y));
        assert_eq!(app.hovered(), Some(Control::ScrollTrack));
        app.press();
        assert!(app.dragging(), "a track press may continue as a thumb drag");
        assert!(app.scroll.offset() > 0 && app.scroll.offset() < 500 - app.visible_rows());

        let moved = layout::processes(&app).table.bar.thumb;
        assert!(
            moved.centre_y().abs_diff(y) <= 2,
            "the thumb centre {} did not jump to {y}",
            moved.centre_y()
        );
        app.release();
        assert!(!app.dragging());
    }

    #[test]
    fn the_performance_page_scrolls_each_built_in_ssd_into_view() {
        use seeddesk_app_widgets::scroll_view::Wheel;

        let mut app = sample();
        app.tab = Tab::Performance;
        app.reading.machine.solid_state_drives = Some(drives(8));
        let page = layout::performance(&app);
        let visible = page.storage.table.visible;
        assert!(visible > 0 && visible < 8);
        assert!(page.storage.table.bar.is_shown());

        let rows = page.storage.table.body.intersect(page.viewport);
        assert!(!rows.is_empty());
        app.pointer_moved(f64::from(rows.centre_x()), f64::from(rows.centre_y()));
        assert!(app.scroll_wheel(Wheel::notches(1)));
        assert_eq!(app.storage_scroll.offset(), 3);
        assert_eq!(
            app.scroll.offset(),
            0,
            "the process list stays where it was"
        );
        assert!(app.scroll_wheel(Wheel::notches(333)));
        assert_eq!(app.storage_scroll.offset(), 8 - visible);

        app.storage_focused = false;
        assert!(app.key(Key::Tab, TextFieldModifiers::default(), None));
        assert!(app.storage_focused);
        assert!(app.key(Key::Home, TextFieldModifiers::default(), None));
        assert_eq!(app.storage_scroll.offset(), 0);
        assert!(app.key(Key::End, TextFieldModifiers::default(), None));
        assert_eq!(app.storage_scroll.offset(), 8 - visible);

        let page = layout::performance(&app);
        let thumb = page.storage.table.bar.thumb;
        app.pointer_moved(f64::from(thumb.x + 2), f64::from(thumb.y + 2));
        assert_eq!(app.hovered(), Some(Control::StorageScrollbar));
        app.press();
        assert!(app.dragging());
        app.pointer_moved(
            f64::from(thumb.x + 2),
            f64::from(page.storage.table.bar.track.y),
        );
        assert_eq!(
            app.storage_scroll.offset(),
            0,
            "dragging to the top is the top"
        );
        app.release();
        assert!(!app.dragging());
    }

    #[test]
    fn ties_in_the_order_are_broken_by_process_number_whichever_way_it_is_sorted() {
        let idle = |pid: i32| ProcessReading {
            process: Process {
                pid,
                name: "worker".to_owned(),
                ..Process::default()
            },
            load: Some(0.0),
            ..ProcessReading::default()
        };
        for ascending in [false, true] {
            let sort = Sort::new(Column::Cpu, ascending);
            assert_eq!(compare(sort, &idle(4), &idle(9)), Ordering::Less);
            assert_eq!(compare(sort, &idle(9), &idle(4)), Ordering::Greater);
        }
    }

    #[test]
    fn names_are_ordered_the_way_a_reader_reads_them() {
        assert_eq!(ignoring_case("Apple", "apple"), Ordering::Equal);
        assert_eq!(ignoring_case("apple", "Banana"), Ordering::Less);
        assert_eq!(ignoring_case("Zebra", "apple"), Ordering::Greater);
        assert_eq!(ignoring_case("", "a"), Ordering::Less);
    }

    #[test]
    fn every_column_is_either_flexible_or_wide_enough_to_read() {
        for column in Column::ALL {
            assert!(!column.title().is_empty());
            match column.spec().width {
                table::Width::Fixed { width, .. } => {
                    assert!(width >= 60, "{} is {width} wide", column.title());
                }
                table::Width::Fill { .. } | table::Width::Share { .. } => {
                    assert_eq!(column, Column::Name, "only one column takes the rest");
                }
            }
        }

        let text = text();
        let style = layout::process_style();
        let timestamp = text.measure("2025-08-16 10:00", style.text_size)
            + style.padding * 2
            + style.sort_mark_width;
        let launch_width = match Column::Launched.spec().width {
            table::Width::Fixed { width, .. } => width,
            table::Width::Fill { .. } | table::Width::Share { .. } => 0,
        };
        assert!(
            launch_width >= timestamp,
            "a launch time and its sort arrow need {timestamp} pixels, not {launch_width}"
        );
    }

    fn menu_item_centre(app: &App, item: MenuItem) -> (f64, f64) {
        let menu = layout::process_menu(app).expect("an open menu");
        let (_, area) = menu
            .items()
            .into_iter()
            .find(|(each, _)| *each == item)
            .expect("the choice is in the menu");
        centre(area)
    }

    #[test]
    fn a_right_click_on_a_process_selects_it_and_opens_its_menu_where_the_pointer_is() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 1);
        assert!(right_click(&mut app, x, y));
        let menu = app.menu.clone().expect("a menu opened");
        assert_eq!(menu.pid, 2);
        assert_eq!(menu.name, "seeddesk-desktop");
        assert_eq!(menu.start_ticks, 200);
        assert_eq!(
            app.selected,
            Some(RowId::Process(2)),
            "a right click selects what it is on"
        );
        let placed = layout::process_menu(&app).expect("a menu is laid out");
        assert_eq!((placed.frame().x, placed.frame().y), (x as i32, y as i32));
        let gap = placed.separators()[0];
        assert_eq!(
            app.control_at(f64::from(gap.centre_x()), f64::from(gap.y)),
            None,
            "the line between its choices belongs to the menu, not the row under it"
        );
        let (x, y) = menu_item_centre(&app, MenuItem::Priority(Priority::High));
        assert_eq!(
            app.control_at(x, y),
            Some(Control::MenuItem(MenuItem::Priority(Priority::High)))
        );
    }

    #[test]
    fn a_right_click_away_from_the_list_opens_nothing_and_puts_an_open_menu_away() {
        let mut app = sample();
        let (x, y) = centre(layout::processes(&app).summary);
        assert!(!right_click(&mut app, x, y));
        assert!(app.menu.is_none());

        let (row_x, row_y) = row_centre(&app, 0);
        right_click(&mut app, row_x, row_y);
        assert!(app.menu.is_some());
        assert!(right_click(&mut app, x, y));
        assert!(app.menu.is_none());
    }

    #[test]
    fn a_choice_reaches_the_process_the_menu_opened_on_after_the_list_reorders() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        right_click(&mut app, x, y);
        assert_eq!(app.menu.as_ref().map(|menu| menu.pid), Some(11));
        only_busy(&mut app, 7);
        app.rebuild();
        assert_ne!(app.view[0].process.pid, 11);

        let (x, y) = menu_item_centre(&app, MenuItem::Priority(Priority::High));
        click(&mut app, x, y);
        assert!(app.menu.is_none(), "a choice puts the menu away");
        let change = app
            .take_priority_request()
            .expect("a priority was asked for");
        assert_eq!(change.pid, 11);
        assert_eq!(change.start_ticks, 1100);
        assert_eq!(change.name, "firefox");
        assert_eq!(change.scheduling, Scheduling::Priority(Priority::High));
        assert!(!change.gives_back_cores, "it has no cores of its own");
        assert_eq!(
            app.take_priority_request(),
            None,
            "one choice is one request"
        );

        app.priority_changed(&change, Ok(()));
        let firefox = app
            .view
            .iter()
            .find(|row| row.process.pid == 11)
            .expect("firefox is listed");
        assert_eq!(firefox.process.nice, -10, "the row says so at once");
        let notice = app.status.words().cloned().expect("a line about it");
        assert_eq!(notice.text, "firefox now has high priority.");
        assert!(!notice.is_trouble());
    }

    #[test]
    fn a_priority_that_could_not_be_given_says_why_and_changes_nothing() {
        let mut app = sample();
        let change = PriorityChange {
            pid: 11,
            start_ticks: 1100,
            name: "firefox".to_owned(),
            scheduling: Scheduling::Priority(Priority::High),
            gives_back_cores: false,
        };
        app.priority_changed(
            &change,
            Err("It runs as another account, and SeedDesk changes the priority of your own programs only.".to_owned().into()),
        );
        let notice = app.status.words().cloned().expect("a refusal");
        assert!(notice.is_trouble());
        assert_eq!(
            notice.text,
            "firefox could not be given high priority. It runs as another account, and SeedDesk changes the priority of your own programs only."
        );
        assert!(app.view.iter().all(|row| row.process.nice == 0));
    }

    #[test]
    fn a_current_process_failure_is_shown_after_another_process_was_requested() {
        let mut app = app(&[(11, "first", 1.0, 100, 1), (12, "second", 1.0, 100, 1)]);
        let change = |pid, name: &str| PriorityChange {
            pid,
            start_ticks: pid as u64 * 100,
            name: name.into(),
            scheduling: Scheduling::Priority(Priority::High),
            gives_back_cores: false,
        };
        app.priority_request = Some(change(11, "first"));
        let (first, request) = app.take_scheduling_request().unwrap();
        app.priority_request = Some(change(12, "second"));
        let (second, _) = app.take_scheduling_request().unwrap();
        assert!(second > first);
        app.scheduling_finished(first, &request, Err("Permission was refused.".into()));
        let notice = app.status.words().unwrap();
        assert!(notice.is_trouble());
        assert_eq!(
            notice.text,
            "first could not be given high priority. Permission was refused."
        );
        assert_eq!(app.scheduling_active.get(&(12, 1200)), Some(&second));
        assert!(app
            .reading
            .processes
            .iter()
            .all(|row| row.process.nice == 0));
    }

    #[test]
    fn a_press_outside_the_menu_puts_it_away_and_does_nothing_else() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        right_click(&mut app, x, y);
        let sort = app.sort;
        let heading = layout::processes(&app).table.headings[1];
        click(
            &mut app,
            f64::from(heading.centre_x()),
            f64::from(heading.centre_y()),
        );
        assert!(app.menu.is_none());
        assert_eq!(
            app.sort, sort,
            "the heading under the press was not pressed"
        );
        assert_eq!(app.take_priority_request(), None);
    }

    #[test]
    fn a_menu_goes_away_with_the_process_it_opened_on() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        right_click(&mut app, x, y);
        // The number comes back for a new process, which is not the one the
        // menu was about.
        for reading in &mut app.reading.processes {
            if reading.process.pid == 11 {
                reading.process.start_ticks += 1;
            }
        }
        app.rebuild();
        assert!(app.menu.is_none());
    }

    #[test]
    fn the_menu_marks_the_priority_its_process_has_now() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        right_click(&mut app, x, y);
        assert_eq!(app.menu_priority(), Some(Priority::Normal));
        for (nice, marked) in [
            (-10, Some(Priority::High)),
            (5, None),
            (10, Some(Priority::Low)),
            (19, None),
            (0, Some(Priority::Normal)),
        ] {
            for reading in &mut app.reading.processes {
                if reading.process.pid == 11 {
                    reading.process.nice = nice;
                }
            }
            app.rebuild();
            assert_eq!(app.menu_priority(), marked, "niceness {nice}");
        }
    }

    #[test]
    fn the_keyboard_opens_walks_and_chooses_in_the_menu() {
        let mut app = sample();
        let none = TextFieldModifiers::default();
        assert!(app.key(Key::Menu, none, None));
        assert!(app.menu.is_none(), "with nothing selected there is no menu");
        assert!(!app.status.is_empty(), "and the window says what to do");

        app.key(Key::Down, none, None);
        assert!(app.key(Key::Menu, none, None));
        let menu = app.menu.clone().expect("the selected process's menu");
        assert_eq!(menu.pid, 11);
        assert_eq!(menu.highlighted, Some(0));
        let row = layout::processes(&app).table.row(0);
        let frame = layout::process_menu(&app).expect("a menu").frame();
        assert_eq!(frame.y, row.bottom(), "it opens under the row it is about");

        assert!(app.key(Key::Down, none, None));
        assert_eq!(app.menu.as_ref().and_then(|menu| menu.highlighted), Some(1));
        assert!(app.key(Key::End, none, None));
        assert!(app.key(Key::Down, none, None));
        assert_eq!(
            app.menu.as_ref().and_then(|menu| menu.highlighted),
            Some(MenuItem::ALL.len() - 1),
            "the walk stops at the last choice"
        );
        let highlighted_item = |app: &App| {
            app.menu
                .as_ref()
                .and_then(|menu| menu.highlighted)
                .and_then(|index| MenuItem::ALL.get(index))
                .copied()
        };
        for expected in [
            MenuItem::EndTask,
            MenuItem::CopyCommand,
            MenuItem::CopyPid,
            MenuItem::CopyName,
            MenuItem::Resume,
            MenuItem::Pause,
            MenuItem::Priority(Priority::Low),
            MenuItem::Priority(Priority::Normal),
        ] {
            assert!(app.key(Key::Up, none, None));
            assert_eq!(highlighted_item(&app), Some(expected));
        }
        assert!(
            !app.key(Key::Character, none, Some("x")),
            "typing does not reach the filter while the menu stands"
        );
        assert!(app.filter.text().is_empty());
        assert!(app.key(Key::Enter, none, None));
        assert!(app.menu.is_none());
        let change = app.take_priority_request().expect("a choice by keyboard");
        assert_eq!(
            (change.pid, change.scheduling),
            (11, Scheduling::Priority(Priority::Normal))
        );

        app.key(Key::Menu, none, None);
        assert!(app.key(Key::Escape, none, None));
        assert!(app.menu.is_none());
        assert_eq!(app.take_priority_request(), None);
    }

    #[test]
    fn ending_a_task_from_the_menu_asks_about_its_process() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        click(&mut app, x, y);
        let (x, y) = row_centre(&app, 1);
        right_click(&mut app, x, y);
        let (x, y) = menu_item_centre(&app, MenuItem::EndTask);
        click(&mut app, x, y);
        assert!(app.menu.is_none());
        let question = app.question.clone().expect("the question is asked");
        assert_eq!(
            (question.pid, question.start_ticks, question.name.as_str()),
            (2, 200, "seeddesk-desktop")
        );
        assert_eq!(app.take_priority_request(), None);
    }

    fn menu_with_cores(held: u8, most: u8) -> App {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        right_click(&mut app, x, y);
        assert_eq!(
            app.take_cores_question(),
            Some((11, 1100)),
            "the menu asks about its process's cores as it opens"
        );
        assert_eq!(app.take_cores_question(), None, "once");
        app.cores_answered(11, 1100, Ok(Cores { held, most }));
        app
    }

    fn cores_list(app: &App) -> layout::CoresList {
        layout::process_menu(app)
            .and_then(|menu| menu.cores)
            .expect("the list of cores stands open")
    }

    #[test]
    fn a_tall_dedicated_cores_menu_scrolls_and_reveals_keyboard_choices() {
        let mut app = menu_with_cores(0, 40);
        app.resized(700, 380);
        app.choose(MenuItem::DedicatedCores);
        let before = cores_list(&app);
        assert!(before.placed.panel.bottom() <= app.height);
        assert!(!before.placed.bar.thumb.is_empty());
        assert!(before.items().len() < 40);
        app.menu_key(Key::End);
        let last = cores_list(&app);
        let (_, row) = last
            .items()
            .into_iter()
            .find(|(item, _)| *item == MenuItem::Cores(40))
            .expect("last choice is visible");
        assert!(row.bottom() <= app.height);
        assert_eq!(
            last.placed
                .action_at(&last.rows, f64::from(row.x + 2), f64::from(row.y + 2)),
            Some(MenuItem::Cores(40))
        );
        app.menu_key(Key::Home);
        assert!(cores_list(&app)
            .items()
            .iter()
            .any(|(item, _)| *item == MenuItem::Cores(1)));
        let list = cores_list(&app);
        app.pointer = Some((list.placed.panel.x + 4, list.placed.panel.y + 4));
        let table = app.scroll;
        assert!(app.scroll_wheel(seeddesk_app_widgets::scroll_view::Wheel::notches(2)));
        assert_eq!(app.scroll, table);
        assert!(!cores_list(&app)
            .items()
            .iter()
            .any(|(item, _)| *item == MenuItem::Cores(1)));
        app.menu_key(Key::End);
        app.resized(700, 320);
        assert!(cores_list(&app)
            .items()
            .iter()
            .any(|(item, _)| *item == MenuItem::Cores(40)));
    }

    #[test]
    fn dedicated_cores_opens_a_list_of_as_many_as_seeddesk_can_spare() {
        let mut app = menu_with_cores(0, 8);
        // Pause's caveat is part of the measured menu width. Leave room for
        // both panels so this case exercises the right-hand placement.
        app.resized(1200, app.height);
        assert!(layout::process_menu(&app).expect("a menu").cores.is_none());
        let (x, y) = menu_item_centre(&app, MenuItem::DedicatedCores);
        assert!(app.pointer_moved(x, y), "pointing at it opens the list");
        let list = cores_list(&app);
        let offered = list
            .items()
            .iter()
            .map(|(item, _)| *item)
            .collect::<Vec<_>>();
        assert_eq!(offered, (1..=8).map(MenuItem::Cores).collect::<Vec<_>>());
        assert_eq!(MenuItem::Cores(1).label(), "1 core");
        assert_eq!(MenuItem::Cores(8).label(), "8 cores");
        let menu = layout::process_menu(&app).expect("a menu");
        assert!(menu.frame().right() + list.placed.panel.width <= app.width);
        assert_eq!(list.placed.panel.x, menu.frame().right(), "beside the menu");
        assert!(list.placed.panel.bottom() <= app.height);
        let (_, row) = menu
            .items()
            .into_iter()
            .find(|(item, _)| *item == MenuItem::DedicatedCores)
            .expect("its row");
        assert_eq!(
            list.items()[0].1.y,
            row.y,
            "level with the row that opened it"
        );

        let (_, four) = list.items()[3];
        app.pointer_moved(f64::from(four.centre_x()), f64::from(four.centre_y()));
        let open = app.menu.clone().expect("the menu stands");
        assert_eq!(open.cores_highlighted, Some(3));
        assert_eq!(open.highlighted, Some(0), "Dedicated cores stays lit");
        click(
            &mut app,
            f64::from(four.centre_x()),
            f64::from(four.centre_y()),
        );
        assert!(app.menu.is_none(), "a choice puts the menu away");
        let change = app.take_priority_request().expect("cores were asked for");
        assert_eq!((change.pid, change.start_ticks), (11, 1100));
        assert_eq!(change.scheduling, Scheduling::DedicatedCores(4));
        assert!(!change.gives_back_cores);

        app.priority_changed(&change, Ok(()));
        assert_eq!(
            app.status.words().cloned().expect("a line about it").text,
            "firefox now has 4 dedicated cores."
        );
        let firefox = app
            .view
            .iter()
            .find(|row| row.process.pid == 11)
            .expect("listed");
        assert_eq!(firefox.process.nice, -10, "with high priority on them");
    }

    #[test]
    fn another_choice_of_the_menu_closes_the_list_and_a_click_keeps_it() {
        let mut app = menu_with_cores(0, 3);
        let (x, y) = menu_item_centre(&app, MenuItem::DedicatedCores);
        click(&mut app, x, y);
        assert!(
            app.menu.is_some(),
            "a click on it opens the list and keeps the menu"
        );
        assert_eq!(cores_list(&app).items().len(), 3);
        assert_eq!(app.take_priority_request(), None);
        let (x, y) = menu_item_centre(&app, MenuItem::Priority(Priority::High));
        app.pointer_moved(x, y);
        assert!(layout::process_menu(&app).expect("a menu").cores.is_none());
    }

    #[test]
    fn the_list_opens_leftwards_where_the_window_ends() {
        let mut app = menu_with_cores(0, 2);
        // The main menu now includes the Pause caveat. It and the submenu
        // must both fit before exact left-hand adjacency is possible.
        app.resized(1000, 380);
        let row = layout::processes(&app).table.row(0);
        app.pointer_moved(f64::from(row.right() - 2), f64::from(row.centre_y()));
        app.secondary_press();
        app.cores_answered(11, 1100, Ok(Cores { held: 0, most: 2 }));
        let (x, y) = menu_item_centre(&app, MenuItem::DedicatedCores);
        app.pointer_moved(x, y);
        let menu = layout::process_menu(&app).expect("a menu");
        let list = menu.cores.as_ref().expect("the list");
        assert!(menu.frame().right() + list.placed.panel.width > app.width);
        assert!(menu.frame().x >= list.placed.panel.width);
        assert_eq!(list.placed.panel.right(), menu.frame().x);
        assert!(list.placed.panel.x >= 0);
        assert!(list.placed.panel.bottom() <= app.height);
    }

    #[test]
    fn the_keyboard_opens_walks_and_chooses_in_the_list_of_cores() {
        let mut app = menu_with_cores(2, 6);
        let none = TextFieldModifiers::default();
        app.menu.as_mut().expect("a menu").highlighted = Some(0);
        assert!(app.key(Key::Right, none, None));
        let menu = app.menu.clone().expect("the menu stands");
        assert!(menu.cores_open);
        assert_eq!(
            menu.cores_highlighted,
            Some(2),
            "the keys start on what the process has, after giving back and one core"
        );
        assert!(app.key(Key::End, none, None));
        assert!(app.key(Key::Down, none, None));
        assert_eq!(
            app.menu.as_ref().and_then(|menu| menu.cores_highlighted),
            Some(6)
        );
        assert!(app.key(Key::Left, none, None), "Left closes the list");
        let menu = app.menu.clone().expect("and keeps the menu");
        assert!(!menu.cores_open);
        assert_eq!(menu.highlighted, Some(0));
        assert!(app.key(Key::Enter, none, None), "Enter opens it again");
        assert!(app.key(Key::Down, none, None));
        assert!(app.key(Key::Enter, none, None));
        let change = app.take_priority_request().expect("a choice by keyboard");
        assert_eq!(change.scheduling, Scheduling::DedicatedCores(3));
    }

    #[test]
    fn dedicated_cores_are_given_back_by_the_first_choice_of_their_list() {
        let mut app = menu_with_cores(0, 3);
        let (x, y) = menu_item_centre(&app, MenuItem::DedicatedCores);
        app.pointer_moved(x, y);
        assert_eq!(cores_list(&app).items()[0].0, MenuItem::Cores(1));

        let mut app = menu_with_cores(2, 3);
        app.resized(1200, app.height);
        let (x, y) = menu_item_centre(&app, MenuItem::DedicatedCores);
        app.pointer_moved(x, y);
        let (item, area) = cores_list(&app).items()[0];
        assert_eq!(item, MenuItem::GiveBackCores);
        assert_eq!(item.label(), "Give back dedicated cores");
        assert!(!app.menu_marks(item));
        click_rect(&mut app, area);
        assert!(app.menu.is_none());
        let change = app.take_priority_request().expect("the cores go back");
        assert_eq!((change.pid, change.start_ticks), (11, 1100));
        assert_eq!(change.scheduling, Scheduling::Priority(Priority::Normal));
        assert!(change.gives_back_cores);
    }

    #[test]
    fn low_priority_is_asked_for_and_shown_like_the_others() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        right_click(&mut app, x, y);
        let (x, y) = menu_item_centre(&app, MenuItem::Priority(Priority::Low));
        click(&mut app, x, y);
        let change = app.take_priority_request().expect("a priority");
        assert_eq!(change.scheduling, Scheduling::Priority(Priority::Low));
        app.priority_changed(&change, Ok(()));
        assert_eq!(app.status.text(), "firefox now has low priority.");
        assert_eq!(app.view[0].process.nice, 10);
    }

    #[test]
    fn what_a_process_has_is_marked_and_a_priority_gives_its_cores_back() {
        let mut app = menu_with_cores(4, 8);
        assert!(app.menu_marks(MenuItem::DedicatedCores));
        assert!(app.menu_marks(MenuItem::Cores(4)));
        assert!(!app.menu_marks(MenuItem::Cores(3)));
        assert!(
            !app.menu_marks(MenuItem::Priority(Priority::Normal)),
            "dedicated cores stand above a priority"
        );
        let (x, y) = menu_item_centre(&app, MenuItem::Priority(Priority::High));
        click(&mut app, x, y);
        let change = app.take_priority_request().expect("a priority");
        assert_eq!(change.scheduling, Scheduling::Priority(Priority::High));
        assert!(change.gives_back_cores, "its cores are given back first");

        let app = menu_with_cores(0, 8);
        assert!(app.menu_marks(MenuItem::Priority(Priority::Normal)));
        assert!(!app.menu_marks(MenuItem::DedicatedCores));
    }

    #[test]
    fn a_list_with_nothing_to_offer_says_why() {
        let mut app = menu_with_cores(0, 0);
        let (x, y) = menu_item_centre(&app, MenuItem::DedicatedCores);
        app.pointer_moved(x, y);
        let list = cores_list(&app);
        assert!(list.items().is_empty());
        assert!(list.note().is_some());
        assert_eq!(
            app.menu.as_ref().and_then(|menu| menu.cores_note()),
            Some("No cores are free.".into())
        );

        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        right_click(&mut app, x, y);
        assert_eq!(
            app.menu.as_ref().map(|menu| menu.cores.clone()),
            Some(CoresOffer::Asking)
        );
        app.cores_answered(2, 200, Ok(Cores { held: 0, most: 8 }));
        assert_eq!(
            app.menu.as_ref().map(|menu| menu.cores.clone()),
            Some(CoresOffer::Asking)
        );
        app.cores_answered(
            11,
            1100,
            Err("Restart SeedDesk to give a program cores of its own."
                .to_owned()
                .into()),
        );
        assert_eq!(
            app.menu.as_ref().and_then(|menu| menu.cores_note()),
            Some("Restart SeedDesk to give a program cores of its own.".into())
        );
    }

    #[test]
    fn cores_that_could_not_be_given_say_why() {
        let mut app = sample();
        let change = PriorityChange {
            pid: 11,
            start_ticks: 1100,
            name: "firefox".to_owned(),
            scheduling: Scheduling::DedicatedCores(1),
            gives_back_cores: false,
        };
        app.priority_changed(
            &change,
            Err("Fewer cores than that are free.".to_owned().into()),
        );
        let notice = app.status.words().cloned().expect("a refusal");
        assert!(notice.is_trouble());
        assert_eq!(
            notice.text,
            "firefox could not be given a dedicated core. Fewer cores than that are free."
        );
    }

    #[test]
    fn a_question_takes_no_right_click() {
        let mut app = sample();
        let (x, y) = row_centre(&app, 0);
        click(&mut app, x, y);
        app.ask_to_end();
        assert!(!right_click(&mut app, x, y));
        assert!(app.menu.is_none());
    }

    fn family() -> App {
        let mut app = app(&[
            (10, "launcher", 0.0, 10 << 20, 1),
            (20, "browser", 0.10, 100 << 20, 10),
            (21, "browser", 0.30, 200 << 20, 5),
            (22, "browser", 0.05, 50 << 20, 3),
            (30, "bash", 0.01, 4 << 20, 1),
        ]);
        for reading in &mut app.reading.processes {
            let (parent, group) = match reading.process.pid {
                10 => (1, 1),
                20 | 30 => (10, reading.process.pid as u64),
                _ => (20, 20),
            };
            reading.process.parent = parent;
            reading.network_cgroup = Some(group);
        }
        app.rebuild();
        app
    }

    fn pids(app: &App) -> Vec<i32> {
        app.view.iter().map(|row| row.process.pid).collect()
    }

    #[test]
    fn the_arrangement_answers_and_a_branch_arrow_rearrange_the_list() {
        let mut app = family();
        assert_eq!(pids(&app), [21, 20, 22, 30, 10], "the list starts flat");
        let (x, y) = centre(layout::processes(&app).arrangements[Arrangement::Tree.index()]);
        click(&mut app, x, y);
        assert_eq!(app.arrangement, Arrangement::Tree);
        // The launcher starts other applications, so it stands open; the
        // browser stands closed for all three of its processes.
        assert_eq!(pids(&app), [10, 20, 30]);
        assert_eq!(app.shapes[1].branch, Branch::Closed { hidden: 2 });
        assert_eq!(app.shapes[1].depth, 1);
        assert_eq!(app.view[1].process.memory, 350 << 20);
        assert!((app.view[1].load.unwrap() - 0.45).abs() < 1e-9);

        let table = layout::processes(&app).table;
        let (x, y) = centre(layout::disclosure(&app, &table, 1).expect("the browser's arrow"));
        assert_eq!(
            app.control_at(x, y),
            Some(Control::Disclosure(RowId::Process(20)))
        );
        click(&mut app, x, y);
        assert_eq!(pids(&app), [10, 20, 21, 22, 30]);
        assert_eq!(
            app.view[1].process.memory,
            100 << 20,
            "an open row shows its own"
        );
        assert_eq!(
            app.selected,
            Some(RowId::Process(20)),
            "the branch looked into is the one chosen"
        );

        let plain = TextFieldModifiers::default();
        app.selected = Some(RowId::Process(22));
        assert!(app.key(Key::Left, plain, None));
        assert_eq!(app.selected, Some(RowId::Process(20)));
        assert!(app.key(Key::Left, plain, None));
        assert_eq!(pids(&app), [10, 20, 30]);
        assert!(app.key(Key::Right, plain, None));
        assert_eq!(pids(&app), [10, 20, 21, 22, 30]);

        let (x, y) = centre(layout::processes(&app).arrangements[Arrangement::Apps.index()]);
        click(&mut app, x, y);
        assert_eq!(
            pids(&app),
            [20, 21, 20, 22, 30, 10],
            "the app the selection stands in opens"
        );
        assert_eq!(app.selected, Some(RowId::Process(20)));
        assert!(app.key(Key::Left, plain, None), "to the app's own row");
        assert_eq!(app.selected, Some(RowId::App(20)));
        assert!(app.key(Key::Left, plain, None), "which closes");
        assert_eq!(pids(&app), [20, 30, 10], "one row per application");
        assert_eq!(app.shapes[0].branch, Branch::Closed { hidden: 3 });
        assert!(app.run_table_command(7), "the palette shows the list again");
        assert_eq!(app.arrangement, Arrangement::List);
        assert!(app.shapes.iter().all(|shape| *shape == Shape::FLAT));
    }

    #[test]
    fn closing_the_branch_the_selection_stands_in_selects_its_head() {
        let mut app = family();
        app.arrange(Arrangement::Tree);
        let table = layout::processes(&app).table;
        let (x, y) = centre(layout::disclosure(&app, &table, 1).expect("the browser's arrow"));
        click(&mut app, x, y);
        app.selected = Some(RowId::Process(21));
        click(&mut app, x, y);
        assert_eq!(pids(&app), [10, 20, 30]);
        assert_eq!(app.selected, Some(RowId::Process(20)));
    }

    #[test]
    fn a_selection_or_a_picked_window_inside_a_closed_branch_is_brought_out() {
        let mut app = family();
        app.selected = Some(RowId::Process(22));
        app.arrange(Arrangement::Tree);
        assert_eq!(app.selected, Some(RowId::Process(22)));
        assert!(pids(&app).contains(&22), "the branches above it open");

        let mut app = family();
        app.arrange(Arrangement::Tree);
        assert!(!pids(&app).contains(&21));
        assert!(app.select_window_process(21, 2100));
        assert_eq!(app.selected, Some(RowId::Process(21)));
        assert!(pids(&app).contains(&21));
    }

    #[test]
    fn ending_a_branch_asks_once_and_hands_all_of_it_to_the_scheduling_lane() {
        let mut app = family();
        app.arrange(Arrangement::Tree);
        let (x, y) = row_centre(&app, 2);
        right_click(&mut app, x, y);
        assert!(
            !app.enabled(Control::MenuItem(MenuItem::EndBranch)),
            "a shell that started nothing has no branch to end"
        );
        app.menu = None;
        let (x, y) = row_centre(&app, 1);
        right_click(&mut app, x, y);
        assert!(app.enabled(Control::MenuItem(MenuItem::EndBranch)));
        let (x, y) = menu_item_centre(&app, MenuItem::EndBranch);
        click(&mut app, x, y);
        let question = app.question.clone().expect("the question is asked");
        assert_eq!(question.branch, [(20, 2000), (21, 2100), (22, 2200)]);
        assert_eq!(question.view.title(), "End browser and 2 others?");
        assert!(
            app.run_table_command(50),
            "the first answer asks them to close"
        );
        assert!(app.question.is_none());
        let (operation, change) = app.take_branch_end_request().expect("the lane's job");
        assert_eq!(change.members, question.branch);
        assert_eq!(change.ending, Ending::Asked);
        assert_eq!(app.take_branch_end_request(), None, "one answer is one job");

        app.branch_end_finished(
            operation,
            change.clone(),
            Ok(ending::BranchEnded {
                signalled: 3,
                ..ending::BranchEnded::default()
            }),
        );
        let notice = app.status.words().cloned().expect("a line about it");
        assert!(!notice.is_trouble());
        assert_eq!(notice.text, "browser and 2 others were asked to close.");

        app.status.clear();
        app.branch_end_finished(operation, change, Ok(ending::BranchEnded::default()));
        assert!(app.status.words().is_none());
    }

    #[test]
    fn a_branch_that_was_only_partly_ended_or_refused_says_so() {
        let mut app = family();
        app.arrange(Arrangement::Tree);
        let change = BranchEnd {
            pid: 20,
            start_ticks: 2000,
            name: "browser".into(),
            members: vec![(20, 2000), (21, 2100), (22, 2200)],
            ending: Ending::Forced,
        };
        app.branch_end_active = Some(1);
        app.branch_end_finished(
            1,
            change.clone(),
            Ok(ending::BranchEnded {
                signalled: 1,
                gone: 1,
                failed: 1,
                first_failure: Some(crate::locale::error(
                    "You do not have permission to end this task.",
                    &[],
                )),
            }),
        );
        let notice = app.status.words().cloned().expect("a line about it");
        assert!(notice.is_trouble());
        assert_eq!(
            notice.text,
            "Only 2 of 3 processes could be ended. You do not have permission to end this task."
        );
        app.branch_end_active = Some(2);
        app.branch_end_finished(
            2,
            change,
            Err(crate::locale::error(
                "Something in it keeps Task Manager or the desktop running, so nothing was ended.",
                &[],
            )),
        );
        assert_eq!(
            app.status.words().cloned().expect("a refusal").text,
            "browser and everything under it were not ended. Something in it keeps Task Manager or the desktop running, so nothing was ended."
        );
    }

    fn in_apps(open: bool) -> App {
        let mut app = family();
        app.arrange(Arrangement::Apps);
        if open {
            let table = layout::processes(&app).table;
            let arrow = layout::disclosure(&app, &table, 0).expect("the browser's arrow");
            click_rect(&mut app, arrow);
        }
        app
    }

    #[test]
    fn opening_a_busy_branch_keeps_its_row_under_the_pointer_and_chooses_it() {
        for arrangement in [Arrangement::Tree, Arrangement::Apps] {
            // The head of the busy branch is idle itself, below every one of a
            // list far longer than the window.
            let mut processes: Vec<_> = (100..200)
                .map(|pid| (pid, "busy", 0.02, 1_u64 << 20, 1))
                .collect();
            processes.extend([
                (20, "browser", 0.001, 1 << 20, 1),
                (21, "browser", 0.45, 1 << 20, 1),
            ]);
            let mut app = app(&processes);
            for reading in &mut app.reading.processes {
                let pid = reading.process.pid;
                reading.process.parent = if pid == 21 { 20 } else { 0 };
                reading.network_cgroup = Some(if pid == 21 { 20 } else { pid as u64 });
            }
            app.arrange(arrangement);
            assert_eq!(app.view[0].process.pid, 20, "{arrangement:?}");
            let row = app.row_id(0).unwrap();
            let table = layout::processes(&app).table;
            let arrow = layout::disclosure(&app, &table, 0).expect("an arrow");
            click_rect(&mut app, arrow);
            assert_eq!(app.row_id(0), Some(row), "{arrangement:?}");
            assert_eq!(app.shapes[0].branch, Branch::Open);
            assert_eq!(app.selected, Some(row));
            assert_eq!(app.scroll.offset(), 0);
            assert_eq!(app.hovered(), Some(Control::Disclosure(row)));
            click_rect(&mut app, arrow);
            assert!(matches!(app.shapes[0].branch, Branch::Closed { .. }));
            assert_eq!(app.row_id(0), Some(row));
        }
    }

    #[test]
    fn an_app_and_the_process_heading_it_are_two_rows() {
        let mut app = in_apps(true);
        assert_eq!(pids(&app), [20, 21, 20, 22, 30, 10]);
        assert_eq!(app.row_id(0), Some(RowId::App(20)));
        assert_eq!(app.row_id(2), Some(RowId::Process(20)));
        assert_eq!(app.view[0].process.memory, 350 << 20, "its totals, open");
        assert_eq!(app.view[2].process.memory, 100 << 20);

        // Each is pressed, walked to, and lit by itself.
        for (index, row) in [(0, RowId::App(20)), (2, RowId::Process(20))] {
            let (x, y) = row_centre(&app, index);
            click(&mut app, x, y);
            assert_eq!(app.selected, Some(row));
            assert_eq!(app.selected_index(), Some(index));
        }
        let plain = TextFieldModifiers::default();
        app.key(Key::Up, plain, None);
        app.key(Key::Up, plain, None);
        assert_eq!(app.selected, Some(RowId::App(20)));
        app.key(Key::Right, plain, None);
        assert_eq!(app.selected, Some(RowId::Process(21)));

        // The menu of the app's row has what is done to an app, and the menu
        // of the process has what is done to a process.
        let (x, y) = row_centre(&app, 0);
        right_click(&mut app, x, y);
        let menu = app.menu.clone().unwrap();
        assert_eq!(menu.row, RowId::App(20));
        assert_eq!(
            menu.items(),
            [
                MenuItem::DedicatedCores,
                MenuItem::CopyName,
                MenuItem::CopyCommand,
                MenuItem::EndTask
            ]
        );
        assert_eq!(app.take_cores_question(), Some((20, 2000)));
        assert!(!app.enabled(Control::MenuItem(MenuItem::Pause)));
        assert!(app.capture_suspension_target().is_none());
        let (x, y) = row_centre(&app, 2);
        app.menu = None;
        right_click(&mut app, x, y);
        assert_eq!(app.menu.as_ref().unwrap().row, RowId::Process(20));
        assert_eq!(app.menu.as_ref().unwrap().items(), MenuItem::ALL);
        app.menu = None;

        // An app whose processes the one heading it did not start gets no cores
        // through it.
        for reading in &mut app.reading.processes {
            if reading.process.pid == 22 {
                reading.process.parent = 1;
            }
        }
        app.rebuild();
        app.open_menu(RowId::App(20), (10, 10));
        assert!(!app
            .menu
            .as_ref()
            .unwrap()
            .items()
            .contains(&MenuItem::DedicatedCores));
        assert_eq!(app.take_cores_question(), None);
    }

    #[test]
    fn a_selected_app_outlives_its_other_processes_and_a_hidden_process_never_becomes_its_app() {
        let mut app = in_apps(false);
        app.selected = Some(RowId::App(20));
        let all = app.reading.processes.clone();
        app.reading.processes.retain(|row| row.process.pid != 21);
        app.reading.processes.retain(|row| row.process.pid != 22);
        app.rebuild();
        assert_eq!(app.selected, Some(RowId::Process(20)), "one is left");
        app.reading.processes = all;
        app.rebuild();
        assert_eq!(app.selected, Some(RowId::App(20)), "and it grew again");

        let mut app = in_apps(true);
        for reading in &mut app.reading.processes {
            if reading.process.pid == 22 {
                reading.process.name = "renderer".into();
            }
        }
        app.selected = Some(RowId::Process(20));
        app.filter.insert("renderer");
        app.rebuild();
        assert_eq!(pids(&app), [20, 22]);
        assert_eq!(
            app.selected, None,
            "End task must not come to mean the whole app"
        );
        assert_eq!(app.matches(), 1, "the app's own row is no match");
    }

    #[test]
    fn titles_arrive_without_input_and_an_apps_question_and_notice_use_them() {
        let mut app = in_apps(false);
        for reading in &mut app.reading.processes {
            if reading.process.pid == 21 {
                reading.process.name = "app-browser".into();
            }
        }
        app.rebuild();
        assert_eq!(app.view[0].process.name, "browser", "the head's until then");
        app.titles_learned(crate::titles::titles(&[("browser", "Brave Browser")]));
        assert_eq!(app.view[0].process.name, "Brave Browser");
        app.selected = Some(RowId::App(20));
        app.ask_to_end();
        assert_eq!(
            app.question.as_ref().unwrap().view.title(),
            "End Brave Browser?"
        );
        // Grouped by name the catalog's word is found by typing it.
        app.question = None;
        app.filter.insert("brave");
        app.rebuild();
        assert_eq!(app.matches(), 3);
    }

    #[test]
    fn ending_what_a_row_stands_for_asks_whether_all_of_it_or_one_process_is_meant() {
        for arrangement in [Arrangement::Tree, Arrangement::Apps] {
            let mut app = family();
            app.arrange(arrangement);
            let index = pids(&app).iter().position(|pid| *pid == 20).unwrap();
            app.selected = app.row_id(index);
            assert!(app.key(Key::Delete, TextFieldModifiers::default(), None));
            let question = app.question.clone().expect("a question");
            assert_eq!(question.asks, Asks::Either { processes: 3 });
            assert_eq!(question.view.title(), "End browser?");
            assert_eq!(
                question.view.message(),
                "This row stands for 3 processes. You can end all of them, or only process 20, browser.\nAnything they have not saved will be lost."
            );
            let labels: Vec<_> = question
                .view
                .choices()
                .iter()
                .map(|choice| choice.label.as_str())
                .collect();
            assert_eq!(
                labels,
                [
                    "End all",
                    "Force end all",
                    "End only 20",
                    "Force end only 20",
                    "Cancel"
                ]
            );
            let window = Rect::new(0, 0, 560, 380);
            let mut small = question.view.clone();
            let placed = small.lay_out(window, &app.text);
            for button in &placed.buttons {
                crate::test_support::assert_inside(*button, placed.panel, "an answer");
            }

            for (command, ending) in [(50, Ending::Asked), (51, Ending::Forced)] {
                app.question = Some(question.clone());
                assert!(app.run_table_command(command));
                let (operation, change) = app.take_branch_end_request().expect("all of it");
                assert_eq!(change.ending, ending);
                assert_eq!(change.members, [(20, 2000), (21, 2100), (22, 2200)]);
                assert!(app.take_end_request().is_none());
                app.branch_end_finished(operation, change, Ok(ending::BranchEnded::default()));
            }
            for (command, ending) in [(52, Ending::Asked), (53, Ending::Forced)] {
                app.question = Some(question.clone());
                assert!(app.run_table_command(command));
                let (_, change) = app.take_end_request().expect("one process");
                assert_eq!((change.pid, change.start_ticks), (20, 2000));
                assert_eq!(change.ending, ending);
                assert!(app.take_branch_end_request().is_none());
            }
            app.question = Some(question.clone());
            assert!(app.run_table_command(54));
            assert!(app.question.is_none() && app.take_end_request().is_none());
        }

        // An open branch's row in the tree is the one process it names.
        let mut app = family();
        app.arrange(Arrangement::Tree);
        let table = layout::processes(&app).table;
        let arrow = layout::disclosure(&app, &table, 1).unwrap();
        click_rect(&mut app, arrow);
        app.ask_to_end();
        assert!(matches!(
            app.question.as_ref().unwrap().asks,
            Asks::One {
                danger: None,
                row: 1
            }
        ));
    }

    #[test]
    fn a_question_about_an_app_stands_while_any_of_it_runs() {
        let mut app = in_apps(false);
        app.selected = Some(RowId::App(20));
        app.ask_to_end();
        app.reading.processes.retain(|row| row.process.pid != 20);
        app.rebuild();
        assert!(app.question.is_some(), "two of the three still run");
        app.reading
            .processes
            .retain(|row| !matches!(row.process.pid, 21 | 22));
        app.rebuild();
        assert!(app.question.is_none());
        assert_eq!(app.status.text(), "browser has already ended.");
    }

    #[test]
    fn ending_what_the_desktop_or_this_window_runs_on_warns_and_starts_on_cancel() {
        let mut app = app(&[
            (10, "seeddesk-session", 0.0, 1 << 20, 1),
            (11, "seeddesk", 0.0, 1 << 20, 1),
            (12, "seeddesk-desktop", 0.0, 1 << 20, 1),
            (13, "session-bus-holder", 0.0, 1 << 20, 1),
            (14, "app-task-manager", 0.0, 1 << 20, 1),
            (15, "notes", 0.0, 1 << 20, 1),
        ]);
        for reading in &mut app.reading.processes {
            let (parent, group) = match reading.process.pid {
                10 => (1, 1),
                11 => (10, 2),
                14 => (13, 13),
                pid => (11, pid as u64),
            };
            reading.process.parent = parent;
            reading.network_cgroup = Some(group);
        }
        app.own_pid = 14;
        app.rebuild();
        let mut ask = |row| {
            app.selected = Some(row);
            app.ask_to_end();
            app.question.take().expect("a question")
        };
        for pid in [10, 11, 12] {
            let question = ask(RowId::Process(pid));
            assert_eq!(question.view.focused(), 2, "Cancel is chosen first");
            assert_eq!(question.view.choices()[2].answer, None);
            assert!(
                question
                    .view
                    .message()
                    .contains("Ending it can close the whole session and every open window"),
                "{}",
                question.view.message()
            );
        }
        for pid in [13, 14] {
            let question = ask(RowId::Process(pid));
            assert_eq!(question.view.focused(), 2);
            assert!(question.view.message().contains("closes this window"));
        }
        let question = ask(RowId::Process(15));
        assert_eq!(question.view.focused(), 0);
        assert_eq!(
            question.view.message(),
            "Process 15\nAnything it has not saved will be lost."
        );

        // Task Manager's own app can only be ended a process at a time.
        app.arrange(Arrangement::Apps);
        app.selected = Some(RowId::App(13));
        app.ask_to_end();
        let question = app.question.clone().unwrap();
        assert_eq!(question.view.choices().len(), 3);
        assert_eq!(question.view.focused(), 2);
        assert!(question.branch.is_empty());
        assert!(
            question
                .view
                .message()
                .contains("The 2 processes of this row cannot be ended together"),
            "{}",
            question.view.message()
        );
        // Enter, pressed without reading, ends nothing.
        app.key(Key::Enter, TextFieldModifiers::default(), None);
        assert!(app.question.is_none() && app.take_end_request().is_none());
    }

    #[test]
    fn ending_one_process_waits_for_the_scheduling_lane_to_answer() {
        let mut app = sample();
        app.selected = Some(RowId::Process(11));
        app.ask_to_end();
        assert!(app.run_table_command(50));
        assert_eq!(app.status.text(), "Ending firefox…");
        let (first, change) = app.take_end_request().expect("the lane's job");
        assert_eq!(app.take_end_request(), None, "one answer is one job");
        // Asked again meanwhile, only the newer answer is told.
        app.ask_to_end();
        assert!(app.run_table_command(51));
        let (second, forced) = app.take_end_request().unwrap();
        app.end_finished(first, &change, Ok(()));
        assert_eq!(app.status.text(), "Ending firefox…");
        app.end_finished(second, &forced, Ok(()));
        assert_eq!(app.status.text(), "firefox was stopped.");
        assert_eq!(app.view.len(), 3, "its row waits for a reading");

        app.ask_to_end();
        app.run_table_command(50);
        let (operation, change) = app.take_end_request().unwrap();
        app.end_finished(
            operation,
            &change,
            Err(crate::locale::error(
                "You do not have permission to end this task.",
                &[],
            )),
        );
        assert!(app.status.is_trouble());
        assert_eq!(
            app.status.text(),
            "firefox could not be ended. You do not have permission to end this task."
        );

        // A lane that stopped ends nothing, and says so.
        app.ask_to_end();
        app.control_stopped_owned(crate::worker::stopped_message(crate::worker::Lane::Control));
        app.status.clear();
        assert!(app.run_table_command(50));
        assert!(app.take_end_request().is_none());
        assert!(app.status.is_trouble());
        assert!(!app.enabled(Control::EndTask));
        app.status.clear();
        app.key(Key::Delete, TextFieldModifiers::default(), None);
        assert!(app.question.is_none() && app.status.is_trouble());
    }

    #[test]
    fn the_filter_counts_its_matches_and_not_the_rows_above_them() {
        let mut app = family();
        app.arrange(Arrangement::Tree);
        app.filter.insert("bash");
        app.rebuild();
        assert_eq!(pids(&app), [10, 30]);
        assert_eq!(crate::paint::summary(&app), "1 of 5 processes");
        assert_eq!(crate::paint::nothing_matches(&app), None);
        app.filter.insert("nothing like it");
        app.rebuild();
        assert_eq!(crate::paint::summary(&app), "0 of 5 processes");
        assert!(crate::paint::nothing_matches(&app).is_some());
    }

    #[test]
    fn ctrl_f_selects_the_filter_so_typing_replaces_it() {
        let mut app = sample();
        app.filter.insert("bash");
        app.rebuild();
        app.filter.set_focused(false);
        let control = TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        };
        assert!(app.key(Key::Character, control, Some("f")));
        assert!(app.filter.focused());
        assert_eq!(app.filter.field().selected(), "bash");
        app.key(Key::Character, TextFieldModifiers::default(), Some("f"));
        assert_eq!(app.filter.text(), "f");
    }

    #[test]
    fn the_shortcut_sheet_names_delete_and_menu_and_the_filter_keeps_delete() {
        let mut app = sample();
        let keys = |app: &App, action: u32| {
            app.command_table()
                .get(action)
                .unwrap()
                .shortcuts
                .iter()
                .map(|shortcut| shortcut.label())
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(&app, 4).len(), 1, "End task");
        assert_eq!(keys(&app, 6).len(), 1, "Process actions");
        assert_eq!(keys(&app, 12).len(), 1, "Copy command");
        app.selected = Some(RowId::Process(11));
        app.filter.set_focused(true);
        app.key(Key::Delete, TextFieldModifiers::default(), None);
        assert!(app.question.is_none(), "Delete edits the focused filter");
        assert!(keys(&app, 12).is_empty(), "as Ctrl+C copies from it");
    }

    #[test]
    fn a_menu_taller_than_the_window_scrolls_to_the_choice_the_keys_light() {
        let mut app = sample();
        app.resized(560, 160);
        app.selected = Some(RowId::Process(11));
        let plain = TextFieldModifiers::default();
        app.key(Key::Menu, plain, None);
        let shown = |app: &App| layout::process_menu(app).unwrap().items();
        assert!(shown(&app).len() < MenuItem::ALL.len());
        app.key(Key::End, plain, None);
        assert!(shown(&app)
            .iter()
            .any(|(item, _)| *item == MenuItem::EndBranch));
        let menu = layout::process_menu(&app).unwrap();
        app.pointer_moved(
            f64::from(menu.frame().centre_x()),
            f64::from(menu.frame().centre_y()),
        );
        let up = seeddesk_app_widgets::scroll_view::Wheel {
            notches: -20,
            ..Default::default()
        };
        assert!(app.scroll_wheel(up));
        assert_eq!(shown(&app)[0].0, MenuItem::DedicatedCores);
    }

    #[test]
    fn a_rows_words_are_copied_from_its_menu_and_by_ctrl_c_here_and_on_another_machine() {
        let control = TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        };
        for machine in [None, Some("builder".to_owned())] {
            let mut app = sample();
            app.machine = machine;
            for (item, text) in [
                (MenuItem::CopyName, "firefox"),
                (MenuItem::CopyPid, "11"),
                (MenuItem::CopyCommand, "/usr/bin/firefox --serve"),
            ] {
                let (x, y) = row_centre(&app, 0);
                assert!(right_click(&mut app, x, y));
                let (x, y) = menu_item_centre(&app, item);
                click(&mut app, x, y);
                assert!(app.menu.is_none());
                assert_eq!(app.take_copy_request().as_deref(), Some(text));
            }
            app.take_cores_question();
            assert!(app.key(Key::Character, control, Some("c")));
            assert_eq!(
                app.take_copy_request().as_deref(),
                Some("/usr/bin/firefox --serve")
            );
            for reading in &mut app.reading.processes {
                reading.process.command.clear();
            }
            app.rebuild();
            assert!(app.run_table_command(6));
            assert!(!app.enabled(Control::MenuItem(MenuItem::CopyCommand)));
            let remote = app.machine.is_some();
            assert_eq!(app.menu.as_ref().unwrap().remote, remote);
            if remote {
                assert_eq!(
                    app.menu.as_ref().unwrap().items(),
                    [MenuItem::CopyName, MenuItem::CopyPid, MenuItem::CopyCommand],
                    "another machine's processes are only watched"
                );
                assert_eq!(app.take_cores_question(), None);
                for item in [MenuItem::EndTask, MenuItem::Pause, MenuItem::Cores(1)] {
                    assert!(!app.enabled(Control::MenuItem(item)), "{item:?}");
                }
            }
            app.menu = None;
            app.key(Key::Character, control, Some("c"));
            assert_eq!(app.take_copy_request().as_deref(), Some("firefox"));
            app.filter.set_focused(true);
            app.key(Key::Character, control, Some("c"));
            assert_eq!(app.take_copy_request(), None, "the filter's own keys");
        }
    }
}

//! Which columns the process list shows, in which order and how wide.
//!
//! The name stands in every list, because it is what says which process a row
//! is. Every other column is shown or hidden, moved and resized as the person
//! likes: from the menu a right click on a heading opens, and from the same
//! commands in the command list. The list is always sorted by a column it
//! shows, so hiding that one sorts it by another.

use std::cmp::Ordering;

use seeddesk_app_drawing::icon::{AnyPicture, CommandIcon, Common, Picture, Sketch};
use seeddesk_app_drawing::text::Align;
use seeddesk_app_widgets::commands::{Command, Table};
use seeddesk_app_widgets::menu::{self, Item, Row, Viewport};
use seeddesk_app_widgets::reorder::Move;
use seeddesk_app_widgets::table::{self, Orders, Width, Widths};
use serde::{Deserialize, Serialize};

use super::{step_menu_index, App, Control, Key, Sort, Tab, BUSIEST_FIRST};
use crate::geom::Rect;
use crate::history::include_in_gpu_breakdown;
use crate::layout;
use crate::locale;
use crate::record::Sample;
use crate::system::{ProcessDisk, ProcessNetwork, ProcessReading};

/// One column of the process list. Its serialized name is what a preference
/// file keeps, whatever language its heading is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    Name,
    Pid,
    User,
    Status,
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    Vram,
    Nice,
    Threads,
    Launched,
    CpuTime,
}

impl Column {
    /// Every column, in the order a list that shows them all has them.
    pub const ALL: [Self; 14] = [
        Self::Name,
        Self::Pid,
        Self::User,
        Self::Status,
        Self::Cpu,
        Self::Memory,
        Self::Disk,
        Self::Network,
        Self::Gpu,
        Self::Vram,
        Self::Nice,
        Self::Threads,
        Self::Launched,
        Self::CpuTime,
    ];

    /// The columns of a list nobody has changed. They leave a name room
    /// enough in a window of the size the app opens with.
    pub const DEFAULT: [Self; 8] = [
        Self::Name,
        Self::Pid,
        Self::User,
        Self::Status,
        Self::Cpu,
        Self::Memory,
        Self::Disk,
        Self::Network,
    ];

    pub fn title(self) -> &'static str {
        locale::text(match self {
            Self::Name => "Name",
            Self::Pid => "PID",
            Self::User => "User",
            Self::Status => "Status",
            Self::Cpu => "CPU",
            Self::Memory => "Memory",
            Self::Disk => "Disk",
            Self::Network => "Network",
            Self::Gpu => "GPU",
            Self::Vram => "VRAM",
            Self::Nice => "Nice",
            Self::Threads => "Threads",
            Self::Launched => "Launch time",
            Self::CpuTime => "CPU time",
        })
    }

    /// Fixed columns are sized to their widest possible figure with numbers right-aligned; Name
    /// fills remaining width and left-aligns because process names have unbounded length.
    pub fn spec(self) -> table::Column<'static> {
        let title = self.title();
        let figure = |width| table::Column::fixed(title, width, COLUMN_MINIMUM);
        match self {
            Self::Name => table::Column::fill(title, NAME_MINIMUM),
            Self::User => figure(104).aligned(Align::Left).ordered(Orders::NAME),
            Self::Status => figure(84).aligned(Align::Left).ordered(Orders::NAME),
            Self::Launched => figure(148).aligned(Align::Left).ordered(Orders::TIME),
            Self::Nice => figure(60),
            Self::Pid | Self::Cpu | Self::Gpu => figure(66),
            Self::Threads => figure(70),
            Self::Memory | Self::Vram | Self::Disk | Self::Network | Self::CpuTime => figure(96),
        }
    }

    /// Initial sort direction puts the useful end first: names alphabetically, niceness
    /// lowest/favored-first, measurements largest-first, and launch times newest-first.
    pub const fn descending_first(self) -> bool {
        !matches!(
            self,
            Self::Name | Self::Pid | Self::User | Self::Status | Self::Nice
        )
    }

    /// Whether it can be hidden.
    pub const fn optional(self) -> bool {
        !matches!(self, Self::Name)
    }
}

/// The narrowest the name column is allowed to become before the columns
/// beside it start giving up their own width.
const NAME_MINIMUM: i32 = 120;
pub(crate) const COLUMN_MINIMUM: i32 = 32;

/// One column the list shows, and how wide the person made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    pub column: Column,
    /// Nothing for a column at its own width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,
}

/// The columns of a list nobody has changed, each at its own width.
pub fn default_columns() -> Vec<Shown> {
    Column::DEFAULT
        .map(|column| Shown {
            column,
            width: None,
        })
        .to_vec()
}

/// What to sort a list by that shows `columns`: by `sort` while its column is
/// among them, and else by the busiest process first, or by name where not
/// even that is shown.
pub fn sort_among(sort: Sort, columns: &[Column]) -> Sort {
    if columns.contains(&sort.column) {
        sort
    } else if columns.contains(&BUSIEST_FIRST.column) {
        BUSIEST_FIRST
    } else {
        Sort::new(Column::Name, true)
    }
}

/// One choice of the menu a heading opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnChoice {
    /// Show this column, or hide it.
    Toggle(Column),
    /// Put the columns, their order and their widths back as they came.
    Reset,
}

impl ColumnChoice {
    pub fn all() -> impl Iterator<Item = Self> {
        Column::ALL
            .into_iter()
            .filter(|column| column.optional())
            .map(Self::Toggle)
            .chain([Self::Reset])
    }
}

/// The menu a right click on a heading opened.
#[derive(Clone, Debug)]
pub struct ColumnMenu {
    /// Where it was opened: its top left corner, unless an edge of the window
    /// is in the way.
    pub anchor: (i32, i32),
    /// The choice the keys walk and the pointer lights, by its place in
    /// [`ColumnChoice::all`].
    pub highlighted: Option<usize>,
    pub scroll: Viewport,
}

/// Room as wide as the tick of a column that is shown, so that every name in
/// the menu starts at the same place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct NoTick;

impl Picture for NoTick {
    fn sketch(&self, _: &mut Sketch) {}
}

/// The first of the commands that show and hide the columns, in the order of
/// [`ColumnChoice::all`]. The last of them puts the columns back.
const COLUMN_COMMANDS: u32 = 30;

impl App {
    pub fn column_menu_rows(&self) -> Vec<Row<ColumnChoice>> {
        menu::grouped(ColumnChoice::all().map(|choice| {
            let item = match choice {
                ColumnChoice::Toggle(column) => {
                    let shown = self.columns.contains(&column);
                    Item::new(choice, column.title())
                        .current(shown)
                        .icon(if shown {
                            Common::Command(CommandIcon::Check).into()
                        } else {
                            AnyPicture::Own(&NoTick)
                        })
                }
                ColumnChoice::Reset => {
                    Item::new(choice, locale::text("Reset columns")).icon(Common::Undo)
                }
            };
            (item, choice == ColumnChoice::Reset)
        }))
    }

    /// The same choices for the command list, which the keys reach without a
    /// heading to point at.
    pub(super) fn column_commands(&self) -> Table<u32> {
        let offered = self.question.is_none()
            && self.adding.is_none()
            && !self.menu_open()
            && self.tab == Tab::Processes;
        Table::new(
            (COLUMN_COMMANDS..)
                .zip(ColumnChoice::all())
                .map(|(action, choice)| {
                    match choice {
                        ColumnChoice::Toggle(column) => Command::new(
                            action,
                            locale::msg1("Column: {name}", "name", column.title()),
                            Common::Command(CommandIcon::List),
                        )
                        .detail(locale::text(
                            "Shows or hides this column of the process list.",
                        ))
                        .checked(self.columns.contains(&column)),
                        ColumnChoice::Reset => {
                            Command::new(action, locale::text("Reset columns"), Common::Undo)
                                .detail(locale::text(
                                "Shows the usual columns again, in their usual order and widths.",
                            ))
                        }
                    }
                    .enabled(offered)
                }),
        )
    }

    pub(super) fn column_command(action: u32) -> Option<ColumnChoice> {
        ColumnChoice::all().nth(usize::try_from(action.checked_sub(COLUMN_COMMANDS)?).ok()?)
    }

    pub(super) fn choose_columns(&mut self, choice: ColumnChoice) {
        self.column_menu = None;
        match choice {
            ColumnChoice::Toggle(column) => self.toggle_column(column),
            ColumnChoice::Reset => self.show_columns(&default_columns()),
        }
        self.settle_sort();
    }

    fn toggle_column(&mut self, column: Column) {
        if !column.optional() {
            return;
        }
        let mut shown = self.shown_columns();
        if let Some(place) = shown.iter().position(|each| each.column == column) {
            shown.remove(place);
        } else {
            // It stands after whichever column comes before it in the full
            // list and is shown, wherever the person moved that one.
            let before = Column::ALL
                .into_iter()
                .take_while(|each| *each != column)
                .filter_map(|each| shown.iter().position(|shown| shown.column == each))
                .last();
            let place = before.map_or(0, |before| before + 1);
            let width = None;
            shown.insert(place, Shown { column, width });
        }
        self.show_columns(&shown);
    }

    /// The columns the list shows and the widths the person gave them.
    pub fn shown_columns(&self) -> Vec<Shown> {
        self.columns
            .iter()
            .zip(self.process_columns())
            .map(|(column, laid_out)| Shown {
                column: *column,
                width: match laid_out.width {
                    Width::Fixed { width, .. } if laid_out.width != column.spec().width => {
                        Some(width)
                    }
                    _ => None,
                },
            })
            .collect()
    }

    pub(super) fn show_columns(&mut self, shown: &[Shown]) {
        self.column_reorder.cancel();
        self.columns = shown.iter().map(|each| each.column).collect();
        self.process_base = shown
            .iter()
            .map(|each| {
                let spec = each.column.spec();
                each.width.map_or(spec, |width| spec.wide(width))
            })
            .collect();
        self.widths = Widths::new();
    }

    /// Sort by a column that is shown, where the one sorted by no longer is.
    pub(super) fn settle_sort(&mut self) {
        let sort = sort_among(self.sort, &self.columns);
        if sort != self.sort {
            self.sort = sort;
            self.rebuild();
            if let Some(index) = self.selected_index() {
                self.scroll_to(index);
            }
        }
    }

    pub fn process_columns(&self) -> Vec<table::Column<'static>> {
        self.widths.applied(&self.process_base)
    }

    /// The heading of each shown column of the process `table`.
    pub fn column_rows(&self, table: &table::Table) -> Vec<Rect> {
        (0..self.columns.len())
            .map(|index| table.shown_heading(index))
            .collect()
    }

    pub(super) fn reorder_columns(&mut self, movement: Move) {
        let mut shown = self.shown_columns();
        movement.apply(&mut shown);
        self.show_columns(&shown);
    }

    /// Whether a menu of this window stands open over everything else.
    pub fn menu_open(&self) -> bool {
        self.menu.is_some() || self.column_menu.is_some()
    }

    pub(super) fn open_column_menu(&mut self, anchor: (i32, i32)) {
        self.column_menu = Some(ColumnMenu {
            anchor,
            highlighted: None,
            scroll: Viewport::new(),
        });
    }

    /// Light the choice the pointer is on.
    pub(super) fn column_menu_hovered(&mut self, hovered: Option<Control>) {
        if let Some(menu) = &mut self.column_menu {
            menu.highlighted = match hovered {
                Some(Control::ColumnChoice(choice)) => {
                    ColumnChoice::all().position(|each| each == choice)
                }
                _ => None,
            };
        }
    }

    pub(super) fn column_menu_key(&mut self, key: Key) -> bool {
        let Some(menu) = &mut self.column_menu else {
            return false;
        };
        if let Some(lit) = step_menu_index(key, menu.highlighted, ColumnChoice::all().count()) {
            menu.highlighted = lit;
            self.reveal_column_menu();
            return true;
        }
        match key {
            Key::Enter => {
                if let Some(choice) = menu
                    .highlighted
                    .and_then(|lit| ColumnChoice::all().nth(lit))
                {
                    self.choose_columns(choice);
                }
            }
            Key::Escape | Key::Menu => self.column_menu = None,
            _ => return false,
        }
        true
    }

    /// Scroll the menu as little as keeps its lit choice in sight.
    pub(super) fn reveal_column_menu(&mut self) {
        let rows = self.column_menu_rows();
        let window = Rect::new(0, 0, self.width, self.height);
        if let Some(menu) = &mut self.column_menu {
            if let Some(index) = layout::nth_choice(&rows, menu.highlighted) {
                menu.scroll
                    .reveal(&rows, index, window, &layout::menu_style());
            }
        }
    }
}

/// Give each process the graphics use the recorder measured for it in `sample`,
/// its newest reading, so that this window asks the adapter for nothing.
///
/// A reading names only the processes that used the most. One it does not name
/// used nothing, where the reading names as many as it counted; where it
/// counted more, what that one used is not known.
pub(super) fn attribute_graphics(rows: &mut [ProcessReading], sample: Option<&Sample>) {
    let history = sample.and_then(|sample| sample.processes.as_ref());
    let named = |used: fn(Option<f64>, Option<u64>) -> bool| {
        history.map_or(0, |history| {
            let users = history.processes.iter();
            users.filter(|each| used(each.gpu, each.vram)).count()
        })
    };
    let rest = |total: Option<u32>, named: usize| {
        total.is_some_and(|total| usize::try_from(total).is_ok_and(|total| total <= named))
    };
    let idle = rest(
        history.and_then(|history| history.gpu_total),
        named(include_in_gpu_breakdown),
    );
    let empty = rest(
        history.and_then(|history| history.vram_total),
        named(|_, vram| vram.is_some_and(|bytes| bytes > 0)),
    );
    let by_pid: std::collections::HashMap<_, _> = history
        .into_iter()
        .flat_map(|history| &history.processes)
        .map(|each| (each.pid, (each.gpu, each.vram)))
        .collect();
    for row in rows {
        (row.gpu, row.vram) = by_pid
            .get(&row.process.pid)
            .copied()
            .unwrap_or((idle.then_some(0.0), empty.then_some(0)));
    }
}

/// Sort rows by the active column, breaking ties by ascending PID so idle processes do not
/// reshuffle every second in /proc traversal order.
pub(super) fn compare(sort: Sort, left: &ProcessReading, right: &ProcessReading) -> Ordering {
    let ordering = match sort.column {
        Column::Name => ignoring_case(&left.process.name, &right.process.name),
        Column::Pid => left.process.pid.cmp(&right.process.pid),
        Column::User => ignoring_case(&left.process.user, &right.process.user),
        Column::Status => left.process.state.label().cmp(right.process.state.label()),
        Column::Cpu => left.load_or_zero().total_cmp(&right.load_or_zero()),
        Column::Memory => left.process.memory.cmp(&right.process.memory),
        // What is not known comes after every figure, nothing at all included.
        Column::Disk => left
            .disk
            .map(ProcessDisk::total_per_second)
            .cmp(&right.disk.map(ProcessDisk::total_per_second)),
        Column::Network => left
            .network
            .map(ProcessNetwork::total_per_second)
            .cmp(&right.network.map(ProcessNetwork::total_per_second)),
        Column::Gpu => {
            let known = |load: Option<f64>| load.unwrap_or(-1.0);
            known(left.gpu).total_cmp(&known(right.gpu))
        }
        Column::Vram => left.vram.cmp(&right.vram),
        Column::Nice => left.process.nice.cmp(&right.process.nice),
        Column::Threads => left.process.threads.cmp(&right.process.threads),
        // The kernel's start tick retains sub-second ordering even though the
        // table writes launch times only to the minute.
        Column::Launched => left.process.start_ticks.cmp(&right.process.start_ticks),
        Column::CpuTime => left.process.cpu_ticks.cmp(&right.process.cpu_ticks),
    };
    sort.order(ordering)
        .then_with(|| left.process.pid.cmp(&right.process.pid))
}

/// Compare two names the way a reader would, without building two more strings
/// for every comparison in the sort.
pub(super) fn ignoring_case(left: &str, right: &str) -> Ordering {
    left.chars()
        .flat_map(char::to_lowercase)
        .cmp(right.chars().flat_map(char::to_lowercase))
}

#[cfg(test)]
#[path = "columns_tests.rs"]
mod tests;

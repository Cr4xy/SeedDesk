//! Single-source window geometry: painting, hit testing, and Point-at inspection all read one
//! layout computation so they cannot drift.

use crate::explorer_locale as ui;
use std::path::PathBuf;

use crate::app::{App, ContextMenuAction};
use crate::files::{self, Column};
use crate::geom::Rect;
use crate::scroll_view::Extent;
use crate::scrollbar::Scrollbar;
use crate::split_pane::{Split, SplitStyle};
use crate::status_line::{self, Line, StatusLine, Words, Work};
use crate::table::{self, Headings, Orders, Part, Rows, Table, TableStyle};
use crate::text::Align;
use crate::theme;
use crate::views::View;
use crate::widget::WidgetSource;
use crate::widget_source;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Transfer(usize),
    TransferImport(usize),
    TransferDisconnect(usize),
    FilterClear,
    SearchContents,
    CancelTransfer,
    NetworkRetry,
    /// Local token bound to one busy-volume attachment, never a reusable arrival ID.
    InspectHolders(u64),
    Actions,
    Back,
    Forward,
    Up,
    Refresh,
    NewFolder,
    NewFile,
    /// Compress the current selection, or extract it when it is one archive.
    Archive,
    /// One step of the path, counted from the root.
    Crumb(usize),
    PathField,
    FilterField,
    Heading(Column),
    ViewButton(View),
    Tab(usize),
    TabClose(usize),
    NewTab,
    HiddenToggle,
    /// One drawn entry of the file list, whether it is a row or a tile.
    Row(usize),
    /// Sidebar place index by permanent role ID (places::HOME, etc.), not display position.
    Place(usize),
    PlacesRetry,
    /// One pinned folder, by the name its pin keeps wherever it stands.
    Pinned(crate::pinned::Id),
    /// Between two pinned folders, before this one or after the last: where
    /// carried folders would be pinned. Nothing there can be pressed.
    PinnedGap(Option<crate::pinned::Id>),
    Folder(usize, bool),
    Network(usize),
    NetworkLocation(usize),
    NetworkDisconnect(usize),
    NetworkManager,
    NetworkAdd,
    /// The **Devices** heading, which opens what happens on its own when
    /// removable media arrives.
    DevicePreferences,
    /// One volume's row, which does the same as its first button.
    Volume(usize),
    VolumeAction(usize),
    VolumeSecondary(usize),
    Scrollbar,
    SidebarScrollbar,
    Divider,
    /// The line after one column of the list, by the column's place among
    /// those shown.
    ColumnDivider(usize),
    DialogField,
    DialogAutoLock,
    DialogButton(usize),
    /// One row of a dialog's program list, by its place among the rows the
    /// filter leaves.
    DialogRow(usize),
    /// A dialog's **Always open with this application** box.
    DialogCheckbox,
    PermissionBit(u32),
    /// One of the formats a new archive is offered, by its place.
    ArchiveFormat(usize),
    ContextMenu(ContextMenuAction),
}

/// The widest of the three contextual labels drawn in the archive button.
pub const ARCHIVE_WIDEST_LABEL: &str = "Compress";
fn space_band_height() -> i32 {
    seeddesk_ui::appearance::metric(48)
}
/// How much of the toolbar the path bar keeps for itself. Everything to its
/// right gives way rather than squeeze it below this, because a path bar too
/// narrow to read the directory out of is worse than a missing button.
fn path_minimum_width() -> i32 {
    seeddesk_ui::appearance::metric(120)
}
/// Minimum usable width of the unified toolbar search field and its contents
/// toggle button. Commands fold into overflow before squeezing either below
/// this floor.
fn search_minimum_width() -> i32 {
    seeddesk_ui::appearance::metric(132)
}
fn search_toggle_gap() -> i32 {
    seeddesk_ui::appearance::metric(4)
}
fn search_group_minimum() -> i32 {
    search_minimum_width() + search_toggle_gap() + theme::button_height()
}

pub const COLUMNS: [Column; 3] = [Column::Name, Column::Size, Column::Modified];
pub const SEARCH_COLUMNS: [Column; 4] = [
    Column::Name,
    Column::Location,
    Column::Size,
    Column::Modified,
];

pub const TRASH_COLUMNS: [Column; 4] = [
    Column::Name,
    Column::Original,
    Column::Size,
    Column::Deleted,
];

pub fn active_columns(app: &App) -> &'static [Column] {
    if app.searching() {
        &SEARCH_COLUMNS
    } else if app.in_trash() {
        &TRASH_COLUMNS
    } else {
        &COLUMNS
    }
}

/// The least a name is squeezed to before the size and the date give up any
/// more of their width, and the least those two are squeezed to.
fn name_minimum() -> i32 {
    seeddesk_ui::appearance::metric(120)
}
fn location_minimum() -> i32 {
    seeddesk_ui::appearance::metric(100)
}
fn figure_minimum() -> i32 {
    seeddesk_ui::appearance::metric(40)
}

pub fn style(view: View) -> TableStyle {
    TableStyle {
        row_height: view.row_height(),
        header_height: theme::header_height(),
        // The columns of the list are made wider and narrower by these lines;
        // the other views have no columns to part.
        separator: (view == View::List).then(theme::role_divider),
        ..TableStyle::standard()
    }
}

/// Size and Modified stay fixed to their widest possible text, or to the width the person gave
/// them, so directory navigation does not shift columns; during search, Location shares flexible
/// width with Name until the person gives it one.
/// Non-list views still pass these columns so sortable headings remain.
fn columns(app: &App, area: Rect) -> Vec<table::Column<'static>> {
    let resized = |column: Column| {
        app.column_widths
            .width(column)
            .filter(|_| app.view == View::List)
    };
    let active = active_columns(app);
    let dated = active[active.len() - 1];
    let mut columns = columns_of(
        app.view,
        resized(Column::Size).unwrap_or_else(|| app.size_column_width()),
        dated,
        resized(dated).unwrap_or_else(|| app.modified_column_width()),
    )
    .to_vec();
    // A search says where each match lies, and Trash where each item was.
    if let [_, place, _, _] = *active {
        columns.insert(1, table::Column::fill(place.heading(), location_minimum()));
        if app.view == View::List {
            // Two columns that both fill have no line between them to move,
            // so the second is given the width it would have taken.
            let width = resized(place).unwrap_or_else(|| {
                lay_out_table(app, area, &columns)
                    .spans
                    .get(1)
                    .map_or(0, |(_, width)| *width)
            });
            columns[1].width = table::Width::Fixed {
                width,
                minimum: location_minimum(),
            };
        }
    }
    columns
}

fn columns_of(view: View, size: i32, dated: Column, date: i32) -> [table::Column<'static>; 3] {
    let columns = [
        table::Column::fill(Column::Name.heading(), name_minimum()),
        table::Column::fixed(Column::Size.heading(), size, figure_minimum()),
        table::Column::fixed(dated.heading(), date, figure_minimum()).ordered(Orders::TIME),
    ];
    if view == View::List {
        columns
    } else {
        columns.map(|column| column.aligned(Align::Left))
    }
}

fn entries(view: View, count: usize) -> Rows {
    if view.tiled() {
        Rows::tiles(count, view.tile_width())
    } else {
        Rows::new(count)
    }
}

fn headings(view: View) -> Headings {
    if view == View::List {
        Headings::Columns
    } else {
        Headings::Words
    }
}

fn lay_out_table(app: &App, area: Rect, columns: &[table::Column<'_>]) -> Table {
    let style = style(app.view);
    let table = table::lay_out(
        &app.text,
        area,
        columns,
        entries(app.view, app.row_count()),
        app.scroll,
        &style,
        headings(app.view),
    );
    if app.view == View::List {
        table.resizable(&style)
    } else {
        table
    }
}

/// Single source of truth for entry counts and paging across layout, keyboard navigation, wheel
/// scrolling, and scrollbar so tiled views agree on page size.
pub fn table(app: &App) -> Table {
    let area = regions(app).2;
    lay_out_table(app, area, &columns(app, area))
}

pub const REGIONS_DEFINITION: WidgetSource = widget_source!(Definition);

pub const SIDEBAR_SPLIT: WidgetSource = widget_source!(Definition);

/// The four bands the window is divided into: the toolbar, the sidebar, the
/// file list, and the status bar.
fn regions(app: &App) -> (Rect, Rect, Rect, Rect) {
    let (toolbar, split, status) = bands(app);
    (toolbar, split.first, split.second, status)
}

/// The toolbar, the sidebar and the file list with the divider between
/// them, and the status bar. The sidebar is as wide as its divider says
/// ([`App::sidebar_split`], [`theme::sidebar_sizes`]).
fn bands(app: &App) -> (Rect, Split, Rect) {
    let window = app.area();
    let (toolbar, rest) = window.split_top(theme::toolbar_height());
    let (_, rest) = rest.split_top(tabs_height(app));
    let (rest, status) = rest.split_bottom(theme::status_height());
    let split = app.sidebar_split.layout(rest, 1, &SplitStyle::standard());
    (toolbar, split, status)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toolbar {
    pub commands: Rect,
    /// Placed command buttons from `commands::Table::toolbar_with`, paired
    /// with their command IDs in display order.
    pub buttons: Vec<(u32, Rect)>,
    pub area: Rect,
    pub path: Rect,
    /// One box per step of the path, when it is not being typed into.
    pub crumbs: Vec<(Rect, PathBuf, String)>,
    /// Where the trail says that steps were left out, after its first one.
    /// It leads nowhere: pressing it edits the path, as the bar around it.
    pub crumbs_left_out: Option<Rect>,
    pub filter: Rect,
    pub search: crate::find_bar::SearchBox,
    pub search_contents: Rect,
}

/// Bijective mapping between shared command-table toolbar IDs and [`Target`].
const TOOLBAR_TARGETS: [(u32, Target); 12] = {
    use crate::app::command_id as cmd;
    [
        (cmd::ACTIONS, Target::Actions),
        (cmd::BACK, Target::Back),
        (cmd::FORWARD, Target::Forward),
        (cmd::UP, Target::Up),
        (ContextMenuAction::NewFolder as u32, Target::NewFolder),
        (ContextMenuAction::NewFile as u32, Target::NewFile),
        (cmd::ARCHIVE, Target::Archive),
        (cmd::REFRESH, Target::Refresh),
        (cmd::HIDDEN, Target::HiddenToggle),
        (cmd::VIEW_BASE, Target::ViewButton(View::List)),
        (cmd::VIEW_BASE + 1, Target::ViewButton(View::Preview)),
        (cmd::VIEW_END, Target::ViewButton(View::Grid)),
    ]
};

impl Toolbar {
    /// Placed rectangle of a toolbar command target, or [`Rect::EMPTY`] when
    /// folded into overflow or absent.
    #[must_use]
    pub fn rect(&self, target: Target) -> Rect {
        self.target_rect(target).unwrap_or(Rect::EMPTY)
    }

    #[must_use]
    pub fn target_rect(&self, target: Target) -> Option<Rect> {
        let want = TOOLBAR_TARGETS.iter().find(|(_, t)| *t == target)?.0;
        self.buttons
            .iter()
            .find(|(id, _)| *id == want)
            .map(|(_, area)| *area)
    }

    #[must_use]
    pub fn button_target_at(&self, x: f64, y: f64) -> Option<Target> {
        let action = self.buttons.iter().find(|(_, area)| area.holds(x, y))?.0;
        TOOLBAR_TARGETS
            .iter()
            .find(|(id, _)| *id == action)
            .map(|(_, target)| *target)
    }

    pub fn views(&self) -> impl Iterator<Item = (Rect, View)> + '_ {
        self.buttons.iter().filter_map(|&(id, area)| {
            TOOLBAR_TARGETS.iter().find_map(|&(known, target)| {
                (known == id).then_some(target).and_then(|t| match t {
                    Target::ViewButton(view) => Some((area, view)),
                    _ => None,
                })
            })
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sidebar {
    pub area: Rect,
    /// Scroll viewport above the disk band; both painting and hit-testing clip to this rect so
    /// scrolled-off rows cannot overlap the band or accept clicks.
    pub content: Rect,
    pub places_heading: Rect,
    /// Where the heading says that some places are still being looked for.
    /// Empty once every answer is in.
    pub places_checking: Rect,
    pub places: Vec<Rect>,
    /// The line under the places saying which could not be found, and its
    /// **Retry** button. Both empty while there is nothing to say; the
    /// button is empty while the line waits to be taken away.
    pub places_line: Rect,
    pub places_retry: Rect,
    pub folders: Option<crate::tree::Layout<(usize, PathBuf)>>,
    /// Absolute flattened indices corresponding to the loaded viewport rows.
    pub folder_indices: Vec<usize>,
    pub folder_error: Option<&'static str>,
    /// The folders the person pinned. All empty while nothing is pinned and
    /// nothing that could be is carried over the window.
    pub pinned_heading: Rect,
    pub pinned: Vec<PinnedRow>,
    /// What to do with the empty section.
    pub pinned_hint: Rect,
    pub network_heading: Rect,
    pub network_add: Rect,
    pub network: Vec<NetworkRow>,
    pub transfers_heading: Rect,
    pub transfers_status: Rect,
    pub transfers: Vec<TransferRow>,
    pub volumes_heading: Rect,
    /// The **Devices** heading again, where pressing it opens what happens
    /// when removable media arrives. Empty in a window that is not a disk
    /// manager, where the heading is only a heading.
    pub device_preferences: Rect,
    pub volumes_empty: Rect,
    pub volumes: Vec<VolumeRow>,
    pub bar: Scrollbar,
    /// The band along the bottom saying how full the disk under the open
    /// directory is.
    pub space: SpaceBand,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PinnedRow {
    pub id: crate::pinned::Id,
    pub area: Rect,
    pub label: Rect,
    /// Where it says that the folder is not there now. Empty for one that
    /// is, or that nobody has looked for yet.
    pub missing: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetworkRow {
    pub area: Rect,
    pub title: Rect,
    pub detail: Rect,
    /// **Disconnect**, on a location that is mounted. Empty on one that is
    /// not: there is nothing to disconnect.
    pub action: Rect,
    /// The little mark that says whether it is connected.
    pub mark: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransferRow {
    pub area: Rect,
    pub title: Rect,
    pub detail: Rect,
    pub action: Rect,
    pub import: Rect,
    pub disconnect: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpaceBand {
    pub area: Rect,
    pub mount: Rect,
    pub meter: Rect,
    pub used: Rect,
    /// How much is free, in words.
    pub detail: Rect,
}

/// Bottom status bar with cancel/retry controls; the progress meter (for countable work like
/// archives or file lists) and indeterminate mark (for uncountable work) are intentionally mutually
/// exclusive.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub line: StatusLine,
    pub cancel: Rect,
    pub retry: Rect,
    /// The offer to show what keeps a busy volume in use, and the control it
    /// is, while the device service reports one.
    pub holders: Rect,
    pub holders_target: Option<Target>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VolumeRow {
    pub available: bool,
    pub area: Rect,
    pub title: Rect,
    pub detail: Rect,
    pub action: Rect,
    /// Empty when this volume has nothing to put away.
    pub secondary: Rect,
    /// The little mark that says whether it is open or shut.
    pub mark: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
    pub area: Rect,
    pub table: Table,
    pub active_columns: &'static [Column],
    /// The columns as the table was told them, in the order of `active_columns`.
    pub columns: Vec<table::Column<'static>>,
    pub view: View,
    /// Where the entries are drawn: the table's body, which leaves the
    /// scrollbar out.
    pub body: Rect,
    /// Visible entry boxes paired with app row indices, including any partially clipped bottom
    /// entry; in grid view these are tiles in row-major order (across then down).
    pub rows: Vec<(Rect, usize)>,
    /// The columns inside one row, as x ranges down the whole body. Only the
    /// list view draws them; the other two give the whole entry to one box.
    pub name: Rect,
    /// Where a match lies, or where a trashed item was; empty in a folder.
    pub location: Rect,
    pub size: Rect,
    /// When an entry was changed, or a trashed item deleted.
    pub modified: Rect,
}

impl Default for List {
    fn default() -> Self {
        Self {
            area: Rect::EMPTY,
            table: Table::default(),
            active_columns: &COLUMNS,
            columns: vec![
                table::Column::fill(Column::Name.heading(), 0),
                table::Column::fixed(Column::Size.heading(), 0, 0),
                table::Column::fixed(Column::Modified.heading(), 0, 0),
            ],
            view: View::List,
            body: Rect::EMPTY,
            rows: Vec::new(),
            name: Rect::EMPTY,
            location: Rect::EMPTY,
            size: Rect::EMPTY,
            modified: Rect::EMPTY,
        }
    }
}

impl List {
    pub fn face(&self, cell: Rect) -> Rect {
        if self.view.tiled() {
            cell.inset(tile_margin())
        } else {
            cell
        }
    }

    /// The large box one entry's preview is drawn in, which is empty in the
    /// view whose rows have no room for one. That view marks its entries in
    /// [`Self::mark`] instead, and the two are never both asked for.
    pub fn art(&self, cell: Rect) -> Rect {
        match self.view {
            View::List => Rect::EMPTY,
            View::Preview => Rect::new(
                cell.x + theme::role_padding(),
                cell.centre_y() - theme::role_preview_row_art() / 2,
                theme::role_preview_row_art(),
                theme::role_preview_row_art(),
            ),
            View::Grid => {
                let inner = self.face(cell).inset(tile_padding());
                Rect::new(
                    inner.x,
                    inner.y,
                    inner.width,
                    theme::role_tile_art_height().min(inner.height),
                )
            }
        }
    }

    /// List-view thumbnail or type-icon box (empty in other views, which use [`Self::art`]
    /// instead).
    pub fn mark(&self, cell: Rect) -> Rect {
        if self.view != View::List {
            return Rect::EMPTY;
        }
        let side = theme::row_mark().min(cell.height);
        Rect::new(
            self.name.x + theme::role_padding(),
            cell.centre_y() - side / 2,
            // A name column squeezed down to nothing takes the mark with it
            // rather than letting it stand over the column beside it.
            side.min(self.name.width - theme::role_padding()),
            side,
        )
    }

    pub fn label(&self, cell: Rect) -> Rect {
        match self.view {
            View::List => {
                let mark = self.mark(cell);
                let left = if mark.is_empty() {
                    self.name.x + theme::role_padding()
                } else {
                    mark.right() + theme::role_gap()
                }
                .min(self.name.right());
                Rect::new(
                    left,
                    cell.y,
                    (self.name.right() - theme::role_padding() - left).max(0),
                    cell.height,
                )
            }
            View::Preview => {
                let (label, _) = self.text_of(cell).split_top(theme::row_height());
                label
            }
            View::Grid => {
                let inner = self.face(cell).inset(tile_padding());
                let (_, below) = inner.split_top(self.art(cell).height);
                let (label, _) = below.split_top(tile_label_height());
                label
            }
        }
    }

    /// Where the line under one entry's name goes: its size, and when it is a
    /// row wide enough for it, when it was last changed.
    pub fn detail(&self, cell: Rect) -> Rect {
        match self.view {
            View::List => Rect::new(self.size.x, cell.y, self.size.width, cell.height),
            View::Preview => {
                let (_, detail) = self.text_of(cell).split_top(theme::row_height());
                detail
            }
            View::Grid => {
                let inner = self.face(cell).inset(tile_padding());
                let (_, below) = inner.split_top(self.art(cell).height + tile_label_height());
                below
            }
        }
    }

    fn text_of(&self, cell: Rect) -> Rect {
        let art = self.art(cell);
        let left = art.right() + theme::role_gap();
        Rect::new(
            left,
            cell.y + (cell.height - theme::row_height() * 2).max(0) / 2,
            (cell.right() - theme::role_padding() - left).max(0),
            (theme::row_height() * 2).min(cell.height),
        )
    }
}

fn tile_margin() -> i32 {
    seeddesk_ui::appearance::metric(3)
}
fn tile_padding() -> i32 {
    seeddesk_ui::appearance::metric(5)
}
fn tile_label_height() -> i32 {
    seeddesk_ui::appearance::metric(20)
}

/// One dialog in front of the window: the shared question, and the browser's
/// own controls standing in its content band.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dialog {
    pub frame: crate::dialog::Placed,
    pub field: Rect,
    pub auto_lock: Rect,
    pub auto_lock_label: Rect,
    /// The words over [`Dialog::field`], for a dialog whose two fields both
    /// need saying what they are for. Empty for every other dialog.
    pub field_label: Rect,
    /// The program list of a dialog that asks which program to use, and the
    /// rows it shows: one box per shown row, with that row's place among the
    /// rows the filter leaves. Empty for every other dialog.
    pub list: Rect,
    pub rows: Vec<(Rect, usize)>,
    pub checkbox: Rect,
    pub checkbox_label: Rect,
    pub permissions: Option<PermissionGrid>,
    /// The formats of a dialog that names a new archive, one box each in
    /// [`crate::archive::CREATION_PRESETS`]' order, inside `formats_area`.
    pub formats: Vec<Rect>,
    pub formats_area: Rect,
}

impl Dialog {
    /// The union of the keep-this-choice checkbox and its words, which
    /// inspection and inventory report as one control.
    pub fn checkbox_union(&self) -> Rect {
        Rect::new(
            self.checkbox.x,
            self.checkbox.y.min(self.checkbox_label.y),
            self.checkbox_label.right() - self.checkbox.x,
            self.checkbox.height.max(self.checkbox_label.height),
        )
    }
}

/// Access band of the Properties dialog (current access, r/w/x bit boxes, pending Apply summary); fixed size
/// across states so layout does not shift when an answer arrives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionGrid {
    /// Current access and special bits, one box each; the last has room for
    /// two lines.
    pub facts: [Rect; 2],
    /// The headings over the three columns: read, write, execute.
    pub columns: [Rect; 3],
    /// The headings beside the three rows: owner, group, others.
    pub classes: [Rect; 3],
    /// Every box, with the access bit it stands for, in
    /// [`crate::app::PERMISSION_BITS`]' order.
    pub cells: Vec<(Rect, u32)>,
    /// What Apply would set.
    pub draft: Rect,
}

/// The menu opened over the file list or from the **Actions** button: the
/// shared menu, holding [`App::menu`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenu {
    pub rows: Vec<crate::menu::Row<ContextMenuAction>>,
    pub placed: crate::menu::Placed,
}

impl ContextMenu {
    /// Every choice with its box, which is empty for one scrolled out of a
    /// menu too tall for its window.
    pub fn choices(&self) -> Vec<(Rect, ContextMenuAction, &str)> {
        self.rows
            .iter()
            .zip(&self.placed.rows)
            .filter_map(|(row, area)| {
                row.item()
                    .map(|item| (*area, item.action, item.label.as_str()))
            })
            .collect()
    }

    /// The rule between each two groups of choices.
    pub fn rules(&self) -> Vec<Rect> {
        self.rows
            .iter()
            .zip(&self.placed.rows)
            .filter(|(row, area)| matches!(row, crate::menu::Row::Separator) && !area.is_empty())
            .map(|(_, area)| crate::menu::rule(*area, &crate::menu::MenuStyle::standard()))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub window: Rect,
    pub toolbar: Toolbar,
    /// The strip of tabs under the toolbar, while the window has more than
    /// one ([`crate::app::App::tab_count`]).
    pub tabs: Option<crate::tabs::TabStrip>,
    pub split: Split,
    pub sidebar: Sidebar,
    pub list: List,
    pub status: Status,
    pub context_menu: Option<ContextMenu>,
    pub dialog: Option<Dialog>,
    /// Exactly the existing label, clipped to the visible list.
    pub rename: Option<Rect>,
}

impl Layout {
    pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

    /// Hit-tests `(x, y)`; an open dialog captures all window points (even outside its bounds) so
    /// clicks cannot reach controls underneath.
    pub fn target_at(&self, x: f64, y: f64) -> Option<Target> {
        if self.rename.is_some_and(|area| area.holds(x, y)) {
            return Some(Target::DialogField);
        }
        if let Some(dialog) = &self.dialog {
            if let Some(index) = dialog.frame.button_at(x, y) {
                return Some(Target::DialogButton(index));
            }
            if dialog.auto_lock.holds(x, y) {
                return Some(Target::DialogAutoLock);
            }
            if dialog.field.holds(x, y) {
                return Some(Target::DialogField);
            }
            for (rect, row) in &dialog.rows {
                if rect.holds(x, y) {
                    return Some(Target::DialogRow(*row));
                }
            }
            if dialog.checkbox.holds(x, y) || dialog.checkbox_label.holds(x, y) {
                return Some(Target::DialogCheckbox);
            }
            if let Some(index) = crate::choice::hit(&dialog.formats, x, y) {
                return Some(Target::ArchiveFormat(index));
            }
            if let Some(grid) = &dialog.permissions {
                for (area, bit) in &grid.cells {
                    if area.holds(x, y) {
                        return Some(Target::PermissionBit(*bit));
                    }
                }
            }
            return None;
        }
        if let Some(menu) = &self.context_menu {
            if let Some(action) = menu.placed.action_at(&menu.rows, x, y) {
                return Some(Target::ContextMenu(action));
            }
            // A menu is one pending choice. A press away from it dismisses
            // that choice rather than reaching the control underneath.
            return None;
        }
        if let Some(strip) = &self.tabs {
            match strip.part_at(x, y) {
                Some(crate::tabs::Part::Tab(index)) => return Some(Target::Tab(index)),
                Some(crate::tabs::Part::Close(index)) => return Some(Target::TabClose(index)),
                Some(crate::tabs::Part::NewTab) => return Some(Target::NewTab),
                Some(crate::tabs::Part::Empty) => return None,
                None => {}
            }
        }
        // The divider's grip reaches a few pixels over the edges of the
        // sidebar and the list, and there it is the divider that is taken
        // hold of rather than whatever row or scrollbar lies under its edge.
        if self.split.grip.holds(x, y) {
            return Some(Target::Divider);
        }
        if let Some(target) = self.status.holders_target {
            if self.status.holders.holds(x, y) {
                return Some(target);
            }
        }
        if let Some(part) = self.toolbar.search.part_at(x, y) {
            return Some(match part {
                crate::find_bar::BoxPart::Clear => Target::FilterClear,
                crate::find_bar::BoxPart::Text => Target::FilterField,
            });
        }
        if self.toolbar.search_contents.holds(x, y) {
            return Some(Target::SearchContents);
        }
        for (rect, target) in [
            (self.status.cancel, Target::CancelTransfer),
            (self.status.retry, Target::NetworkRetry),
        ] {
            if rect.holds(x, y) {
                return Some(target);
            }
        }
        if let Some(target) = self.toolbar.button_target_at(x, y) {
            return Some(target);
        }
        for (index, (rect, _, _)) in self.toolbar.crumbs.iter().enumerate() {
            if rect.holds(x, y) {
                return Some(Target::Crumb(index));
            }
        }
        if self.toolbar.path.holds(x, y) {
            return Some(Target::PathField);
        }
        if self.sidebar.bar.track.holds(x, y) {
            return Some(Target::SidebarScrollbar);
        }
        // A scrolled row keeps its place in the column whether or not that
        // place is still on screen, so what decides whether it can be pressed
        // is the band it scrolls inside rather than the row's own box.
        if self.sidebar.content.holds(x, y) {
            if let Some(folders) = &self.sidebar.folders {
                if let Some((index, row)) = folders
                    .rows
                    .iter()
                    .enumerate()
                    .find(|(_, r)| r.visible.holds(x, y))
                {
                    if row.disclosure.holds(x, y) || row.depth > 0 {
                        return Some(Target::Folder(
                            *self.sidebar.folder_indices.get(index)?,
                            row.disclosure.holds(x, y),
                        ));
                    }
                    return Some(Target::Place(row.id.0));
                }
            }
            if self.sidebar.places_retry.holds(x, y) {
                return Some(Target::PlacesRetry);
            }
            if let Some(row) = self.sidebar.pinned.iter().find(|row| row.area.holds(x, y)) {
                return Some(Target::Pinned(row.id));
            }
            if self.sidebar.network_heading.holds(x, y) {
                return Some(Target::NetworkManager);
            }
            if self.sidebar.network_add.holds(x, y) {
                return Some(Target::NetworkAdd);
            }
            for (index, row) in self.sidebar.network.iter().enumerate() {
                if row.action.holds(x, y) {
                    return Some(Target::NetworkDisconnect(index));
                }
                if row.area.holds(x, y) {
                    return Some(Target::NetworkLocation(index));
                }
            }
            if self.sidebar.device_preferences.holds(x, y) {
                return Some(Target::DevicePreferences);
            }
            for (index, row) in self.sidebar.transfers.iter().enumerate() {
                if row.import.holds(x, y) {
                    return Some(Target::TransferImport(index));
                }
                if row.disconnect.holds(x, y) {
                    return Some(Target::TransferDisconnect(index));
                }
                if row.action.holds(x, y) || row.area.holds(x, y) {
                    return Some(Target::Transfer(index));
                }
            }
            for (index, row) in self.sidebar.volumes.iter().enumerate() {
                if !row.available {
                    continue;
                }
                if row.secondary.holds(x, y) {
                    return Some(Target::VolumeSecondary(index));
                }
                if row.action.holds(x, y) {
                    return Some(Target::VolumeAction(index));
                }
                if row.area.holds(x, y) {
                    return Some(Target::Volume(index));
                }
            }
        }
        match self.list.table.part_at(&self.list.columns, x, y)? {
            Part::Heading(column) => self
                .list
                .active_columns
                .get(column)
                .copied()
                .map(Target::Heading),
            Part::Thumb | Part::Track => Some(Target::Scrollbar),
            Part::Row(index) => Some(Target::Row(index)),
            Part::Divider(index) => Some(Target::ColumnDivider(index)),
            Part::AcrossThumb | Part::AcrossTrack | Part::Empty => None,
        }
    }

    /// Returns the repaint rect for hover changes on `target` (used by [`App::move_pointer`] for
    /// partial repaints); returns `None` for targets repainted whole (scrollbars, divider, menu,
    /// dialog, network panel).
    #[must_use]
    pub fn hover_area(&self, target: Target) -> Option<Rect> {
        let sidebar = |area: Rect| Some(area.intersect(self.sidebar.content));
        let area = match target {
            Target::FilterClear => self.toolbar.search.clear,
            Target::SearchContents => Some(self.toolbar.search_contents),
            Target::Row(index) => self
                .list
                .rows
                .iter()
                .find(|(_, row)| *row == index)
                .map(|(area, _)| area.intersect(self.list.body)),
            Target::Heading(column) => self
                .list
                .active_columns
                .iter()
                .position(|each| *each == column)
                .and_then(|index| self.list.table.headings.get(index).copied()),
            Target::ColumnDivider(index) => self.list.table.dividers.get(index).copied(),
            Target::Crumb(index) => self.toolbar.crumbs.get(index).map(|(area, _, _)| *area),
            // A tab's look changes with the pointer over the whole strip:
            // its close mark shows on the one under it.
            Target::Tab(_) | Target::TabClose(_) | Target::NewTab => {
                self.tabs.as_ref().map(|strip| strip.area)
            }
            Target::Actions
            | Target::Back
            | Target::Forward
            | Target::Up
            | Target::Refresh
            | Target::NewFolder
            | Target::NewFile
            | Target::Archive
            | Target::HiddenToggle
            | Target::ViewButton(_) => self.toolbar.target_rect(target),
            Target::PathField => Some(self.toolbar.path),
            Target::FilterField => Some(self.toolbar.filter),
            Target::CancelTransfer => Some(self.status.cancel),
            Target::NetworkRetry => Some(self.status.retry),
            Target::InspectHolders(_) => Some(self.status.holders),
            Target::Place(role) => sidebar(
                self.sidebar
                    .folders
                    .as_ref()?
                    .rows
                    .iter()
                    .find(|row| row.depth == 0 && row.id.0 == role)?
                    .area,
            ),
            Target::PlacesRetry => sidebar(self.sidebar.places_retry),
            Target::Pinned(id) => {
                sidebar(self.sidebar.pinned.iter().find(|row| row.id == id)?.area)
            }
            Target::Folder(index, _) => {
                let loaded = self
                    .sidebar
                    .folder_indices
                    .iter()
                    .position(|row| *row == index)?;
                sidebar(self.sidebar.folders.as_ref()?.rows.get(loaded)?.area)
            }
            Target::NetworkManager => sidebar(self.sidebar.network_heading),
            Target::NetworkAdd => sidebar(self.sidebar.network_add),
            Target::NetworkLocation(index) | Target::NetworkDisconnect(index) => {
                sidebar(self.sidebar.network.get(index)?.area)
            }
            Target::DevicePreferences => sidebar(self.sidebar.device_preferences),
            Target::Transfer(index)
            | Target::TransferImport(index)
            | Target::TransferDisconnect(index) => sidebar(self.sidebar.transfers.get(index)?.area),
            Target::Volume(index)
            | Target::VolumeAction(index)
            | Target::VolumeSecondary(index) => sidebar(self.sidebar.volumes.get(index)?.area),
            Target::Scrollbar
            | Target::SidebarScrollbar
            | Target::Divider
            | Target::PinnedGap(_)
            | Target::Network(_)
            | Target::DialogAutoLock
            | Target::DialogField
            | Target::DialogButton(_)
            | Target::DialogRow(_)
            | Target::DialogCheckbox
            | Target::PermissionBit(_)
            | Target::ArchiveFormat(_)
            | Target::ContextMenu(_) => None,
        }?;
        // An edge drawn round a hovered box is drawn on it, and one pixel
        // round it covers whatever of that edge is smoothed outwards.
        Some(if area.is_empty() {
            area
        } else {
            area.inset(-1)
        })
    }
}

pub const WINDOW_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn compute(app: &App) -> Layout {
    let window = app.area();
    let (toolbar_area, split, status_area) = bands(app);

    let mut layout = Layout {
        window,
        toolbar: toolbar(app, toolbar_area),
        tabs: tab_strip(app),
        split,
        sidebar: sidebar(app, split.first),
        list: list(app, split.second),
        status: status(app, status_area),
        context_menu: None,
        dialog: None,
        rename: None,
    };
    layout.rename = app
        .rename_path()
        .and_then(|path| name_in(app, &layout.list, path));
    layout.context_menu = app
        .context_menu
        .as_ref()
        .map(|menu| context_menu(app, menu));
    layout.dialog = dialog_of(app);
    layout
}

pub const CONTEXT_MENU_DEFINITION: WidgetSource = widget_source!(Definition);

/// Where menus may stand. The window draws its command toolbar over whatever
/// the browser paints, so a menu keeps below it and scrolls when it is taller.
pub(crate) fn menu_area(app: &App) -> Rect {
    app.area().split_top(theme::toolbar_height()).1
}

fn context_menu(app: &App, menu: &crate::app::ContextMenu) -> ContextMenu {
    let rows = app.menu();
    let placed = app.menu_view.layout(
        &rows,
        crate::menu::Anchor::Point(menu.at.0, menu.at.1),
        menu_area(app),
        &app.text,
        &crate::menu::MenuStyle::standard(),
    );
    ContextMenu { rows, placed }
}

pub const TOOLBAR_DEFINITION: WidgetSource = widget_source!(Definition);

fn toolbar_inner(area: Rect) -> Rect {
    area.inset_xy(
        theme::role_padding(),
        ((area.height - theme::button_height()) / 2).max(0),
    )
}

fn search_active(app: &App) -> bool {
    app.searching() || !app.filter.is_empty() || app.focus == crate::app::Focus::Filter
}

/// Computes command strip width inside `inner`, capping it so path/search keep their minimums and
/// folding overflow into the More button.
fn command_width(app: &App, table: &crate::commands::Table<u32>, inner: Rect) -> i32 {
    let reserved = if search_active(app) {
        path_minimum_width() + theme::role_gap() + search_group_minimum() + theme::role_gap()
    } else {
        path_minimum_width() + theme::role_gap() + seeddesk_ui::appearance::metric(44)
    };
    table
        .toolbar_width(&app.text, true)
        .clamp(40, (inner.width - reserved).max(40))
}

/// Fast-path rect for [`Toolbar::commands`] without full window layout; queried by the window shell
/// on every pointer event.
pub fn command_strip(app: &App) -> Rect {
    let inner = toolbar_inner(bands(app).0);
    inner
        .split_left(command_width(app, &app.command_table(), inner))
        .0
}

pub fn split(app: &App) -> Split {
    bands(app).1
}

pub fn toolbar_of(app: &App) -> Toolbar {
    toolbar(app, bands(app).0)
}

fn name_in(app: &App, list: &List, path: &std::path::Path) -> Option<Rect> {
    let (cell, _) = list
        .rows
        .iter()
        .find(|(_, index)| app.row(*index).is_some_and(|entry| entry.path == path))?;
    let label = list.label(*cell).intersect(list.body);
    (!label.is_empty()).then_some(label)
}

pub(crate) fn visible_name(app: &App, path: &std::path::Path) -> Option<Rect> {
    name_in(app, &list(app, regions(app).2), path)
}

pub(crate) fn rename_of(app: &App) -> Option<Rect> {
    visible_name(app, app.rename_path()?)
}

pub fn dialog_of(app: &App) -> Option<Dialog> {
    let view = DialogView::of(app, false)?;
    let frame = crate::dialog::layout(
        app.area(),
        &app.text,
        &view.spec(app),
        &crate::dialog::DialogStyle::standard(),
    );
    Some(match view.dialog.kind {
        crate::app::DialogKind::Properties => Dialog {
            permissions: app
                .properties_show_access()
                .then(|| permission_grid(frame.content, &app.text)),
            frame,
            ..Dialog::default()
        },
        crate::app::DialogKind::VolumeHolders => Dialog {
            frame,
            ..Dialog::default()
        },
        _ => dialog_controls(view.dialog, frame),
    })
}

fn toolbar(app: &App, area: Rect) -> Toolbar {
    let inner = toolbar_inner(area);
    let table = app.command_table();
    let (commands, rest) = inner.split_left(command_width(app, &table, inner));
    let (_, rest) = rest.split_left(theme::role_gap());
    let max_search = (rest.width - path_minimum_width() - theme::role_gap()).max(0);
    let active = search_active(app);
    let desired_search = if active {
        (rest.width / 3).clamp(search_group_minimum(), seeddesk_ui::appearance::metric(300))
    } else if rest.width >= seeddesk_ui::appearance::metric(360) {
        (rest.width / 3).clamp(
            seeddesk_ui::appearance::metric(112),
            seeddesk_ui::appearance::metric(260),
        )
    } else {
        rest.width / 4
    };
    let search_group_width = desired_search.min(max_search);
    let min_box = if active {
        seeddesk_ui::appearance::metric(48)
    } else {
        seeddesk_ui::appearance::metric(32)
    };
    let (path, search_group) = if search_group_width >= min_box {
        let (left, right) = rest.split_right(search_group_width);
        let (path, _) = left.split_right(theme::role_gap());
        (path, right)
    } else {
        (rest, Rect::EMPTY)
    };
    let toggle_side = theme::button_height();
    let (filter, search_contents) = if search_group.width
        >= toggle_side + search_toggle_gap() + seeddesk_ui::appearance::metric(48)
    {
        let (box_area, toggle) = search_group.split_right(toggle_side);
        let (box_area, _) = box_area.split_right(search_toggle_gap());
        (box_area, toggle)
    } else {
        (search_group, Rect::EMPTY)
    };
    let search = crate::find_bar::lay_out_box(filter, !app.filter.is_empty());
    let buttons = table.toolbar_with(commands, &app.text, true).buttons;
    let (crumbs, crumbs_left_out) = if app.focus == crate::app::Focus::Path {
        (Vec::new(), None)
    } else {
        crumbs(app, path)
    };
    Toolbar {
        commands,
        buttons,
        area,
        path,
        filter,
        search,
        search_contents,
        crumbs,
        crumbs_left_out,
    }
}

pub const CRUMBS_DEFINITION: WidgetSource = widget_source!(Definition);

/// What stands where steps of the trail were left out.
pub const CRUMBS_LEFT_OUT: &str = "…";

/// Lays out path breadcrumbs; when too wide, preserves the root and trailing directory steps while
/// eliding intermediate steps after the root, in whose place the second answer stands.
fn crumbs(app: &App, area: Rect) -> (Vec<(Rect, PathBuf, String)>, Option<Rect>) {
    if app.in_trash() {
        let trash = (
            area,
            PathBuf::from(crate::trash::VIEW),
            ui::text("Trash").into(),
        );
        return (vec![trash], None);
    }
    let trail = files::breadcrumbs(&app.directory);
    let inner = area.inset_xy(4, 0);
    if inner.is_empty() {
        return (Vec::new(), None);
    }
    // Each step is drawn as its name plus a separator; the width one needs is
    // decided by the painter's own measurement, which the layout is given.
    let widths: Vec<i32> = trail
        .iter()
        .map(|(name, _)| app.crumb_width(name))
        .collect();
    let total: i32 = widths.iter().sum();
    let mut dropped = 0;
    let left_out_width = app.crumb_width(CRUMBS_LEFT_OUT);
    if total > inner.width && trail.len() > 2 {
        let mut kept = total + left_out_width;
        while dropped + 2 < trail.len() && kept > inner.width {
            dropped += 1;
            kept -= widths[dropped];
        }
    }
    let mut placed = Vec::new();
    let mut left_out = None;
    let mut x = inner.x;
    for (index, (name, path)) in trail.iter().enumerate() {
        if index > 0 && index <= dropped {
            if index == 1 {
                let width = left_out_width.min((inner.right() - x).max(0));
                left_out = Some(Rect::new(x, inner.y, width, inner.height));
                x += width;
            }
            continue;
        }
        let width = widths[index].min((inner.right() - x).max(0));
        if width <= 0 {
            break;
        }
        placed.push((
            Rect::new(x, inner.y, width, inner.height),
            path.clone(),
            name.clone(),
        ));
        x += width;
    }
    (placed, left_out.filter(|area| !area.is_empty()))
}

pub const SIDEBAR_DEFINITION: WidgetSource = widget_source!(Definition);

/// How tall one two-line sidebar row — a volume, or a saved network
/// location — stands.
fn sidebar_detail_row_height() -> i32 {
    theme::sidebar_row_height() + seeddesk_ui::appearance::metric(14)
}

/// Returns unclipped total sidebar height; because sidebar items never wrap, scrollbar narrowing
/// does not change height, enabling single-pass layout.
fn sidebar_content_height(app: &App) -> Result<usize, &'static str> {
    let style = app.folder_style();
    let tree = app.folder_tree.content_height(&style)?;
    let heading = u64::try_from(theme::sidebar_heading_height()).unwrap_or(0);
    let row = u64::try_from(theme::sidebar_row_height()).unwrap_or(0);
    let detail = u64::try_from(sidebar_detail_row_height()).unwrap_or(0);
    let gap = u64::try_from(theme::role_gap()).unwrap_or(0);
    let height = tree
        .checked_add(heading * 2 + row + if app.places_line() { row } else { 0 })
        .and_then(|n| {
            if !app.pinned_section() {
                return Some(n);
            }
            let rows = (app.pins().len() as u64).max(1);
            n.checked_add(heading)?.checked_add(rows.checked_mul(row)?)
        })
        .and_then(|n| n.checked_add((app.network.connections.len() as u64).checked_mul(detail)?))
        .and_then(|n| n.checked_add(gap * 2 + heading * 2 + row))
        .and_then(|n| n.checked_add((app.remote.rows.len() as u64).checked_mul(detail + row * 2)?))
        .and_then(|n| {
            n.checked_add(if app.volumes.is_empty() {
                row
            } else {
                (app.volumes.len() as u64).checked_mul(detail)?
            })
        })
        .ok_or(ui::text("The sidebar is too tall for this machine"))?;
    usize::try_from(height).map_err(|_| ui::text("The sidebar is too tall for this machine"))
}

/// Returns the sidebar's scrollable pixel extent and viewport height, shared by wheel input,
/// scrollbar, and layout so short windows scroll instead of dropping rows.
pub fn sidebar_extent(app: &App) -> Extent {
    let area = regions(app).1;
    let column = sidebar_column(area);
    Extent::new(
        sidebar_content_height(app).unwrap_or(0),
        column.height.max(0) as usize,
    )
}

fn sidebar_column(area: Rect) -> Rect {
    let (above, _) = area.split_bottom(sidebar_band_height(area));
    above.inset_xy(0, 4)
}

fn sidebar_band_height(area: Rect) -> i32 {
    // Reserve space band height even while pending/unavailable so scroll extent doesn't jump.
    space_band_height().min(area.height / 3)
}

fn sidebar(app: &App, area: Rect) -> Sidebar {
    let mut sidebar = Sidebar {
        area,
        ..Sidebar::default()
    };
    // The band at the foot is taken out first: how full the disk is stays put
    // however many places and volumes there are above it.
    let (_, band) = area.split_bottom(sidebar_band_height(area));
    sidebar.space = space_band(
        band,
        app.space
            .as_ref()
            .map_or(0.0, crate::devices::Space::used_fraction),
    );
    let column = sidebar_column(area);
    if column.height <= 0 || column.width <= 0 {
        return sidebar;
    }
    let content_height = match sidebar_content_height(app) {
        Ok(height) => height,
        Err(error) => {
            sidebar.folder_error = Some(error);
            return sidebar;
        }
    };
    let extent = Extent::new(content_height, column.height.max(0) as usize);
    let offset = app.sidebar_scroll.within(extent) as u64;
    // The bar's room is kept whether or not the sidebar scrolls, so that no button moves when a
    // folder is opened above it or a drive is plugged in.
    let (rows, scrollbar) = column.split_right(theme::role_scrollbar_width());
    sidebar.content = rows;
    if extent.scrolls() {
        sidebar.bar = app.sidebar_scroll.bar(scrollbar, extent).inset(2);
    }

    // Use i128 for unbounded natural y positions so huge trees don't overflow before viewport
    // clipping.
    let mut top = i128::from(rows.y) - i128::from(offset);
    let mut take = |amount: u64| {
        let y = top;
        top += i128::from(amount);
        if y < i128::from(i32::MIN)
            || y + i128::from(amount) > i128::from(i32::MAX)
            || amount > i32::MAX as u64
        {
            return Rect::EMPTY;
        }
        Rect::new(rows.x, y as i32, rows.width, amount as i32)
    };
    sidebar.places_heading = take(theme::sidebar_heading_height().max(0) as u64);
    let style = app.folder_style();
    let tree_height = match app.folder_tree.content_height(&style) {
        Ok(height) => height,
        Err(error) => {
            sidebar.folder_error = Some(error);
            return sidebar;
        }
    };
    let tree_top =
        i128::from(rows.y) + i128::from(theme::sidebar_heading_height()) - i128::from(offset);
    take(tree_height);
    let visible_top = tree_top.max(i128::from(rows.y));
    let visible_bottom = (tree_top + i128::from(tree_height)).min(i128::from(rows.bottom()));
    let view = if visible_bottom > visible_top {
        Rect::new(
            rows.x,
            visible_top as i32,
            rows.width,
            (visible_bottom - visible_top) as i32,
        )
    } else {
        Rect::EMPTY
    };
    match app
        .folder_tree
        .layout_window(view, visible_top.saturating_sub(tree_top) as u64, &style)
    {
        Ok(window) => {
            sidebar.places = app
                .places
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    window
                        .layout
                        .rows
                        .iter()
                        .find(|r| {
                            r.depth == 0 && Some(r.id.0) == app.place_role(i) && r.id.1 == p.path
                        })
                        .map_or(Rect::EMPTY, |r| r.area)
                })
                .collect();
            sidebar.folder_indices = window.indices;
            sidebar.folders = Some(window.layout);
        }
        Err(error) => sidebar.folder_error = Some(error),
    }
    if app.places_checking() {
        let checking = ui::text("Checking…");
        sidebar.places_checking = sidebar
            .places_heading
            .inset_xy(theme::role_padding() + 4, 0)
            .split_right(app.chip_width(checking))
            .1;
    }
    if app.places_line() {
        let row = take(theme::sidebar_row_height().max(0) as u64);
        sidebar.places_line = row;
        if app.places_trouble().is_some() {
            let inner = row.inset_xy(theme::role_padding(), 0);
            let (_, retry) = inner.split_right(app.chip_width(ui::text("Retry")));
            sidebar.places_retry = centred_chip(retry);
        }
    }
    if app.pinned_section() {
        sidebar.pinned_heading = take(theme::sidebar_heading_height().max(0) as u64);
        for pin in app.pins() {
            let row = take(theme::sidebar_row_height().max(0) as u64);
            // Its name stands under the names of the places above.
            let (_, label) = row.split_left(style.indent.max(0));
            let (label, missing) = if app.pin_available(pin) {
                (label, Rect::EMPTY)
            } else {
                let words = ui::text("Unavailable");
                let wide = app.text.measure(words, theme::small_text_size());
                let (label, _) = label.split_right(theme::role_padding());
                let (label, missing) = label.split_right(wide);
                (label.split_right(theme::role_gap()).0, missing)
            };
            sidebar.pinned.push(PinnedRow {
                id: pin.id,
                area: row,
                label,
                missing,
            });
        }
        if app.pins().is_empty() {
            sidebar.pinned_hint = take(theme::sidebar_row_height().max(0) as u64);
        }
    }
    sidebar.network_heading = take((theme::sidebar_heading_height()).max(0) as u64);
    sidebar.network_add = take((theme::sidebar_row_height()).max(0) as u64);
    for connection in &app.network.connections {
        let row = take((sidebar_detail_row_height()).max(0) as u64);
        let (mark, inner) = sidebar_row_head(row);
        let action_width =
            crate::network::sidebar_action(connection).map_or(0, |label| app.chip_width(label));
        let (text, action) = split_right_chip(inner, action_width);
        let (title, detail) = text.split_top(text.height * 3 / 5);
        sidebar.network.push(NetworkRow {
            area: row,
            title,
            detail,
            action,
            mark,
        });
    }
    take((theme::role_gap()).max(0) as u64);
    sidebar.transfers_heading = take((theme::sidebar_heading_height()).max(0) as u64);
    sidebar.transfers_status = take((theme::sidebar_row_height()).max(0) as u64);
    for (index, device) in app.remote.rows.iter().enumerate() {
        let row =
            take((sidebar_detail_row_height() + theme::sidebar_row_height() * 2).max(0) as u64);
        let inner = row.inset_xy(theme::role_padding(), 2);
        let (words, controls) = inner.split_top(sidebar_detail_row_height() - 4);
        let (title, detail) = words.split_top(words.height * 3 / 5);
        let (top, bottom) = controls.split_top(theme::sidebar_row_height());
        let primary = app.transfer_label(index);
        let (action, rest) = top.split_left(primary.map_or(0, |s| app.chip_width(ui::text(s))));
        let (_, rest) = rest.split_left(4);
        let import = if device.can_import() && primary != Some("Import") {
            centred_chip(rest.split_left(app.chip_width(ui::text("Import"))).0)
        } else {
            Rect::EMPTY
        };
        let disconnect = if device.can_disconnect() {
            centred_chip(bottom.split_left(app.chip_width(ui::text("Disconnect"))).0)
        } else {
            Rect::EMPTY
        };
        sidebar.transfers.push(TransferRow {
            area: row,
            title,
            detail,
            action: if primary.is_some() {
                centred_chip(action)
            } else {
                Rect::EMPTY
            },
            import,
            disconnect,
        });
    }
    take((theme::role_gap()).max(0) as u64);
    sidebar.volumes_heading = take((theme::sidebar_heading_height()).max(0) as u64);
    sidebar.device_preferences = sidebar.volumes_heading;
    if app.volumes.is_empty() {
        sidebar.volumes_empty = take((theme::sidebar_row_height()).max(0) as u64);
        return sidebar;
    }

    for volume in &app.volumes {
        let row = take((sidebar_detail_row_height()).max(0) as u64);
        let (mark, inner) = sidebar_row_head(row);
        let secondary_width = app
            .removal_room(volume)
            .map_or(0, |label| app.chip_width(label));
        let (inner, secondary) = split_right_chip(inner, secondary_width);
        // Reserves action-button width during active volume operations (where the spinner renders)
        // so rows do not reflow under the pointer; read-only and whole-drive rows reclaim it for
        // the name.
        let action_width = app
            .volume_action_room(volume)
            .map_or(0, |label| app.chip_width(label));
        let (text, action) = split_right_chip(inner, action_width);
        let (title, detail) = text.split_top(text.height * 3 / 5);
        sidebar.volumes.push(VolumeRow {
            available: app.device_row_available(volume),
            area: row,
            title,
            detail,
            action,
            secondary,
            mark,
        });
    }
    sidebar
}

fn sidebar_row_head(row: Rect) -> (Rect, Rect) {
    let (mark, inner) = row.inset_xy(theme::role_padding(), 2).split_left(10);
    (Rect::new(mark.x + 1, mark.centre_y() - 3, 6, 6), inner)
}

fn split_right_chip(area: Rect, width: i32) -> (Rect, Rect) {
    if width <= 0 {
        return (area, Rect::EMPTY);
    }
    let (rest, chip) = area.split_right(width);
    let (rest, _) = rest.split_right(4);
    (rest, centred_chip(chip))
}

pub const SPACE_DEFINITION: WidgetSource = widget_source!(Definition);

fn space_band(area: Rect, used: f64) -> SpaceBand {
    if area.is_empty() {
        return SpaceBand::default();
    }
    let inner = area.inset_xy(theme::role_padding() + 4, 4);
    let metric = seeddesk_ui::appearance::metric;
    let (mount, rest) = inner.split_top(metric(16));
    let (meter, detail) = rest.split_top(metric(8));
    let meter = Rect::new(meter.x, meter.y + metric(2), meter.width, metric(6));
    let filled = (f64::from(meter.width) * used.clamp(0.0, 1.0)).round();
    SpaceBand {
        area,
        mount,
        meter,
        used: Rect::new(meter.x, meter.y, filled as i32, meter.height),
        detail,
    }
}

pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

fn status(app: &App, area: Rect) -> Status {
    // While the bar has something of its own to say, the count of what is in
    // the folder gives way to it and keeps only what it needs at the far end.
    let summary = app.summary();
    let message = crate::paint::status_message_or(app, || summary.clone());
    let line = if message.text == summary {
        Line::new(message)
    } else {
        Line::new(message).detail(Words::quiet(summary))
    };
    let work = app
        .busy
        .as_ref()
        .map(|_| match app.busy_progress {
            Some(percent) => Work::Counted(percent),
            None => Work::Uncounted(app.spinner_phase()),
        })
        .or_else(|| {
            app.search_running()
                .then(|| Work::Uncounted(app.spinner_phase()))
        });
    let retry_width = if app.network.hidden_failure().is_some() {
        seeddesk_ui::appearance::metric(88).max(app.label_button_width(ui::text("Retry")))
    } else {
        0
    };
    let holders_target = app.holder_offer_target();
    let holders_width = if holders_target.is_some() {
        seeddesk_ui::appearance::metric(88).max(app.label_button_width(ui::text("holders.offer")))
    } else {
        0
    };
    // The button keeps one width whatever is stopping, so the line beside it
    // does not change its length with the kind of work.
    let line = line.work(work).keep(
        (if app.transfer_active {
            seeddesk_ui::appearance::metric(100).max(crate::paint::stop_room(app))
        } else {
            0
        }) + retry_width
            + holders_width,
    );
    let line = status_line::lay_out(&app.text, area, line, &status_line::Style::standard());
    let (kept, holders_area) = line.kept.split_right(holders_width);
    let (cancel_area, retry_area) = kept.split_right(retry_width);
    let inset_when = |on: bool, rect: Rect| if on { rect.inset_xy(4, 2) } else { Rect::EMPTY };
    Status {
        line,
        cancel: inset_when(app.transfer_active, cancel_area),
        retry: inset_when(retry_width > 0, retry_area),
        holders: inset_when(holders_width > 0, holders_area),
        holders_target,
    }
}

fn centred_chip(area: Rect) -> Rect {
    if area.is_empty() {
        return Rect::EMPTY;
    }
    let height = seeddesk_ui::appearance::metric(20).min(area.height);
    Rect::new(area.x, area.centre_y() - height / 2, area.width, height)
}

pub const LIST_DEFINITION: WidgetSource = widget_source!(Definition);

fn list(app: &App, area: Rect) -> List {
    let active = active_columns(app);
    let columns = columns(app, area);
    let table = lay_out_table(app, area, &columns);
    let rows = table
        .drawn()
        .map(|index| (table.row(index), index))
        .collect();
    let (location, size, modified) = if active.len() == 4 {
        (table.column(1), table.column(2), table.column(3))
    } else {
        (Rect::EMPTY, table.column(1), table.column(2))
    };
    List {
        area,
        view: app.view,
        body: table.body,
        rows,
        name: table.column(0),
        location,
        size,
        modified,
        active_columns: active,
        columns,
        table,
    }
}

pub const DIALOG_DEFINITION: WidgetSource = widget_source!(Definition);

/// Chooser dialog sizing (`560` width for side-by-side program name and description, sized for ~12
/// rows where window height allows with a minimum floor).
fn chooser_dialog_width() -> i32 {
    seeddesk_ui::appearance::metric(560)
}
pub fn chooser_row_height() -> i32 {
    theme::row_height()
}
const CHOOSER_MIN_ROWS: i32 = 3;
const CHOOSER_MAX_ROWS: i32 = 12;
pub fn chooser_checkbox_size() -> i32 {
    crate::controls::check_box_side(chooser_checkbox_height())
}
fn chooser_checkbox_height() -> i32 {
    seeddesk_ui::appearance::metric(24)
}
fn dialog_field_height() -> i32 {
    theme::field_height()
}

pub fn chooser_rows(list: Rect) -> usize {
    usize::try_from(list.height / chooser_row_height())
        .unwrap_or(0)
        .max(1)
}

/// Builds dialog buttons: normally primary/danger on confirm; when
/// [`crate::app::Dialog::enter_cancels`] is set, Cancel becomes primary and confirm is plain.
pub fn dialog_answers(dialog: &crate::app::Dialog) -> Vec<crate::dialog::Button<'_>> {
    let confirm = dialog.confirm_index();
    let enter = if dialog.conflict().is_some() {
        // Skipping, which changes nothing, is what the keys start on.
        Some(1)
    } else if dialog.enter_cancels {
        (!dialog.cancel.is_empty()).then_some(0)
    } else {
        confirm
    };
    dialog
        .buttons()
        .into_iter()
        .enumerate()
        .map(|(index, label)| {
            crate::dialog::Button::new(
                label,
                dialog.settings_choices.get(index).map_or_else(
                    || match (
                        Some(index) == enter,
                        dialog.danger && Some(index) == confirm,
                    ) {
                        (false, _) => crate::controls::Look::Plain,
                        (true, true) => crate::controls::Look::Danger,
                        (true, false) => crate::controls::Look::Primary,
                    },
                    |choice| choice.look,
                ),
            )
            .enabled(if let Some(question) = dialog.conflict() {
                // Stopping stands in front of the answers.
                index
                    .checked_sub(1)
                    .and_then(|at| question.choices().get(at).copied())
                    .is_none_or(|choice| question.conflict.allows(choice))
            } else {
                !dialog.busy()
                    || (Some(index) != confirm
                        && !(dialog.kind == crate::app::DialogKind::NetworkClose
                            && Some(index) == dialog.alternative_index()))
            })
        })
        .collect()
}

/// Dialog inventory and paint use the same pointer availability, including
/// the short guard after an exceptional complaint moves its controls.
pub fn guarded_dialog_answers(app: &App) -> Vec<crate::dialog::Button<'_>> {
    let Some(dialog) = app.dialog.as_ref() else {
        return Vec::new();
    };
    let mut answers = dialog_answers(dialog);
    for (index, answer) in answers.iter_mut().enumerate() {
        answer.enabled &= app.dialog_control_enabled(Target::DialogButton(index));
    }
    answers
}

pub fn dialog_spec<'a>(
    dialog: &'a crate::app::Dialog,
    answers: &'a [crate::dialog::Button<'a>],
) -> crate::dialog::Spec<'a> {
    let content = if dialog.chooser.is_some() {
        let fixed = dialog_field_height()
            + theme::role_gap()
            + chooser_checkbox_height()
            + theme::role_gap();
        crate::dialog::Content::between(
            fixed + CHOOSER_MIN_ROWS * chooser_row_height(),
            fixed + CHOOSER_MAX_ROWS * chooser_row_height(),
        )
    } else if dialog.unlock_other.is_some() && labels_both_fields(dialog) {
        crate::dialog::Content::exactly(4 * dialog_field_height() + theme::role_gap())
    } else if dialog.unlock_other.is_some() {
        crate::dialog::Content::exactly(3 * dialog_field_height() + theme::role_gap())
    } else if dialog.makes_archive() {
        crate::dialog::Content::exactly(
            dialog_field_height() + theme::role_gap() + theme::button_height(),
        )
    } else if dialog.field.is_some() {
        crate::dialog::Content::exactly(dialog_field_height())
    } else if let crate::app::DialogKind::Look { picture, .. } = &dialog.kind {
        if picture.is_some() {
            crate::dialog::Content::between(look_minimum_height(), look_maximum_height())
        } else {
            // Words take their lines out of the same room a picture stands
            // in, so the answers keep their place from one file to the next
            // and while one is being read.
            let more = dialog.message.lines().count().saturating_sub(1);
            let words = i32::try_from(more)
                .unwrap_or(i32::MAX)
                .saturating_mul(crate::dialog::DialogStyle::standard().line_height);
            crate::dialog::Content::between(0, look_maximum_height().saturating_sub(words).max(0))
        }
    } else if dialog.apply_all_label().is_some() {
        crate::dialog::Content::exactly(chooser_checkbox_height())
    } else {
        crate::dialog::Content::NONE
    };
    crate::dialog::Spec::new(&dialog.title, &dialog.message, answers)
        .focused(dialog.focused_answer())
        .scrolled(dialog.message_scroll.offset())
        .scrollable()
        .complaint(dialog.complaint.as_deref())
        .content(content)
        .width(if dialog.chooser.is_some() || dialog.conflict().is_some() {
            chooser_dialog_width()
        } else if matches!(dialog.kind, crate::app::DialogKind::Look { .. }) {
            look_width()
        } else {
            crate::dialog::standard_width()
        })
}

/// How wide the larger look at one file is, and how tall its picture may
/// stand: as much of an ordinary window as a photograph is worth, and never
/// less than enough to tell what it shows.
fn look_width() -> i32 {
    seeddesk_ui::appearance::metric(720)
}
fn look_minimum_height() -> i32 {
    seeddesk_ui::appearance::metric(120)
}
fn look_maximum_height() -> i32 {
    seeddesk_ui::appearance::metric(540)
}

/// Where a look's picture is drawn inside its dialog's body: as large as it
/// fits, keeping its shape, and never more than twice its own size, so a
/// small picture is not blurred into a large one.
pub fn look_picture(content: Rect, picture: &crate::picture::Picture) -> Rect {
    let (width, height) = (picture.width().max(1), picture.height().max(1));
    let scale = (f64::from(content.width) / f64::from(width))
        .min(f64::from(content.height) / f64::from(height))
        .min(2.0);
    let fitted = |side: i32| ((f64::from(side) * scale).floor() as i32).max(1);
    Rect::centred_in(content, fitted(width), fitted(height))
}

/// Reserves 3 lines in the Properties dialog for status/failure messages across all states; longer
/// errors shift controls and trigger the [`crate::app::App::worker_event`] click guard.
const PERMISSION_REMARK_LINES: usize = 3;

fn permission_line() -> i32 {
    crate::dialog::DialogStyle::standard().line_height
}

/// How tall the band of access boxes is: current access, the special
/// bits given a second line, the grid's headings and three rows of boxes,
/// and what Apply would set.
fn permission_content_height() -> i32 {
    4 * permission_line() + 3 * theme::row_height() + 2 * theme::role_gap() + permission_line()
}

/// Shared dialog presentation data used by layout, painting, and inspection so
/// all three build the exact same [`crate::dialog::Spec`].
pub(crate) struct DialogView<'a> {
    pub dialog: &'a crate::app::Dialog,
    answers: Vec<crate::dialog::Button<'a>>,
    pub properties: Option<crate::app::PropertiesPresentation>,
    pub permissions: Option<crate::app::PermissionPresentation>,
    pub holders: Option<crate::app::HolderPresentation>,
}

impl<'a> DialogView<'a> {
    pub(crate) fn of(app: &'a App, guarded: bool) -> Option<Self> {
        let dialog = app.dialog.as_ref().filter(|_| !app.renaming())?;
        let answers = if guarded {
            guarded_dialog_answers(app)
        } else {
            dialog_answers(dialog)
        };
        let properties = (dialog.kind == crate::app::DialogKind::Properties)
            .then(|| app.properties_presentation());
        let permissions = (properties.is_some() && app.properties_show_access())
            .then(|| app.permission_presentation());
        let holders = (dialog.kind == crate::app::DialogKind::VolumeHolders)
            .then(|| app.holder_presentation());
        Some(Self {
            dialog,
            answers,
            properties,
            permissions,
            holders,
        })
    }

    pub(crate) fn spec(&self, app: &App) -> crate::dialog::Spec<'_> {
        match (&self.properties, &self.holders) {
            (Some(words), _) => {
                properties_spec(self.dialog, words, self.permissions.as_ref(), &self.answers)
            }
            (None, Some(words)) => holder_spec(app, self.dialog, words, &self.answers),
            (None, None) => dialog_spec(self.dialog, &self.answers),
        }
    }
}

/// What the Properties dialog says, laid out by the shared question: its
/// facts are the message, which scrolls, and the access boxes of a single
/// entry the band under it.
pub fn properties_spec<'a>(
    dialog: &'a crate::app::Dialog,
    words: &'a crate::app::PropertiesPresentation,
    access: Option<&'a crate::app::PermissionPresentation>,
    answers: &'a [crate::dialog::Button<'a>],
) -> crate::dialog::Spec<'a> {
    let spec = crate::dialog::Spec::new(&dialog.title, &words.message, answers)
        .focused(dialog.focused_answer())
        .scrolled(dialog.message_scroll.offset())
        .scrollable()
        .of_values()
        .width(properties_width());
    match access {
        Some(access) => spec
            .steady(PERMISSION_REMARK_LINES)
            .note(words.note.as_deref().or(access.note.as_deref()))
            .complaint(access.complaint.as_deref())
            .content(crate::dialog::Content::exactly(permission_content_height())),
        None => spec.steady(1).note(words.note.as_deref()),
    }
}

fn properties_width() -> i32 {
    crate::dialog::standard_width() * 4 / 3
}

/// Where the facts, headings and boxes stand inside `content`. A window too
/// short for all of it cuts the band, and a box cut away is not pressable.
fn permission_grid(content: Rect, text: &crate::text::Text) -> PermissionGrid {
    let line = permission_line();
    let mut rest = content;
    let mut facts = [Rect::EMPTY; 2];
    for (index, fact) in facts.iter_mut().enumerate() {
        let (taken, left) = rest.split_top(if index == 1 { 2 * line } else { line });
        *fact = taken;
        rest = left;
    }
    let (_, rest) = rest.split_top(theme::role_gap());
    let (header, rest) = rest.split_top(line);
    let (grid, rest) = rest.split_top(3 * theme::row_height());
    let (_, rest) = rest.split_top(theme::role_gap());
    let (draft, _) = rest.split_top(line);
    // The row headings take what the longest of them needs, and never so
    // much that the boxes have no room.
    let headings = crate::app::PERMISSION_CLASSES
        .iter()
        .map(|key| text.measure(ui::text(key), theme::text_size()))
        .max()
        .unwrap_or(0)
        + theme::role_gap();
    let headings = headings.min(content.width / 3);
    let column = (content.width - headings).max(0) / 3;
    let column_at = |index: i32| {
        Rect::new(
            content.x + headings + index * column,
            0,
            if index == 2 {
                content.right() - (content.x + headings + 2 * column)
            } else {
                column
            },
            0,
        )
    };
    let columns = [0, 1, 2].map(|index| {
        let across = column_at(index);
        Rect::new(across.x, header.y, across.width, header.height)
    });
    let row_at = |index: i32| {
        Rect::new(
            content.x,
            grid.y + index * theme::row_height(),
            content.width,
            theme::row_height(),
        )
        .intersect(grid)
    };
    let classes = [0, 1, 2].map(|index| {
        let row = row_at(index);
        Rect::new(row.x, row.y, headings, row.height)
    });
    let cells = crate::app::PERMISSION_BITS
        .iter()
        .enumerate()
        .map(|(place, bit)| {
            let row = row_at(place as i32 / 3);
            let across = column_at(place as i32 % 3);
            (Rect::new(across.x, row.y, across.width, row.height), *bit)
        })
        .filter(|(area, _)| !area.is_empty())
        .collect();
    PermissionGrid {
        facts,
        columns,
        classes,
        cells,
        draft,
    }
}

/// How many lines what a holders search found has room for before the panel
/// grows: a search that answers with fewer leaves the answers where they were.
const HOLDER_LINES: i32 = 12;

/// What the holders dialog says, laid out by the shared question. Its message
/// is what was found, and the band under it pads the panel to a steady height
/// so that the answer arriving does not move Stop and Close.
pub fn holder_spec<'a>(
    app: &App,
    dialog: &'a crate::app::Dialog,
    words: &'a crate::app::HolderPresentation,
    answers: &'a [crate::dialog::Button<'a>],
) -> crate::dialog::Spec<'a> {
    let style = crate::dialog::DialogStyle::standard();
    let width =
        crate::dialog::content_width(app.area(), crate::dialog::standard_width(), &style) - 16;
    let lines = crate::text::wrap(&app.text, &words.message, width.max(1), style.text_size).len();
    let lines = i32::try_from(lines).unwrap_or(HOLDER_LINES);
    // Never nothing, so the gap above the band stays when the band is spent.
    let pad = ((HOLDER_LINES - lines) * style.line_height).max(1);
    crate::dialog::Spec::new(&dialog.title, &words.message, answers)
        .focused(dialog.settings_focused)
        .scrolled(dialog.message_scroll.offset())
        .scrollable()
        .note(words.note.as_deref())
        .complaint(words.complaint.as_deref())
        .steady(3)
        .content(crate::dialog::Content::exactly(pad))
}

/// Whether a two-field dialog says over each field what it is for. A bulk
/// rename does: what to find and what to put in its place are two different
/// things to type, and neither is the question the message asks.
fn labels_both_fields(dialog: &crate::app::Dialog) -> bool {
    matches!(dialog.kind, crate::app::DialogKind::RenameMany { .. })
}

/// A dialog's tick box and its words, across `row`.
fn check_row(row: Rect) -> (Rect, Rect) {
    let (box_area, label) = row.split_left(chooser_checkbox_height());
    let checkbox = Rect::new(
        box_area.x,
        box_area.y + (box_area.height - chooser_checkbox_size()) / 2,
        chooser_checkbox_size(),
        chooser_checkbox_size(),
    );
    (checkbox, label.inset_xy(theme::role_gap() / 2, 0))
}

fn dialog_controls(dialog: &crate::app::Dialog, frame: crate::dialog::Placed) -> Dialog {
    let content = frame.content;
    if dialog.unlock_other.is_some() {
        let (field_label, content) = if labels_both_fields(dialog) {
            content.split_top(dialog_field_height())
        } else {
            (Rect::EMPTY, content)
        };
        let (field, below) = content.split_top(dialog_field_height());
        let (_, below) = below.split_top(theme::role_gap());
        let (auto_lock_label, auto_lock) = below.split_top(dialog_field_height());
        return Dialog {
            field,
            field_label,
            auto_lock,
            auto_lock_label,
            frame,
            ..Dialog::default()
        };
    }
    if dialog.makes_archive() {
        let (field, below) = content.split_top(dialog_field_height());
        let (_, below) = below.split_top(theme::role_gap());
        let (formats_area, _) = below.split_top(theme::button_height());
        return Dialog {
            field,
            formats: crate::choice::segments(formats_area, crate::archive::CREATION_PRESETS.len()),
            formats_area,
            frame,
            ..Dialog::default()
        };
    }
    if dialog.apply_all_label().is_some() {
        let (checkbox, checkbox_label) = check_row(content);
        return Dialog {
            checkbox,
            checkbox_label,
            frame,
            ..Dialog::default()
        };
    }
    let Some(chooser) = dialog.chooser.as_ref() else {
        return Dialog {
            field: if dialog.field.is_some() {
                content
            } else {
                Rect::EMPTY
            },
            frame,
            ..Dialog::default()
        };
    };
    let (field, below) = content.split_top(dialog_field_height());
    let (_, below) = below.split_top(theme::role_gap());
    let (list, checkbox_area) = below.split_bottom(chooser_checkbox_height() + theme::role_gap());
    let (_, checkbox_row) = checkbox_area.split_top(theme::role_gap());
    let (checkbox, checkbox_label) = check_row(checkbox_row);
    let fits = chooser_rows(list);
    let first = chooser.scroll.within(chooser.extent(fits));
    let mut rows = Vec::with_capacity(fits);
    for slot in 0..fits {
        let index = first + slot;
        if index >= chooser.shown.len() {
            break;
        }
        rows.push((
            Rect::new(
                list.x,
                list.y + i32::try_from(slot).unwrap_or(0) * chooser_row_height(),
                list.width,
                chooser_row_height(),
            ),
            index,
        ));
    }
    Dialog {
        frame,
        field,
        list,
        rows,
        checkbox,
        checkbox_label,
        permissions: None,
        ..Dialog::default()
    }
}

/// How tall the strip of tabs stands: nothing while the window has one tab,
/// so a window that never opens a second looks as it always has.
pub(crate) fn tabs_height(app: &App) -> i32 {
    if app.tab_count() > 1 {
        theme::button_height() + seeddesk_ui::appearance::metric(8)
    } else {
        0
    }
}

pub fn tab_style() -> crate::tabs::TabStyle {
    crate::tabs::TabStyle::document()
}

pub const TABS_DEFINITION: WidgetSource = widget_source!(Definition);

fn tab_strip(app: &App) -> Option<crate::tabs::TabStrip> {
    if app.tab_count() < 2 {
        return None;
    }
    let area = Rect::new(
        app.area().x,
        app.area().y + theme::toolbar_height(),
        app.width,
        tabs_height(app),
    );
    let titles = app.tab_titles();
    Some(crate::tabs::lay_out(
        &app.text,
        area,
        &app.strip_tabs(&titles),
        &tab_style(),
        crate::tabs::Placement {
            new_tab: true,
            scroll: app.tabs.scroll,
            ..crate::tabs::Placement::default()
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::{columns_of, entries, figure_minimum, headings, style, List};
    use crate::geom::Rect;
    use crate::scroll_view::ScrollView;
    use crate::table::{self, Table};
    use crate::text::Text;
    use crate::theme;
    use crate::views::View;

    #[test]
    fn retained_valid_theme_keeps_open_with_layout_and_completion_at_checked_text_sizes() {
        use crate::app::{App, ContextMenu, ContextMenuAction, MenuAbout, Request};
        use crate::keys::Key;
        use crate::open_with::{Opened, Program, ProgramKind, Programs};
        use seeddesk_ui::appearance::{
            self,
            theme::{Published, Theme},
        };

        fn begin_query(app: &mut App, path: &std::path::Path) -> u64 {
            let index = app.rows().position(|entry| entry.path == path).unwrap();
            app.context_menu = Some(ContextMenu {
                about: MenuAbout::Entry(index),
                at: (0, 0),
                selected: None,
            });
            app.activate(
                super::Target::ContextMenu(ContextMenuAction::OpenWith),
                false,
            );
            let requests = app.take_requests();
            let [Request::OpenWithProgramsOwned {
                request,
                path: asked,
            }] = requests.as_slice()
            else {
                panic!("one owned Open With query, got {requests:?}");
            };
            assert_eq!(asked, path);
            *request
        }

        let previous = appearance::current();
        let directory = crate::test_support::Directory::new("theme-chooser-layout");
        directory.write("notes.txt", "owned fixture");
        let path = directory.join("notes.txt");
        for text_size in appearance::TextSize::CHECKED {
            for row_height in [1, Theme::original().spacing.widgets.shared_row_height] {
                let mut good = Published::of(&appearance::Preferences::default());
                good.theme.spacing.widgets.shared_row_height = row_height;
                let retained = Published::read(&good.to_bytes().unwrap()).unwrap();
                let mut bad: serde_json::Value =
                    serde_json::from_slice(&good.to_bytes().unwrap()).unwrap();
                bad["theme"]["spacing"]["widgets"]["shared_row_height"] = 0.into();
                assert!(Published::read(&serde_json::to_vec(&bad).unwrap()).is_err());
                let mut snapshot = previous.clone();
                snapshot.preferences = appearance::Preferences {
                    text_size,
                    ..Default::default()
                };
                snapshot.theme = Some(std::sync::Arc::new(retained));
                appearance::adopt(snapshot);
                let mut app = App::fixture(
                    Text::new().unwrap(),
                    directory.path.clone(),
                    directory.path.clone(),
                );
                app.resized(900, 700);
                app.take_requests();
                let request = begin_query(&mut app, &path);
                assert!(
                    app.dialog
                        .as_ref()
                        .unwrap()
                        .chooser
                        .as_ref()
                        .unwrap()
                        .loading
                );
                // The real entry point lays out a loading and then an empty list.
                for loading in [true, false] {
                    if !loading {
                        assert!(app.open_with_programs_owned(
                            request,
                            &path,
                            Ok(Programs {
                                mime_type: "text/plain".into(),
                                programs: vec![],
                                omitted: 0,
                            }),
                        ));
                    }
                    let layout = super::dialog_of(&app).unwrap();
                    assert!(super::chooser_row_height() > 0);
                    assert!(super::chooser_rows(layout.list) > 0);
                    assert!(layout.rows.is_empty());
                    assert_eq!(
                        app.dialog
                            .as_ref()
                            .unwrap()
                            .chooser
                            .as_ref()
                            .unwrap()
                            .extent(super::chooser_rows(layout.list))
                            .furthest(),
                        0
                    );
                }
                let programs: Vec<_> = (0..150)
                    .map(|index| Program {
                        kind: ProgramKind::Entry,
                        program: format!("editor-{index}.desktop"),
                        name: format!("Editor {index}"),
                        detail: "Fixture editor".into(),
                        claims: true,
                        takes_file: true,
                        default: index == 0,
                    })
                    .collect();
                assert!(app.key(
                    Key::Escape,
                    seeddesk_ui::TextFieldModifiers::default(),
                    None
                ));
                let request = begin_query(&mut app, &path);
                assert!(app.open_with_programs_owned(
                    request,
                    &path,
                    Ok(Programs {
                        mime_type: "text/plain".into(),
                        programs: programs.clone(),
                        omitted: 0,
                    }),
                ));
                let layout = super::dialog_of(&app).unwrap();
                let fits = super::chooser_rows(layout.list);
                assert_eq!(layout.rows.len(), fits.min(programs.len()));
                assert!(
                    layout
                        .rows
                        .iter()
                        .all(|(rect, _)| rect.height == super::chooser_row_height()
                            && rect.height > 0)
                );
                let chooser = app.dialog.as_mut().unwrap().chooser.as_mut().unwrap();
                let extent = chooser.extent(fits);
                assert_eq!(extent.content, programs.len());
                assert_eq!(extent.viewport, fits);
                chooser.scroll = crate::scroll_view::ScrollView::at(usize::MAX);
                let layout = super::dialog_of(&app).unwrap();
                assert_eq!(layout.rows.first().unwrap().1, extent.furthest());
                assert_eq!(layout.rows.last().unwrap().1, programs.len() - 1);
                app.dialog
                    .as_mut()
                    .unwrap()
                    .chooser
                    .as_mut()
                    .unwrap()
                    .move_selection(1);
                assert!(app.key(Key::Enter, seeddesk_ui::TextFieldModifiers::default(), None));
                assert!(app.dialog.is_none());
                assert!(
                    matches!(app.take_requests().as_slice(), [Request::OpenWith { path: opened, program, always: false, .. }] if *opened == path && program == &programs[1])
                );
                app.opened_with(
                    &path,
                    Ok(Opened {
                        application: programs[1].name.clone(),
                        took_file: true,
                        remembered: None,
                    }),
                );
                assert!(app.busy.is_none());
            }
        }
        appearance::adopt(previous);
    }

    fn area(height: i32) -> Rect {
        Rect::new(
            0,
            0,
            800,
            height - theme::toolbar_height() - theme::status_height(),
        )
    }

    fn laid(view: View, area: Rect, count: usize) -> Table {
        table::lay_out(
            &Text::new().expect("the font"),
            area,
            &columns_of(view, 70, super::Column::Modified, 130),
            entries(view, count),
            ScrollView::new(),
            &style(view),
            headings(view),
        )
    }

    #[test]
    fn a_taller_window_shows_more_rows() {
        assert_eq!(laid(View::List, area(0), 0).visible, 0);
        let one = laid(
            View::List,
            area(
                theme::toolbar_height()
                    + theme::header_height()
                    + theme::status_height()
                    + theme::row_height(),
            ),
            0,
        );
        assert_eq!(one.page(), 1);
        assert!(laid(View::List, area(1000), 0).page() > laid(View::List, area(500), 0).page());
    }

    #[test]
    fn a_grid_puts_entries_across_the_window_as_well_as_down_it() {
        let grid = laid(View::Grid, area(640), 0);
        assert!(grid.across > 1, "{} tiles fit side by side", grid.across);
        assert!(grid.tile_width >= theme::role_tile_width());
        assert_eq!(
            grid.tile_width * i32::try_from(grid.across).expect("the columns"),
            800 - theme::role_scrollbar_width(),
            "the tiles share out the whole width beside the scrollbar's"
        );
        let full = laid(View::Grid, area(640), 900);
        assert!(full.bar.is_shown() && !grid.bar.is_shown());
        assert_eq!((full.across, full.row(1)), (grid.across, grid.row(1)));
        assert_eq!(grid.page(), grid.across * grid.visible);
        assert_eq!(grid.lines(), 0);
        assert_eq!(laid(View::Grid, area(640), 1).lines(), 1);
        assert_eq!(laid(View::Grid, area(640), grid.across + 1).lines(), 2);
        let (x, y) = grid.row(1).middle();
        assert_eq!(laid(View::Grid, area(640), 2).row_at(x, y), Some(1));

        // A window too narrow for one whole tile still shows one per row
        // rather than none.
        let narrow = laid(
            View::Grid,
            Rect::new(0, 0, theme::role_tile_width() / 3, 400),
            0,
        );
        assert_eq!(narrow.across, 1);
    }

    #[test]
    fn a_preview_row_is_taller_than_a_list_row_and_stands_alone() {
        let list = laid(View::List, area(640), 0);
        let preview = laid(View::Preview, area(640), 0);
        assert_eq!(preview.across, 1);
        assert!(preview.page() < list.page(), "and fewer of them fit");
        assert_eq!(preview.row_height, theme::preview_row_height());
    }

    #[test]
    fn only_the_list_view_heads_its_columns_and_the_others_head_the_same_order() {
        let list = laid(View::List, area(640), 0);
        assert_eq!(list.headings[1].x, list.column(1).x);
        assert_eq!(list.headings[2].right(), list.body.right());
        for view in [View::Preview, View::Grid] {
            let laid = laid(view, area(640), 0);
            assert_eq!(laid.headings.len(), 3, "the {view:?} view");
            assert_eq!(laid.headings[0].x, laid.header.x);
            assert_eq!(
                laid.headings[1].x,
                laid.headings[0].right(),
                "side by side on their own words"
            );
            assert!(laid.headings[2].right() < laid.body.right());
        }
    }

    #[test]
    fn a_narrow_list_squeezes_the_size_and_the_date_before_the_name() {
        let wide = laid(View::List, area(640), 0);
        assert_eq!(wide.column(1).width, 70, "as wide as a size ever is");
        assert_eq!(wide.column(2).width, 130);
        let narrow = laid(View::List, Rect::new(0, 0, 260, 400), 0);
        assert!(narrow.column(1).width < 70 && narrow.column(2).width < 130);
        assert!(
            narrow.column(0).width >= super::name_minimum(),
            "the name keeps its minimum while the figures can give way"
        );
        let tiny = laid(View::List, Rect::new(0, 0, 60, 400), 0);
        assert_eq!(tiny.column(1).width, figure_minimum());
        assert_eq!(tiny.column(2).width, figure_minimum());
    }

    fn named(view: View, name: Rect) -> List {
        List {
            name,
            view,
            ..List::default()
        }
    }

    #[test]
    fn a_list_row_puts_its_mark_before_its_name() {
        let name = Rect::new(220, 62, 400, 500);
        let list = named(View::List, name);
        let cell = Rect::new(name.x, 110, name.width, theme::row_height());
        let mark = list.mark(cell);
        let label = list.label(cell);
        assert!(!mark.is_empty(), "a row is marked");
        assert_eq!(mark.width, mark.height, "and the mark is square");
        assert!(
            mark.x >= name.x && mark.right() <= name.right(),
            "the mark stays inside the column it heads"
        );
        assert!(
            mark.y >= cell.y && mark.bottom() <= cell.bottom(),
            "and inside its own row"
        );
        assert!(label.x >= mark.right(), "the name begins after the mark");
        assert!(label.right() <= name.right(), "and ends inside the column");
        assert!(
            list.art(cell).is_empty(),
            "a row that is marked is never also given a picture"
        );
    }

    #[test]
    fn only_the_list_view_marks_an_entry() {
        for view in [View::Preview, View::Grid] {
            let cell = Rect::new(0, 0, view.tile_width(), view.row_height());
            let list = named(view, Rect::new(0, 0, 400, 500));
            assert!(
                list.mark(cell).is_empty(),
                "the {view:?} view has room for a picture of the file itself"
            );
            assert!(!list.art(cell).is_empty(), "which is where it draws one");
        }
    }

    /// Tests that the name column shrinks only after size and date reach minimum width, hiding both
    /// mark and name at zero width rather than overflowing into the size column.
    #[test]
    fn a_name_column_squeezed_down_loses_its_mark_rather_than_overflowing() {
        let squeezed = figure_minimum() * 2;
        for width in 0..=(squeezed + theme::row_mark() + theme::role_padding() * 2) {
            let table = laid(View::List, Rect::new(220, 62, width, 500), 1);
            let list = named(View::List, table.column(0));
            assert!(
                list.name.width <= (width - squeezed).max(0),
                "the name was left {} of {width} pixels while the figures could still give way",
                list.name.width
            );
            let cell = table.row(0);
            let mark = list.mark(cell);
            assert!(
                mark.is_empty() || mark.right() <= list.name.right(),
                "a mark {} pixels of column wide ran past it",
                list.name.width
            );
            assert!(
                list.label(cell).right() <= list.name.right(),
                "and so did the name beside it"
            );
        }
    }
}

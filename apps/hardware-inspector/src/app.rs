//! Compositor-free window model. Pre-baking the page into a flat list of Placed lines with pixel
//! offsets lets drawing and hit-testing walk only visible lines and keeps painter, pointer, and
//! Point at... pixel-identical.

use seeddesk_app_drawing::widget_source;
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldModifiers};

use seeddesk_app_widgets::field::SearchField;
use seeddesk_app_widgets::find_bar::BoxPart;
use seeddesk_app_widgets::keys::text_field_key;
pub use seeddesk_app_widgets::keys::Key;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::split_pane::{Kept, Orientation, SplitPane};
use seeddesk_ui::stable_list::StableList;

use crate::geom::{whole_pixel, Rect};
use crate::layout;
use crate::machine::Machine;
use crate::report::{Report, TextSnapshot};
use crate::text::Text;
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;

pub const WHEEL_ROWS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    Search,
    Detail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    Sidebar,
    Detail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Category(usize),
    Branch(usize, Option<usize>, bool),
    Line(usize),
    /// Explicit "Open" button on a linked reading row (e.g. Overview -> Drivers and firmware).
    OpenRow(usize),
    /// Jump chip shown in the empty search view for another section with visible matches.
    JumpSection(usize),
    Search,
    ClearSearch,
    Gaps,
    Refresh,
    CopySection,
    CopyChoice(CopyChoice),
    /// One scrollbar, whole: the track is what is taken hold of, not the thumb
    /// riding it.
    Scrollbar(Bar),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyChoice {
    Value,
    Line,
    Section,
}

/// Context menu opened by right-click or Menu key. Captures copy text snapshots when opened so a
/// rescan, search, or page change while open never alters what a choice copies.
#[derive(Clone, Debug)]
pub struct CopyMenu {
    /// Where it was opened: its top left corner, unless an edge of the window
    /// is in the way.
    pub anchor: (i32, i32),
    pub value: Option<TextSnapshot>,
    pub line: Option<TextSnapshot>,
    /// Whether that was a panel's heading rather than one reading.
    pub group: bool,
    pub section: Option<TextSnapshot>,
    pub highlighted: Option<CopyChoice>,
}

impl CopyMenu {
    pub fn choices(&self) -> Vec<CopyChoice> {
        [
            (CopyChoice::Value, self.value.is_some()),
            (CopyChoice::Line, self.line.is_some()),
            (CopyChoice::Section, self.section.is_some()),
        ]
        .into_iter()
        .filter_map(|(choice, offered)| offered.then_some(choice))
        .collect()
    }

    pub fn label(&self, choice: CopyChoice) -> &'static str {
        match choice {
            CopyChoice::Value => crate::locale::text("Copy value"),
            CopyChoice::Line if self.group => crate::locale::text("Copy this group"),
            CopyChoice::Line => crate::locale::text("Copy this reading"),
            CopyChoice::Section => crate::locale::text("Copy section"),
        }
    }

    pub fn detail(&self, choice: CopyChoice) -> String {
        let snapshot = match choice {
            CopyChoice::Value => self.value.as_ref(),
            CopyChoice::Line => self.line.as_ref(),
            CopyChoice::Section => self.section.as_ref(),
        };
        let Some(snapshot) = snapshot else {
            return String::new();
        };
        if choice == CopyChoice::Value {
            let value = snapshot.text.as_str();
            let mut shown: String = value.chars().take(COPY_DETAIL_CHARS).collect();
            if value.chars().count() > COPY_DETAIL_CHARS {
                shown.push('…');
            }
            return shown;
        }
        if choice == CopyChoice::Line && !self.group {
            let reading = snapshot.text.lines().last().unwrap_or_default();
            let mut shown: String = reading.chars().take(COPY_DETAIL_CHARS).collect();
            if reading.chars().count() > COPY_DETAIL_CHARS {
                shown.push('…');
            }
            return shown;
        }
        if snapshot.readings == 1 {
            crate::locale::text("1 reading as shown, including any serial numbers or addresses")
                .to_owned()
        } else {
            crate::locale::message(
                "{count} readings as shown, including any serial numbers or addresses",
                &[(
                    "count",
                    &crate::format::thousands(snapshot.readings as u64).to_string(),
                )],
            )
        }
    }
}

const COPY_DETAIL_CHARS: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Heading {
        group: usize,
    },
    Reading {
        group: usize,
        row: usize,
        alternate: bool,
    },
    Gap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub line: Line,
    /// Pixels from the top of the whole page, before any scrolling.
    pub top: i32,
    pub height: i32,
}

impl Placed {
    pub const fn bottom(&self) -> i32 {
        self.top + self.height
    }
}

#[derive(Clone, Debug)]
pub struct ScanFailure {
    english: String,
    message: Option<seeddesk_app_services::regional::OwnedMessage>,
    detail: String,
}
impl From<String> for ScanFailure {
    fn from(english: String) -> Self {
        Self {
            english,
            message: None,
            detail: String::new(),
        }
    }
}
impl From<&str> for ScanFailure {
    fn from(english: &str) -> Self {
        english.to_owned().into()
    }
}
impl ScanFailure {
    pub fn owned(key: &'static str, english: String, detail: String) -> Self {
        Self {
            english,
            message: Some(crate::locale::owned(key, &[], None)),
            detail,
        }
    }
}
pub struct App {
    pub text: Text,
    /// The machine being described, which is `/` for the window and a directory
    /// of ordinary files for a test.
    pub machine: Machine,
    pub report: Report,
    pub width: i32,
    pub height: i32,
    /// Which kind of device the page is showing.
    pub selected: usize,
    pub tree: seeddesk_app_widgets::tree::Tree<(usize, Option<usize>)>,
    pub search: SearchField,
    pub focus: Focus,
    /// Whether unreadable/unanswered readings are listed (defaults to true: silently omitting
    /// unreadable hardware would undermine trust).
    pub show_gaps: bool,
    pub sidebar_scroll: ScrollView,
    pub detail_scroll: ScrollView,
    wheel_target: Option<Bar>,
    pub pointer: Option<(i32, i32)>,
    pub buttons: ButtonInteraction<Control>,
    pub lines: Vec<Placed>,
    pub value_lines: std::collections::BTreeMap<(usize, usize), Vec<String>>,
    /// Visible match counts per category under the current search and gap setting, computed once
    /// in [`Self::rebuild`] so painting never rescans the report.
    pub category_matches: Vec<usize>,
    pub total_matches: usize,
    pub can_copy_bug_report: bool,
    pub content_height: i32,
    pub tooltip: crate::tooltip::State,
    pub sidebar_split: SplitPane,
    report_updates: StableList<Report>,
    scan_epoch: u64,
    scan_active: Option<u64>,
    scan_requested: bool,
    pub scan_error: Option<String>,
    scan_failure: Option<ScanFailure>,
    /// Wall-clock time of the last completed hardware read, shown in the status bar.
    pub last_read: Option<std::time::SystemTime>,
    pub time_zone: seeddesk_app_services::localtime::TimeZone,
    /// Section requested via desktop activation before the first scan finished.
    pub pending_section: Option<String>,
    /// Visual cleanup damage deferred from non-interactive presses until `poll`, so text
    /// selection can start on the very first press without `deliver_pointer` marking it reacted.
    pending_damage: Option<Rect>,
    /// Whether the most recent `pointer_moved_at` or `pointer_left` applied a deferred report.
    report_applied: bool,
    copy_requested: Option<TextSnapshot>,
    /// Clipboard offer result, for the GUI to show without claiming a paste
    /// or an upload occurred. A false result leaves the previous clipboard.
    pub copy_result: Option<bool>,
    pub copy_menu: Option<CopyMenu>,
    /// Number of readings offered to the clipboard by the last Copy, shown in the status bar until
    /// the next user action.
    pub copy_feedback: Option<usize>,
}

impl App {
    fn table_key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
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
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::commands::{Command, Shortcut, Table};
        let mut table = Table::new([
            Command::new(1, crate::locale::text("Find a device"), Common::Search)
                .enabled(true)
                .shortcut(Shortcut::letter('f').ctrl()),
            Command::new(7, crate::locale::text("Copy section"), Common::Copy)
                .toolbar()
                .detail(crate::locale::text("Copy every reading this section shows now, as the search and the gap setting filter it, as plain text. Serial numbers, network addresses and boot arguments on the page are included. Nothing is sent anywhere."))
                .enabled(self.copy_menu.as_ref().map_or(self.shown() > 0, |menu| menu.section.is_some()))
                .shortcut(Shortcut::letter('c').ctrl().shift()),
            Command::new(4, if self.show_gaps { crate::locale::text("Hide gaps") } else { crate::locale::text("Show gaps") }, Common::Grip)
                .toolbar().checked(self.show_gaps)
                .detail(crate::locale::text("A dash marks a reading the machine could not answer. Hide gaps removes those rows from every section; Show gaps brings them back. This only filters the display and does not change any device or request more permissions.")).enabled(true),
            Command::new(2, crate::locale::text("Read again"), Common::Redo)
                .toolbar()
                .detail(crate::locale::text("Read the hardware information again, including connected devices, temperatures, load and counters. Readings stay unchanged between refreshes. The selected section, search and gap setting are kept."))
                .enabled(!self.reading())
                .shortcut(Shortcut::named(seeddesk_app_widgets::keys::Key::F5)),
            Command::new(3, crate::locale::text("Clear search"), Common::Close)
                .enabled(self.enabled(Control::ClearSearch)),
            Command::new(5, crate::locale::text("Return to sections"), Common::Open)
                .enabled(self.focus == Focus::Search),
            Command::new(6, crate::locale::text("Copy…"), Common::Copy)
                .detail(crate::locale::text("Open the copy menu for the reading at the top of the page."))
                .enabled(self.copy_menu.is_none() && self.shown() > 0)
                .shortcut(Shortcut::named(Key::Menu)),
            Command::new(8, crate::locale::text("Copy this reading"), Common::Copy)
                .enabled(self.copy_menu.as_ref().is_some_and(|menu| menu.line.is_some())),
            Command::new(9, crate::locale::text("Copy value"), Common::Copy)
                .enabled(self.copy_menu.as_ref().is_some_and(|menu| menu.value.is_some())),
            Command::new(10, crate::locale::text("Copy for bug report"), Common::Copy)
                .detail(crate::locale::text("Copy a compact summary of your operating system, kernel, hardware, graphics, connected displays and driver status. Serial numbers, MAC addresses, host name and local hardware-fix paths are left out."))
                .enabled(self.can_copy_bug_report),
        ]);
        if self.focus == Focus::Search {
            let action = if self.search.is_empty() { 5 } else { 3 };
            for entry in &mut table.commands {
                if entry.action == action {
                    entry.shortcuts.extend([
                        Shortcut::named(Key::Escape),
                        Shortcut::named(Key::Escape).shift(),
                    ]);
                }
            }
        }
        table
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        match action {
            1 => {
                self.focus(Focus::Search);
                self.search.field_mut().select_all();
            }
            2 => {
                self.refresh();
            }
            3 => {
                self.activate(Control::ClearSearch);
            }
            4 => {
                self.activate(Control::Gaps);
            }
            5 => {
                self.focus(Focus::Sidebar);
            }
            6 => self.open_copy_menu_by_keys(),
            7 => self.copy_section(),
            8 => self.choose_copy(CopyChoice::Line),
            9 => self.choose_copy(CopyChoice::Value),
            10 => self.copy_bug_report(),
            _ => return false,
        }
        true
    }

    pub fn appearance_changed(&mut self) {
        self.pointer_left();
        let open = self
            .tree
            .rows()
            .iter()
            .filter(|row| row.node.expanded)
            .map(|row| row.node.id)
            .collect::<Vec<_>>();
        let selected = self.tree.selected().copied();
        self.tree = Self::device_tree(&self.report);
        for id in open {
            let event = self.tree.toggle(&id);
            self.tree_event(event);
        }
        self.tree.select(&selected.unwrap_or((self.selected, None)));
        self.rebuild();
    }

    pub const PRESS_ACTION: WidgetSource = widget_source!(Action);
    pub const HIT_TEST: WidgetSource = widget_source!(HitTest);
    pub const PAGE_DEFINITION: WidgetSource = widget_source!(Definition);

    pub fn new(text: Text, machine: Machine) -> Self {
        let mut app = Self::with_report(text, machine, Report::default());
        app.refresh();
        app
    }

    pub fn with_report(text: Text, machine: Machine, report: Report) -> Self {
        let mut app = Self {
            text,
            machine,
            tree: Self::device_tree(&report),
            report,
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            selected: 0,
            search: SearchField::new(),
            focus: Focus::Sidebar,
            show_gaps: true,
            sidebar_scroll: ScrollView::new(),
            detail_scroll: ScrollView::new(),
            wheel_target: None,
            pointer: None,
            buttons: ButtonInteraction::new(),
            lines: Vec::new(),
            value_lines: std::collections::BTreeMap::new(),
            category_matches: Vec::new(),
            total_matches: 0,
            can_copy_bug_report: false,
            content_height: 0,
            tooltip: crate::tooltip::State::default(),
            sidebar_split: SplitPane::new(
                "sidebar",
                Orientation::SideBySide,
                Kept::First,
                theme::sidebar_sizes,
            ),
            report_updates: StableList::default(),
            scan_epoch: 0,
            scan_active: None,
            scan_requested: false,
            scan_error: None,
            scan_failure: None,
            last_read: None,
            time_zone: seeddesk_app_services::localtime::TimeZone::local(),
            pending_section: None,
            pending_damage: None,
            report_applied: false,
            copy_requested: None,
            copy_result: None,
            copy_menu: None,
            copy_feedback: None,
        };
        app.rebuild();
        app
    }

    fn device_tree(report: &Report) -> seeddesk_app_widgets::tree::Tree<(usize, Option<usize>)> {
        use seeddesk_app_widgets::tree::{Node, Tree};
        Tree::new(
            report
                .categories
                .iter()
                .enumerate()
                .map(|(index, c)| {
                    let mut n = Node::lazy((index, None), c.display_title().into_owned());
                    n.detail = Some(c.display_summary().into_owned());
                    n.height = Some(theme::category_height());
                    n
                })
                .collect(),
        )
        .expect("Unique category indices")
    }
    pub fn tree_style(&self) -> seeddesk_app_widgets::tree::Style {
        seeddesk_app_widgets::tree::Style {
            height: theme::row_height(),
            background: theme::role_panel(),
            chosen: theme::row_selected(),
            hover: theme::role_row_hovered(),
            text: theme::role_text(),
            muted: theme::role_text_muted(),
            chosen_text: theme::text_selected(),
            chosen_muted: theme::text_selected(),
            size: theme::heading_text_size(),
            ..Default::default()
        }
    }
    pub fn tree_layout(&self) -> seeddesk_app_widgets::tree::Layout<(usize, Option<usize>)> {
        self.tree.layout(
            layout::frame(self).sidebar_list,
            self.sidebar_scroll.pixels(),
            &self.tree_style(),
        )
    }
    fn tree_event(
        &mut self,
        event: seeddesk_app_widgets::tree::Event<(usize, Option<usize>)>,
    ) -> bool {
        use seeddesk_app_widgets::tree::{Event, Node};
        match event {
            Event::None => return false,
            Event::Load(id) => {
                let children = self.report.categories[id.0]
                    .groups
                    .iter()
                    .enumerate()
                    .map(|(g, group)| {
                        Node::leaf((id.0, Some(g)), group.display_title().into_owned())
                    })
                    .collect();
                self.tree
                    .complete(&id, Ok(children))
                    .expect("Unique group indices");
            }
            Event::Selected(id) | Event::Activated(id) => {
                self.select(id.0);
                if let Some(group) = id.1 {
                    let top = self
                        .lines
                        .iter()
                        .find(|line| matches!(line.line,Line::Heading {group:g} if g==group))
                        .map_or(0, |line| line.top);
                    self.detail_scroll.set(
                        usize::try_from(top).unwrap_or(0),
                        layout::frame(self).detail_extent,
                    );
                    self.tree.select(&id);
                }
            }
            Event::Expanded(_) | Event::Collapsed(_) => {}
        }
        let frame = layout::frame(self);
        self.detail_scroll.clamp(frame.detail_extent);
        self.sidebar_scroll.clamp(frame.sidebar_extent);
        self.reveal_selected();
        true
    }

    /// Rescan hardware while preserving the selected category by name rather than index so newly
    /// discovered devices do not shift selection.
    pub fn refresh(&mut self) {
        self.tooltip.dismiss();
        self.scan_epoch = self
            .scan_epoch
            .checked_add(1)
            .expect("scan identity exhausted");
        self.scan_requested = true;
        self.scan_error = None;
        self.scan_failure = None;
        self.report_updates.discard_pending();
    }

    pub fn reading(&self) -> bool {
        self.scan_requested || self.scan_active.is_some()
    }

    pub fn take_scan(&mut self) -> Option<(u64, Machine)> {
        if self.scan_active.is_some() || !self.scan_requested {
            return None;
        }
        self.scan_requested = false;
        self.scan_active = Some(self.scan_epoch);
        Some((self.scan_epoch, self.machine.clone()))
    }

    pub fn scan_finished(&mut self, epoch: u64, result: Result<Report, ScanFailure>) {
        self.scan_finished_at(epoch, result, None);
    }

    pub fn scan_finished_at(
        &mut self,
        epoch: u64,
        result: Result<Report, ScanFailure>,
        wall: Option<std::time::SystemTime>,
    ) {
        if self.scan_active != Some(epoch) {
            return;
        }
        self.scan_active = None;
        if epoch != self.scan_epoch {
            return;
        }
        match result {
            Ok(report) => {
                if let Some(wall) = wall {
                    self.last_read = Some(wall);
                }
                if let Some(report) = self.report_updates.offer(report) {
                    self.apply_report(report);
                }
            }
            Err(reason) => {
                self.scan_error = Some(reason.english.clone());
                self.scan_failure = Some(reason);
            }
        }
    }

    pub fn last_read_text(&self) -> Option<String> {
        let wall = self.last_read?;
        let unix = seeddesk_app_services::localtime::unix_seconds(wall);
        Some(seeddesk_app_services::localtime::clock(
            unix,
            &self.time_zone,
        ))
    }

    /// Opens a category by its stable ID (e.g. from Start `[[places]]` or an Overview link).
    /// When the initial hardware scan is still running, remembers the section to open on arrival.
    pub fn open_section(&mut self, section: &str) -> bool {
        if let Some(index) = self.report.position(section) {
            self.pending_section = None;
            let closed = self.copy_menu.take().is_some();
            let switched = self.select(index);
            return closed || switched;
        }
        if self.reading() || self.report.categories.is_empty() {
            self.pending_section = Some(section.to_owned());
        }
        false
    }

    pub fn scan_error_text(&self) -> String {
        let Some(failure) = &self.scan_failure else {
            return self.scan_error.clone().unwrap_or_default();
        };
        let Some(message) = &failure.message else {
            return failure.english.clone();
        };
        let mut text =
            seeddesk_app_services::regional::render_message(message).unwrap_or_else(|_| {
                panic!("invalid {} message: {}", message.component(), message.key())
            });
        if !failure.detail.is_empty() {
            text.push('\n');
            text.push_str(&failure.detail);
        }
        text
    }
    pub fn scan_stopped(&mut self) {
        if let Some(epoch) = self.scan_active {
            self.scan_finished(
                epoch,
                Err(ScanFailure::owned(
                    "Hardware reading stopped. Read again to retry.",
                    "Hardware reading stopped. Read again to retry.".into(),
                    String::new(),
                )),
            );
        }
    }

    fn settle_report(&mut self) {
        if let Some(report) = self.report_updates.take_ready() {
            self.apply_report(report);
        }
    }

    fn apply_report(&mut self, report: Report) {
        self.report_applied = true;
        let standing = self
            .pending_section
            .take()
            .or_else(|| self.selected_id().map(str::to_owned));
        let expanded: Vec<_> = self
            .tree
            .rows()
            .iter()
            .filter(|r| r.node.expanded && r.node.id.1.is_none())
            .map(|r| self.report.categories[r.node.id.0].id)
            .collect();
        let group = self.tree.selected().and_then(|id| {
            id.1.map(|g| self.report.categories[id.0].groups[g].title.clone())
        });
        self.report = report;
        self.tree = Self::device_tree(&self.report);
        self.selected = standing
            .and_then(|id| self.report.position(&id))
            .unwrap_or(0);
        self.rebuild();
        for id in expanded {
            if let Some(index) = self.report.position(id) {
                let event = self.tree.toggle(&(index, None));
                self.tree_event(event);
            }
        }
        let selected = group.and_then(|title| {
            self.report
                .categories
                .get(self.selected)?
                .groups
                .iter()
                .position(|g| g.title == title)
        });
        self.tree.select(&(self.selected, selected));
        self.reveal_selected();
    }

    pub fn take_report_applied(&mut self) -> bool {
        std::mem::take(&mut self.report_applied)
    }

    pub fn queue_damage(&mut self, area: Rect) {
        if area.is_empty() {
            return;
        }
        self.pending_damage = Some(match self.pending_damage {
            Some(existing) => existing.union(area),
            None => area,
        });
    }

    pub fn take_pending_damage(&mut self) -> Option<Rect> {
        self.pending_damage.take()
    }

    /// Page heading: selected category title, or app name when empty, pending, or failed. Shared by
    /// the toolbar and Point at... so both agree.
    pub fn display_title(&self) -> std::borrow::Cow<'_, str> {
        self.report.categories.get(self.selected).map_or_else(
            || std::borrow::Cow::Borrowed(crate::locale::text("Hardware Inspector")),
            |category| category.display_title(),
        )
    }

    pub fn selected_id(&self) -> Option<&'static str> {
        self.report
            .categories
            .get(self.selected)
            .map(|category| category.id)
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        let width = width.max(theme::MINIMUM_WIDTH as i32);
        let height = height.max(theme::MINIMUM_HEIGHT as i32);
        if (width, height) == (self.width, self.height) {
            return;
        }
        self.width = width;
        self.height = height;
        self.rebuild();
    }

    pub fn needle(&self) -> &str {
        self.search.text().trim()
    }

    pub fn query(&self) -> seeddesk_app_ui::search::Query {
        seeddesk_app_ui::search::Query::new(self.needle())
    }

    /// Capture the plain value of one reading row (omitting gaps), for one-click pasting into
    /// terminals or hardware fixes.
    pub fn capture_copy_value(&self, line: usize) -> Option<TextSnapshot> {
        let category = self.report.categories.get(self.selected)?;
        match self.lines.get(line)?.line {
            Line::Reading { group, row, .. } => TextSnapshot::value(category, group, row),
            Line::Heading { .. } | Line::Gap => None,
        }
    }

    /// Capture while the chosen line still belongs to this report (on press
    /// or when opening a menu). The GUI retains the payload, never the index.
    pub fn capture_copy_line(&self, line: usize) -> Option<TextSnapshot> {
        let category = self.report.categories.get(self.selected)?;
        match self.lines.get(line)?.line {
            Line::Reading { group, row, .. } => TextSnapshot::reading(category, group, row),
            Line::Heading { group } => {
                TextSnapshot::section(category, Some(group), &self.query(), self.show_gaps)
            }
            Line::Gap => None,
        }
    }

    /// Captures the filtered section, not the whole report.
    pub fn capture_copy_section(&self) -> Option<TextSnapshot> {
        TextSnapshot::section(
            self.report.categories.get(self.selected)?,
            None,
            &self.query(),
            self.show_gaps,
        )
    }

    pub fn capture_copy_bug_report(&self) -> Option<TextSnapshot> {
        TextSnapshot::bug_report(&self.report)
    }

    pub fn request_copy(&mut self, snapshot: TextSnapshot) {
        self.copy_requested = Some(snapshot);
        self.copy_result = None;
    }

    pub fn take_copy_request(&mut self) -> Option<TextSnapshot> {
        self.copy_requested.take()
    }

    pub fn copy_finished(&mut self, offered: bool) {
        self.copy_result = Some(offered);
    }

    fn copy_section(&mut self) {
        let snapshot = match self.copy_menu.take() {
            Some(menu) => menu.section,
            None => self.capture_copy_section(),
        };
        self.copy(snapshot);
    }

    fn copy_bug_report(&mut self) {
        self.copy_menu = None;
        self.copy(self.capture_copy_bug_report());
    }

    fn choose_copy(&mut self, choice: CopyChoice) {
        let Some(menu) = self.copy_menu.take() else {
            return;
        };
        self.copy(match choice {
            CopyChoice::Value => menu.value,
            CopyChoice::Line => menu.line,
            CopyChoice::Section => menu.section,
        });
    }

    fn copy(&mut self, snapshot: Option<TextSnapshot>) {
        if let Some(snapshot) = snapshot {
            self.copy_feedback = Some(snapshot.readings);
            self.request_copy(snapshot);
        }
    }

    fn open_copy_menu(&mut self, line: Option<usize>, anchor: (i32, i32)) -> bool {
        let value = line.and_then(|index| self.capture_copy_value(index));
        let snapshot = line.and_then(|index| self.capture_copy_line(index));
        let group = line
            .and_then(|index| self.lines.get(index))
            .is_some_and(|placed| matches!(placed.line, Line::Heading { .. }));
        let section = self.capture_copy_section();
        if value.is_none() && snapshot.is_none() && section.is_none() {
            return false;
        }
        self.tooltip.dismiss();
        self.buttons.cancel();
        self.copy_menu = Some(CopyMenu {
            anchor,
            value,
            line: snapshot,
            group,
            section,
            highlighted: None,
        });
        true
    }

    pub fn secondary_press(&mut self) -> bool {
        let said = self.copy_feedback.take().is_some();
        let closed = self.copy_menu.take().is_some();
        let Some((x, y)) = self.pointer else {
            return said || closed;
        };
        let frame = layout::frame(self);
        if !frame.detail_list.holds(f64::from(x), f64::from(y)) {
            if said && !closed {
                // Defer status-line cleanup so an ignored right-click on a sidebar item still
                // opens the shell's shared "Copy text" menu.
                self.queue_damage(frame.status);
                return false;
            }
            return said || closed;
        }
        let line = match self.hovered() {
            Some(Control::Line(index) | Control::OpenRow(index)) => Some(index),
            _ => None,
        };
        self.open_copy_menu(line, (x, y)) || said || closed
    }

    /// The keyboard's right click: the copy menu for the line at the top of
    /// the page, opened over it with its first choice lit.
    fn open_copy_menu_by_keys(&mut self) {
        let frame = layout::frame(self);
        let line = self.line_at(self.detail_scroll.pixels());
        let top = line.map_or(frame.detail_list.y, |index| {
            layout::line_row(&frame, self, index)
                .y
                .max(frame.detail_list.y)
        });
        let anchor = (
            frame.detail_list.x + theme::role_padding() * 4,
            top + theme::row_height(),
        );
        if self.open_copy_menu(line, anchor) {
            if let Some(menu) = &mut self.copy_menu {
                menu.highlighted = menu.choices().first().copied();
            }
        }
    }

    fn copy_menu_key(&mut self, key: Key) -> bool {
        let Some(menu) = &mut self.copy_menu else {
            return false;
        };
        let choices = menu.choices();
        let at = menu
            .highlighted
            .and_then(|lit| choices.iter().position(|each| *each == lit));
        let last = choices.len().saturating_sub(1);
        let next = match key {
            Key::Up => at.map_or(last, |at| at.saturating_sub(1)),
            Key::Down => at.map_or(0, |at| (at + 1).min(last)),
            Key::Home | Key::PageUp => 0,
            Key::End | Key::PageDown => last,
            Key::Enter | Key::Space => {
                if let Some(choice) = menu.highlighted {
                    self.choose_copy(choice);
                }
                return true;
            }
            Key::Escape | Key::Menu => {
                self.copy_menu = None;
                return true;
            }
            _ => return false,
        };
        menu.highlighted = choices.get(next).copied();
        true
    }

    pub fn rebuild(&mut self) {
        self.reset_wheel();
        self.tooltip.dismiss();
        self.lines.clear();
        self.value_lines.clear();
        self.category_matches.clear();
        self.total_matches = 0;
        self.can_copy_bug_report = TextSnapshot::bug_report(&self.report).is_some();
        let frame = layout::frame(self);
        let row_box = Rect::new(0, 0, frame.detail_list.width, theme::row_height());
        let plain_width = layout::reading(row_box).1.width;
        let linked_width = layout::reading_parts(row_box, &self.text, true).1.width;
        let search = self.query();
        let show_gaps = self.show_gaps;

        for (index, category) in self.report.categories.iter().enumerate() {
            let count = category.visible_matches(&search, show_gaps);
            self.category_matches.push(count);
            self.total_matches += count;
            let detail = if search.is_empty() {
                category.display_summary().into_owned()
            } else if count == 0 {
                crate::locale::text("nothing matches").into()
            } else {
                crate::locale::message(
                    "{count} matching",
                    &[(
                        "count",
                        &(crate::format::thousands(count as u64)).to_string(),
                    )],
                )
            };
            self.tree
                .set_detail(&(index, None), Some(detail), Some(theme::category_height()));
        }
        let mut top = 0;
        if let Some(category) = self.report.categories.get(self.selected) {
            for (index, group) in category.groups.iter().enumerate() {
                let rows = group.visible_rows(&search, show_gaps);
                if rows.is_empty() {
                    continue;
                }
                self.lines.push(Placed {
                    line: Line::Heading { group: index },
                    top,
                    height: theme::group_header_height(),
                });
                top += theme::group_header_height();
                for (position, row) in rows.into_iter().enumerate() {
                    let width = if group.rows[row].target.is_some() {
                        linked_width
                    } else {
                        plain_width
                    };
                    let wrapped =
                        layout::wrap_value(&self.text, &group.rows[row].display_value(), width);
                    let height = theme::row_height()
                        .saturating_mul(i32::try_from(wrapped.len()).unwrap_or(i32::MAX));
                    self.value_lines.insert((index, row), wrapped);
                    self.lines.push(Placed {
                        line: Line::Reading {
                            group: index,
                            row,
                            alternate: position % 2 == 1,
                        },
                        top,
                        height,
                    });
                    top = top.saturating_add(height);
                }
                self.lines.push(Placed {
                    line: Line::Gap,
                    top,
                    height: theme::group_spacing(),
                });
                top += theme::group_spacing();
            }
        }
        self.content_height = top;
        let frame = layout::frame(self);
        self.detail_scroll.clamp(frame.detail_extent);
        self.sidebar_scroll.clamp(frame.sidebar_extent);
    }

    pub fn shown(&self) -> usize {
        self.lines
            .iter()
            .filter(|placed| matches!(placed.line, Line::Reading { .. }))
            .count()
    }

    pub fn sidebar_height(&self) -> i32 {
        self.tree
            .rows()
            .iter()
            .map(|r| r.node.height.unwrap_or(theme::row_height()))
            .sum()
    }

    #[cfg(test)]
    pub fn detail_extent(&self) -> Extent {
        layout::frame(self).detail_extent
    }

    fn list(&mut self, bar: Bar) -> (&mut ScrollView, Scrollbar, Extent) {
        let frame = layout::frame(self);
        match bar {
            Bar::Sidebar => (
                &mut self.sidebar_scroll,
                frame.sidebar_bar,
                frame.sidebar_extent,
            ),
            Bar::Detail => (
                &mut self.detail_scroll,
                frame.detail_bar,
                frame.detail_extent,
            ),
        }
    }

    pub fn holding(&self) -> bool {
        self.sidebar_scroll.held() || self.detail_scroll.held()
    }

    /// Scrolls the hovered list, or the detail page when over neither; a notch away from the user
    /// moves down the list (SeedDesk-wide convention).
    pub fn wheel(&mut self, wheel: Wheel) -> bool {
        let frame = layout::frame(self);
        let over_sidebar = self
            .pointer
            .is_some_and(|(x, y)| frame.sidebar.holds(f64::from(x), f64::from(y)));
        let bar = if over_sidebar {
            Bar::Sidebar
        } else {
            Bar::Detail
        };
        if self.wheel_target != Some(bar) {
            self.reset_wheel();
            self.wheel_target = Some(bar);
        }
        // Even a fraction starts scrolling; a horizontal-only or invalid
        // stroke leaves help alone. Invalid input still clears the shared
        // accumulator when it reaches the view.
        let active = wheel.notches != 0 || (wheel.pixels.is_finite() && wheel.pixels != 0.0);
        let hidden = active && self.tooltip.dismiss();
        let (view, _, extent) = self.list(bar);
        let moved = view.wheel(wheel, notch(bar), 1.0, extent);
        hidden || moved
    }

    fn reset_wheel(&mut self) {
        self.wheel_target = None;
        self.sidebar_scroll.reset_wheel();
        self.detail_scroll.reset_wheel();
    }

    /// Page-scrolling keys: Left/Right by one wheel notch, PageUp/PageDown by viewport minus one
    /// row overlap, Home/End to ends.
    fn detail_key(&mut self, key: Key) -> bool {
        let hidden = self.tooltip.dismiss();
        let step = isize::try_from(notch(Bar::Detail)).unwrap_or(0);
        let overlap = usize::try_from(theme::row_height()).unwrap_or(0);
        let (view, _, extent) = self.list(Bar::Detail);
        let moved = match key {
            Key::Left => view.scroll_by(-step, extent),
            Key::Right => view.scroll_by(step, extent),
            Key::PageUp => view.page_by(-1, overlap, extent),
            Key::PageDown => view.page_by(1, overlap, extent),
            Key::Home => view.set(0, extent),
            Key::End => view.set(extent.furthest(), extent),
            _ => false,
        };
        hidden || moved
    }

    fn reveal_selected(&mut self) {
        if let Some(id) = self.tree.selected() {
            let top = self.tree_layout().reveal(id, self.sidebar_scroll.pixels());
            self.sidebar_scroll.set(
                usize::try_from(top).unwrap_or(0),
                layout::frame(self).sidebar_extent,
            );
        }
    }

    pub fn hovered(&self) -> Option<Control> {
        let (x, y) = self.pointer?;
        self.hovered_at(f64::from(x), f64::from(y))
    }

    /// Hit-test a surface-local point without requiring pointer presence; shared by pointer hover
    /// and Point at... so both always agree.
    pub fn hovered_at(&self, x: f64, y: f64) -> Option<Control> {
        if let Some(menu) = layout::copy_menu(self) {
            if let Some(choice) = menu.placed.action_at(&menu.rows, x, y) {
                return Some(Control::CopyChoice(choice));
            }
            if menu.placed.holds(x, y) {
                return None;
            }
        }
        let frame = layout::frame(self);
        match frame.search.part_at(x, y) {
            Some(BoxPart::Clear) => return Some(Control::ClearSearch),
            Some(BoxPart::Text) => return Some(Control::Search),
            None => {}
        }
        if frame.gaps.holds(x, y) {
            return Some(Control::Gaps);
        }
        if frame.refresh.holds(x, y) {
            return Some(Control::Refresh);
        }
        if frame.copy.holds(x, y) {
            return Some(Control::CopySection);
        }
        if frame.sidebar_bar.track.holds(x, y) {
            return Some(Control::Scrollbar(Bar::Sidebar));
        }
        if frame.detail_bar.track.holds(x, y) {
            return Some(Control::Scrollbar(Bar::Detail));
        }
        if frame.sidebar_list.holds(x, y) {
            let tree = self.tree_layout();
            let row = tree.at(x, y)?;
            if row.disclosure.holds(x, y) || row.id.1.is_some() {
                return Some(Control::Branch(
                    row.id.0,
                    row.id.1,
                    row.disclosure.holds(x, y),
                ));
            }
            return Some(Control::Category(row.id.0));
        }
        if frame.detail_list.holds(x, y) {
            if self.lines.is_empty() {
                let empty = layout::empty_search(&frame, self);
                for (index, _, rect) in empty.jumps {
                    if rect.holds(x, y) {
                        return Some(Control::JumpSection(index));
                    }
                }
                return None;
            }
            let position = self.detail_scroll.pixels() + whole_pixel(y) - frame.detail_list.y;
            let index = self.line_at(position)?;
            if let Line::Reading { group, row, .. } = self.lines[index].line {
                let linked = self
                    .report
                    .categories
                    .get(self.selected)
                    .and_then(|c| c.groups.get(group))
                    .and_then(|g| g.rows.get(row))
                    .is_some_and(|r| r.target.is_some());
                if linked {
                    let row_rect = layout::line_row(&frame, self, index);
                    let (_, _, action) = layout::reading_parts(row_rect, &self.text, true);
                    if action.holds(x, y) {
                        return Some(Control::OpenRow(index));
                    }
                }
            }
            return Some(Control::Line(index));
        }
        None
    }

    pub fn line_at(&self, position: i32) -> Option<usize> {
        if position < 0 {
            return None;
        }
        let index = self
            .lines
            .partition_point(|placed| placed.bottom() <= position);
        self.lines
            .get(index)
            .filter(|placed| position >= placed.top && position < placed.bottom())
            .map(|_| index)
    }

    /// Logical bounding rectangle of one hovered control, used for partial hover damage.
    pub fn control_rect(&self, control: Control) -> Rect {
        let frame = layout::frame(self);
        match control {
            Control::Category(index) => self
                .tree_layout()
                .rows
                .iter()
                .find(|row| row.id == (index, None))
                .map_or(Rect::EMPTY, |row| row.visible),
            Control::Branch(category, group, _) => self
                .tree_layout()
                .rows
                .iter()
                .find(|row| row.id == (category, group))
                .map_or(Rect::EMPTY, |row| row.visible),
            Control::Line(index) | Control::OpenRow(index) => {
                layout::line_row(&frame, self, index).intersect(frame.detail_list)
            }
            Control::JumpSection(index) => layout::empty_search(&frame, self)
                .jumps
                .into_iter()
                .find(|(cat, _, _)| *cat == index)
                .map_or(Rect::EMPTY, |(_, _, rect)| rect),
            Control::Search => frame.search.area,
            Control::ClearSearch => frame.search.clear.unwrap_or(Rect::EMPTY),
            Control::Gaps => frame.gaps,
            Control::Refresh => frame.refresh,
            Control::CopySection => frame.copy,
            Control::CopyChoice(_) => {
                layout::copy_menu(self).map_or(Rect::EMPTY, |menu| menu.placed.panel)
            }
            Control::Scrollbar(Bar::Sidebar) => frame.sidebar_bar.track,
            Control::Scrollbar(Bar::Detail) => frame.detail_bar.track,
        }
    }

    /// True when a left-press at the current pointer sits on readable non-interactive text rather
    /// than a control, so the window shell can start plain drag/click text selection.
    pub fn is_selectable_press(&self) -> bool {
        self.copy_menu.is_none() && matches!(self.hovered(), None | Some(Control::Line(_)))
    }

    /// Handles a left-press on non-interactive text without requesting an immediate redraw inside
    /// `Application::pointer`: any visual cleanup (dismissed tooltip, focus ring, status notice) is
    /// deferred to `poll` so the shell's plain text selection starts on the first press.
    pub fn press_selectable(&mut self) {
        self.report_updates.press(());
        let frame = layout::frame(self);
        if let Some(area) = self.tooltip.popup.as_ref().map(|popup| popup.area) {
            self.queue_damage(area);
        }
        self.tooltip.dismiss();
        if self.copy_feedback.take().is_some() {
            self.queue_damage(frame.status);
        }
        let target_focus = if self
            .pointer
            .is_some_and(|(x, y)| frame.detail_list.holds(f64::from(x), f64::from(y)))
        {
            Focus::Detail
        } else {
            Focus::Sidebar
        };
        let previous = self.focus;
        if self.focus(target_focus) {
            if previous == Focus::Search {
                self.queue_damage(frame.search.area);
            }
            if previous == Focus::Sidebar || target_focus == Focus::Sidebar {
                self.queue_damage(frame.sidebar);
            }
        }
        self.buttons.press(None);
    }

    #[cfg(test)]
    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        self.pointer_moved_at(x, y, std::time::Instant::now())
    }

    pub fn pointer_moved_at(&mut self, x: f64, y: f64, now: std::time::Instant) -> bool {
        let position = Some((whole_pixel(x), whole_pixel(y)));
        if position == self.pointer {
            return false;
        }
        let before = self.hovered();
        self.pointer = position;
        let frame = layout::frame(self);
        let over = frame.sidebar.holds(x, y) || frame.detail.holds(x, y);
        if let Some(report) = self.report_updates.pointer(over) {
            self.apply_report(report);
        }
        let hidden = self.rest_tooltip(now);
        // A scrollbar is held rather than pressed: while it is held the list
        // follows the pointer, even after the pointer has left the bar.
        if self.holding() {
            self.tooltip.dismiss();
            let frame = layout::frame(self);
            let sidebar = self
                .sidebar_scroll
                .drag(frame.sidebar_bar, x, y, frame.sidebar_extent);
            let detail = self
                .detail_scroll
                .drag(frame.detail_bar, x, y, frame.detail_extent);
            return sidebar || detail || hidden || before != self.hovered();
        }
        hidden || before != self.hovered()
    }

    pub fn pointer_left(&mut self) -> bool {
        self.reset_wheel();
        let hidden = self.tooltip.dismiss();
        let hovered = self.hovered().is_some();
        let armed = self.buttons.cancel();
        self.pointer = None;
        if !self.holding() {
            self.report_updates.release();
        }
        if let Some(report) = self.report_updates.pointer(false) {
            self.apply_report(report);
        }
        // The hold survives: a pointer that slid out of the window while
        // dragging a scrollbar has not let go of it.
        hidden || hovered || armed
    }

    pub fn press(&mut self) -> bool {
        self.report_updates.press(());
        let hidden = self.tooltip.dismiss();
        let said = self.copy_feedback.take().is_some();
        if self.copy_menu.is_some() {
            match self.hovered() {
                Some(choice @ Control::CopyChoice(_)) => {
                    self.buttons.press(Some(choice));
                }
                _ => {
                    self.copy_menu = None;
                    self.buttons.cancel();
                }
            }
            return true;
        }
        let control = self.hovered();
        let mut changed = match control {
            Some(Control::Search) => self.focus(Focus::Search),
            Some(Control::Scrollbar(Bar::Detail)) => self.focus(Focus::Detail),
            _ if self.pointer.is_some_and(|(x, y)| {
                layout::frame(self)
                    .detail_list
                    .holds(f64::from(x), f64::from(y))
            }) =>
            {
                self.focus(Focus::Detail)
            }
            _ => self.focus(Focus::Sidebar),
        };
        match control {
            Some(Control::Category(index)) => {
                changed |= self.select(index);
                changed |= self.buttons.press(None);
            }
            Some(Control::Scrollbar(bar)) => {
                self.reset_wheel();
                if let Some((x, y)) = self.pointer {
                    let (view, scrollbar, extent) = self.list(bar);
                    view.press(scrollbar, f64::from(x), f64::from(y), extent);
                }
                self.buttons.press(None);
                changed = true;
            }
            Some(Control::Line(_)) => {
                changed |= self.buttons.press(None);
            }
            other => changed |= self.buttons.press(other),
        }
        hidden || changed || said
    }

    pub fn release(&mut self) -> bool {
        self.report_updates.release();
        self.settle_report();
        let applied = self.take_report_applied();
        let hidden = self.tooltip.dismiss();
        // Both, so that whichever thumb was held is let go.
        if self.sidebar_scroll.release() | self.detail_scroll.release() {
            return true;
        }
        let hovered = self.hovered();
        let Some(control) = self.buttons.release(hovered.as_ref()) else {
            return hidden || applied;
        };
        self.activate(control);
        true
    }

    fn activate(&mut self, control: Control) {
        match control {
            Control::Search => {
                self.focus(Focus::Search);
                if let Some((x, _)) = self.pointer {
                    let area = layout::frame(self).search.text;
                    let index = self.text.index_at_offset(
                        self.search.text(),
                        theme::text_size(),
                        x - area.x,
                    );
                    self.search.place_caret(index);
                }
            }
            Control::ClearSearch => {
                self.search.clear();
                self.detail_scroll.reset();
                self.rebuild();
            }
            Control::Gaps => {
                self.show_gaps = !self.show_gaps;
                self.rebuild();
            }
            Control::Refresh => self.refresh(),
            Control::CopySection => self.copy_section(),
            Control::CopyChoice(choice) => self.choose_copy(choice),
            Control::OpenRow(line) => {
                let target = self.lines.get(line).and_then(|placed| match placed.line {
                    Line::Reading { group, row, .. } => {
                        self.report
                            .categories
                            .get(self.selected)?
                            .groups
                            .get(group)?
                            .rows
                            .get(row)?
                            .target
                    }
                    _ => None,
                });
                if let Some(target) = target {
                    self.open_section(target);
                }
            }
            Control::JumpSection(index) => {
                self.select(index);
            }
            Control::Branch(c, g, disclosure) => {
                let id = (c, g);
                let event = if disclosure {
                    self.tree.toggle(&id)
                } else {
                    self.tree.select(&id);
                    seeddesk_app_widgets::tree::Event::Selected(id)
                };
                self.tree_event(event);
            }
            // Intentional no-ops on release: Category activates on press, Line is non-interactive,
            // and Scrollbar is drag-held.
            Control::Category(_) | Control::Line(_) | Control::Scrollbar(_) => {}
        }
    }

    pub fn select(&mut self, index: usize) -> bool {
        if index >= self.report.categories.len() || index == self.selected {
            return false;
        }
        self.selected = index;
        self.tree.select(&(index, None));
        self.detail_scroll.reset();
        self.rebuild();
        self.reveal_selected();
        true
    }

    fn focus(&mut self, focus: Focus) -> bool {
        let changed = self.focus != focus;
        self.focus = focus;
        self.search.set_focused(focus == Focus::Search);
        changed
    }

    pub fn button_state(&self, control: Control) -> ButtonState {
        let hovered = self.hovered();
        self.buttons
            .state(&control, hovered.as_ref(), self.enabled(control))
    }

    /// Hovered toolbar button state for the shared frontend cursor; intentionally excludes list
    /// rows and scrollbars so they do not wear a pointing hand.
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        let control = self.hovered()?;
        match control {
            Control::ClearSearch
            | Control::Gaps
            | Control::Refresh
            | Control::CopySection
            | Control::OpenRow(_)
            | Control::JumpSection(_) => Some(self.button_state(control)),
            Control::CopyChoice(_)
            | Control::Category(_)
            | Control::Branch(..)
            | Control::Line(_)
            | Control::Search
            | Control::Scrollbar(_) => None,
        }
    }

    pub fn enabled(&self, control: Control) -> bool {
        match control {
            Control::ClearSearch => !self.search.is_empty(),
            Control::CopySection => self.shown() > 0,
            Control::OpenRow(line) => self
                .lines
                .get(line)
                .and_then(|placed| match placed.line {
                    Line::Reading { group, row, .. } => {
                        self.report
                            .categories
                            .get(self.selected)?
                            .groups
                            .get(group)?
                            .rows
                            .get(row)?
                            .target
                    }
                    _ => None,
                })
                .is_some_and(|target| self.report.position(target).is_some()),
            Control::JumpSection(index) => index < self.report.categories.len(),
            Control::CopyChoice(choice) => self
                .copy_menu
                .as_ref()
                .is_some_and(|menu| menu.choices().contains(&choice)),
            _ => true,
        }
    }

    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        let said = self.copy_feedback.take().is_some();
        if self.copy_menu.is_some() {
            return self.copy_menu_key(key) || said;
        }
        self.key_after_copy(key, modifiers, typed) || said
    }

    fn key_after_copy(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) -> bool {
        if self.focus != Focus::Search
            && modifiers.control
            && !modifiers.alt
            && matches!(
                key,
                Key::Left | Key::Right | Key::PageUp | Key::PageDown | Key::Home | Key::End
            )
        {
            return self.detail_key(key);
        }
        if self.focus == Focus::Sidebar
            && !modifiers.control
            && !modifiers.alt
            && matches!(
                key,
                Key::Up | Key::Down | Key::Left | Key::Right | Key::Home | Key::End | Key::Enter
            )
        {
            let event = self.tree.key(key);
            return self.tree_event(event);
        }
        let hidden = self.tooltip.dismiss();
        if hidden && key == Key::Escape {
            return true;
        }
        let changed = self.handle_key(key, modifiers, typed);
        hidden || changed
    }

    fn handle_key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        if self.table_key(key, modifiers, typed) {
            return true;
        }
        if self.focus == Focus::Search {
            return self.search_key(key, modifiers, typed);
        }
        if self.focus == Focus::Detail {
            match key {
                Key::Left | Key::Right | Key::PageUp | Key::PageDown | Key::Home | Key::End => {
                    return self.detail_key(key)
                }
                Key::Up => return self.detail_key(Key::Left),
                Key::Down => return self.detail_key(Key::Right),
                _ => {}
            }
        }
        self.sidebar_key(key, typed)
    }

    fn search_key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        if let Some(field_key) = text_field_key(key, typed, modifiers) {
            let changed = self.search.key(field_key, modifiers);
            if changed {
                self.detail_scroll.reset();
                self.rebuild();
            }
            return changed;
        }
        match key {
            Key::Enter => {
                if self.lines.is_empty() && !self.needle().is_empty() {
                    if let Some(index) = self.category_matches.iter().position(|&count| count > 0) {
                        self.select(index);
                        self.focus(Focus::Detail);
                        return true;
                    }
                }
                self.focus(Focus::Sidebar);
                true
            }
            Key::Tab | Key::Down => {
                self.focus(Focus::Sidebar);
                true
            }
            Key::PageUp | Key::PageDown => self.detail_key(key),
            Key::Character => {
                let Some(typed) = typed else {
                    return false;
                };
                if !self.search.insert(typed) {
                    return false;
                }
                self.detail_scroll.reset();
                self.rebuild();
                true
            }
            _ => false,
        }
    }

    fn sidebar_key(&mut self, key: Key, typed: Option<&str>) -> bool {
        match key {
            Key::Up => self.step(-1),
            Key::Down => self.step(1),
            Key::Left | Key::Right | Key::PageUp | Key::PageDown | Key::Home | Key::End => {
                self.detail_key(key)
            }
            Key::Tab => self.focus(Focus::Search),
            Key::Escape => {
                let emptied = self.search.clear();
                if emptied {
                    self.detail_scroll.reset();
                    self.rebuild();
                }
                emptied
            }
            // Typing anywhere in the window searches, which is what a person
            // does when they are looking for one line among two thousand.
            Key::Character => {
                let Some(typed) = typed else {
                    return false;
                };
                self.focus(Focus::Search);
                if !self.search.insert(typed) {
                    return true;
                }
                self.detail_scroll.reset();
                self.rebuild();
                true
            }
            _ => false,
        }
    }

    fn step(&mut self, by: i32) -> bool {
        if self.report.categories.is_empty() {
            return false;
        }
        let last = self.report.categories.len() - 1;
        let target = i32::try_from(self.selected).unwrap_or(0) + by;
        let target = usize::try_from(target.clamp(0, i32::try_from(last).unwrap_or(0)))
            .unwrap_or(0)
            .min(last);
        self.select(target)
    }
}

fn notch(bar: Bar) -> usize {
    let row = match bar {
        Bar::Sidebar => theme::category_height(),
        Bar::Detail => theme::row_height(),
    };
    WHEEL_ROWS * usize::try_from(row).unwrap_or(0)
}

impl seeddesk_app_widgets::field_input::Host for App {
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        if !(self.search.focused()) {
            return None;
        }
        let area = crate::layout::frame(self).search.text;
        Some(seeddesk_app_widgets::text_field_view!(
            self.search.field(),
            &self.text,
            area,
            theme::text_size()
        ))
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if self.hovered_at(x, y) == Some(Control::Search) {
            // Dismiss tooltip immediately on search-field press so it stays gone while dragging a
            // text selection.
            self.tooltip.dismiss();
            self.focus(Focus::Search);
            true
        } else {
            false
        }
    }
    fn text_field_mut(&mut self) -> Option<&mut seeddesk_app_widgets::field::Field> {
        if !(self.search.focused()) {
            return None;
        }
        Some(self.search.field_mut())
    }
    fn text_field_changed(&mut self) {
        self.detail_scroll.reset();
        self.rebuild();
    }
}

#[cfg(test)]
pub mod tests {
    #[test]
    fn a_copy_captured_before_refresh_never_reinterprets_a_line_index() {
        use crate::report::{Category, Group};
        let mut category = Category::new("storage", "Storage");
        let mut group = Group::new("Old disk", crate::app::App::PAGE_DEFINITION);
        group.row("Firmware", "old firmware");
        group.row("Serial", "deliberate serial");
        category.add(group);
        let mut app = App::with_report(
            Text::new().unwrap(),
            Machine::new(),
            Report {
                categories: vec![category],
            },
        );
        let reading = app.capture_copy_line(1).unwrap();
        let filtered = {
            app.search_for("firmware");
            app.capture_copy_section().unwrap()
        };
        assert_eq!(reading, filtered);
        assert!(!filtered.text.contains("deliberate serial"));
        app.refresh();
        app.finish_scan(Ok(Report::default()));
        assert!(app.capture_copy_section().is_none());
        app.request_copy(reading.clone());
        assert_eq!(app.take_copy_request(), Some(reading));
        assert!(app.take_copy_request().is_none());
        assert!(!app.reading());
    }

    #[test]
    fn reading_is_single_flight_and_a_newer_request_replaces_the_old_answer() {
        let (fixture, _scratch) = app("deferred-read");
        let mut app = App::new(Text::new().unwrap(), fixture.machine.clone());
        assert!(app.reading());
        assert!(app.report.categories.is_empty());
        let (first, _) = app.take_scan().unwrap();
        assert!(app.take_scan().is_none());
        app.refresh();
        app.refresh();
        app.scan_finished(first, Ok(fixture.report.clone()));
        assert!(
            app.report.categories.is_empty(),
            "the older request was superseded"
        );
        let (current, _) = app.take_scan().unwrap();
        assert!(app.take_scan().is_none());
        app.search.insert("disk");
        app.scan_finished(current, Ok(fixture.report.clone()));
        assert!(!app.reading());
        assert_eq!(app.needle(), "disk");
        let before = app.report.clone();
        app.refresh();
        app.finish_scan(Err("could not start".into()));
        assert_eq!(app.report, before);
        assert_eq!(app.scan_error.as_deref(), Some("could not start"));
        app.refresh();
        app.finish_scan(Ok(Report::default()));
        assert!(app.report.categories.is_empty());
        assert!(app.scan_error.is_none());
    }

    #[test]
    fn a_report_waits_for_hover_and_press_and_keeps_current_navigation() {
        let (mut app, _scratch) = app("report-protection");
        let storage = app.report.position("storage").unwrap();
        let frame = crate::layout::frame(&app);
        app.move_to(frame.detail_list.x + 5, frame.detail_list.y + 5);
        app.press();
        app.refresh();
        let mut incoming = app.report.clone();
        incoming.categories[storage].summary = "new snapshot".into();
        app.finish_scan(Ok(incoming));
        assert_ne!(app.report.categories[storage].summary, "new snapshot");
        app.select(storage);
        app.release();
        assert_ne!(app.report.categories[storage].summary, "new snapshot");
        app.pointer_left();
        assert_eq!(app.selected_id(), Some("storage"));
        assert_eq!(app.report.categories[storage].summary, "new snapshot");
    }

    #[test]
    fn branches_load_on_open_and_keys_select_a_group_without_losing_it_on_refresh() {
        let (mut app, _scratch) = app("tree-navigation");
        let index = app
            .report
            .categories
            .iter()
            .position(|c| !c.groups.is_empty())
            .unwrap();
        app.select(index);
        let before = app.tree.rows().len();
        assert!(app.plain_key(Key::Right));
        assert_eq!(
            app.tree.rows().len(),
            before + app.report.categories[index].groups.len()
        );
        assert!(app.plain_key(Key::Down));
        assert_eq!(app.tree.selected(), Some(&(index, Some(0))));
        app.refresh();
        let (epoch, machine) = app.take_scan().expect("requested refresh");
        app.scan_finished(epoch, Ok(probe::report(&machine)));
        assert_eq!(app.tree.selected(), Some(&(index, Some(0))));
        assert!(app.plain_key(Key::Left));
        assert_eq!(app.tree.selected(), Some(&(index, None)));
        assert!(app.plain_key(Key::Left));
        assert_eq!(app.tree.rows().len(), before);
    }

    #[test]
    fn shared_search_input_leaves_the_clear_button_clickable() {
        use seeddesk_app_widgets::field_input::{Clipboard, Input};
        let (mut app, _scratch) = app("shared-search-clear");
        app.search.insert("disk");
        app.focus(Focus::Search);
        let clear = crate::layout::frame(&app).search.clear.expect("a cross");
        let mut input = Input::new(Clipboard::default());
        input.focus(&mut app, true);
        let x = f64::from(clear.x + clear.width / 2);
        let y = f64::from(clear.y + clear.height / 2);
        assert!(!input.press(&mut app, x, y, false));
        app.pointer_moved(x, y);
        assert!(app.press());
        assert!(app.release());
        assert!(app.search.is_empty());
    }

    use super::{App, Bar, Control, Focus, Key, Line};
    use crate::machine::Machine;
    use crate::probe;
    use crate::report::{Report, Tone};
    use crate::scratch::Scratch;
    use crate::text::Text;
    use crate::theme;
    use seeddesk_app_widgets::scroll_view::{ScrollView, Wheel};
    use seeddesk_ui::ButtonState;

    pub fn machine(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("app-{name}"));
        let block = |index: u32, core: u32| {
            format!(
                "processor\t: {index}\nvendor_id\t: AuthenticAMD\ncpu family\t: 25\nmodel\t\t: 33\n\
                 model name\t: A Test Processor\nstepping\t: 0\nmicrocode\t: 0xa001234\n\
                 cpu MHz\t\t: 4200.000\ncache size\t: 1024 KB\nphysical id\t: 0\n\
                 core id\t\t: {core}\ncpu cores\t: 2\nbogomips\t: 7985.12\n\
                 flags\t\t: fpu vme de pse tsc msr avx avx2 aes sha_ni rdrand rdseed fma\n\
                 bugs\t\t: spectre_v1 spectre_v2\naddress sizes\t: 48 bits physical, 48 bits virtual\n\n"
            )
        };
        let cpuinfo: String = [(0, 0), (1, 0), (2, 1), (3, 1)]
            .into_iter()
            .map(|(index, core)| block(index, core))
            .collect();
        scratch.write_all(&[
            ("sys/class/dmi/id/sys_vendor", "Test Systems\n"),
            ("sys/class/dmi/id/product_name", "Workbench\n"),
            ("etc/os-release", "PRETTY_NAME=\"Test Linux\"\n"),
            ("proc/sys/kernel/osrelease", "7.0.0-test\n"),
            ("proc/sys/kernel/hostname", "workbench\n"),
            ("proc/uptime", "3600.0 900.0\n"),
            ("proc/cpuinfo", &cpuinfo),
            ("sys/devices/system/cpu/online", "0-3\n"),
            ("sys/devices/system/cpu/present", "0-3\n"),
            ("sys/devices/system/cpu/possible", "0-3\n"),
            ("sys/devices/system/cpu/smt/active", "1\n"),
            ("proc/loadavg", "1.24 0.88 0.61 2/1843 998877\n"),
            (
                "proc/stat",
                "cpu  1 2 3\nctxt 123456789\nprocesses 45678\nprocs_running 3\nprocs_blocked 0\n",
            ),
            (
                "proc/meminfo",
                "MemTotal: 8388608 kB\nMemAvailable: 4194304 kB\n",
            ),
            ("sys/class/drm/card0/device/vendor", "0x1002\n"),
            ("sys/class/drm/card0/device/uevent", "DRIVER=amdgpu\n"),
            ("sys/class/drm/card0-DP-1/status", "connected\n"),
            ("sys/class/drm/card0-DP-1/modes", "3440x1440\n"),
            ("sys/block/nvme0n1/size", "3907029168\n"),
            (
                "sys/block/nvme0n1/device/model",
                "Acme SSD Rapid 9000 2TB\n",
            ),
            ("sys/block/nvme0n1/queue/rotational", "0\n"),
            ("sys/class/net/enp1s0/operstate", "up\n"),
            ("sys/class/net/enp1s0/address", "02:00:00:00:00:01\n"),
            ("sys/class/net/enp1s0/mtu", "1500\n"),
        ]);
        for (cpu, core) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
            let base = format!("sys/devices/system/cpu/cpu{cpu}");
            let core_line = format!("{core}\n");
            scratch.write_under(
                &base,
                &[
                    ("topology/physical_package_id", "0\n"),
                    ("topology/die_id", "0\n"),
                    ("topology/core_id", &core_line),
                    ("cpufreq/scaling_cur_freq", "4200000\n"),
                    ("cpufreq/scaling_driver", "amd-pstate-epp\n"),
                    ("cpufreq/scaling_governor", "powersave\n"),
                    ("cpufreq/cpuinfo_min_freq", "400000\n"),
                    ("cpufreq/cpuinfo_max_freq", "5100000\n"),
                ],
            );
            for (index, level, kind, size) in [
                (0, "1\n", "Data\n", "48K\n"),
                (1, "1\n", "Instruction\n", "32K\n"),
                (2, "2\n", "Unified\n", "1024K\n"),
                (3, "3\n", "Unified\n", "32768K\n"),
            ] {
                scratch.write_under(
                    &format!("{base}/cache/index{index}"),
                    &[
                        ("level", level),
                        ("type", kind),
                        ("size", size),
                        ("ways_of_associativity", "12\n"),
                        ("coherency_line_size", "64\n"),
                        ("shared_cpu_list", &core_line),
                    ],
                );
            }
        }
        scratch.write_under(
            "sys/devices/system/cpu/vulnerabilities",
            &[
                ("meltdown", "Not affected\n"),
                ("spectre_v1", "Mitigation: usercopy barriers\n"),
                ("spectre_v2", "Mitigation: Enhanced IBRS\n"),
                ("retbleed", "Not affected\n"),
                ("srbds", "Not affected\n"),
                ("mds", "Not affected\n"),
            ],
        );
        scratch
    }

    pub fn app(name: &str) -> (App, Scratch) {
        let scratch = machine(name);
        let machine = scratch.machine();
        let report = probe::report(&machine);
        let mut app = App::with_report(
            Text::new().expect("the compiled-in font parses"),
            machine,
            report,
        );
        app.resized(1040, 700);
        (app, scratch)
    }

    #[track_caller]
    fn select_long_page(app: &mut App) {
        app.select_longest();
        app.focus(Focus::Detail);
        assert!(
            app.detail_extent().scrolls(),
            "the longest page fits the window, so nothing about scrolling is proved"
        );
    }

    fn select_page_with_gaps(app: &mut App) {
        let with_gaps = (0..app.report.categories.len())
            .find(|index| {
                app.report.categories[*index]
                    .groups
                    .iter()
                    .any(|group| group.rows.iter().any(|row| row.tone == Tone::Absent))
            })
            .expect("a page with a gap on it");
        app.select(with_gaps);
    }

    fn titles(app: &App) -> Vec<&str> {
        app.report
            .categories
            .iter()
            .map(|category| category.title.as_str())
            .collect()
    }

    #[test]
    fn the_window_opens_on_the_first_page_with_it_already_built() {
        let (app, _scratch) = app("opens");
        assert!(titles(&app).contains(&"Overview"));
        assert_eq!(app.selected, 0);
        assert_eq!(app.selected_id(), Some("overview"));
        assert!(app.shown() > 0);
        assert!(app.content_height > 0);
        assert_eq!(app.focus, Focus::Sidebar);
        assert!(app.show_gaps);
    }

    #[test]
    fn larger_text_rebuilds_cached_rows_without_resizing_the_window() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _reset = Reset;
        let (mut app, _scratch) = app("appearance-rows");
        let before = app.content_height;
        let window = (app.width, app.height);
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = TextSize::LARGEST;
        appearance::adopt(snapshot);
        app.appearance_changed();
        assert_eq!((app.width, app.height), window);
        assert!(app.content_height > before);
        let mut top = 0;
        for (index, placed) in app.lines.iter().enumerate() {
            assert_eq!(placed.top, top);
            if let Line::Reading { group, row, .. } = placed.line {
                assert_eq!(
                    placed.height,
                    theme::row_height() * app.value_lines[&(group, row)].len() as i32
                );
            }
            assert_eq!(app.line_at(placed.top + placed.height / 2), Some(index));
            top = placed.bottom();
        }
        assert_eq!(app.content_height, top);
    }

    #[test]
    fn every_line_of_the_page_stands_exactly_under_the_one_before_it() {
        let (mut app, _scratch) = app("stacked");
        app.select_id("processor");
        assert!(app.lines.len() > 10);
        let mut expected = 0;
        for placed in &app.lines {
            assert_eq!(placed.top, expected, "a line does not follow the last one");
            assert!(placed.height > 0);
            expected = placed.bottom();
        }
        assert_eq!(app.content_height, expected);
        assert_eq!(app.lines[0].line, Line::Heading { group: 0 });
    }

    #[test]
    fn a_pixel_of_the_page_belongs_to_exactly_one_line() {
        let (mut app, _scratch) = app("pixels");
        app.select_id("processor");
        assert_eq!(app.line_at(-1), None);
        assert_eq!(app.line_at(0), Some(0));
        assert_eq!(app.line_at(theme::group_header_height()), Some(1));
        assert_eq!(app.line_at(app.content_height), None);
        for (index, placed) in app.lines.iter().enumerate() {
            assert_eq!(app.line_at(placed.top), Some(index));
            assert_eq!(app.line_at(placed.bottom() - 1), Some(index));
        }
    }

    #[test]
    fn selecting_a_kind_of_device_shows_it_and_starts_at_its_top() {
        let (mut app, _scratch) = app("select");
        let storage = app.report.position("storage").expect("a storage page");
        app.detail_scroll = ScrollView::at(40);
        assert!(app.select(storage));
        assert_eq!(app.selected_id(), Some("storage"));
        assert_eq!(
            app.detail_scroll.offset(),
            0,
            "a new page starts at its top"
        );
        assert!(!app.select(storage), "selecting it again changes nothing");
    }

    #[test]
    fn the_arrow_keys_walk_the_sidebar_and_stop_at_both_ends() {
        let (mut app, _scratch) = app("arrows");
        let last = app.report.categories.len() - 1;
        assert!(app.plain_key(Key::Down));
        assert_eq!(app.selected, 1);
        assert!(app.plain_key(Key::Up));
        assert_eq!(app.selected, 0);
        assert!(
            !app.plain_key(Key::Up),
            "the first page has nothing above it"
        );
        for _ in 0..last + 4 {
            app.plain_key(Key::Down);
        }
        assert_eq!(app.selected, last);
    }

    #[test]
    fn searching_narrows_every_page_and_says_how_many_are_left() {
        let (mut app, _scratch) = app("search");
        let before = app.shown();
        app.select_id("processor");
        assert!(app.type_key("vendor"));
        assert_eq!(app.focus, Focus::Search, "typing anywhere searches");
        assert_eq!(app.needle(), "vendor");
        assert!(app.shown() > 0);
        assert!(
            app.shown() < before + app.report.rows(),
            "a search that narrowed nothing is not a search"
        );
        for placed in &app.lines {
            if let Line::Reading { group, row, .. } = placed.line {
                let category = &app.report.categories[app.selected];
                let group = &category.groups[group];
                let search = seeddesk_app_ui::search::Query::new("vendor");
                assert!(
                    crate::report::group_matches(group, &search)
                        || group.rows[row].matches(group, &search),
                    "{:?} does not match the search",
                    group.rows[row].label
                );
            }
        }
    }

    #[test]
    fn escape_empties_the_search_and_then_gives_the_keys_back_to_the_sidebar() {
        let (mut app, _scratch) = app("escape");
        app.type_key("x");
        assert_eq!(app.focus, Focus::Search);
        assert!(app.plain_key(Key::Escape));
        assert_eq!(app.needle(), "");
        assert_eq!(
            app.focus,
            Focus::Search,
            "the first Escape empties the box, as in every search box"
        );
        assert!(app.plain_key(Key::Escape));
        assert_eq!(
            app.focus,
            Focus::Sidebar,
            "and the next hands the keys back"
        );
    }

    #[test]
    fn the_shortcut_for_the_search_box_works_wherever_the_keys_are() {
        let (mut app, _scratch) = app("shortcut");
        assert!(app.ctrl_key(Key::Character, Some("f")));
        assert_eq!(app.focus, Focus::Search);
        assert_eq!(app.needle(), "", "the shortcut is not typed into the box");

        app.type_key("ab");
        app.plain_key(Key::Tab);
        assert_eq!(app.focus, Focus::Sidebar);
        assert!(app.ctrl_key(Key::Character, Some("f")));
        assert_eq!(app.search.field().selected(), "ab");
    }

    #[test]
    fn hiding_the_gaps_leaves_only_the_readings_the_machine_answered() {
        let (mut app, _scratch) = app("gaps");
        select_page_with_gaps(&mut app);
        let with_gaps = app.shown();
        app.show_gaps = false;
        app.rebuild();
        let without = app.shown();
        assert!(
            without < with_gaps,
            "this machine answered every reading, so the test proves nothing"
        );
        for placed in &app.lines {
            if let Line::Reading { group, row, .. } = placed.line {
                assert_ne!(
                    app.report.categories[app.selected].groups[group].rows[row].tone,
                    Tone::Absent
                );
            }
        }
    }

    #[test]
    fn a_page_that_matches_nothing_is_an_empty_page_rather_than_a_wrong_one() {
        let (mut app, _scratch) = app("nomatch");
        app.type_key("nothing on this machine");
        assert_eq!(app.shown(), 0);
        assert!(app.lines.is_empty());
        assert_eq!(app.content_height, 0);
        assert!(!app.detail_extent().scrolls());
    }

    #[test]
    fn a_refresh_keeps_the_page_somebody_is_looking_at() {
        let (mut app, _scratch) = app("refresh");
        app.select_id("storage");
        app.refresh();
        let (epoch, machine) = app.take_scan().expect("requested refresh");
        app.scan_finished(epoch, Ok(probe::report(&machine)));
        assert_eq!(
            app.selected_id(),
            Some("storage"),
            "a refresh must not move the reader to another page"
        );
    }

    #[test]
    fn the_page_scrolls_no_further_than_it_reaches() {
        let (mut app, _scratch) = app("scroll");
        select_long_page(&mut app);
        assert_eq!(app.detail_scroll.offset(), 0);
        assert!(
            !app.plain_key(Key::PageUp),
            "there is nothing above the top"
        );
        assert!(!app.plain_key(Key::Left));
        assert!(app.plain_key(Key::End));
        assert_eq!(app.detail_scroll.offset(), app.detail_extent().furthest());
        assert!(
            !app.plain_key(Key::PageDown),
            "and nothing below the bottom"
        );
        assert!(!app.plain_key(Key::Right));
        assert!(app.plain_key(Key::Home));
        assert_eq!(app.detail_scroll.offset(), 0);
    }

    #[test]
    fn clicking_the_readings_gives_page_keys_and_control_scrolls_without_leaving_the_tree() {
        let (mut app, _scratch) = app("page-focus");
        select_long_page(&mut app);
        app.focus(Focus::Sidebar);
        let page = crate::layout::frame(&app).detail_list;
        app.click_at(page.centre_x(), page.centre_y());
        assert_eq!(app.focus, Focus::Detail);
        let selected = app.tree.selected().cloned();
        assert!(app.plain_key(Key::End));
        assert_eq!(app.tree.selected().cloned(), selected);
        app.focus(Focus::Sidebar);
        assert!(app.ctrl_key(Key::Home, None));
        assert_eq!(app.detail_scroll.offset(), 0);
        assert_eq!(app.tree.selected().cloned(), selected);
    }

    #[test]
    fn a_page_down_keeps_the_last_row_of_the_page_before_in_sight() {
        let (mut app, _scratch) = app("page-down");
        select_long_page(&mut app);
        assert!(app.plain_key(Key::PageDown));
        let shown = crate::layout::frame(&app).detail_list.height;
        assert_eq!(
            app.detail_scroll.offset(),
            usize::try_from(shown - theme::row_height())
                .unwrap()
                .min(app.detail_extent().furthest())
        );
        assert!(app.plain_key(Key::PageUp));
        assert_eq!(app.detail_scroll.offset(), 0);
    }

    #[test]
    fn the_pointer_finds_the_control_it_is_standing_on() {
        let (mut app, _scratch) = app("pointer");
        let frame = crate::layout::frame(&app);
        app.move_to(frame.refresh.x + 4, frame.refresh.centre_y());
        assert_eq!(app.hovered(), Some(Control::Refresh));
        app.move_to(
            frame.sidebar_list.x + 30,
            frame.sidebar_list.y + theme::category_height() + 4,
        );
        assert_eq!(app.hovered(), Some(Control::Category(1)));
        app.move_to(frame.detail_list.x + 10, frame.detail_list.y + 4);
        assert_eq!(app.hovered(), Some(Control::Line(0)));
        assert!(app.pointer_left());
        assert_eq!(app.hovered(), None);
    }

    #[test]
    fn pressing_a_kind_of_device_shows_it() {
        let (mut app, _scratch) = app("press");
        let frame = crate::layout::frame(&app);
        app.click_at(
            frame.sidebar_list.x + 30,
            frame.sidebar_list.y + theme::category_height() * 2 + 4,
        );
        assert_eq!(app.selected, 2);
    }

    #[test]
    fn pressing_refresh_reads_the_machine_again() {
        let (mut app, _scratch) = app("press-refresh");
        let frame = crate::layout::frame(&app);
        app.move_to(frame.refresh.x + 4, frame.refresh.centre_y());
        assert_eq!(app.button_state(Control::Refresh), ButtonState::Hovered);
        app.press();
        assert_eq!(app.button_state(Control::Refresh), ButtonState::Pressed);
        assert_eq!(app.hovered_button_state(), Some(ButtonState::Pressed));
        app.release();
        assert_eq!(app.button_state(Control::Refresh), ButtonState::Hovered);
        assert_eq!(app.selected_id(), Some("overview"));
    }

    #[test]
    fn only_the_toolbar_buttons_wear_the_pointing_hand() {
        let (mut app, _scratch) = app("hand");
        let frame = crate::layout::frame(&app);
        app.move_to(frame.gaps.x + 4, frame.gaps.centre_y());
        assert_eq!(app.hovered_button_state(), Some(ButtonState::Hovered));
        app.move_to(frame.sidebar_list.x + 10, frame.sidebar_list.y + 4);
        assert_eq!(
            app.hovered_button_state(),
            None,
            "a row of a list is selected, not pressed"
        );
    }

    #[test]
    fn the_clear_button_is_only_there_to_be_pressed_when_there_is_a_search() {
        let (mut app, _scratch) = app("clear");
        assert!(!app.enabled(Control::ClearSearch));
        assert_eq!(
            app.button_state(Control::ClearSearch),
            ButtonState::Disabled
        );
        app.type_key("disk");
        assert!(app.enabled(Control::ClearSearch));
        let clear = crate::layout::frame(&app).search.clear.expect("a cross");
        app.move_to(clear.x + 2, clear.centre_y());
        assert_eq!(app.hovered(), Some(Control::ClearSearch));
        app.press();
        app.release();
        assert_eq!(app.needle(), "");
    }

    #[test]
    fn pressing_the_gaps_button_turns_the_unanswered_readings_off_and_on() {
        let (mut app, _scratch) = app("gapsbutton");
        select_page_with_gaps(&mut app);
        let frame = crate::layout::frame(&app);
        app.move_to(frame.gaps.x + 4, frame.gaps.centre_y());
        let before = app.shown();
        app.press();
        app.release();
        assert!(!app.show_gaps);
        assert!(app.shown() < before);
        app.press();
        app.release();
        assert!(app.show_gaps);
        assert_eq!(app.shown(), before);
    }

    #[test]
    fn taking_hold_of_the_page_scrollbar_moves_the_page() {
        let (mut app, _scratch) = app("thumb");
        select_long_page(&mut app);
        let frame = crate::layout::frame(&app);
        assert!(
            !frame.detail_bar.thumb.is_empty(),
            "a page that scrolls has a thumb"
        );
        // The whole bar is the target, not the thumb riding it: a press below
        // the thumb takes the page there rather than doing nothing.
        let below = (frame.detail_bar.thumb.bottom() + 4).min(frame.detail_bar.track.bottom() - 1);
        app.move_to(frame.detail_bar.track.x + 1, below);
        assert_eq!(app.hovered(), Some(Control::Scrollbar(Bar::Detail)));
        app.press();
        assert!(app.detail_scroll.held());
        assert!(
            app.detail_scroll.offset() > 0,
            "the press alone takes the page to where it was pressed"
        );
        app.move_to(
            frame.detail_bar.track.x + 1,
            frame.detail_bar.track.bottom(),
        );
        assert_eq!(app.detail_scroll.offset(), app.detail_extent().furthest());
        app.move_to(frame.detail_bar.track.x + 1, frame.detail_bar.track.y);
        assert_eq!(app.detail_scroll.offset(), 0, "and back to the top again");
        app.release();
        assert!(!app.holding());
    }

    #[test]
    fn a_wheel_notch_moves_the_page_the_way_it_was_turned() {
        let (mut app, _scratch) = app("wheel-direction");
        select_long_page(&mut app);
        let frame = crate::layout::frame(&app);
        app.move_to(frame.detail_list.x + 10, frame.detail_list.centre_y());
        assert!(app.wheel(Wheel::notches(1)));
        assert_eq!(
            app.detail_scroll.pixels(),
            theme::row_height() * 3,
            "a notch away from the reader goes three rows further down the page"
        );
        assert!(app.wheel(Wheel::notches(-1)));
        assert_eq!(
            app.detail_scroll.offset(),
            0,
            "and a notch back comes back up"
        );
        assert!(
            !app.wheel(Wheel::notches(-1)),
            "there is nothing above the top"
        );
    }

    #[test]
    fn a_touchpad_moves_the_page_as_far_as_it_was_stroked() {
        let (mut app, _scratch) = app("touchpad");
        select_long_page(&mut app);
        let frame = crate::layout::frame(&app);
        app.move_to(frame.detail_list.x + 10, frame.detail_list.centre_y());
        assert!(app.wheel(Wheel::pixels(7.5)));
        assert_eq!(
            app.detail_scroll.offset(),
            7,
            "the page stays under the fingers rather than jumping a row at a time"
        );
        assert!(app.wheel(Wheel::pixels(0.5)));
        assert_eq!(app.detail_scroll.offset(), 8);
        assert!(app.wheel(Wheel::pixels(-7.5)));
        assert!(app.wheel(Wheel::pixels(-0.5)));
        assert_eq!(app.detail_scroll.offset(), 0);
    }

    #[test]
    fn touchpad_fractions_survive_motion_but_not_a_new_target_or_page() {
        let (mut app, _scratch) = app("touchpad-fractions");
        select_long_page(&mut app);
        let frame = crate::layout::frame(&app);
        let detail = (frame.detail_list.x + 10, frame.detail_list.centre_y());
        app.move_to(detail.0, detail.1);
        assert!(!app.wheel(Wheel::pixels(0.5)));
        app.move_to(detail.0 + 1, detail.1);
        assert!(app.wheel(Wheel::pixels(0.5)));
        assert_eq!(app.detail_scroll.offset(), 1);
        assert!(!app.wheel(Wheel::pixels(0.75)));
        assert!(!app.wheel(Wheel::pixels(-0.5)));
        assert!(app.wheel(Wheel::pixels(0.75)));
        assert_eq!(app.detail_scroll.offset(), 2);
        for reset in 0..4 {
            assert!(!app.wheel(Wheel::pixels(0.5)));
            match reset {
                0 => {
                    app.pointer_left();
                }
                1 => app.rebuild(),
                2 => {
                    app.move_to(frame.sidebar.x + 10, frame.sidebar.centre_y());
                    app.wheel(Wheel::pixels(0.5));
                }
                _ => {
                    app.click_at(frame.detail_bar.track.x, frame.detail_bar.track.centre_y());
                }
            }
            app.move_to(detail.0, detail.1);
            let offset = app.detail_scroll.offset();
            assert!(!app.wheel(Wheel::pixels(0.5)));
            assert_eq!(app.detail_scroll.offset(), offset);
            assert!(app.wheel(Wheel::pixels(0.5)));
        }
    }

    #[test]
    fn the_wheel_moves_whichever_list_it_is_over() {
        let (mut app, _scratch) = app("wheel");
        select_long_page(&mut app);
        let frame = crate::layout::frame(&app);
        app.move_to(frame.detail_list.x + 10, frame.detail_list.centre_y());
        assert!(app.wheel(Wheel::notches(1)));
        assert!(app.detail_scroll.offset() > 0);
        let page = app.detail_scroll.offset();
        app.move_to(frame.sidebar.x + 10, frame.sidebar.centre_y());
        app.wheel(Wheel::notches(1));
        assert_eq!(
            app.detail_scroll.offset(),
            page,
            "the wheel over the sidebar must not move the page"
        );
    }

    #[test]
    fn fractional_packets_stay_in_their_list_and_a_notch_drops_the_fraction() {
        let (mut app, _scratch) = app("independent-fractions");
        select_long_page(&mut app);
        app.resized(1040, theme::MINIMUM_HEIGHT as i32);
        for index in 0..app.report.categories.len() {
            let event = app.tree.toggle(&(index, None));
            app.tree_event(event);
        }
        let frame = crate::layout::frame(&app);
        assert!(frame.sidebar_extent.scrolls());
        let sidebar = (frame.sidebar_list.x + 10, frame.sidebar_list.centre_y());
        let detail = (frame.detail_list.x + 10, frame.detail_list.centre_y());
        let (sidebar_start, detail_start) =
            (app.sidebar_scroll.offset(), app.detail_scroll.offset());
        app.move_to(sidebar.0, sidebar.1);
        app.wheel(Wheel::pixels(0.5));
        app.wheel(Wheel::pixels(0.5));
        assert_eq!(app.sidebar_scroll.offset(), sidebar_start + 1);
        assert_eq!(app.detail_scroll.offset(), detail_start);
        app.move_to(detail.0, detail.1);
        app.wheel(Wheel::pixels(0.5));
        app.wheel(Wheel::pixels(0.5));
        assert_eq!(app.detail_scroll.offset(), detail_start + 1);
        assert_eq!(app.sidebar_scroll.offset(), sidebar_start + 1);
        for (at, bar) in [(sidebar, Bar::Sidebar), (detail, Bar::Detail)] {
            app.move_to(at.0, at.1);
            let (view, _, _) = app.list(bar);
            let before = view.offset();
            app.wheel(Wheel::pixels(0.5));
            app.wheel(Wheel::notches(1));
            assert_eq!(app.list(bar).0.offset(), before + super::notch(bar));
            // A notch also discards the previous fractional packet.
            app.wheel(Wheel::pixels(0.5));
            assert_eq!(app.list(bar).0.offset(), before + super::notch(bar));
        }
    }

    #[test]
    fn a_window_can_never_be_made_too_small_to_lay_out() {
        let (mut app, _scratch) = app("small");
        app.resized(10, 10);
        assert_eq!(app.width, theme::MINIMUM_WIDTH as i32);
        assert_eq!(app.height, theme::MINIMUM_HEIGHT as i32);
        let frame = crate::layout::frame(&app);
        assert!(!frame.detail_list.is_empty());
        assert!(!frame.sidebar_list.is_empty());
    }
}

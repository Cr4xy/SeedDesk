//! What the window has to say, before anything decides where to put it.
//!
//! A report is the whole of this app's answer: a list of categories, each one a
//! list of groups, each group a list of readings. Nothing in it knows about
//! pixels, and nothing in it reads a file — [`crate::probe`] fills it in and
//! [`crate::layout`] and [`crate::paint`] lay it out, which is what lets a test
//! build a machine, describe it, and check every line of the description
//! without a compositor anywhere near it.
//!
//! Every group carries the [`WidgetSource`] of the code that produced it, so
//! **Point at...** on one reading arrives at the function that read that kernel
//! file rather than at the table that drew it.

use crate::locale::Label;
use crate::locale::Presentation;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_ui::search::Query;

pub const ABSENT: &str = "\u{2014}";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Normal,
    Good,
    Bad,
    Absent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BarScale {
    /// Higher values indicate heavier load or fuller usage (green -> amber -> red).
    #[default]
    Load,
    /// Remaining battery charge: low charge warns (red <= 15%, amber <= 30%, else green).
    Charge,
    /// Battery capacity health: low health warns (red < 60%, amber < 80%, else green).
    Health,
    /// Non-alarming proportion such as display brightness.
    Neutral,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub fraction: f64,
    pub scale: BarScale,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub label: String,
    pub label_message: Option<Presentation>,
    pub value: String,
    pub value_message: Option<Presentation>,
    pub tone: Tone,
    /// A typed explanation for dynamically named readings, such as sensor channels.
    pub help: Option<crate::help::HelpKey>,
    pub bar: Option<Bar>,
    /// Optional target category ID opened by an explicit action button on this row.
    pub target: Option<&'static str>,
}

impl Row {
    pub fn display_label(&self) -> std::borrow::Cow<'_, str> {
        crate::locale::display(&self.label, &self.label_message)
    }
    pub fn display_value(&self) -> std::borrow::Cow<'_, str> {
        crate::locale::display(&self.value, &self.value_message)
    }
    /// Matches if the query hits the row's label, value, or parent group, allowing cross-field
    /// searches like "nvme firmware".
    pub fn matches(&self, group: &Group, search: &Query) -> bool {
        search.matches_any([
            &self.display_label(),
            &self.display_value(),
            &group.display_title(),
            group.note.as_deref().unwrap_or_default(),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct Group {
    pub title: String,
    pub title_message: Option<Presentation>,
    pub note: Option<String>,
    pub rows: Vec<Row>,
    pub source: WidgetSource,
}

impl Group {
    /// The exact rows this group displays under the current filters. Copy and
    /// layout share this choice; neither performs another hardware read.
    pub fn visible_rows(&self, search: &Query, show_gaps: bool) -> Vec<usize> {
        let whole = search.is_empty() || group_matches(self, search);
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| show_gaps || row.tone != Tone::Absent)
            .filter(|(_, row)| whole || row.matches(self, search))
            .map(|(row, _)| row)
            .collect()
    }

    pub fn visible_match_count(&self, search: &Query, show_gaps: bool) -> usize {
        let whole = search.is_empty() || group_matches(self, search);
        self.rows
            .iter()
            .filter(|row| show_gaps || row.tone != Tone::Absent)
            .filter(|row| whole || row.matches(self, search))
            .count()
    }

    pub fn display_title(&self) -> std::borrow::Cow<'_, str> {
        crate::locale::display(&self.title, &self.title_message)
    }
    /// The title is tidied like every reading, because a device names itself:
    /// an input device's or battery's own name heads its panel.
    pub fn new(title: impl Into<Label>, source: WidgetSource) -> Self {
        let title = title.into();
        Self {
            title: crate::format::tidy(&title.raw).unwrap_or_else(|| ABSENT.to_owned()),
            title_message: title.message,
            note: None,
            rows: Vec::new(),
            source,
        }
    }

    pub fn noted(mut self, note: impl Into<String>) -> Self {
        self.note = crate::format::tidy(&note.into());
        self
    }

    /// True if any row is non-Absent; all-Absent groups are omitted rather than showing an empty
    /// "unsupported" panel.
    pub fn answered(&self) -> bool {
        self.rows.iter().any(|row| row.tone != Tone::Absent)
    }

    pub fn row(&mut self, label: impl Into<Label>, value: impl Into<Label>) {
        self.push(label, value, Tone::Normal, None);
    }

    pub fn toned(&mut self, label: impl Into<Label>, value: impl Into<Label>, tone: Tone) {
        self.push(label, value, tone, None);
    }

    /// A driver-named reading whose meaning comes from the probe, not its label.
    pub fn explained(
        &mut self,
        label: impl Into<Label>,
        value: impl Into<Label>,
        tone: Tone,
        help: crate::help::HelpKey,
    ) {
        self.push(label, value, tone, None);
        self.rows.last_mut().expect("the row just inserted").help = Some(help);
    }

    pub fn bar(&mut self, label: impl Into<Label>, value: impl Into<Label>, fraction: f64) {
        self.bar_scaled(label, value, fraction, BarScale::Load);
    }

    pub fn bar_scaled(
        &mut self,
        label: impl Into<Label>,
        value: impl Into<Label>,
        fraction: f64,
        scale: BarScale,
    ) {
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.push(label, value, Tone::Normal, Some(Bar { fraction, scale }));
    }

    /// A reading paired with an explicit button that opens another section.
    pub fn linked(
        &mut self,
        label: impl Into<Label>,
        value: impl Into<Label>,
        tone: Tone,
        target: &'static str,
    ) {
        self.push(label, value, tone, None);
        self.rows.last_mut().expect("the row just inserted").target = Some(target);
    }

    /// Emits an Absent row when value is None so missing expected readings remain visible ("machine
    /// does not say") instead of silently disappearing.
    pub fn maybe<V: Into<Label>>(&mut self, label: impl Into<Label>, value: Option<V>) {
        match value {
            Some(value) => self.push(label, value, Tone::Normal, None),
            None => self.push(label, ABSENT, Tone::Absent, None),
        }
    }

    /// Omits the row when value is None; use only for driver-specific/optional attributes (e.g.
    /// hwmon channels) where absence carries no meaning, and use Self::maybe otherwise.
    pub fn optional<V: Into<Label>>(&mut self, label: impl Into<Label>, value: Option<V>) {
        if let Some(value) = value {
            self.push(label, value, Tone::Normal, None);
        }
    }

    fn push(
        &mut self,
        label: impl Into<Label>,
        value: impl Into<Label>,
        tone: Tone,
        bar: Option<Bar>,
    ) {
        // Tidy labels as well as values: driver-supplied names (e.g. hwmon channels) can contain
        // control characters like tabs that break row layout.
        let label = label.into();
        let value = value.into();
        let label_raw = crate::format::tidy(&label.raw).unwrap_or_else(|| ABSENT.to_owned());
        let value_raw = crate::format::tidy(&value.raw).unwrap_or_else(|| ABSENT.to_owned());
        self.rows.push(Row {
            label: label_raw,
            label_message: label.message,
            value: value_raw,
            value_message: value.message,
            tone,
            help: None,
            bar,
            target: None,
        });
    }
}

impl PartialEq for Row {
    fn eq(&self, other: &Self) -> bool {
        (
            self.label.as_str(),
            self.value.as_str(),
            self.tone,
            self.help,
            self.bar,
            self.target,
        ) == (
            other.label.as_str(),
            other.value.as_str(),
            other.tone,
            other.help,
            other.bar,
            other.target,
        )
    }
}
impl PartialEq for Group {
    fn eq(&self, other: &Self) -> bool {
        self.title == other.title
            && self.note == other.note
            && self.rows == other.rows
            && self.source == other.source
    }
}
#[derive(Clone, Debug)]
pub struct Category {
    /// A stable name, used by tests and by the window to keep the selected page
    /// selected across a refresh even when the machine changed underneath it.
    pub id: &'static str,
    pub title: String,
    pub title_message: Option<Presentation>,
    pub summary: String,
    pub summary_message: Option<Presentation>,
    pub groups: Vec<Group>,
}

impl Category {
    pub fn display_title(&self) -> std::borrow::Cow<'_, str> {
        crate::locale::display(&self.title, &self.title_message)
    }
    pub fn display_summary(&self) -> std::borrow::Cow<'_, str> {
        crate::locale::display(&self.summary, &self.summary_message)
    }
    pub fn summary_label(&self) -> Label {
        Label {
            raw: self.summary.clone(),
            message: self.summary_message.clone(),
        }
    }
    pub fn set_summary(&mut self, summary: Label) {
        self.summary = crate::format::inert(&summary.raw);
        self.summary_message = summary.message;
    }
    pub fn new(id: &'static str, title: impl Into<Label>) -> Self {
        let title = title.into();
        Self {
            id,
            title: title.raw,
            title_message: title.message,
            summary: String::new(),
            summary_message: None,
            groups: Vec::new(),
        }
    }

    pub fn add(&mut self, group: Group) {
        if group.answered() {
            self.groups.push(group);
        }
    }

    pub fn rows(&self) -> usize {
        self.groups.iter().map(|group| group.rows.len()).sum()
    }

    /// Counts matching rows in this category; a group whose title or note matches counts all of its
    /// rows so searching a device name surfaces its whole panel.
    #[cfg(test)]
    pub fn matches(&self, search: &Query) -> usize {
        self.visible_matches(search, true)
    }

    /// Counts matching rows that are actually visible under `show_gaps`.
    pub fn visible_matches(&self, search: &Query, show_gaps: bool) -> usize {
        self.groups
            .iter()
            .map(|group| group.visible_match_count(search, show_gaps))
            .sum()
    }
}

pub fn group_matches(group: &Group, search: &Query) -> bool {
    search.matches_any([
        &group.display_title(),
        group.note.as_deref().unwrap_or_default(),
    ])
}

impl PartialEq for Category {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.title == other.title
            && self.summary == other.summary
            && self.groups == other.groups
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub categories: Vec<Category>,
}

/// Eagerly captured copy text so refreshes or view/locale changes cannot alter what was copied;
/// identifying values are included only within the user's chosen scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextSnapshot {
    pub text: String,
    #[allow(dead_code)] // Metadata for the separate GUI's scope/confirmation text.
    pub readings: usize,
}

impl TextSnapshot {
    fn heading(category: &Category) -> String {
        category.display_title().into_owned()
    }

    fn append_group(text: &mut String, group: &Group, rows: &[usize]) {
        text.push_str("\n\n");
        text.push_str(&group.display_title());
        if let Some(note) = &group.note {
            text.push_str(" — ");
            text.push_str(note);
        }
        for &index in rows {
            let row = &group.rows[index];
            text.push('\n');
            text.push_str(&row.display_label());
            text.push_str(": ");
            text.push_str(&row.display_value());
        }
    }

    pub fn value(category: &Category, group: usize, row: usize) -> Option<Self> {
        let row = category.groups.get(group)?.rows.get(row)?;
        if row.tone == Tone::Absent {
            return None;
        }
        Some(Self {
            text: row.display_value().into_owned(),
            readings: 1,
        })
    }

    pub fn reading(category: &Category, group: usize, row: usize) -> Option<Self> {
        let group = category.groups.get(group)?;
        group.rows.get(row)?;
        let mut text = Self::heading(category);
        Self::append_group(&mut text, group, &[row]);
        Some(Self { text, readings: 1 })
    }

    /// A compact, non-identifying summary for bug reports: OS, kernel, hardware, graphics,
    /// connected displays, and driver readiness, omitting host names, serial numbers, MAC
    /// addresses, and local hardware-fix paths.
    pub fn bug_report(report: &Report) -> Option<Self> {
        use crate::probe::{displays, graphics, overview, readiness};
        let mut sections = Vec::new();
        let mut readings = 0;
        for category in &report.categories {
            let mut section = String::new();
            for group in &category.groups {
                let allowed: &[&str] = match category.id {
                    "overview" if group.source == overview::IDENTITY => &[
                        "Model",
                        "Board",
                        "Operating system",
                        "Kernel",
                        "Firmware",
                        "Running under",
                    ],
                    "overview" if group.source == overview::HARDWARE => {
                        &["Processor", "Memory", "Drivers and firmware"]
                    }
                    "graphics" if group.source == graphics::ADAPTER => &[
                        "Card",
                        "Bus address",
                        "Vendor",
                        "Device ID",
                        "Subsystem",
                        "Class",
                        "Driver",
                        "Kernel module",
                        "Primary adapter",
                        "Video memory",
                        "Outputs",
                    ],
                    "graphics" if group.source == graphics::SUBSYSTEM => {
                        &["Render nodes", "Version"]
                    }
                    "displays" if group.source == displays::CONNECTOR => {
                        let connected = group
                            .rows
                            .iter()
                            .any(|row| row.label == "Status" && row.value == "connected");
                        if !connected {
                            continue;
                        }
                        &[
                            "Port",
                            "Status",
                            "Enabled",
                            "Power",
                            "Best mode",
                            "Made by",
                            "Model",
                            "Preferred mode",
                            "Panel size",
                            "Signal",
                        ]
                    }
                    "readiness" if group.source == readiness::FINDING => {
                        &["Status", "Generation", "Device ID", "Subsystem"]
                    }
                    _ => continue,
                };
                let rows: Vec<usize> = group
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| {
                        row.tone != Tone::Absent && allowed.contains(&row.label.as_str())
                    })
                    .map(|(index, _)| index)
                    .collect();
                if !rows.is_empty() {
                    if section.is_empty() {
                        section.push_str(&Self::heading(category));
                    }
                    Self::append_group(&mut section, group, &rows);
                    readings += rows.len();
                }
            }
            if !section.is_empty() {
                sections.push(section);
            }
        }
        (readings > 0).then(|| Self {
            text: sections.join("\n\n\n"),
            readings,
        })
    }

    /// A group or a complete current section, restricted to its displayed
    /// readings. An empty result is not a clipboard payload.
    pub fn section(
        category: &Category,
        group: Option<usize>,
        search: &Query,
        show_gaps: bool,
    ) -> Option<Self> {
        let mut text = Self::heading(category);
        let mut readings = 0;
        for (index, panel) in category.groups.iter().enumerate() {
            if group.is_some_and(|chosen| chosen != index) {
                continue;
            }
            let rows = panel.visible_rows(search, show_gaps);
            if !rows.is_empty() {
                Self::append_group(&mut text, panel, &rows);
                readings += rows.len();
            }
        }
        (readings > 0).then_some(Self { text, readings })
    }
}

impl Report {
    pub fn add(&mut self, category: Category) {
        if !category.groups.is_empty() {
            self.categories.push(category);
        }
    }

    pub fn rows(&self) -> usize {
        self.categories.iter().map(Category::rows).sum()
    }

    #[cfg(test)]
    pub fn matches(&self, search: &Query) -> usize {
        self.visible_matches(search, true)
    }

    #[cfg(test)]
    pub fn visible_matches(&self, search: &Query, show_gaps: bool) -> usize {
        self.categories
            .iter()
            .map(|category| category.visible_matches(search, show_gaps))
            .sum()
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        self.categories
            .iter()
            .position(|category| category.id == id)
    }
}

/// Case-insensitive ASCII substring check for probe/bus identifiers; user-typed search queries must
/// use seeddesk_app_ui::search instead.
pub fn contains_ignoring_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::{contains_ignoring_case, Category, Group, Report, Tone, ABSENT};
    use seeddesk_app_drawing::widget::WidgetSource;
    use seeddesk_app_drawing::widget_source;
    use seeddesk_app_ui::search::Query;

    fn source() -> WidgetSource {
        widget_source!(Definition)
    }

    fn group() -> Group {
        let mut group = Group::new("Acme SSD Rapid 9000", source()).noted("nvme0n1");
        group.row("Model", "Acme SSD Rapid 9000 2TB");
        group.row("Firmware", "EX1234AB");
        group.maybe("Serial", None::<String>);
        group.bar("Used", "1.2 TB of 2.0 TB", 0.6);
        group
    }

    #[test]
    fn copy_contains_only_the_deliberate_reading_group_or_filtered_section() {
        let mut category = Category::new("storage", "Storage");
        let mut disk = group();
        disk.rows[2].value = "private serial".into();
        disk.rows[2].tone = Tone::Normal;
        disk.maybe("Unavailable", None::<String>);
        category.add(disk);
        let mut other = Group::new("Other disk", source());
        other.row("Serial", "other private serial");
        category.add(other);
        let reading = super::TextSnapshot::reading(&category, 0, 1).unwrap();
        assert_eq!(
            reading.text,
            "Storage\n\nAcme SSD Rapid 9000 — nvme0n1\nFirmware: EX1234AB"
        );
        assert_eq!(reading.readings, 1);
        let filtered =
            super::TextSnapshot::section(&category, None, &Query::new("firmware"), true).unwrap();
        assert_eq!(filtered, reading);
        let group =
            super::TextSnapshot::section(&category, Some(0), &Query::new(""), false).unwrap();
        assert!(group.text.contains("Serial: private serial"));
        assert!(!group.text.contains("other private serial"));
        assert!(!group.text.contains("Unavailable"));
        assert_eq!(group.readings, 4);
        let all = super::TextSnapshot::section(&category, None, &Query::new(""), true).unwrap();
        assert_eq!(all.readings, 6);
        assert!(all.text.contains("Unavailable: —"));
        assert!(
            super::TextSnapshot::section(&category, None, &Query::new("no match"), true).is_none()
        );
        assert!(super::TextSnapshot::reading(&category, 9, 0).is_none());
        assert!(super::TextSnapshot::reading(&category, 0, 99).is_none());
    }

    #[test]
    fn a_copy_retains_localized_words_and_complete_unwrapped_literal_values() {
        use seeddesk_app_services::regional::{self, Language, Preferences};
        let mut category = Category::new("memory", crate::locale::label("Memory"));
        let mut group = Group::new(crate::locale::label("Memory"), source());
        group.row(
            crate::locale::label("Model"),
            "東京 Very long literal /sys/path 1,234.5",
        );
        category.add(group);
        let snapshot = regional::with_preferences(
            &Preferences {
                language: Language::German,
                language_selected: true,
                ..Preferences::default()
            },
            || super::TextSnapshot::reading(&category, 0, 0).unwrap(),
        );
        assert_eq!(
            snapshot.text,
            "Arbeitsspeicher\n\nArbeitsspeicher\nModell: 東京 Very long literal /sys/path 1,234.5"
        );
        assert_eq!(
            category.display_title(),
            "Memory",
            "the locale scope has ended, but the captured words stay German"
        );
    }

    #[test]
    fn a_name_a_device_chose_cannot_act_in_a_copy() {
        let mut category = Category::new("power", "Power");
        let mut group = Group::new("Pen\u{1b}]52;c;cm0gLXJm\u{7}\u{202e}cba", source())
            .noted("hid-\u{1b}[31m\nbattery");
        group.row(
            "Charge",
            crate::locale::label_with_detail(
                "Battery {name} is at {capacity}%.",
                &[("name", "hid\u{1b}\u{202e}\n1"), ("capacity", "50")],
                "hid 1 at 50%".to_owned(),
                "Charging\u{1b}[0m\u{2066}".to_owned(),
            ),
        );
        category.add(group);
        let text = super::TextSnapshot::reading(&category, 0, 0).unwrap().text;
        assert!(
            text.chars().all(|c| c == '\n'
                || !(c.is_control()
                    || ('\u{202a}'..='\u{202e}').contains(&c)
                    || ('\u{2066}'..='\u{2069}').contains(&c))),
            "{text:?}"
        );
        assert_eq!(
            text.lines().collect::<Vec<_>>(),
            [
                "Power",
                "",
                "Pen]52;c;cm0gLXJmcba — hid-[31m battery",
                "Charge: Battery hid 1 is at 50%.",
                "Charging[0m",
            ],
            "no name can add a line or reorder one"
        );
    }

    #[test]
    fn a_reading_the_machine_did_not_answer_is_still_a_line() {
        let group = group();
        let serial = &group.rows[2];
        assert_eq!(serial.label, "Serial");
        assert_eq!(serial.value, ABSENT);
        assert_eq!(serial.tone, Tone::Absent);
    }

    #[test]
    fn a_padded_kernel_field_arrives_tidied() {
        let mut group = Group::new("Disk", source());
        group.row("Vendor", "ATA     ");
        group.row("Nothing", "    ");
        assert_eq!(group.rows[0].value, "ATA");
        assert_eq!(
            group.rows[1].value, ABSENT,
            "a field of blanks is no answer at all"
        );
    }

    #[test]
    fn a_bar_can_never_leave_its_scale() {
        let mut group = Group::new("Memory", source());
        group.bar("Used", "far too much", 4.0);
        group.bar("Free", "not enough", -1.0);
        group.bar("Unknowable", "no answer", f64::NAN);
        assert_eq!(
            group.rows[0].bar,
            Some(super::Bar {
                fraction: 1.0,
                scale: super::BarScale::Load
            })
        );
        assert_eq!(
            group.rows[1].bar,
            Some(super::Bar {
                fraction: 0.0,
                scale: super::BarScale::Load
            })
        );
        assert_eq!(
            group.rows[2].bar,
            Some(super::Bar {
                fraction: 0.0,
                scale: super::BarScale::Load
            })
        );
    }

    #[test]
    fn value_copy_returns_the_plain_value_and_skips_gaps() {
        let mut category = Category::new("storage", "Storage");
        category.add(group());
        let value = super::TextSnapshot::value(&category, 0, 1).unwrap();
        assert_eq!(value.text, "EX1234AB");
        assert_eq!(value.readings, 1);
        assert!(
            super::TextSnapshot::value(&category, 0, 2).is_none(),
            "an unanswered dash has no value to copy alone"
        );
    }

    #[test]
    fn bug_report_copy_keeps_diagnostics_and_drops_identifying_fields() {
        use crate::probe::{displays, graphics, overview, readiness};
        let mut report = Report::default();

        let mut ov = Category::new("overview", "Overview");
        let mut id = Group::new("This machine", overview::IDENTITY);
        id.row("Model", "Example Laptop");
        id.row("Operating system", "Test Linux");
        id.row("Kernel", "7.0.0-test");
        id.row("Host name", "secret-host");
        id.row("Uptime", "2 h");
        ov.add(id);
        report.add(ov);

        let mut gfx = Category::new("graphics", "Graphics");
        let mut adapter = Group::new("AMD display adapter", graphics::ADAPTER);
        adapter.row("Vendor", "AMD (ATI) (0x1002)");
        adapter.row("Device ID", "1002:1234");
        adapter.row("Driver", "amdgpu");
        gfx.add(adapter);
        report.add(gfx);

        let mut disp = Category::new("displays", "Displays");
        let mut conn = Group::new("DEL AW3423DW", displays::CONNECTOR);
        conn.row("Port", "DP-1");
        conn.row("Status", "connected");
        conn.row("Best mode", "3440x1440");
        conn.row("Serial", "PRIVATE-SERIAL");
        conn.row("Serial number", "999999");
        disp.add(conn);
        let mut empty = Group::new("HDMI-A-1, nothing connected", displays::CONNECTOR);
        empty.row("Port", "HDMI-A-1");
        empty.row("Status", "disconnected");
        disp.add(empty);
        report.add(disp);

        let mut ready = Category::new("readiness", "Drivers and firmware");
        let mut finding = Group::new("Vulkan driver", readiness::FINDING);
        finding.row("Status", "Installed");
        ready.add(finding);
        let mut fix = Group::new("Hardware fix", readiness::FIX).noted("/home/secret/fix.json");
        fix.row("Status", "Applied");
        ready.add(fix);
        report.add(ready);

        let snapshot = super::TextSnapshot::bug_report(&report).unwrap();
        assert!(snapshot.text.contains("Model: Example Laptop"));
        assert!(snapshot.text.contains("Device ID: 1002:1234"));
        assert!(snapshot.text.contains("Best mode: 3440x1440"));
        assert!(snapshot.text.contains("Vulkan driver"));
        assert!(!snapshot.text.contains("secret-host"));
        assert!(!snapshot.text.contains("PRIVATE-SERIAL"));
        assert!(!snapshot.text.contains("999999"));
        assert!(!snapshot.text.contains("HDMI-A-1"));
        assert!(!snapshot.text.contains("/home/secret/fix.json"));
    }

    #[test]
    fn an_optional_reading_disappears_and_a_named_one_does_not() {
        let mut group = Group::new("Sensors", source());
        group.optional("temp7", None::<String>);
        group.optional("temp1", Some("48.8 \u{b0}C".to_owned()));
        group.maybe("Fan", None::<String>);
        assert_eq!(group.rows.len(), 2);
        assert_eq!(group.rows[0].label, "temp1");
        assert_eq!(group.rows[1].label, "Fan");
    }

    #[test]
    fn a_group_of_nothing_but_gaps_is_never_shown() {
        let mut category = Category::new("storage", "Storage");
        let mut silent = Group::new("Silent", source());
        silent.maybe("Model", None::<String>);
        silent.maybe("Serial", None::<String>);
        assert_eq!(silent.rows.len(), 2, "the gaps are real rows");
        assert!(!silent.answered(), "but the machine answered none of them");
        category.add(silent);
        assert!(category.groups.is_empty());
    }

    #[test]
    fn an_empty_group_and_an_empty_category_are_never_shown() {
        let mut category = Category::new("storage", "Storage");
        category.add(Group::new("Nothing", source()));
        assert!(category.groups.is_empty());
        let mut report = Report::default();
        report.add(category);
        assert!(report.categories.is_empty());
        assert_eq!(report.rows(), 0);
        assert_eq!(report.position("storage"), None);
    }

    #[test]
    fn searching_reads_both_halves_of_a_reading_and_ignores_letter_case() {
        let mut category = Category::new("storage", "Storage");
        category.add(group());
        assert_eq!(category.rows(), 4);
        let matches = |typed: &str| category.matches(&Query::new(typed));
        assert_eq!(matches(""), 4, "no search matches everything");
        assert_eq!(
            matches("rapid 9000"),
            4,
            "a search that names the group finds the whole panel"
        );
        assert_eq!(matches("firmware"), 1);
        assert_eq!(matches("FIRMWARE"), 1);
        assert_eq!(matches("ex1234ab"), 1, "and the value half too");
        assert_eq!(
            matches("firmware 9000"),
            1,
            "a word of the panel's name narrows the panel to the reading the other names"
        );
        assert_eq!(matches("nothing here"), 0);
    }

    #[test]
    fn a_probe_finds_the_letters_it_names_wherever_they_stand() {
        assert!(contains_ignoring_case("AuthenticAMD", "amd"));
        assert!(contains_ignoring_case("amdgpu", "AMDGPU"));
        assert!(contains_ignoring_case("anything", ""));
        assert!(!contains_ignoring_case("amd", "amdgpu"));
        assert!(!contains_ignoring_case("", "x"));
        assert!(
            contains_ignoring_case("Grafikkarte", "Grafik"),
            "a name in another language still matches exactly"
        );
    }

    #[test]
    fn a_page_keeps_its_name_across_a_refresh() {
        let mut report = Report::default();
        let mut processor = Category::new("processor", "Processor");
        processor.add(group());
        let mut storage = Category::new("storage", "Storage");
        storage.add(group());
        report.add(processor);
        report.add(storage);
        assert_eq!(report.position("storage"), Some(1));
        assert_eq!(report.position("graphics"), None);
        assert_eq!(report.rows(), 8);
        assert_eq!(report.matches(&Query::new("firmware")), 2);
    }
}

//! Immutable captured diffs and read-only text handed to Notepad by another app.
//! Patch metadata and hunk headers remain visible; unchanged gaps between hunks are never
//! synthesized.
use crate::{
    app::{App, Comparison, Tab},
    diff::DiffRow,
    document::{Document, LineEnding},
    store::{Backing, DiskSignature},
};
use serde::{Deserialize, Serialize};

/// One captured item. Distinct closed field sets identify text, an inline
/// comparison, or a comparison whose reader receives its captured file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Item {
    Comparison(Request),
    Text(Text),
    Paged(PagedRequest),
}

/// Text to read, such as a file a link named or a message, taken whole by
/// whoever sent it. The tab never reads the file again or writes anywhere.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Text {
    /// The tab's name, which also chooses how the text is highlighted.
    pub name: String,
    /// What the tab says beneath its name: where the text came from.
    pub subtitle: String,
    pub text: String,
    /// The line, counted from one, to show and select on opening.
    #[serde(default)]
    pub line: Option<usize>,
}

pub enum PreparedItem {
    Comparison(Box<Prepared>),
    Text(Box<PreparedText>),
    Pictures(String, String, crate::image_diff::Source),
    Failed(String),
}

pub struct PreparedText {
    name: String,
    subtitle: String,
    document: Document,
    line: Option<usize>,
}

impl Item {
    /// Do the work an item needs before it becomes a tab, which owner windows
    /// do away from the window thread.
    pub fn prepare(self) -> PreparedItem {
        match self {
            Self::Comparison(request) => PreparedItem::Comparison(Box::new(request.prepare())),
            Self::Paged(request) => request.prepare().unwrap_or_else(PreparedItem::Failed),
            Self::Text(text) => PreparedItem::Text(Box::new(PreparedText {
                document: Document::from_file_text(&text.text),
                name: text.name,
                subtitle: text.subtitle,
                line: text.line,
            })),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub path: String,
    pub against: String,
    pub diff: String,
}

pub struct Prepared {
    path: String,
    against: String,
    left: Document,
    right: Document,
    rows: Vec<DiffRow>,
    numbers: Numbers,
    pages: Option<Pages>,
}
impl Request {
    pub fn prepare(self) -> Prepared {
        let excerpts = excerpts_from(&self.diff, &mut PatchPosition::default(), false, None);
        let (left, right) = excerpts.sides();
        Prepared {
            path: self.path,
            against: self.against,
            left: Document::new(&left, LineEnding::Lf),
            right: Document::new(&right, LineEnding::Lf),
            rows: excerpts.rows,
            numbers: excerpts.numbers,
            pages: None,
        }
    }
}

/// Only the rendezvous name crosses the launch channel; comparison content
/// stays in its owner's unnamed capture until the last reader closes it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PagedRequest {
    pub path: String,
    pub against: String,
    pub diff_socket: std::path::PathBuf,
}

#[derive(Clone, Copy, Default)]
struct Start {
    offset: u64,
    position: PatchPosition,
}
struct Page {
    comparison: Prepared,
    next: Start,
    /// The part's patch text, with whatever more of its files was shown.
    text: String,
    gaps: Vec<crate::context::Gap>,
    /// After more of a file was shown, the right side's line standing where
    /// the line that opened it stood.
    anchor: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum More {
    /// This many lines on each side of one gap.
    Lines(usize),
    /// All of one gap.
    All,
    /// Every gap of the file.
    WholeFile,
}

pub struct Pages {
    capture: std::fs::File,
    total: u64,
    against: String,
    starts: Vec<Start>,
    current: usize,
    next: Start,
    task: Option<(usize, seeddesk_app_storage::saved::ReadTask<Page>)>,
    /// The comparison with each file whole, when whoever captured the patch
    /// handed it over too: where more of a file and either version of it
    /// are read from.
    whole: Option<std::sync::Arc<crate::context::WholeFile>>,
    text: String,
    gaps: Vec<crate::context::Gap>,
    /// Parts the person showed more of, by index, which return as they
    /// were left: their text, and where in the capture the part ends.
    shown: std::collections::HashMap<usize, (String, Start)>,
    /// While the task on the worker shows more of the part on screen: how
    /// far down the window the line that opened it stands.
    expanding: Option<usize>,
    /// One version of a file being read to open on its own.
    opening: Option<seeddesk_app_storage::saved::ReadTask<PreparedText>>,
}
impl PagedRequest {
    fn prepare(self) -> Result<PreparedItem, String> {
        let runtime =
            std::env::var_os("XDG_RUNTIME_DIR").ok_or("The session has no runtime directory.")?;
        self.prepare_in(std::path::Path::new(&runtime))
    }

    fn prepare_in(self, runtime: &std::path::Path) -> Result<PreparedItem, String> {
        if self.diff_socket.is_absolute()
            || self
                .diff_socket
                .components()
                .any(|p| !matches!(p, std::path::Component::Normal(_)))
            || !self
                .diff_socket
                .starts_with(seeddesk_ui::notepad_owner::RENDEZVOUS)
        {
            return Err("The comparison has an invalid reader address.".into());
        }
        let connection = std::os::unix::net::UnixStream::connect(runtime.join(self.diff_socket))
            .map_err(|e| e.to_string())?;
        connection
            .set_read_timeout(Some(std::time::Duration::from_secs(30)))
            .map_err(|e| e.to_string())?;
        connection
            .set_write_timeout(Some(std::time::Duration::from_secs(30)))
            .map_err(|e| e.to_string())?;
        let capture = std::fs::File::from(
            seeddesk_ui::notepad_owner::receive_descriptor(&connection)
                .map_err(|e| e.to_string())?,
        );
        let metadata = capture.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() {
            return Err("The captured changes are not a regular file.".into());
        }
        // Validate read access even for an empty write-only regular file.
        use std::os::unix::fs::FileExt;
        capture.read_at(&mut [0], 0).map_err(|e| e.to_string())?;
        let total = metadata.len();
        // A sender that hands over the whole files sends them next; one that
        // does not closes the connection instead.
        let whole = seeddesk_ui::notepad_owner::receive_descriptor(&connection)
            .ok()
            .map(std::fs::File::from)
            .filter(|whole| {
                use std::os::unix::fs::FileExt;
                whole.metadata().is_ok_and(|m| m.is_file()) && whole.read_at(&mut [0], 0).is_ok()
            });
        let whole = match whole {
            Some(file) if crate::image_diff::Source::captured(&file) => {
                return Ok(PreparedItem::Pictures(
                    self.path,
                    self.against,
                    crate::image_diff::Source::Capture(std::sync::Arc::new(file)),
                ))
            }
            other => other,
        };
        let whole = whole
            .and_then(|whole| crate::context::WholeFile::index(whole).ok())
            .map(std::sync::Arc::new);
        let page = read_page(
            &capture,
            total,
            Start::default(),
            &self.path,
            &self.against,
            whole.as_deref(),
        )?;
        Ok(PreparedItem::Comparison(Box::new(Pages::open(
            capture,
            total,
            self.against,
            whole,
            page,
        ))))
    }
}

/// Bound each display preparation, including a single enormous source line.
/// This is an I/O page size; navigation reaches every byte of the capture.
const PAGE_BYTES: usize = 128 * 1024;

fn read_page(
    capture: &std::fs::File,
    total: u64,
    start: Start,
    path: &str,
    against: &str,
    whole: Option<&crate::context::WholeFile>,
) -> Result<Page, String> {
    use std::os::unix::fs::FileExt;
    let remaining = total
        .checked_sub(start.offset)
        .ok_or("The comparison page is beyond its capture.")?;
    let size = remaining.min(PAGE_BYTES as u64) as usize;
    let mut bytes = vec![0; size];
    capture
        .read_exact_at(&mut bytes, start.offset)
        .map_err(|e| e.to_string())?;
    let size = if remaining > size as u64 {
        if let Some(newline) = bytes.iter().rposition(|b| *b == b'\n') {
            newline + 1
        } else if let Err(error) = std::str::from_utf8(&bytes) {
            if error.error_len().is_none() {
                error.valid_up_to()
            } else {
                size
            }
        } else {
            size
        }
    } else {
        size
    };
    bytes.truncate(size);
    let text =
        String::from_utf8(bytes).map_err(|e| format!("The comparison is not UTF-8 text: {e}"))?;
    let offset = start.offset + size as u64;
    let more = offset < total;
    Ok(prepare_page(
        text, start, offset, more, path, against, whole,
    ))
}

fn prepare_page(
    text: String,
    start: Start,
    end: u64,
    more: bool,
    path: &str,
    against: &str,
    whole: Option<&crate::context::WholeFile>,
) -> Page {
    let mut position = start.position;
    let excerpts = excerpts_from(&text, &mut position, more, whole);
    let (left, right) = excerpts.sides();
    let (rows, numbers, gaps) = (excerpts.rows, excerpts.numbers, excerpts.gaps);
    Page {
        comparison: Prepared {
            path: path.into(),
            against: against.into(),
            left: Document::new(&left, LineEnding::Lf),
            right: Document::new(&right, LineEnding::Lf),
            rows,
            numbers,
            pages: None,
        },
        next: Start {
            offset: end,
            position,
        },
        text,
        gaps,
        anchor: None,
    }
}

impl Pages {
    fn open(
        capture: std::fs::File,
        total: u64,
        against: String,
        whole: Option<std::sync::Arc<crate::context::WholeFile>>,
        first: Page,
    ) -> Prepared {
        let mut comparison = first.comparison;
        comparison.pages = Some(Pages {
            capture,
            total,
            against,
            starts: vec![Start::default()],
            current: 0,
            next: first.next,
            task: None,
            whole,
            text: first.text,
            gaps: first.gaps,
            shown: Default::default(),
            expanding: None,
            opening: None,
        });
        comparison
    }

    pub fn gap_at(&self, line: usize) -> Option<&crate::context::Gap> {
        self.gaps.iter().find(|gap| gap.line == line)
    }

    pub fn gaps(&self) -> &[crate::context::Gap] {
        &self.gaps
    }

    /// Whether more of the captured files can be shown at all: whoever
    /// captured the patch handed over the whole files too.
    pub fn offers_more(&self) -> bool {
        self.whole.is_some()
    }

    pub fn caption(&self) -> String {
        let part = crate::messages::format(
            "comparison.part",
            &[(
                "part",
                &seeddesk_app_services::regional::integer(self.current + 1),
            )],
        );
        let progress = crate::messages::text(if self.next.offset < self.total {
            "More changes are available with Next part"
        } else {
            "End of the captured changes"
        });
        let mut caption = format!("{part} · {progress}");
        if self.starts[self.current].position.continuation.is_some() {
            caption.push_str(" · ");
            caption.push_str(crate::messages::text(
                "This part starts within a long line.",
            ));
        }
        caption
    }

    pub fn busy(&self) -> bool {
        self.task.is_some() || self.opening.is_some()
    }
    pub fn can_move(&self, later: bool) -> bool {
        self.task.is_none()
            && if later {
                self.next.offset < self.total
            } else {
                self.current != 0
            }
    }
}

impl App {
    pub fn move_diff_page(&mut self, later: bool) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let path = tab.record.title();
        let Some(pages) = tab.diff_pages.as_mut() else {
            return;
        };
        if !pages.can_move(later) {
            return;
        }
        let index = if later {
            pages.current + 1
        } else {
            pages.current - 1
        };
        let start = if index == pages.starts.len() {
            pages.next
        } else {
            pages.starts[index]
        };
        let capture = match pages.capture.try_clone() {
            Ok(c) => c,
            Err(e) => {
                self.report_trouble(crate::messages::detail(
                    "Could not load the next part.",
                    &[],
                    e.to_string(),
                ));
                return;
            }
        };
        let total = pages.total;
        let against = pages.against.clone();
        let whole = pages.whole.clone();
        // A part the person showed more of returns as they left it.
        let shown = pages.shown.get(&index).cloned();
        let read = move || match shown {
            Some((text, end)) => {
                let mut page = prepare_page(
                    text,
                    start,
                    end.offset,
                    end.offset < total,
                    &path,
                    &against,
                    whole.as_deref(),
                );
                page.next = end;
                Ok(page)
            }
            None => read_page(&capture, total, start, &path, &against, whole.as_deref()),
        };
        match seeddesk_app_storage::saved::ReadTask::start(read) {
            Ok(task) => {
                pages.task = Some((index, task));
                pages.expanding = None;
                self.redraw = true;
            }
            Err(error) => self.report_trouble(crate::messages::detail(
                "Could not load the next part.",
                &[],
                error,
            )),
        }
    }

    /// Whether the caret of the tab in front stands where more of a file can
    /// be shown: in a change with unchanged lines hidden above it, or, for
    /// the whole file, anywhere in a file with lines hidden.
    pub fn can_show_more(&self, whole_file: bool) -> bool {
        let Some(pages) = self.active_tab().and_then(|tab| tab.diff_pages.as_ref()) else {
            return false;
        };
        if pages.whole.is_none() || pages.busy() {
            return false;
        }
        if !whole_file {
            return self.gap_at_caret().is_some();
        }
        self.gap_at_caret().is_some()
            || self
                .section_at_caret()
                .is_some_and(|section| pages.gaps().iter().any(|gap| gap.section == section))
    }

    fn section_at_caret(&self) -> Option<usize> {
        let numbers = self.active_tab()?.comparison.as_ref()?.numbers.as_ref()?;
        let caret = self.right_caret_line()?;
        numbers.right_sections.get(caret).copied().flatten()
    }

    /// The right side's line the caret of the tab in front stands on, or the
    /// one its row follows while the caret is on the left side.
    pub(super) fn right_caret_line(&self) -> Option<usize> {
        let tab = self.active_tab()?;
        if !self.reference_has_focus() {
            return Some(tab.document.position_of(tab.document.caret()).line);
        }
        let (row, comparison) = self.reference_caret_row()?;
        let (above, below) = comparison.rows().split_at(row + 1);
        above.iter().rev().chain(below).find_map(|row| row.right)
    }

    /// Expand `more` hidden context lines at right-side `line` while preserving scroll position
    /// around it.
    /// With `More::WholeFile`, `line` may be any line in the file.
    pub fn show_more_of_file(&mut self, line: usize, more: More) {
        let scroll = self.scroll_row.offset();
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let rows_down = tab
            .row_of(tab.document.line_start(line))
            .saturating_sub(scroll);
        let path = tab.record.title();
        let Some(pages) = tab.diff_pages.as_mut() else {
            return;
        };
        if pages.busy() {
            return;
        }
        let Some(whole) = pages.whole.clone() else {
            return;
        };
        let gap = match more {
            More::WholeFile => pages
                .gap_at(line)
                .or_else(|| {
                    let tab_sections = &tab.comparison.as_ref()?.numbers.as_ref()?.right_sections;
                    let section = tab_sections.get(line).copied().flatten()?;
                    pages.gaps().iter().find(|gap| gap.section == section)
                })
                .cloned(),
            _ => pages.gap_at(line).cloned(),
        };
        let Some(gap) = gap else {
            return;
        };
        let text = pages.text.clone();
        let index = pages.current;
        let start = pages.starts[index];
        let next = pages.next;
        let later = next.offset < pages.total;
        let against = pages.against.clone();
        let show = move || {
            use crate::context::{expand, Amount, Side};
            let version = whole.version(gap.section, Side::After)?;
            let (text, anchor) = match more {
                More::Lines(lines) => {
                    let expanded = expand(&text, &gap, &version, Amount::Lines(lines));
                    (expanded.text, Some(expanded.anchor))
                }
                More::All => {
                    let expanded = expand(&text, &gap, &version, Amount::All);
                    (expanded.text, Some(expanded.anchor))
                }
                More::WholeFile => {
                    // Each gap closed changes the hunks around the next, so the
                    // part is read again before each.
                    let mut text = text;
                    loop {
                        let mut position = start.position;
                        let next_gap = excerpts_from(&text, &mut position, later, Some(&whole))
                            .gaps
                            .into_iter()
                            .find(|found| found.section == gap.section);
                        let Some(found) = next_gap else {
                            break;
                        };
                        let expanded = expand(&text, &found, &version, Amount::All).text;
                        // Every gap closed adds lines; one that adds none
                        // would be offered again, so the walk stops there.
                        if expanded == text {
                            break;
                        }
                        text = expanded;
                    }
                    (text, None)
                }
            };
            let mut page = prepare_page(
                text,
                start,
                next.offset,
                later,
                &path,
                &against,
                Some(&whole),
            );
            // Lines shown in a part change nothing about where the parts
            // after it start.
            page.next = next;
            // The file's first line that was hidden stands where the line
            // that opened it did. Asked for from above every gap, the line
            // it was asked from stays: nothing was put in before it.
            let above = (more == More::WholeFile && line < gap.line).then_some(line);
            page.anchor = anchor.or(above).or_else(|| {
                let numbers = &page.comparison.numbers;
                (0..numbers.right.len()).find(|at| {
                    numbers.right_sections[*at] == Some(gap.section)
                        && numbers.right[*at] == Some(gap.first)
                })
            });
            Ok(page)
        };
        match seeddesk_app_storage::saved::ReadTask::start(show) {
            Ok(task) => {
                pages.task = Some((index, task));
                pages.expanding = Some(rows_down);
                self.redraw = true;
            }
            Err(error) => self.report_trouble(crate::messages::detail(
                "Could not show more of the file.",
                &[],
                error,
            )),
        }
    }

    /// The gap the caret of the tab in front stands on, or else the nearest
    /// one above it in the same file: the header of the change it is in.
    pub fn gap_at_caret(&self) -> Option<usize> {
        let tab = self.active_tab()?;
        let pages = tab.diff_pages.as_ref()?;
        let caret = self.right_caret_line()?;
        let section = self.section_at_caret();
        pages
            .gaps()
            .iter()
            .rev()
            .find(|gap| gap.line <= caret && Some(gap.section) == section)
            .map(|gap| gap.line)
    }

    /// The section and the version of it, with the line in it counted from
    /// one, that the caret of the tab in front stands on: the version before
    /// the change on the left side, the one after it on the right.
    fn version_at_caret(&self) -> Option<(usize, crate::context::Side, usize)> {
        use crate::context::Side;
        let tab = self.active_tab()?;
        let numbers = tab.comparison.as_ref()?.numbers.as_ref()?;
        let (document, side, lines, sections) = if self.reference_has_focus() {
            let left = &tab.comparison.as_ref()?.left;
            (left, Side::Before, &numbers.left, &numbers.left_sections)
        } else {
            (
                &tab.document,
                Side::After,
                &numbers.right,
                &numbers.right_sections,
            )
        };
        let caret = document.position_of(document.caret()).line;
        let section = sections.get(caret).copied().flatten()?;
        // A line that is not one of the file's, such as a hunk's header,
        // opens the file at the next line that is, or the last before it.
        let in_section = |at: &usize| sections.get(*at).copied().flatten() == Some(section);
        let number = (caret..lines.len())
            .take_while(in_section)
            .find_map(|at| lines[at])
            .or_else(|| {
                (0..caret)
                    .rev()
                    .take_while(in_section)
                    .find_map(|at| lines[at])
            })
            .unwrap_or(1);
        Some((section, side, number))
    }

    pub fn can_open_version(&self) -> bool {
        self.active_tab()
            .and_then(|tab| tab.diff_pages.as_ref())
            .is_some_and(|pages| pages.whole.is_some() && !pages.busy())
            && self.version_at_caret().is_some_and(|(section, side, _)| {
                self.active_tab()
                    .and_then(|tab| tab.diff_pages.as_ref()?.whole.as_ref())
                    .is_some_and(|whole| {
                        side == crate::context::Side::Before || whole.after_lines(section).is_some()
                    })
            })
    }

    pub fn open_version_at_caret(&mut self) {
        let Some((section, side, number)) = self.version_at_caret() else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let path = tab.record.title();
        let Some(pages) = tab.diff_pages.as_mut() else {
            return;
        };
        let Some(whole) = pages.whole.clone() else {
            return;
        };
        if pages.busy() {
            return;
        }
        let read = move || {
            let version = whole.version(section, side)?;
            let which = crate::messages::text(match side {
                crate::context::Side::Before => "Before this change",
                crate::context::Side::After => "After this change",
            });
            let subtitle = match whole.heading(section) {
                Some(heading) => format!("{heading} · {which}"),
                None => which.to_owned(),
            };
            Ok(PreparedText {
                document: Document::from_file_text(version.text()),
                name: path,
                subtitle,
                line: Some(number),
            })
        };
        match seeddesk_app_storage::saved::ReadTask::start(read) {
            Ok(task) => {
                pages.opening = Some(task);
                self.redraw = true;
            }
            Err(error) => self.report_trouble(crate::messages::detail(
                "Could not open this version of the file.",
                &[],
                error,
            )),
        }
    }

    pub fn poll_diff_pages(&mut self) {
        for index in 0..self.tabs.len() {
            let opened = self.tabs[index]
                .diff_pages
                .as_mut()
                .and_then(|pages| pages.opening.as_ref()?.poll());
            if let Some(opened) = opened {
                if let Some(pages) = self.tabs[index].diff_pages.as_mut() {
                    pages.opening = None;
                }
                let result = opened.map_err(|error| {
                    crate::messages::detail("Could not open this version of the file.", &[], error)
                });
                if let Err(error) = result.and_then(|text| self.open_prepared_text(text)) {
                    self.report_trouble(error);
                }
                self.redraw = true;
            }
        }
        for index in 0..self.tabs.len() {
            let result = self.tabs[index].diff_pages.as_mut().and_then(|pages| {
                let (index, task) = pages.task.as_ref()?;
                task.poll().map(|result| (*index, result))
            });
            let Some((page_index, result)) = result else {
                continue;
            };
            let tab = &mut self.tabs[index];
            let pages = tab.diff_pages.as_mut().unwrap();
            pages.task = None;
            let expanding = pages.expanding.take();
            let page = match result {
                Ok(page) => page,
                Err(error) => {
                    self.report_trouble(crate::messages::detail(
                        if expanding.is_some() {
                            "Could not show more of the file."
                        } else {
                            "Could not load that part. The current part is still shown; try again."
                        },
                        &[],
                        error,
                    ));
                    continue;
                }
            };
            if page_index == pages.starts.len() {
                pages.starts.push(pages.next);
            }
            pages.current = page_index;
            pages.next = page.next;
            if expanding.is_some() {
                pages
                    .shown
                    .insert(page_index, (page.text.clone(), page.next));
            }
            pages.text = page.text;
            pages.gaps = page.gaps;
            let (_, against, right, _, comparison) = page.comparison.into_comparison();
            tab.document = right;
            tab.snapshot = Some(against);
            tab.comparison = Some(comparison);
            tab.editor_cache = Default::default();
            tab.carries = Default::default();
            // Prepared documents start at revision zero. Geometry and search
            // keys from the preceding part cannot identify this new text.
            tab.rows = crate::wrap::Rows::new();
            tab.longest_version = None;
            tab.measure();
            tab.scroll_row = 0;
            tab.scroll_column = 0;
            // More of a file keeps the lines around what was opened where they
            // stood, with the caret on the line that opened it.
            let kept = page.anchor.zip(expanding).map(|(line, rows_down)| {
                let line = line.min(tab.document.line_count().saturating_sub(1));
                let start = tab.document.line_start(line);
                tab.document.place_caret(start, false);
                tab.row_of(start).saturating_sub(rows_down)
            });
            if index == self.active {
                if self.status.descriptor().is_some_and(|message| {
                    matches!(message.key(),
                        "Could not load the next part." |
                        "Could not show more of the file." |
                        "Could not load that part. The current part is still shown; try again.")
                }) {
                    self.status.clear();
                    self.status_projection = None;
                }
                self.find.forget();
                self.drag = None;
                self.scroll_row = Default::default();
                if kept.is_none() {
                    self.scroll_column = Default::default();
                }
                self.fit_rows(self.viewport_columns);
                if let Some(row) = kept {
                    self.scroll_row = seeddesk_app_widgets::scroll_view::ScrollView::at(row);
                    self.clamp_scroll();
                }
            } else if let Some(row) = kept {
                tab.scroll_row = row;
            }
            self.redraw = true;
        }
    }
}

#[derive(Default)]
pub(crate) struct Numbers {
    pub left: Vec<Option<usize>>,
    pub right: Vec<Option<usize>>,
    pub largest: usize,
    /// The section of the capture each line of either side belongs to,
    /// counted from zero by the `diff --git` lines before it.
    pub left_sections: Vec<Option<usize>>,
    pub right_sections: Vec<Option<usize>>,
}
pub(crate) fn hunk(line: &str) -> Option<((usize, usize), (usize, usize))> {
    let range = |field: &str, marker| {
        let mut fields = field.strip_prefix(marker)?.split(',');
        let start = fields.next()?.parse().ok()?;
        let count = fields.next().map_or(Some(1), |count| count.parse().ok())?;
        fields.next().is_none().then_some((start, count))
    };
    let mut fields = line.split_whitespace();
    if fields.next()? != "@@" {
        return None;
    }
    let old = range(fields.next()?, '-')?;
    let new = range(fields.next()?, '+')?;
    (fields.next()? == "@@").then_some((old, new))
}

/// The first line a hunk covers of a version it says starts at `start` and
/// holds `count` lines of: Git names the line before when it holds none.
fn first_line((start, count): (usize, usize)) -> (usize, usize) {
    (if count == 0 { start + 1 } else { start }, count)
}

#[cfg(test)]
fn excerpts(patch: &str) -> Excerpts<'_> {
    excerpts_from(patch, &mut PatchPosition::default(), false, None)
}

#[derive(Clone, Copy, Default)]
struct PatchPosition {
    remaining: (usize, usize),
    position: (usize, usize),
    continuation: Option<char>,
    /// How many sections, each begun by a `diff --git` line, came before.
    sections: usize,
    /// The first line of either version no hunk of this section has covered.
    unshown: (usize, usize),
    /// Whether this section has had a hunk and the end of its last one has
    /// not yet been reached, where the lines after it are offered.
    open: bool,
}

pub(crate) struct Excerpts<'a> {
    pub left: Vec<std::borrow::Cow<'a, str>>,
    pub right: Vec<std::borrow::Cow<'a, str>>,
    pub rows: Vec<DiffRow>,
    pub numbers: Numbers,
    /// The unchanged lines the part does not show that can be shown.
    pub gaps: Vec<crate::context::Gap>,
}

impl Excerpts<'_> {
    fn sides(&self) -> (String, String) {
        (self.left.join("\n"), self.right.join("\n"))
    }
}

/// What the line standing for the unchanged lines after a file's last hunk
/// says.
fn trailing_note(hidden: usize) -> String {
    crate::messages::plural(
        "comparison.hidden_after",
        hidden as u64,
        &[(
            "count",
            &seeddesk_app_services::regional::integer(hidden as u64),
        )],
    )
}

fn excerpts_from<'a>(
    patch: &'a str,
    state: &mut PatchPosition,
    more: bool,
    whole: Option<&crate::context::WholeFile>,
) -> Excerpts<'a> {
    use crate::context::{Gap, Hunk};
    use std::borrow::Cow;
    let mut out = Excerpts {
        left: Vec::new(),
        right: Vec::new(),
        rows: Vec::new(),
        numbers: Numbers::default(),
        gaps: Vec::new(),
    };
    let mut removed = Vec::new();
    let mut added = Vec::new();
    // The hunk being read when this part holds its header, and the last one
    // of this section the part holds whole.
    let mut current: Option<Hunk> = None;
    let mut last: Option<Hunk> = None;
    fn flush(rows: &mut Vec<DiffRow>, removed: &mut Vec<usize>, added: &mut Vec<usize>) {
        for i in 0..removed.len().max(added.len()) {
            rows.push(DiffRow {
                left: removed.get(i).copied(),
                right: added.get(i).copied(),
                changed: true,
            });
        }
        removed.clear();
        added.clear();
    }
    let lines_after = |section: usize| whole.and_then(|whole| whole.after_lines(section));
    // The note standing for the unchanged lines after the open section's last
    // hunk, put in before what ends the section, at `at` in the text.
    let close =
        |out: &mut Excerpts<'a>, state: &mut PatchPosition, last: &Option<Hunk>, at: usize| {
            if !std::mem::take(&mut state.open) {
                return;
            }
            let Some(section) = state.sections.checked_sub(1) else {
                return;
            };
            let Some(total) = lines_after(section) else {
                return;
            };
            let first = state.unshown.1;
            if total < first {
                return;
            }
            let note = trailing_note(total + 1 - first);
            out.gaps.push(Gap {
                line: out.right.len(),
                section,
                first,
                last: total,
                old_first: state.unshown.0,
                above: last.clone(),
                below: None,
                at,
            });
            out.rows.push(DiffRow {
                left: Some(out.left.len()),
                right: Some(out.right.len()),
                changed: false,
            });
            out.left.push(Cow::Owned(note.clone()));
            out.right.push(Cow::Owned(note));
            out.numbers.left.push(None);
            out.numbers.right.push(None);
            out.numbers.left_sections.push(Some(section));
            out.numbers.right_sections.push(Some(section));
        };
    let mut offset = 0;
    for fragment in patch.split_inclusive('\n') {
        let at = offset;
        offset += fragment.len();
        let complete = fragment.ends_with('\n') || !more;
        let line = fragment.strip_suffix('\n').unwrap_or(fragment);
        let line = if fragment.ends_with('\n') {
            line.strip_suffix('\r').unwrap_or(line)
        } else {
            line
        };
        let continued = state.continuation.is_some();
        let kind = if let Some(kind) = state.continuation {
            kind
        } else if state.remaining.0 > 0 && line.starts_with('-') {
            '-'
        } else if state.remaining.1 > 0 && line.starts_with('+') {
            '+'
        } else if state.remaining.0 > 0 && state.remaining.1 > 0 && line.starts_with(' ') {
            ' '
        } else {
            '='
        };
        let section = state.sections.checked_sub(1);
        match kind {
            '-' => {
                if !added.is_empty() {
                    flush(&mut out.rows, &mut removed, &mut added);
                }
                removed.push(out.left.len());
                out.left
                    .push(Cow::Borrowed(if continued { line } else { &line[1..] }));
                out.numbers.left.push(Some(state.position.0));
                out.numbers.left_sections.push(section);
                if complete {
                    state.position.0 = state.position.0.saturating_add(1);
                    state.remaining.0 -= 1;
                }
            }
            '+' => {
                added.push(out.right.len());
                out.right
                    .push(Cow::Borrowed(if continued { line } else { &line[1..] }));
                out.numbers.right.push(Some(state.position.1));
                out.numbers.right_sections.push(section);
                if complete {
                    state.position.1 = state.position.1.saturating_add(1);
                    state.remaining.1 -= 1;
                }
            }
            _ => {
                flush(&mut out.rows, &mut removed, &mut added);
                let text = if kind == ' ' {
                    if complete {
                        state.remaining.0 -= 1;
                        state.remaining.1 -= 1;
                    }
                    if continued {
                        line
                    } else {
                        &line[1..]
                    }
                } else {
                    line
                };
                let header = !continued && line.starts_with("@@ ");
                if !continued && kind == '=' && !header && !line.starts_with("\\ No newline") {
                    close(&mut out, state, &last, at);
                    if line.starts_with("diff --git ") {
                        state.sections += 1;
                        state.unshown = (1, 1);
                        current = None;
                        last = None;
                    }
                }
                let section = state.sections.checked_sub(1);
                let row = out.right.len();
                out.rows.push(DiffRow {
                    left: Some(out.left.len()),
                    right: Some(row),
                    changed: false,
                });
                out.left.push(Cow::Borrowed(text));
                out.right.push(Cow::Borrowed(text));
                out.numbers
                    .left
                    .push((kind == ' ').then_some(state.position.0));
                out.numbers
                    .right
                    .push((kind == ' ').then_some(state.position.1));
                out.numbers.left_sections.push(section);
                out.numbers.right_sections.push(section);
                if kind == ' ' && complete {
                    state.position.0 = state.position.0.saturating_add(1);
                    state.position.1 = state.position.1.saturating_add(1);
                }
                if header {
                    let (old, new) = hunk(line).unwrap_or_default();
                    state.remaining = (old.1, new.1);
                    state.position = (old.0, new.0);
                    let (old, new) = (first_line(old), first_line(new));
                    let below = Hunk {
                        header: at..offset,
                        old,
                        new,
                        end: None,
                    };
                    let first = state.unshown.1;
                    let hidden_to = new.0.saturating_sub(1);
                    if let Some(section) = section.filter(|section| {
                        lines_after(*section).is_some_and(|total| total >= hidden_to)
                    }) {
                        if hidden_to >= first {
                            out.gaps.push(Gap {
                                line: row,
                                section,
                                first,
                                last: hidden_to,
                                old_first: state.unshown.0,
                                above: last.clone(),
                                below: Some(below.clone()),
                                at,
                            });
                        }
                    }
                    state.unshown = (old.0 + old.1, new.0 + new.1);
                    state.open = section.is_some();
                    current = Some(below);
                } else if !continued && kind == '=' && !line.starts_with("\\ No newline") {
                    state.remaining = (0, 0);
                }
            }
        }
        if kind != '=' && complete && state.remaining == (0, 0) {
            // The hunk's last line: what comes next is not the hunk's.
            last = current.take().map(|hunk| Hunk {
                end: Some(offset),
                ..hunk
            });
        }
        state.continuation = (!complete).then_some(kind);
    }
    flush(&mut out.rows, &mut removed, &mut added);
    if !more {
        close(&mut out, state, &last, patch.len());
    }
    out.numbers.largest = out
        .numbers
        .left
        .iter()
        .chain(&out.numbers.right)
        .flatten()
        .copied()
        .max()
        .unwrap_or(0);
    out
}

impl App {
    pub fn open_item(&mut self, item: Item) -> Result<(), crate::messages::Notice> {
        self.open_prepared_item(item.prepare())
    }

    pub fn open_prepared_item(
        &mut self,
        item: PreparedItem,
    ) -> Result<(), crate::messages::Notice> {
        let opened = match item {
            PreparedItem::Comparison(comparison) => self.open_prepared_snapshot(*comparison),
            PreparedItem::Pictures(path, against, source) => {
                self.open_pictures(path, against, source)
            }
            PreparedItem::Text(text) => self.open_prepared_text(*text),
            PreparedItem::Failed(error) => Err(crate::messages::detail(
                "Could not read the captured changes.",
                &[],
                error,
            )),
        };
        if opened.is_err() {
            self.stay_open_empty();
        }
        opened
    }

    pub fn open_pictures(
        &mut self,
        name: String,
        subtitle: String,
        source: crate::image_diff::Source,
    ) -> Result<(), crate::messages::Notice> {
        let view = {
            let wake = self.wake.clone();
            crate::pictures::View::new(source, std::sync::Arc::new(move || wake.ring()))
        };
        self.open_temporary_tab(name, subtitle, Document::new("", LineEnding::Lf), |tab| {
            tab.pictures = Some(Box::new(view))
        })
    }

    fn open_temporary_tab(
        &mut self,
        name: String,
        subtitle: String,
        document: Document,
        configure: impl FnOnce(&mut Tab),
    ) -> Result<(), crate::messages::Notice> {
        // Captured text belongs to windows that keep nothing on disk, so its
        // tab is made where it is asked for: there is nothing to wait on.
        let store = self.store.memory_store().ok_or_else(|| {
            crate::messages::notice("Captured text opens only in a temporary window.", &[])
        })?;
        let mut record = store.create_local()?;
        record.backing = Backing::Local {
            name: Some(name),
            saved: false,
        };
        store.update(&record)?;
        let mut tab = Tab::new(record, document);
        tab.snapshot = Some(subtitle);
        configure(&mut tab);
        self.tabs.push(tab);
        self.sync_tabs(true);
        self.select_tab(self.tabs.len() - 1);
        Ok(())
    }

    /// Open captured text as a read-only tab of its own, showing and selecting
    /// the line it names.
    fn open_prepared_text(&mut self, text: PreparedText) -> Result<(), crate::messages::Notice> {
        self.open_temporary_tab(text.name, text.subtitle, text.document, |_| {})?;
        if let Some(line) = text.line {
            self.show_line(line.saturating_sub(1));
        }
        Ok(())
    }

    pub fn open_prepared_snapshot(
        &mut self,
        request: Prepared,
    ) -> Result<(), crate::messages::Notice> {
        let (path, against, right, pages, comparison) = request.into_comparison();
        self.open_temporary_tab(path, against, right, |tab| {
            tab.diff_pages = pages;
            tab.comparison = Some(comparison);
        })
    }
}

impl Prepared {
    fn into_comparison(self) -> (String, String, Document, Option<Pages>, Comparison) {
        let mut comparison = Comparison::new(self.left, DiskSignature::of(b"", None));
        let key = (comparison.left.revision(), self.right.revision());
        comparison.take_rows(self.rows, key);
        comparison.numbers = Some(self.numbers);
        (self.path, self.against, self.right, self.pages, comparison)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn received_comparison() -> PreparedItem {
        use std::os::{fd::AsFd, unix::net::UnixListener};
        let scratch = seeddesk_app_storage::test_support::Directory::new("np-fd");
        let relative =
            std::path::Path::new(seeddesk_ui::notepad_owner::RENDEZVOUS).join("capture.sock");
        let socket = scratch.join(&relative);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(socket).unwrap();
        let file_path = scratch.join("capture");
        seeddesk_atomic_file::write(&file_path, "@@ -1 +1 @@\n-old\n+new\n").unwrap();
        let capture = std::fs::File::open(&file_path).unwrap();
        std::fs::remove_file(file_path).unwrap();
        let sender = std::thread::spawn(move || {
            let (connection, _) = listener.accept().unwrap();
            seeddesk_ui::notepad_owner::send_descriptor(&connection, capture.as_fd()).unwrap();
        });
        let item = PagedRequest {
            path: "x.rs".into(),
            against: "Against base".into(),
            diff_socket: relative,
        }
        .prepare_in(&scratch.path)
        .unwrap();
        sender.join().unwrap();
        item
    }

    #[test]
    fn the_notepad_reader_owns_the_received_file_after_its_sender_exits() {
        let item = received_comparison();
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        app.open_prepared_item(item).unwrap();
        assert_eq!(app.tabs[0].document.text(), "@@ -1 +1 @@\nnew");
        assert!(app.tabs[0].diff_pages.is_some());
    }

    #[test]
    fn escape_closes_only_the_active_changes_tab_in_the_mutator_window() {
        use crate::owner;
        use seeddesk_app_window::shell::{
            test::{CTRL, SHIFT},
            Keysym,
        };

        let scratch = seeddesk_app_storage::test_support::Directory::new("np-esc");
        let request = owner::Request {
            owner: "Mutator".into(),
            ..Default::default()
        };
        let owner::Started::Window(owner) = owner::start_at(&scratch.path, &request).unwrap()
        else {
            panic!("first window")
        };
        let mut window = crate::test_support::open_viewer(Some(owner));
        let id = window.window();
        window
            .app
            .open_item(Item::Comparison(Request {
                path: "Automatic repair".into(),
                against: "Against base".into(),
                diff: "@@ -1 +1 @@\n-old\n+new\n".into(),
            }))
            .unwrap();
        window
            .app
            .open_prepared_item(received_comparison())
            .unwrap();
        window.turn().chord(CTRL, Keysym::from_char('f'));
        assert!(window.app.find.is_open());
        window.key(Keysym::Escape);
        assert!(!window.app.find.is_open());
        assert_eq!(window.app.tabs.len(), 2, "Find took Escape");
        window.key(Keysym::F8);
        assert!(window.app.compare_split.has_keys());
        window.key(Keysym::Escape);
        assert!(!window.app.compare_split.has_keys());
        assert_eq!(window.app.tabs.len(), 2, "the divider took Escape");
        window.chord(SHIFT, Keysym::Escape);
        assert_eq!(window.app.tabs.len(), 2, "only plain Escape closes the tab");
        window.key(Keysym::Escape);
        assert!(window.is_open(id));
        assert_eq!(window.app.tabs.len(), 1);
        assert_eq!(window.app.tabs[0].record.title(), "Automatic repair");
        window.key(Keysym::Escape);
        assert_eq!(window.app.tabs.len(), 1, "the inline patch stays open");
        window
            .app
            .open_prepared_item(received_comparison())
            .unwrap();
        window.app.close_tab(0);
        window.turn().key(Keysym::Escape);
        assert!(
            !window.is_open(id),
            "the last Changes tab closes the viewer"
        );
    }

    #[test]
    fn escape_keeps_a_paged_comparison_outside_the_mutator_window() {
        let mut window = crate::test_support::open_viewer(None);
        window
            .app
            .open_prepared_item(received_comparison())
            .unwrap();
        window
            .turn()
            .key(seeddesk_app_window::shell::Keysym::Escape);
        assert_eq!(window.app.tabs.len(), 1);
    }

    #[test]
    fn the_notepad_reader_refuses_non_files_and_empty_write_only_files() {
        use std::os::{
            fd::AsFd,
            unix::net::{UnixListener, UnixStream},
        };
        let scratch = seeddesk_app_storage::test_support::Directory::new("np-bad");
        let relative =
            std::path::Path::new(seeddesk_ui::notepad_owner::RENDEZVOUS).join("capture.sock");
        let socket = scratch.join(&relative);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        for regular in [false, true] {
            let listener = UnixListener::bind(&socket).unwrap();
            let (not_file, mut peer) = UnixStream::pair().unwrap();
            seeddesk_atomic_file::write(scratch.join("empty"), b"").unwrap();
            let write_only = std::fs::OpenOptions::new()
                .write(true)
                .open(scratch.join("empty"))
                .unwrap();
            let sender = std::thread::spawn(move || {
                let (connection, _) = listener.accept().unwrap();
                let descriptor = if regular {
                    write_only.as_fd()
                } else {
                    not_file.as_fd()
                };
                seeddesk_ui::notepad_owner::send_descriptor(&connection, descriptor).unwrap();
            });
            let request = PagedRequest {
                path: "x.rs".into(),
                against: "Against base".into(),
                diff_socket: relative.clone(),
            };
            assert!(request.prepare_in(&scratch.path).is_err());
            sender.join().unwrap();
            use std::io::Read;
            assert_eq!(
                peer.read(&mut [0]).unwrap(),
                0,
                "the refused descriptor is closed"
            );
            std::fs::remove_file(&socket).unwrap();
        }
    }

    #[test]
    fn paged_hunks_keep_source_numbers_and_every_long_line_fragment() {
        let mut state = PatchPosition::default();
        let first = excerpts_from("@@ -7 +9,2 @@\n-old\n+first", &mut state, true, None);
        assert!(first.sides().1.ends_with("first"));
        assert_eq!(first.numbers.right.last(), Some(&Some(9)));
        let rest = excerpts_from(" continued\n+last\n", &mut state, false, None);
        assert_eq!(rest.sides().1, " continued\nlast");
        assert_eq!(rest.numbers.right, vec![Some(9), Some(10)]);
        assert_eq!(state.continuation, None);
    }

    fn finish_page(app: &mut App) {
        let pages = app.tabs[app.active].diff_pages.as_mut().unwrap();
        // A preceding TestWindow::turn() can already poll and adopt a worker
        // ReadTask that completed before the turn ended.
        if let Some((index, task)) = pages.task.take() {
            let result = task.finish();
            pages.task = Some((index, seeddesk_app_storage::saved::ReadTask::ready(result)));
            app.poll_diff_pages();
        }
    }

    #[test]
    fn finish_page_handles_a_task_already_adopted_during_a_window_turn() {
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        app.open_prepared_item(PreparedItem::Comparison(Box::new(sixty_line_comparison())))
            .unwrap();
        let start = app.tabs[0].document.line_start(12);
        app.tabs[0].document.place_caret(start, false);
        app.run_command(crate::app::Command::ShowMoreLines);
        // Simulate a TestWindow turn whose poll_diff_pages() already adopted
        // the background ReadTask before the test calls finish_page().
        let pages = app.tabs[0].diff_pages.as_mut().unwrap();
        let (index, task) = pages.task.take().unwrap();
        let result = task.finish();
        pages.task = Some((index, seeddesk_app_storage::saved::ReadTask::ready(result)));
        app.poll_diff_pages();
        assert!(app.tabs[0].diff_pages.as_ref().unwrap().task.is_none());
        finish_page(&mut app);
        assert!(app.tabs[0].document.text().contains("line 13\nline 14\n"));
    }

    #[test]
    fn paged_comparisons_navigate_on_the_worker_and_keep_the_frozen_capture() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("paged-diff");
        let path = scratch.join("capture");
        let count = 16_000;
        let patch = format!(
            "@@ -0,0 +1,{count} @@\n{}",
            (1..=count)
                .map(|n| format!("+line {n}\n"))
                .collect::<String>()
        );
        seeddesk_atomic_file::write(&path, patch.as_bytes()).unwrap();
        let capture = std::fs::File::open(&path).unwrap();
        let mut writable = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        std::fs::remove_file(path).unwrap(); // the sender and its path can disappear
        let total = patch.len() as u64;
        let first = read_page(
            &capture,
            total,
            Start::default(),
            "x.rs",
            "Against base",
            None,
        )
        .unwrap();
        let first = Pages::open(capture, total, "Against base".into(), None, first);
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        app.open_prepared_snapshot(first).unwrap();
        assert!(app.tabs[0]
            .diff_pages
            .as_ref()
            .unwrap()
            .caption()
            .contains("More changes"));
        assert!(!app.command_enabled(crate::app::Command::PreviousDiffPart));
        seeddesk_app_services::regional::with_preferences(
            &seeddesk_app_services::regional::Preferences {
                language: seeddesk_app_services::regional::Language::German,
                ..Default::default()
            },
            || {
                assert_eq!(
                    app.command_table()
                        .get(crate::app::Command::NextDiffPart)
                        .unwrap()
                        .name,
                    "Nächster Teil"
                );
                assert!(app.tabs[0]
                    .diff_pages
                    .as_ref()
                    .unwrap()
                    .caption()
                    .starts_with("Teil 1"));
            },
        );
        let first_text = app.tabs[0].document.text().to_owned();
        app.find.open(Some("line 16000"));
        app.relook();
        assert!(app.find.nothing_found());
        writable.set_len(0).unwrap();
        app.run_command(crate::app::Command::NextDiffPart);
        finish_page(&mut app);
        assert_eq!(
            app.tabs[0].document.text(),
            first_text,
            "a failed read leaves the displayed part intact"
        );
        assert!(app.status_words().is_trouble());
        assert!(
            app.command_enabled(crate::app::Command::NextDiffPart),
            "the same frozen capture remains retryable"
        );
        use std::io::Write;
        writable.write_all(patch.as_bytes()).unwrap();
        let mut last_number = *app.tabs[0]
            .comparison
            .as_ref()
            .unwrap()
            .numbers
            .as_ref()
            .unwrap()
            .right
            .last()
            .unwrap();
        let mut seen = first_text.clone();
        while app.command_enabled(crate::app::Command::NextDiffPart) {
            app.run_command(crate::app::Command::NextDiffPart);
            assert!(!app.command_enabled(crate::app::Command::NextDiffPart));
            finish_page(&mut app);
            assert!(
                !app.status_words().is_trouble(),
                "a successful retry clears its failure notice"
            );
            assert_eq!(
                app.tabs[0].row_count(),
                app.tabs[0].comparison.as_ref().unwrap().rows().len()
            );
            assert_eq!(app.tabs[0].longest, app.tabs[0].document.longest_width());
            app.relook();
            assert!(
                !app.find.nothing_found(),
                "Find searches the newly displayed part"
            );
            let numbers = &app.tabs[0]
                .comparison
                .as_ref()
                .unwrap()
                .numbers
                .as_ref()
                .unwrap()
                .right;
            assert_eq!(
                numbers.first().copied().flatten(),
                last_number.map(|n| n + 1)
            );
            last_number = *numbers.last().unwrap();
            seen.push('\n');
            seen.push_str(app.tabs[0].document.text());
        }
        assert_eq!(last_number, Some(count));
        assert!(seen.contains("line 1\nline 2"));
        assert!(seen.ends_with("line 16000"));
        assert!(app.tabs[0]
            .diff_pages
            .as_ref()
            .unwrap()
            .caption()
            .contains("End of"));
        app.report_trouble("A separate failure");
        app.run_command(crate::app::Command::PreviousDiffPart);
        finish_page(&mut app);
        assert!(
            app.status_words().is_trouble(),
            "navigation preserves unrelated notices"
        );
        assert_eq!(app.tabs[0].document.text(), first_text);
        assert!(!app.tabs[0].needs_attention());
        assert!(!app.command_enabled(crate::app::Command::Save));
        app.close_tab(0);
        assert!(app.modal.is_none());
    }

    #[test]
    fn file_pages_reconstruct_giant_utf8_lines_without_a_content_cutoff() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("paged-utf8");
        let path = scratch.join("capture");
        let patch = format!(
            "+{}é{}\nBinary files old and new differ\n",
            "a".repeat(PAGE_BYTES - 2),
            "z".repeat(PAGE_BYTES * 2)
        );
        seeddesk_atomic_file::write(&path, patch.as_bytes()).unwrap();
        let capture = std::fs::File::open(path).unwrap();
        let total = patch.len() as u64;
        let mut start = Start::default();
        let mut rebuilt = String::new();
        let mut index = 0;
        use std::os::unix::fs::FileExt;
        loop {
            let page = read_page(&capture, total, start, "x", "Against base", None).unwrap();
            let size = (page.next.offset - start.offset) as usize;
            assert!(size <= PAGE_BYTES);
            let mut bytes = vec![0; size];
            capture.read_exact_at(&mut bytes, start.offset).unwrap();
            rebuilt.push_str(std::str::from_utf8(&bytes).unwrap());
            if page.next.offset == total {
                break;
            }
            start = page.next;
            index += 1;
        }
        assert!(index > 1);
        assert_eq!(rebuilt, patch);
    }

    #[track_caller]
    fn unkept_comparison(path: &str, diff: &str) -> App {
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        app.open_item(Item::Comparison(Request {
            path: path.into(),
            against: "Against main".into(),
            diff: diff.into(),
        }))
        .unwrap();
        app
    }

    #[test]
    fn the_window_shows_a_captured_comparison_and_refuses_keyboard_and_ime_edits() {
        let app = unkept_comparison("example.rs", "@@ -10 +10 @@\n-old\n+new\n");
        let mut window = crate::test_support::open_window(app);
        assert!(window.app().layout.comparison.is_some());
        assert_eq!(window.app().app.tabs.len(), 1);
        let before = window.app().app.tabs[0].document.text().to_owned();
        window.focus(true).type_text("keyboard input");
        let serial = window.text_input_serial();
        window
            .text_input_commit("IME input")
            .text_input_done(serial);
        assert_eq!(window.app().app.tabs[0].document.text(), before);
        assert_eq!(
            window.app().app.tabs[0]
                .comparison
                .as_ref()
                .unwrap()
                .left
                .text(),
            "@@ -10 +10 @@\nold"
        );
    }

    #[test]
    fn captured_comparisons_are_independent_read_only_tabs_and_close_without_a_question() {
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        for path in ["one.rs", "two.rs"] {
            app.open_item(Item::Comparison(Request {
                path: path.into(),
                against: "Against main".into(),
                diff: "@@ -1 +1 @@\n-old\n+new\n".into(),
            }))
            .unwrap();
        }
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, 1);
        assert_eq!(app.tabs[0].record.title(), "one.rs");
        assert_eq!(app.tabs[1].record.title(), "two.rs");
        assert!(!app.tabs[1].needs_attention());
        let before = app.tabs[1].document.text().to_owned();
        app.key_event(0, Some("edit"), Default::default());
        app.paste_for_test("paste");
        assert_eq!(app.tabs[1].document.text(), before);
        assert!(!app.command_enabled(crate::app::Command::Save));
        assert!(!app.command_enabled(crate::app::Command::ReplaceInFile));
        app.close_tab(1);
        assert!(app.modal.is_none());
        assert_eq!(app.tabs.len(), 1);
        assert!(app.store.library().unwrap().is_empty());
        assert!(app.request_close());
        app.finish();
        assert!(App::start(crate::store::Store::unkept())
            .unwrap()
            .tabs
            .is_empty());
    }

    #[test]
    fn a_captured_comparison_offers_no_accept_or_decline_and_refuses_them() {
        let mut app = unkept_comparison("example.rs", "@@ -1,2 +1 @@\n-old\n-gone\n+new\n");
        let layout = crate::test_support::measured(&mut app);
        assert!(layout.comparison.is_some());
        assert!(
            layout.notice.is_none(),
            "a captured comparison has no file on disk to accept or decline: {:?}",
            layout.notice.map(|band| band.message)
        );
        let left = app.tabs[0]
            .comparison
            .as_ref()
            .unwrap()
            .left
            .text()
            .to_owned();
        let right = app.tabs[0].document.text().to_owned();
        app.accept_disk();
        app.decline_disk();
        let tab = &app.tabs[0];
        assert_eq!(tab.comparison.as_ref().unwrap().left.text(), left);
        assert_eq!(tab.document.text(), right);
        assert!(!tab.needs_attention());
    }

    #[test]
    fn a_captured_item_is_told_apart_by_its_own_fields() {
        let comparison: Item =
            serde_json::from_str(r#"{"path":"x.rs","against":"Against main","diff":""}"#).unwrap();
        assert!(matches!(comparison, Item::Comparison(_)));
        let paged: Item = serde_json::from_str(r#"{"path":"x.rs","against":"Against main","diff_socket":"app/seeddesk-notepad/capture.sock"}"#).unwrap();
        assert!(matches!(paged, Item::Paged(_)));
        let text: Item =
            serde_json::from_str(r#"{"name":"x.rs","subtitle":"/w/x.rs","text":"a","line":2}"#)
                .unwrap();
        assert!(matches!(text, Item::Text(Text { line: Some(2), .. })));
        let without_line: Item =
            serde_json::from_str(r#"{"name":"Message","subtitle":"Read only","text":"a"}"#)
                .unwrap();
        assert!(matches!(without_line, Item::Text(Text { line: None, .. })));
        assert!(serde_json::from_str::<Item>(r#"{"name":"x","text":"a","extra":1}"#).is_err());
    }

    #[test]
    fn captured_text_opens_on_its_line_and_refuses_edits_and_saving() {
        let text: String = (1..=400).map(|line| format!("line {line}\n")).collect();
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        app.open_item(Item::Text(Text {
            name: "example.rs".into(),
            subtitle: "/work/example.rs".into(),
            text: text.clone(),
            line: Some(250),
        }))
        .unwrap();
        let mut window = crate::test_support::open_window(app);
        assert!(window.app().layout.comparison.is_none());
        let app = &window.app().app;
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].record.title(), "example.rs");
        assert_eq!(app.tabs[0].snapshot.as_deref(), Some("/work/example.rs"));
        assert_eq!(app.tabs[0].document.selected_text(), Some("line 250"));
        let top = app.scroll_row.offset();
        assert!(
            (240..250).contains(&top),
            "line 250 stands near the top of the window, not at row {top}"
        );
        window.focus(true).type_text("keyboard input");
        let serial = window.text_input_serial();
        window
            .text_input_commit("IME input")
            .text_input_done(serial);
        assert_eq!(window.app().app.tabs[0].document.text(), text);
        let app = &mut window.app_mut().app;
        app.paste_for_test("paste");
        assert_eq!(app.tabs[0].document.text(), text);
        assert!(!app.tabs[0].needs_attention());
        assert!(!app.command_enabled(crate::app::Command::Save));
        assert!(!app.command_enabled(crate::app::Command::SaveAs));
        assert!(!app.command_enabled(crate::app::Command::Reload));
        app.close_tab(0);
        assert!(app.modal.is_none());
        assert!(app.tabs.iter().all(|tab| tab.snapshot.is_none()));
        assert!(app.store.library().unwrap().is_empty());
    }

    /// A file of sixty lines whose lines 10 and 40 changed, as the shown
    /// patch and the whole-file capture beside it hold it.
    fn sixty_lines() -> (String, String, String) {
        let line = |n: usize, old: bool| match (n, old) {
            (10, true) => "ten old".to_owned(),
            (10, false) => "ten".to_owned(),
            (40, true) => "forty old".to_owned(),
            (40, false) => "forty".to_owned(),
            (n, _) => format!("line {n}"),
        };
        let metadata =
            "diff --git a/f.rs b/f.rs\nindex 1111111..2222222 100644\n--- a/f.rs\n+++ b/f.rs\n";
        let body = |range: std::ops::RangeInclusive<usize>| {
            range
                .map(|n| {
                    if n == 10 || n == 40 {
                        format!("-{}\n+{}\n", line(n, true), line(n, false))
                    } else {
                        format!(" {}\n", line(n, false))
                    }
                })
                .collect::<String>()
        };
        let shown = format!(
            "{metadata}@@ -7,7 +7,7 @@\n{}@@ -37,7 +37,7 @@ fn forty()\n{}",
            body(7..=13),
            body(37..=43)
        );
        let whole = format!("{metadata}@@ -1,60 +1,60 @@\n{}", body(1..=60));
        let after = (1..=60).map(|n| format!("{}\n", line(n, false))).collect();
        (shown, whole, after)
    }

    fn file_with(name: &str, text: &str) -> std::fs::File {
        let scratch = seeddesk_app_storage::test_support::Directory::new(name);
        let path = scratch.join("capture");
        seeddesk_atomic_file::write(&path, text).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        file
    }

    fn sixty_line_comparison() -> Prepared {
        let (shown, whole, _) = sixty_lines();
        paged_comparison(&shown, &whole)
    }

    /// The first part of `shown` as Changes hands it over, with the same comparison's whole files.
    fn paged_comparison(shown: &str, whole: &str) -> Prepared {
        let capture = file_with("np-shown", shown);
        let whole = crate::context::WholeFile::index(file_with("np-whole", whole)).unwrap();
        let total = shown.len() as u64;
        let page = read_page(
            &capture,
            total,
            Start::default(),
            "f.rs",
            "Against base",
            Some(&whole),
        )
        .unwrap();
        Pages::open(
            capture,
            total,
            "Against base".into(),
            Some(std::sync::Arc::new(whole)),
            page,
        )
    }

    fn gaps_of(app: &App) -> Vec<(usize, usize, usize)> {
        app.tabs[app.active]
            .diff_pages
            .as_ref()
            .unwrap()
            .gaps()
            .iter()
            .map(|gap| (gap.line, gap.first, gap.last))
            .collect()
    }

    #[test]
    fn the_lines_a_patch_leaves_out_are_offered_where_whole_files_were_handed_over() {
        let (shown, whole, _) = sixty_lines();
        let whole = crate::context::WholeFile::index(file_with("np-gaps", &whole)).unwrap();
        let laid = excerpts_from(&shown, &mut PatchPosition::default(), false, Some(&whole));
        let gaps: Vec<_> = laid
            .gaps
            .iter()
            .map(|gap| (gap.line, gap.first, gap.last, gap.above.is_some()))
            .collect();
        assert_eq!(
            gaps,
            [(4, 1, 6, false), (12, 14, 36, true), (20, 44, 60, true)]
        );
        let (_, right) = laid.sides();
        assert_eq!(
            right.lines().nth(20),
            Some("17 unchanged lines follow, to the end of the file.")
        );
        assert_eq!(
            laid.numbers.right[20], None,
            "the note is no line of the file"
        );
        assert!(laid.numbers.right_sections.iter().all(|s| *s == Some(0)));
        assert!(
            excerpts(&shown).gaps.is_empty(),
            "without the whole files nothing is offered"
        );
    }

    #[test]
    fn the_text_menu_opens_hidden_lines_and_versions_where_it_was_clicked() {
        use seeddesk_app_window::shell::BTN_RIGHT;
        let mut window = crate::test_support::open_viewer(None);
        window
            .app
            .open_prepared_item(PreparedItem::Comparison(Box::new(sixty_line_comparison())))
            .unwrap();
        window.turn();
        let choose = |window: &mut seeddesk_app_window::shell::test::TestWindow<crate::Notepad>,
                      line: i32,
                      label: &str| {
            let layout = &window.app().layout;
            let (x, y) = (
                f64::from(layout.text.x + 30),
                f64::from(layout.text.y + line * layout.line_height + layout.line_height / 2),
            );
            window.move_to(x, y).press(BTN_RIGHT).release(BTN_RIGHT);
            let menu = window.app.context_menu.as_ref().expect("a menu");
            let at = menu
                .rows
                .iter()
                .position(|row| row.item().is_some_and(|item| item.label == label))
                .expect("the choice is offered");
            assert!(menu.rows[at].choosable(), "{label}");
            let area = window.app().layout.menu.as_ref().unwrap().rows[at];
            window.click_in(area);
        };
        // A selection in the first change is kept for Copy, and is not where the lines are asked
        // for.
        let first = window.app.tabs[0].document.line_start(5);
        window.app.tabs[0].document.select_range(first..first + 4);
        // The thirteenth line is the second hunk's header, with the gap above it.
        choose(&mut window, 13, "Show more lines");
        finish_page(&mut window.app);
        assert_eq!(gaps_of(&window.app), [(4, 1, 6), (42, 44, 60)]);
        window.turn();
        choose(&mut window, 13, "Open this version");
        if let Some(task) = window.app.tabs[0]
            .diff_pages
            .as_mut()
            .and_then(|pages| pages.opening.take())
        {
            let result = task.finish();
            let pages = window.app.tabs[0].diff_pages.as_mut().unwrap();
            pages.opening = Some(seeddesk_app_storage::saved::ReadTask::ready(result));
            window.app.poll_diff_pages();
        }
        assert_eq!(window.app.tabs.len(), 2);
        let opened = window.app.tabs[1].document.text();
        assert!(opened.starts_with("line 1\n") && opened.ends_with("line 60\n"));
    }

    #[test]
    fn the_gutter_mark_shows_the_hidden_lines_and_keeps_the_file_numbered() {
        let mut window = crate::test_support::open_viewer(None);
        window
            .app
            .open_prepared_item(PreparedItem::Comparison(Box::new(sixty_line_comparison())))
            .unwrap();
        window.turn();
        let marks = window.app().layout.expanders.clone();
        assert_eq!(
            marks.iter().map(|(line, _)| *line).collect::<Vec<_>>(),
            [4, 12, 20]
        );
        // The gap between the two changes is small enough to close at once.
        window.click_in(marks[1].1);
        finish_page(&mut window.app);
        let numbers = |app: &App| {
            app.tabs[0]
                .comparison
                .as_ref()
                .unwrap()
                .numbers
                .as_ref()
                .unwrap()
                .right
                .iter()
                .flatten()
                .copied()
                .collect::<Vec<_>>()
        };
        assert_eq!(numbers(&window.app), (7..=43).collect::<Vec<_>>());
        assert_eq!(gaps_of(&window.app), [(4, 1, 6), (42, 44, 60)]);
        assert!(window.app.tabs[0]
            .document
            .text()
            .contains("line 13\nline 14\n"));
        assert!(!window.app.tabs[0].document.text().contains("fn forty()"));

        // The keyboard reaches the same: the caret on the note after the
        // last change, and the command shows what is left of the file.
        let start = window.app.tabs[0].document.line_start(42);
        window.app.tabs[0].document.place_caret(start, false);
        assert!(window
            .app
            .command_enabled(crate::app::Command::ShowMoreLines));
        window.app.run_command(crate::app::Command::ShowMoreLines);
        finish_page(&mut window.app);
        assert_eq!(gaps_of(&window.app), [(4, 1, 6)]);
        assert!(window.app.tabs[0]
            .document
            .text()
            .ends_with("line 59\nline 60"));
        assert_eq!(
            window.app.tabs[0]
                .document
                .position_of(window.app.tabs[0].document.caret())
                .line,
            42,
            "the caret stays where the note stood"
        );

        window.app.run_command(crate::app::Command::ShowWholeFile);
        finish_page(&mut window.app);
        assert!(gaps_of(&window.app).is_empty());
        assert_eq!(numbers(&window.app), (1..=60).collect::<Vec<_>>());
        assert!(!window
            .app
            .command_enabled(crate::app::Command::ShowMoreLines));
    }

    #[test]
    fn the_whole_file_is_shown_from_above_its_only_gap_and_from_either_side() {
        // The file's first hunk starts at its first line, so the only lines left out are below it.
        let metadata =
            "diff --git a/f.rs b/f.rs\nindex 1111111..2222222 100644\n--- a/f.rs\n+++ b/f.rs\n";
        let rest = |last: usize| {
            (2..=last)
                .map(|n| format!(" line {n}\n"))
                .collect::<String>()
        };
        let shown = format!(
            "{metadata}@@ -1,5 +1,4 @@\n-one old\n-one more\n+line 1\n{}",
            rest(4)
        );
        let whole = format!(
            "{metadata}@@ -1,61 +1,60 @@\n-one old\n-one more\n+line 1\n{}",
            rest(60)
        );
        for (line, reference) in [(0, false), (5, false), (7, false), (6, true)] {
            let mut app = App::start(crate::store::Store::unkept()).unwrap();
            app.open_prepared_item(PreparedItem::Comparison(Box::new(paged_comparison(
                &shown, &whole,
            ))))
            .unwrap();
            let layout = crate::test_support::measured(&mut app);
            app.set_viewport(layout.visible_rows(), layout.visible_columns());
            assert_eq!(gaps_of(&app), [(9, 5, 60)]);
            if reference {
                let left = &app.tabs[0].comparison.as_ref().unwrap().left;
                assert_eq!(left.line(line), "one more");
                let start = left.line_start(line);
                assert!(app.select_reference(start..start));
            } else {
                let start = app.tabs[0].document.line_start(line);
                app.tabs[0].document.place_caret(start, false);
            }
            let kept = app.right_caret_line().unwrap();
            let text = app.tabs[0].document.line(kept).to_owned();
            assert!(!app.command_enabled(crate::app::Command::ShowMoreLines));
            assert!(app.command_enabled(crate::app::Command::ShowWholeFile));
            app.run_command(crate::app::Command::ShowWholeFile);
            assert!(app.tabs[0].diff_pages.as_ref().unwrap().busy(), "{line}");
            finish_page(&mut app);
            assert!(gaps_of(&app).is_empty());
            let document = &app.tabs[0].document;
            assert!(document.text().ends_with("line 59\nline 60"));
            let caret = document.position_of(document.caret()).line;
            assert_eq!(caret, kept, "the caret stays on its line");
            assert_eq!(document.line(caret), text);
            assert_eq!(app.scroll_row.offset(), 0, "and the window where it was");
            assert!(!app.command_enabled(crate::app::Command::ShowWholeFile));
        }
    }

    #[test]
    fn more_lines_shown_in_the_last_part_are_there_when_it_comes_back() {
        let (shown, whole, _) = sixty_lines();
        // A new file before it fills the first part, so this file is in the last one.
        let count = 16_000;
        let before = format!(
            "diff --git a/new b/new\nnew file mode 100644\n--- /dev/null\n+++ b/new\n@@ -0,0 +1,{count} @@\n{}",
            (1..=count)
                .map(|n| format!("+line {n}\n"))
                .collect::<String>()
        );
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        app.open_prepared_item(PreparedItem::Comparison(Box::new(paged_comparison(
            &format!("{before}{shown}"),
            &format!("{before}{whole}"),
        ))))
        .unwrap();
        use crate::app::Command;
        while app.command_enabled(Command::NextDiffPart) {
            app.run_command(Command::NextDiffPart);
            finish_page(&mut app);
        }
        let last = app.tabs[0].diff_pages.as_ref().unwrap().current;
        assert!(last > 0);
        let there_and_back = |app: &mut App| {
            for command in [Command::PreviousDiffPart, Command::NextDiffPart] {
                app.run_command(command);
                finish_page(app);
            }
            assert_eq!(app.tabs[0].diff_pages.as_ref().unwrap().current, last);
            assert!(!app.command_enabled(Command::NextDiffPart));
        };
        for hidden in [2, 1, 0] {
            let gaps = gaps_of(&app);
            let start = app.tabs[0].document.line_start(gaps[0].0);
            app.tabs[0].document.place_caret(start, false);
            app.run_command(if hidden == 0 {
                Command::ShowWholeFile
            } else {
                Command::ShowMoreLines
            });
            finish_page(&mut app);
            let expanded = app.tabs[0].document.text().to_owned();
            let gaps = gaps_of(&app);
            assert_eq!(gaps.len(), hidden);
            there_and_back(&mut app);
            assert_eq!(app.tabs[0].document.text(), expanded);
            assert_eq!(gaps_of(&app), gaps, "what is still hidden is still offered");
        }
        assert!(app.tabs[0].document.text().ends_with("line 59\nline 60"));
    }

    #[test]
    fn a_version_opens_on_its_own_at_the_caret_s_line() {
        let (_, _, after) = sixty_lines();
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        app.open_prepared_item(PreparedItem::Comparison(Box::new(sixty_line_comparison())))
            .unwrap();
        let forty = app.tabs[0]
            .document
            .text()
            .lines()
            .position(|line| line == "forty")
            .unwrap();
        let start = app.tabs[0].document.line_start(forty);
        app.tabs[0].document.place_caret(start, false);
        assert!(app.command_enabled(crate::app::Command::OpenVersion));
        app.run_command(crate::app::Command::OpenVersion);
        let pages = app.tabs[0].diff_pages.as_mut().unwrap();
        if let Some(task) = pages.opening.take() {
            let result = task.finish();
            pages.opening = Some(seeddesk_app_storage::saved::ReadTask::ready(result));
            app.poll_diff_pages();
        }
        assert_eq!(app.tabs.len(), 2);
        let opened = &app.tabs[app.active];
        assert_eq!(opened.document.text(), after);
        assert_eq!(opened.record.title(), "f.rs");
        assert_eq!(opened.snapshot.as_deref(), Some("After this change"));
        assert_eq!(
            opened.document.position_of(opened.document.caret()).line,
            39,
            "line 40 is shown and selected"
        );
    }

    #[test]
    fn image_descriptor_opens_a_frozen_pair_and_an_added_picture_in_order() {
        use std::os::{fd::AsFd, unix::net::UnixListener};
        let scratch = seeddesk_app_storage::test_support::Directory::new("np-images");
        let relative =
            std::path::Path::new(seeddesk_ui::notepad_owner::RENDEZVOUS).join("img.sock");
        let socket = scratch.join(&relative);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(socket).unwrap();
        let capture = file_with("np-text-patch", "Binary files differ");
        let path = scratch.join("pairs");
        let old = seeddesk_app_media::png::encode(1, 1, &[80, 90, 10, 255]).unwrap();
        let new = seeddesk_app_media::png::encode(1, 1, &[80, 90, 10, 200]).unwrap();
        let mut data = b"SDPIC001".to_vec();
        for (heading, before) in [("first", Some(&old)), ("second", None)] {
            for bytes in [
                Some(heading.as_bytes()),
                before.map(Vec::as_slice),
                Some(new.as_slice()),
            ] {
                data.extend(bytes.map_or(u64::MAX, |b| b.len() as u64).to_le_bytes());
                data.extend(bytes.unwrap_or_default());
            }
        }
        seeddesk_atomic_file::write(&path, data).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let sender = std::thread::spawn(move || {
            let (connection, _) = listener.accept().unwrap();
            for side in [capture, file] {
                seeddesk_ui::notepad_owner::send_descriptor(&connection, side.as_fd()).unwrap();
            }
        });
        let item = PagedRequest {
            path: "icon.png".into(),
            against: "base".into(),
            diff_socket: relative,
        }
        .prepare_in(&scratch.path)
        .unwrap();
        sender.join().unwrap();
        let PreparedItem::Pictures(_, _, source) = item else {
            panic!("expected pictures")
        };
        let history = source.revisions().unwrap();
        assert_eq!(history.len(), 2);
        let first = source.load(&history[0]).unwrap();
        assert_eq!(first.analyze(0).unwrap().count, 1);
        assert_eq!(first.analyze(55).unwrap().count, 0);
        assert_eq!(history[1].heading, "second");
        assert!(source.load(&history[1]).unwrap().left.is_none());
    }

    #[test]
    fn whole_files_come_as_a_second_descriptor_and_a_lone_capture_still_opens() {
        use std::os::{fd::AsFd, unix::net::UnixListener};
        let (shown, whole, _) = sixty_lines();
        let scratch = seeddesk_app_storage::test_support::Directory::new("np-two");
        let relative =
            std::path::Path::new(seeddesk_ui::notepad_owner::RENDEZVOUS).join("two.sock");
        let socket = scratch.join(&relative);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let (capture, whole) = (file_with("np-two-a", &shown), file_with("np-two-b", &whole));
        let sender = std::thread::spawn(move || {
            let (connection, _) = listener.accept().unwrap();
            seeddesk_ui::notepad_owner::send_descriptor(&connection, capture.as_fd()).unwrap();
            seeddesk_ui::notepad_owner::send_descriptor(&connection, whole.as_fd()).unwrap();
        });
        let item = PagedRequest {
            path: "f.rs".into(),
            against: "Against base".into(),
            diff_socket: relative,
        }
        .prepare_in(&scratch.path)
        .unwrap();
        sender.join().unwrap();
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        app.open_prepared_item(item).unwrap();
        assert!(app.tabs[0].diff_pages.as_ref().unwrap().offers_more());
        assert_eq!(gaps_of(&app).len(), 3);

        app.open_prepared_item(received_comparison()).unwrap();
        let lone = app.tabs[app.active].diff_pages.as_ref().unwrap();
        assert!(!lone.offers_more());
        assert!(!app.command_enabled(crate::app::Command::ShowMoreLines));
        assert!(!app.command_enabled(crate::app::Command::OpenVersion));
    }

    #[test]
    fn captured_hunks_keep_headers_marker_like_content_and_separate_change_blocks() {
        let patch = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -10,2 +10,3 @@\n---old\n+++new\n+added\n same\n@@ -90 +91 @@\n-old\n+new\n";
        let excerpts = excerpts(patch);
        let (left, right) = excerpts.sides();
        let (rows, numbers) = (excerpts.rows, excerpts.numbers);
        assert!(left.contains("\n--old\n"));
        assert!(right.contains("\n++new\nadded\n"));
        assert!(left.contains("@@ -90 +91 @@"));
        assert_eq!(numbers.left[4], Some(10));
        assert_eq!(numbers.right[5], Some(11));
        assert_eq!(numbers.left.last(), Some(&Some(90)));
        assert_eq!(numbers.right.last(), Some(&Some(91)));
        assert_eq!(numbers.largest, 91);
        assert_eq!(rows.iter().filter(|row| row.changed).count(), 3);
        assert!(rows
            .iter()
            .any(|row| row.left.is_none() && row.right.is_some()));
    }
}

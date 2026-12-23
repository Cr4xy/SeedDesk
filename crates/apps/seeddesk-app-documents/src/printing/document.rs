//! Page layout in PDF points, rendered by the apps' canvas and text at 144 dpi.
use crate::{
    canvas::Canvas,
    geom::Rect,
    picture::Picture,
    text::{self, Align, Text},
};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::document::SaveError;
fn error(key: &'static str) -> SaveError {
    SaveError::Owned(crate::localization::owned(key, &[], None))
}

const INK: u32 = 0xff000000; // theme-ratchet: content

#[derive(Clone, Debug)]
pub enum Content {
    Text(String),
    Picture(Picture),
    /// The first row names the columns and is repeated on subsequent pages.
    Table(Vec<Vec<String>>),
}

#[derive(Clone, Debug)]
pub struct Document {
    pub title: String,
    pub content: Vec<Content>,
}
impl Document {
    pub fn text(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            content: vec![Content::Text(body.into())],
        }
    }
    pub fn picture(title: impl Into<String>, picture: Picture) -> Self {
        Self {
            title: title.into(),
            content: vec![Content::Picture(picture)],
        }
    }
    /// Keep article and message blocks in reading order, with loaded pictures
    /// where their figure occurs and link destinations available on paper.
    pub fn append_rich<'a>(
        &mut self,
        rich: &crate::rich_text::Document,
        mut picture: impl FnMut(usize) -> Option<&'a Picture>,
    ) {
        use crate::rich_text::Style;
        let mut body = String::new();
        for block in &rich.blocks {
            if let Style::Picture(index) = block.style {
                if !body.is_empty() {
                    self.push(Content::Text(std::mem::take(&mut body)));
                }
                if let Some(image) = picture(index) {
                    self.push(Content::Picture(image.clone()));
                }
                if let Some(figure) = rich.figures.get(index) {
                    body.push_str(&figure.alt);
                    body.push('\n');
                }
            } else {
                body.push_str(&"> ".repeat(usize::from(block.quote)));
                if block.style == Style::Rule {
                    body.push_str("──────");
                } else {
                    body.push_str(&block.text());
                }
                body.push('\n');
            }
        }
        if !rich.links.is_empty() {
            body.push_str("\nLinks:\n");
            body.push_str(&rich.links.join("\n"));
        }
        if !body.is_empty() {
            self.push(Content::Text(body));
        }
    }
    /// Whether this is nothing but one picture that is wider than it is tall, which a page turned
    /// on its side shows larger.
    pub(super) fn lies_across(&self) -> bool {
        matches!(
            self.content.as_slice(),
            [Content::Picture(picture)] if picture.width() > picture.height()
        )
    }
    pub fn push(&mut self, content: Content) {
        self.content.push(content);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSetup {
    pub width_mm: f64,
    pub height_mm: f64,
    pub landscape: bool,
    pub margin_mm: f64,
}
impl Default for PageSetup {
    fn default() -> Self {
        Self {
            width_mm: 210.0,
            height_mm: 297.0,
            landscape: false,
            margin_mm: 15.0,
        }
    }
}
impl PageSetup {
    pub fn size(self) -> Result<(i32, i32, i32), String> {
        self.size_message().map_err(String::from)
    }
    fn size_message(self) -> Result<(i32, i32, i32), SaveError> {
        if ![self.width_mm, self.height_mm, self.margin_mm]
            .iter()
            .all(|n| n.is_finite())
            || !(25.0..=600.0).contains(&self.width_mm)
            || !(25.0..=600.0).contains(&self.height_mm)
            || !(5.0..=50.0).contains(&self.margin_mm)
        {
            return Err(error("This paper size or margin cannot be laid out."));
        }
        let points = |mm: f64| (mm * 72.0 / 25.4).round() as i32;
        let (w, h) = (points(self.width_mm), points(self.height_mm));
        let (w, h) = if self.landscape { (h, w) } else { (w, h) };
        let m = points(self.margin_mm);
        if w - m * 2 < 36 || h - m * 2 < 72 {
            return Err(error("Choose smaller margins for this paper."));
        }
        Ok((w, h, m))
    }
}

#[derive(Clone, Debug)]
pub enum Mark {
    Text(Rect, String),
    Picture(Rect, usize),
    Line(Rect),
}
#[derive(Clone, Debug)]
pub struct Pages {
    pub width: i32,
    pub height: i32,
    pub margin: i32,
    pub pages: Vec<Vec<Mark>>,
}

const ROW: i32 = 16;
const CANCELLED: &str = "Printing was cancelled before submission.";
const MEMORY: &str = "There is not enough memory to prepare the printed document.";

#[derive(Clone, Copy, Debug)]
struct Cursor {
    byte: usize,
    tabs: u8,
    leading: bool,
}
impl Default for Cursor {
    fn default() -> Self {
        Self {
            byte: 0,
            tabs: 0,
            leading: true,
        }
    }
}
#[derive(Clone)]
struct Characters<'a> {
    body: &'a str,
    cursor: Cursor,
    indentation: bool,
    abort: &'a dyn Fn() -> bool,
}
impl Iterator for Characters<'_> {
    type Item = char;
    fn next(&mut self) -> Option<char> {
        loop {
            if (self.abort)() {
                return None;
            }
            let character = if self.cursor.tabs > 0 {
                self.cursor.tabs -= 1;
                ' '
            } else {
                let character = self.body.get(self.cursor.byte..)?.chars().next()?;
                self.cursor.byte += character.len_utf8();
                if self.indentation && character == '\r' {
                    continue;
                }
                if self.indentation && character == '\t' {
                    self.cursor.tabs = 3;
                    ' '
                } else {
                    character
                }
            };
            if character == '\n' {
                self.cursor.leading = true;
                return Some(character);
            }
            if character != ' ' {
                self.cursor.leading = false;
            }
            return Some(
                if self.indentation && self.cursor.leading && character == ' ' {
                    '\u{a0}'
                } else {
                    character
                },
            );
        }
    }
}
#[derive(Clone, Copy, Debug, Default)]
struct Cell {
    cursor: Cursor,
    wrap: text::WrapState,
}
fn next_line(
    font: &Text,
    body: &str,
    width: i32,
    indentation: bool,
    cell: &mut Cell,
    abort: &dyn Fn() -> bool,
) -> Option<String> {
    let source = Characters {
        body,
        cursor: cell.cursor,
        indentation,
        abort,
    };
    let mut lines = text::wrapped_content_lines(font, source, width, 11.0, cell.wrap);
    let line = lines.next();
    let (source, wrap) = lines.checkpoint();
    cell.cursor = source.cursor;
    cell.wrap = wrap;
    line
}
#[derive(Clone, Copy, Debug)]
struct TablePosition {
    columns: usize,
    first: usize,
    row: usize,
    cells: [Cell; 6],
}
#[derive(Clone, Copy, Debug, Default)]
struct Position {
    block: usize,
    cell: Cell,
    table: Option<TablePosition>,
    repeat_header: bool,
    finished: bool,
}
struct Paginator<'a> {
    document: &'a Document,
    font: Text,
    width: i32,
    height: i32,
    margin: i32,
    y: i32,
    position: Position,
    abort: &'a dyn Fn() -> bool,
}
impl<'a> Paginator<'a> {
    fn new(
        document: &'a Document,
        setup: PageSetup,
        position: Position,
        abort: &'a dyn Fn() -> bool,
    ) -> Result<Self, SaveError> {
        let (width, height, margin) = setup.size_message()?;
        Ok(Self {
            document,
            font: Text::new()?,
            width,
            height,
            margin,
            y: margin + 28,
            position,
            abort,
        })
    }
    fn top(&self) -> i32 {
        self.margin + 28
    }
    fn bottom(&self) -> i32 {
        self.height - self.margin - 22
    }
    fn page(&mut self) -> Result<Option<Vec<Mark>>, SaveError> {
        if self.position.finished {
            return Ok(None);
        }
        let mut marks = Vec::new();
        loop {
            if (self.abort)() {
                return Err(error(CANCELLED));
            }
            let Some(content) = self.document.content.get(self.position.block) else {
                self.position.finished = true;
                return Ok(Some(marks));
            };
            match content {
                Content::Text(body) => {
                    if self.position.cell.wrap.is_finished() {
                        self.position.block += 1;
                        self.position.cell = Cell::default();
                        self.y += ROW;
                        continue;
                    }
                    if self.y + ROW > self.bottom() {
                        self.y = self.top();
                        if !marks.is_empty() {
                            return Ok(Some(marks));
                        }
                    }
                    if let Some(line) = next_line(
                        &self.font,
                        body,
                        self.width - 2 * self.margin,
                        true,
                        &mut self.position.cell,
                        self.abort,
                    ) {
                        marks.try_reserve(1).map_err(|_| error(MEMORY))?;
                        marks.push(Mark::Text(
                            Rect::new(self.margin, self.y, self.width - 2 * self.margin, ROW),
                            line.replace('\u{a0}', " "),
                        ));
                        self.y += ROW;
                    }
                }
                Content::Picture(picture) => {
                    if self.y != self.top() && !marks.is_empty() {
                        self.y = self.top();
                        return Ok(Some(marks));
                    }
                    let caption_room = if matches!(
                        self.document.content.get(self.position.block + 1),
                        Some(Content::Text(_))
                    ) {
                        ROW * 3
                    } else {
                        0
                    };
                    let room = Rect::new(
                        self.margin,
                        self.top(),
                        self.width - 2 * self.margin,
                        (self.bottom() - self.top() - caption_room).max(ROW),
                    );
                    let area =
                        room.fitted(f64::from(picture.width()) / f64::from(picture.height()));
                    marks.try_reserve(1).map_err(|_| error(MEMORY))?;
                    marks.push(Mark::Picture(area, self.position.block));
                    self.y = area.bottom() + ROW;
                    self.position.block += 1;
                }
                Content::Table(rows) => {
                    if self.position.table.is_none() {
                        let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
                        if columns == 0 {
                            self.position.block += 1;
                            continue;
                        }
                        self.position.table = Some(TablePosition {
                            columns,
                            first: 1,
                            row: 0,
                            cells: [Cell::default(); 6],
                        });
                        if self.y != self.top() && !marks.is_empty() {
                            self.y = self.top();
                            return Ok(Some(marks));
                        }
                    }
                    let mut table = self.position.table.unwrap();
                    let across = ((self.width - 2 * self.margin) / 60).clamp(1, 6) as usize;
                    if across == 1 && table.columns > 1 {
                        return Err(error(
                            "Choose larger paper or smaller margins for this table.",
                        ));
                    }
                    let end = table.first.saturating_add(across - 1).min(table.columns);
                    let count = 1 + end.saturating_sub(table.first);
                    let cell_width = (self.width - 2 * self.margin) / count as i32;
                    if table.row == rows.len() {
                        if end >= table.columns {
                            self.position.block += 1;
                            self.position.table = None;
                            continue;
                        }
                        table.first = end;
                        table.row = 0;
                        table.cells = [Cell::default(); 6];
                        self.position.table = Some(table);
                        if !marks.is_empty() {
                            self.y = self.top();
                            return Ok(Some(marks));
                        }
                        continue;
                    }
                    let header = self.header(rows, table, count, cell_width)?;
                    if self.position.repeat_header {
                        for line in 0..header.iter().map(Vec::len).max().unwrap_or(1) {
                            append_table_line(
                                &mut marks,
                                self.margin,
                                self.width,
                                self.y,
                                cell_width,
                                &header
                                    .iter()
                                    .map(|c| c.get(line).cloned().unwrap_or_default())
                                    .collect::<Vec<_>>(),
                            )?;
                            self.y += ROW;
                        }
                        self.position.repeat_header = false;
                    }
                    if self.y + ROW > self.bottom() {
                        self.position.repeat_header = table.row > 0;
                        self.y = self.top();
                        return Ok(Some(marks));
                    }
                    let mut cells = Vec::with_capacity(count);
                    for i in 0..count {
                        let column = if i == 0 { 0 } else { table.first + i - 1 };
                        let body = rows[table.row]
                            .get(column)
                            .map(String::as_str)
                            .unwrap_or("");
                        cells.push(
                            next_line(
                                &self.font,
                                body,
                                cell_width - 8,
                                false,
                                &mut table.cells[i],
                                self.abort,
                            )
                            .unwrap_or_default(),
                        );
                    }
                    append_table_line(
                        &mut marks,
                        self.margin,
                        self.width,
                        self.y,
                        cell_width,
                        &cells,
                    )?;
                    self.y += ROW;
                    if table.cells[..count]
                        .iter()
                        .all(|cell| cell.wrap.is_finished())
                    {
                        table.row += 1;
                        table.cells = [Cell::default(); 6];
                    }
                    self.position.table = Some(table);
                }
            }
        }
    }
    fn header(
        &self,
        rows: &[Vec<String>],
        table: TablePosition,
        count: usize,
        cell_width: i32,
    ) -> Result<Vec<Vec<String>>, SaveError> {
        let limit = ((self.bottom() - self.top()) / 2 / ROW).max(0) as usize;
        let mut header = Vec::with_capacity(count);
        for i in 0..count {
            let column = if i == 0 { 0 } else { table.first + i - 1 };
            let body = rows[0].get(column).map(String::as_str).unwrap_or("");
            let mut cell = Cell::default();
            let mut lines = Vec::new();
            while let Some(line) = next_line(
                &self.font,
                body,
                cell_width - 8,
                false,
                &mut cell,
                self.abort,
            ) {
                if (self.abort)() {
                    return Err(error(CANCELLED));
                }
                lines.push(line);
                if lines.len() > limit {
                    return Err(error("The column headings are too long for this paper."));
                }
            }
            header.push(lines);
        }
        Ok(header)
    }
}
fn append_table_line(
    marks: &mut Vec<Mark>,
    margin: i32,
    width: i32,
    y: i32,
    cell_width: i32,
    cells: &[String],
) -> Result<(), SaveError> {
    marks
        .try_reserve(cells.len() + 1)
        .map_err(|_| error(MEMORY))?;
    for (i, cell) in cells.iter().enumerate() {
        marks.push(Mark::Text(
            Rect::new(margin + i as i32 * cell_width + 4, y, cell_width - 8, ROW),
            cell.clone(),
        ));
    }
    marks.push(Mark::Line(Rect::new(margin, y + 15, width - margin * 2, 1)));
    Ok(())
}

/// Only source positions are retained between pages, never all their text.
#[derive(Debug)]
pub(super) struct PageIndex {
    pub(super) setup: PageSetup,
    positions: Vec<Position>,
    pub width: i32,
    pub height: i32,
    pub margin: i32,
}
impl PageIndex {
    pub fn build(
        document: &Document,
        setup: PageSetup,
        abort: &dyn Fn() -> bool,
    ) -> Result<Self, SaveError> {
        let mut paginator = Paginator::new(document, setup, Position::default(), abort)?;
        let mut positions = Vec::new();
        loop {
            let position = paginator.position;
            if paginator.page()?.is_none() {
                break;
            }
            positions.try_reserve(1).map_err(|_| error(MEMORY))?;
            positions.push(position);
        }
        Ok(Self {
            setup,
            positions,
            width: paginator.width,
            height: paginator.height,
            margin: paginator.margin,
        })
    }
    pub fn len(&self) -> usize {
        self.positions.len()
    }
    pub(super) fn page(
        &self,
        document: &Document,
        index: usize,
        abort: &dyn Fn() -> bool,
    ) -> Result<Vec<Mark>, SaveError> {
        let position = *self
            .positions
            .get(index)
            .ok_or(error("That page is unavailable."))?;
        Paginator::new(document, self.setup, position, abort)?
            .page()?
            .ok_or_else(|| error("That page is unavailable."))
    }
    pub fn render(
        &self,
        document: &Document,
        index: usize,
        abort: &dyn Fn() -> bool,
    ) -> Result<Picture, SaveError> {
        let marks = self.page(document, index, abort)?;
        render(
            document,
            self.width,
            self.height,
            self.margin,
            &marks,
            index,
            self.len(),
            abort,
        )
    }
}

/// Collecting compatibility interface; the live flow uses the page index.
pub fn layout(document: &Document, setup: PageSetup) -> Result<Pages, String> {
    let abort = || false;
    let index = PageIndex::build(document, setup, &abort)?;
    let mut pages = Vec::new();
    pages
        .try_reserve_exact(index.len())
        .map_err(|_| error(MEMORY))?;
    for page in 0..index.len() {
        pages.push(index.page(document, page, &abort)?);
    }
    Ok(Pages {
        width: index.width,
        height: index.height,
        margin: index.margin,
        pages,
    })
}
impl Pages {
    pub fn render(&self, document: &Document, index: usize) -> Result<Picture, String> {
        let marks = self
            .pages
            .get(index)
            .ok_or(error("That page is unavailable."))?;
        render(
            document,
            self.width,
            self.height,
            self.margin,
            marks,
            index,
            self.pages.len(),
            &|| false,
        )
        .map_err(String::from)
    }
}
#[allow(clippy::too_many_arguments)]
fn render(
    document: &Document,
    width: i32,
    height: i32,
    margin: i32,
    marks: &[Mark],
    index: usize,
    total: usize,
    abort: &dyn Fn() -> bool,
) -> Result<Picture, SaveError> {
    if abort() {
        return Err(error(CANCELLED));
    }
    let (w, h) = (
        width.checked_mul(2).ok_or(error(MEMORY))?,
        height.checked_mul(2).ok_or(error(MEMORY))?,
    );
    let size = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(error(MEMORY))?;
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(size).map_err(|_| error(MEMORY))?;
    pixels.resize(size, 255);
    let mut canvas = Canvas::content(&mut pixels, w, h, 2);
    let font = Text::new()?;
    font.draw_content_in(
        &mut canvas,
        Rect::new(margin, margin, width - margin * 2, 22),
        Align::Left,
        &document.title,
        12.0,
        INK,
    );
    for mark in marks {
        if abort() {
            return Err(error(CANCELLED));
        }
        match mark {
            Mark::Text(area, words) => {
                font.draw_content_in(&mut canvas, *area, Align::Left, words, 11.0, INK);
            }
            Mark::Picture(area, i) => {
                if let Some(Content::Picture(picture)) = document.content.get(*i) {
                    canvas.picture(*area, picture);
                }
            }
            Mark::Line(area) => canvas.fill(*area, 0xffcccccc), // theme-ratchet: content
        }
    }
    font.draw_content_in(
        &mut canvas,
        Rect::new(margin, height - margin - 18, width - margin * 2, 18),
        Align::Centre,
        &format!("{} / {total}", index + 1),
        10.0,
        INK,
    );
    if abort() {
        return Err(error(CANCELLED));
    }
    let mut argb = Vec::new();
    argb.try_reserve_exact(size / 4)
        .map_err(|_| error(MEMORY))?;
    argb.extend(
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_ne_bytes),
    );
    Picture::new(w, h, argb).ok_or_else(|| error("The page could not be drawn."))
}

const PDF_MAX_OFFSET: u64 = 9_999_999_999;
struct Pdf<'a> {
    sink: &'a mut dyn std::io::Write,
    offset: u64,
    offsets: Vec<u64>,
}
impl Pdf<'_> {
    fn write(&mut self, bytes: &[u8]) -> Result<(), SaveError> {
        let next = self
            .offset
            .checked_add(bytes.len() as u64)
            .filter(|n| *n <= PDF_MAX_OFFSET)
            .ok_or(error(
                "This document is too large for the PDF form SeedDesk writes.",
            ))?;
        self.sink.write_all(bytes).map_err(|e| {
            SaveError::Detail(
                crate::localization::owned("print.store.heading", &[], None),
                e.to_string(),
            )
        })?;
        self.offset = next;
        Ok(())
    }
    fn begin(&mut self) -> Result<(), SaveError> {
        self.offsets.try_reserve(1).map_err(|_| error(MEMORY))?;
        self.offsets.push(self.offset);
        self.write(format!("{} 0 obj\n", self.offsets.len() - 1).as_bytes())
    }
    fn object(&mut self, body: &[u8]) -> Result<(), SaveError> {
        self.begin()?;
        self.write(body)?;
        self.write(b"\nendobj\n")
    }
    fn stream(&mut self, properties: &str, data: &[u8]) -> Result<(), SaveError> {
        self.begin()?;
        self.write(format!("<< {properties} /Length {} >>\nstream\n", data.len()).as_bytes())?;
        self.write(data)?;
        self.write(b"\nendstream\nendobj\n")
    }
}
pub fn pdf(
    document: &Document,
    setup: PageSetup,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    pdf_to(
        document,
        setup,
        &super::OutputOptions::default(),
        cancelled,
        &mut bytes,
    )?;
    Ok(bytes)
}
/// Render selected pages using the same bounded page renderer as printing.
pub fn pdf_with_options(
    document: &Document,
    setup: PageSetup,
    options: &super::OutputOptions,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    pdf_to(document, setup, options, cancelled, &mut bytes)?;
    Ok(bytes)
}

/// Write a PDF atomically; callers run this off the window thread after a
/// confirmed save destination. Cancellation or failure leaves the old file.
pub fn write_pdf(
    document: &Document,
    setup: PageSetup,
    options: &super::OutputOptions,
    cancelled: &AtomicBool,
    destination: &std::path::Path,
) -> Result<(), SaveError> {
    let staged = seeddesk_atomic_file::Replacing::create(destination)
        .map_err(|e| SaveError::External(e.to_string()))?;
    stage_pdf(document, setup, options, cancelled, staged)?
        .commit_synced()
        .map_err(|e| SaveError::External(e.to_string()))
}

/// Native save actions share ordering with every document window. Resolve and
/// stage on the worker, retaining the action's owner through synced publication.
/// The admitted destination is written exactly, as `publication` allows.
#[allow(clippy::too_many_arguments)] // One save action's complete description.
pub(super) fn write_pdf_ordered(
    document: &Document,
    setup: PageSetup,
    options: &super::OutputOptions,
    cancelled: &AtomicBool,
    destination: &std::path::Path,
    owner: &crate::document::save_order::Owner,
    intent: crate::document::save_order::Intent,
    publication: crate::document::save_order::Publication,
) -> Result<bool, SaveError> {
    let admission = owner
        .admit(destination, intent)
        .map_err(|e| SaveError::External(e.to_string()))?;
    let staged = seeddesk_atomic_file::Replacing::create_exact(admission.destination())
        .map_err(|e| SaveError::External(e.to_string()))?;
    let staged = stage_pdf(document, setup, options, cancelled, staged)?;
    admission
        .publish_as(staged, publication)
        .map_err(|e| SaveError::External(e.to_string()))
}

fn stage_pdf(
    document: &Document,
    setup: PageSetup,
    options: &super::OutputOptions,
    cancelled: &AtomicBool,
    staged: seeddesk_atomic_file::Replacing,
) -> Result<seeddesk_atomic_file::Replacing, SaveError> {
    let mut file = staged.file();
    pdf_to(document, setup, options, cancelled, &mut file)?;
    if cancelled.load(Ordering::Acquire) {
        return Err(error(CANCELLED));
    }
    Ok(staged)
}

pub(super) fn pdf_snapshot(
    document: &Document,
    setup: PageSetup,
    options: &super::OutputOptions,
    cancelled: &AtomicBool,
    directory: &std::path::Path,
) -> Result<seeddesk_printing::DocumentSnapshot, SaveError> {
    let mut retained = None;
    seeddesk_printing::DocumentSnapshot::generate(directory, |sink| {
        pdf_to(document, setup, options, cancelled, sink).map_err(|error| {
            let diagnostic = error
                .render_in(crate::regional::Language::English)
                .unwrap_or_else(|diagnostic| diagnostic);
            retained = Some(error);
            diagnostic
        })
    })
    .map_err(|detail| {
        retained.unwrap_or_else(|| {
            SaveError::Detail(
                crate::localization::owned("print.store.heading", &[], None),
                detail,
            )
        })
    })
}
fn pdf_to(
    document: &Document,
    setup: PageSetup,
    options: &super::OutputOptions,
    cancelled: &AtomicBool,
    sink: &mut dyn std::io::Write,
) -> Result<(), SaveError> {
    let abort = || cancelled.load(Ordering::Acquire);
    let pages = PageIndex::build(document, setup, &abort)?;
    options.validate().map_err(SaveError::External)?;
    let selected = options.selection.count_in(pages.len());
    if selected == 0 {
        return Err(SaveError::External(
            "None of the selected pages are in this document.".into(),
        ));
    }
    let per_sheet = usize::from(options.pages_per_sheet);
    let sheets = selected.div_ceil(per_sheet);
    let mut selection = options.pages(pages.len());
    let mut writer = Pdf {
        sink,
        offset: 0,
        offsets: vec![0],
    };
    writer.write(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")?;
    writer.object(b"<< /Type /Catalog /Pages 2 0 R >>")?;
    writer.begin()?;
    writer.write(format!("<< /Type /Pages /Count {sheets} /Kids [").as_bytes())?;
    for sheet in 0..sheets {
        let id = sheet
            .checked_mul(per_sheet + 2)
            .and_then(|n| n.checked_add(3))
            .ok_or(error(MEMORY))?;
        if sheet != 0 {
            writer.write(b" ")?;
        }
        writer.write(format!("{id} 0 R").as_bytes())?;
    }
    writer.write(b"] >>\nendobj\n")?;
    for sheet in 0..sheets {
        if abort() {
            return Err(error(CANCELLED));
        }
        // Only one sheet's page numbers, never a document-sized raster set.
        let slots: Vec<_> = selection.by_ref().take(per_sheet).collect();
        let id = sheet
            .checked_mul(per_sheet + 2)
            .and_then(|n| n.checked_add(3))
            .ok_or(error(MEMORY))?;
        let name = |slot: usize| {
            if per_sheet == 1 {
                "PageImage".to_owned()
            } else {
                format!("PageImage{slot}")
            }
        };
        let resources = (0..slots.len())
            .map(|slot| format!("/{} {} 0 R", name(slot), id + 2 + slot))
            .collect::<Vec<_>>()
            .join(" ");
        writer.object(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /XObject << {} >> >> /Contents {} 0 R >>", pages.width, pages.height, resources, id + 1).as_bytes())?;
        let mut commands = String::new();
        let (columns, rows) = options.grid();
        let cell_width = f64::from(pages.width) / columns as f64;
        let cell_height = f64::from(pages.height) / rows as f64;
        let fit = (cell_width / f64::from(pages.width)).min(cell_height / f64::from(pages.height));
        let scale = fit * options.scale_percent / 100.0;
        let width = f64::from(pages.width) * scale;
        let height = f64::from(pages.height) * scale;
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err(SaveError::External(
                "The selected print scale cannot be represented.".into(),
            ));
        }
        for slot in 0..slots.len() {
            if per_sheet == 1 && options.scale_percent == 100.0 {
                commands.push_str(&format!(
                    "q {} 0 0 {} 0 0 cm /PageImage Do Q",
                    pages.width, pages.height
                ));
            } else {
                let left = (slot % columns) as f64 * cell_width;
                let bottom = (rows - 1 - slot / columns) as f64 * cell_height;
                let x = left + (cell_width - width) / 2.0;
                let y = bottom + (cell_height - height) / 2.0;
                commands.push_str(&format!("q {left} {bottom} {cell_width} {cell_height} re W n {width} 0 0 {height} {x} {y} cm /{} Do Q\n", name(slot)));
            }
        }
        writer.stream("", commands.as_bytes())?;
        for page in slots {
            if abort() {
                return Err(error(CANCELLED));
            }
            let picture = pages.render(document, page, &abort)?;
            let mut rgb = Vec::new();
            rgb.try_reserve_exact(picture.pixels().len().checked_mul(3).ok_or(error(MEMORY))?)
                .map_err(|_| error(MEMORY))?;
            for pixel in picture.pixels() {
                rgb.extend([
                    ((pixel >> 16) & 255) as u8,
                    ((pixel >> 8) & 255) as u8,
                    (pixel & 255) as u8,
                ]);
            }
            let encoded = run_length(&rgb).ok_or(error(MEMORY))?;
            writer.stream(&format!("/Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /RunLengthDecode", picture.width(), picture.height()), &encoded)?;
        }
    }
    let xref = writer.offset;
    writer.write(format!("xref\n0 {}\n0000000000 65535 f \n", writer.offsets.len()).as_bytes())?;
    for i in 1..writer.offsets.len() {
        writer.write(format!("{:010} 00000 n \n", writer.offsets[i]).as_bytes())?;
    }
    writer.write(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            writer.offsets.len()
        )
        .as_bytes(),
    )?;
    Ok(())
}
/// `bytes` run-length coded, or nothing when the memory for the longest
/// coding they can have is not there: every run of up to 128 bytes stored
/// literally behind a length byte, and the end mark.
fn run_length(bytes: &[u8]) -> Option<Vec<u8>> {
    let longest = bytes
        .len()
        .checked_add(bytes.len().div_ceil(128))?
        .checked_add(1)?;
    let mut out = Vec::new();
    out.try_reserve_exact(longest).ok()?;
    let mut at = 0;
    while at < bytes.len() {
        let mut end = at + 1;
        while end < bytes.len() && end - at < 128 && bytes[end] == bytes[at] {
            end += 1;
        }
        if end - at >= 3 {
            out.extend([(257 - (end - at)) as u8, bytes[at]]);
            at = end;
        } else {
            end = at + 1;
            while end < bytes.len() && end - at < 128 {
                if end + 2 < bytes.len()
                    && bytes[end] == bytes[end + 1]
                    && bytes[end] == bytes[end + 2]
                {
                    break;
                }
                end += 1;
            }
            out.push((end - at - 1) as u8);
            out.extend(&bytes[at..end]);
            at = end;
        }
    }
    out.push(128);
    Some(out)
}

#[cfg(test)]
mod sink_tests {
    use super::*;
    #[test]
    fn run_length_coding_stays_within_the_room_reserved_for_it() {
        let mixed: Vec<u8> = (0..2_000_u32)
            .map(|at| if at % 7 < 3 { 9 } else { (at % 251) as u8 })
            .collect();
        for bytes in [
            Vec::new(),
            vec![7],
            (0..=255_u8).cycle().take(1_000).collect(),
            vec![9; 1_000],
            mixed,
        ] {
            let coded = run_length(&bytes).expect("room for a small coding");
            let longest = bytes.len() + bytes.len().div_ceil(128) + 1;
            assert!(coded.len() <= longest, "{} > {longest}", coded.len());
            let (mut decoded, mut at) = (Vec::new(), 0);
            while coded[at] != 128 {
                let length = coded[at];
                if length < 128 {
                    decoded.extend(&coded[at + 1..at + 2 + usize::from(length)]);
                    at += 2 + usize::from(length);
                } else {
                    decoded.extend(std::iter::repeat_n(
                        coded[at + 1],
                        257 - usize::from(length),
                    ));
                    at += 2;
                }
            }
            assert_eq!(decoded, bytes);
        }
    }

    #[test]
    fn classic_pdf_offsets_refuse_overflow_before_writing() {
        let mut output = Vec::new();
        let mut writer = Pdf {
            sink: &mut output,
            offset: PDF_MAX_OFFSET,
            offsets: vec![0],
        };
        assert!(writer
            .write(b"x")
            .unwrap_err()
            .render_in(crate::regional::Language::English)
            .unwrap()
            .contains("PDF form"));
        assert_eq!(writer.offset, PDF_MAX_OFFSET);
        assert!(output.is_empty());
    }
    #[test]
    fn a_failed_pdf_sink_reports_storage_and_stops_generation() {
        struct Failed;
        impl std::io::Write for Failed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let error = pdf_to(
            &Document::text("Draft", "unsaved"),
            PageSetup::default(),
            &crate::printing::OutputOptions::default(),
            &AtomicBool::new(false),
            &mut Failed,
        )
        .unwrap_err();
        assert!(error
            .render_in(crate::regional::Language::English)
            .unwrap()
            .contains("could not be stored"));
    }
}

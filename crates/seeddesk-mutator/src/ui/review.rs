use crate::changed_files_layout;
use crate::character_advance;
use crate::draw_scrollbar;
use crate::draw_text;
use crate::fill_rect;
use crate::fit_text_prefix;
use crate::fit_text_suffix;
use crate::mutator_theme;
use crate::rounded_rect;
use crate::scrollbar_width;
use crate::text_width;
use crate::themed;
#[cfg(test)]
use crate::themed_metric;
use crate::try_selected_lines_text;
use crate::ui::skins::{self, looks};
use crate::veil_rect;
use crate::Area;
use crate::Canvas;
use crate::ChangedFilesLayout;
use crate::ChangedFilesPanel;
use crate::Color;
use crate::Font;
use anyhow::{Context, Result};
use seeddesk_ui::text_edit::{byte_offset_at_x, LineSelection, TextPosition};
use std::ops::Range;

pub(crate) const HEADER_ACTION_RIGHT: i32 = 28;
/// The space kept between two header controls, and between the leftmost one
/// and the header text it must not run into.
pub(crate) const HEADER_CONTROL_GAP: i32 = 16;
/// The side of one window control's square. SeedDesk decorates no window, so a
/// window that wants the usual minimize, maximize, and close controls draws
/// them itself and asks the desktop for what they mean.
pub(crate) const WINDOW_CONTROL_SIZE: i32 = 24;
pub(crate) const WINDOW_CONTROL_GAP: i32 = 8;
/// The color a message's ordinary text is drawn in, which the markdown colors
/// around it are mixed from.
pub(crate) fn message_text_color() -> Color {
    themed(|palette| palette.transcript.message_text)
}
/// A local file link is blue and ruled, so it reads as something a click
/// follows rather than as ordinary transcript text.
pub(crate) fn link_text_color() -> Color {
    themed(|palette| palette.transcript.link)
}
/// What the window is painted with behind everything else, which a bubble
/// that is not in the conversation yet is faded towards.
pub(crate) fn window_background_color() -> Color {
    themed(|palette| palette.window.background)
}
pub(crate) const CHANGED_FILES_PADDING: i32 = 24;
/// The card's own text begins with its heading and the line under it, so the
/// first file it lists is its third line.
pub(crate) const CHANGED_FILES_FIRST_ROW_LINE: usize = 2;
/// The heading's text size, and the room before each of the totals after it,
/// both at the designed text size.
const CHANGED_FILES_HEADING_SIZE: f32 = 21.0;
const CHANGED_FILES_TOTALS_GAP: i32 = 12;
/// The column each row's status word is drawn in, which the path then starts
/// clear of so the paths line up under one another however the statuses read.
#[cfg(test)]
pub(crate) fn changed_files_status_width() -> i32 {
    themed_metric(|spacing| spacing.review.changed_files_status_width)
}
/// Far-right column holding +/- line counts as two right-aligned sub-columns of half this width so
/// digits stay aligned regardless of number or path length.
#[cfg(test)]
pub(crate) fn changed_files_counts_width() -> i32 {
    themed_metric(|spacing| spacing.review.changed_files_counts_width)
}
/// The line under a file on a coordinator's card, naming who wrote it.
#[cfg(test)]
pub(crate) fn changed_files_writers_color() -> Color {
    themed(|palette| palette.review.changed_files_writers)
}
/// That line where a model not trusted with the gate or the VM harness wrote
/// part of it, drawn so it stands out from the plain ones around it.
#[cfg(test)]
pub(crate) fn changed_files_untrusted_writers_color() -> Color {
    themed(|palette| palette.review.changed_files_untrusted_writers)
}
pub(crate) use seeddesk_mutator_paint::selection_color;
/// The edge drawn along the foot of selected text, which marks a selection
/// wherever its band cannot stand apart from what it is swept over without
/// dimming the words on it.
pub(crate) fn selection_edge_color() -> Color {
    themed(|palette| palette.window.focus_ring)
}
/// How tall the edge along the foot of selected text is, in logical pixels.
pub(crate) const SELECTION_EDGE: i32 = 1;
pub(crate) fn fill_selection(canvas: &mut Canvas<'_>, x: i32, y: i32, width: i32, height: i32) {
    fill_rect(canvas, x, y, width, height, selection_color());
    let edge = SELECTION_EDGE.min(height);
    if edge > 0 {
        fill_rect(
            canvas,
            x,
            y + height - edge,
            width,
            edge,
            selection_edge_color(),
        );
    }
}
/// One column of the changed-files overlay card; each row opens its file on click.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChangedFilesCell {
    /// The bytes of its line this column spells.
    pub(crate) range: Range<usize>,
    /// Where its glyphs begin, and what they are — which is a shortened
    /// spelling of `range` when the column has less room than its text needs.
    pub(crate) x: i32,
    pub(crate) drawn: String,
    pub(crate) size: f32,
    pub(crate) color: Color,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChangedFilesDrawnLine {
    /// Which of the card's lines this is: the heading, the line under it, or
    /// one of a listed file's lines (`ChangedFilesPanel::file_line`).
    pub(crate) index: usize,
    /// The band a press in this line lands in, and the row its glyphs rest on.
    pub(crate) band: Area,
    baseline: i32,
    /// The top and height a sweep across this line is painted in, which is the
    /// line box its glyphs stand in rather than the whole band a press may
    /// land in: the heading's band reaches the top edge of the card.
    paint: (i32, i32),
    pub(crate) text: String,
    pub(crate) cells: Vec<ChangedFilesCell>,
}

#[cfg(test)]
impl ChangedFilesDrawnLine {
    pub(crate) fn baseline(&self) -> i32 {
        self.baseline
    }
}

/// Columns of one card line in reading order; joined by two spaces for clipboard selection so drags
/// can span partial or multiple columns.
pub(crate) fn changed_files_line_columns(
    panel: &ChangedFilesPanel,
    index: usize,
) -> Option<Vec<String>> {
    Some(match index {
        0 => {
            let mut columns = vec![panel.heading()];
            if let Some(lines) = panel.total_lines() {
                columns.push(format!("+{}", lines.added));
                columns.push(format!("-{}", lines.removed));
            }
            columns
        }
        1 => vec![panel.subtitle()],
        _ => {
            let (position, line) = panel.file_line(index)?;
            let file = panel.files.get(position)?;
            if line > 0 {
                return Some(vec![panel.writers_line(position)?.line.clone()]);
            }
            // The path is kept whole here even where the row had to shorten
            // it: what is copied is the path, not the spelling the card had
            // room for.
            let mut columns = vec![file.status.label().to_owned(), file.label()];
            match file.lines {
                Some(lines) => {
                    columns.push(format!("+{}", lines.added));
                    columns.push(format!("-{}", lines.removed));
                }
                // A file with no lines to count says so, rather than reading
                // as a file whose counts the card forgot to draw.
                None => columns
                    .push(crate::ui::view::panels_localization::text("changes.binary").to_owned()),
            }
            columns
        }
    })
}

/// Those columns joined into the line they spell, each with the bytes of it
/// they stand for. The two spaces between them belong to the line, so a sweep
/// that runs from one column into the next takes the gap with it.
pub(crate) fn joined_columns(columns: &[String]) -> (String, Vec<Range<usize>>) {
    let mut text = String::new();
    let mut ranges = Vec::new();
    for column in columns {
        if !text.is_empty() {
            text.push_str("  ");
        }
        let start = text.len();
        text.push_str(column);
        ranges.push(start..text.len());
    }
    (text, ranges)
}

pub(crate) fn changed_files_line_text(panel: &ChangedFilesPanel, index: usize) -> Option<String> {
    changed_files_line_columns(panel, index).map(|columns| joined_columns(&columns).0)
}

/// Single source of truth for card text and geometry so hit-testing, selection painting, and glyph
/// rendering cannot drift apart.
pub(crate) fn changed_files_drawn_lines(
    font: &Font,
    layout: ChangedFilesLayout,
    panel: &ChangedFilesPanel,
) -> Vec<ChangedFilesDrawnLine> {
    let theme = mutator_theme();
    let palette = &theme.palette().review;
    let spacing = &theme.spacing().review;
    let typography = &theme.typography().review;
    let heading_baseline = theme.metric(spacing.changed_files_heading_baseline);
    let subtitle_baseline = theme.metric(spacing.changed_files_subtitle_baseline);
    let heading_bottom = theme.metric(spacing.changed_files_heading_bottom);
    let status_width = theme.metric(spacing.changed_files_status_width);
    let counts_width = theme.metric(spacing.changed_files_counts_width);
    let card = layout.card;
    let left = card.x + CHANGED_FILES_PADDING;
    let text_room = card.width.saturating_sub(CHANGED_FILES_PADDING * 2).max(1);
    let path_size = theme.text(typography.changed_files_path);
    let writers_size = theme.text(typography.changed_files_writers);
    let mut drawn = Vec::new();
    // The heading, and after it the lines every listed file adds and removes
    // together, in the colours the rows' own counts are written in. The counts
    // keep their room, so a heading too long for a narrow card gives way.
    if let Some(columns) = changed_files_line_columns(panel, 0) {
        let (text, ranges) = joined_columns(&columns);
        let heading_size = theme.text(CHANGED_FILES_HEADING_SIZE);
        let gap = theme.metric(CHANGED_FILES_TOTALS_GAP);
        let totals_width = columns[1..]
            .iter()
            .map(|total| gap + text_width(font, total, path_size).ceil() as i32)
            .sum::<i32>();
        let mut x = left;
        let cells = ranges
            .into_iter()
            .zip(&columns)
            .enumerate()
            .map(|(place, (range, column))| {
                let (drawn, size, color) = match place {
                    0 => (
                        fit_text_prefix(
                            font,
                            column,
                            (text_room - totals_width).max(1),
                            heading_size,
                        ),
                        heading_size,
                        palette.changed_files_heading,
                    ),
                    1 => (column.clone(), path_size, palette.lines_added),
                    _ => (column.clone(), path_size, palette.lines_removed),
                };
                let cell = ChangedFilesCell {
                    range,
                    x,
                    size,
                    color: theme.color(color),
                    drawn,
                };
                x += text_width(font, &cell.drawn, size).ceil() as i32 + gap;
                cell
            })
            .collect();
        drawn.push(ChangedFilesDrawnLine {
            index: 0,
            band: Area {
                height: heading_bottom,
                ..card
            },
            baseline: card.y + heading_baseline,
            paint: (
                card.y + heading_baseline - theme.metric(24),
                theme.metric(30),
            ),
            cells,
            text,
        });
    }
    if let Some(text) = changed_files_line_text(panel, 1) {
        drawn.push(ChangedFilesDrawnLine {
            index: 1,
            band: Area {
                y: card.y + heading_bottom,
                height: (layout.list.y - card.y - heading_bottom).max(1),
                ..card
            },
            baseline: card.y + subtitle_baseline,
            paint: (
                card.y + subtitle_baseline - theme.metric(15),
                theme.metric(22),
            ),
            cells: vec![ChangedFilesCell {
                range: 0..text.len(),
                x: left,
                drawn: fit_text_prefix(font, &text, text_room, path_size),
                size: path_size,
                color: theme.color(palette.changed_files_subtitle),
            }],
            text,
        });
    }
    let overflows = panel.files.len() > layout.visible_rows();
    let right_inset = if overflows { scrollbar_width() + 8 } else { 8 };
    let path_room = layout
        .list
        .width
        .saturating_sub(status_width + right_inset + counts_width)
        .max(1);
    for (row, (position, file)) in panel
        .files
        .iter()
        .enumerate()
        .skip(panel.scroll)
        .take(layout.visible_rows())
        .enumerate()
    {
        let index = panel.first_line_of(position);
        let Some(columns) = changed_files_line_columns(panel, index) else {
            continue;
        };
        let (text, ranges) = joined_columns(&columns);
        let row_area = layout.row_area(row);
        let written = panel.writers_line(position);
        // On a card that says who wrote each file, the file's own line keeps
        // the height a row of any other card has, and the writers' line takes
        // the rest of the row.
        let area = match written {
            Some(_) => Area {
                height: theme
                    .metric(theme.spacing().overlays.changed_files_row_height)
                    .min(row_area.height),
                ..row_area
            },
            None => row_area,
        };
        let counts_right = area.x + area.width - right_inset;
        let right_aligned =
            |text: &str, size: f32, right: i32| right - text_width(font, text, size).ceil() as i32;
        let mut cells = Vec::new();
        let mut column = ranges.into_iter().zip(columns.iter());
        if let Some((range, status)) = column.next() {
            cells.push(ChangedFilesCell {
                range,
                x: area.x + 10,
                drawn: status.clone(),
                size: writers_size,
                color: file.status.color(),
            });
        }
        if let Some((range, path)) = column.next() {
            // A long path is worth more from its end than from its start: the
            // directory a file is in repeats down the list, and its own name
            // does not.
            cells.push(ChangedFilesCell {
                range,
                x: area.x + status_width,
                drawn: fit_text_suffix(font, path, path_room, path_size),
                size: path_size,
                color: theme.color(palette.changed_files_path),
            });
        }
        let counts_left = counts_right - counts_width / 2;
        for (place, (range, count)) in column.enumerate() {
            let (right, color) = match (file.lines.is_some(), place) {
                (true, 0) => (counts_left, theme.color(palette.lines_added)),
                (true, _) => (counts_right, theme.color(palette.lines_removed)),
                (false, _) => (counts_right, theme.color(palette.binary)),
            };
            cells.push(ChangedFilesCell {
                range,
                x: right_aligned(count, writers_size, right),
                drawn: count.clone(),
                size: writers_size,
                color,
            });
        }
        drawn.push(ChangedFilesDrawnLine {
            index,
            band: area,
            baseline: area.y + theme.metric(20),
            paint: (area.y, area.height),
            text,
            cells,
        });
        let Some(written) = written else {
            continue;
        };
        let band = Area {
            y: area.y + area.height,
            height: (row_area.height - area.height).max(1),
            ..row_area
        };
        let x = band.x + status_width;
        let room = (band.x + band.width - right_inset - x).max(1);
        let color = theme.color(if written.flagged {
            palette.changed_files_untrusted_writers
        } else {
            palette.changed_files_writers
        });
        // When too long, truncate lead from the end (capped at half the width) and chains from the
        // start so the final writer name stays visible.
        let gap = text_width(font, " ", writers_size).ceil() as i32;
        let whole = text_width(font, &written.lead, writers_size).ceil() as i32;
        let lead = if whole + gap + text_width(font, &written.chains, writers_size).ceil() as i32
            <= room
        {
            written.lead.clone()
        } else {
            fit_text_prefix(font, &written.lead, whole.min(room / 2), writers_size)
        };
        let chains_x = x + text_width(font, &lead, writers_size).ceil() as i32 + gap;
        let chains = fit_text_suffix(
            font,
            &written.chains,
            (x + room - chains_x).max(1),
            writers_size,
        );
        drawn.push(ChangedFilesDrawnLine {
            index: index + 1,
            band,
            baseline: band.y + seeddesk_ui::appearance::metric(14),
            paint: (band.y, band.height),
            cells: std::iter::once(ChangedFilesCell {
                range: 0..written.lead.len(),
                x,
                drawn: lead,
                size: writers_size,
                color,
            })
            .chain((!written.chains.is_empty()).then(|| ChangedFilesCell {
                range: written.lead.len() + 1..written.line.len(),
                x: chains_x,
                drawn: chains,
                size: writers_size,
                color,
            }))
            .collect(),
            text: written.line.clone(),
        });
    }
    drawn
}

/// Maps a byte offset in drawn text (which elides paths from start and prose from end with one …)
/// back to the full text for selection.
pub(crate) fn byte_in_full_text(full: &str, drawn: &str, byte: usize) -> usize {
    if full == drawn {
        return byte.min(full.len());
    }
    let ellipsis = '…'.len_utf8();
    if let Some(tail) = drawn.strip_prefix('…') {
        let start = full.len().saturating_sub(tail.len());
        return if byte <= ellipsis {
            start
        } else {
            start.saturating_add(byte - ellipsis).min(full.len())
        };
    }
    byte.min(drawn.len().saturating_sub(ellipsis))
        .min(full.len())
}

/// The same journey the other way: where a byte of the whole text stands
/// among the glyphs the card drew of it, held inside them at either end.
pub(crate) fn byte_in_drawn_text(full: &str, drawn: &str, byte: usize) -> usize {
    if full == drawn {
        return byte.min(drawn.len());
    }
    let ellipsis = '…'.len_utf8();
    if let Some(tail) = drawn.strip_prefix('…') {
        let start = full.len().saturating_sub(tail.len());
        return if byte <= start {
            0
        } else {
            byte.saturating_sub(start)
                .saturating_add(ellipsis)
                .min(drawn.len())
        };
    }
    byte.min(drawn.len().saturating_sub(ellipsis))
}

/// Maps window coordinates to a card-line character index so drags survive list scrolling; reaching
/// extends an active drag past drawn line ends.
pub(crate) fn changed_files_position_at(
    font: &Font,
    layout: ChangedFilesLayout,
    panel: &ChangedFilesPanel,
    position: (f64, f64),
    reaching: bool,
) -> Option<TextPosition> {
    let (x, y) = position;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let drawn = changed_files_drawn_lines(font, layout, panel);
    let line = changed_files_line_at(&drawn, y, reaching)?;
    Some(TextPosition {
        line: line.index,
        byte: changed_files_byte_at(font, line, x),
    })
}

/// Finds the drawn line at y; when reaching is true, clamps past either end and includes trailing
/// space down to the card bottom.
pub(crate) fn changed_files_line_at(
    drawn: &[ChangedFilesDrawnLine],
    y: f64,
    reaching: bool,
) -> Option<&ChangedFilesDrawnLine> {
    let first = drawn.first()?;
    let last = drawn.last()?;
    if y < f64::from(first.band.y) {
        return reaching.then_some(first);
    }
    match drawn.iter().find(|line| {
        y >= f64::from(line.band.y) && y < f64::from(line.band.y.saturating_add(line.band.height))
    }) {
        Some(line) => Some(line),
        None => reaching.then_some(last),
    }
}

/// Which byte of one drawn line the column `x` addresses. Left of its first
/// column it is the start of the line, right of its last the end of it, and in
/// the gap between two columns the end of the one on the left.
pub(crate) fn changed_files_byte_at(font: &Font, line: &ChangedFilesDrawnLine, x: f64) -> usize {
    let mut byte = 0;
    for cell in &line.cells {
        let width = text_width(font, &cell.drawn, cell.size);
        if x < f64::from(cell.x) {
            return byte;
        }
        if x < f64::from(cell.x) + f64::from(width) {
            let inside = byte_offset_at_x(
                &cell.drawn,
                (x - f64::from(cell.x)) as f32,
                character_advance(font, cell.size),
            );
            return cell
                .range
                .start
                .saturating_add(byte_in_full_text(
                    line.text.get(cell.range.clone()).unwrap_or_default(),
                    &cell.drawn,
                    inside,
                ))
                .min(line.text.len());
        }
        byte = cell.range.end;
    }
    line.text.len()
}

/// Paint the part of one drawn line a sweep covers, under the glyphs it
/// covers, column by column: the gap between two columns is nothing the card
/// drew, so nothing is painted there.
pub(crate) fn draw_changed_files_selection(
    canvas: &mut Canvas<'_>,
    font: &Font,
    line: &ChangedFilesDrawnLine,
    selection: LineSelection,
) {
    let Some(selected) = selection.line_range(line.index, &line.text) else {
        return;
    };
    for cell in &line.cells {
        let start = selected.start.max(cell.range.start);
        let end = selected.end.min(cell.range.end);
        if start >= end {
            continue;
        }
        let Some(column) = line.text.get(cell.range.clone()) else {
            continue;
        };
        let left = byte_in_drawn_text(column, &cell.drawn, start - cell.range.start);
        let right = byte_in_drawn_text(column, &cell.drawn, end - cell.range.start);
        if left >= right {
            continue;
        }
        let x = cell.x + text_width(font, &cell.drawn[..left], cell.size).round() as i32;
        let width = (text_width(font, &cell.drawn[..right], cell.size)
            - text_width(font, &cell.drawn[..left], cell.size))
        .round()
        .max(1.0) as i32;
        let (top, height) = line.paint;
        fill_selection(canvas, x, top, width, height);
    }
}

pub(crate) fn try_selected_changed_files_text(
    panel: &ChangedFilesPanel,
    limit: usize,
) -> Result<String> {
    let Some(selection) = panel.selection.filter(|selection| !selection.is_empty()) else {
        return Ok(String::new());
    };
    let mut lines = Vec::new();
    lines
        .try_reserve_exact(panel.text_lines())
        .context("reserve the card's own text")?;
    for index in 0..panel.text_lines() {
        lines.push(changed_files_line_text(panel, index).unwrap_or_default());
    }
    try_selected_lines_text(selection, lines.iter().map(String::as_str), limit)
}

pub(crate) fn render_changed_files(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: u32,
    height: u32,
    font: &Font,
    panel: &ChangedFilesPanel,
    hovered: Option<usize>,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let row_radius = theme.shape().review.changed_files_row;
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    veil_rect(
        canvas,
        sidebar,
        0,
        pixel_width.saturating_sub(sidebar),
        pixel_height,
        theme.veil(palette.card.veil),
    );
    let layout = changed_files_layout(sidebar, width, height).for_panel(panel);
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::card());
    for line in changed_files_drawn_lines(font, layout, panel) {
        // A row's own wash stands under everything else in it, so a swept row
        // still reads as the row the keyboard or the pointer is on. It is
        // drawn once, under the file's first line, the height of the row.
        if let Some((position, 0)) = panel.file_line(line.index) {
            if hovered == Some(position) || panel.highlighted == position {
                rounded_rect(
                    canvas,
                    line.band.x,
                    line.band.y,
                    line.band.width,
                    layout.row_height,
                    row_radius,
                    theme.color(if hovered == Some(position) {
                        palette.review.changed_files_row_hover
                    } else {
                        palette.review.changed_files_row_highlight
                    }),
                );
            }
        }
        if let Some(selection) = panel.selection {
            draw_changed_files_selection(canvas, font, &line, selection);
        }
        for cell in &line.cells {
            draw_text(
                canvas,
                font,
                cell.x,
                line.baseline,
                &cell.drawn,
                cell.size,
                cell.color,
            );
        }
    }
    if panel.files.len() > layout.visible_rows() {
        draw_scrollbar(canvas, layout.scrollbar(panel.files.len(), panel.scroll));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn frozen_diagnostics_hash_only_the_exact_bounded_snapshot() {
        let (tiny, truncated) = bounded_diagnostic_text(b"abcdef".to_vec(), 3).unwrap();
        assert_eq!(tiny, "def");
        assert!(truncated);

        let snapshot = freeze_diagnostic_snapshot(
            "test source".to_owned(),
            "last bytes".to_owned(),
            b"prefix\nhttps://private.example\npassword=yes\nuser@example.test\n/home/user\n"
                .to_vec(),
            1024,
        )
        .unwrap();
        assert_eq!(
            snapshot.digest,
            seeddesk_core::digest::hex(Sha256::digest(snapshot.content.as_bytes()))
        );
        assert_eq!(snapshot.bytes, snapshot.content.len());
        assert_eq!(snapshot.risks.url_lines, 1);
        assert_eq!(snapshot.risks.credential_word_lines, 1);
        assert_eq!(snapshot.risks.email_lines, 1);
        assert_eq!(snapshot.risks.home_path_lines, 1);

        let review = DiagnosticReviewRequest {
            label: "control-heavy snapshot".to_owned(),
            content: "\0".repeat(DIAGNOSTIC_RAW_MAX_BYTES),
        };
        let encoded = serde_json::to_vec(&review).unwrap();
        assert!(encoded.len() > MAX_CHAT_HOST_SNAPSHOT_BYTES);
        assert!(encoded.len() < MAX_CHAT_HOST_DIAGNOSTIC_REVIEW_BYTES);
    }

    #[test]
    fn a_shortened_spelling_carries_its_columns_both_ways() {
        let full = "crates/seeddesk-mutator/src/main.rs";
        let tail = "…src/main.rs";
        assert_eq!(
            byte_in_full_text(full, tail, 0),
            full.len() - "src/main.rs".len()
        );
        assert_eq!(byte_in_full_text(full, tail, tail.len()), full.len());
        assert_eq!(byte_in_drawn_text(full, tail, full.len()), tail.len());
        assert_eq!(
            byte_in_drawn_text(full, tail, 0),
            0,
            "what was dropped is the ellipsis"
        );
        let head = "crates/seeddesk…";
        assert_eq!(
            byte_in_full_text(full, head, head.len()),
            head.len() - '…'.len_utf8()
        );
        assert_eq!(
            byte_in_drawn_text(full, head, full.len()),
            head.len() - '…'.len_utf8()
        );
        assert_eq!(byte_in_full_text(full, full, 7), 7);
        assert_eq!(byte_in_drawn_text(full, full, 7), 7);
    }
}

use super::super::{style::*, support::*};
use super::shaping;
#[cfg(test)]
use seeddesk_ui::text_edit::byte_offset_at_x;

/// The draft byte a press addresses in a message field showing `rows` lines
/// of `lines` from `first`: `x` pixels into its text and `y` pixels below the
/// top of its first row.
///
/// The row decides which line, the column decides where in it. A press above
/// or below the rows on screen belongs to the first or last of them, so a drag
/// sweeping out of the field keeps selecting along the edge it left by.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(crate) fn message_field_byte(
    text: &str,
    lines: &[Range<usize>],
    line_rows: &[i32],
    first: usize,
    rows: i32,
    x: f32,
    y: i32,
    advance: impl Fn(char) -> f32,
) -> usize {
    let row = y.div_euclid(input_line_height()).clamp(0, rows.max(1) - 1);
    let line = lines
        .get(line_at_row(line_rows, first, row))
        .or_else(|| lines.last())
        .cloned()
        .unwrap_or(0..0);
    line.start + byte_offset_at_x(&text[line], x, advance)
}

/// Which line stands on the field's row `row`, counting from the line the
/// field starts at. A line taller than one row owns every row it covers, so a
/// press anywhere on a picture lands on the line the picture is written in.
pub(crate) fn line_at_row(line_rows: &[i32], first: usize, row: i32) -> usize {
    let mut standing = 0_i32;
    for (index, height) in line_rows.iter().enumerate().skip(first) {
        standing = standing.saturating_add((*height).max(1));
        if standing > row {
            return index;
        }
    }
    line_rows.len().saturating_sub(1)
}

#[cfg(test)]
pub(crate) fn rows_above(line_rows: &[i32], first: usize, line: usize) -> i32 {
    line_rows
        .iter()
        .take(line)
        .skip(first)
        .fold(0_i32, |rows, height| rows.saturating_add((*height).max(1)))
}

#[cfg(test)]
pub(crate) fn message_field_lines(
    font: &Font,
    text: &str,
    pictures: &[DraftPicture],
    sidebar: i32,
    width: i32,
) -> Vec<Range<usize>> {
    let objects: Vec<_> = pictures
        .iter()
        .map(|picture| {
            (
                picture.mark,
                (draft_picture_display_size(picture, PICTURE_ROWS).0 + PICTURE_GAP * 2) as f32,
            )
        })
        .collect();
    let mut rows = Vec::new();
    for range in seeddesk_ui::text_layout::paragraph_ranges(text) {
        let part = &text[range.clone()];
        if part.bytes().all(|byte| byte == b' ') && !part.is_empty() {
            rows.push(range);
            continue;
        }
        let paragraph = seeddesk_ui::text_layout::Paragraph::new(
            Arc::from(part),
            seeddesk_ui::text_layout::Direction::Auto,
        );
        rows.extend(
            paragraph
                .wrap_ranges(input_text_width(sidebar, width) as f32, |row| {
                    font.paragraph_line(
                        &paragraph,
                        row,
                        input_text_size(),
                        seeddesk_ui::appearance::face(
                            seeddesk_ui::appearance::theme::FaceRole::Interface,
                        ),
                        &objects,
                    )
                    .expect("reference row")
                    .width
                })
                .into_iter()
                .map(|row| range.start + row.start..range.start + row.end),
        );
    }
    rows
}

/// The immutable rows every composer consumer shares. Loading changes only
/// between frames, so painting and a press resolve the same source bytes.
#[derive(Debug, Default)]
pub(crate) struct DraftGeometry {
    pub(crate) picture_rows: i32,
    pub(crate) lines: Vec<Range<usize>>,
    pub(crate) rows: Vec<i32>,
    pub(crate) shaped: Vec<Option<Arc<seeddesk_ui::text_layout::LineLayout>>>,
    pub(crate) indices: Vec<Option<Arc<crate::ui::paint::glyph_bounds::GlyphBoundsIndex>>>,
    pub(crate) source: Option<Arc<str>>,
    pub(crate) object_positions: HashMap<usize, Arc<[(char, f32)]>>,
    source_origin: usize,
    analysis: Option<Arc<shaping::Analysis>>,
    paragraph_starts: Vec<usize>,
    /// Pending complex source has no provisional scalar paint or hit stops.
    pub(crate) shaping: bool,
    pub(crate) complex_pending: bool,
    pub(crate) previous: Option<Arc<shaping::Snapshot>>,
    settled: Option<Arc<shaping::Snapshot>>,
    pub(crate) views: Option<Arc<shaping::Views>>,
    row_ends: Vec<i64>,
    widest_rows: Vec<f32>,
    retained_rows: Vec<usize>,
    pub(crate) loading: bool,
    pub(crate) expanded: bool,
    pub(crate) failed: bool,
    pub(crate) title: String,
    title_scalars: usize,
    title_space: bool,
    title_space_at: Option<usize>,
    title_characters: Vec<(usize, char)>,
    title_source_end: usize,
    pub(crate) glyphs: Vec<DraftGlyphRun>,
    pub(crate) painted_glyphs: Vec<usize>,
    pub(crate) zero_ink: Vec<DraftZeroInk>,
}

/// Equal glyph advances are addressed arithmetically, including long spaces.
#[derive(Debug)]
pub(crate) struct DraftGlyphRun {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) character: char,
    pub(crate) advance: f32,
    pub(crate) column: f64,
}
impl DraftGlyphRun {
    pub(crate) fn count(&self) -> usize {
        (self.end - self.start) / self.character.len_utf8()
    }
    pub(crate) fn end_column(&self) -> f64 {
        self.column + self.count() as f64 * f64::from(self.advance)
    }
}

/// Consecutive zero-advance glyphs share one ink footprint. Visible clusters
/// admit bounded raster slices; offscreen clusters keep only their counts.
#[derive(Debug)]
pub(crate) struct DraftZeroInk {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) column: f64,
    pub(crate) left: f32,
    pub(crate) right: f32,
    pub(crate) coverage: std::cell::RefCell<DraftZeroCoverage>,
    exact: Option<Arc<crate::ui::paint::glyph_bounds::GlyphBoundsIndex>>,
}
#[derive(Debug, Default)]
pub(crate) struct DraftZeroCoverage {
    pub(crate) pixels: HashMap<(i32, i32), f32>,
    pending: HashMap<char, usize>,
    exact_work: Option<crate::ui::paint::glyph_bounds::Query>,
    exact_indices: std::collections::VecDeque<usize>,
    exact_ready: bool,
}

impl DraftZeroInk {
    pub(crate) fn prepare(
        &self,
        font: &Font,
        size: f32,
        scale: f32,
        permit: usize,
    ) -> Result<bool> {
        let mut coverage = self.coverage.borrow_mut();
        if let Some(index) = &self.exact {
            if !coverage.exact_ready {
                let query = coverage.exact_work.get_or_insert_with(|| {
                    index.query(
                        crate::ui::paint::glyph_bounds::Rect {
                            left: -32.0,
                            top: -input_line_height() as f32,
                            width: 64.0,
                            height: input_line_height() as f32 + 4.0,
                        },
                        2.0 / scale,
                    )
                });
                if query
                    .advance(permit)
                    .context("reserve visible shaped cluster query")?
                {
                    return Ok(true);
                }
                coverage.exact_indices = coverage
                    .exact_work
                    .take()
                    .expect("visible cluster query")
                    .finish()
                    .expect("query completed")
                    .into();
                coverage.exact_ready = true;
                coverage.pending.clear();
            }
            for _ in 0..permit {
                let Some(at) = coverage.exact_indices.pop_front() else {
                    break;
                };
                let glyph = &index.line().glyphs[at];
                let (m, bitmap) = font.rasterize_indexed(glyph.face, glyph.glyph, size * scale);
                coverage
                    .pixels
                    .try_reserve(bitmap.len())
                    .context("reserve visible shaped cluster coverage")?;
                let x = (glyph.x * scale).round() as i32 + m.xmin;
                let y = (glyph.y * scale).round() as i32 - m.height as i32 - m.ymin;
                for (at, alpha) in bitmap
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|(_, alpha)| *alpha > 0)
                {
                    let pixel = coverage
                        .pixels
                        .entry((x + (at % m.width) as i32, y + (at / m.width) as i32))
                        .or_default();
                    *pixel = 1.0 - (1.0 - *pixel) * (1.0 - f32::from(alpha) / 255.0);
                }
            }
            return Ok(!coverage.exact_indices.is_empty());
        }
        let mut ready = Vec::new();
        ready
            .try_reserve(coverage.pending.len().min(permit))
            .context("reserve visible cluster work")?;
        ready.extend(coverage.pending.keys().take(permit).copied());
        for character in ready {
            let count = coverage
                .pending
                .remove(&character)
                .expect("pending glyph exists");
            let (metrics, bitmap) = font.rasterize(character, size * scale);
            if let Err(error) = coverage.pixels.try_reserve(bitmap.len()) {
                coverage.pending.insert(character, count);
                return Err(error).context("reserve visible cluster coverage");
            }
            for (index, alpha) in bitmap
                .iter()
                .copied()
                .enumerate()
                .filter(|(_, alpha)| *alpha > 0)
            {
                let x = metrics.xmin + (index % metrics.width) as i32;
                let y = -(metrics.height as i32) - metrics.ymin + (index / metrics.width) as i32;
                let pixel = coverage.pixels.entry((x, y)).or_default();
                *pixel = 1.0 - (1.0 - *pixel) * (1.0 - f32::from(alpha) / 255.0).powf(count as f32);
            }
        }
        Ok(!coverage.pending.is_empty())
    }
}

impl DraftGeometry {
    pub(crate) fn row_start(&self, line: usize) -> i64 {
        line.checked_sub(1)
            .and_then(|index| self.row_ends.get(index))
            .copied()
            .unwrap_or_else(|| if line == 0 { 0 } else { self.total_rows() })
    }
    pub(crate) fn widest(&self) -> f32 {
        self.widest_rows.last().copied().unwrap_or(0.0)
    }
    pub(crate) fn total_rows(&self) -> i64 {
        self.row_ends.last().copied().unwrap_or(0)
    }
    pub(crate) fn line_at_row(&self, row: i64) -> usize {
        self.row_ends
            .partition_point(|end| *end <= row)
            .min(self.row_ends.len().saturating_sub(1))
    }
    pub(crate) fn rows_above(&self, first: usize, line: usize) -> i32 {
        i32::try_from(self.row_start(line).saturating_sub(self.row_start(first)))
            .unwrap_or(i32::MAX)
    }
    fn title_character(&mut self, byte: usize, character: char) {
        let maximum = crate::CHAT_TITLE_MAX_CHARACTERS;
        if self.title.ends_with('…') {
            return;
        }
        if character.is_whitespace() {
            if !self.title.is_empty() && !self.title_space {
                self.title_space_at = Some(byte);
            }
            self.title_space = !self.title.is_empty();
            return;
        }
        if self.title_space {
            if self.title_scalars == maximum {
                self.title.push('…');
                self.title_characters.push((byte, '…'));
                return;
            }
            self.title.push(' ');
            self.title_characters
                .push((self.title_space_at.unwrap_or(byte), ' '));
            self.title_scalars += 1;
            self.title_space = false;
            self.title_space_at = None;
        }
        if self.title_scalars == maximum {
            self.title.push('…');
            self.title_characters.push((byte, '…'));
            return;
        }
        self.title.push(character);
        self.title_characters.push((byte, character));
        self.title_scalars += 1;
        self.title_source_end = byte + character.len_utf8();
    }
    pub(crate) fn caret_line(&self, caret: seeddesk_ui::text_layout::Caret) -> usize {
        crate::wrapped_caret_line(&self.lines, caret, None)
    }
    pub(crate) fn column(&self, byte: usize) -> f64 {
        let index = self.glyphs.partition_point(|run| run.end <= byte);
        self.glyphs.get(index).map_or_else(
            || self.glyphs.last().map_or(0.0, DraftGlyphRun::end_column),
            |run| {
                run.column
                    + ((byte.saturating_sub(run.start).min(run.end - run.start))
                        / run.character.len_utf8()) as f64
                        * f64::from(run.advance)
            },
        )
    }
    pub(crate) fn shaped_line(
        &self,
        line: &Range<usize>,
    ) -> Option<&Arc<seeddesk_ui::text_layout::LineLayout>> {
        let index = self.lines.partition_point(|r| r.start < line.start);
        self.shaped.get(index).and_then(Option::as_ref)
    }
    pub(crate) fn width(&self, line: &Range<usize>, end: usize) -> f32 {
        self.caret_x(
            line,
            seeddesk_ui::text_layout::Caret {
                byte: end,
                ..Default::default()
            },
        )
    }
    pub(crate) fn caret_x(
        &self,
        line: &Range<usize>,
        caret: seeddesk_ui::text_layout::Caret,
    ) -> f32 {
        if let Some(layout) = self.shaped_line(line) {
            return layout
                .caret_x(seeddesk_ui::text_layout::Caret {
                    byte: caret.byte.clamp(line.start, line.end) - line.start,
                    affinity: caret.affinity,
                })
                .unwrap_or(0.0);
        }
        if self.complex_pending {
            return 0.0;
        }
        (self.column(caret.byte.clamp(line.start, line.end)) - self.column(line.start)) as f32
    }
    /// Rect for a selected newline mark at the end of row index; soft-wrapped rows have no break
    /// mark.
    pub(crate) fn selected_line_break(
        &self,
        index: usize,
        selection: &Range<usize>,
    ) -> Option<f32> {
        let line = self.lines.get(index)?;
        let next = self.lines.get(index + 1)?;
        (line.end < next.start && selection.start <= line.end && next.start <= selection.end).then(
            || {
                self.shaped_line(line)
                    .map_or_else(|| self.width(line, line.end), |layout| layout.width)
            },
        )
    }
    pub(crate) fn byte_at_x(&self, line: &Range<usize>, x: f32) -> usize {
        self.caret_at_x(line, x).byte
    }
    pub(crate) fn caret_at_x(
        &self,
        line: &Range<usize>,
        x: f32,
    ) -> seeddesk_ui::text_layout::Caret {
        if let Some(layout) = self.shaped_line(line) {
            let mut caret = layout.hit_test(x);
            caret.byte += line.start;
            return caret;
        }
        seeddesk_ui::text_layout::Caret {
            byte: self.scalar_byte_at_x(line, x),
            ..Default::default()
        }
    }
    fn scalar_byte_at_x(&self, line: &Range<usize>, x: f32) -> usize {
        // Byte 0 is always a valid boundary before complex-shaping analysis arrives.
        if self.complex_pending {
            return 0;
        }
        if x >= self.width(line, line.end) {
            return line.end;
        }
        let target = self.column(line.start) + f64::from(x.max(0.0));
        let index = self
            .glyphs
            .partition_point(|run| run.end_column() - f64::from(run.advance) * 0.5 <= target);
        self.glyphs.get(index).map_or(line.end, |run| {
            let count = if run.advance > 0.0 {
                ((target - run.column) / f64::from(run.advance) + 0.5)
                    .floor()
                    .max(0.0) as usize
            } else {
                run.count()
            };
            (run.start + count.min(run.count()) * run.character.len_utf8())
                .clamp(line.start, line.end)
        })
    }
    pub(crate) fn caret_at(
        &self,
        first: usize,
        rows: i32,
        x: f32,
        y: i32,
    ) -> seeddesk_ui::text_layout::Caret {
        let row = y.div_euclid(input_line_height()).clamp(0, rows.max(1) - 1);
        self.lines
            .get(line_at_row(&self.rows, first, row))
            .or_else(|| self.lines.last())
            .map_or_else(Default::default, |line| self.caret_at_x(line, x))
    }
}

/// How wide a selected line break is marked in text of `size`: about a space,
/// so a selection of nothing but breaks, on rows holding no character to
/// highlight, can still be seen before something is typed over it.
pub(crate) fn line_break_mark_width(size: f32) -> i32 {
    (size * 0.35).ceil().max(1.0) as i32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DraftGeometryKey {
    revision: u64,
    text: usize,
    bytes: usize,
    width: i32,
    font: usize,
    size: u32,
    appearance: seeddesk_ui::appearance::theme::FaceKey,
    pictures: u64,
    picture_rows: i32,
    scale: u32,
}

/// A work slice, never a content limit. A large draft takes further passes;
/// no read or input event performs a complete font-layout walk.
const DRAFT_LAYOUT_SCALARS_PER_PASS: usize = 4096;

/// The same incremental geometry for editable fields outside a conversation.
#[derive(Debug, Default)]
pub(crate) struct CachedTextLayout {
    pub(crate) cache: RefCell<DraftGeometryCache>,
    revision: Cell<u64>,
    pub(crate) scale: Cell<f32>,
    pub(crate) pending: Cell<bool>,
    pub(crate) failed: Cell<bool>,
}
impl CachedTextLayout {
    pub(crate) fn content_revision(&self) -> u64 {
        self.revision.get()
    }
    pub(crate) fn layout(
        &self,
        font: &Font,
        text: &str,
        width: i32,
        size: f32,
    ) -> std::cell::Ref<'_, DraftGeometry> {
        if self.cache.borrow_mut().prepare_text(
            font,
            text,
            &[],
            self.revision.get(),
            width,
            size,
            self.scale.get().max(1.0),
        ) {
            self.pending.set(false);
            self.failed.set(false);
        }
        std::cell::Ref::map(self.cache.borrow(), |cache| &cache.geometry)
    }
    pub(crate) fn invalidate_from(&self, byte: usize) {
        self.revision.set(self.revision.get().wrapping_add(1));
        self.cache.borrow_mut().invalidate_from(byte);
        self.pending.set(false);
        self.failed.set(false);
    }
    pub(crate) fn advance(&self, font: &Font, text: &str) -> bool {
        self.cache.borrow_mut().advance(font, text, &[]) | self.pending.replace(false)
    }
}

#[derive(Debug, Default)]
pub(crate) struct DraftGeometryCache {
    key: Option<DraftGeometryKey>,
    pub(crate) geometry: DraftGeometry,
    scanned: usize,
    start: usize,
    width: f32,
    after_space: Option<usize>,
    advances: HashMap<char, f32>,
    width_after_space: f32,
    picture_positions: Vec<(usize, i32)>,
    invalidated_from: Option<usize>,
    worker: Option<shaping::Worker>,
    snapshot: String,
    snapshot_origin: usize,
    snapshot_end: usize,
    submitted: bool,
    requires_shape: bool,
    scan_finished: bool,
    installing: Option<Installing>,
    published: usize,
}

#[derive(Debug)]
struct Installing {
    rows: shaping::Rows,
    next: usize,
    owned_payload: usize,
}

impl DraftGeometryCache {
    pub(crate) fn work_owner(&mut self) -> Result<Arc<shaping::Views>> {
        if self.worker.is_none() {
            self.worker = Some(shaping::Worker::new().context("start paragraph layout owner")?);
        }
        let views = self.worker.as_ref().expect("layout owner").views.clone();
        self.geometry.views = Some(views.clone());
        Ok(views)
    }
    pub(crate) fn release(&mut self) {
        if let Some(worker) = &self.worker {
            worker.cancel();
        }
        *self = Self::default();
    }

    #[allow(clippy::too_many_arguments)]
    fn text_key(
        font: &Font,
        text: &str,
        pictures: &[DraftPicture],
        revision: u64,
        width: i32,
        size: f32,
        scale: f32,
        picture_rows: i32,
    ) -> DraftGeometryKey {
        let picture_rows = if pictures.iter().any(|picture| {
            picture.widget.is_none() && picture.chat.is_none() && picture.wishlist.is_none()
        }) {
            picture_rows.clamp(1, PICTURE_ROWS)
        } else {
            PICTURE_ROWS
        };
        let pictures = pictures.iter().fold(0_u64, |key, picture| {
            key.wrapping_mul(31)
                .wrapping_add(u64::from(picture.mark))
                .wrapping_mul(31)
                .wrapping_add(picture.width as u64)
                .wrapping_mul(31)
                .wrapping_add(picture.height as u64)
        });
        DraftGeometryKey {
            revision,
            text: text.as_ptr() as usize,
            bytes: text.len(),
            width,
            font: std::ptr::from_ref(font) as usize,
            size: size.to_bits(),
            appearance: seeddesk_ui::appearance::face_key(
                seeddesk_ui::appearance::theme::FaceRole::Interface,
            ),
            pictures,
            picture_rows,
            scale: scale.to_bits(),
        }
    }
    fn key(
        font: &Font,
        chat: &Chat,
        sidebar: i32,
        width: i32,
        picture_rows: i32,
    ) -> DraftGeometryKey {
        Self::text_key(
            font,
            chat.input.text(),
            &chat.pictures,
            chat.draft_revision.get(),
            input_text_width(sidebar, width),
            input_text_size(),
            chat.draft_scale.get(),
            picture_rows,
        )
    }

    pub(crate) fn matches(
        &self,
        font: &Font,
        chat: &Chat,
        sidebar: i32,
        width: i32,
        picture_rows: i32,
    ) -> bool {
        self.key == Some(Self::key(font, chat, sidebar, width, picture_rows))
    }

    pub(crate) fn prepare(
        &mut self,
        font: &Font,
        chat: &Chat,
        sidebar: i32,
        width: i32,
        picture_rows: i32,
    ) {
        self.prepare_text_budget(
            font,
            chat.input.text(),
            &chat.pictures,
            chat.draft_revision.get(),
            input_text_width(sidebar, width),
            input_text_size(),
            chat.draft_scale.get(),
            picture_rows,
        );
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_text(
        &mut self,
        font: &Font,
        text: &str,
        pictures: &[DraftPicture],
        revision: u64,
        width: i32,
        size: f32,
        scale: f32,
    ) -> bool {
        self.prepare_text_budget(
            font,
            text,
            pictures,
            revision,
            width,
            size,
            scale,
            PICTURE_ROWS,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_text_budget(
        &mut self,
        font: &Font,
        text: &str,
        pictures: &[DraftPicture],
        revision: u64,
        width: i32,
        size: f32,
        scale: f32,
        picture_rows: i32,
    ) -> bool {
        let key = Self::text_key(
            font,
            text,
            pictures,
            revision,
            width,
            size,
            scale,
            picture_rows,
        );
        if self.key == Some(key) {
            return false;
        }
        let previous = self
            .geometry
            .settled
            .clone()
            .or_else(|| self.geometry.previous.clone());
        if let Some(worker) = &self.worker {
            worker.cancel();
        }
        self.snapshot.clear();
        self.submitted = false;
        // Verify configured font spaces have uniform advance and no ink before using arithmetic
        // path.
        let sample = font.layout_line(
            "                                                                ",
            size,
        );
        let advance = font.metrics(' ', size).advance_width;
        let requires_shape = sample.glyphs.len() != 64
            || (sample.width - advance * 64.0).abs() >= 0.01
            || sample.glyphs.iter().enumerate().any(|(index, glyph)| {
                let ink = font.indexed_metrics(glyph.face, glyph.glyph, size);
                ink.width != 0
                    || ink.height != 0
                    || glyph.y != 0.0
                    || (glyph.x - index as f32 * advance).abs() >= 0.01
            });
        self.scan_finished = false;
        self.published = 0;
        self.installing = None;
        let resume = self
            .key
            .filter(|old| {
                old.width == key.width
                    && old.font == key.font
                    && old.size == key.size
                    && old.appearance == key.appearance
                    && old.pictures == key.pictures
                    && old.scale == key.scale
                    && old.picture_rows == key.picture_rows
            })
            .and(self.invalidated_from.take())
            .map(|byte| {
                let paragraph = self
                    .geometry
                    .paragraph_starts
                    .partition_point(|start| *start <= byte);
                let start = paragraph
                    .checked_sub(1)
                    .and_then(|i| self.geometry.paragraph_starts.get(i))
                    .copied()
                    .unwrap_or(byte);
                self.geometry.caret_line(seeddesk_ui::text_layout::Caret {
                    byte: start,
                    affinity: seeddesk_ui::text_layout::Affinity::Leading,
                })
            })
            .filter(|row| {
                self.geometry
                    .lines
                    .get(*row)
                    .is_some_and(|line| line.start <= text.len())
            });
        if let Some(row) = resume {
            let start = self.geometry.lines[row].start;
            // At most the displayed title's characters are revisited. A
            // prefix containing millions of spaces never gets scanned again.
            if start <= self.geometry.title_source_end {
                self.geometry
                    .title_characters
                    .retain(|(byte, _)| *byte < start);
                self.geometry.title.clear();
                for (_, character) in &self.geometry.title_characters {
                    self.geometry.title.push(*character);
                }
                self.geometry.title_scalars = self.geometry.title_characters.len();
                self.geometry.title_source_end = self
                    .geometry
                    .title_characters
                    .last()
                    .map_or(0, |(byte, character)| byte + character.len_utf8());
            }
            self.geometry.title_space = self
                .geometry
                .title_space_at
                .is_some_and(|byte| byte < start);
            if !self.geometry.title_space {
                self.geometry.title_space_at = None;
            }
            self.geometry.lines.truncate(row);
            self.geometry.rows.truncate(row);
            self.geometry.shaped.truncate(row);
            self.geometry.indices.truncate(row);
            self.geometry
                .object_positions
                .retain(|byte, _| *byte < start);
            self.geometry.row_ends.truncate(row);
            self.geometry.widest_rows.truncate(row);
            self.geometry.retained_rows.truncate(row);
            let prefix = self
                .geometry
                .glyphs
                .partition_point(|run| run.start < start);
            self.geometry.glyphs.truncate(prefix);
            let prefix = self
                .geometry
                .painted_glyphs
                .partition_point(|index| *index < self.geometry.glyphs.len());
            self.geometry.painted_glyphs.truncate(prefix);
            if let Some(run) = self.geometry.glyphs.last_mut() {
                run.end = run.end.min(start);
            }
            let prefix = self
                .geometry
                .zero_ink
                .partition_point(|ink| ink.end <= start);
            self.geometry.zero_ink.truncate(prefix);
            self.scanned = start;
            self.start = start;
            self.width = 0.0;
            self.after_space = None;
            self.width_after_space = 0.0;
            self.picture_positions.clear();
            self.geometry.failed = false;
        } else {
            let worker = self.worker.take();
            self.release();
            self.worker = worker;
        }
        self.key = Some(key);
        self.requires_shape = requires_shape;
        self.geometry.previous = previous;
        self.geometry.views = self.worker.as_ref().map(|worker| worker.views.clone());
        self.snapshot_origin = self.start;
        self.snapshot_end = self.start;
        self.geometry.shaping = false;
        self.geometry.complex_pending = false;
        self.geometry.picture_rows = key.picture_rows;
        self.geometry.loading = true;
        self.advance(font, text, pictures);
        self.geometry.expanded |= self.geometry.loading;
        true
    }

    pub(crate) fn draft_title(&self, chat: &Chat) -> Option<&str> {
        self.key
            .filter(|key| {
                key.revision == chat.draft_revision.get()
                    && key.text == chat.input.text().as_ptr() as usize
                    && key.bytes == chat.input.text().len()
            })
            .map(|_| self.geometry.title.as_str())
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        use std::mem::size_of;
        self.geometry.lines.capacity() * size_of::<Range<usize>>()
            + self.geometry.rows.capacity() * size_of::<i32>()
            + self.geometry.object_positions.capacity() * size_of::<(usize, Arc<[(char, f32)]>)>()
            + self.geometry.shaped.capacity()
                * size_of::<Option<Arc<seeddesk_ui::text_layout::LineLayout>>>()
            + self.geometry.retained_rows.last().copied().unwrap_or(0)
            + self.geometry.retained_rows.capacity() * size_of::<usize>()
            + self.geometry.indices.capacity()
                * size_of::<Option<Arc<crate::ui::paint::glyph_bounds::GlyphBoundsIndex>>>()
            + self
                .geometry
                .analysis
                .as_ref()
                .map_or(0, |analysis| analysis.retained_bytes())
            + self.geometry.paragraph_starts.capacity() * size_of::<usize>()
            + self
                .geometry
                .settled
                .as_ref()
                .map_or(0, |snapshot| snapshot.retained_bytes(self.geometry.loading))
            + self
                .geometry
                .previous
                .as_ref()
                .filter(|previous| {
                    self.geometry
                        .settled
                        .as_ref()
                        .is_none_or(|settled| !Arc::ptr_eq(previous, settled))
                })
                .map_or(0, |snapshot| snapshot.retained_bytes(true))
            + self.worker.as_ref().map_or(0, |worker| {
                worker.views.retained_bytes() + worker.pending_bytes()
            })
            + self.installing.as_ref().map_or(0, |install| {
                install
                    .rows
                    .retained_bytes()
                    .saturating_sub(install.owned_payload)
            })
            + self.snapshot.capacity()
            + self.geometry.row_ends.capacity() * size_of::<i64>()
            + self.geometry.widest_rows.capacity() * size_of::<f32>()
            + self.geometry.glyphs.capacity() * size_of::<DraftGlyphRun>()
            + self.geometry.painted_glyphs.capacity() * size_of::<usize>()
            + self.geometry.zero_ink.capacity() * size_of::<DraftZeroInk>()
            + self
                .geometry
                .zero_ink
                .iter()
                .map(|ink| {
                    ink.coverage.borrow().pixels.capacity() * size_of::<((i32, i32), f32)>()
                        + ink.coverage.borrow().pending.capacity() * size_of::<(char, usize)>()
                })
                .sum::<usize>()
            + self.advances.capacity() * size_of::<(char, f32)>()
            + self.picture_positions.capacity() * size_of::<(usize, i32)>()
            + self.geometry.title.capacity()
            + self.geometry.title_characters.capacity() * size_of::<(usize, char)>()
    }

    pub(crate) fn invalidate_from(&mut self, byte: usize) {
        self.invalidated_from = Some(self.invalidated_from.map_or(byte, |held| held.min(byte)));
    }

    pub(crate) fn replace_invalidation(&mut self, byte: usize) {
        self.invalidated_from = Some(byte);
    }

    #[cfg(test)]
    pub(crate) fn work_position(&self) -> (usize, usize, usize) {
        (
            self.scanned,
            self.snapshot_end.saturating_sub(self.snapshot_origin),
            self.published,
        )
    }
    #[cfg(test)]
    pub(crate) fn worker_pending(&self) -> bool {
        self.submitted || self.installing.is_some()
    }

    #[cfg(test)]
    pub(crate) fn advance_permitted(
        &mut self,
        font: &Font,
        text: &str,
        pictures: &[DraftPicture],
        permit: usize,
    ) -> Result<()> {
        self.advance_slice(font, text, pictures, permit)
    }

    fn record_glyph(
        &mut self,
        font: &Font,
        byte: usize,
        character: char,
        advance: f32,
    ) -> Result<()> {
        self.geometry
            .title
            .try_reserve(character.len_utf8() + 4)
            .context("reserve draft title")?;
        if !self.geometry.title.ends_with('…') {
            self.geometry
                .title_characters
                .try_reserve(2)
                .context("reserve draft title positions")?;
        }
        self.geometry.title_character(byte, character);
        let column = self
            .geometry
            .glyphs
            .last()
            .map_or(0.0, DraftGlyphRun::end_column);
        if let Some(run) =
            self.geometry.glyphs.last_mut().filter(|run| {
                run.end == byte && run.character == character && run.advance == advance
            })
        {
            run.end = byte + character.len_utf8();
        } else {
            self.geometry
                .glyphs
                .try_reserve(1)
                .context("reserve draft positions")?;
            if advance > 0.0 {
                self.geometry
                    .painted_glyphs
                    .try_reserve(1)
                    .context("reserve visible draft runs")?;
                self.geometry
                    .painted_glyphs
                    .push(self.geometry.glyphs.len());
            }
            self.geometry.glyphs.push(DraftGlyphRun {
                start: byte,
                end: byte + character.len_utf8(),
                character,
                advance,
                column,
            });
        }
        if advance == 0.0 && character != '\n' {
            let new = !self
                .geometry
                .zero_ink
                .last()
                .is_some_and(|ink| ink.end == byte && ink.column == column);
            if new {
                self.geometry
                    .zero_ink
                    .try_reserve(1)
                    .context("reserve draft ink")?;
                self.geometry.zero_ink.push(DraftZeroInk {
                    start: byte,
                    end: byte,
                    column,
                    left: 0.0,
                    right: 0.0,
                    coverage: std::cell::RefCell::new(DraftZeroCoverage::default()),
                    exact: None,
                });
            }
            let ink = self
                .geometry
                .zero_ink
                .last_mut()
                .expect("zero-width ink exists");
            let coverage = ink.coverage.get_mut();
            coverage
                .pending
                .try_reserve(1)
                .context("reserve draft cluster glyphs")?;
            if !coverage.pending.contains_key(&character) {
                let metrics = font.metrics(
                    character,
                    f32::from_bits(self.key.expect("draft has a layout key").size),
                );
                ink.left = ink.left.min(metrics.xmin as f32);
                ink.right = ink.right.max(metrics.xmin as f32 + metrics.width as f32);
            }
            *coverage.pending.entry(character).or_default() += 1;
            ink.end = byte + character.len_utf8();
        }
        Ok(())
    }

    fn character_width(
        &mut self,
        font: &Font,
        pictures: &[DraftPicture],
        character: char,
    ) -> Result<f32> {
        if let Some(picture) = picture_at(pictures, character) {
            return Ok(
                (draft_picture_display_size(picture, self.geometry.picture_rows).0
                    + PICTURE_GAP * 2) as f32,
            );
        }
        if let Some(width) = self.advances.get(&character) {
            return Ok(*width);
        }
        self.advances
            .try_reserve(1)
            .context("reserve draft glyph widths")?;
        let width = font
            .metrics(
                character,
                f32::from_bits(self.key.expect("draft has a layout key").size),
            )
            .advance_width;
        self.advances.insert(character, width);
        Ok(width)
    }

    fn push_line(
        &mut self,
        _font: &Font,
        _text: &str,
        _pictures: &[DraftPicture],
        end: usize,
    ) -> Result<()> {
        self.geometry
            .lines
            .try_reserve(1)
            .context("reserve draft rows")?;
        self.geometry
            .rows
            .try_reserve(1)
            .context("reserve draft row heights")?;
        self.geometry
            .row_ends
            .try_reserve(1)
            .context("reserve draft row positions")?;
        self.geometry
            .widest_rows
            .try_reserve(1)
            .context("reserve draft widths")?;
        let widest = self
            .geometry
            .widest()
            .max((self.geometry.column(end) - self.geometry.column(self.start)) as f32);
        let height = self
            .picture_positions
            .iter()
            .filter(|(byte, _)| self.start <= *byte && *byte < end)
            .map(|(_, height)| *height)
            .max()
            .unwrap_or(1);
        // Only the settled paragraph owner publishes shaped rows. The ASCII
        // whitespace path needs no glyph vectors; it keeps arithmetic runs.
        let shaped = None;
        self.geometry
            .shaped
            .try_reserve(1)
            .context("reserve shaped draft rows")?;
        self.geometry.shaped.push(shaped);
        self.geometry.indices.push(None);
        self.geometry.lines.push(self.start..end);
        self.geometry.rows.push(height);
        self.geometry.widest_rows.push(widest);
        self.geometry
            .retained_rows
            .try_reserve(1)
            .context("reserve retained row accounting")?;
        self.geometry
            .retained_rows
            .push(self.geometry.retained_rows.last().copied().unwrap_or(0));
        self.geometry
            .row_ends
            .push(self.geometry.total_rows().saturating_add(i64::from(height)));
        Ok(())
    }

    pub(crate) fn advance(&mut self, font: &Font, text: &str, pictures: &[DraftPicture]) -> bool {
        if !self.geometry.loading {
            return false;
        }
        if self
            .advance_slice(font, text, pictures, DRAFT_LAYOUT_SCALARS_PER_PASS)
            .is_err()
        {
            self.geometry.loading = false;
            self.geometry.failed = true;
        }
        true
    }

    fn advance_slice(
        &mut self,
        font: &Font,
        text: &str,
        pictures: &[DraftPicture],
        permit: usize,
    ) -> Result<()> {
        if self.scan_finished {
            return self.advance_shaping(font, text, pictures, permit);
        }
        // The last row is a provisional prefix. Completed rows never move.
        if self
            .geometry
            .lines
            .last()
            .is_some_and(|line| line.start == self.start)
        {
            self.geometry.lines.pop();
            self.geometry.rows.pop();
            self.geometry.shaped.pop();
            self.geometry.indices.pop();
            self.geometry.row_ends.pop();
            self.geometry.widest_rows.pop();
            self.geometry.retained_rows.pop();
        }
        let width = self.key.map_or(1, |key| key.width);
        // Width 0 selects unwrapped mode for the source reader.
        let maximum = if width == 0 {
            f32::INFINITY
        } else {
            width as f32
        };
        for (relative, character) in text[self.scanned..].char_indices().take(permit) {
            let index = self.scanned + relative;
            if character == '\n' {
                self.record_glyph(font, index, character, 0.0)?;
                self.push_line(font, text, pictures, index)?;
                self.start = index + 1;
                self.width = 0.0;
                self.width_after_space = 0.0;
                self.after_space = None;
                self.picture_positions.clear();
            } else {
                let advance = self.character_width(font, pictures, character)?;
                if !character.is_whitespace() {
                    self.requires_shape = true;
                }
                if character != ' ' {
                    self.requires_shape = true;
                }
                if !character.is_ascii() {
                    self.requires_shape = true;
                    self.geometry.complex_pending = true;
                }
                if !character.is_whitespace()
                    && self.width + advance > maximum
                    && index > self.start
                {
                    let split = self
                        .after_space
                        .filter(|split| *split > self.start)
                        .unwrap_or(index);
                    self.push_line(font, text, pictures, split)?;
                    self.start = split;
                    // Width beyond the last space was measured as it arrived.
                    // Subtracting the prefix avoids rescanning an arbitrarily
                    // long run of zero-width scalars inside this work slice.
                    self.width = if split == index {
                        0.0
                    } else {
                        self.width_after_space
                    };
                    self.after_space = None;
                    self.picture_positions.retain(|(byte, _)| *byte >= split);
                }
                self.record_glyph(font, index, character, advance)?;
                self.width += advance;
                if character.is_whitespace() {
                    self.after_space = Some(index + character.len_utf8());
                    self.width_after_space = 0.0;
                } else {
                    self.width_after_space += advance;
                }
                if let Some(picture) = picture_at(pictures, character) {
                    self.picture_positions
                        .try_reserve(1)
                        .context("reserve draft picture positions")?;
                    self.picture_positions.push((
                        index,
                        picture_line_rows_for_budget(picture, self.geometry.picture_rows),
                    ));
                }
            }
        }
        let processed = text[self.scanned..]
            .chars()
            .take(permit)
            .map(char::len_utf8)
            .sum::<usize>();
        self.scanned += processed;
        self.push_line(font, text, pictures, self.scanned)?;
        self.scan_finished = self.scanned == text.len();
        self.geometry.loading = !self.scan_finished || self.requires_shape;
        self.geometry.shaping = self.requires_shape;
        if self.scan_finished && self.requires_shape {
            self.advance_shaping(font, text, pictures, permit)?;
        }
        Ok(())
    }
    fn advance_shaping(
        &mut self,
        font: &Font,
        text: &str,
        pictures: &[DraftPicture],
        permit: usize,
    ) -> Result<()> {
        if self.installing.is_some() {
            return self.advance_install(permit);
        }
        if self.submitted {
            if let Some(result) = self.worker.as_ref().and_then(shaping::Worker::poll) {
                self.install_shaped_rows(result.map_err(anyhow::Error::msg)?, pictures)?;
            } else {
                std::thread::yield_now();
            }
            return Ok(());
        }
        let mut end = self.snapshot_end.saturating_add(permit).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == self.snapshot_end && permit > 0 && end < text.len() {
            end += text[end..]
                .chars()
                .next()
                .expect("remaining scalar")
                .len_utf8();
        }
        self.snapshot
            .try_reserve(end - self.snapshot_end)
            .context("reserve paragraph snapshot slice")?;
        self.snapshot.push_str(&text[self.snapshot_end..end]);
        self.snapshot_end = end;
        if end != text.len() {
            return Ok(());
        }
        // Drop provisional arithmetic runs before complex shaping to avoid doubling peak memory.
        if self.geometry.glyphs.len() > DRAFT_LAYOUT_SCALARS_PER_PASS {
            self.geometry.glyphs = Vec::new();
            self.geometry.painted_glyphs = Vec::new();
            self.geometry.complex_pending = true;
        }
        let key = self.key.expect("draft layout key");
        let objects = pictures
            .iter()
            .map(|picture| {
                (
                    picture.mark,
                    (draft_picture_display_size(picture, self.geometry.picture_rows).0
                        + PICTURE_GAP * 2) as f32,
                )
            })
            .collect();
        let request = shaping::Request {
            source: std::mem::take(&mut self.snapshot),
            origin: self.snapshot_origin,
            size: f32::from_bits(key.size),
            width: if key.width == 0 {
                f32::MAX
            } else {
                key.width.max(1) as f32
            },
            face: key.appearance.face,
            objects,
            heights: pictures
                .iter()
                .map(|picture| {
                    (
                        picture.mark,
                        picture_line_rows_for_budget(picture, self.geometry.picture_rows),
                    )
                })
                .collect(),
            font: font.layout_worker_font(),
        };
        if request.source.len() <= DRAFT_LAYOUT_SCALARS_PER_PASS {
            self.install_shaped_rows(
                shaping::shape(request, || false).map_err(anyhow::Error::msg)?,
                pictures,
            )?;
        } else {
            if self.worker.is_none() {
                self.worker = Some(shaping::Worker::new().context("start paragraph layout owner")?);
            }
            match self.worker.as_ref().expect("layout owner").submit(request) {
                Ok(()) => self.submitted = true,
                Err(request) => {
                    self.snapshot = request.source;
                }
            }
        }
        Ok(())
    }
    fn install_shaped_rows(
        &mut self,
        rows: shaping::Rows,
        _pictures: &[DraftPicture],
    ) -> Result<()> {
        let prefix = self
            .geometry
            .lines
            .partition_point(|range| range.end < rows.origin);
        self.geometry.lines.truncate(prefix);
        self.geometry.rows.truncate(prefix);
        self.geometry.shaped.truncate(prefix);
        self.geometry.indices.truncate(prefix);
        self.geometry.row_ends.truncate(prefix);
        self.geometry.widest_rows.truncate(prefix);
        self.geometry.retained_rows.truncate(prefix);
        self.geometry
            .lines
            .try_reserve(rows.lines.len())
            .context("reserve finalized draft rows")?;
        self.geometry
            .rows
            .try_reserve(rows.lines.len())
            .context("reserve finalized row heights")?;
        self.geometry
            .shaped
            .try_reserve(rows.lines.len())
            .context("reserve finalized shaped rows")?;
        self.geometry
            .indices
            .try_reserve(rows.lines.len())
            .context("reserve finalized glyph indices")?;
        self.geometry
            .row_ends
            .try_reserve(rows.lines.len())
            .context("reserve finalized row positions")?;
        self.geometry
            .widest_rows
            .try_reserve(rows.lines.len())
            .context("reserve finalized row widths")?;
        self.geometry
            .retained_rows
            .try_reserve(rows.lines.len())
            .context("reserve finalized row accounting")?;
        self.installing = Some(Installing {
            rows,
            next: 0,
            owned_payload: 0,
        });
        self.advance_install(DRAFT_LAYOUT_SCALARS_PER_PASS)
    }
    fn advance_install(&mut self, permit: usize) -> Result<()> {
        let install = self.installing.as_mut().expect("finalized rows pending");
        let end = install
            .next
            .saturating_add(permit)
            .min(install.rows.lines.len());
        for index in install.next..end {
            let height = install.rows.heights[index];
            let layout = install.rows.layouts[index].clone();
            self.geometry.rows.push(height);
            if !install.rows.object_positions[index].is_empty() {
                self.geometry.object_positions.insert(
                    install.rows.lines[index].start,
                    install.rows.object_positions[index].clone(),
                );
            }
            self.geometry
                .row_ends
                .push(self.geometry.total_rows().saturating_add(i64::from(height)));
            self.geometry
                .widest_rows
                .push(self.geometry.widest().max(layout.width));
            let bytes = if install.rows.cheap[index] {
                0
            } else {
                layout.glyphs.capacity()
                    * std::mem::size_of::<seeddesk_ui::text_layout::PositionedGlyph>()
                    + layout.clusters.capacity()
                        * std::mem::size_of::<seeddesk_ui::text_layout::Cluster>()
                    + layout.carets.capacity()
                        * std::mem::size_of::<seeddesk_ui::text_layout::CaretStop>()
                    + install.rows.indices[index]
                        .as_ref()
                        .map_or(0, |index| index.retained_bytes())
            };
            let bytes = bytes
                + install.rows.object_positions[index].len() * std::mem::size_of::<(char, f32)>();
            install.owned_payload = install.owned_payload.saturating_add(bytes);
            self.published = self.published.saturating_add(1);
            self.geometry.retained_rows.push(
                self.geometry
                    .retained_rows
                    .last()
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(bytes),
            );
            self.geometry.lines.push(install.rows.lines[index].clone());
            self.geometry.shaped.push(if install.rows.cheap[index] {
                None
            } else {
                Some(layout)
            });
            self.geometry
                .indices
                .push(install.rows.indices[index].clone());
        }
        install.next = end;
        if end != install.rows.lines.len() {
            return Ok(());
        }
        let rows = self.installing.take().expect("rows installed").rows;
        self.geometry.source = Some(rows.source);
        self.geometry.source_origin = rows.origin;
        if self.geometry.indices.iter().any(Option::is_some) && self.worker.is_none() {
            self.worker = Some(shaping::Worker::new().context("start glyph viewport owner")?);
        }
        self.geometry.views = self.worker.as_ref().map(|worker| worker.views.clone());
        if self.geometry.zero_ink.len() == 1 && self.geometry.indices.len() == 1 {
            self.geometry.zero_ink[0].exact = self.geometry.indices[0].clone();
        }
        if let Some(views) = &self.geometry.views {
            views.cancel();
        }
        self.geometry.analysis = Some(rows.analysis);
        self.geometry.settled = Some(rows.snapshot);
        self.geometry
            .paragraph_starts
            .retain(|start| *start < rows.origin);
        self.geometry.paragraph_starts.extend(rows.paragraph_starts);
        self.geometry.shaping = false;
        self.geometry.complex_pending = false;
        self.geometry.previous = None;
        self.geometry.loading = false;
        Ok(())
    }
}

/// Per-pass scalar width cache to amortize expensive font metric lookups across repeated
/// characters; picture placeholder chars retain per-instance widths and bypass the cache.
#[cfg(test)]
pub(crate) struct DraftLayoutAdvance<'a> {
    font: &'a Font,
    size: f32,
    pictures: &'a [DraftPicture],
    ascii: [Cell<Option<f32>>; 128],
    unicode: RefCell<HashMap<char, f32>>,
}

#[cfg(test)]
impl<'a> DraftLayoutAdvance<'a> {
    pub(in crate::ui::transcript) fn new(font: &'a Font, pictures: &'a [DraftPicture]) -> Self {
        Self::sized(font, input_text_size(), pictures)
    }

    pub(crate) fn sized(font: &'a Font, size: f32, pictures: &'a [DraftPicture]) -> Self {
        Self {
            font,
            size,
            pictures,
            ascii: std::array::from_fn(|_| Cell::new(None)),
            unicode: RefCell::new(HashMap::new()),
        }
    }

    pub(crate) fn width(&self, character: char) -> f32 {
        if let Some(picture) = picture_at(self.pictures, character) {
            return (picture.width + PICTURE_GAP * 2) as f32;
        }
        let scalar = u32::from(character);
        if scalar < self.ascii.len() as u32 {
            let cached = &self.ascii[scalar as usize];
            if let Some(width) = cached.get() {
                return width;
            }
            let width = self.font.metrics(character, self.size).advance_width;
            cached.set(Some(width));
            return width;
        }
        if let Some(width) = self.unicode.borrow().get(&character).copied() {
            return width;
        }
        let width = self.font.metrics(character, self.size).advance_width;
        self.unicode.borrow_mut().insert(character, width);
        width
    }

    #[cfg(test)]
    pub(in crate::ui::transcript) fn measured_characters(&self) -> usize {
        self.ascii
            .iter()
            .filter(|width| width.get().is_some())
            .count()
            .saturating_add(self.unicode.borrow().len())
    }
}

/// Window-local preview size; the stored attachment and thumbnail stay intact.
pub(crate) fn draft_picture_display_size(picture: &DraftPicture, rows: i32) -> (i32, i32) {
    if picture.widget.is_some() || picture.chat.is_some() || picture.wishlist.is_some() {
        // Use live typography's widget_badge_height() instead of the captured height stored in the
        // payload.
        return (picture.width, crate::widget_badge_height());
    }
    let maximum_height =
        (rows.clamp(1, PICTURE_ROWS) * input_line_height() - PICTURE_INSET * 2).max(1);
    if picture.height <= maximum_height {
        return (picture.width, picture.height);
    }
    crate::fitted_size(
        picture.width.max(1) as u32,
        picture.height.max(1) as u32,
        picture.width.max(1),
        maximum_height,
    )
    .unwrap_or((1, 1))
}

pub(crate) fn picture_line_rows_for_budget(picture: &DraftPicture, rows: i32) -> i32 {
    let height = draft_picture_display_size(picture, rows).1 + PICTURE_INSET * 2;
    ((height + input_line_height() - 1) / input_line_height()).clamp(1, PICTURE_ROWS)
}

#[cfg(test)]
pub(crate) fn picture_line_rows(picture: &DraftPicture) -> i32 {
    let box_height = picture.height.max(0) + PICTURE_INSET * 2;
    let rows = (box_height + input_line_height() - 1) / input_line_height();
    rows.clamp(1, PICTURE_ROWS)
}

#[cfg(test)]
pub(crate) fn draft_line_rows(
    text: &str,
    lines: &[Range<usize>],
    pictures: &[DraftPicture],
) -> Vec<i32> {
    if pictures.is_empty() {
        return vec![1; lines.len()];
    }
    lines
        .iter()
        .map(|line| {
            text.get(line.clone())
                .into_iter()
                .flat_map(str::chars)
                .filter_map(|character| picture_at(pictures, character))
                .map(picture_line_rows)
                .max()
                .unwrap_or(1)
        })
        .collect()
}

pub(crate) fn message_field_rows(line_rows: &[i32]) -> i32 {
    line_rows
        .iter()
        .fold(0_i32, |sum, rows| sum.saturating_add((*rows).max(1)))
        .clamp(1, INPUT_MAX_ROWS)
}

/// Effective composer row count (clamped between dragged floor and message_field_room), shared
/// across drawing, caret, and pointer routing regardless of pending questions.
pub(crate) fn message_field_rows_for_height(
    sidebar: i32,
    width: u32,
    line_rows: &[i32],
    dragged: i32,
    height: i32,
    mixed: bool,
) -> i32 {
    message_field_rows_in(
        line_rows,
        dragged,
        message_field_room(sidebar, width, height, mixed),
    )
}

pub(crate) fn message_field_rows_in(line_rows: &[i32], dragged: i32, room: i32) -> i32 {
    message_field_rows(line_rows).max(dragged).min(room)
}

/// Maximum composer rows for height, reserving at least one interactive transcript row below the
/// header (minimum 1 row).
pub(crate) fn message_field_room(sidebar: i32, width: u32, height: i32, mixed: bool) -> i32 {
    message_field_room_below(crate::header_height(sidebar, width), height, mixed)
}

pub(crate) fn message_field_room_below(header: i32, height: i32, mixed: bool) -> i32 {
    let reserved = content_column_top_below(header) + seeddesk_ui::appearance::metric(40) + 8;
    let handover = if mixed { handover_band() } else { 0 };
    // The field's top climbs one line height for every row past the first,
    // and the transcript has to end `TRANSCRIPT_BOTTOM_GAP` above it (or above
    // the handover rows standing on it) no higher than `reserved`.
    let spare = message_field_top(height, 1)
        .saturating_sub(handover)
        .saturating_sub(TRANSCRIPT_BOTTOM_GAP)
        .saturating_sub(reserved);
    spare
        .div_euclid(input_line_height().max(1))
        .saturating_add(1)
        .max(1)
}

pub(crate) fn dragged_message_field_rows(
    sidebar: i32,
    width: u32,
    grab: f64,
    y: f64,
    height: i32,
    mixed: bool,
) -> Option<i32> {
    if !y.is_finite() || !grab.is_finite() {
        return None;
    }
    let bottom = f64::from(message_field_top(height, 1) + message_field_height(1));
    let rows = ((bottom - (y - grab) - f64::from(INPUT_FIELD_PADDING * 2))
        / f64::from(input_line_height().max(1)))
    .round();
    let room = message_field_room(sidebar, width, height, mixed);
    Some(if rows >= f64::from(room) {
        room
    } else if rows > 1.0 {
        rows as i32
    } else {
        1
    })
}

/// Returns the manual row floor to retain after a drag, or 0 if rows <= drafted so deleting text
/// later lets the field shrink instead of hitting an invisible floor.
pub(crate) fn kept_message_field_rows(rows: i32, drafted: i32) -> i32 {
    if rows > drafted {
        rows
    } else {
        1
    }
}

/// Hit area for dragging the composer's top edge; in mixed chats the strip above the field is
/// bounded to HANDOVER_GAP so handover buttons remain clickable.
pub(crate) fn message_field_edge_band(
    sidebar: i32,
    width: i32,
    height: i32,
    rows: i32,
    mixed: bool,
) -> Area {
    let top = message_field_top(height, rows);
    let above = if mixed {
        HANDOVER_GAP
    } else {
        INPUT_BAND_MARGIN
    };
    Area {
        x: sidebar,
        y: top.saturating_sub(above),
        width: width.saturating_sub(sidebar),
        height: above + MESSAGE_FIELD_EDGE_GRAB,
    }
}

/// Clamps scrolled to message_field_last_start so stale scroll offsets never hide a shorter draft.
pub(crate) fn message_field_first_line(scrolled: usize, line_rows: &[i32], rows: i32) -> usize {
    scrolled.min(message_field_last_start(line_rows, rows))
}

/// Maximum first visible line index that still fills rows without leaving blank rows below the end
/// of the draft.
pub(crate) fn message_field_last_start(line_rows: &[i32], rows: i32) -> usize {
    let rows = rows.max(1);
    let mut tail = 0_i64;
    for (index, height) in line_rows.iter().enumerate().rev() {
        tail = tail.saturating_add(i64::from((*height).max(1)));
        if tail > i64::from(rows) {
            return (index + 1).min(line_rows.len().saturating_sub(1));
        }
    }
    0
}

pub(crate) fn message_field_revealing_line(
    scrolled: usize,
    line_rows: &[i32],
    rows: i32,
    caret_line: usize,
) -> usize {
    let caret_line = caret_line.min(line_rows.len().saturating_sub(1));
    let first = message_field_first_line(scrolled, line_rows, rows).min(caret_line);
    message_field_revealing_line_from(first, caret_line, rows, |line| {
        line_rows.get(line).copied().unwrap_or(1)
    })
}

/// Scrolls first minimally so caret_line fits; inspects only one screenful ending at the caret to
/// stay O(viewport) after huge pastes.
pub(in crate::ui::transcript) fn message_field_revealing_line_from(
    mut first: usize,
    caret_line: usize,
    rows: i32,
    mut line_height: impl FnMut(usize) -> i32,
) -> usize {
    let available = i64::from(rows.max(1));
    let mut occupied = i64::from(line_height(caret_line).max(1));
    let held = first;
    first = caret_line;
    while first > held {
        let preceding = i64::from(line_height(first - 1).max(1));
        if occupied.saturating_add(preceding) > available {
            break;
        }
        occupied = occupied.saturating_add(preceding);
        first -= 1;
    }
    first
}

pub(crate) fn message_field_height(rows: i32) -> i32 {
    INPUT_FIELD_PADDING * 2 + rows.max(1) * input_line_height()
}

/// Top Y of a bottom-anchored composer of rows rows; growing drafts expand upward.
pub(crate) fn message_field_top(height: i32, rows: i32) -> i32 {
    height
        .saturating_sub(input_area_height())
        .saturating_sub(message_field_height(rows) - message_field_height(1))
}

/// The message-field rectangle, shared by the renderer and click routing so a
/// click lands exactly on the field that is drawn.
pub(crate) fn message_field_area(sidebar: i32, width: i32, height: i32, rows: i32) -> Area {
    Area {
        x: sidebar + 28,
        y: message_field_top(height, rows),
        width: width.saturating_sub(sidebar + 56),
        height: message_field_height(rows),
    }
}

/// Composer scrollbar geometry measured in rows (since picture lines span multiple rows); shared by
/// rendering and click routing.
pub(crate) fn message_field_scrollbar(
    field: Area,
    geometry: &DraftGeometry,
    rows: i32,
    first: usize,
) -> Scrollbar {
    Scrollbar {
        x: field.x + field.width - scrollbar_width() - INPUT_SCROLLBAR_INSET,
        track_top: field.y + INPUT_SCROLLBAR_INSET,
        track_height: field.height - INPUT_SCROLLBAR_INSET * 2,
        total: geometry.total_rows(),
        visible: i64::from(rows),
        offset: geometry.row_start(first),
    }
}

pub(crate) fn message_field_text_top(height: i32, rows: i32) -> i32 {
    message_field_top(height, rows) + INPUT_FIELD_PADDING
}

/// Usable text width in the message field, shared by wrapping, caret placement, and click
/// hit-testing.
pub(crate) fn input_text_width(sidebar: i32, width: i32) -> i32 {
    width.saturating_sub(sidebar).saturating_sub(116)
}

pub(crate) fn handover_row_top(height: i32, rows: i32) -> i32 {
    message_field_top(height, rows).saturating_sub(handover_band())
}

/// Ordered handover models for a mixed chat: includes offered models ([crate::model_offered]) plus
/// held if already active, even if access lapsed, so the active choice is never silently swapped.
pub(crate) fn handover_models(
    enabled: &BTreeSet<Backend>,
    security: crate::SecurityOffer,
    held: Option<AgentModel>,
) -> Vec<AgentModel> {
    AgentModel::ALL
        .into_iter()
        .filter(|model| {
            crate::model_offered(*model, enabled, security)
                || (held == Some(*model)
                    && model
                        .backend()
                        .is_some_and(|backend| enabled.contains(&backend)))
        })
        .collect()
}

/// Places mixed-chat handover buttons into HANDOVER_ROWS rows aligned to the composer's width.
pub(crate) fn handover_layout(
    sidebar: i32,
    width: i32,
    height: i32,
    rows: i32,
    models: &[AgentModel],
) -> Vec<(AgentModel, Area)> {
    let field = message_field_area(sidebar, width, height, rows);
    let top = handover_row_top(height, rows);
    let count = i32::try_from(models.len()).unwrap_or(i32::MAX);
    let per_row = handover_columns(models.len());
    let handover_height = {
        let theme = mutator_theme();
        theme.metric(theme.spacing().transcript.handover_height)
    };
    models
        .iter()
        .copied()
        .enumerate()
        .map(|(index, model)| {
            let index = i32::try_from(index).unwrap_or(0);
            let row = index / per_row;
            let column = index % per_row;
            let columns = per_row.min(count - per_row * row).max(1);
            let button_width =
                ((field.width - HANDOVER_BUTTON_GAP * (columns - 1)) / columns).max(1);
            (
                model,
                Area {
                    x: field.x + column * (button_width + HANDOVER_BUTTON_GAP),
                    y: top + row * (handover_height + HANDOVER_ROW_GAP),
                    width: button_width,
                    height: handover_height,
                },
            )
        })
        .collect()
}

pub(crate) fn handover_target(
    position: (f64, f64),
    sidebar: i32,
    width: i32,
    height: i32,
    rows: i32,
    models: &[AgentModel],
) -> Option<AgentModel> {
    let (x, y) = position;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    handover_layout(sidebar, width, height, rows, models)
        .into_iter()
        .find(|(_, area)| area.contains(x, y))
        .map(|(model, _)| model)
}

pub(crate) fn transcript_band(
    height: i32,
    content_top: i32,
    handover: bool,
    rows: i32,
) -> (i32, i32) {
    let bottom = if handover {
        handover_row_top(height, rows)
    } else {
        message_field_top(height, rows)
    };
    (
        content_top,
        bottom
            .saturating_sub(TRANSCRIPT_BOTTOM_GAP)
            .max(content_top),
    )
}

/// One Page Up or Page Down: a band of transcript less two lines, so the text
/// at the edge survives the jump and shows where it continues.
pub(crate) fn transcript_page(height: i32, content_top: i32, handover: bool, rows: i32) -> i32 {
    let (band_top, band_bottom) = transcript_band(height, content_top, handover, rows);
    band_bottom
        .saturating_sub(band_top)
        .saturating_sub(message_line_height() * 2)
        .max(message_line_height())
}

pub(crate) fn notice_lines(font: &Font, notice: &str, sidebar: i32, width: i32) -> Vec<String> {
    let text_width = width
        .saturating_sub(sidebar)
        .saturating_sub(NOTICE_HORIZONTAL_INSET * 2)
        .max(1);
    wrap_text(font, notice, text_width, notice_text_size())
}

pub(crate) fn notice_height_for_lines(lines: usize) -> i32 {
    let theme = mutator_theme();
    let line_height = theme.metric(theme.spacing().transcript.notice_line_height);
    let line_count = i32::try_from(lines.max(1)).unwrap_or(i32::MAX);
    (NOTICE_VERTICAL_PADDING * 2)
        .saturating_add(line_count.saturating_mul(line_height))
        .saturating_add(NOTICE_BOTTOM_GAP)
        .max(NOTICE_MIN_HEIGHT)
}

pub(crate) fn notice_height(font: &Font, notice: &str, sidebar: i32, width: i32) -> i32 {
    notice_height_for_lines(notice_lines(font, notice, sidebar, width).len())
}

pub(crate) fn transcript_top(content_top: i32, finding: bool) -> i32 {
    if finding {
        content_top.saturating_add(find_bar_band())
    } else {
        content_top
    }
}

pub(crate) fn conversation_top(font: &Font, notice: Option<&str>, sidebar: i32, width: i32) -> i32 {
    match notice {
        Some(notice) => content_column_top(sidebar, width as u32)
            .saturating_add(notice_height(font, notice, sidebar, width)),
        None => content_column_top(sidebar, width as u32),
    }
}

/// Top Y for a picture inside a line spanning rows rows; bottom-aligned (PICTURE_INSET above the
/// baseline) so shorter wide screenshots sit on the text line rather than floating above it.
pub(crate) fn picture_top(row_top: i32, rows: i32, picture_height: i32) -> i32 {
    row_top + rows * input_line_height() - PICTURE_INSET - picture_height
}
/// The advance-width measure the message field shares with `draw_text`, so
/// its window and caret land exactly where the glyphs are laid out.
pub(crate) fn character_advance(font: &Font, size: f32) -> impl Fn(char) -> f32 + '_ {
    move |character| font.metrics(character, size).advance_width
}

/// Character-advance measure treating picture marks as single glyphs of their drawn width across
/// wrapping, caret, click, and selection.
#[cfg(test)]
pub(crate) fn draft_advance<'a>(
    font: &'a Font,
    size: f32,
    pictures: &'a [DraftPicture],
) -> impl Fn(char) -> f32 + 'a {
    move |character| match picture_at(pictures, character) {
        Some(picture) => (picture.width + PICTURE_GAP * 2) as f32,
        None => font.metrics(character, size).advance_width,
    }
}

#[cfg(test)]
pub(crate) fn draft_width(font: &Font, text: &str, size: f32, pictures: &[DraftPicture]) -> f32 {
    let advance = draft_advance(font, size, pictures);
    text.chars().map(advance).sum()
}

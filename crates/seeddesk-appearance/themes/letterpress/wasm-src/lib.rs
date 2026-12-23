//! Compiled `#![no_std]` WebAssembly world module for the Letterpress theme.
//!
//! Sets a two-column typeset broadsheet edition onto `DecorationLayer::Background`
//! from the bundle's declared UTF-8 text asset, dynamically reflowing paragraphs,
//! illuminated drop-cap plate, running heads, hairline rules, colophon fleurons,
//! and margin folios around anonymous open windows with zero overlap and zero
//! idle wakeups.

#![no_std]

use seeddesk_theme_kit::math::{clamp, floor};
use seeddesk_theme_sdk::{
    accessibility, emit_background_text, emit_rect, measure_background_text, read_text_asset,
    rgba_u32, scale_factor, set_idle, text_asset_len, viewport_origin, viewport_size, windows,
    DecorationLayer, PathStyle, Rect, Stroke, VectorPathBuilder, WorldCell,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Bundled text asset index for the Letterpress edition copy.
const EDITION_ASSET_INDEX: u32 = 0;

/// Typographic and layout metrics (logical pixels at 100% scale).
const BODY_FONT_PX: f32 = 22.0;
const LEADING_PX: f32 = 11.0;
const BASE_PITCH_PX: f32 = BODY_FONT_PX + LEADING_PX;
const GUTTER_PX: f32 = 24.0;
const SIDE_MARGIN_PX: f32 = 32.0;
/// Left desktop icon lane (`DESKTOP_MARGIN + DESKTOP_TILE_WIDTH = 128 px`).
const ICON_RAIL_PX: f32 = 128.0;
const MEASURE_PX: f32 = 670.0;
const HEAD_RIGHT_PX: f32 = BODY_FONT_PX * (2.0 / 3.0);
const FOLIO_PX: f32 = BODY_FONT_PX * 0.78;
const DROP_CAP_SCALE: f32 = 0.91;
const MIN_LINE_WIDTH_PX: f32 = 8.0 * BODY_FONT_PX;
const MIN_RULE_SEGMENT_PX: f32 = 24.0;
const MAX_ROWS: usize = 32;

/// Static capacity bounds keeping linear memory compact (`<= 256 KiB`).
const MAX_TEXT_BYTES: usize = 8192;
const READ_CHUNK_BYTES: usize = 256;
const MAX_WORDS: usize = 256;
const MAX_CUTS: usize = 64;
const MAX_BOXES: usize = 128;
const MAX_LINES: usize = 128;
const MAX_LINE_BYTES: usize = 512;
const MAX_ROW_SEGMENTS: usize = 16;

/// Letterpress stationery and ink palette (`#f7ebcf`, `#091927`, `#962c1c`).
const PAPER_RGBA: [f32; 4] = [247.0 / 255.0, 235.0 / 255.0, 207.0 / 255.0, 1.0];
const INK_U32: u32 = rgba_u32(0x09, 0x19, 0x27, 0xFF);
const INK_RGBA: [f32; 4] = [9.0 / 255.0, 25.0 / 255.0, 39.0 / 255.0, 1.0];
const RULE_RGBA: [f32; 4] = [9.0 / 255.0, 25.0 / 255.0, 39.0 / 255.0, 26.0 / 255.0];
const RUBRIC_U32: u32 = rgba_u32(0x96, 0x2C, 0x1C, 0xFF);
const RUBRIC_RGBA: [f32; 4] = [150.0 / 255.0, 44.0 / 255.0, 28.0 / 255.0, 1.0];
const RUBRIC_FILIGREE_U32: u32 = rgba_u32(0x96, 0x2C, 0x1C, 0x5A);

const FOLIOS: [&str; 2] = ["I", "II"];
const SHELL_GAPS: [usize; 3] = [23, 7, 1];

#[derive(Clone, Copy)]
struct Span {
    start: u16,
    len: u16,
}

impl Span {
    const EMPTY: Self = Self { start: 0, len: 0 };

    const fn is_empty(self) -> bool {
        self.len == 0
    }
}

#[derive(Clone, Copy)]
struct Word {
    span: Span,
    width: f32,
    paragraph_end: bool,
}

impl Word {
    const EMPTY: Self = Self {
        span: Span::EMPTY,
        width: 0.0,
        paragraph_end: false,
    };
}

#[derive(Clone, Copy)]
struct Cut {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl Cut {
    const EMPTY: Self = Self {
        x0: 0.0,
        y0: 0.0,
        x1: 0.0,
        y1: 0.0,
    };

    fn intersects_rect(self, r: Rect) -> bool {
        self.x0 < r.x + r.width && self.x1 > r.x && self.y0 < r.y + r.height && self.y1 > r.y
    }
}

#[derive(Clone, Copy)]
struct Line {
    area: Rect,
    start: u16,
    end: u16,
}

impl Line {
    const EMPTY: Self = Self {
        area: Rect::new(0.0, 0.0, 0.0, 0.0),
        start: 0,
        end: 0,
    };
}

#[derive(Clone, Copy)]
struct Page {
    columns: [Rect; 2],
    rows: usize,
    pitch: f32,
}

impl Page {
    fn new(vw: f32, vh: f32, pitch: f32) -> Option<Self> {
        if !(vw.is_finite() && vh.is_finite() && vw > 0.0 && vh > 0.0) {
            return None;
        }
        let min_inner_w = 10.0 * BODY_FONT_PX;
        let left_rail = if vw - ICON_RAIL_PX - 2.0 * SIDE_MARGIN_PX >= min_inner_w {
            ICON_RAIL_PX
        } else {
            0.0
        };
        let inner_x = left_rail + SIDE_MARGIN_PX;
        let inner_w = vw - left_rail - 2.0 * SIDE_MARGIN_PX;
        let margin_top = clamp(vh * 0.08, GUTTER_PX, 40.0);
        let margin_bottom = clamp(vh * 0.10, GUTTER_PX, 56.0);
        let inner_h = vh - margin_top - margin_bottom - 3.0 * pitch;
        if inner_h < 4.0 * pitch || inner_w < min_inner_w {
            return None;
        }
        let spread = inner_w > MEASURE_PX && inner_w >= 20.0 * BODY_FONT_PX + 2.0 * GUTTER_PX;
        let col_w = if spread {
            MEASURE_PX.min(inner_w * 0.5 - GUTTER_PX)
        } else {
            MEASURE_PX.min(inner_w)
        };
        let rows = ((inner_h / pitch) as usize).min(MAX_ROWS);
        if rows < 4 {
            return None;
        }
        let col_h = rows as f32 * pitch;
        let spread_w = if spread {
            2.0 * (col_w + GUTTER_PX)
        } else {
            col_w
        };
        let first_x = inner_x + (inner_w - spread_w) * 0.5;
        let first_y = margin_top + 2.0 * pitch + (inner_h - col_h) * 0.5;
        let first = Rect::new(first_x, first_y, col_w, col_h);
        let second = Rect::new(
            first.x + first.width + 2.0 * GUTTER_PX,
            first.y,
            if spread { col_w } else { 0.0 },
            col_h,
        );
        Some(Self {
            columns: [first, second],
            rows,
            pitch,
        })
    }

    fn bounds(self) -> Cut {
        let x0 = self.columns[0].x;
        let x1 = if self.columns[1].width > 0.0 {
            self.columns[1].x + self.columns[1].width
        } else {
            self.columns[0].x + self.columns[0].width
        };
        let y0 = self.columns[0].y - 2.0 * self.pitch - 4.0;
        let y1 = self.columns[0].y + self.columns[0].height + self.pitch + 4.0;
        Cut { x0, y0, x1, y1 }
    }
}

struct LetterpressWorld {
    loaded: bool,
    raw_text: [u8; MAX_TEXT_BYTES],
    raw_len: usize,
    heads: [Span; 2],
    head_left_px: f32,
    head_metrics: [[f32; 2]; 2],
    folio_metrics: [[f32; 2]; 2],
    initial_font_px: f32,
    initial_metrics: [f32; 2],
    can_illuminate: bool,
    words: [Word; MAX_WORDS],
    word_count: usize,
    space_width: f32,
    pitch: f32,
    // Scratch buffers kept in static memory to minimize stack usage and avoid per-frame zero-fills.
    cuts: [Cut; MAX_CUTS],
    col_cuts: [[Cut; MAX_CUTS]; 2],
    col_cut_counts: [usize; 2],
    rule_active: [[u64; MAX_ROWS]; 2],
    boxes: [Rect; MAX_BOXES],
    lines: [Line; MAX_LINES],
    line_buf: [u8; MAX_LINE_BYTES],
    path_buf: VectorPathBuilder<96>,
}

impl LetterpressWorld {
    const fn new() -> Self {
        Self {
            loaded: false,
            raw_text: [0; MAX_TEXT_BYTES],
            raw_len: 0,
            heads: [Span::EMPTY; 2],
            head_left_px: BASE_PITCH_PX,
            head_metrics: [[0.0; 2]; 2],
            folio_metrics: [[0.0; 2]; 2],
            initial_font_px: 0.0,
            initial_metrics: [0.0; 2],
            can_illuminate: false,
            words: [Word::EMPTY; MAX_WORDS],
            word_count: 0,
            space_width: 6.0,
            pitch: BASE_PITCH_PX,
            cuts: [Cut::EMPTY; MAX_CUTS],
            col_cuts: [[Cut::EMPTY; MAX_CUTS]; 2],
            col_cut_counts: [0; 2],
            rule_active: [[0; MAX_ROWS]; 2],
            boxes: [Rect::new(0.0, 0.0, 0.0, 0.0); MAX_BOXES],
            lines: [Line::EMPTY; MAX_LINES],
            line_buf: [0; MAX_LINE_BYTES],
            path_buf: VectorPathBuilder::new(),
        }
    }

    fn slice_span(&self, span: Span) -> &str {
        let start = span.start as usize;
        let end = start.saturating_add(span.len as usize);
        if end > self.raw_len {
            return "";
        }
        core::str::from_utf8(&self.raw_text[start..end]).unwrap_or("")
    }

    /// Loads bundled text asset 0 if not yet loaded or if its bytes changed,
    /// caching deterministic font measurements once per edition.
    fn sync_edition(&mut self) {
        let Ok(asset_len) = text_asset_len(EDITION_ASSET_INDEX) else {
            return;
        };
        let target_len = asset_len.min(MAX_TEXT_BYTES);
        let mut chunk = [0u8; READ_CHUNK_BYTES];
        let mut changed = !self.loaded || target_len != self.raw_len;
        let mut offset = 0usize;

        while offset < target_len {
            let want = (target_len - offset).min(READ_CHUNK_BYTES);
            let Ok(n) = read_text_asset(EDITION_ASSET_INDEX, offset, &mut chunk[..want]) else {
                break;
            };
            if n == 0 {
                break;
            }
            if !changed && self.raw_text[offset..offset + n] != chunk[..n] {
                changed = true;
            }
            if changed {
                self.raw_text[offset..offset + n].copy_from_slice(&chunk[..n]);
            }
            offset += n;
        }

        // Trim any partial UTF-8 sequence at the buffer ceiling.
        let mut valid_len = offset;
        while valid_len > 0 && core::str::from_utf8(&self.raw_text[..valid_len]).is_err() {
            valid_len -= 1;
        }

        if !changed && valid_len == self.raw_len {
            return;
        }
        self.raw_len = valid_len;
        self.parse_and_measure();
        self.loaded = true;
    }

    fn parse_and_measure(&mut self) {
        self.heads = [Span::EMPTY; 2];
        self.head_metrics = [[0.0; 2]; 2];
        self.word_count = 0;
        self.can_illuminate = false;

        let [space_w, body_h] = measure_background_text(" ", BODY_FONT_PX).unwrap_or([6.0, 26.0]);
        self.space_width = space_w.max(1.0);
        self.pitch = BASE_PITCH_PX.max(body_h + 4.0);
        self.head_left_px = self.pitch;

        for (idx, folio) in FOLIOS.iter().enumerate() {
            self.folio_metrics[idx] = measure_background_text(folio, FOLIO_PX).unwrap_or([0.0; 2]);
        }

        if self.raw_len == 0 {
            return;
        }

        // Split leading running-head block (separated by a blank line) from body paragraphs.
        let body_start = self.extract_heads();
        self.extract_words(body_start);

        // Cache printable ASCII character advances lazily so measuring an entire edition
        // invokes the host once per unique character instead of once per word.
        let mut ascii_adv = [-1.0f32; 96];
        ascii_adv[0] = self.space_width;
        let mut ch_buf = [0u8; 1];

        for i in 0..self.word_count {
            let span = self.words[i].span;
            let start = span.start as usize;
            let end = start + span.len as usize;
            let bytes = &self.raw_text[start..end];
            if bytes.iter().all(|&b| (0x21..=0x7E).contains(&b)) {
                let mut total = 0.0f32;
                for &b in bytes {
                    let slot = (b - 0x20) as usize;
                    let mut adv = ascii_adv[slot];
                    if adv < 0.0 {
                        ch_buf[0] = b;
                        adv = core::str::from_utf8(&ch_buf)
                            .ok()
                            .and_then(|s| measure_background_text(s, BODY_FONT_PX).ok())
                            .map_or(0.0, |[w, _]| w);
                        ascii_adv[slot] = adv;
                    }
                    total += adv;
                }
                self.words[i].width = total;
            } else {
                self.words[i].width = measure_background_text(self.slice_span(span), BODY_FONT_PX)
                    .map_or(0.0, |[w, _]| w);
            }
        }

        for (idx, font_px) in [self.head_left_px, HEAD_RIGHT_PX].into_iter().enumerate() {
            let span = self.heads[idx];
            if !span.is_empty() {
                self.head_metrics[idx] =
                    measure_background_text(self.slice_span(span), font_px).unwrap_or([0.0; 2]);
            }
        }

        // Single-letter opening word gets the illuminated rubric drop-cap plate (0.91x plate height).
        if self.word_count >= 2 && self.words[0].span.len == 1 {
            let first_byte = self.raw_text[self.words[0].span.start as usize];
            if first_byte.is_ascii_alphabetic() {
                let side = 3.0 * self.pitch;
                self.initial_font_px = clamp(side * DROP_CAP_SCALE, 16.0, 144.0);
                self.initial_metrics = measure_background_text(
                    self.slice_span(self.words[0].span),
                    self.initial_font_px,
                )
                .unwrap_or([0.0; 2]);
                self.can_illuminate = self.initial_metrics[0] > 0.0
                    && self.initial_metrics[1] > 0.0
                    && self.initial_metrics[0] <= side - 6.0;
            }
        }
    }

    /// Parses up to two running-head lines preceding the first blank line, returning
    /// the byte offset where body paragraphs start.
    fn extract_heads(&mut self) -> usize {
        let bytes = &self.raw_text[..self.raw_len];
        let Some((header_end, body_start)) = find_blank_line(bytes) else {
            return 0;
        };
        if trim_ascii_whitespace(bytes, body_start, self.raw_len).is_empty() {
            return 0;
        }
        let mut found = [Span::EMPTY; 2];
        let mut count = 0usize;
        let mut pos = 0usize;
        while pos < header_end {
            let line_end = bytes[pos..header_end]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(header_end, |rel| pos + rel);
            let span = trim_ascii_whitespace(bytes, pos, line_end);
            if !span.is_empty() {
                if count >= 2 {
                    return 0;
                }
                found[count] = span;
                count += 1;
            }
            pos = if line_end < header_end {
                line_end + 1
            } else {
                header_end
            };
        }
        if count == 0 {
            return 0;
        }
        self.heads = found;
        body_start
    }

    /// Tokenizes body paragraphs into words, marking paragraph ends at blank lines
    /// or EOF.
    fn extract_words(&mut self, start_offset: usize) {
        let len = self.raw_len;
        let mut pos = start_offset;
        while pos < len && self.word_count < MAX_WORDS {
            let line_end = self.raw_text[pos..len]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(len, |rel| pos + rel);
            let para_start_word = self.word_count;
            let mut cursor = pos;
            while cursor < line_end && self.word_count < MAX_WORDS {
                while cursor < line_end && is_ascii_ws(self.raw_text[cursor]) {
                    cursor += 1;
                }
                let word_start = cursor;
                while cursor < line_end && !is_ascii_ws(self.raw_text[cursor]) {
                    cursor += 1;
                }
                if cursor > word_start {
                    if let (Ok(s), Ok(l)) = (
                        u16::try_from(word_start),
                        u16::try_from(cursor - word_start),
                    ) {
                        self.words[self.word_count] = Word {
                            span: Span { start: s, len: l },
                            width: 0.0,
                            paragraph_end: false,
                        };
                        self.word_count += 1;
                    }
                }
            }
            if self.word_count > para_start_word {
                let next_pos = if line_end < len { line_end + 1 } else { len };
                if next_pos >= len || is_blank_line_at(&self.raw_text[..len], next_pos) {
                    self.words[self.word_count - 1].paragraph_end = true;
                }
            }
            pos = if line_end < len { line_end + 1 } else { len };
        }
        if self.word_count > 0 {
            self.words[self.word_count - 1].paragraph_end = true;
        }
    }

    /// Collects padded window cuts intersecting `page`, clamps them to the page
    /// bounding box, shell-sorts by `(x0 asc, x1 desc)`, and prunes cuts completely
    /// contained inside another cut.
    fn collect_cuts(&mut self, page: Page, ox: f32, oy: f32, vw: f32, vh: f32) -> usize {
        let bounds = page.bounds();
        let mut count = 0usize;
        for win in windows() {
            if count >= MAX_CUTS {
                break;
            }
            let lx = win.rect[0] - ox;
            let ly = win.rect[1] - oy;
            let lw = win.rect[2];
            let lh = win.rect[3];
            if !(lx.is_finite() && ly.is_finite() && lw.is_finite() && lh.is_finite())
                || lw <= 0.0
                || lh <= 0.0
            {
                continue;
            }
            if lx + lw <= 0.0 || lx >= vw || ly + lh <= 0.0 || ly >= vh {
                continue;
            }
            let x0 = (lx - GUTTER_PX).max(bounds.x0);
            let y0 = (ly - GUTTER_PX).max(bounds.y0);
            let x1 = (lx + lw + GUTTER_PX).min(bounds.x1);
            let y1 = (ly + lh + GUTTER_PX).min(bounds.y1);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            self.cuts[count] = Cut { x0, y0, x1, y1 };
            count += 1;
        }

        // Shell-sort by (x0 asc, x1 desc, y0 asc, y1 desc) so any containing cut
        // precedes every cut it encloses.
        for gap in SHELL_GAPS {
            if gap >= count {
                continue;
            }
            for i in gap..count {
                let key = self.cuts[i];
                let mut j = i;
                while j >= gap && cut_after(self.cuts[j - gap], key) {
                    self.cuts[j] = self.cuts[j - gap];
                    j -= gap;
                }
                self.cuts[j] = key;
            }
        }

        // Prune cuts completely enclosed by an earlier cut.
        let mut kept = 0usize;
        for i in 0..count {
            let c = self.cuts[i];
            let mut contained = false;
            for j in 0..kept {
                let k = self.cuts[j];
                if k.x1 >= c.x1 && k.y0 <= c.y0 && k.y1 >= c.y1 {
                    contained = true;
                    break;
                }
            }
            if !contained {
                self.cuts[kept] = c;
                kept += 1;
            }
        }
        kept
    }

    /// Builds per-column clamped cuts, precomputes `rule_active` bitmasks for baseline
    /// rules, and sweeps open printable line boxes using consecutive-row segment caching.
    fn prepare_columns_and_boxes(&mut self, page: Page, cut_count: usize) -> usize {
        let mut box_count = 0usize;
        let inv_pitch = 1.0 / page.pitch;

        for (col_idx, col) in page.columns.into_iter().enumerate() {
            self.col_cut_counts[col_idx] = 0;
            self.rule_active[col_idx] = [0; MAX_ROWS];
            if col.width <= 0.0 {
                continue;
            }
            let col_x0 = col.x;
            let col_x1 = col.x + col.width;
            let col_y0 = col.y;
            let col_y1 = col.y + col.height;

            // Extract and clamp cuts overlapping this column, pruning column-local containments.
            let mut cc_len = 0usize;
            for i in 0..cut_count {
                let c = self.cuts[i];
                if c.x0 >= col_x1 {
                    break;
                }
                if c.x1 <= col_x0 {
                    continue;
                }
                let x0 = c.x0.max(col_x0);
                let x1 = c.x1.min(col_x1);
                let mut dominated = false;
                for j in 0..cc_len {
                    let prev = self.col_cuts[col_idx][j];
                    if prev.x0 <= x0 && prev.x1 >= x1 && prev.y0 <= c.y0 && prev.y1 >= c.y1 {
                        dominated = true;
                        break;
                    }
                }
                if !dominated && cc_len < MAX_CUTS {
                    self.col_cuts[col_idx][cc_len] = Cut {
                        x0,
                        y0: c.y0,
                        x1,
                        y1: c.y1,
                    };
                    cc_len += 1;
                }
            }
            self.col_cut_counts[col_idx] = cc_len;

            // Compute exact per-row active cut bitmasks (boxes and baseline rules).
            let mut box_active = [0u64; MAX_ROWS];
            for k in 0..cc_len {
                let cc = self.col_cuts[col_idx][k];
                let bit = 1u64 << k;
                if cc.y1 <= col_y0 || cc.y0 >= col_y1 + 2.0 {
                    continue;
                }
                let mut r0 = if cc.y0 <= col_y0 {
                    0
                } else {
                    ((cc.y0 - col_y0) * inv_pitch) as usize
                };
                if r0 > page.rows {
                    r0 = page.rows;
                }
                while r0 > 0 && cc.y0 < col_y0 + r0 as f32 * page.pitch {
                    r0 -= 1;
                }
                while r0 < page.rows && cc.y0 >= col_y0 + (r0 + 1) as f32 * page.pitch {
                    r0 += 1;
                }
                let mut r1 = if cc.y1 >= col_y1 {
                    page.rows
                } else {
                    (((cc.y1 - col_y0) * inv_pitch) as usize + 1).min(page.rows)
                };
                while r1 > r0 && cc.y1 <= col_y0 + (r1 - 1) as f32 * page.pitch {
                    r1 -= 1;
                }
                while r1 < page.rows && cc.y1 > col_y0 + r1 as f32 * page.pitch {
                    r1 += 1;
                }
                for r in r0..r1 {
                    box_active[r] |= bit;
                    let ry = col_y0 + (r + 1) as f32 * page.pitch;
                    if cc.y0 < ry + 1.5 && cc.y1 > ry - 0.5 {
                        self.rule_active[col_idx][r] |= bit;
                    }
                }
                // A cut starting just before row `r0`'s top can touch baseline rule `r0 - 1`.
                if r0 > 0 {
                    let prev_r = r0 - 1;
                    let ry = col_y0 + (prev_r + 1) as f32 * page.pitch;
                    if cc.y0 < ry + 1.5 && cc.y1 > ry - 0.5 {
                        self.rule_active[col_idx][prev_r] |= bit;
                    }
                }
            }

            // Sweep rows using cached horizontal intervals whenever consecutive rows
            // share the same active-cut mask.
            let mut segs = [[0.0f32; 2]; MAX_ROW_SEGMENTS];
            let mut seg_count = 0usize;
            let mut has_prev = false;
            let mut prev_mask = 0u64;
            let col_cuts = &self.col_cuts[col_idx][..cc_len];

            for r in 0..page.rows {
                let mask = box_active[r];
                if !has_prev || mask != prev_mask {
                    seg_count = open_segments_for_mask(
                        col_x0,
                        col_x1,
                        mask,
                        col_cuts,
                        MIN_LINE_WIDTH_PX,
                        &mut segs,
                    );
                    prev_mask = mask;
                    has_prev = true;
                }
                let y = col_y0 + r as f32 * page.pitch;
                for seg in &segs[..seg_count] {
                    if box_count < MAX_BOXES {
                        self.boxes[box_count] = Rect::new(seg[0], y, seg[1] - seg[0], page.pitch);
                        box_count += 1;
                    }
                }
            }
        }
        box_count
    }

    fn fill_lines(&mut self, box_count: usize, bottom: f32, start_word: usize) -> (usize, bool) {
        let mut line_count = 0usize;
        let mut next = start_word;
        for b_idx in 0..box_count {
            if next >= self.word_count || line_count >= MAX_LINES {
                break;
            }
            let area = self.boxes[b_idx];
            if area.y + area.height > bottom + 0.5 {
                continue;
            }
            let start = next;
            let mut remaining = area.width - 4.0;
            while next < self.word_count {
                let word = self.words[next];
                if remaining < word.width {
                    break;
                }
                remaining -= word.width + self.space_width;
                next += 1;
                if word.paragraph_end {
                    break;
                }
            }
            if next > start {
                // Keep the last two words of a paragraph together when possible.
                if next - start >= 3
                    && !self.words[next - 1].paragraph_end
                    && next < self.word_count
                    && self.words[next].paragraph_end
                {
                    next -= 1;
                }
                self.lines[line_count] = Line {
                    area,
                    start: start as u16,
                    end: next as u16,
                };
                line_count += 1;
            }
        }
        (line_count, next == self.word_count)
    }

    /// Runs sweep-line box discovery, optional drop-cap indentation, and balanced
    /// two-column binary search. Returns `(initial_rect, line_count)`.
    fn layout_page(
        &mut self,
        page: Page,
        cut_count: usize,
        vw: f32,
        vh: f32,
    ) -> (Option<Rect>, usize) {
        let box_count = self.prepare_columns_and_boxes(page, cut_count);
        if box_count == 0 || self.word_count == 0 {
            return (None, 0);
        }

        let mut initial = None;
        if self.can_illuminate && box_count >= 3 {
            let first = self.boxes[0];
            let side = 3.0 * page.pitch;
            let inset = side + BODY_FONT_PX * 0.5;
            let opening_fits = self.words[1].width <= first.width - inset - 4.0;
            let three_clear = (0..3).all(|row| {
                let b = self.boxes[row];
                (b.y - (first.y + row as f32 * page.pitch)).abs() < 0.5
                    && (b.x - first.x).abs() < 0.5
                    && b.width >= inset + 6.0 * BODY_FONT_PX
            });
            // Ensure the full 0.91-scale drop-cap glyph bounds also stay clear of all cuts.
            let [lw, lh] = self.initial_metrics;
            let gx = first.x + (side - lw) * 0.5;
            let gy = first.y + (side - lh) * 0.5;
            let glyph_bounds = Rect::new(gx, gy, lw, lh);
            let drop_col = usize::from(page.columns[1].width > 0.0 && first.x >= page.columns[1].x);
            let drop_cuts = &self.col_cuts[drop_col][..self.col_cut_counts[drop_col]];
            let glyph_clear = gx >= 0.0
                && gy >= 0.0
                && gx + lw <= vw
                && gy + lh <= vh
                && clear_of_col_cuts(glyph_bounds, drop_cuts);
            if opening_fits && three_clear && glyph_clear {
                initial = Some(Rect::new(first.x, first.y, side, side));
                for row in 0..3 {
                    self.boxes[row].x += inset;
                    self.boxes[row].width -= inset;
                }
            }
        }

        let start_word = usize::from(initial.is_some());
        let top = page.columns[0].y;
        let mut high = page.rows;
        let mut low = 3usize.min(high);

        let full_bottom = top + high as f32 * page.pitch;
        let (mut line_count, all_fit) = self.fill_lines(box_count, full_bottom, start_word);
        if all_fit && page.columns[1].width > 0.0 {
            let first_bottom = self.boxes[0].y + self.boxes[0].height;
            while low < high {
                let mid = (low + high) / 2;
                let bottom = top + mid as f32 * page.pitch;
                let ok = if initial.is_some() && first_bottom > bottom + 0.5 {
                    false
                } else {
                    self.fill_lines(box_count, bottom, start_word).1
                };
                if ok {
                    high = mid;
                } else {
                    low = mid + 1;
                }
            }
            let balanced_bottom = top + high as f32 * page.pitch;
            line_count = self.fill_lines(box_count, balanced_bottom, start_word).0;
        }
        (initial, line_count)
    }

    fn render_output(&mut self) {
        let a11y = accessibility();
        if a11y.reduce_motion || a11y.high_contrast || a11y.screen_effects_off {
            return;
        }
        if !self.loaded {
            self.sync_edition();
        }
        if self.word_count == 0 {
            return;
        }
        let [vw, vh] = viewport_size();
        let Some(page) = Page::new(vw, vh, self.pitch) else {
            return;
        };
        let [ox, oy] = viewport_origin();
        let scale = scale_factor();
        let cut_count = self.collect_cuts(page, ox, oy, vw, vh);
        let (initial, line_count) = self.layout_page(page, cut_count, vw, vh);
        if line_count == 0 {
            return;
        }

        // 1. Stationery rules, running heads, folios, and colophon fleurons.
        self.emit_stationery(page, vw, vh, scale);

        // 2. Illuminated rubric drop-cap plate (if clear).
        if let Some(plate) = initial {
            self.emit_initial(plate, scale);
        }

        // 3. Flowing typeset body lines.
        for idx in 0..line_count {
            let line = self.lines[idx];
            self.emit_body_line(line, page.pitch);
        }
    }

    fn emit_initial(&mut self, plate: Rect, scale: f32) {
        // Warm paper ground behind the rubric frame.
        let _ = emit_rect(DecorationLayer::Background, plate, PAPER_RGBA);

        let x = plate.x;
        let y = plate.y;
        let s = plate.width;

        // Outer heavy rubric border.
        let outer = 1.5;
        self.path_buf.clear();
        self.path_buf
            .move_to([x + outer, y + outer])
            .line_to([x + s - outer, y + outer])
            .line_to([x + s - outer, y + s - outer])
            .line_to([x + outer, y + s - outer])
            .close();
        let _ = self.path_buf.emit(
            DecorationLayer::Background,
            &PathStyle::stroked(Stroke::new(RUBRIC_U32, 2.0)),
        );

        // Inner hairline rubric border.
        let inner = 5.5;
        self.path_buf.clear();
        self.path_buf
            .move_to([x + inner, y + inner])
            .line_to([x + s - inner, y + inner])
            .line_to([x + s - inner, y + s - inner])
            .line_to([x + inner, y + s - inner])
            .close();
        let _ = self.path_buf.emit(
            DecorationLayer::Background,
            &PathStyle::stroked(Stroke::new(RUBRIC_U32, 1.0)),
        );

        // Four corner rubric diamond rosettes (trig-free axis-aligned lozenges).
        let corner_inset = s * 0.125;
        let r = (s * 0.042).max(2.5);
        self.path_buf.clear();
        for [cx, cy] in [
            [x + corner_inset, y + corner_inset],
            [x + s - corner_inset, y + corner_inset],
            [x + s - corner_inset, y + s - corner_inset],
            [x + corner_inset, y + s - corner_inset],
        ] {
            push_diamond(&mut self.path_buf, cx, cy, r);
        }
        let _ = self
            .path_buf
            .emit(DecorationLayer::Background, &PathStyle::filled(RUBRIC_U32));

        // Delicate chamfered octagonal filigree frame inside the corners.
        let m = s * 0.21;
        let c = s * 0.11;
        let x0 = x + m;
        let x1 = x + s - m;
        let y0 = y + m;
        let y1 = y + s - m;
        self.path_buf.clear();
        self.path_buf
            .move_to([x0 + c, y0])
            .line_to([x1 - c, y0])
            .line_to([x1, y0 + c])
            .line_to([x1, y1 - c])
            .line_to([x1 - c, y1])
            .line_to([x0 + c, y1])
            .line_to([x0, y1 - c])
            .line_to([x0, y0 + c])
            .close();
        let _ = self.path_buf.emit(
            DecorationLayer::Background,
            &PathStyle::stroked(Stroke::new(RUBRIC_FILIGREE_U32, 1.0)),
        );

        // Centered rubric drop-cap letter at legacy 0.91x plate height.
        let letter = self.slice_span(self.words[0].span);
        if !letter.is_empty() {
            let [lw, lh] = self.initial_metrics;
            let lx = snap_px(x + (s - lw) * 0.5, scale);
            let ly = snap_px(y + (s - lh) * 0.5, scale);
            let _ = emit_background_text(letter, [lx, ly], self.initial_font_px, RUBRIC_U32);
        }
    }

    fn emit_body_line(&mut self, line: Line, pitch: f32) {
        let start = line.start as usize;
        let mut end = line.end as usize;
        while end > start {
            let mut len = 0usize;
            let mut overflow = false;
            for w_idx in start..end {
                if w_idx > start {
                    if len >= MAX_LINE_BYTES {
                        overflow = true;
                        break;
                    }
                    self.line_buf[len] = b' ';
                    len += 1;
                }
                let span = self.words[w_idx].span;
                let s_start = span.start as usize;
                let s_len = span.len as usize;
                if len + s_len > MAX_LINE_BYTES || s_start + s_len > self.raw_len {
                    overflow = true;
                    break;
                }
                self.line_buf[len..len + s_len]
                    .copy_from_slice(&self.raw_text[s_start..s_start + s_len]);
                len += s_len;
            }
            if overflow || len == 0 {
                end -= 1;
                continue;
            }
            let Ok(text) = core::str::from_utf8(&self.line_buf[..len]) else {
                return;
            };
            let Ok([mw, mh]) = measure_background_text(text, BODY_FONT_PX) else {
                return;
            };
            // `line.area` is disjoint from every cut by construction; verifying `mw <= area.width`
            // and `mh <= pitch` guarantees the emitted glyph run sits strictly inside `line.area`.
            if mw <= line.area.width && mh <= pitch {
                let ty = line.area.y + (pitch - mh).max(0.0) * 0.5;
                let _ = emit_background_text(text, [line.area.x, ty], BODY_FONT_PX, INK_U32);
                return;
            }
            end -= 1;
        }
    }

    fn emit_stationery(&mut self, page: Page, vw: f32, vh: f32, scale: f32) {
        let pitch = page.pitch;
        let mut segs = [[0.0f32; 2]; MAX_ROW_SEGMENTS];

        for (col_idx, col) in page.columns.into_iter().enumerate() {
            if col.width <= 0.0 {
                continue;
            }
            let left = col_idx == 0;
            let col_x0 = col.x;
            let col_x1 = col.x + col.width;
            let cc_len = self.col_cut_counts[col_idx];
            let rule_y = snap_px(col.y - pitch * 0.5, scale);

            // Running head above the double column rule.
            let head_span = self.heads[col_idx];
            if !head_span.is_empty() {
                let [hw, hh] = self.head_metrics[col_idx];
                if hw > 0.0 && hw <= col.width {
                    let hx = if left { col_x0 } else { col_x1 - hw };
                    let hy = rule_y - pitch * 0.25 - hh;
                    let bounds = Rect::new(hx, hy, hw, hh);
                    let col_cuts = &self.col_cuts[col_idx][..cc_len];
                    if hy >= 2.0
                        && hx >= 0.0
                        && hx + hw <= vw
                        && clear_of_col_cuts(bounds, col_cuts)
                    {
                        let font_px = if left {
                            self.head_left_px
                        } else {
                            HEAD_RIGHT_PX
                        };
                        let colour = if left { RUBRIC_U32 } else { INK_U32 };
                        let head_str = self.slice_span(head_span);
                        let _ = emit_background_text(head_str, [hx, hy], font_px, colour);
                    }
                }
            }

            // Double letterpress header hairline rules (heavy ink + rubric underline).
            let rule2_y = snap_px(rule_y + 4.0, scale);
            {
                let col_cuts = &self.col_cuts[col_idx][..cc_len];
                emit_clipped_band_rule(col_x0, col_x1, rule_y, 2.0, INK_RGBA, col_cuts, scale);
                emit_clipped_band_rule(col_x0, col_x1, rule2_y, 1.0, RUBRIC_RGBA, col_cuts, scale);
            }

            // Subtle ruled baseline guides across each column row, reusing open intervals
            // across consecutive rows that share the same active-cut mask.
            let mut seg_count = 0usize;
            let mut has_prev = false;
            let mut prev_mask = 0u64;
            for r in 0..page.rows {
                let mask = self.rule_active[col_idx][r];
                if !has_prev || mask != prev_mask {
                    let col_cuts = &self.col_cuts[col_idx][..cc_len];
                    seg_count = open_segments_for_mask(
                        col_x0,
                        col_x1,
                        mask,
                        col_cuts,
                        MIN_RULE_SEGMENT_PX,
                        &mut segs,
                    );
                    prev_mask = mask;
                    has_prev = true;
                }
                let ry = snap_px(col.y + (r + 1) as f32 * pitch, scale);
                for seg in &segs[..seg_count] {
                    let sl = snap_px(seg[0], scale).max(seg[0]);
                    let sr = snap_px(seg[1], scale).min(seg[1]);
                    if sr - sl >= 1.0 {
                        let _ = emit_rect(
                            DecorationLayer::Background,
                            Rect::new(sl, ry, sr - sl, 1.0),
                            RULE_RGBA,
                        );
                    }
                }
            }

            // Margin folio ("I" / "II") below the column.
            let mid_y = col.y + col.height + pitch * 0.5;
            let [fw, fh] = self.folio_metrics[col_idx];
            if fw > 0.0 {
                let fx = if left { col_x0 } else { col_x1 - fw };
                let fy = mid_y - fh * 0.5;
                let bounds = Rect::new(fx, fy, fw, fh);
                let col_cuts = &self.col_cuts[col_idx][..cc_len];
                if fy >= 0.0 && fy + fh <= vh - 2.0 && clear_of_col_cuts(bounds, col_cuts) {
                    let _ = emit_background_text(FOLIOS[col_idx], [fx, fy], FOLIO_PX, INK_U32);
                }
            }

            // Symmetrical rubric printer's fleuron ornament beside the folio.
            let fl_w = 4.0 * pitch;
            let fl_h = pitch * 0.72;
            let spare = col.width - fl_w;
            if spare >= 2.0 * pitch {
                let fy = mid_y - fl_h * 0.5;
                let candidates = [
                    col_x0 + spare * 0.5,
                    col_x0 + if left { pitch } else { spare - pitch },
                ];
                let mut placed = None;
                {
                    let col_cuts = &self.col_cuts[col_idx][..cc_len];
                    for fx in candidates {
                        // Pad clearance by 3 px so vector AA bounds also stay strictly clear.
                        let bounds = Rect::new(fx - 3.0, fy - 3.0, fl_w + 6.0, fl_h + 6.0);
                        if fy >= 2.0 && fy + fl_h <= vh - 2.0 && clear_of_col_cuts(bounds, col_cuts)
                        {
                            placed = Some(fx);
                            break;
                        }
                    }
                }
                if let Some(fx) = placed {
                    self.emit_fleuron(fx, fy, fl_w, fl_h);
                }
            }
        }
    }

    /// Draws a symmetrical letterpress printer's fleuron ornament (central diamond star,
    /// horizontal stem rules, and three paired leaf buds on each wing) without trig.
    fn emit_fleuron(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let half_w = w * 0.5;
        let half_h = h * 0.5;

        self.path_buf.clear();
        // Central four-point printer's star (axis-aligned, diag = inner * sqrt(2)/2).
        let outer = half_h * 0.88;
        let diag = half_h * 0.28 * core::f32::consts::FRAC_1_SQRT_2;
        self.path_buf
            .move_to([cx + outer, cy])
            .line_to([cx + diag, cy + diag])
            .line_to([cx, cy + outer])
            .line_to([cx - diag, cy + diag])
            .line_to([cx - outer, cy])
            .line_to([cx - diag, cy - diag])
            .line_to([cx, cy - outer])
            .line_to([cx + diag, cy - diag])
            .close();

        // Symmetrical left & right leaf buds along the horizontal stem.
        for sign in [-1.0f32, 1.0f32] {
            let tip_x = cx + sign * (half_w * 0.92);
            push_diamond(&mut self.path_buf, tip_x, cy, half_h * 0.22);

            for (step, scale) in [(0.34f32, 0.42f32), (0.54, 0.36), (0.72, 0.28)] {
                let bx = cx + sign * (half_w * step);
                let rx = half_h * 0.45 * scale;
                let ry = half_h * 0.65 * scale;
                for v_sign in [-1.0f32, 1.0f32] {
                    let by = cy + v_sign * (half_h * 0.24);
                    self.path_buf
                        .move_to([bx - sign * rx, by])
                        .line_to([bx, by + v_sign * ry])
                        .line_to([bx + sign * rx * 1.15, by + v_sign * ry * 0.35])
                        .line_to([bx, by - v_sign * ry * 0.25])
                        .close();
                }
            }
        }
        let _ = self
            .path_buf
            .emit(DecorationLayer::Background, &PathStyle::filled(RUBRIC_U32));

        // Fine horizontal crossbar rules linking the star to both finials.
        self.path_buf.clear();
        self.path_buf
            .move_to([cx - half_w * 0.88, cy])
            .line_to([cx - half_h * 0.65, cy])
            .move_to([cx + half_h * 0.65, cy])
            .line_to([cx + half_w * 0.88, cy]);
        let _ = self.path_buf.emit(
            DecorationLayer::Background,
            &PathStyle::stroked(Stroke::new(RUBRIC_U32, 1.25)),
        );
    }
}

fn push_diamond<const N: usize>(path: &mut VectorPathBuilder<N>, cx: f32, cy: f32, r: f32) {
    path.move_to([cx + r, cy])
        .line_to([cx, cy + r])
        .line_to([cx - r, cy])
        .line_to([cx, cy - r])
        .close();
}

/// Ordering for cuts: `x0` ascending, then `x1` descending, then `y0` ascending, `y1` descending.
fn cut_after(a: Cut, b: Cut) -> bool {
    a.x0 > b.x0
        || (a.x0 == b.x0
            && (a.x1 < b.x1 || (a.x1 == b.x1 && (a.y0 > b.y0 || (a.y0 == b.y0 && a.y1 < b.y1)))))
}

/// Computes open `[left, right]` intervals across `[col_x0, col_x1]` outside the cuts
/// selected by `mask` (which are sorted by `x0`), keeping spans `>= min_w`.
fn open_segments_for_mask(
    col_x0: f32,
    col_x1: f32,
    mut mask: u64,
    col_cuts: &[Cut],
    min_w: f32,
    out: &mut [[f32; 2]; MAX_ROW_SEGMENTS],
) -> usize {
    if mask == 0 {
        if col_x1 - col_x0 >= min_w {
            out[0] = [col_x0, col_x1];
            return 1;
        }
        return 0;
    }
    let mut left = col_x0;
    let mut count = 0usize;
    while mask != 0 {
        let k = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        let cc = col_cuts[k];
        if cc.x0 - left >= min_w && count < MAX_ROW_SEGMENTS {
            out[count] = [left, cc.x0];
            count += 1;
        }
        if cc.x1 > left {
            left = cc.x1;
            if left >= col_x1 {
                return count;
            }
        }
    }
    if col_x1 - left >= min_w && count < MAX_ROW_SEGMENTS {
        out[count] = [left, col_x1];
        count += 1;
    }
    count
}

/// Emits one horizontal header rule clipped to unobstructed intervals outside `col_cuts`.
fn emit_clipped_band_rule(
    col_x0: f32,
    col_x1: f32,
    y: f32,
    height: f32,
    color: [f32; 4],
    col_cuts: &[Cut],
    scale: f32,
) {
    let bottom = y + height;
    let mut left = col_x0;
    for &cc in col_cuts {
        if cc.y0 < bottom && cc.y1 > y {
            if cc.x0 - left >= MIN_RULE_SEGMENT_PX {
                let sl = snap_px(left, scale).max(left);
                let sr = snap_px(cc.x0, scale).min(cc.x0);
                if sr - sl >= 1.0 {
                    let _ = emit_rect(
                        DecorationLayer::Background,
                        Rect::new(sl, y, sr - sl, height),
                        color,
                    );
                }
            }
            if cc.x1 > left {
                left = cc.x1;
                if left >= col_x1 {
                    return;
                }
            }
        }
    }
    if col_x1 - left >= MIN_RULE_SEGMENT_PX {
        let sl = snap_px(left, scale).max(left);
        let sr = snap_px(col_x1, scale).min(col_x1);
        if sr - sl >= 1.0 {
            let _ = emit_rect(
                DecorationLayer::Background,
                Rect::new(sl, y, sr - sl, height),
                color,
            );
        }
    }
}

fn clear_of_col_cuts(rect: Rect, col_cuts: &[Cut]) -> bool {
    let right = rect.x + rect.width;
    for &cc in col_cuts {
        if cc.x0 >= right {
            break;
        }
        if cc.intersects_rect(rect) {
            return false;
        }
    }
    true
}

fn snap_px(value: f32, scale: f32) -> f32 {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    floor(value * s + 0.5) / s
}

const fn is_ascii_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

fn trim_ascii_whitespace(bytes: &[u8], mut start: usize, mut end: usize) -> Span {
    while start < end && is_ascii_ws(bytes[start]) {
        start += 1;
    }
    while end > start && is_ascii_ws(bytes[end - 1]) {
        end -= 1;
    }
    match (u16::try_from(start), u16::try_from(end - start)) {
        (Ok(s), Ok(l)) => Span { start: s, len: l },
        _ => Span::EMPTY,
    }
}

/// Finds the first blank line (`\n\n` or `\r\n\r\n`, allowing spaces/tabs on the empty line),
/// returning `(end_of_before_block, start_of_after_block)`.
fn find_blank_line(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let mut j = i + 1;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\r') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'\n' {
                return Some((i, j + 1));
            }
        }
        i += 1;
    }
    None
}

fn is_blank_line_at(bytes: &[u8], mut pos: usize) -> bool {
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r') {
        pos += 1;
    }
    pos >= bytes.len() || bytes[pos] == b'\n'
}

static WORLD: WorldCell<LetterpressWorld> = WorldCell::new(LetterpressWorld::new());

fn step() {
    WORLD.with(|world| {
        world.sync_edition();
    });
    // Static event-driven layout: sleep completely idle until windows, display
    // layout, or bundled text assets change. Never branch on reduce_motion here.
    set_idle();
}

fn render(_output_id: u32) {
    WORLD.with(|world| {
        world.render_output();
    });
}

seeddesk_theme_sdk::export_world!(step: step, render: render);

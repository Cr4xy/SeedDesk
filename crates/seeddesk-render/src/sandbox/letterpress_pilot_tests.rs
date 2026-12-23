//! Deterministic Letterpress vertical-slice pilot tests on [`WorldVmRunner`].
//!
//! All Letterpress layout, wrapping, and editorial fixture logic lives strictly
//! in this test module; production engine code remains 100% theme-blind.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use seeddesk_appearance::appearance::theme::BundleAssetKind;
use seeddesk_scene::{
    ColorRgba, ControlAnchor, FrameEvalContext, NodeId, NodeKind, PositionedGlyph, RectF,
    ResourceId, SceneId, SceneNode, SceneTree, ShownLine, ShownTextMeta, TileCacheHint,
    Transform3D,
};

use super::*;
use crate::atlas::TextureAtlas;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::theme_bundle::PreparedBundleAsset;
use crate::{AccessibilityOverrides, RenderTier};

macro_rules! pilot_hang_guard {
    ($label:literal) => {
        seeddesk_test_seal::seal_test!();
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            $label,
            std::time::Duration::from_secs(60),
        );
    };
}

// ---------------------------------------------------------------------------
// Minimal self-contained WebAssembly v1 binary builder with exported linear
// memory and active data segments (zero external dependencies), shared with
// the other sandbox tests that need memory.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
#[repr(u8)]
pub(super) enum Wt {
    I32 = 0x7F,
    F32 = 0x7D,
}

struct WasmFuncDef {
    ty: u32,
    locals: Vec<(u32, Wt)>,
    body: Vec<u8>,
}

#[derive(Default)]
pub(super) struct PilotWasmBuilder {
    types: Vec<(Vec<Wt>, Vec<Wt>)>,
    imports: Vec<(String, String, u32)>,
    funcs: Vec<WasmFuncDef>,
    memory: Option<(u32, Option<u32>, bool)>,
    exports: Vec<(String, u8, u32)>,
    data_segments: Vec<(u32, Vec<u8>)>,
}

impl PilotWasmBuilder {
    fn add_type(&mut self, params: &[Wt], results: &[Wt]) -> u32 {
        let idx = self.types.len() as u32;
        self.types.push((params.to_vec(), results.to_vec()));
        idx
    }

    pub(super) fn import_func(&mut self, name: &str, params: &[Wt], results: &[Wt]) -> u32 {
        let ty = self.add_type(params, results);
        let idx = self.imports.len() as u32;
        self.imports
            .push((HOST_MODULE_NAME.to_owned(), name.to_owned(), ty));
        idx
    }

    pub(super) fn add_memory(&mut self, min_pages: u32, max_pages: Option<u32>, export: bool) {
        self.memory = Some((min_pages, max_pages, export));
    }

    pub(super) fn add_data(&mut self, offset: u32, bytes: &[u8]) {
        self.data_segments.push((offset, bytes.to_vec()));
    }

    pub(super) fn add_func(
        &mut self,
        params: &[Wt],
        results: &[Wt],
        locals: &[(u32, Wt)],
        body: Vec<u8>,
        export_name: Option<&str>,
    ) -> u32 {
        let ty = self.add_type(params, results);
        let idx = (self.imports.len() + self.funcs.len()) as u32;
        self.funcs.push(WasmFuncDef {
            ty,
            locals: locals.to_vec(),
            body,
        });
        if let Some(name) = export_name {
            self.exports.push((name.to_owned(), 0x00, idx));
        }
        idx
    }

    pub(super) fn finish(&self) -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

        if !self.types.is_empty() {
            let mut sec = Vec::new();
            uleb(self.types.len() as u32, &mut sec);
            for (params, results) in &self.types {
                sec.push(0x60);
                uleb(params.len() as u32, &mut sec);
                for &p in params {
                    sec.push(p as u8);
                }
                uleb(results.len() as u32, &mut sec);
                for &r in results {
                    sec.push(r as u8);
                }
            }
            push_sec(1, &sec, &mut out);
        }

        if !self.imports.is_empty() {
            let mut sec = Vec::new();
            uleb(self.imports.len() as u32, &mut sec);
            for (module, name, ty) in &self.imports {
                enc_str(module, &mut sec);
                enc_str(name, &mut sec);
                sec.push(0x00);
                uleb(*ty, &mut sec);
            }
            push_sec(2, &sec, &mut out);
        }

        if !self.funcs.is_empty() {
            let mut sec = Vec::new();
            uleb(self.funcs.len() as u32, &mut sec);
            for func in &self.funcs {
                uleb(func.ty, &mut sec);
            }
            push_sec(3, &sec, &mut out);
        }

        let mut exports = self.exports.clone();
        if let Some((min_p, max_p, export_mem)) = self.memory {
            let mut sec = Vec::new();
            uleb(1, &mut sec);
            match max_p {
                None => {
                    sec.push(0x00);
                    uleb(min_p, &mut sec);
                }
                Some(max) => {
                    sec.push(0x01);
                    uleb(min_p, &mut sec);
                    uleb(max, &mut sec);
                }
            }
            push_sec(5, &sec, &mut out);
            if export_mem {
                exports.push(("memory".to_owned(), 0x02, 0));
            }
        }

        if !exports.is_empty() {
            let mut sec = Vec::new();
            uleb(exports.len() as u32, &mut sec);
            for (name, kind, idx) in &exports {
                enc_str(name, &mut sec);
                sec.push(*kind);
                uleb(*idx, &mut sec);
            }
            push_sec(7, &sec, &mut out);
        }

        if !self.funcs.is_empty() {
            let mut sec = Vec::new();
            uleb(self.funcs.len() as u32, &mut sec);
            for func in &self.funcs {
                let mut fn_buf = Vec::new();
                uleb(func.locals.len() as u32, &mut fn_buf);
                for &(count, ty) in &func.locals {
                    uleb(count, &mut fn_buf);
                    fn_buf.push(ty as u8);
                }
                fn_buf.extend_from_slice(&func.body);
                fn_buf.push(0x0B);
                uleb(fn_buf.len() as u32, &mut sec);
                sec.extend_from_slice(&fn_buf);
            }
            push_sec(10, &sec, &mut out);
        }

        if !self.data_segments.is_empty() {
            let mut sec = Vec::new();
            uleb(self.data_segments.len() as u32, &mut sec);
            for (offset, bytes) in &self.data_segments {
                sec.push(0x00); // active memory 0
                i32_const(*offset as i32, &mut sec);
                sec.push(0x0B);
                uleb(bytes.len() as u32, &mut sec);
                sec.extend_from_slice(bytes);
            }
            push_sec(11, &sec, &mut out);
        }

        out
    }
}

fn push_sec(id: u8, payload: &[u8], out: &mut Vec<u8>) {
    out.push(id);
    uleb(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

fn enc_str(s: &str, out: &mut Vec<u8>) {
    uleb(s.len() as u32, out);
    out.extend_from_slice(s.as_bytes());
}

fn uleb(mut v: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn sleb_i32(mut v: i32, out: &mut Vec<u8>) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        let done = (v == 0 && (byte & 0x40) == 0) || (v == -1 && (byte & 0x40) != 0);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

pub(super) fn call(idx: u32, b: &mut Vec<u8>) {
    b.push(0x10);
    uleb(idx, b);
}
pub(super) fn local_get(idx: u32, b: &mut Vec<u8>) {
    b.push(0x20);
    uleb(idx, b);
}
fn local_set(idx: u32, b: &mut Vec<u8>) {
    b.push(0x21);
    uleb(idx, b);
}
pub(super) fn i32_const(v: i32, b: &mut Vec<u8>) {
    b.push(0x41);
    sleb_i32(v, b);
}
pub(super) fn f32_const(v: f32, b: &mut Vec<u8>) {
    b.push(0x43);
    b.extend_from_slice(&v.to_le_bytes());
}

const BLOCK: [u8; 2] = [0x02, 0x40];
const LOOP: [u8; 2] = [0x03, 0x40];
pub(super) const IF: [u8; 2] = [0x04, 0x40];
const ELSE: u8 = 0x05;
pub(super) const END: u8 = 0x0B;
const BR: u8 = 0x0C;
const BR_IF: u8 = 0x0D;
pub(super) const DROP: u8 = 0x1A;
const I32_LOAD: [u8; 3] = [0x28, 2, 0];
const F32_LOAD: [u8; 3] = [0x2A, 2, 0];
const I32_LOAD8_U: [u8; 3] = [0x2D, 0, 0];
pub(super) const I32_STORE: [u8; 3] = [0x36, 2, 0];
pub(super) const F32_STORE: [u8; 3] = [0x38, 2, 0];
const I32_EQZ: u8 = 0x45;
const I32_EQ: u8 = 0x46;
const I32_NE: u8 = 0x47;
const I32_LT_S: u8 = 0x48;
const I32_GT_S: u8 = 0x4A;
const I32_LE_S: u8 = 0x4C;
const I32_GE_S: u8 = 0x4E;
const F32_LT: u8 = 0x5D;
const F32_GT: u8 = 0x5E;
const F32_LE: u8 = 0x5F;
const F32_GE: u8 = 0x60;
const I32_ADD: u8 = 0x6A;
const I32_SUB: u8 = 0x6B;
const I32_MUL: u8 = 0x6C;
const F32_ADD: u8 = 0x92;
const F32_SUB: u8 = 0x93;
const F32_MUL: u8 = 0x94;
const F32_MIN: u8 = 0x96;
const F32_MAX: u8 = 0x97;

struct PilotImports {
    window_count: u32,
    window_rect: u32,
    text_asset_len: u32,
    read_text_asset: u32,
    measure_text: u32,
    emit_text: u32,
    viewport_x: u32,
    viewport_y: u32,
    next_wake: u32,
    synth: u32,
}

fn pilot_imports(b: &mut PilotWasmBuilder) -> PilotImports {
    use Wt::{F32, I32};
    PilotImports {
        window_count: b.import_func("host_window_count", &[], &[I32]),
        window_rect: b.import_func("host_window_rect", &[I32, I32], &[I32]),
        text_asset_len: b.import_func("host_text_asset_len", &[I32], &[I32]),
        read_text_asset: b.import_func("host_read_text_asset", &[I32, I32, I32, I32], &[I32]),
        measure_text: b.import_func(
            "host_measure_background_text",
            &[I32, I32, F32, I32],
            &[I32],
        ),
        emit_text: b.import_func(
            "host_emit_background_text",
            &[I32, F32, F32, F32, I32, I32, I32],
            &[I32],
        ),
        viewport_x: b.import_func("host_viewport_x", &[], &[F32]),
        viewport_y: b.import_func("host_viewport_y", &[], &[F32]),
        next_wake: b.import_func("host_set_next_wake_ms", &[I32], &[]),
        synth: b.import_func(
            "audio_play_synth",
            &[I32, F32, F32, F32, F32, F32, F32, F32],
            &[I32],
        ),
    }
}

// ---------------------------------------------------------------------------
// Letterpress vertical-slice WASM fixture & sample multi-paragraph copy.
// ---------------------------------------------------------------------------

const LETTERPRESS_TEXT: &str = concat!(
    "Lead type remembers the pressure of every hand that locked a chase and ",
    "rolled ink across the galley. Even in silence, a well-set column breathes ",
    "around whatever sits upon the desk, yielding margin without losing rhythm. ",
    "Compositors once measured every quad and en-space by touch, judging the ",
    "balance of black ink against rag cotton before the first proof left the bed.\n\n",
    "When a ledger or folio slides across the oak table, the paragraphs part ",
    "cleanly—never crowding beneath an open page, never stealing attention from ",
    "the work in focus. Once every line settles into open paper, the press rests ",
    "completely idle until something moves again. Each margin stays legible, ",
    "each measure stays deliberate, and no stray ornament crosses a living window.\n\n",
    "Broadside sheets, specimen books, and foundry proofs share this quiet craft: ",
    "measure the line, respect the margin, print strictly onto the paper beneath, ",
    "and wake only when the layout changes. Between paragraphs a deliberate band ",
    "of air lets the eye find the next opening without hunting across crowded ink, ",
    "preserving the cadence of a printed broadsheet behind an active workspace.\n\n",
    "Even when two windows shift across the desk or a tall column narrows beside ",
    "a focused sheet, the line-breaker simply queries the anonymized geometry, ",
    "measures each candidate word with deterministic font metrics, sets the new ",
    "galley onto the background layer, and returns immediately to zero-tick sleep."
);

const LETTERPRESS_FONT_PX: f32 = 18.0;
const LETTERPRESS_INK_RGBA: u32 = 0x1E1B_18CC;
const PAGE_W: f32 = 1920.0;
const PAGE_H: f32 = 1080.0;
const MARGIN_X: f32 = 64.0;
const MARGIN_Y: f32 = 56.0;
const WIN_PAD: f32 = 24.0;
const MIN_COL_W: f32 = 180.0;
const MAX_LINES: i32 = 128;

// Linear memory offsets inside the Letterpress fixture (2 pages = 128 KiB).
const MEM_LOADED: i32 = 0;
const MEM_TEXT_LEN: i32 = 4;
const MEM_LINE_COUNT: i32 = 8;
const MEM_MEASURE_W: i32 = 16;
const MEM_MEASURE_H: i32 = 20;
const MEM_WIN_SCRATCH: i32 = 32; // [32..60]: id(8), x(4), y(4), w(4), h(4), focused(4)
const MEM_LINE_TABLE: i32 = 256; // 16 bytes per line: ptr(4), len(4), x(4), y(4)
const MEM_TEXT_BUF: i32 = 4096;
const MAX_TEXT_BUF: i32 = 32_768;
const READ_CHUNK: i32 = 256;

/// Builds a real WebAssembly Letterpress vertical-slice module:
/// - `world_step`: reads bundled text asset 0 in bounded chunks via
///   `host_read_text_asset`, queries open windows via `host_window_count` +
///   `host_window_rect`, wraps paragraphs into open margins beside every open
///   window using `host_measure_background_text`, stores the page layout in
///   linear memory, and sets `WorldWakeState::Idle` (`host_set_next_wake_ms(-1)`).
/// - `world_render_output`: emits every laid-out line strictly onto
///   `DecorationLayer::Background` via `host_emit_background_text`, offset by
///   `host_viewport_x` / `host_viewport_y`.
pub(crate) fn letterpress_module() -> Vec<u8> {
    let mut b = PilotWasmBuilder::default();
    let h = pilot_imports(&mut b);
    b.add_memory(2, Some(2), true);

    // Locals for world_step:
    // i32 locals 0..=11:
    //   0: total_len / text_len
    //   1: offset / cursor
    //   2: chunk / line_count
    //   3: n_read / win_count
    //   4: wi (window loop index)
    //   5: line_start
    //   6: best_end
    //   7: scan
    //   8: cand_len
    //   9: byte_val
    //  10: entry_ptr
    //  11: tmp
    // f32 locals 12..=23:
    //  12: line_h
    //  13: line_step
    //  14: y
    //  15: slot_l
    //  16: slot_r
    //  17: wl
    //  18: wt
    //  19: wr
    //  20: wb
    //  21: left_space
    //  22: right_space
    //  23: avail_w / measured_w
    let (l_len, l_cur, l_lines, l_wcnt, l_wi, l_start, l_best, l_scan, l_clen, l_ch, l_ent, l_tmp) =
        (0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11);
    let (f_lh, f_lstep, f_y, f_sl, f_sr, f_wl, f_wt, f_wr, f_wb, f_lspace, f_rspace, f_avail) =
        (12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23);

    let mut s = Vec::new();

    // 1. Load bundled text asset 0 in bounded 256-byte chunks once.
    i32_const(MEM_LOADED, &mut s);
    s.extend(I32_LOAD);
    s.push(I32_EQZ);
    s.extend(IF);
    {
        i32_const(0, &mut s);
        call(h.text_asset_len, &mut s);
        local_set(l_len, &mut s);
        local_get(l_len, &mut s);
        i32_const(MAX_TEXT_BUF, &mut s);
        s.push(I32_GT_S);
        s.extend(IF);
        i32_const(MAX_TEXT_BUF, &mut s);
        local_set(l_len, &mut s);
        s.push(END);

        i32_const(0, &mut s);
        local_set(l_cur, &mut s);
        s.extend(BLOCK);
        s.extend(LOOP);
        {
            // if cur >= total_len { break }
            local_get(l_cur, &mut s);
            local_get(l_len, &mut s);
            s.extend([I32_GE_S, BR_IF, 1]);

            // chunk = min(READ_CHUNK, total_len - cur)
            local_get(l_len, &mut s);
            local_get(l_cur, &mut s);
            s.push(I32_SUB);
            local_set(l_tmp, &mut s);
            local_get(l_tmp, &mut s);
            i32_const(READ_CHUNK, &mut s);
            s.push(I32_GT_S);
            s.extend(IF);
            i32_const(READ_CHUNK, &mut s);
            local_set(l_tmp, &mut s);
            s.push(END);

            // n = host_read_text_asset(0, cur, MEM_TEXT_BUF + cur, chunk)
            i32_const(0, &mut s);
            local_get(l_cur, &mut s);
            i32_const(MEM_TEXT_BUF, &mut s);
            local_get(l_cur, &mut s);
            s.push(I32_ADD);
            local_get(l_tmp, &mut s);
            call(h.read_text_asset, &mut s);
            local_set(l_wcnt, &mut s);

            // if n <= 0 { break }
            local_get(l_wcnt, &mut s);
            i32_const(0, &mut s);
            s.extend([I32_LE_S, BR_IF, 1]);

            local_get(l_cur, &mut s);
            local_get(l_wcnt, &mut s);
            s.push(I32_ADD);
            local_set(l_cur, &mut s);
            s.extend([BR, 0]);
        }
        s.extend([END, END]);

        i32_const(MEM_TEXT_LEN, &mut s);
        local_get(l_cur, &mut s);
        s.extend(I32_STORE);
        i32_const(MEM_LOADED, &mut s);
        i32_const(1, &mut s);
        s.extend(I32_STORE);
    }
    s.push(END);

    // 2. Measure line height via host_measure_background_text(0, 0, FONT_PX, MEM_MEASURE_W).
    i32_const(0, &mut s);
    i32_const(0, &mut s);
    f32_const(LETTERPRESS_FONT_PX, &mut s);
    i32_const(MEM_MEASURE_W, &mut s);
    call(h.measure_text, &mut s);
    s.push(DROP);
    i32_const(MEM_MEASURE_H, &mut s);
    s.extend(F32_LOAD);
    local_set(f_lh, &mut s);
    local_get(f_lh, &mut s);
    f32_const(1.35, &mut s);
    s.push(F32_MUL);
    local_set(f_lstep, &mut s);

    // 3. Initialize cursor, y, line_count, and current open window count.
    i32_const(MEM_TEXT_LEN, &mut s);
    s.extend(I32_LOAD);
    local_set(l_len, &mut s);
    i32_const(0, &mut s);
    local_set(l_cur, &mut s);
    i32_const(0, &mut s);
    local_set(l_lines, &mut s);
    f32_const(MARGIN_Y, &mut s);
    local_set(f_y, &mut s);
    call(h.window_count, &mut s);
    local_set(l_wcnt, &mut s);

    // Outer layout loop over lines/paragraphs.
    s.extend(BLOCK);
    s.extend(LOOP);
    {
        // Stop if cursor >= text_len || line_count >= MAX_LINES || y + line_h > PAGE_H - MARGIN_Y.
        local_get(l_cur, &mut s);
        local_get(l_len, &mut s);
        s.extend([I32_GE_S, BR_IF, 1]);

        local_get(l_lines, &mut s);
        i32_const(MAX_LINES, &mut s);
        s.extend([I32_GE_S, BR_IF, 1]);

        local_get(f_y, &mut s);
        local_get(f_lh, &mut s);
        s.push(F32_ADD);
        f32_const(PAGE_H - MARGIN_Y, &mut s);
        s.extend([F32_GT, BR_IF, 1]);

        // Skip leading spaces.
        s.extend(BLOCK);
        s.extend(LOOP);
        {
            local_get(l_cur, &mut s);
            local_get(l_len, &mut s);
            s.extend([I32_GE_S, BR_IF, 1]);
            i32_const(MEM_TEXT_BUF, &mut s);
            local_get(l_cur, &mut s);
            s.push(I32_ADD);
            s.extend(I32_LOAD8_U);
            i32_const(b' ' as i32, &mut s);
            s.extend([I32_NE, BR_IF, 1]);
            local_get(l_cur, &mut s);
            i32_const(1, &mut s);
            s.push(I32_ADD);
            local_set(l_cur, &mut s);
            s.extend([BR, 0]);
        }
        s.extend([END, END]);

        local_get(l_cur, &mut s);
        local_get(l_len, &mut s);
        s.extend([I32_GE_S, BR_IF, 1]);

        // Handle explicit paragraph break '\n'.
        i32_const(MEM_TEXT_BUF, &mut s);
        local_get(l_cur, &mut s);
        s.push(I32_ADD);
        s.extend(I32_LOAD8_U);
        i32_const(b'\n' as i32, &mut s);
        s.push(I32_EQ);
        s.extend(IF);
        {
            local_get(l_cur, &mut s);
            i32_const(1, &mut s);
            s.push(I32_ADD);
            local_set(l_cur, &mut s);
            local_get(f_y, &mut s);
            local_get(f_lstep, &mut s);
            f32_const(0.65, &mut s);
            s.extend([F32_MUL, F32_ADD]);
            local_set(f_y, &mut s);
            s.extend([BR, 1]); // continue outer loop (depth 0 = if, depth 1 = loop)
        }
        s.push(END);

        // Find widest open horizontal span [slot_l, slot_r] at band [y, y + line_h].
        f32_const(MARGIN_X, &mut s);
        local_set(f_sl, &mut s);
        f32_const(PAGE_W - MARGIN_X, &mut s);
        local_set(f_sr, &mut s);
        i32_const(0, &mut s);
        local_set(l_wi, &mut s);

        s.extend(BLOCK);
        s.extend(LOOP);
        {
            local_get(l_wi, &mut s);
            local_get(l_wcnt, &mut s);
            s.extend([I32_GE_S, BR_IF, 1]);

            local_get(l_wi, &mut s);
            i32_const(MEM_WIN_SCRATCH, &mut s);
            call(h.window_rect, &mut s);
            s.push(I32_EQZ);
            s.extend(IF);
            {
                // wl = wx - WIN_PAD, wt = wy - WIN_PAD, wr = wx + ww + WIN_PAD, wb = wy + wh + WIN_PAD
                i32_const(MEM_WIN_SCRATCH + 8, &mut s);
                s.extend(F32_LOAD);
                f32_const(WIN_PAD, &mut s);
                s.push(F32_SUB);
                local_set(f_wl, &mut s);

                i32_const(MEM_WIN_SCRATCH + 12, &mut s);
                s.extend(F32_LOAD);
                f32_const(WIN_PAD, &mut s);
                s.push(F32_SUB);
                local_set(f_wt, &mut s);

                i32_const(MEM_WIN_SCRATCH + 8, &mut s);
                s.extend(F32_LOAD);
                i32_const(MEM_WIN_SCRATCH + 16, &mut s);
                s.extend(F32_LOAD);
                s.push(F32_ADD);
                f32_const(WIN_PAD, &mut s);
                s.push(F32_ADD);
                local_set(f_wr, &mut s);

                i32_const(MEM_WIN_SCRATCH + 12, &mut s);
                s.extend(F32_LOAD);
                i32_const(MEM_WIN_SCRATCH + 20, &mut s);
                s.extend(F32_LOAD);
                s.push(F32_ADD);
                f32_const(WIN_PAD, &mut s);
                s.push(F32_ADD);
                local_set(f_wb, &mut s);

                // Vertical overlap: y + line_h > wt && y < wb
                local_get(f_y, &mut s);
                local_get(f_lh, &mut s);
                s.push(F32_ADD);
                local_get(f_wt, &mut s);
                s.push(F32_GT);
                s.extend(IF);
                local_get(f_y, &mut s);
                local_get(f_wb, &mut s);
                s.push(F32_LT);
                s.extend(IF);
                // Horizontal overlap: slot_r > wl && slot_l < wr
                local_get(f_sr, &mut s);
                local_get(f_wl, &mut s);
                s.push(F32_GT);
                s.extend(IF);
                local_get(f_sl, &mut s);
                local_get(f_wr, &mut s);
                s.push(F32_LT);
                s.extend(IF);
                {
                    local_get(f_wl, &mut s);
                    local_get(f_sl, &mut s);
                    s.push(F32_SUB);
                    local_set(f_lspace, &mut s);

                    local_get(f_sr, &mut s);
                    local_get(f_wr, &mut s);
                    s.push(F32_SUB);
                    local_set(f_rspace, &mut s);

                    local_get(f_lspace, &mut s);
                    local_get(f_rspace, &mut s);
                    s.push(F32_GE);
                    s.extend(IF);
                    local_get(f_sr, &mut s);
                    local_get(f_wl, &mut s);
                    s.push(F32_MIN);
                    local_set(f_sr, &mut s);
                    s.push(ELSE);
                    local_get(f_sl, &mut s);
                    local_get(f_wr, &mut s);
                    s.push(F32_MAX);
                    local_set(f_sl, &mut s);
                    s.push(END);
                }
                s.extend([END, END, END, END]);
            }
            s.push(END);

            local_get(l_wi, &mut s);
            i32_const(1, &mut s);
            s.push(I32_ADD);
            local_set(l_wi, &mut s);
            s.extend([BR, 0]);
        }
        s.extend([END, END]);

        // avail_w = slot_r - slot_l; if < MIN_COL_W, skip vertical band.
        local_get(f_sr, &mut s);
        local_get(f_sl, &mut s);
        s.push(F32_SUB);
        local_set(f_avail, &mut s);
        local_get(f_avail, &mut s);
        f32_const(MIN_COL_W, &mut s);
        s.push(F32_LT);
        s.extend(IF);
        {
            local_get(f_y, &mut s);
            local_get(f_lstep, &mut s);
            s.push(F32_ADD);
            local_set(f_y, &mut s);
            s.extend([BR, 1]);
        }
        s.push(END);

        // Greedy word wrap into avail_w via host_measure_background_text.
        local_get(l_cur, &mut s);
        local_set(l_start, &mut s);
        local_get(l_cur, &mut s);
        local_set(l_best, &mut s);
        local_get(l_cur, &mut s);
        local_set(l_scan, &mut s);

        s.extend(BLOCK);
        s.extend(LOOP);
        {
            // Advance scan to end of next word.
            s.extend(BLOCK);
            s.extend(LOOP);
            {
                local_get(l_scan, &mut s);
                local_get(l_len, &mut s);
                s.extend([I32_GE_S, BR_IF, 1]);
                i32_const(MEM_TEXT_BUF, &mut s);
                local_get(l_scan, &mut s);
                s.push(I32_ADD);
                s.extend(I32_LOAD8_U);
                local_set(l_ch, &mut s);
                local_get(l_ch, &mut s);
                i32_const(b' ' as i32, &mut s);
                s.extend([I32_EQ, BR_IF, 1]);
                local_get(l_ch, &mut s);
                i32_const(b'\n' as i32, &mut s);
                s.extend([I32_EQ, BR_IF, 1]);
                local_get(l_scan, &mut s);
                i32_const(1, &mut s);
                s.push(I32_ADD);
                local_set(l_scan, &mut s);
                s.extend([BR, 0]);
            }
            s.extend([END, END]);

            // cand_len = scan - line_start
            local_get(l_scan, &mut s);
            local_get(l_start, &mut s);
            s.push(I32_SUB);
            local_set(l_clen, &mut s);

            // If cand_len <= 0 || cand_len > 512 { break }
            local_get(l_clen, &mut s);
            i32_const(0, &mut s);
            s.extend([I32_LE_S, BR_IF, 1]);
            local_get(l_clen, &mut s);
            i32_const(MAX_SANDBOX_TEXT_LINE_BYTES as i32, &mut s);
            s.extend([I32_GT_S, BR_IF, 1]);

            // host_measure_background_text(MEM_TEXT_BUF + line_start, cand_len, FONT_PX, MEM_MEASURE_W)
            i32_const(MEM_TEXT_BUF, &mut s);
            local_get(l_start, &mut s);
            s.push(I32_ADD);
            local_get(l_clen, &mut s);
            f32_const(LETTERPRESS_FONT_PX, &mut s);
            i32_const(MEM_MEASURE_W, &mut s);
            call(h.measure_text, &mut s);
            i32_const(0, &mut s);
            s.extend([I32_NE, BR_IF, 1]);

            // Fits if measured_w <= avail_w || best_end == line_start.
            i32_const(MEM_MEASURE_W, &mut s);
            s.extend(F32_LOAD);
            local_get(f_avail, &mut s);
            s.push(F32_LE);
            s.extend(IF);
            {
                local_get(l_scan, &mut s);
                local_set(l_best, &mut s);
            }
            s.push(ELSE);
            {
                local_get(l_best, &mut s);
                local_get(l_start, &mut s);
                s.push(I32_EQ);
                s.extend(IF);
                local_get(l_scan, &mut s);
                local_set(l_best, &mut s);
                s.push(ELSE);
                s.extend([BR, 3]); // break word wrap block (0=if, 1=else, 2=loop, 3=block)
                s.push(END);
            }
            s.push(END);

            // Continue onto next word only if scan < len && byte(scan) == ' '.
            local_get(l_scan, &mut s);
            local_get(l_len, &mut s);
            s.extend([I32_GE_S, BR_IF, 1]);
            i32_const(MEM_TEXT_BUF, &mut s);
            local_get(l_scan, &mut s);
            s.push(I32_ADD);
            s.extend(I32_LOAD8_U);
            i32_const(b' ' as i32, &mut s);
            s.extend([I32_NE, BR_IF, 1]);

            // Skip space(s) before next word.
            local_get(l_scan, &mut s);
            i32_const(1, &mut s);
            s.push(I32_ADD);
            local_set(l_scan, &mut s);
            s.extend([BR, 0]);
        }
        s.extend([END, END]);

        // Store laid-out line if best_end > line_start.
        local_get(l_best, &mut s);
        local_get(l_start, &mut s);
        s.push(I32_GT_S);
        s.extend(IF);
        {
            // entry = MEM_LINE_TABLE + line_count * 16
            i32_const(MEM_LINE_TABLE, &mut s);
            local_get(l_lines, &mut s);
            i32_const(16, &mut s);
            s.extend([I32_MUL, I32_ADD]);
            local_set(l_ent, &mut s);

            local_get(l_ent, &mut s);
            i32_const(MEM_TEXT_BUF, &mut s);
            local_get(l_start, &mut s);
            s.push(I32_ADD);
            s.extend(I32_STORE);

            local_get(l_ent, &mut s);
            i32_const(4, &mut s);
            s.push(I32_ADD);
            local_get(l_best, &mut s);
            local_get(l_start, &mut s);
            s.push(I32_SUB);
            s.extend(I32_STORE);

            local_get(l_ent, &mut s);
            i32_const(8, &mut s);
            s.push(I32_ADD);
            local_get(f_sl, &mut s);
            s.extend(F32_STORE);

            local_get(l_ent, &mut s);
            i32_const(12, &mut s);
            s.push(I32_ADD);
            local_get(f_y, &mut s);
            s.extend(F32_STORE);

            local_get(l_lines, &mut s);
            i32_const(1, &mut s);
            s.push(I32_ADD);
            local_set(l_lines, &mut s);

            local_get(l_best, &mut s);
            local_set(l_cur, &mut s);

            // Consume trailing single newline at end of wrapped line.
            local_get(l_cur, &mut s);
            local_get(l_len, &mut s);
            s.push(I32_LT_S);
            s.extend(IF);
            i32_const(MEM_TEXT_BUF, &mut s);
            local_get(l_cur, &mut s);
            s.push(I32_ADD);
            s.extend(I32_LOAD8_U);
            i32_const(b'\n' as i32, &mut s);
            s.push(I32_EQ);
            s.extend(IF);
            local_get(l_cur, &mut s);
            i32_const(1, &mut s);
            s.push(I32_ADD);
            local_set(l_cur, &mut s);
            s.extend([END, END]);

            local_get(f_y, &mut s);
            local_get(f_lstep, &mut s);
            s.push(F32_ADD);
            local_set(f_y, &mut s);
        }
        s.push(ELSE);
        {
            local_get(l_cur, &mut s);
            i32_const(1, &mut s);
            s.push(I32_ADD);
            local_set(l_cur, &mut s);
        }
        s.push(END);

        s.extend([BR, 0]);
    }
    s.extend([END, END]);

    i32_const(MEM_LINE_COUNT, &mut s);
    local_get(l_lines, &mut s);
    s.extend(I32_STORE);

    // Zero-idle sleep: request no timer until an event or window move arrives.
    i32_const(-1, &mut s);
    call(h.next_wake, &mut s);

    b.add_func(
        &[],
        &[],
        &[(12, Wt::I32), (12, Wt::F32)],
        s,
        Some("world_step"),
    );

    // world_render_output(output_id: i32)
    // Locals: 0=output_id, 1=i, 2=count, 3=entry, 4=vx(f32), 5=vy(f32)
    let mut r = Vec::new();
    call(h.viewport_x, &mut r);
    local_set(4, &mut r);
    call(h.viewport_y, &mut r);
    local_set(5, &mut r);
    i32_const(MEM_LINE_COUNT, &mut r);
    r.extend(I32_LOAD);
    local_set(2, &mut r);
    i32_const(0, &mut r);
    local_set(1, &mut r);

    r.extend(BLOCK);
    r.extend(LOOP);
    {
        local_get(1, &mut r);
        local_get(2, &mut r);
        r.extend([I32_GE_S, BR_IF, 1]);

        i32_const(MEM_LINE_TABLE, &mut r);
        local_get(1, &mut r);
        i32_const(16, &mut r);
        r.extend([I32_MUL, I32_ADD]);
        local_set(3, &mut r);

        // host_emit_background_text(Background, lx - vx, ly - vy, font_px, rgba, ptr, len)
        i32_const(DecorationLayer::Background as i32, &mut r);
        local_get(3, &mut r);
        i32_const(8, &mut r);
        r.push(I32_ADD);
        r.extend(F32_LOAD);
        local_get(4, &mut r);
        r.push(F32_SUB);

        local_get(3, &mut r);
        i32_const(12, &mut r);
        r.push(I32_ADD);
        r.extend(F32_LOAD);
        local_get(5, &mut r);
        r.push(F32_SUB);

        f32_const(LETTERPRESS_FONT_PX, &mut r);
        i32_const(LETTERPRESS_INK_RGBA as i32, &mut r);

        local_get(3, &mut r);
        r.extend(I32_LOAD);
        local_get(3, &mut r);
        i32_const(4, &mut r);
        r.push(I32_ADD);
        r.extend(I32_LOAD);

        call(h.emit_text, &mut r);
        r.push(DROP);

        local_get(1, &mut r);
        i32_const(1, &mut r);
        r.push(I32_ADD);
        local_set(1, &mut r);
        r.extend([BR, 0]);
    }
    r.extend([END, END]);

    b.add_func(
        &[Wt::I32],
        &[],
        &[(3, Wt::I32), (2, Wt::F32)],
        r,
        Some("world_render_output"),
    );

    b.finish()
}

fn permissive_geometry() -> WorldPolicy {
    WorldPolicy {
        pointer_withheld: false,
        allow_window_geometry: true,
        audio_enabled: true,
        ..WorldPolicy::default()
    }
}

fn output_request(x: f32) -> WorldRenderRequest {
    WorldRenderRequest {
        viewport: RectF::new(x, 0.0, PAGE_W, PAGE_H),
        scale_factor: 1.0,
        protected: HostProtectedZones::default(),
    }
}

fn build_letterpress_factory(
    activation: WorldActivationPolicy,
    allowed_layers: Vec<DecorationLayer>,
) -> WorldVmFactory {
    let config = ThemeSandboxConfig {
        max_fuel_per_frame: DEFAULT_FRAME_FUEL,
        allowed_layers,
        ..ThemeSandboxConfig::default()
    };
    let sandbox = ThemeSandboxFactory::new(&letterpress_module(), config).unwrap();
    let prepared = vec![PreparedBundleAsset {
        id: "folio.copy".to_owned(),
        resource_id: ResourceId(1),
        kind: BundleAssetKind::Text,
        bytes_len: LETTERPRESS_TEXT.len() as u64,
        decoded_rgba: None,
        text: Some(LETTERPRESS_TEXT.to_owned()),
    }];
    WorldVmFactory::new(&sandbox, EventModes::default())
        .unwrap()
        .unwrap()
        .with_prepared_text_assets(&prepared)
        .unwrap()
        .with_activation_policy(activation)
}

fn padded_rect(win: AnonymizedWindowRect) -> RectF {
    RectF::new(
        win.rect[0] - WIN_PAD,
        win.rect[1] - WIN_PAD,
        win.rect[2] + WIN_PAD * 2.0,
        win.rect[3] + WIN_PAD * 2.0,
    )
}

#[test]
fn letterpress_vertical_slice_reflows_multi_paragraph_text_around_windows() {
    pilot_hang_guard!("letterpress vertical slice");
    assert!(
        super::text_decor::default_font_is_sfnt(),
        "expected compiled-in DejaVuSans SFNT metrics to parse cleanly"
    );
    let wide = super::text_decor::measure_background_text("WWWW", 18.0).unwrap();
    let narrow = super::text_decor::measure_background_text("iiii", 18.0).unwrap();
    assert!(
        wide.width > narrow.width * 2.0,
        "proportional SFNT advances expected: wide={} narrow={}",
        wide.width,
        narrow.width
    );

    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(permissive_geometry());
    runner.install(Some(build_letterpress_factory(
        WorldActivationPolicy::default(),
        DecorationLayer::ALL.to_vec(),
    )));

    // Place a focused window on the left half of the desk.
    let left_win = AnonymizedWindowRect {
        id: 101,
        rect: [40.0, 120.0, 760.0, 620.0],
        focused: true,
    };
    assert!(runner.set_window_rects(&[left_win]));
    runner.advance(0.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();

    assert!(
        !runner.is_quarantined(),
        "quarantined: {:?}",
        runner.quarantine_reason()
    );
    let snap1 = runner
        .latest_snapshot(1)
        .expect("expected initial snapshot");
    assert!(
        snap1.decorations.len() >= 10,
        "expected multi-paragraph wrapped lines, got {}",
        snap1.decorations.len()
    );
    assert!(
        snap1.fuel_used > 0 && snap1.fuel_used < DEFAULT_FRAME_FUEL,
        "unexpected render fuel: {}",
        snap1.fuel_used
    );

    let left_avoid = padded_rect(left_win);
    let mut lines_beside_left = 0usize;
    let mut total_glyphs = 0usize;
    for dec in &snap1.decorations {
        assert_eq!(dec.layer, DecorationLayer::Background);
        assert!(dec.node.id.0 >= SANDBOX_NODE_ID_BASE);
        assert!(dec.node.shown_text.is_none());
        assert!(dec.node.control_anchor.is_none());
        match &dec.node.kind {
            NodeKind::GlyphRun {
                bounds,
                origin,
                color,
                font_id,
                font_size_px,
                glyphs,
                shown_line,
            } => {
                assert!(shown_line.is_none());
                assert!(*font_id != 0);
                assert_eq!(*font_size_px, LETTERPRESS_FONT_PX);
                assert_eq!(
                    *color,
                    super::text_decor::unpack_rgba_u32(LETTERPRESS_INK_RGBA)
                );
                assert!(!glyphs.is_empty());
                assert!(origin[0] == bounds.x && origin[1] > bounds.y);
                assert!(
                    bounds.intersect(left_avoid).is_none(),
                    "line {bounds:?} overlapped padded left window {left_avoid:?}"
                );
                if bounds.y >= left_avoid.y && bounds.y < left_avoid.bottom() {
                    assert!(
                        bounds.x >= left_avoid.right() - 0.5,
                        "expected line beside left window to flow right: {bounds:?}"
                    );
                    lines_beside_left += 1;
                }
                total_glyphs += glyphs.len();
            }
            other => panic!("expected Background GlyphRun, got {other:?}"),
        }
    }
    assert!(
        lines_beside_left >= 5,
        "expected wrapped lines flowing beside left window, got {lines_beside_left}"
    );
    assert!(
        total_glyphs >= 300,
        "expected full multi-paragraph glyphs, got {total_glyphs}"
    );

    // Move the window to the right half; text must reflow into the left open space.
    let right_win = AnonymizedWindowRect {
        id: 101,
        rect: [1080.0, 140.0, 780.0, 620.0],
        focused: true,
    };
    assert!(runner.set_window_rects(&[right_win]));
    runner.advance(16.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();

    let snap2 = runner
        .latest_snapshot(1)
        .expect("expected reflowed snapshot");
    assert_eq!(snap2.step_seq, 2);
    let right_avoid = padded_rect(right_win);
    let mut lines_beside_right = 0usize;
    for dec in &snap2.decorations {
        let bounds = dec.node.kind.local_bounds().unwrap();
        assert!(
            bounds.intersect(right_avoid).is_none(),
            "reflowed line {bounds:?} overlapped padded right window {right_avoid:?}"
        );
        if bounds.y >= right_avoid.y && bounds.y < right_avoid.bottom() {
            assert!(
                bounds.right() <= right_avoid.x + 0.5,
                "expected reflowed line to sit left of right window: {bounds:?}"
            );
            lines_beside_right += 1;
        }
    }
    assert!(
        lines_beside_right >= 5,
        "expected reflowed lines beside right window, got {lines_beside_right}"
    );
}

#[test]
fn letterpress_zero_idle_sleep_executes_zero_ticks_until_window_moves() {
    pilot_hang_guard!("letterpress zero-idle sleep");
    let runner = WorldVmRunner::spawn().unwrap();
    let wakes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&wakes);
    runner.set_waker(Some(Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    })));
    runner.set_policy(permissive_geometry());
    runner.install(Some(build_letterpress_factory(
        WorldActivationPolicy::default(),
        DecorationLayer::ALL.to_vec(),
    )));

    let win = AnonymizedWindowRect {
        id: 7,
        rect: [200.0, 140.0, 700.0, 520.0],
        focused: true,
    };
    assert!(runner.set_window_rects(&[win]));
    runner.advance(0.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();

    assert_eq!(runner.wake_state(0.0), WorldWakeState::Idle);
    let settled_calls = runner.call_counts();
    assert_eq!(
        settled_calls,
        WorldVmCalls {
            steps: 1,
            renders: 1
        }
    );
    let settled_wakes = wakes.load(Ordering::SeqCst);

    // Repeating identical window rects triggers zero wakeups.
    assert!(!runner.set_window_rects(&[win]));
    assert_eq!(runner.wake_state(100.0), WorldWakeState::Idle);

    // Arbitrary elapsed time (24 hours across 5,000 frames) runs 0 WASM ticks.
    let mut now = 0.0;
    for _ in 0..5_000 {
        now += 17_280.0;
        runner.advance(now);
        runner.request_output_render(1, output_request(0.0));
        assert_eq!(runner.wake_state(now), WorldWakeState::Idle);
    }
    runner.wait_idle();
    assert_eq!(runner.call_counts(), settled_calls);
    assert_eq!(wakes.load(Ordering::SeqCst), settled_wakes);

    // Moving the window wakes the world for exactly one layout step, then returns to Idle.
    let moved = AnonymizedWindowRect {
        rect: [960.0, 140.0, 700.0, 520.0],
        ..win
    };
    assert!(runner.set_window_rects(&[moved]));
    assert_eq!(runner.wake_state(now), WorldWakeState::Immediate);
    runner.advance(now);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert_eq!(
        runner.call_counts(),
        WorldVmCalls {
            steps: 2,
            renders: 2
        }
    );
    assert_eq!(runner.wake_state(now + 10_000.0), WorldWakeState::Idle);
}

#[test]
fn background_text_anti_spoof_blocks_non_background_layers_and_step_phase() {
    pilot_hang_guard!("background text anti-spoof");
    // 1. Host-call enforcement: calling host_emit_background_text during
    //    world_step or on WindowChromeDecoration/AmbientForeground/invalid layer
    //    returns negative error codes and emits zero nodes.
    let mut b = PilotWasmBuilder::default();
    let h = pilot_imports(&mut b);
    b.add_memory(1, Some(1), true);
    b.add_data(64, b"Spoof attempt");

    // world_step tries to emit on Background -> must fail with HOST_ERR_WRONG_PHASE (-2).
    let mut step = Vec::new();
    i32_const(0, &mut step);
    i32_const(DecorationLayer::Background as i32, &mut step);
    f32_const(10.0, &mut step);
    f32_const(10.0, &mut step);
    f32_const(16.0, &mut step);
    i32_const(0xFFFF_FFFFu32 as i32, &mut step);
    i32_const(64, &mut step);
    i32_const(13, &mut step);
    call(h.emit_text, &mut step);
    step.extend(I32_STORE);
    b.add_func(&[], &[], &[], step, Some("world_step"));

    // world_render_output tries WindowChromeDecoration, AmbientForeground, bogus layer 9,
    // and verifies every single one returns negative and emits 0 nodes.
    // If all 4 error codes match expected negative values, emits one Background line "OK".
    b.add_data(128, b"OK");
    let mut render = Vec::new();
    // local 0 = output_id; locals 1..=3 = return codes
    for (slot, layer) in [
        (1u32, DecorationLayer::WindowChromeDecoration as i32),
        (2u32, DecorationLayer::AmbientForeground as i32),
        (3u32, 99),
    ] {
        i32_const(layer, &mut render);
        f32_const(10.0, &mut render);
        f32_const(10.0, &mut render);
        f32_const(16.0, &mut render);
        i32_const(0xFFFF_FFFFu32 as i32, &mut render);
        i32_const(64, &mut render);
        i32_const(13, &mut render);
        call(h.emit_text, &mut render);
        local_set(slot, &mut render);
    }
    // Check: mem[0] == HOST_ERR_WRONG_PHASE && l1 == l2 == l3 == HOST_ERR_FORBIDDEN
    i32_const(0, &mut render);
    render.extend(I32_LOAD);
    i32_const(HOST_ERR_WRONG_PHASE, &mut render);
    render.push(I32_EQ);
    render.extend(IF);
    local_get(1, &mut render);
    i32_const(HOST_ERR_FORBIDDEN, &mut render);
    render.push(I32_EQ);
    render.extend(IF);
    local_get(2, &mut render);
    i32_const(HOST_ERR_FORBIDDEN, &mut render);
    render.push(I32_EQ);
    render.extend(IF);
    local_get(3, &mut render);
    i32_const(HOST_ERR_FORBIDDEN, &mut render);
    render.push(I32_EQ);
    render.extend(IF);
    {
        i32_const(DecorationLayer::Background as i32, &mut render);
        f32_const(20.0, &mut render);
        f32_const(20.0, &mut render);
        f32_const(16.0, &mut render);
        i32_const(0xFFFF_FFFFu32 as i32, &mut render);
        i32_const(128, &mut render);
        i32_const(2, &mut render);
        call(h.emit_text, &mut render);
        render.push(DROP);
    }
    render.extend([END, END, END, END]);

    b.add_func(
        &[Wt::I32],
        &[],
        &[(3, Wt::I32)],
        render,
        Some("world_render_output"),
    );

    let wasm = b.finish();
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(permissive_geometry());
    let sb = ThemeSandboxFactory::new(&wasm, ThemeSandboxConfig::default()).unwrap();
    let fac = WorldVmFactory::new(&sb, EventModes::default())
        .unwrap()
        .unwrap();
    runner.install(Some(fac));
    runner.advance(0.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert!(!runner.is_quarantined());
    let snap = runner.latest_snapshot(1).unwrap();
    assert_eq!(
        snap.decorations.len(),
        1,
        "only the Background verification line may be emitted"
    );
    assert_eq!(snap.decorations[0].layer, DecorationLayer::Background);

    // When Background is excluded from allowed_layers, even Background text emits 0 nodes.
    let no_bg = ThemeSandboxConfig {
        allowed_layers: vec![DecorationLayer::AmbientForeground],
        ..ThemeSandboxConfig::default()
    };
    let sb_no_bg = ThemeSandboxFactory::new(&wasm, no_bg).unwrap();
    let fac_no_bg = WorldVmFactory::new(&sb_no_bg, EventModes::default())
        .unwrap()
        .unwrap();
    runner.install(Some(fac_no_bg));
    runner.advance(1.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    let snap_no_bg = runner.latest_snapshot(1).unwrap();
    assert!(snap_no_bg.decorations.is_empty());

    // 2. Direct anti_spoof::sanitize_decorations enforcement across all layers.
    let id = |n: u64| NodeId(SANDBOX_NODE_ID_BASE + n);
    let glyph = PositionedGlyph {
        glyph_id: 36,
        x: 0.0,
        y: 0.0,
        advance: 10.0,
    };
    let make_run = |n: u64, glyphs: Vec<PositionedGlyph>, shown_line: Option<ShownLine>| {
        SceneNode::new(
            id(n),
            NodeKind::GlyphRun {
                bounds: RectF::new(10.0, 10.0, 40.0, 20.0),
                origin: [10.0, 26.0],
                color: ColorRgba::WHITE,
                font_id: 1,
                font_size_px: 16.0,
                glyphs,
                shown_line,
            },
        )
    };

    let mut with_shown_text = make_run(4, vec![glyph], None);
    with_shown_text.shown_text = Some(ShownTextMeta {
        node: id(4),
        text: "Spoof".to_owned(),
        language: None,
    });
    let mut with_anchor = make_run(5, vec![glyph], None);
    with_anchor.control_anchor = Some(ControlAnchor {
        node: id(5),
        role: "push button".to_owned(),
        name: "Fake".to_owned(),
        bounds: RectF::new(10.0, 10.0, 40.0, 20.0),
    });

    let injected = vec![
        // Forbidden: GlyphRun on WindowChromeDecoration
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::WindowChromeDecoration,
            parent_id: None,
            node: make_run(0, vec![glyph], None),
        },
        // Forbidden: GlyphRun on AmbientForeground
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::AmbientForeground,
            parent_id: None,
            node: make_run(1, vec![glyph], None),
        },
        // Forbidden: Background GlyphRun carrying host ShownLine metadata
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: make_run(
                2,
                vec![glyph],
                Some(ShownLine {
                    text: "Approve?".to_owned(),
                    baseline: 26.0,
                    bounds: RectF::new(10.0, 10.0, 40.0, 20.0),
                    language: None,
                }),
            ),
        },
        // Forbidden: empty Background GlyphRun (metadata-only pattern)
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: make_run(3, Vec::new(), None),
        },
        // Forbidden: Background GlyphRun with ShownTextMeta
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: with_shown_text,
        },
        // Forbidden: Background GlyphRun with ControlAnchor
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: with_anchor,
        },
        // Forbidden: ControlAnchorNode on Background
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                id(6),
                NodeKind::ControlAnchorNode {
                    control_id: "spoof".to_owned(),
                    role: "push button".to_owned(),
                    name: "Approve".to_owned(),
                    bounds: RectF::new(10.0, 10.0, 40.0, 20.0),
                    source: None,
                },
            ),
        },
        // Allowed: clean Background GlyphRun with real glyph and zero metadata
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: make_run(7, vec![glyph], None),
        },
    ];

    let (kept, stats) = sanitize_decorations(
        injected,
        &DecorationLayer::ALL,
        &HostProtectedZones::default(),
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
        [PAGE_W, PAGE_H],
    );
    assert_eq!(stats.stripped_forbidden_kind, 7);
    assert_eq!(stats.kept, 1);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].node.id, id(7));
    assert_eq!(kept[0].layer, DecorationLayer::Background);
}

#[test]
fn window_geometry_privacy_enforces_opt_in_host_card_and_exclusive_lock() {
    pilot_hang_guard!("window geometry privacy");
    // Probe module: in world_step records host_window_count() and
    // host_window_rect(0, 64) return code; in world_render_output emits one
    // Background text line per reported window, plus an "F" marker if
    // host_window_rect(0, 64) returned HOST_ERR_FORBIDDEN.
    let mut b = PilotWasmBuilder::default();
    let h = pilot_imports(&mut b);
    b.add_memory(1, Some(1), true);
    b.add_data(128, b"W");
    b.add_data(132, b"F");

    let mut step = Vec::new();
    i32_const(0, &mut step);
    call(h.window_count, &mut step);
    step.extend(I32_STORE);
    i32_const(4, &mut step);
    i32_const(0, &mut step);
    i32_const(64, &mut step);
    call(h.window_rect, &mut step);
    step.extend(I32_STORE);
    b.add_func(&[], &[], &[], step, Some("world_step"));

    let mut render = Vec::new();
    // Emit one "W" per observed window at x = 20 + i*20, y = 20 (or x from rect[0] for i=0).
    i32_const(0, &mut render);
    local_set(1, &mut render); // i
    i32_const(0, &mut render);
    render.extend(I32_LOAD);
    local_set(2, &mut render); // count
    render.extend(BLOCK);
    render.extend(LOOP);
    {
        local_get(1, &mut render);
        local_get(2, &mut render);
        render.extend([I32_GE_S, BR_IF, 1]);

        // Offset x by window 0's x if index == 0 to prove decoded rect payload.
        f32_const(20.0, &mut render);
        local_set(3, &mut render);
        local_get(1, &mut render);
        render.push(I32_EQZ);
        render.extend(IF);
        local_get(3, &mut render);
        i32_const(64 + 8, &mut render);
        render.extend(F32_LOAD);
        render.push(F32_ADD);
        local_set(3, &mut render);
        render.push(END);

        i32_const(DecorationLayer::Background as i32, &mut render);
        local_get(3, &mut render);
        f32_const(20.0, &mut render);
        f32_const(16.0, &mut render);
        i32_const(0xFFFF_FFFFu32 as i32, &mut render);
        i32_const(128, &mut render);
        i32_const(1, &mut render);
        call(h.emit_text, &mut render);
        render.push(DROP);

        local_get(1, &mut render);
        i32_const(1, &mut render);
        render.push(I32_ADD);
        local_set(1, &mut render);
        render.extend([BR, 0]);
    }
    render.extend([END, END]);

    // If host_window_rect returned HOST_ERR_FORBIDDEN, emit one marker at y = 100.
    i32_const(4, &mut render);
    render.extend(I32_LOAD);
    i32_const(HOST_ERR_FORBIDDEN, &mut render);
    render.push(I32_EQ);
    render.extend(IF);
    {
        i32_const(DecorationLayer::Background as i32, &mut render);
        f32_const(20.0, &mut render);
        f32_const(100.0, &mut render);
        f32_const(16.0, &mut render);
        i32_const(0xFFFF_FFFFu32 as i32, &mut render);
        i32_const(132, &mut render);
        i32_const(1, &mut render);
        call(h.emit_text, &mut render);
        render.push(DROP);
    }
    render.push(END);

    b.add_func(
        &[Wt::I32],
        &[],
        &[(2, Wt::I32), (1, Wt::F32)],
        render,
        Some("world_render_output"),
    );

    let wasm = b.finish();
    let runner = WorldVmRunner::spawn().unwrap();
    let sb = ThemeSandboxFactory::new(&wasm, ThemeSandboxConfig::default()).unwrap();
    runner.install(Some(
        WorldVmFactory::new(&sb, EventModes::default())
            .unwrap()
            .unwrap(),
    ));

    // Default policy has allow_window_geometry = false.
    let win = AnonymizedWindowRect {
        id: 42,
        rect: [150.0, 80.0, 500.0, 400.0],
        focused: true,
    };
    assert!(!runner.set_window_rects(&[win]));
    runner.advance(0.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    let snap_denied = runner.latest_snapshot(1).unwrap();
    // 0 windows + 1 forbidden marker at y = 100.
    assert_eq!(snap_denied.decorations.len(), 1);
    assert_eq!(
        snap_denied.decorations[0]
            .node
            .kind
            .local_bounds()
            .unwrap()
            .y,
        100.0
    );

    // Changing rects while allow_window_geometry = false triggers 0 steps.
    let calls_before = runner.call_counts();
    assert!(!runner.set_window_rects(&[AnonymizedWindowRect {
        id: 43,
        rect: [300.0, 80.0, 500.0, 400.0],
        focused: false,
    }]));
    assert_eq!(runner.wake_state(10.0), WorldWakeState::Idle);
    runner.advance(10.0);
    runner.wait_idle();
    assert_eq!(runner.call_counts(), calls_before);

    // Enable allow_window_geometry: invalid rects filtered and count capped at MAX_SANDBOX_WINDOWS.
    runner.set_policy(permissive_geometry());
    let mut many = vec![
        AnonymizedWindowRect {
            id: 999,
            rect: [f32::NAN, 0.0, 100.0, 100.0],
            focused: false,
        },
        AnonymizedWindowRect {
            id: 998,
            rect: [0.0, 0.0, -5.0, 100.0],
            focused: false,
        },
    ];
    for idx in 0..(MAX_SANDBOX_WINDOWS + 10) {
        many.push(AnonymizedWindowRect {
            id: idx as u64 + 1,
            rect: [150.0, 80.0, 400.0, 300.0],
            focused: idx == 0,
        });
    }
    assert!(runner.set_window_rects(&many));
    runner.advance(20.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    let snap_allowed = runner.latest_snapshot(1).unwrap();
    assert_eq!(snap_allowed.decorations.len(), MAX_SANDBOX_WINDOWS);
    assert_eq!(
        snap_allowed.decorations[0]
            .node
            .kind
            .local_bounds()
            .unwrap()
            .x,
        170.0, // 20.0 + rect[0] (150.0)
    );

    // host_card_shown hides all windows and clears snapshots immediately.
    runner.set_policy(WorldPolicy {
        host_card_shown: true,
        ..permissive_geometry()
    });
    assert!(runner.latest_snapshot(1).is_none());
    assert!(!runner.set_window_rects(&[win]));
    runner.advance(30.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    let snap_card = runner.latest_snapshot(1).unwrap();
    assert_eq!(snap_card.decorations.len(), 1);
    assert_eq!(
        snap_card.decorations[0].node.kind.local_bounds().unwrap().y,
        100.0
    );

    // Clear host_card_shown, then activate ExclusiveLock: hides windows, clears snapshots, 0 ticks.
    runner.set_policy(permissive_geometry());
    runner.advance(40.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert!(runner.latest_snapshot(1).is_some());

    let locked_calls = runner.call_counts();
    runner.set_policy(WorldPolicy {
        plane_policy: SandboxPlanePolicy::ExclusiveLock,
        ..permissive_geometry()
    });
    assert!(runner.latest_snapshot(1).is_none());
    assert_eq!(runner.wake_state(50.0), WorldWakeState::Idle);
    assert!(!runner.set_window_rects(&[AnonymizedWindowRect {
        id: 77,
        rect: [10.0, 10.0, 200.0, 200.0],
        focused: true,
    }]));
    runner.advance(50.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert_eq!(runner.call_counts(), locked_calls);
    assert!(runner.latest_snapshot(1).is_none());
}

#[test]
fn world_activation_policy_controls_accessibility_pause_and_resume() {
    pilot_hang_guard!("world activation policy");
    let defaults = WorldActivationPolicy::default();
    assert!(!defaults.pause_when_screen_effects_off);
    assert!(!defaults.pause_when_reduce_motion);
    assert!(defaults.pause_when_high_contrast);

    let win = AnonymizedWindowRect {
        id: 1,
        rect: [80.0, 120.0, 600.0, 500.0],
        focused: true,
    };

    // 1. pause_when_screen_effects_off = false keeps running under screen_effects_off
    //    (preserving THEMING.md's rule for themes that do not opt into pausing).
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(permissive_geometry());
    runner.install(Some(build_letterpress_factory(
        WorldActivationPolicy::default(),
        DecorationLayer::ALL.to_vec(),
    )));
    runner.set_window_rects(&[win]);
    runner.advance(0.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    let baseline_lines = runner.latest_snapshot(1).unwrap().decorations.len();
    assert!(baseline_lines >= 10);

    let effects_off_running = WorldPolicy {
        accessibility: AccessibilityOverrides {
            screen_effects_off: true,
            ..AccessibilityOverrides::default()
        },
        ..permissive_geometry()
    };
    runner.set_policy(effects_off_running);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    let still_drawn = runner.latest_snapshot(1).unwrap();
    assert_eq!(still_drawn.decorations.len(), baseline_lines);

    // Moving a window while screen_effects_off = true still steps the world.
    assert!(runner.set_window_rects(&[AnonymizedWindowRect {
        rect: [1000.0, 120.0, 600.0, 500.0],
        ..win
    }]));
    runner.advance(16.0);
    runner.wait_idle();
    assert_eq!(runner.call_counts().steps, 2);

    // 2. pause_when_screen_effects_off = true (both via WorldPolicy::activation
    //    and via WorldVmFactory::with_activation_policy) pauses stepping,
    //    clears cached snapshots & audio, and resumes cleanly when turned off.
    for via_factory in [false, true] {
        let opt_in = WorldActivationPolicy {
            pause_when_screen_effects_off: true,
            ..WorldActivationPolicy::default()
        };
        let runner = WorldVmRunner::spawn().unwrap();
        let active_policy = WorldPolicy {
            activation: if via_factory {
                WorldActivationPolicy::default()
            } else {
                opt_in
            },
            ..permissive_geometry()
        };
        runner.set_policy(active_policy);
        runner.install(Some(build_letterpress_factory(
            if via_factory {
                opt_in
            } else {
                WorldActivationPolicy::default()
            },
            DecorationLayer::ALL.to_vec(),
        )));
        runner.set_window_rects(&[win]);
        runner.advance(0.0);
        runner.request_output_render(1, output_request(0.0));
        runner.wait_idle();
        assert_eq!(
            runner.latest_snapshot(1).unwrap().decorations.len(),
            baseline_lines
        );
        let calls_before_pause = runner.call_counts();

        // Pause when screen_effects_off turns on.
        runner.set_policy(WorldPolicy {
            accessibility: AccessibilityOverrides {
                screen_effects_off: true,
                ..AccessibilityOverrides::default()
            },
            ..active_policy
        });
        assert!(runner.latest_snapshot(1).is_none());
        assert_eq!(runner.wake_state(100.0), WorldWakeState::Idle);
        runner.advance(100.0);
        runner.request_output_render(1, output_request(0.0));
        runner.wait_idle();
        assert_eq!(runner.call_counts(), calls_before_pause);
        assert!(runner.latest_snapshot(1).is_none());

        // Resume cleanly when screen_effects_off turns back off.
        runner.set_policy(active_policy);
        runner.advance(200.0);
        runner.request_output_render(1, output_request(0.0));
        runner.wait_idle();
        let resumed = runner
            .latest_snapshot(1)
            .expect("expected resumed snapshot");
        assert_eq!(resumed.decorations.len(), baseline_lines);
    }

    // 3. pause_when_reduce_motion = true pauses and resumes cleanly; audio is cleared too.
    let mut audio_mod = PilotWasmBuilder::default();
    let ah = pilot_imports(&mut audio_mod);
    audio_mod.add_memory(1, Some(1), true);
    audio_mod.add_data(0, b"Note");
    let mut a_step = Vec::new();
    i32_const(SynthWaveform::Sine as i32, &mut a_step);
    for v in [440.0f32, 200.0, 0.2, 2.0, 100.0, 0.5, 0.0] {
        f32_const(v, &mut a_step);
    }
    call(ah.synth, &mut a_step);
    a_step.push(DROP);
    audio_mod.add_func(&[], &[], &[], a_step, Some("world_step"));
    let mut a_render = Vec::new();
    i32_const(DecorationLayer::Background as i32, &mut a_render);
    f32_const(10.0, &mut a_render);
    f32_const(10.0, &mut a_render);
    f32_const(16.0, &mut a_render);
    i32_const(0xFFFF_FFFFu32 as i32, &mut a_render);
    i32_const(0, &mut a_render);
    i32_const(4, &mut a_render);
    call(ah.emit_text, &mut a_render);
    a_render.push(DROP);
    audio_mod.add_func(&[Wt::I32], &[], &[], a_render, Some("world_render_output"));

    let audio_runner = WorldVmRunner::spawn().unwrap();
    let pause_rm = WorldPolicy {
        activation: WorldActivationPolicy {
            pause_when_reduce_motion: true,
            pause_when_high_contrast: false, // High contrast stays unbreakable regardless.
            ..WorldActivationPolicy::default()
        },
        ..permissive_geometry()
    };
    audio_runner.set_policy(pause_rm);
    let sb = ThemeSandboxFactory::new(&audio_mod.finish(), ThemeSandboxConfig::default()).unwrap();
    audio_runner.install(Some(
        WorldVmFactory::new(&sb, EventModes::default())
            .unwrap()
            .unwrap(),
    ));
    audio_runner.advance(0.0);
    audio_runner.request_output_render(1, output_request(0.0));
    audio_runner.wait_idle();
    assert!(audio_runner.latest_snapshot(1).is_some());

    // Turning on reduce_motion pauses stepping and clears snapshot + queued audio.
    let rm_calls = audio_runner.call_counts();
    audio_runner.set_policy(WorldPolicy {
        accessibility: AccessibilityOverrides {
            reduce_motion: true,
            ..AccessibilityOverrides::default()
        },
        ..pause_rm
    });
    assert!(audio_runner.latest_snapshot(1).is_none());
    assert!(audio_runner.drain_audio_commands().is_empty());
    assert_eq!(audio_runner.wake_state(50.0), WorldWakeState::Idle);
    audio_runner.advance(50.0);
    audio_runner.request_output_render(1, output_request(0.0));
    audio_runner.wait_idle();
    assert_eq!(audio_runner.call_counts(), rm_calls);

    // Resume on reduce_motion = false.
    audio_runner.set_policy(pause_rm);
    audio_runner.request_output_render(1, output_request(0.0));
    audio_runner.wait_idle();
    assert!(audio_runner.latest_snapshot(1).is_some());

    // High contrast remains unbreakable even when pause_when_high_contrast = false.
    audio_runner.set_policy(WorldPolicy {
        accessibility: AccessibilityOverrides {
            high_contrast: true,
            ..AccessibilityOverrides::default()
        },
        ..pause_rm
    });
    assert!(audio_runner.latest_snapshot(1).is_none());
    assert_eq!(audio_runner.wake_state(60.0), WorldWakeState::Idle);
}

#[test]
fn malformed_inputs_oob_pointers_and_text_budgets_refused_without_trapping() {
    pilot_hang_guard!("malformed inputs and budgets");
    // 1. Validate text asset registration rejects NUL bytes and oversized assets.
    let mut noop_b = PilotWasmBuilder::default();
    noop_b.add_func(&[], &[], &[], vec![], Some("world_step"));
    noop_b.add_func(&[Wt::I32], &[], &[], vec![], Some("world_render_output"));
    let noop_sb =
        ThemeSandboxFactory::new(&noop_b.finish(), ThemeSandboxConfig::default()).unwrap();
    let noop_fac = WorldVmFactory::new(&noop_sb, EventModes::default())
        .unwrap()
        .unwrap();
    assert!(noop_fac
        .clone()
        .with_text_assets(vec![Arc::from("bad\0nul")])
        .is_err());
    let too_big = "a".repeat(
        seeddesk_appearance::appearance::theme::bundle::AssetDecodeBudgets::DEFAULT.max_text_bytes
            as usize
            + 1,
    );
    assert!(noop_fac.with_text_assets(vec![Arc::from(too_big)]).is_err());

    // 2. Hostile WASM exercising invalid UTF-8, bidi override, control chars,
    //    bad floats, over-length line, OOB pointers, and out-of-range indices.
    let mut b = PilotWasmBuilder::default();
    let h = pilot_imports(&mut b);
    b.add_memory(1, Some(1), true);
    b.add_data(100, &[0xFF, 0xFE, 0x80]); // invalid UTF-8 (len 3)
    b.add_data(110, "hi\u{202E}rtl".as_bytes()); // bidi RLO (len 8)
    b.add_data(120, "hi\u{2066}iso".as_bytes()); // bidi LRI (len 8)
    b.add_data(130, b"bad\ncrlf"); // control char '\n' (len 8)
    b.add_data(140, b"bad\0nul"); // NUL char (len 7)
    b.add_data(160, b"PASS"); // valid marker (len 4)

    b.add_func(&[], &[], &[], vec![], Some("world_step"));

    let mut r = Vec::new();
    // Helper: accumulate mismatch count into local 1; emit "PASS" iff local 1 == 0.
    i32_const(0, &mut r);
    local_set(1, &mut r);
    let check_eq = |expected: i32, r: &mut Vec<u8>| {
        i32_const(expected, r);
        r.push(I32_NE);
        r.extend(IF);
        local_get(1, r);
        i32_const(1, r);
        r.push(I32_ADD);
        local_set(1, r);
        r.push(END);
    };

    // Invalid UTF-8, bidi RLO, bidi LRI, control '\n', NUL in both measure & emit.
    for (ptr, len) in [(100, 3), (110, 8), (120, 8), (130, 8), (140, 7)] {
        i32_const(ptr, &mut r);
        i32_const(len, &mut r);
        f32_const(16.0, &mut r);
        i32_const(0, &mut r);
        call(h.measure_text, &mut r);
        check_eq(HOST_ERR_INVALID_INPUT, &mut r);

        i32_const(DecorationLayer::Background as i32, &mut r);
        f32_const(10.0, &mut r);
        f32_const(10.0, &mut r);
        f32_const(16.0, &mut r);
        i32_const(0xFFFF_FFFFu32 as i32, &mut r);
        i32_const(ptr, &mut r);
        i32_const(len, &mut r);
        call(h.emit_text, &mut r);
        check_eq(HOST_ERR_INVALID_INPUT, &mut r);
    }

    // Empty text: measure returns 0 (width=0), emit returns HOST_ERR_INVALID_INPUT.
    i32_const(160, &mut r);
    i32_const(0, &mut r);
    f32_const(16.0, &mut r);
    i32_const(0, &mut r);
    call(h.measure_text, &mut r);
    check_eq(0, &mut r);

    i32_const(DecorationLayer::Background as i32, &mut r);
    f32_const(10.0, &mut r);
    f32_const(10.0, &mut r);
    f32_const(16.0, &mut r);
    i32_const(0xFFFF_FFFFu32 as i32, &mut r);
    i32_const(160, &mut r);
    i32_const(0, &mut r);
    call(h.emit_text, &mut r);
    check_eq(HOST_ERR_INVALID_INPUT, &mut r);

    // Line exceeding MAX_SANDBOX_TEXT_LINE_BYTES (513 bytes) -> HOST_ERR_INVALID_INPUT.
    i32_const(DecorationLayer::Background as i32, &mut r);
    f32_const(10.0, &mut r);
    f32_const(10.0, &mut r);
    f32_const(16.0, &mut r);
    i32_const(0xFFFF_FFFFu32 as i32, &mut r);
    i32_const(200, &mut r);
    i32_const(513, &mut r);
    call(h.emit_text, &mut r);
    check_eq(HOST_ERR_INVALID_INPUT, &mut r);

    // Non-finite coords / invalid font_px -> HOST_ERR_INVALID_INPUT.
    for (x, y, fpx) in [
        (f32::NAN, 10.0, 16.0),
        (10.0, f32::INFINITY, 16.0),
        (f32::NEG_INFINITY, 10.0, 16.0),
        (10.0, 10.0, 0.0),
        (10.0, 10.0, -4.0),
        (10.0, 10.0, f32::NAN),
    ] {
        i32_const(DecorationLayer::Background as i32, &mut r);
        f32_const(x, &mut r);
        f32_const(y, &mut r);
        f32_const(fpx, &mut r);
        i32_const(0xFFFF_FFFFu32 as i32, &mut r);
        i32_const(160, &mut r);
        i32_const(4, &mut r);
        call(h.emit_text, &mut r);
        check_eq(HOST_ERR_INVALID_INPUT, &mut r);
    }

    // OOB pointers on all memory-touching imports -> HOST_ERR_BAD_MEMORY (no trap!).
    for oob_ptr in [65_530i32, -2i32] {
        i32_const(0, &mut r);
        i32_const(oob_ptr, &mut r);
        call(h.window_rect, &mut r);
        check_eq(HOST_ERR_BAD_MEMORY, &mut r);

        i32_const(0, &mut r);
        i32_const(0, &mut r);
        i32_const(oob_ptr, &mut r);
        i32_const(32, &mut r);
        call(h.read_text_asset, &mut r);
        check_eq(HOST_ERR_BAD_MEMORY, &mut r);

        i32_const(oob_ptr, &mut r);
        i32_const(16, &mut r);
        f32_const(16.0, &mut r);
        i32_const(0, &mut r);
        call(h.measure_text, &mut r);
        check_eq(HOST_ERR_BAD_MEMORY, &mut r);

        i32_const(160, &mut r);
        i32_const(4, &mut r);
        f32_const(16.0, &mut r);
        i32_const(oob_ptr, &mut r);
        call(h.measure_text, &mut r);
        check_eq(HOST_ERR_BAD_MEMORY, &mut r);

        i32_const(DecorationLayer::Background as i32, &mut r);
        f32_const(10.0, &mut r);
        f32_const(10.0, &mut r);
        f32_const(16.0, &mut r);
        i32_const(0xFFFF_FFFFu32 as i32, &mut r);
        i32_const(oob_ptr, &mut r);
        i32_const(16, &mut r);
        call(h.emit_text, &mut r);
        check_eq(HOST_ERR_BAD_MEMORY, &mut r);
    }

    // Out-of-range asset index, text offset, and window index -> HOST_ERR_OUT_OF_RANGE.
    i32_const(99, &mut r);
    call(h.text_asset_len, &mut r);
    check_eq(HOST_ERR_OUT_OF_RANGE, &mut r);

    i32_const(0, &mut r);
    i32_const(9999, &mut r);
    i32_const(0, &mut r);
    i32_const(8, &mut r);
    call(h.read_text_asset, &mut r);
    check_eq(HOST_ERR_OUT_OF_RANGE, &mut r);

    i32_const(5, &mut r);
    i32_const(0, &mut r);
    call(h.window_rect, &mut r);
    check_eq(HOST_ERR_OUT_OF_RANGE, &mut r);

    // Emit "PASS" only if zero mismatches occurred.
    local_get(1, &mut r);
    r.push(I32_EQZ);
    r.extend(IF);
    {
        i32_const(DecorationLayer::Background as i32, &mut r);
        f32_const(24.0, &mut r);
        f32_const(24.0, &mut r);
        f32_const(16.0, &mut r);
        i32_const(0xFFFF_FFFFu32 as i32, &mut r);
        i32_const(160, &mut r);
        i32_const(4, &mut r);
        call(h.emit_text, &mut r);
        r.push(DROP);
    }
    r.push(END);

    b.add_func(
        &[Wt::I32],
        &[],
        &[(1, Wt::I32)],
        r,
        Some("world_render_output"),
    );

    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(permissive_geometry());
    let sb = ThemeSandboxFactory::new(&b.finish(), ThemeSandboxConfig::default()).unwrap();
    let fac = WorldVmFactory::new(&sb, EventModes::default())
        .unwrap()
        .unwrap()
        .with_text_assets(vec![Arc::from("hello world")])
        .unwrap();
    runner.install(Some(fac));
    runner.set_window_rects(&[AnonymizedWindowRect {
        id: 1,
        rect: [10.0, 10.0, 200.0, 200.0],
        focused: true,
    }]);
    runner.advance(0.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert!(
        !runner.is_quarantined(),
        "malformed inputs must never trap: {:?}",
        runner.quarantine_reason()
    );
    let snap = runner.latest_snapshot(1).unwrap();
    assert_eq!(snap.decorations.len(), 1, "expected exactly the PASS line");

    // 3. Module with NO exported memory receives HOST_ERR_BAD_MEMORY without trapping.
    let mut nomem = PilotWasmBuilder::default();
    let nh = pilot_imports(&mut nomem);
    nomem.add_memory(1, Some(1), false); // private memory, NOT exported
    nomem.add_func(&[], &[], &[], vec![], Some("world_step"));
    let mut nr = Vec::new();
    i32_const(0, &mut nr);
    i32_const(0, &mut nr);
    call(nh.window_rect, &mut nr);
    nr.push(DROP);
    i32_const(0, &mut nr);
    i32_const(0, &mut nr);
    i32_const(0, &mut nr);
    i32_const(8, &mut nr);
    call(nh.read_text_asset, &mut nr);
    nr.push(DROP);
    i32_const(0, &mut nr);
    i32_const(4, &mut nr);
    f32_const(16.0, &mut nr);
    i32_const(0, &mut nr);
    call(nh.measure_text, &mut nr);
    nr.push(DROP);
    i32_const(DecorationLayer::Background as i32, &mut nr);
    f32_const(10.0, &mut nr);
    f32_const(10.0, &mut nr);
    f32_const(16.0, &mut nr);
    i32_const(0xFFFF_FFFFu32 as i32, &mut nr);
    i32_const(0, &mut nr);
    i32_const(4, &mut nr);
    call(nh.emit_text, &mut nr);
    nr.push(DROP);
    nomem.add_func(&[Wt::I32], &[], &[], nr, Some("world_render_output"));

    let nomem_sb =
        ThemeSandboxFactory::new(&nomem.finish(), ThemeSandboxConfig::default()).unwrap();
    let nomem_fac = WorldVmFactory::new(&nomem_sb, EventModes::default())
        .unwrap()
        .unwrap()
        .with_text_assets(vec![Arc::from("hello")])
        .unwrap();
    runner.install(Some(nomem_fac));
    runner.advance(1.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert!(!runner.is_quarantined());
    assert!(runner.latest_snapshot(1).unwrap().decorations.is_empty());

    // 4. Hard per-frame node budget (MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME = 256):
    //    try emitting 270 valid 4-char lines -> first 256 succeed, rest return HOST_ERR_BUDGET_EXCEEDED.
    let mut nb = PilotWasmBuilder::default();
    let nbh = pilot_imports(&mut nb);
    nb.add_memory(1, Some(1), true);
    nb.add_data(0, b"line");
    nb.add_func(&[], &[], &[], vec![], Some("world_step"));
    let mut nbr = Vec::new();
    i32_const(0, &mut nbr);
    local_set(1, &mut nbr);
    nbr.extend(BLOCK);
    nbr.extend(LOOP);
    {
        local_get(1, &mut nbr);
        i32_const((MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME + 14) as i32, &mut nbr);
        nbr.extend([I32_GE_S, BR_IF, 1]);

        i32_const(DecorationLayer::Background as i32, &mut nbr);
        f32_const(10.0, &mut nbr);
        f32_const(10.0, &mut nbr);
        f32_const(12.0, &mut nbr);
        i32_const(0xFFFF_FFFFu32 as i32, &mut nbr);
        i32_const(0, &mut nbr);
        i32_const(4, &mut nbr);
        call(nbh.emit_text, &mut nbr);
        local_set(2, &mut nbr);
        // After index 256, return code MUST be HOST_ERR_BUDGET_EXCEEDED.
        local_get(1, &mut nbr);
        i32_const(MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME as i32, &mut nbr);
        nbr.push(I32_GE_S);
        nbr.extend(IF);
        local_get(2, &mut nbr);
        i32_const(HOST_ERR_BUDGET_EXCEEDED, &mut nbr);
        nbr.push(I32_NE);
        nbr.extend(IF);
        nbr.push(0x00); // trap if budget error code was wrong
        nbr.extend([END, END]);

        local_get(1, &mut nbr);
        i32_const(1, &mut nbr);
        nbr.push(I32_ADD);
        local_set(1, &mut nbr);
        nbr.extend([BR, 0]);
    }
    nbr.extend([END, END]);
    nb.add_func(
        &[Wt::I32],
        &[],
        &[(2, Wt::I32)],
        nbr,
        Some("world_render_output"),
    );

    let nb_sb = ThemeSandboxFactory::new(&nb.finish(), ThemeSandboxConfig::default()).unwrap();
    runner.install(Some(
        WorldVmFactory::new(&nb_sb, EventModes::default())
            .unwrap()
            .unwrap(),
    ));
    runner.advance(2.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert!(
        !runner.is_quarantined(),
        "node cap check failed: {:?}",
        runner.quarantine_reason()
    );
    assert_eq!(
        runner.latest_snapshot(1).unwrap().decorations.len(),
        MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME
    );

    // 5. Hard per-frame character budget (MAX_SANDBOX_BG_TEXT_CHARS_PER_FRAME = 4096):
    //    16 lines of 256 chars (= 4096) succeed; 17th line of 1 char returns HOST_ERR_BUDGET_EXCEEDED.
    let mut cb = PilotWasmBuilder::default();
    let cbh = pilot_imports(&mut cb);
    cb.add_memory(1, Some(1), true);
    let line_256 = vec![b'x'; 256];
    cb.add_data(0, &line_256);
    cb.add_func(&[], &[], &[], vec![], Some("world_step"));
    let mut cbr = Vec::new();
    i32_const(0, &mut cbr);
    local_set(1, &mut cbr);
    cbr.extend(BLOCK);
    cbr.extend(LOOP);
    {
        local_get(1, &mut cbr);
        i32_const(16, &mut cbr);
        cbr.extend([I32_GE_S, BR_IF, 1]);

        i32_const(DecorationLayer::Background as i32, &mut cbr);
        f32_const(10.0, &mut cbr);
        f32_const(10.0, &mut cbr);
        f32_const(10.0, &mut cbr);
        i32_const(0xFFFF_FFFFu32 as i32, &mut cbr);
        i32_const(0, &mut cbr);
        i32_const(256, &mut cbr);
        call(cbh.emit_text, &mut cbr);
        i32_const(0, &mut cbr);
        cbr.push(I32_NE);
        cbr.extend(IF);
        cbr.push(0x00); // trap if one of the 16 allowed lines failed
        cbr.push(END);

        local_get(1, &mut cbr);
        i32_const(1, &mut cbr);
        cbr.push(I32_ADD);
        local_set(1, &mut cbr);
        cbr.extend([BR, 0]);
    }
    cbr.extend([END, END]);

    // 17th line (even 1 character) exceeds 4096 -> must return HOST_ERR_BUDGET_EXCEEDED.
    i32_const(DecorationLayer::Background as i32, &mut cbr);
    f32_const(10.0, &mut cbr);
    f32_const(10.0, &mut cbr);
    f32_const(10.0, &mut cbr);
    i32_const(0xFFFF_FFFFu32 as i32, &mut cbr);
    i32_const(0, &mut cbr);
    i32_const(1, &mut cbr);
    call(cbh.emit_text, &mut cbr);
    i32_const(HOST_ERR_BUDGET_EXCEEDED, &mut cbr);
    cbr.push(I32_NE);
    cbr.extend(IF);
    cbr.push(0x00);
    cbr.push(END);
    cb.add_func(
        &[Wt::I32],
        &[],
        &[(1, Wt::I32)],
        cbr,
        Some("world_render_output"),
    );

    let cb_sb = ThemeSandboxFactory::new(&cb.finish(), ThemeSandboxConfig::default()).unwrap();
    runner.install(Some(
        WorldVmFactory::new(&cb_sb, EventModes::default())
            .unwrap()
            .unwrap(),
    ));
    runner.advance(3.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert!(
        !runner.is_quarantined(),
        "char cap check failed: {:?}",
        runner.quarantine_reason()
    );
    let csnap = runner.latest_snapshot(1).unwrap();
    assert_eq!(csnap.decorations.len(), 16);
    let total_chars: usize = csnap
        .decorations
        .iter()
        .map(|d| match &d.node.kind {
            NodeKind::GlyphRun { glyphs, .. } => glyphs.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(total_chars, MAX_SANDBOX_BG_TEXT_CHARS_PER_FRAME);

    // 6. Direct anti_spoof defense-in-depth strips Background GlyphRuns past
    //    MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME and MAX_SANDBOX_BG_TEXT_CHARS_PER_FRAME.
    let single_glyph = PositionedGlyph {
        glyph_id: 36,
        x: 0.0,
        y: 0.0,
        advance: 8.0,
    };
    let over_nodes: Vec<EmittedDecoration> = (0..(MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME + 5))
        .map(|idx| EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                NodeId(SANDBOX_NODE_ID_BASE + idx as u64),
                NodeKind::GlyphRun {
                    bounds: RectF::new(10.0, 10.0, 8.0, 14.0),
                    origin: [10.0, 22.0],
                    color: ColorRgba::WHITE,
                    font_id: 1,
                    font_size_px: 12.0,
                    glyphs: vec![single_glyph],
                    shown_line: None,
                },
            ),
        })
        .collect();
    let (kept_nodes, stats_nodes) = sanitize_decorations(
        over_nodes,
        &[DecorationLayer::Background],
        &HostProtectedZones::default(),
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
        [PAGE_W, PAGE_H],
    );
    assert_eq!(kept_nodes.len(), MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME);
    assert_eq!(stats_nodes.stripped_over_budget, 5);

    let over_chars: Vec<EmittedDecoration> = (0..17)
        .map(|idx| EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                NodeId(SANDBOX_NODE_ID_BASE + idx as u64),
                NodeKind::GlyphRun {
                    bounds: RectF::new(10.0, 10.0, 200.0, 14.0),
                    origin: [10.0, 22.0],
                    color: ColorRgba::WHITE,
                    font_id: 1,
                    font_size_px: 12.0,
                    glyphs: vec![single_glyph; 256],
                    shown_line: None,
                },
            ),
        })
        .collect();
    let (kept_chars, stats_chars) = sanitize_decorations(
        over_chars,
        &[DecorationLayer::Background],
        &HostProtectedZones::default(),
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
        [PAGE_W, PAGE_H],
    );
    assert_eq!(kept_chars.len(), 16);
    assert_eq!(stats_chars.stripped_over_budget, 1);
}

#[test]
fn letterpress_background_glyphs_rasterize_real_ink_pixels_with_zero_missing_glyphs() {
    pilot_hang_guard!("letterpress rendered pixels");
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(permissive_geometry());
    runner.install(Some(build_letterpress_factory(
        WorldActivationPolicy::default(),
        DecorationLayer::ALL.to_vec(),
    )));

    let left_win = AnonymizedWindowRect {
        id: 101,
        rect: [40.0, 120.0, 760.0, 620.0],
        focused: true,
    };
    assert!(runner.set_window_rects(&[left_win]));
    runner.advance(0.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    let snap = runner.latest_snapshot(1).expect("expected snapshot");
    assert!(snap.decorations.len() >= 10);

    // Pre-warming helper populates a fresh atlas cleanly (and is idempotent).
    let mut prewarm_atlas = TextureAtlas::new();
    let inserted = rasterize_background_text_glyphs(&mut prewarm_atlas, &snap.decorations, 100);
    assert!(
        inserted >= 20,
        "expected unique glyphs rasterized: {inserted}"
    );
    assert_eq!(
        rasterize_background_text_glyphs(&mut prewarm_atlas, &snap.decorations, 100),
        0,
        "already-cached glyphs must not be re-inserted"
    );

    // Build a real SceneTree from emitted Background GlyphRuns and render on Tier 0 CPU
    // without manual pre-warming, proving automatic pre-draw glyph rasterization.
    let mut tree = SceneTree::new(SceneId(77));
    let mut child_ids = Vec::with_capacity(snap.decorations.len());
    for dec in &snap.decorations {
        assert_eq!(dec.layer, DecorationLayer::Background);
        tree.upsert_node(dec.node.clone()).unwrap();
        child_ids.push(dec.node.id);
    }
    let root_id = NodeId(1);
    tree.upsert_node(SceneNode::new(
        root_id,
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children: child_ids,
        },
    ))
    .unwrap();
    tree.set_root(Some(root_id)).unwrap();

    let mut renderer = SceneRenderer::with_tier(
        RenderTier::Cpu,
        SceneRendererConfig {
            background: ColorRgba::WHITE,
            ..SceneRendererConfig::default()
        },
    )
    .unwrap();
    let frame = renderer
        .render_scene(&tree, &FrameEvalContext::default(), [1920, 1080])
        .unwrap();

    assert_eq!(
        renderer.atlas().missing_glyphs(),
        0,
        "every emitted background glyph must rasterize with zero missing glyphs"
    );

    // Verify real dark ink pixels painted within the emitted text line bounds.
    let mut ink_pixels_in_text = 0usize;
    let mut painted_lines = 0usize;
    for dec in &snap.decorations {
        let bounds = dec.node.kind.local_bounds().unwrap();
        let x0 = (bounds.x.floor().max(0.0) as u32).min(frame.width);
        let y0 = (bounds.y.floor().max(0.0) as u32).min(frame.height);
        let x1 = (bounds.right().ceil().max(0.0) as u32).min(frame.width);
        let y1 = (bounds.bottom().ceil().max(0.0) as u32).min(frame.height);
        let mut line_ink = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let idx = ((y * frame.width + x) * 4) as usize;
                if frame.pixels[idx] < 200
                    && frame.pixels[idx + 1] < 200
                    && frame.pixels[idx + 2] < 200
                {
                    line_ink += 1;
                }
            }
        }
        if line_ink > 0 {
            painted_lines += 1;
        }
        ink_pixels_in_text += line_ink;
    }
    assert_eq!(
        painted_lines,
        snap.decorations.len(),
        "every emitted line must paint real ink pixels"
    );
    assert!(
        ink_pixels_in_text >= 2_000,
        "expected substantial anti-aliased ink coverage, got {ink_pixels_in_text} pixels"
    );

    // Verify zero dark ink pixels bleed into the open window region itself.
    let mut window_ink = 0usize;
    for y in 120u32..740u32 {
        for x in 40u32..800u32 {
            let idx = ((y * frame.width + x) * 4) as usize;
            if frame.pixels[idx] < 250 {
                window_ink += 1;
            }
        }
    }
    assert_eq!(
        window_ink, 0,
        "no background ink may appear inside open window"
    );

    // Composite TrueType glyph (accented Latin 'é') also rasterizes non-empty alpha.
    let shaped_accent = super::text_decor::shape_background_text("café", 24.0).unwrap();
    let e_acute = shaped_accent.glyphs.last().unwrap().glyph_id;
    let raster = rasterize_background_glyph(e_acute, 24.0, 100).expect("rasterized é");
    assert!(
        raster.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 128),
        "expected visible composite glyph pixels for 'é'"
    );
}

#[test]
fn closing_all_windows_during_lock_or_pause_wakes_idle_world_on_resume() {
    pilot_hang_guard!("closing windows during lock or pause");
    let win = AnonymizedWindowRect {
        id: 55,
        rect: [40.0, 120.0, 760.0, 620.0],
        focused: true,
    };

    let pause_modes = [
        WorldPolicy {
            plane_policy: SandboxPlanePolicy::ExclusiveLock,
            ..permissive_geometry()
        },
        WorldPolicy {
            accessibility: AccessibilityOverrides {
                screen_effects_off: true,
                ..AccessibilityOverrides::default()
            },
            activation: WorldActivationPolicy {
                pause_when_screen_effects_off: true,
                ..WorldActivationPolicy::default()
            },
            ..permissive_geometry()
        },
    ];

    for paused_policy in pause_modes {
        let active_policy = WorldPolicy {
            plane_policy: SandboxPlanePolicy::Normal,
            accessibility: AccessibilityOverrides::default(),
            ..paused_policy
        };
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(active_policy);
        runner.install(Some(build_letterpress_factory(
            WorldActivationPolicy::default(),
            DecorationLayer::ALL.to_vec(),
        )));

        assert!(runner.set_window_rects(&[win]));
        runner.advance(0.0);
        runner.request_output_render(1, output_request(0.0));
        runner.wait_idle();
        assert_eq!(runner.wake_state(0.0), WorldWakeState::Idle);
        let with_win = runner.latest_snapshot(1).unwrap();
        assert!(with_win
            .decorations
            .iter()
            .any(|d| d.node.kind.local_bounds().unwrap().x >= 800.0));

        // Lock / pause, then close ALL windows while suspended.
        runner.set_policy(paused_policy);
        assert!(runner.latest_snapshot(1).is_none());
        assert!(!runner.set_window_rects(&[]));
        assert_eq!(runner.wake_state(50.0), WorldWakeState::Idle);

        // Resume: the Idle world MUST wake immediately so it learns all windows closed.
        runner.set_policy(active_policy);
        assert_eq!(
            runner.wake_state(100.0),
            WorldWakeState::Immediate,
            "resuming after all windows closed must wake Idle world"
        );
        runner.advance(100.0);
        runner.request_output_render(1, output_request(0.0));
        runner.wait_idle();
        assert_eq!(runner.call_counts().steps, 2);

        let cleared = runner.latest_snapshot(1).unwrap();
        assert!(
            cleared
                .decorations
                .iter()
                .all(|d| (d.node.kind.local_bounds().unwrap().x - MARGIN_X).abs() < 0.5),
            "every line must reflow back to the full left margin once all windows closed"
        );
        assert_eq!(runner.wake_state(200.0), WorldWakeState::Idle);
    }
}

#[test]
fn set_text_assets_invalidates_inflight_render_and_wakes_idle_world() {
    pilot_hang_guard!("set_text_assets race and idle wake");
    // Module that reads asset 0 on every world_step into memory[64..] and emits it on render.
    let mut b = PilotWasmBuilder::default();
    let h = pilot_imports(&mut b);
    b.add_memory(1, Some(1), true);

    let mut step = Vec::new();
    i32_const(0, &mut step);
    i32_const(0, &mut step);
    i32_const(0, &mut step);
    i32_const(64, &mut step);
    i32_const(128, &mut step);
    call(h.read_text_asset, &mut step);
    step.extend(I32_STORE);
    i32_const(-1, &mut step);
    call(h.next_wake, &mut step);
    b.add_func(&[], &[], &[], step, Some("world_step"));

    let mut render = Vec::new();
    i32_const(DecorationLayer::Background as i32, &mut render);
    f32_const(20.0, &mut render);
    f32_const(20.0, &mut render);
    f32_const(16.0, &mut render);
    i32_const(0xFFFF_FFFFu32 as i32, &mut render);
    i32_const(64, &mut render);
    i32_const(0, &mut render);
    render.extend(I32_LOAD);
    call(h.emit_text, &mut render);
    render.push(DROP);
    b.add_func(&[Wt::I32], &[], &[], render, Some("world_render_output"));

    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(permissive_geometry());
    let sb = ThemeSandboxFactory::new(&b.finish(), ThemeSandboxConfig::default()).unwrap();
    let fac = WorldVmFactory::new(&sb, EventModes::default())
        .unwrap()
        .unwrap()
        .with_text_assets(vec![Arc::from("Alpha")])
        .unwrap();
    runner.install(Some(fac));

    runner.advance(0.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert_eq!(runner.wake_state(0.0), WorldWakeState::Idle);
    let glyph_len = |snap: &OutputSnapshot| match &snap.decorations[0].node.kind {
        NodeKind::GlyphRun { glyphs, .. } => glyphs.len(),
        other => panic!("expected GlyphRun, got {other:?}"),
    };
    assert_eq!(glyph_len(&runner.latest_snapshot(1).unwrap()), 5);

    // Hold an in-flight render (output 2) while calling set_text_assets with new text.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let ends = Mutex::new(Some((entered_tx, release_rx)));
    runner.set_before_call(Some(Arc::new(move || {
        if let Some((entered, release)) = ends.lock().unwrap().take() {
            entered.send(()).unwrap();
            let _ = release.recv();
        }
    })));
    runner.request_output_render(2, output_request(1920.0));
    entered_rx.recv().unwrap();

    runner
        .set_text_assets(vec![Arc::from("Beta Gamma")])
        .unwrap();
    assert!(runner.latest_snapshot(1).is_none());

    release_tx.send(()).unwrap();
    runner.wait_idle();
    // Stale in-flight render under old asset_epoch MUST be discarded.
    assert!(
        runner.latest_snapshot(2).is_none(),
        "stale in-flight render must not overwrite after set_text_assets"
    );

    // Idle world MUST wake immediately for a world_step to read the new text asset.
    assert_eq!(runner.wake_state(10.0), WorldWakeState::Immediate);
    runner.advance(10.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert_eq!(runner.call_counts().steps, 2);
    assert_eq!(glyph_len(&runner.latest_snapshot(1).unwrap()), 10);
    assert_eq!(runner.wake_state(20.0), WorldWakeState::Idle);
}

#[test]
fn host_text_ops_charge_fuel_cap_read_chunks_and_enforce_budgets_before_shaping() {
    pilot_hang_guard!("host fuel and pre-shaping budgets");
    // 1. host_read_text_asset caps each read at MAX_TEXT_ASSET_READ_BYTES (4096).
    let mut cap_b = PilotWasmBuilder::default();
    let cap_h = pilot_imports(&mut cap_b);
    cap_b.add_memory(1, Some(1), true);
    let mut cap_step = Vec::new();
    i32_const(0, &mut cap_step);
    i32_const(0, &mut cap_step);
    i32_const(0, &mut cap_step);
    i32_const(16, &mut cap_step);
    i32_const(10_000, &mut cap_step); // requests 10,000 B -> capped to 4,096 B
    call(cap_h.read_text_asset, &mut cap_step);
    cap_step.extend(I32_STORE);
    cap_b.add_func(&[], &[], &[], cap_step, Some("world_step"));
    let mut cap_render = Vec::new();
    // Emit "OK" iff read_text_asset returned exactly MAX_TEXT_ASSET_READ_BYTES.
    cap_b.add_data(8, b"OK");
    i32_const(0, &mut cap_render);
    cap_render.extend(I32_LOAD);
    i32_const(MAX_TEXT_ASSET_READ_BYTES as i32, &mut cap_render);
    cap_render.push(I32_EQ);
    cap_render.extend(IF);
    i32_const(DecorationLayer::Background as i32, &mut cap_render);
    f32_const(10.0, &mut cap_render);
    f32_const(10.0, &mut cap_render);
    f32_const(16.0, &mut cap_render);
    i32_const(0xFFFF_FFFFu32 as i32, &mut cap_render);
    i32_const(8, &mut cap_render);
    i32_const(2, &mut cap_render);
    call(cap_h.emit_text, &mut cap_render);
    cap_render.push(DROP);
    cap_render.push(END);
    cap_b.add_func(
        &[Wt::I32],
        &[],
        &[],
        cap_render,
        Some("world_render_output"),
    );

    let big_doc: Arc<str> = Arc::from("A".repeat(10_000));
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(permissive_geometry());
    let cap_sb = ThemeSandboxFactory::new(&cap_b.finish(), ThemeSandboxConfig::default()).unwrap();
    let cap_fac = WorldVmFactory::new(&cap_sb, EventModes::default())
        .unwrap()
        .unwrap()
        .with_text_assets(vec![Arc::clone(&big_doc)])
        .unwrap();
    runner.install(Some(cap_fac));
    runner.advance(0.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert!(!runner.is_quarantined());
    assert_eq!(runner.latest_snapshot(1).unwrap().decorations.len(), 1);

    // 2. Repeated 4 KiB host_read_text_asset copies exhaust WASM fuel and quarantine.
    let mut bomb = PilotWasmBuilder::default();
    let bh = pilot_imports(&mut bomb);
    bomb.add_memory(1, Some(1), true);
    let mut bs = Vec::new();
    i32_const(0, &mut bs);
    local_set(0, &mut bs);
    bs.extend(BLOCK);
    bs.extend(LOOP);
    {
        local_get(0, &mut bs);
        i32_const(200, &mut bs);
        bs.extend([I32_GE_S, BR_IF, 1]);
        i32_const(0, &mut bs);
        i32_const(0, &mut bs);
        i32_const(0, &mut bs);
        i32_const(MAX_TEXT_ASSET_READ_BYTES as i32, &mut bs);
        call(bh.read_text_asset, &mut bs);
        bs.push(DROP);
        local_get(0, &mut bs);
        i32_const(1, &mut bs);
        bs.push(I32_ADD);
        local_set(0, &mut bs);
        bs.extend([BR, 0]);
    }
    bs.extend([END, END]);
    bomb.add_func(&[], &[], &[(1, Wt::I32)], bs, Some("world_step"));
    bomb.add_func(&[Wt::I32], &[], &[], vec![], Some("world_render_output"));

    let tight_cfg = ThemeSandboxConfig {
        max_fuel_per_frame: 50_000,
        ..ThemeSandboxConfig::default()
    };
    let bomb_sb = ThemeSandboxFactory::new(&bomb.finish(), tight_cfg.clone()).unwrap();
    let bomb_fac = WorldVmFactory::new(&bomb_sb, EventModes::default())
        .unwrap()
        .unwrap()
        .with_text_assets(vec![big_doc])
        .unwrap();
    runner.install(Some(bomb_fac));
    runner.advance(1.0);
    runner.wait_idle();
    assert!(runner.is_quarantined());
    assert!(
        runner.quarantine_reason().unwrap().contains("fuel"),
        "expected OutOfFuel quarantine on repeated reads, got {:?}",
        runner.quarantine_reason()
    );

    // 3. Repeated host_measure_background_text calls also exhaust fuel cleanly.
    let mut mbomb = PilotWasmBuilder::default();
    let mh = pilot_imports(&mut mbomb);
    mbomb.add_memory(1, Some(1), true);
    let long_line = vec![b'm'; MAX_TEXT_MEASURE_BYTES];
    mbomb.add_data(64, &long_line);
    let mut ms = Vec::new();
    i32_const(0, &mut ms);
    local_set(0, &mut ms);
    ms.extend(BLOCK);
    ms.extend(LOOP);
    {
        local_get(0, &mut ms);
        i32_const(200, &mut ms);
        ms.extend([I32_GE_S, BR_IF, 1]);
        i32_const(64, &mut ms);
        i32_const(MAX_TEXT_MEASURE_BYTES as i32, &mut ms);
        f32_const(16.0, &mut ms);
        i32_const(0, &mut ms);
        call(mh.measure_text, &mut ms);
        ms.push(DROP);
        local_get(0, &mut ms);
        i32_const(1, &mut ms);
        ms.push(I32_ADD);
        local_set(0, &mut ms);
        ms.extend([BR, 0]);
    }
    ms.extend([END, END]);
    mbomb.add_func(&[], &[], &[(1, Wt::I32)], ms, Some("world_step"));
    mbomb.add_func(&[Wt::I32], &[], &[], vec![], Some("world_render_output"));

    let mbomb_sb = ThemeSandboxFactory::new(&mbomb.finish(), tight_cfg).unwrap();
    runner.install(Some(
        WorldVmFactory::new(&mbomb_sb, EventModes::default())
            .unwrap()
            .unwrap(),
    ));
    runner.advance(2.0);
    runner.wait_idle();
    assert!(runner.is_quarantined());
    assert!(runner.quarantine_reason().unwrap().contains("fuel"));

    // 4. Budget refusal happens BEFORE shape_background_text is invoked:
    //    emit 15 x 256-char lines (= 3840 chars), then attempt 20 lines of 300 chars
    //    (each would bring total to 4140 > 4096) -> shape_call_count must increase by exactly 15.
    let mut pre = PilotWasmBuilder::default();
    let ph = pilot_imports(&mut pre);
    pre.add_memory(1, Some(1), true);
    let line_300 = vec![b'q'; 300];
    pre.add_data(0, &line_300);
    pre.add_func(&[], &[], &[], vec![], Some("world_step"));
    let mut pr = Vec::new();
    i32_const(0, &mut pr);
    local_set(1, &mut pr);
    pr.extend(BLOCK);
    pr.extend(LOOP);
    {
        local_get(1, &mut pr);
        i32_const(15, &mut pr);
        pr.extend([I32_GE_S, BR_IF, 1]);
        i32_const(DecorationLayer::Background as i32, &mut pr);
        f32_const(10.0, &mut pr);
        f32_const(10.0, &mut pr);
        f32_const(10.0, &mut pr);
        i32_const(0xFFFF_FFFFu32 as i32, &mut pr);
        i32_const(0, &mut pr);
        i32_const(256, &mut pr);
        call(ph.emit_text, &mut pr);
        pr.push(DROP);
        local_get(1, &mut pr);
        i32_const(1, &mut pr);
        pr.push(I32_ADD);
        local_set(1, &mut pr);
        pr.extend([BR, 0]);
    }
    pr.extend([END, END]);
    i32_const(0, &mut pr);
    local_set(1, &mut pr);
    pr.extend(BLOCK);
    pr.extend(LOOP);
    {
        local_get(1, &mut pr);
        i32_const(20, &mut pr);
        pr.extend([I32_GE_S, BR_IF, 1]);
        i32_const(DecorationLayer::Background as i32, &mut pr);
        f32_const(10.0, &mut pr);
        f32_const(10.0, &mut pr);
        f32_const(10.0, &mut pr);
        i32_const(0xFFFF_FFFFu32 as i32, &mut pr);
        i32_const(0, &mut pr);
        i32_const(300, &mut pr);
        call(ph.emit_text, &mut pr);
        i32_const(HOST_ERR_BUDGET_EXCEEDED, &mut pr);
        pr.push(I32_NE);
        pr.extend(IF);
        pr.push(0x00);
        pr.push(END);
        local_get(1, &mut pr);
        i32_const(1, &mut pr);
        pr.push(I32_ADD);
        local_set(1, &mut pr);
        pr.extend([BR, 0]);
    }
    pr.extend([END, END]);
    pre.add_func(
        &[Wt::I32],
        &[],
        &[(1, Wt::I32)],
        pr,
        Some("world_render_output"),
    );

    let shapes_before = super::text_decor::shape_call_count();
    let pre_sb = ThemeSandboxFactory::new(&pre.finish(), ThemeSandboxConfig::default()).unwrap();
    runner.install(Some(
        WorldVmFactory::new(&pre_sb, EventModes::default())
            .unwrap()
            .unwrap(),
    ));
    runner.advance(3.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert!(!runner.is_quarantined());
    let shapes_after = super::text_decor::shape_call_count();
    assert_eq!(
        shapes_after - shapes_before,
        15,
        "refused over-budget lines must never invoke shape_background_text"
    );
}

#[test]
fn polish_invisible_chars_font_bounds_focus_priority_pause_events_and_render_snapshot() {
    pilot_hang_guard!("polish hardening checks");
    // P6: Zero-width, invisible, filler, variation-selector, and tag chars refused.
    for bad in [
        "a\u{00AD}b",
        "a\u{034F}b",
        "a\u{115F}b",
        "a\u{180B}b",
        "a\u{200B}b",
        "a\u{200D}b",
        "a\u{2060}b",
        "a\u{3164}b",
        "a\u{FE0E}b",
        "a\u{FEFF}b",
        "a\u{FFA0}b",
        "a\u{E0020}b",
        "a\u{E0100}b",
    ] {
        assert!(
            super::text_decor::validate_decorative_text(bad.as_bytes(), 512, false).is_err(),
            "expected disallowed invisible/tag char in {bad:?} to be rejected"
        );
    }

    // P7: anti_spoof enforces 6.0..=144.0 px font size range on Background GlyphRun.
    let glyph = PositionedGlyph {
        glyph_id: 36,
        x: 0.0,
        y: 0.0,
        advance: 10.0,
    };
    let make_sized = |offset: u64, font_size_px: f32| EmittedDecoration {
        chrome_slot: None,
        material: crate::sandbox::MaterialPassTraits::default(),
        layer: DecorationLayer::Background,
        parent_id: None,
        node: SceneNode::new(
            NodeId(SANDBOX_NODE_ID_BASE + offset),
            NodeKind::GlyphRun {
                bounds: RectF::new(10.0, 10.0, 20.0, 20.0),
                origin: [10.0, 26.0],
                color: ColorRgba::WHITE,
                font_id: default_background_font_id(),
                font_size_px,
                glyphs: vec![glyph],
                shown_line: None,
            },
        ),
    };
    let (kept, stats) = sanitize_decorations(
        vec![
            make_sized(0, 5.9),
            make_sized(1, 144.1),
            make_sized(2, 6.0),
            make_sized(3, 144.0),
        ],
        &[DecorationLayer::Background],
        &HostProtectedZones::default(),
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
        [PAGE_W, PAGE_H],
    );
    assert_eq!(stats.stripped_forbidden_kind, 2);
    assert_eq!(kept.len(), 2);

    // P8 & P9b: Focused window is never dropped ahead of unfocused ones when capping at 64,
    // AND rendering before the first exposed step sees 0 windows (consistent with step snapshot).
    let mut b = PilotWasmBuilder::default();
    let h = pilot_imports(&mut b);
    let ev_cnt = b.import_func("host_event_count", &[], &[Wt::I32]);
    b.add_memory(1, Some(1), true);
    b.add_data(200, b"X");

    // world_step stores:
    //   mem[0] = event_count
    //   mem[4] = 1 iff any exposed window has focused == 1 and x == 777.0
    let mut step = Vec::new();
    i32_const(0, &mut step);
    call(ev_cnt, &mut step);
    step.extend(I32_STORE);
    i32_const(4, &mut step);
    i32_const(0, &mut step);
    step.extend(I32_STORE);
    call(h.window_count, &mut step);
    local_set(0, &mut step); // count
    i32_const(0, &mut step);
    local_set(1, &mut step); // i
    step.extend(BLOCK);
    step.extend(LOOP);
    {
        local_get(1, &mut step);
        local_get(0, &mut step);
        step.extend([I32_GE_S, BR_IF, 1]);
        local_get(1, &mut step);
        i32_const(64, &mut step);
        call(h.window_rect, &mut step);
        step.push(I32_EQZ);
        step.extend(IF);
        i32_const(64 + 24, &mut step);
        step.extend(I32_LOAD); // focused == 1
        i32_const(1, &mut step);
        step.push(I32_EQ);
        step.extend(IF);
        i32_const(64 + 8, &mut step);
        step.extend(F32_LOAD);
        f32_const(777.0, &mut step);
        step.push(F32_LE);
        step.extend(IF);
        i32_const(64 + 8, &mut step);
        step.extend(F32_LOAD);
        f32_const(777.0, &mut step);
        step.push(F32_GE);
        step.extend(IF);
        i32_const(4, &mut step);
        i32_const(1, &mut step);
        step.extend(I32_STORE);
        step.extend([END, END, END, END]);
        local_get(1, &mut step);
        i32_const(1, &mut step);
        step.push(I32_ADD);
        local_set(1, &mut step);
        step.extend([BR, 0]);
    }
    step.extend([END, END]);
    b.add_func(&[], &[], &[(2, Wt::I32)], step, Some("world_step"));

    // world_render_output emits:
    //  - 1 line at y=10 if render's host_window_count() > 0
    //  - 1 line at y=40 if mem[4] == 1 (focused window preserved in step)
    //  - 1 line at y=80 if mem[0] > 0 (step received queued events)
    let mut render = Vec::new();
    call(h.window_count, &mut render);
    i32_const(0, &mut render);
    render.push(I32_GT_S);
    render.extend(IF);
    i32_const(DecorationLayer::Background as i32, &mut render);
    f32_const(10.0, &mut render);
    f32_const(10.0, &mut render);
    f32_const(16.0, &mut render);
    i32_const(0xFFFF_FFFFu32 as i32, &mut render);
    i32_const(200, &mut render);
    i32_const(1, &mut render);
    call(h.emit_text, &mut render);
    render.push(DROP);
    render.push(END);

    i32_const(4, &mut render);
    render.extend(I32_LOAD);
    i32_const(1, &mut render);
    render.push(I32_EQ);
    render.extend(IF);
    i32_const(DecorationLayer::Background as i32, &mut render);
    f32_const(10.0, &mut render);
    f32_const(40.0, &mut render);
    f32_const(16.0, &mut render);
    i32_const(0xFFFF_FFFFu32 as i32, &mut render);
    i32_const(200, &mut render);
    i32_const(1, &mut render);
    call(h.emit_text, &mut render);
    render.push(DROP);
    render.push(END);

    i32_const(0, &mut render);
    render.extend(I32_LOAD);
    i32_const(0, &mut render);
    render.push(I32_GT_S);
    render.extend(IF);
    i32_const(DecorationLayer::Background as i32, &mut render);
    f32_const(10.0, &mut render);
    f32_const(80.0, &mut render);
    f32_const(16.0, &mut render);
    i32_const(0xFFFF_FFFFu32 as i32, &mut render);
    i32_const(200, &mut render);
    i32_const(1, &mut render);
    call(h.emit_text, &mut render);
    render.push(DROP);
    render.push(END);
    b.add_func(&[Wt::I32], &[], &[], render, Some("world_render_output"));

    let runner = WorldVmRunner::spawn().unwrap();
    let opt_in = WorldPolicy {
        activation: WorldActivationPolicy {
            pause_when_screen_effects_off: true,
            ..WorldActivationPolicy::default()
        },
        // Controls reach a world only where it may link them.
        allow_link_controls: true,
        ..permissive_geometry()
    };
    runner.set_policy(opt_in);
    let sb = ThemeSandboxFactory::new(&b.finish(), ThemeSandboxConfig::default()).unwrap();
    runner.install(Some(
        WorldVmFactory::new(&sb, EventModes::default())
            .unwrap()
            .unwrap(),
    ));

    // Build 70 windows where ONLY the last (index 69) is focused at x = 777.0.
    let mut windows: Vec<AnonymizedWindowRect> = (0..69)
        .map(|i| AnonymizedWindowRect {
            id: i as u64 + 1,
            rect: [10.0 + i as f32, 10.0, 100.0, 100.0],
            focused: false,
        })
        .collect();
    windows.push(AnonymizedWindowRect {
        id: 9999,
        rect: [777.0, 20.0, 300.0, 200.0],
        focused: true,
    });
    assert!(runner.set_window_rects(&windows));

    // P9b: Render BEFORE any step ran -> must see 0 windows (matching step_window_rects).
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    assert!(
        runner.latest_snapshot(1).unwrap().decorations.is_empty(),
        "render before first exposed step must see empty step window snapshot"
    );

    // Now run step + render: focused window at index 69 MUST be retained inside the 64 cap.
    runner.advance(0.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    let ys: Vec<f32> = runner
        .latest_snapshot(1)
        .unwrap()
        .decorations
        .iter()
        .map(|d| d.node.kind.local_bounds().unwrap().y)
        .collect();
    assert_eq!(ys, vec![10.0, 40.0], "focused window must survive 64 cap");

    // P9a: Queue pointer/control events, then enter opt-in pause; also push more while paused.
    assert!(runner.push_event(WorldEvent::PointerMoved {
        pos: [50.0, 60.0],
        vel: [1.0, 0.0],
        timestamp_ms: 1.0,
    }));
    assert!(runner.push_event(WorldEvent::ControlStateChanged {
        control_id: 5,
        value: 0.75,
    }));
    runner.set_policy(WorldPolicy {
        accessibility: AccessibilityOverrides {
            screen_effects_off: true,
            ..AccessibilityOverrides::default()
        },
        ..opt_in
    });
    // Pointer and control events are refused while opt-in paused.
    assert!(!runner.push_event(WorldEvent::PointerMoved {
        pos: [99.0, 99.0],
        vel: [0.0, 0.0],
        timestamp_ms: 2.0,
    }));
    assert!(!runner.push_event(WorldEvent::ControlStateChanged {
        control_id: 5,
        value: 1.0,
    }));

    // Resume: stale pointer/control events must NOT replay in the resumed step!
    runner.set_policy(opt_in);
    runner.advance(10.0);
    runner.request_output_render(1, output_request(0.0));
    runner.wait_idle();
    let ys_resumed: Vec<f32> = runner
        .latest_snapshot(1)
        .unwrap()
        .decorations
        .iter()
        .map(|d| d.node.kind.local_bounds().unwrap().y)
        .collect();
    assert_eq!(
        ys_resumed,
        vec![10.0, 40.0],
        "no stale pointer/control events (y=80) may replay after opt-in pause"
    );
}

#[test]
fn background_text_renders_on_frame_one_across_all_tiers_with_clean_gpu_atlas() {
    pilot_hang_guard!("background text gpu frame 1");

    // Verify expanded invisible/tag ranges from P3 are rejected.
    assert!(super::text_decor::is_disallowed_decorative_char('\u{2062}'));
    assert!(super::text_decor::is_disallowed_decorative_char('\u{206F}'));
    assert!(super::text_decor::is_disallowed_decorative_char(
        '\u{E0001}'
    ));
    assert!(super::text_decor::is_disallowed_decorative_char(
        '\u{E0FFF}'
    ));

    let shaped = super::text_decor::shape_background_text("Letterpress", 24.0).unwrap();
    let run_node = super::text_decor::build_background_glyph_run_node(
        NodeId(10),
        12.0,
        16.0,
        ColorRgba::BLACK,
        shaped,
    );
    let bounds = run_node.kind.local_bounds().unwrap();
    let mut tree = SceneTree::new(SceneId(701));
    tree.upsert_node(run_node).unwrap();
    tree.set_root(Some(NodeId(10))).unwrap();

    for tier in [RenderTier::Cpu, RenderTier::Vulkan, RenderTier::Gles3] {
        let mut renderer = SceneRenderer::with_tier(
            tier,
            SceneRendererConfig {
                allow_software_vulkan: true,
                background: ColorRgba::WHITE,
                ..SceneRendererConfig::default()
            },
        )
        .expect("tier available in test environment");
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [320, 96])
            .unwrap();
        assert_eq!(
            renderer.atlas().missing_glyphs(),
            0,
            "{tier:?}: frame 1 must rasterize all background glyphs with zero misses"
        );
        if tier != RenderTier::Cpu {
            assert_eq!(
                renderer.atlas().pending_dirty_upload_count(),
                0,
                "{tier:?}: lower_scene must leave zero dirty atlas uploads after sync_atlas"
            );
        }

        let x0 = (bounds.x.floor().max(0.0) as u32).min(frame.width);
        let y0 = (bounds.y.floor().max(0.0) as u32).min(frame.height);
        let x1 = (bounds.right().ceil().max(0.0) as u32).min(frame.width);
        let y1 = (bounds.bottom().ceil().max(0.0) as u32).min(frame.height);
        let mut ink = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let idx = ((y * frame.width + x) * 4) as usize;
                if frame.pixels[idx] < 200
                    && frame.pixels[idx + 1] < 200
                    && frame.pixels[idx + 2] < 200
                {
                    ink += 1;
                }
            }
        }
        assert!(
            ink >= 80,
            "{tier:?}: frame 1 must paint real ink pixels without a second frame (got {ink})"
        );
    }
}

#[test]
fn background_text_mixed_scale_rasterizes_crisp_hidpi_entry_on_shared_atlas() {
    pilot_hang_guard!("background text mixed scale");

    let shaped = super::text_decor::shape_background_text("Ag", 20.0).unwrap();
    let sample_gid = shaped.glyphs[0].glyph_id;
    let font_id = shaped.font_id;
    let font_px = shaped.metrics.font_px;

    let run_node = super::text_decor::build_background_glyph_run_node(
        NodeId(20),
        8.0,
        8.0,
        ColorRgba::BLACK,
        shaped,
    );
    let mut tree = SceneTree::new(SceneId(702));
    tree.upsert_node(run_node).unwrap();
    tree.set_root(Some(NodeId(20))).unwrap();

    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut renderer = SceneRenderer::with_tier(
            tier,
            SceneRendererConfig {
                allow_software_vulkan: true,
                background: ColorRgba::WHITE,
                scale_percent: 100,
                ..SceneRendererConfig::default()
            },
        )
        .unwrap();

        let _ = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [160, 80])
            .unwrap();
        let key_100 = crate::atlas::GlyphKey::at_scale(font_id, sample_gid, font_px, 0.0, 100);
        let key_200 = crate::atlas::GlyphKey::at_scale(font_id, sample_gid, font_px, 0.0, 200);
        let entry_100 = renderer
            .atlas()
            .peek_glyph(key_100)
            .expect("100% glyph cached after frame 1");
        assert!(renderer.atlas().peek_glyph(key_200).is_none());

        renderer.set_scale_percent(200);
        let _ = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [320, 160])
            .unwrap();
        let entry_200 = renderer
            .atlas()
            .peek_glyph(key_200)
            .expect("200% output must rasterize crisp 200% bitmap instead of stretching 100%");
        assert!(
            entry_200.region.width >= entry_100.region.width.saturating_mul(3) / 2
                && entry_200.region.height >= entry_100.region.height.saturating_mul(3) / 2,
            "{tier:?}: expected 200% bitmap ({}x{}) substantially larger than 100% ({}x{})",
            entry_200.region.width,
            entry_200.region.height,
            entry_100.region.width,
            entry_100.region.height,
        );
        if tier != RenderTier::Cpu {
            assert_eq!(renderer.atlas().pending_dirty_upload_count(), 0);
        }
    }
}

#[test]
fn background_text_per_frame_raster_budget_caps_new_glyphs_across_tiers() {
    pilot_hang_guard!("background text per frame raster budget");

    // 16 distinct font sizes x 20 distinct ASCII letters = 320 unique (glyph, size) keys,
    // strictly exceeding MAX_NEW_BG_GLYPHS_PER_FRAME (256).
    let alphabet = "ABCDEFGHIJKLMNOPQRST";
    let mut tree = SceneTree::new(SceneId(703));
    let mut child_ids = Vec::with_capacity(16);
    let mut all_keys = Vec::with_capacity(320);

    for i in 0..16u32 {
        let font_px = 12.0 + i as f32;
        let shaped = super::text_decor::shape_background_text(alphabet, font_px).unwrap();
        for g in &shaped.glyphs {
            all_keys.push(crate::atlas::GlyphKey::at_scale(
                shaped.font_id,
                g.glyph_id,
                shaped.metrics.font_px,
                0.0,
                100,
            ));
        }
        let id = NodeId(100 + u64::from(i));
        let node = super::text_decor::build_background_glyph_run_node(
            id,
            4.0,
            4.0 + i as f32 * 24.0,
            ColorRgba::BLACK,
            shaped,
        );
        tree.upsert_node(node).unwrap();
        child_ids.push(id);
    }
    let root_id = NodeId(1);
    tree.upsert_node(SceneNode::new(
        root_id,
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children: child_ids,
        },
    ))
    .unwrap();
    tree.set_root(Some(root_id)).unwrap();
    all_keys.sort_unstable();
    all_keys.dedup();
    assert_eq!(all_keys.len(), 320);

    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut renderer = SceneRenderer::with_tier(
            tier,
            SceneRendererConfig {
                allow_software_vulkan: true,
                background: ColorRgba::WHITE,
                ..SceneRendererConfig::default()
            },
        )
        .unwrap();

        let frame1 = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [480, 420])
            .unwrap();
        assert!(
            frame1.has_active_animations,
            "{tier:?}: hitting per-frame cap must schedule a follow-up frame"
        );
        let cached_frame1 = all_keys
            .iter()
            .filter(|&&k| renderer.atlas().peek_glyph(k).is_some())
            .count();
        assert_eq!(
            cached_frame1, MAX_NEW_BG_GLYPHS_PER_FRAME,
            "{tier:?}: frame 1 must cap new background glyph rasterizations at {MAX_NEW_BG_GLYPHS_PER_FRAME}"
        );
        assert_eq!(
            renderer.atlas().missing_glyphs(),
            (all_keys.len() - MAX_NEW_BG_GLYPHS_PER_FRAME) as u64,
            "{tier:?}: place_glyph must not bypass the per-frame cap"
        );
        if tier != RenderTier::Cpu {
            assert_eq!(
                renderer.atlas().pending_dirty_upload_count(),
                0,
                "{tier:?}: GPU atlas must remain cleanly synced when cap is hit"
            );
        }

        // Frame 2 warms the remaining 64 glyphs and returns to idle.
        let misses_after_f1 = renderer.atlas().missing_glyphs();
        let frame2 = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [480, 420])
            .unwrap();
        assert!(
            !frame2.has_active_animations,
            "{tier:?}: once all glyphs are warmed, renderer must return to idle"
        );
        let cached_frame2 = all_keys
            .iter()
            .filter(|&&k| renderer.atlas().peek_glyph(k).is_some())
            .count();
        assert_eq!(cached_frame2, all_keys.len());
        assert_eq!(renderer.atlas().missing_glyphs(), misses_after_f1);
    }
}

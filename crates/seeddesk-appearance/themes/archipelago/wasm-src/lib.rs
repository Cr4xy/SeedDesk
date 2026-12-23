//! Compiled `#![no_std]` WebAssembly world module for the Archipelago theme.
//!
//! Collects up to 16 visible ordinary windows per display (across up to 8
//! concurrent displays with stale-only LRU slot recycling across repeated
//! hot-plugs so active displays are never evicted), packs their output-local
//! hill ellipses into data texture slot 0 (`16 x N` RGBA32F, uploaded only
//! when changed), emits the fullscreen analytical bathymetry `LivingBackground`
//! material pass via `material_id(0)`, and overlays the engraved nautical
//! chart instruments (compass rose, graticule crosses, and top scale bar).
//!
//! Archipelago is purely window-reactive and calls `set_idle()` immediately so
//! stationary desktops hit `ReusedIdle` with zero wakeups. Under Reduce motion
//! the chart stays visible; High contrast and screen effects off silence it.

#![no_std]

mod instruments;

use seeddesk_theme_sdk::{
    accessibility, emit_material_pass, events, material_id, scale_factor, set_idle,
    viewport_origin, viewport_size, windows, write_data_texture, DecorationLayer, Rect,
    VectorPathBuilder, WorldCell, WorldEvent,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Maximum concurrent displays tracked independently by the world.
/// Active displays seen in the current/recent step or render window are never
/// evicted; stale disconnected slots recycle via LRU across repeated hot-plugs.
const MAX_DISPLAYS: usize = 8;

/// Number of recent step epochs during which a display slot is protected from
/// LRU eviction (current epoch + previous epoch).
const PROTECTED_STEP_EPOCHS: u64 = 1;

/// Number of active render touches during which a rendered display slot is
/// protected from LRU eviction (one full round of all `MAX_DISPLAYS` active slots).
const PROTECTED_RENDER_TOUCHES: u64 = MAX_DISPLAYS as u64;

/// Maximum window hills raising islands on one display's chart.
const MAX_WALLS: usize = 16;

/// Minimum display dimensions required to render a chart.
const MIN_VIEWPORT_W: f32 = 64.0;
const MIN_VIEWPORT_H: f32 = 64.0;

/// Minimum window/clipped extent in logical pixels; smaller slivers are ignored.
const MIN_WINDOW_EXTENT: f32 = 1.0;

/// Viewport bounds tolerance (+/-2 logical px) so fractional display scales
/// (e.g. 2560 @ 150% -> 1706.67 vs 1707.0) match their display slot cleanly.
const BOUNDS_TOLERANCE_PX: f32 = 2.0;

/// Island hill reach as a fraction of the display's shorter side (`reach: 30` -> 0.30).
const REACH_FRACTION: f32 = 0.30;

/// Packing stride between display row index and wall count in `mp.params[0].w`.
/// Exact in `f32` (`wall_count` is `0..=16`, `row` is `0..8`), and reduces to
/// plain `wall_count` on row 0.
const WALL_ROW_STRIDE: f32 = 32.0;

#[inline]
fn finite_pair(v: [f32; 2]) -> bool {
    v[0].is_finite() && v[1].is_finite()
}

#[inline]
fn bounds_match(
    a_origin: [f32; 2],
    a_size: [f32; 2],
    b_origin: [f32; 2],
    b_size: [f32; 2],
) -> bool {
    (a_origin[0] - b_origin[0]).abs() <= BOUNDS_TOLERANCE_PX
        && (a_origin[1] - b_origin[1]).abs() <= BOUNDS_TOLERANCE_PX
        && (a_size[0] - b_size[0]).abs() <= BOUNDS_TOLERANCE_PX
        && (a_size[1] - b_size[1]).abs() <= BOUNDS_TOLERANCE_PX
}

#[derive(Clone, Copy)]
struct DisplaySlot {
    active: bool,
    output_id: u32,
    origin: [f32; 2],
    size: [f32; 2],
    last_step_epoch: u64,
    last_render_touch: u64,
    last_touch: u64,
}

impl DisplaySlot {
    const EMPTY: Self = Self {
        active: false,
        output_id: 0,
        origin: [0.0; 2],
        size: [0.0; 2],
        last_step_epoch: 0,
        last_render_touch: 0,
        last_touch: 0,
    };

    #[inline]
    fn matches_layout(&self, output_id: u32, origin: [f32; 2], size: [f32; 2]) -> bool {
        self.active
            && self.output_id == output_id
            && bounds_match(self.origin, self.size, origin, size)
    }
}

/// Strictly zero-initialized world state so LLVM places it in `.bss`
/// (0 bytes in the compiled `.wasm` binary).
struct ArchipelagoWorld {
    displays: [DisplaySlot; MAX_DISPLAYS],
    wall_rows: [[[f32; 4]; MAX_WALLS]; MAX_DISPLAYS],
    step_epoch: u64,
    render_clock: u64,
    touch_clock: u64,
    uploaded_rows: usize,
    uploaded_once: bool,
    outline: VectorPathBuilder<128>,
}

impl ArchipelagoWorld {
    const fn new() -> Self {
        Self {
            displays: [DisplaySlot::EMPTY; MAX_DISPLAYS],
            wall_rows: [[[0.0; 4]; MAX_WALLS]; MAX_DISPLAYS],
            step_epoch: 0,
            render_clock: 0,
            touch_clock: 0,
            uploaded_rows: 0,
            uploaded_once: false,
            outline: VectorPathBuilder::new(),
        }
    }

    fn next_touch(&mut self) -> u64 {
        self.touch_clock = self.touch_clock.wrapping_add(1);
        self.touch_clock
    }

    fn find_by_output(&self, output_id: u32) -> Option<usize> {
        let mut i = 0;
        while i < MAX_DISPLAYS {
            if self.displays[i].active && self.displays[i].output_id == output_id {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    #[inline]
    fn is_step_stale(&self, slot: &DisplaySlot) -> bool {
        self.step_epoch > slot.last_step_epoch + PROTECTED_STEP_EPOCHS
    }

    #[inline]
    fn is_stale(&self, slot: &DisplaySlot) -> bool {
        let step_stale = self.is_step_stale(slot);
        let render_stale = self.render_clock > slot.last_render_touch + PROTECTED_RENDER_TOUCHES;
        step_stale && render_stale
    }

    /// Finds a step-stale slot whose logical bounds already match within
    /// `BOUNDS_TOLERANCE_PX` (CRTC replug of the same display under a new
    /// `output_id`). Never steals a live mirrored peer touched in the current
    /// or previous step epoch.
    fn pick_stale_replug(&self, origin: [f32; 2], size: [f32; 2]) -> Option<usize> {
        let mut best: Option<(usize, u64)> = None;
        let mut i = 0;
        while i < MAX_DISPLAYS {
            let slot = &self.displays[i];
            if slot.active
                && self.is_step_stale(slot)
                && bounds_match(slot.origin, slot.size, origin, size)
                && best.is_none_or(|(_, oldest)| slot.last_touch < oldest)
            {
                best = Some((i, slot.last_touch));
            }
            i += 1;
        }
        best.map(|(idx, _)| idx)
    }

    /// Selects a stale slot for LRU recycling when all `MAX_DISPLAYS` slots are
    /// occupied. Prefers a stale slot whose logical bounds already match (CRTC
    /// replug), then falls back to the least-recently-touched stale slot. Never
    /// evicts any slot that is not both step-stale and render-stale.
    fn pick_stale_victim(&self, origin: [f32; 2], size: [f32; 2]) -> Option<usize> {
        let mut bounds_victim: Option<(usize, u64)> = None;
        let mut lru_victim: Option<(usize, u64)> = None;
        let mut i = 0;
        while i < MAX_DISPLAYS {
            let slot = &self.displays[i];
            if slot.active && self.is_stale(slot) {
                if bounds_match(slot.origin, slot.size, origin, size)
                    && bounds_victim.is_none_or(|(_, best)| slot.last_touch < best)
                {
                    bounds_victim = Some((i, slot.last_touch));
                }
                if lru_victim.is_none_or(|(_, best)| slot.last_touch < best) {
                    lru_victim = Some((i, slot.last_touch));
                }
            }
            i += 1;
        }
        bounds_victim.or(lru_victim).map(|(idx, _)| idx)
    }

    fn touch_slot(&mut self, slot: usize, is_render: bool) {
        let touch = self.next_touch();
        if is_render {
            self.render_clock = self.render_clock.wrapping_add(1);
            self.displays[slot].last_render_touch = self.render_clock;
        } else if self.displays[slot].last_render_touch == 0 {
            // Newly announced displays start at the current render clock so
            // announcing 8 displays in one step protects all 8 until stale.
            self.displays[slot].last_render_touch = self.render_clock;
        }
        self.displays[slot].last_step_epoch = self.step_epoch;
        self.displays[slot].last_touch = touch;
    }

    fn ensure_display(
        &mut self,
        output_id: u32,
        origin: [f32; 2],
        size: [f32; 2],
        is_render: bool,
    ) -> Option<usize> {
        let valid = finite_pair(origin)
            && finite_pair(size)
            && size[0] >= MIN_VIEWPORT_W
            && size[1] >= MIN_VIEWPORT_H;

        if let Some(slot) = self.find_by_output(output_id) {
            if !valid {
                self.displays[slot] = DisplaySlot::EMPTY;
                self.wall_rows[slot] = [[0.0; 4]; MAX_WALLS];
                return None;
            }
            if !self.displays[slot].matches_layout(output_id, origin, size) {
                self.displays[slot].origin = origin;
                self.displays[slot].size = size;
            }
            self.touch_slot(slot, is_render);
            return Some(slot);
        }

        if !valid {
            return None;
        }

        // Reuse a step-stale slot owning matching logical bounds (+/-2 px) on
        // CRTC replug under a new `output_id`, without disturbing live mirrored peers.
        if let Some(slot) = self.pick_stale_replug(origin, size) {
            self.displays[slot].output_id = output_id;
            self.touch_slot(slot, is_render);
            return Some(slot);
        }

        // Prefer a free slot first so mirrored outputs sharing identical bounds
        // each keep their own stable slot across mirror -> unmirror transitions.
        let mut i = 0;
        while i < MAX_DISPLAYS {
            if !self.displays[i].active {
                self.displays[i] = DisplaySlot {
                    active: true,
                    output_id,
                    origin,
                    size,
                    last_step_epoch: self.step_epoch,
                    last_render_touch: self.render_clock,
                    last_touch: 0,
                };
                self.wall_rows[i] = [[0.0; 4]; MAX_WALLS];
                self.touch_slot(i, is_render);
                return Some(i);
            }
            i += 1;
        }

        // All 8 slots are occupied: recycle the least-recently-used stale slot
        // (never evicting any display seen in the current or recent window).
        let victim = self.pick_stale_victim(origin, size)?;
        self.displays[victim] = DisplaySlot {
            active: true,
            output_id,
            origin,
            size,
            last_step_epoch: self.step_epoch,
            last_render_touch: self.render_clock,
            last_touch: 0,
        };
        self.wall_rows[victim] = [[0.0; 4]; MAX_WALLS];
        self.touch_slot(victim, is_render);
        Some(victim)
    }

    fn active_row_span(&self) -> usize {
        let mut max_plus_one = 1;
        let mut i = 0;
        while i < MAX_DISPLAYS {
            if self.displays[i].active {
                max_plus_one = i + 1;
            }
            i += 1;
        }
        max_plus_one
    }

    fn sync_wall_row(&mut self, slot: usize, new_row: &[[f32; 4]; MAX_WALLS]) {
        let changed = !row_bits_eq(&self.wall_rows[slot], new_row);
        if changed {
            self.wall_rows[slot] = *new_row;
        }
        let needed_rows = self.active_row_span();
        if changed || !self.uploaded_once || needed_rows != self.uploaded_rows {
            let flat = self.wall_rows[..needed_rows].as_flattened().as_flattened();
            if write_data_texture(0, MAX_WALLS as u32, needed_rows as u32, flat).is_ok() {
                self.uploaded_rows = needed_rows;
                self.uploaded_once = true;
            }
        }
    }
}

static WORLD: WorldCell<ArchipelagoWorld> = WorldCell::new(ArchipelagoWorld::new());

fn row_bits_eq(a: &[[f32; 4]; MAX_WALLS], b: &[[f32; 4]; MAX_WALLS]) -> bool {
    let mut i = 0;
    while i < MAX_WALLS {
        let mut c = 0;
        while c < 4 {
            if a[i][c].to_bits() != b[i][c].to_bits() {
                return false;
            }
            c += 1;
        }
        i += 1;
    }
    true
}

#[inline]
fn wall_less(a: [f32; 4], b: [f32; 4]) -> bool {
    let mut c = 0;
    while c < 4 {
        if a[c] < b[c] {
            return true;
        }
        if a[c] > b[c] {
            return false;
        }
        c += 1;
    }
    false
}

fn collect_output_walls(origin: [f32; 2], size: [f32; 2]) -> ([[f32; 4]; MAX_WALLS], usize) {
    let logical_w = size[0];
    let logical_h = size[1];
    let short_side = logical_w.min(logical_h);
    let reach_px = short_side * REACH_FRACTION;

    let mut row = [[0.0f32; 4]; MAX_WALLS];
    let mut count = 0usize;

    for win in windows() {
        let [wx, wy, ww, wh] = win.rect;
        if !(wx.is_finite() && wy.is_finite() && ww.is_finite() && wh.is_finite()) {
            continue;
        }
        if ww < MIN_WINDOW_EXTENT || wh < MIN_WINDOW_EXTENT {
            continue;
        }
        let lx = wx - origin[0];
        let ly = wy - origin[1];
        let x0 = lx.max(0.0);
        let y0 = ly.max(0.0);
        let x1 = (lx + ww).min(logical_w);
        let y1 = (ly + wh).min(logical_h);
        let cw = x1 - x0;
        let ch = y1 - y0;
        if cw < MIN_WINDOW_EXTENT || ch < MIN_WINDOW_EXTENT {
            continue;
        }
        let cx = x0 + cw * 0.5;
        let cy = y0 + ch * 0.5;
        let rx_denom = cw * 0.92 + reach_px;
        let ry_denom = ch * 0.92 + reach_px;
        if !(rx_denom > 0.0 && ry_denom > 0.0) {
            continue;
        }
        let hill = [cx, cy, 1.0 / rx_denom, 1.0 / ry_denom];
        // Insertion sort keeps the row order independent of window z-order.
        let mut pos = count;
        while pos > 0 && wall_less(hill, row[pos - 1]) {
            row[pos] = row[pos - 1];
            pos -= 1;
        }
        row[pos] = hill;
        count += 1;
        if count == MAX_WALLS {
            break;
        }
    }

    (row, count)
}

fn step() {
    let _ = WORLD.with(|world| {
        world.step_epoch = world.step_epoch.wrapping_add(1);
        for event in events() {
            if let WorldEvent::DisplayLayoutChanged {
                output_id, bounds, ..
            } = event
            {
                let origin = [bounds[0], bounds[1]];
                let size = [bounds[2], bounds[3]];
                let _ = world.ensure_display(output_id, origin, size, false);
            }
        }
    });
    set_idle();
}

fn render(output_id: u32) {
    let a11y = accessibility();
    // Under Reduce motion Archipelago stays visible (still bathymetry + chart
    // instruments); High contrast and screen effects off silence it cleanly.
    if a11y.high_contrast || a11y.screen_effects_off {
        return;
    }

    let origin = viewport_origin();
    let size = viewport_size();
    let scale = scale_factor();
    if !(finite_pair(origin) && finite_pair(size) && scale.is_finite() && scale > 0.0) {
        return;
    }
    if size[0] < MIN_VIEWPORT_W || size[1] < MIN_VIEWPORT_H {
        return;
    }

    let (walls, wall_count) = collect_output_walls(origin, size);
    let _ = WORLD.with(|world| {
        let Some(slot) = world.ensure_display(output_id, origin, size, true) else {
            return;
        };
        world.sync_wall_row(slot, &walls);

        if let Some(shader_id) = material_id(0) {
            let packed = (slot as f32) * WALL_ROW_STRIDE + (wall_count as f32);
            emit_material_pass(
                DecorationLayer::Background,
                shader_id,
                Rect::new(0.0, 0.0, size[0], size[1]),
                [size[0], size[1], scale, packed],
                None,
            );
        }

        instruments::draw(&mut world.outline, size[0], size[1], scale);
    });
}

seeddesk_theme_sdk::export_world!(step: step, render: render);

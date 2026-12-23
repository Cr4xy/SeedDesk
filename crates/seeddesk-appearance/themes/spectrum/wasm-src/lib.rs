//! Compiled `#![no_std]` WebAssembly world module for the Spectrum theme.
//!
//! Renders a dark optical bench with a graduated rotary stage, an isosceles
//! crown-glass prism, and a collimated white light beam dispersed by Cauchy
//! refraction into spectral rainbow fans that reflect off anonymous open
//! window edges (`windows()`) with glowing mirror rim highlights.
//!
//! A 32-entry display map is decoupled from the 8-cabinet pool following
//! Orangery's `arrange()` policy: mirrored outputs share a cabinet without
//! swapping identifiers, overlapping replacements inherit their predecessor's
//! slot, and cabinets are allocated solely from free slots or overlap
//! inheritance (never evicting an active cabinet or a sole holder). Stationary
//! frames execute zero ray tracing and settle cleanly to `set_idle()`. Under
//! `reduce_motion`, the passive optical bench and beams remain visible with
//! zero wakeups; `high_contrast` and `screen_effects_off` silence cleanly and
//! resume when cleared.

#![no_std]

mod bench;
mod optics;

use optics::{collect_walls, trace_and_pack, TraceScratch, TracedFans, Wall, MAX_FANS, MAX_WALLS};
use seeddesk_theme_sdk::{
    accessibility, emit_material_pass, events, material_id, scale_factor, set_idle,
    set_next_wake_ms, viewport_origin, viewport_size, windows, write_data_texture, DecorationLayer,
    Rect, VectorPathBuilder, WorldCell, WorldEvent, MAX_SANDBOX_WINDOWS,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Maximum displays remembered in the display map, including mirrored peers
/// and displays without a cabinet.
const MAX_DISPLAYS: usize = 32;
/// Maximum concurrent optical-bench cabinets tracked independently.
const MAX_CABINETS: usize = 8;
/// Minimum viewport dimensions large enough for the optical bench.
const MIN_VIEWPORT_W: f32 = 320.0;
const MIN_VIEWPORT_H: f32 = 200.0;
/// Viewport bounds tolerance (+/-2 logical px) so fractional display scales
/// (e.g. 2560 @ 150% -> 1706.67 vs 1707.0) match their cabinet without resets.
const BOUNDS_TOLERANCE_PX: f32 = 2.0;
/// Per-step ray-tracing work budget across cabinets (wall-weighted) so even 8
/// displays x 64 windows stay strictly below 75% of declared per-frame fuel.
const MAX_STEP_TRACE_WORK: usize = 12;

type Extent = [f32; 4];

/// What the material reads of a wavelength in nanometres: `(300 / wavelength)^2`.
/// Glass bends light by about one over its wavelength squared, so the material
/// spreads colours across a fan as the prism does by interpolating this, and
/// takes one inverse square root to turn it back into a colour.
fn dispersion(wavelength: f32) -> f32 {
    let ratio = 300.0 / wavelength.max(1.0);
    ratio * ratio
}

#[inline]
fn bounds_valid(b: Extent) -> bool {
    b[0].is_finite()
        && b[1].is_finite()
        && b[2].is_finite()
        && b[3].is_finite()
        && b[2] >= MIN_VIEWPORT_W
        && b[3] >= MIN_VIEWPORT_H
}

#[inline]
fn bounds_match(a: Extent, b: Extent) -> bool {
    (a[0] - b[0]).abs() <= BOUNDS_TOLERANCE_PX
        && (a[1] - b[1]).abs() <= BOUNDS_TOLERANCE_PX
        && (a[2] - b[2]).abs() <= BOUNDS_TOLERANCE_PX
        && (a[3] - b[3]).abs() <= BOUNDS_TOLERANCE_PX
}

#[inline]
fn overlap(a: Extent, b: Extent) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// One display entry in the decoupled 32-entry display map.
#[derive(Clone, Copy)]
struct Display {
    id: u32,
    bounds: Extent,
    /// Layout generation counter from the last step that announced this display.
    told: u32,
    /// `0` = no cabinet assigned; `1..=MAX_CABINETS` = `cabinet_index + 1`.
    cabinet: u8,
}

impl Display {
    const NONE: Self = Self {
        id: 0,
        bounds: [0.0; 4],
        told: 0,
        cabinet: 0,
    };

    #[inline]
    fn fits(&self) -> bool {
        bounds_valid(self.bounds)
    }

    /// Whether this display now occupies an overlapping different region where
    /// an older display stood.
    fn replaces(&self, other: &Self) -> bool {
        self.fits()
            && self.told != other.told
            && self.told.wrapping_sub(other.told) < u32::MAX / 2
            && !bounds_match(self.bounds, other.bounds)
            && overlap(self.bounds, other.bounds)
    }
}

/// One optical-bench cabinet owned by bounds (never by a single `output_id`),
/// so mirrored displays share it with zero identifier ping-pong.
#[derive(Clone, Copy)]
struct OutputCabinet {
    active: bool,
    bounds: Extent,
    walls: [Wall; MAX_WALLS],
    wall_count: usize,
    traced: bool,
    walls_dirty: bool,
    fans: TracedFans,
}

impl OutputCabinet {
    const EMPTY: Self = Self {
        active: false,
        bounds: [0.0; 4],
        walls: [Wall::ZERO; MAX_WALLS],
        wall_count: 0,
        traced: false,
        walls_dirty: false,
        fans: TracedFans::EMPTY,
    };

    fn assign(&mut self, bounds: Extent) {
        self.active = true;
        self.bounds = bounds;
        self.walls = [Wall::ZERO; MAX_WALLS];
        self.wall_count = 0;
        self.traced = false;
        self.walls_dirty = true;
        self.fans = TracedFans::EMPTY;
    }

    fn clear(&mut self) {
        self.active = false;
        self.bounds = [0.0; 4];
        self.wall_count = 0;
        self.traced = false;
        self.walls_dirty = false;
        self.fans = TracedFans::EMPTY;
    }

    /// Updates cached local walls from session-space window rectangles. Returns
    /// `true` if the effective wall list changed or the cabinet has not traced yet.
    fn sync_walls(&mut self, rects: &[Extent], scratch: &mut [Wall; MAX_WALLS]) -> bool {
        let origin = [self.bounds[0], self.bounds[1]];
        let size = [self.bounds[2], self.bounds[3]];
        let new_count = collect_walls(rects, origin, size, scratch);
        let mut changed = !self.traced || new_count != self.wall_count;
        if !changed {
            let mut i = 0usize;
            while i < new_count {
                if self.walls[i] != scratch[i] {
                    changed = true;
                    break;
                }
                i += 1;
            }
        }
        if changed {
            let mut i = 0usize;
            while i < new_count {
                self.walls[i] = scratch[i];
                i += 1;
            }
            self.wall_count = new_count;
            self.walls_dirty = true;
        }
        changed
    }
}

/// Strictly all-zero initialized world state so LLVM places it in `.bss`
/// (0 bytes in the compiled `.wasm` binary).
struct SpectrumWorld {
    displays: [Display; MAX_DISPLAYS],
    known_displays: usize,
    told: u32,
    cabinets: [OutputCabinet; MAX_CABINETS],
    open_rects: [Extent; MAX_SANDBOX_WINDOWS],
    open_count: usize,
    windows_dirty: bool,
    has_stepped: bool,
    was_suppressed: bool,
    trace_cursor: usize,
    data_texture_dirty: bool,
    wall_scratch: [Wall; MAX_WALLS],
    trace_scratch: TraceScratch,
    /// Stacked RGBA32F staging buffer: 3 rows x 10 fans per active cabinet
    /// (`10x3` = 480 B on 1 display; up to `10x24` = 3840 B across 8 displays).
    tex_buf: [[f32; 4]; MAX_CABINETS * 3 * MAX_FANS],
    path: VectorPathBuilder<128>,
}

impl SpectrumWorld {
    const fn new() -> Self {
        Self {
            displays: [Display::NONE; MAX_DISPLAYS],
            known_displays: 0,
            told: 0,
            cabinets: [OutputCabinet::EMPTY; MAX_CABINETS],
            open_rects: [[0.0; 4]; MAX_SANDBOX_WINDOWS],
            open_count: 0,
            windows_dirty: false,
            has_stepped: false,
            was_suppressed: false,
            trace_cursor: 0,
            data_texture_dirty: false,
            wall_scratch: [Wall::ZERO; MAX_WALLS],
            trace_scratch: TraceScratch::new(),
            tex_buf: [[0.0; 4]; MAX_CABINETS * 3 * MAX_FANS],
            path: VectorPathBuilder::new(),
        }
    }

    /// Records a display in the 32-entry display map, reusing its existing slot
    /// by `id` or recycling the least-valuable entry when full (never evicting
    /// a sole holder of an active cabinet).
    fn note_display(&mut self, id: u32, bounds: Extent) {
        let told = self.told;
        let mut i = 0usize;
        while i < self.known_displays {
            if self.displays[i].id == id {
                self.displays[i].bounds = bounds;
                self.displays[i].told = told;
                return;
            }
            i += 1;
        }
        let place = if self.known_displays < MAX_DISPLAYS {
            let slot = self.known_displays;
            self.known_displays += 1;
            slot
        } else {
            let mut best_idx = 0usize;
            let mut best_key = (false, false, 0u32);
            let mut idx = 0usize;
            while idx < MAX_DISPLAYS {
                let d = self.displays[idx];
                let mut holders = 0usize;
                if d.cabinet != 0 {
                    let mut h = 0usize;
                    while h < MAX_DISPLAYS {
                        if self.displays[h].cabinet == d.cabinet {
                            holders += 1;
                        }
                        h += 1;
                    }
                }
                let not_sole = d.cabinet == 0 || holders > 1;
                let key = (not_sole, d.cabinet == 0, told.wrapping_sub(d.told));
                if idx == 0 || key > best_key {
                    best_key = key;
                    best_idx = idx;
                }
                idx += 1;
            }
            best_idx
        };
        self.displays[place] = Display {
            id,
            bounds,
            told,
            cabinet: 0,
        };
    }

    /// Reconciles the 32-entry display map onto the 8-cabinet pool following
    /// Orangery's exact `arrange()` policy: overlap replacement inheritance and
    /// free-slot allocation only, never evicting an active cabinet.
    fn arrange(&mut self) {
        let known = self.known_displays;
        if known == 0 {
            return;
        }

        // 1. Order displays newest-first so only live displays hide older overlapping ones.
        let mut newest = [0usize; MAX_DISPLAYS];
        let mut i = 0usize;
        while i < known {
            newest[i] = i;
            i += 1;
        }
        i = 1;
        while i < known {
            let key = newest[i];
            let key_age = self.told.wrapping_sub(self.displays[key].told);
            let mut j = i;
            while j > 0 && self.told.wrapping_sub(self.displays[newest[j - 1]].told) > key_age {
                newest[j] = newest[j - 1];
                j -= 1;
            }
            newest[j] = key;
            i += 1;
        }

        let mut shown = [false; MAX_DISPLAYS];
        i = 0;
        while i < known {
            let idx = newest[i];
            let d = self.displays[idx];
            let mut hidden = false;
            let mut k = 0usize;
            while k < known {
                if shown[k] && self.displays[k].replaces(&d) {
                    hidden = true;
                    break;
                }
                k += 1;
            }
            shown[idx] = d.fits() && !hidden;
            i += 1;
        }

        // 2. A newer display overlapping a replaced one inherits its cabinet slot.
        i = 0;
        while i < known {
            let d = self.displays[i];
            if shown[i] && d.cabinet == 0 {
                let mut other = 0usize;
                while other < known {
                    let cab = self.displays[other].cabinet;
                    if !shown[other] && cab != 0 && d.replaces(&self.displays[other]) {
                        let mut taken = false;
                        let mut h = 0usize;
                        while h < known {
                            if shown[h] && self.displays[h].cabinet == cab {
                                taken = true;
                                break;
                            }
                            h += 1;
                        }
                        if !taken {
                            self.displays[i].cabinet = cab;
                            self.displays[other].cabinet = 0;
                            break;
                        }
                    }
                    other += 1;
                }
            }
            i += 1;
        }
        i = 0;
        while i < known {
            if !shown[i] {
                self.displays[i].cabinet = 0;
            }
            i += 1;
        }

        // 3. Reconcile existing cabinets against their current holders; when a
        //    mirrored peer moves away, the staying display retains the cabinet.
        let mut stayed = [false; MAX_CABINETS];
        let mut c = 0usize;
        while c < MAX_CABINETS {
            let tag = (c + 1) as u8;
            let mut first_holder: Option<usize> = None;
            let mut any_stayed = false;
            let mut d = 0usize;
            while d < known {
                if self.displays[d].cabinet == tag {
                    if first_holder.is_none() {
                        first_holder = Some(d);
                    }
                    if self.cabinets[c].active
                        && bounds_match(self.cabinets[c].bounds, self.displays[d].bounds)
                    {
                        any_stayed = true;
                    }
                }
                d += 1;
            }
            let Some(fh) = first_holder else {
                if self.cabinets[c].active {
                    self.cabinets[c].clear();
                    self.data_texture_dirty = true;
                }
                c += 1;
                continue;
            };
            stayed[c] = any_stayed;
            if !any_stayed {
                let new_bounds = self.displays[fh].bounds;
                self.cabinets[c].active = true;
                self.cabinets[c].bounds = new_bounds;
                self.cabinets[c].traced = false;
                self.cabinets[c].walls_dirty = true;
                self.cabinets[c].wall_count = 0;
                self.cabinets[c].fans = TracedFans::EMPTY;
                self.windows_dirty = true;
                self.data_texture_dirty = true;
            }
            c += 1;
        }

        // 4. Attach shown displays with matching bounds (+/-2 px) to the same
        //    cabinet (mirrored displays & CRTC replugs share with zero ping-pong).
        i = 0;
        while i < known {
            if shown[i] {
                let bounds = self.displays[i].bounds;
                let mut found: Option<usize> = None;
                let mut slot = 0usize;
                while slot < MAX_CABINETS {
                    if self.cabinets[slot].active
                        && stayed[slot]
                        && bounds_match(self.cabinets[slot].bounds, bounds)
                    {
                        found = Some(slot);
                        break;
                    }
                    slot += 1;
                }
                if found.is_none() {
                    slot = 0;
                    while slot < MAX_CABINETS {
                        if self.cabinets[slot].active
                            && bounds_match(self.cabinets[slot].bounds, bounds)
                        {
                            found = Some(slot);
                            break;
                        }
                        slot += 1;
                    }
                }
                self.displays[i].cabinet = match found {
                    Some(slot) => (slot + 1) as u8,
                    None => 0,
                };
            }
            i += 1;
        }

        // Release any cabinet left with zero holders after matching.
        c = 0;
        while c < MAX_CABINETS {
            if self.cabinets[c].active {
                let tag = (c + 1) as u8;
                let mut held = false;
                let mut d = 0usize;
                while d < known {
                    if self.displays[d].cabinet == tag {
                        held = true;
                        break;
                    }
                    d += 1;
                }
                if !held {
                    self.cabinets[c].clear();
                    self.data_texture_dirty = true;
                }
            }
            c += 1;
        }

        // 5. Assign free cabinets only to newest waiting displays; never evict
        //    an active cabinet.
        loop {
            let mut free_slot: Option<usize> = None;
            let mut s = 0usize;
            while s < MAX_CABINETS {
                if !self.cabinets[s].active {
                    free_slot = Some(s);
                    break;
                }
                s += 1;
            }
            let Some(slot) = free_slot else {
                break;
            };

            let mut next_wait: Option<usize> = None;
            let mut idx = 0usize;
            while idx < known {
                if shown[idx] && self.displays[idx].cabinet == 0 {
                    let age = self.told.wrapping_sub(self.displays[idx].told);
                    let better = match next_wait {
                        None => true,
                        Some(cur) => age < self.told.wrapping_sub(self.displays[cur].told),
                    };
                    if better {
                        next_wait = Some(idx);
                    }
                }
                idx += 1;
            }
            let Some(next) = next_wait else {
                break;
            };

            let bounds = self.displays[next].bounds;
            self.cabinets[slot].assign(bounds);
            self.windows_dirty = true;
            self.data_texture_dirty = true;

            let tag = (slot + 1) as u8;
            let mut d = 0usize;
            while d < known {
                if shown[d] && bounds_match(self.displays[d].bounds, bounds) {
                    self.displays[d].cabinet = tag;
                }
                d += 1;
            }
        }
    }

    /// Reads the authoritative open window list directly from the host.
    fn sync_windows_from_host(&mut self) {
        let mut count = 0usize;
        let mut changed = false;
        for win in windows() {
            if count >= MAX_SANDBOX_WINDOWS {
                break;
            }
            if count >= self.open_count || self.open_rects[count] != win.rect {
                changed = true;
            }
            self.open_rects[count] = win.rect;
            count += 1;
        }
        if count != self.open_count {
            changed = true;
        }
        self.open_count = count;
        if changed {
            self.windows_dirty = true;
        }
    }

    fn find_cabinet_for_bounds(&self, bounds: Extent) -> Option<usize> {
        let mut i = 0usize;
        while i < MAX_CABINETS {
            if self.cabinets[i].active && bounds_match(self.cabinets[i].bounds, bounds) {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    fn display_known_at(&self, id: u32, bounds: Extent) -> bool {
        let mut i = 0usize;
        while i < self.known_displays {
            if self.displays[i].id == id && bounds_match(self.displays[i].bounds, bounds) {
                return true;
            }
            i += 1;
        }
        false
    }

    fn trace_cabinet(&mut self, slot: usize) {
        let cab = &self.cabinets[slot];
        if !cab.active {
            return;
        }
        let w = cab.bounds[2];
        let h = cab.bounds[3];
        let wall_count = cab.wall_count;
        let mut local_walls = [Wall::ZERO; MAX_WALLS];
        let mut k = 0usize;
        while k < wall_count {
            local_walls[k] = cab.walls[k];
            k += 1;
        }
        let traced = trace_and_pack(w, h, &local_walls[..wall_count], &mut self.trace_scratch);
        let cab_mut = &mut self.cabinets[slot];
        cab_mut.fans = traced;
        cab_mut.traced = true;
        cab_mut.walls_dirty = false;
        self.data_texture_dirty = true;
    }

    /// Uploads the stacked RGBA32F fan atlas to data texture slot 0 when dirty.
    /// Height is `3` (`10x3` = 480 B) for a single display and `3 * (highest + 1)`
    /// (up to `10x24` = 3840 B) across up to 8 displays, preventing multi-display
    /// slot clobbering and revision thrashing out of `ReusedIdle`.
    fn flush_data_texture(&mut self) {
        if !self.data_texture_dirty {
            return;
        }
        let mut highest_plus_one = 0usize;
        let mut i = 0usize;
        while i < MAX_CABINETS {
            if self.cabinets[i].active {
                highest_plus_one = i + 1;
            }
            i += 1;
        }
        if highest_plus_one == 0 {
            self.data_texture_dirty = false;
            return;
        }

        let total_texels = highest_plus_one * 3 * MAX_FANS;
        let mut t = 0usize;
        while t < total_texels {
            self.tex_buf[t] = [0.0; 4];
            t += 1;
        }

        let mut slot = 0usize;
        while slot < highest_plus_one {
            let cab = &self.cabinets[slot];
            if cab.active && cab.traced {
                let row0 = (slot * 3) * MAX_FANS;
                let row1 = (slot * 3 + 1) * MAX_FANS;
                let row2 = (slot * 3 + 2) * MAX_FANS;
                let count = cab.fans.count.min(MAX_FANS);
                let mut f = 0usize;
                while f < count {
                    let fan = cab.fans.fans[f];
                    self.tex_buf[row0 + f] = [fan.p0[0], fan.p0[1], fan.p1[0], fan.p1[1]];
                    self.tex_buf[row1 + f] = [fan.q0[0], fan.q0[1], fan.q1[0], fan.q1[1]];
                    self.tex_buf[row2 + f] = [
                        dispersion(fan.lam_lo),
                        dispersion(fan.lam_hi),
                        fan.energy,
                        fan.flags,
                    ];
                    f += 1;
                }
            }
            slot += 1;
        }

        let floats = self.tex_buf[..total_texels].as_flattened();
        let height = (highest_plus_one * 3) as u32;
        if write_data_texture(0, MAX_FANS as u32, height, floats).is_ok() {
            self.data_texture_dirty = false;
        }
    }

    fn step(&mut self) {
        let mut layout_changed = false;
        for event in events() {
            if let WorldEvent::DisplayLayoutChanged {
                output_id, bounds, ..
            } = event
            {
                if !layout_changed {
                    self.told = self.told.wrapping_add(1);
                    layout_changed = true;
                }
                self.note_display(output_id, bounds);
            }
        }
        if layout_changed {
            self.arrange();
        }

        let a11y = accessibility();
        if a11y.high_contrast || a11y.screen_effects_off {
            self.was_suppressed = true;
            set_idle();
            return;
        }

        self.sync_windows_from_host();
        self.has_stepped = true;
        if self.was_suppressed {
            self.windows_dirty = true;
            self.was_suppressed = false;
        }

        // Sync local walls for every active cabinet when open windows changed
        // or a cabinet has not observed walls yet.
        let need_wall_sync =
            self.windows_dirty || self.cabinets.iter().any(|c| c.active && !c.traced);
        if need_wall_sync {
            let rect_count = self.open_count;
            let mut i = 0usize;
            while i < MAX_CABINETS {
                if self.cabinets[i].active {
                    let _ = self.cabinets[i]
                        .sync_walls(&self.open_rects[..rect_count], &mut self.wall_scratch);
                }
                i += 1;
            }
            self.windows_dirty = false;
        }

        // Re-trace only cabinets whose intersecting window walls actually changed,
        // respecting a per-step work budget across 8 displays x 64 windows.
        let mut work_used = 0usize;
        let mut any_remaining_dirty = false;
        let start = self.trace_cursor % MAX_CABINETS;
        let mut offset = 0usize;
        while offset < MAX_CABINETS {
            let slot = (start + offset) % MAX_CABINETS;
            if self.cabinets[slot].active
                && (self.cabinets[slot].walls_dirty || !self.cabinets[slot].traced)
            {
                let cost = 4 + self.cabinets[slot].wall_count;
                if work_used == 0 || work_used + cost <= MAX_STEP_TRACE_WORK {
                    self.trace_cabinet(slot);
                    work_used += cost;
                    self.trace_cursor = (slot + 1) % MAX_CABINETS;
                } else {
                    any_remaining_dirty = true;
                }
            }
            offset += 1;
        }

        self.flush_data_texture();

        if any_remaining_dirty {
            set_next_wake_ms(0);
        } else {
            set_idle();
        }
    }

    fn render(&mut self, output_id: u32) {
        // Passive optical bench stays visible under `reduce_motion` (0 wakes),
        // while `high_contrast` and `screen_effects_off` silence cleanly.
        let a11y = accessibility();
        if a11y.high_contrast || a11y.screen_effects_off {
            return;
        }

        let origin = viewport_origin();
        let size = viewport_size();
        let here = [origin[0], origin[1], size[0], size[1]];
        if !bounds_valid(here) {
            return;
        }

        let slot = match self.find_cabinet_for_bounds(here) {
            Some(slot) => slot,
            None => {
                // If this display was already reconciled without a cabinet, or all
                // 8 cabinets are already live, stay cleanly empty without bumping
                // `told` or evicting any live display.
                if self.display_known_at(output_id, here) {
                    return;
                }
                self.note_display(output_id, here);
                self.arrange();
                let Some(slot) = self.find_cabinet_for_bounds(here) else {
                    return;
                };
                slot
            }
        };

        if !self.has_stepped {
            self.sync_windows_from_host();
            self.has_stepped = true;
        }
        if !self.cabinets[slot].traced || self.cabinets[slot].walls_dirty {
            let rect_count = self.open_count;
            let _ = self.cabinets[slot]
                .sync_walls(&self.open_rects[..rect_count], &mut self.wall_scratch);
            self.trace_cabinet(slot);
        }
        self.flush_data_texture();

        // 1. Dark optical bench, graduated rotary stage, and crown-glass prism.
        bench::draw_bench(size[0], size[1], &mut self.path);

        // 2. Dynamic collimated white beam, prism caustic, dispersed spectral fans,
        //    and mirror rim highlights via the theme-name-invariant LivingBackground shader.
        if let Some(shader_id) = material_id(0) {
            let fans = self.cabinets[slot].fans;
            let scale = scale_factor();
            let packed = (fans.count as f32)
                + (slot as f32) * 32.0
                + if fans.white_blocked { 256.0 } else { 0.0 };
            let _ = emit_material_pass(
                DecorationLayer::Background,
                shader_id,
                Rect::new(0.0, 0.0, size[0], size[1]),
                [size[0], size[1], scale, packed],
                None,
            );
        }
    }
}

static WORLD: WorldCell<SpectrumWorld> = WorldCell::new(SpectrumWorld::new());

fn step() {
    WORLD.with(SpectrumWorld::step);
}

fn render(output_id: u32) {
    WORLD.with(|world| world.render(output_id));
}

seeddesk_theme_sdk::export_world!(step: step, render: render);

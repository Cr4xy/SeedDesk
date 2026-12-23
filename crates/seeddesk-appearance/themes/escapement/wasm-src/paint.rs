//! Renders the gear train, flywheel pawl, and inner-margin rail into a
//! `PanelBarSpare` chrome slot across all four bar edges.
//!
//! Uses native SDF boxes for the case backing, rail hairline, wheel rims,
//! circular hubs, cutouts, and ratchet pins, plus lean bevel-joined stroked
//! vector paths for round-tipped gear teeth, spokes, backlash slot, and pawl.

use seeddesk_theme_kit::math::{sin_cos, TAU};
use seeddesk_theme_sdk::{
    emit_sdf_box, rgba_u32, scale_factor, viewport_size, ChromeSlot, Group, LineCap, LineJoin,
    PathStyle, Rect, Stroke, VectorPathBuilder,
};

use crate::train::{rem_euclid_f64, Train, BACKLASH, FLYWHEEL_TEETH, MAX_PINIONS, TEETH};

/// Maximum vector tile dimension kept below the host's 2048 px tile ceiling.
const MAX_CASE_DEVICE_PX: f32 = 1_900.0;
/// Minimum bar depth in logical pixels (inset 24 px bar is 22 px).
const MIN_BAR_DEPTH: f32 = 16.0;
/// The most teeth one wheel may have.
const MAX_GEAR_TEETH: usize = 24;

#[derive(Clone, Copy)]
struct Ink([u8; 3]);

const GROUND: Ink = Ink([0x0b, 0x1a, 0x20]);
const METAL: Ink = Ink([0xef, 0xbc, 0x6b]);
const ENAMEL: Ink = Ink([0x58, 0xef, 0xcb]);
const INDEX: Ink = Ink([0xff, 0xf2, 0xd0]);

const RIM: Ink = GROUND.blend(METAL, 143); // 0.56
const SHADE: Ink = GROUND.blend(METAL, 64); // 0.25
const TRACE: Ink = GROUND.blend(ENAMEL, 184); // 0.72

impl Ink {
    const fn blend(self, other: Self, amount: u16) -> Self {
        const fn ch(a: u8, b: u8, amount: u16) -> u8 {
            ((a as u16 * (256 - amount) + b as u16 * amount + 128) >> 8) as u8
        }
        Self([
            ch(self.0[0], other.0[0], amount),
            ch(self.0[1], other.0[1], amount),
            ch(self.0[2], other.0[2], amount),
        ])
    }

    const fn packed(self) -> u32 {
        rgba_u32(self.0[0], self.0[1], self.0[2], 255)
    }

    fn rgba(self) -> [f32; 4] {
        [
            f32::from(self.0[0]) / 255.0,
            f32::from(self.0[1]) / 255.0,
            f32::from(self.0[2]) / 255.0,
            1.0,
        ]
    }
}

struct Strip {
    case: Rect,
    depth: f32,
    side: bool,
    flip: bool,
    scale: f32,
    group: Group,
}

impl Strip {
    /// Converts strip-local `(along, across)` coordinates to output-local logical
    /// pixels, with `across = 0` on the bar's inner desktop-facing edge.
    fn pt(&self, along: f32, across: f32) -> [f32; 2] {
        let across_screen = if self.flip {
            self.depth - across
        } else {
            across
        };
        if self.side {
            [self.case.x + across_screen, self.case.y + along]
        } else {
            [self.case.x + along, self.case.y + across_screen]
        }
    }

    fn disc(&self, along: f32, across: f32, radius: f32, ink: Ink) {
        if !radius.is_finite() || radius <= 0.05 {
            return;
        }
        let [cx, cy] = self.pt(along, across);
        if !cx.is_finite() || !cy.is_finite() {
            return;
        }
        let rect = Rect::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0);
        emit_sdf_box(self.group, rect, radius, ink.rgba());
    }

    fn local_bar(&self, along0: f32, across0: f32, along1: f32, across1: f32, ink: Ink) {
        let a = self.pt(along0, across0);
        let b = self.pt(along1, across1);
        let x0 = a[0].min(b[0]);
        let y0 = a[1].min(b[1]);
        let w = (a[0] - b[0]).abs();
        let h = (a[1] - b[1]).abs();
        if w.is_finite() && h.is_finite() && w > 0.05 && h > 0.05 {
            emit_sdf_box(self.group, Rect::new(x0, y0, w, h), 0.0, ink.rgba());
        }
    }

    fn stroke_line(&self, a: [f32; 2], b: [f32; 2], width: f32, ink: Ink) {
        if !width.is_finite() || width <= 0.0 {
            return;
        }
        let p0 = self.pt(a[0], a[1]);
        let p1 = self.pt(b[0], b[1]);
        let dx = p1[0] - p0[0];
        let dy = p1[1] - p0[1];
        if !dx.is_finite() || !dy.is_finite() || dx * dx + dy * dy <= 1.0e-6 {
            return;
        }
        let mut path = VectorPathBuilder::<4>::new();
        path.move_to(p0).line_to(p1);
        let stroke = Stroke {
            rgba: ink.packed(),
            width: width.max(1.0 / self.scale),
            cap: LineCap::Round,
            join: LineJoin::Bevel,
            miter_limit: 4.0,
        };
        let _ = path.emit_in(self.group, &PathStyle::stroked(stroke));
    }

    fn stroke_pair(&self, a: ([f32; 2], [f32; 2]), b: ([f32; 2], [f32; 2]), width: f32, ink: Ink) {
        if !width.is_finite() || width <= 0.0 {
            return;
        }
        let mut path = VectorPathBuilder::<8>::new();
        for (start, end) in [a, b] {
            let p0 = self.pt(start[0], start[1]);
            let p1 = self.pt(end[0], end[1]);
            let dx = p1[0] - p0[0];
            let dy = p1[1] - p0[1];
            if dx.is_finite() && dy.is_finite() && dx * dx + dy * dy > 1.0e-6 {
                path.move_to(p0).line_to(p1);
            }
        }
        if path.is_empty() {
            return;
        }
        let stroke = Stroke {
            rgba: ink.packed(),
            width: width.max(1.0 / self.scale),
            cap: LineCap::Round,
            join: LineJoin::Bevel,
            miter_limit: 4.0,
        };
        let _ = path.emit_in(self.group, &PathStyle::stroked(stroke));
    }

    /// Emits a toothed wheel as the instrument always drew it: a round rim
    /// below the pitch circle and one round-tipped radial stroke per tooth,
    /// leaving running clearance for the neighbouring wheel's tips.
    fn gear_body(
        &self,
        cx: f32,
        cy: f32,
        teeth: u8,
        mesh_angle: f32,
        r: f32,
        module: f32,
        ink: Ink,
    ) {
        let count = usize::from(teeth);
        if !(4..=MAX_GEAR_TEETH).contains(&count) {
            return;
        }
        let r_rim = r - 0.66 * module;
        let r_root = r - 0.78 * module;
        let r_tip = r - 0.04 * module;
        if r_root <= 0.1 || r_tip <= r_root {
            return;
        }
        self.disc(cx, cy, r_rim, ink);

        let pitch = TAU / f32::from(teeth);
        let mut path = VectorPathBuilder::<{ 2 * MAX_GEAR_TEETH }>::new();
        for j in 0..count {
            let (s, c) = sin_cos(mesh_angle + j as f32 * pitch);
            path.move_to(self.pt(cx + c * r_root, cy + s * r_root))
                .line_to(self.pt(cx + c * r_tip, cy + s * r_tip));
        }
        let stroke = Stroke {
            rgba: ink.packed(),
            width: (1.22 * module).max(1.0 / self.scale),
            cap: LineCap::Round,
            join: LineJoin::Bevel,
            miter_limit: 4.0,
        };
        let _ = path.emit_in(self.group, &PathStyle::stroked(stroke));
    }
}

fn finite_rect(rect: Rect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

fn intersects_viewport(rect: Rect, vp: [f32; 2]) -> bool {
    rect.x < vp[0] && rect.x + rect.width > 0.0 && rect.y < vp[1] && rect.y + rect.height > 0.0
}

fn spoke_at(cx: f32, cy: f32, theta: f32, len: f32) -> [f32; 2] {
    let (s, c) = sin_cos(theta);
    [cx + c * len, cy + s * len]
}

/// Draws the clockwork instrument into `slot` if it fits.
pub fn draw_slot(slot: &ChromeSlot, train: &Train, pinions: usize, active_pinion: usize) {
    if pinions == 0 || pinions > MAX_PINIONS || !finite_rect(slot.bounds) {
        return;
    }
    let vp = viewport_size();
    if !vp[0].is_finite() || !vp[1].is_finite() || vp[0] <= 0.0 || vp[1] <= 0.0 {
        return;
    }

    let edge = slot.edge_flags & 3;
    let side = edge >= 2;
    let flip = edge == 1 || edge == 2;
    let (available, depth) = if side {
        (slot.bounds.height, slot.bounds.width)
    } else {
        (slot.bounds.width, slot.bounds.height)
    };

    let mut tooth_sum: u32 = u32::from(FLYWHEEL_TEETH);
    for &t in &TEETH[..pinions] {
        tooth_sum += u32::from(t);
    }
    let total_units = (tooth_sum + 14) as f32;
    if depth < MIN_BAR_DEPTH || available < total_units {
        return;
    }

    let raw_scale = scale_factor();
    let scale = if raw_scale.is_finite() && raw_scale > 0.25 {
        raw_scale
    } else {
        1.0
    };
    let max_case_len = MAX_CASE_DEVICE_PX / scale.max(1.0);
    let length = ((total_units * depth / 25.0).min(available)).min(max_case_len);
    let module = (depth / 24.0).min(length / total_units);
    if !module.is_finite() || module <= 0.25 {
        return;
    }

    let case = if side {
        Rect::new(slot.bounds.x, slot.bounds.y, depth, length)
    } else {
        Rect::new(slot.bounds.x, slot.bounds.y, length, depth)
    };
    if !intersects_viewport(case, vp) {
        return;
    }

    let Some(group) = slot.emit_group(1.0) else {
        return;
    };

    // Opaque case plate matching the legacy face background.
    emit_sdf_box(group, case, 0.0, GROUND.rgba());

    let strip = Strip {
        case,
        depth,
        side,
        flip,
        scale,
        group,
    };

    // Draw the inner-margin rail along `slot.anchor` only when `anchor` has
    // positive extent and lies on screen.
    let anchor = slot.anchor;
    let has_anchor = finite_rect(anchor) && intersects_viewport(anchor, vp);
    let rail_metrics = if has_anchor {
        let (rail_len, rail_depth) = if side {
            (anchor.height, anchor.width)
        } else {
            (anchor.width, anchor.height)
        };
        let half = rail_depth * 0.5;
        let line = (half * 0.59).max(1.0 / scale).min(rail_depth);
        let terminal = (half * 0.9).min(module).min(rail_len * 0.5);
        draw_rail(group, anchor, side, half, line, terminal);

        let face_half = if side {
            let cx = anchor.x + anchor.width * 0.5;
            if flip {
                (case.x + depth) - cx
            } else {
                cx - case.x
            }
        } else {
            let cy = anchor.y + anchor.height * 0.5;
            if flip {
                (case.y + depth) - cy
            } else {
                cy - case.y
            }
        };
        Some((face_half, line, terminal))
    } else {
        None
    };

    let y = depth * 0.5 + 0.7 * module;
    let mut x = 3.5 * module;
    let total_wheels = pinions + 1;

    for i in 0..total_wheels {
        let is_flywheel = i == pinions;
        let n = if is_flywheel {
            FLYWHEEL_TEETH
        } else {
            TEETH[i]
        };
        let is_active = !is_flywheel && i == active_pinion;
        let mesh = train.pinion(i);
        let phase = if is_flywheel { train.flywheel(i) } else { mesh };
        let pitch = TAU / f32::from(n);
        let nf = f64::from(n);
        let angle = rem_euclid_f64(phase, nf) as f32 * pitch;
        let mesh_angle = rem_euclid_f64(mesh, nf) as f32 * pitch;
        let r = f32::from(n) * module * 0.5;
        x += r;

        let ring = if is_active {
            ENAMEL
        } else if is_flywheel {
            INDEX
        } else {
            METAL
        };

        if is_active {
            if let Some((raw_half, line, terminal)) = rail_metrics {
                let half = raw_half.clamp(line * 0.5, (y - r).max(line * 0.5));
                let half_line = line * 0.5;
                strip.local_bar(
                    0.0,
                    half - half_line,
                    x + half_line,
                    half + half_line,
                    TRACE,
                );
                let drop_end = (y - r).max(half + half_line);
                if drop_end > half {
                    strip.local_bar(
                        x - half_line,
                        half - half_line,
                        x + half_line,
                        drop_end,
                        TRACE,
                    );
                }
                strip.disc(x, half, terminal, ENAMEL);
                strip.disc(x, half, terminal * 0.44, GROUND);
            }
        }

        // Gear rim and round-tipped teeth.
        strip.gear_body(x, y, n, mesh_angle, r, module, ring);
        // Inner wheel recess.
        strip.disc(x, y, r - 1.68 * module, GROUND);

        if is_flywheel {
            strip.disc(x, y, r - 2.2 * module, SHADE);
            strip.disc(x, y, r - 3.15 * module, GROUND);

            // 18 ratchet notches around the flywheel track.
            let notch_shift = if i % 2 == 0 { 0.0 } else { 0.5 };
            for notch in 0..n {
                let a = angle + (f32::from(notch) + notch_shift) * pitch;
                let p = spoke_at(x, y, a, r - 2.2 * module);
                strip.disc(p[0], p[1], 0.42 * module, METAL);
            }

            // Spring-loaded ratchet pawl lifting over passing tooth crowns.
            let wheel_frac = rem_euclid_f64(train.wheel.position, 1.0) as f32;
            let (_, cos_lift) = sin_cos(wheel_frac * TAU);
            let lift = (1.0 - cos_lift) * 0.9 * module;
            let pivot = [x + r + 6.6 * module, y - 5.6 * module];
            let tip = [x + r - 2.1 * module + lift, y];
            let knee = [tip[0] + 2.3 * module, tip[1] - 0.3 * module];
            strip.stroke_line(knee, pivot, 2.1 * module, GROUND);
            strip.stroke_line(knee, pivot, 1.35 * module, METAL);
            strip.stroke_line(tip, knee, 1.4 * module, ENAMEL);
            strip.disc(pivot[0], pivot[1], 2.4 * module, SHADE);
            strip.disc(pivot[0], pivot[1], 1.78 * module, METAL);
            strip.disc(pivot[0], pivot[1], 1.14 * module, GROUND);
            strip.disc(pivot[0], pivot[1], 0.54 * module, INDEX);
        }

        // Three spokes: primary accented spoke + two rim spokes combined in one path.
        let spoke_len = r - 1.55 * module;
        if spoke_len > 0.1 {
            let primary_ink = if is_flywheel { ENAMEL } else { INDEX };
            strip.stroke_line(
                [x, y],
                spoke_at(x, y, angle, spoke_len),
                1.22 * module,
                primary_ink,
            );
            let s1 = spoke_at(x, y, angle + TAU / 3.0, spoke_len);
            let s2 = spoke_at(x, y, angle + TAU * 2.0 / 3.0, spoke_len);
            strip.stroke_pair(([x, y], s1), ([x, y], s2), 0.86 * module, RIM);
        }

        // Hub collar and bore.
        strip.disc(x, y, 1.82 * module, ring);
        strip.disc(x, y, 0.92 * module, GROUND);

        // Backlash slot & pin on flywheel, or index pin on pinion.
        if is_flywheel {
            let reach = pitch * (BACKLASH as f32) * 0.5;
            let cut_r = r - 1.25 * module;
            let p_a = spoke_at(x, y, angle - reach, cut_r);
            let p_b = spoke_at(x, y, angle + reach, cut_r);
            strip.stroke_line(p_a, p_b, 1.65 * module, GROUND);
            let pin_pt = spoke_at(x, y, mesh_angle, cut_r);
            strip.disc(pin_pt[0], pin_pt[1], 0.73 * module, ENAMEL);
        } else {
            let pin_pt = spoke_at(x, y, mesh_angle, r - 1.1 * module);
            strip.disc(
                pin_pt[0],
                pin_pt[1],
                0.72 * module,
                if is_active { GROUND } else { INDEX },
            );
        }

        x += r;
    }
}

fn draw_rail(group: Group, anchor: Rect, side: bool, half: f32, line: f32, terminal: f32) {
    if side {
        let cx = anchor.x + anchor.width * 0.5;
        let start_y = anchor.y + half.min(anchor.height * 0.5);
        let end_y = anchor.y + anchor.height;
        if end_y > start_y && line > 0.05 {
            emit_sdf_box(
                group,
                Rect::new(cx - line * 0.5, start_y, line, end_y - start_y),
                0.0,
                TRACE.rgba(),
            );
        }
        if terminal > 0.05 {
            emit_sdf_box(
                group,
                Rect::new(
                    cx - terminal,
                    start_y - terminal,
                    terminal * 2.0,
                    terminal * 2.0,
                ),
                terminal,
                ENAMEL.rgba(),
            );
            let hole = terminal * 0.44;
            if hole > 0.05 {
                emit_sdf_box(
                    group,
                    Rect::new(cx - hole, start_y - hole, hole * 2.0, hole * 2.0),
                    hole,
                    GROUND.rgba(),
                );
            }
        }
    } else {
        let cy = anchor.y + anchor.height * 0.5;
        let start_x = anchor.x + half.min(anchor.width * 0.5);
        let end_x = anchor.x + anchor.width;
        if end_x > start_x && line > 0.05 {
            emit_sdf_box(
                group,
                Rect::new(start_x, cy - line * 0.5, end_x - start_x, line),
                0.0,
                TRACE.rgba(),
            );
        }
        if terminal > 0.05 {
            emit_sdf_box(
                group,
                Rect::new(
                    start_x - terminal,
                    cy - terminal,
                    terminal * 2.0,
                    terminal * 2.0,
                ),
                terminal,
                ENAMEL.rgba(),
            );
            let hole = terminal * 0.44;
            if hole > 0.05 {
                emit_sdf_box(
                    group,
                    Rect::new(start_x - hole, cy - hole, hole * 2.0, hole * 2.0),
                    hole,
                    GROUND.rgba(),
                );
            }
        }
    }
}

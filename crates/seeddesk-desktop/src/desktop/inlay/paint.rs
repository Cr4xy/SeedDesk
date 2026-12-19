//! The cabinet is a small opaque wash, its veneers device-sized and
//! reusable. Only the single piece in flight needs fresh pixels.

use super::*;
use fit::Cell::{Hole, Joint, Stud};

type Ink = [u8; 4];
type Image = Arc<RasterImage>;

fn image(width: usize, pixels: Vec<Ink>) -> Image {
    let height = (pixels.len() / width) as u32;
    let width = width as u32;
    let pixels = pixels.into_flattened();
    Arc::new(RasterImage {
        id: raster_image_identity(width, height, &pixels),
        width,
        height,
        pixels: pixels.into(),
    })
}

fn mix(a: Ink, b: Ink, t: f32) -> Ink {
    let t = t.clamp(0., 1.);
    std::array::from_fn(|i| (a[i] as f32 + t * (b[i] as f32 - a[i] as f32)) as u8)
}

fn turned(tile: &Image) -> Image {
    let (w, h) = (tile.width as usize, tile.height as usize);
    let mut pixels = vec![[0; 4]; w * h];
    for (i, c) in tile.pixels.as_chunks::<4>().0.iter().enumerate() {
        pixels[i % w * h + i / w] = *c;
    }
    image(h, pixels)
}

fn fleck(x: usize, y: usize) -> f32 {
    let n = (x as u32).wrapping_add((y as u32).wrapping_mul(719));
    let n = (n ^ (n >> 9)).wrapping_mul(0x9e3779b9);
    ((n ^ (n >> 11)) & 255) as f32 / 255.
}

fn cabinet(output: OutputGrid, grid: Grid, spec: Inlay) -> RasterSceneElement {
    let [ink, dark, wood, _, metal, _] = spec.materials.map(|c| c.to_rgba());
    let mut pixels = Vec::with_capacity(160 * 112);
    let left = (grid.left - output.output.x) as f32;
    let top = (grid.top - output.output.y) as f32;
    for j in 0..112 {
        let y = (j as f32 + 0.5) / 112.;
        for i in 0..160 {
            let x = (i as f32 + 0.5) / 160.;
            let u = x * output.output.width as f32 - left;
            let v = y * output.output.height as f32 - top;
            let edge = u
                .min(grid.cols as f32 * grid.pitch as f32 - u)
                .min(v.min(grid.rows as f32 * grid.pitch as f32 - v));
            let grain = fleck(i / 20, j) * 0.14 + fleck(i, j) * 0.06;
            let sheen = 1. / (1. + (3. * x + 1.7 * y - 1.35).powi(2));
            let mut c = mix(ink, dark, grain + 0.24 * sheen);
            if edge < 0. {
                c = mix(c, wood, grain + sheen * 0.18);
                c = mix(
                    c,
                    metal,
                    (1. - (edge + 7.).abs() / 4.).max(0.) * (0.35 + 0.38 * sheen),
                );
            }
            pixels.push(c);
        }
    }
    RasterSceneElement {
        rectangle: SceneRect::from_logical(output.output),
        image: image(160, pixels),
        pointer_opaque: false,
        solid_elements_before: 0,
    }
}

/// A turned bezel with a nacre cabochon. The highlight crosses the
/// growth bands rather than following them.
fn stud(side: usize, spec: Inlay) -> Image {
    let [ink, dark, wood, _, brass, pearl] = spec.materials.map(|c| c.to_rgba());
    let mut pixels = Vec::with_capacity(side * side);
    for j in 0..side {
        let y = (j as f32 + 0.5) / side as f32 - 0.5;
        for i in 0..side {
            let x = (i as f32 + 0.5) / side as f32 - 0.5;
            let d = (x * x + y * y).sqrt();
            let light = (0.52 - x - y).clamp(0., 1.);
            let flicker = (x * 17. + y * 45. + (x * 24. + y * 8.).sin() * 1.7).sin();
            let gold = mix(dark, brass, light + 0.2);
            let mut c = mix(ink, dark, light * 0.55 + fleck(i / 25, j) * 0.29);
            if d < 0.235 {
                let shell = mix(pearl, mix(wood, pearl, 0.53), 0.37 + 0.36 * flicker);
                c = mix(ink, shell, 1.08 + light * 0.47 - d * 2.6);
                c = mix(
                    c,
                    pearl,
                    1.3 - 11. * ((x + 0.074).powi(2) + (y + 0.092).powi(2)).sqrt(),
                );
            } else if d < 0.248 {
                c = ink;
            } else if d < 0.295 || (d - 0.34).abs() < 0.008 {
                c = mix(gold, pearl, (0.5 - 75. * (d - 0.281).abs()).max(0.));
            } else if d < 0.321 {
                c = ink;
            } else if x.abs() + y.abs() < 0.472 && d > 0.354 {
                c = if x * y > 0. { gold } else { wood };
            }
            if x.abs().max(y.abs()) > 0.474 {
                c = ink;
            }
            pixels.push(c);
        }
    }
    image(side, pixels)
}

/// Shade one stamp for all three veneers, then map its bands to the
/// requested stock. The density of the carving is independent of output
/// scale. This bounds the cost of the curved fibres, rings and engraving.
fn stamp(motif: Motif, side: usize) -> Vec<u8> {
    let mut stamp = Vec::with_capacity(side * side * 2);
    for j in 0..side {
        let y = (j as f32 + 0.5) / side as f32 - 0.5;
        let v = y.abs();
        for i in 0..2 * side {
            let x = (i as f32 + 0.5) / side as f32 - 1.;
            let u = x.abs();
            let end = 1. - u;
            let edge = end
                .min(0.5 - v)
                .min((end + 0.5 - v - 0.065) * std::f32::consts::FRAC_1_SQRT_2);
            let sheen = (0.54 - 0.22 * x - 0.45 * y).clamp(0., 1.);
            let glint = (1. - (x + 0.31 + y * 0.43).abs() * 3.2).max(0.);
            let brass = 0.16 + 0.79 * sheen + glint * 0.28;
            let gold = |t: f32| 192 + (t * 44.).clamp(0., 63.) as u8;
            if edge < 0.052 {
                let lit = if end < 0.5 - v { x } else { y };
                stamp.push(if edge < 0.012 || edge > 0.036 {
                    128
                } else if lit < 0. {
                    gold(brass)
                } else {
                    129
                });
                continue;
            }

            // Countersunk brass at the centre and both shoulders.
            let d = (end - 0.246).abs().min(u).powi(2) + v * v;
            if d < 0.059 * 0.059 {
                stamp.push(if d > 0.045 * 0.045 {
                    128
                } else {
                    gold(brass + 0.28 - 6. * y)
                });
                continue;
            }
            let a = match motif {
                Motif::Compass => (u * 0.61 + v).min(u + v * 0.48),
                Motif::Ribbon => (y - 0.186 * (6.2 * x).sin()).abs() + 0.24 * u,
            };
            if a < 0.313 {
                stamp.push(if a > 0.292 {
                    128
                } else if a > 0.272 {
                    gold(brass + 0.3)
                } else if a > 0.227 {
                    129
                } else if (x * y > 0.) ^ (u > v) {
                    gold(0.46 + sheen * 0.54)
                } else {
                    130 + (sheen * 61.) as u8
                });
                continue;
            }
            // The mitre cuts the straight fibres across the growth rings.
            let seam = end - 0.136 - 0.12 * v;
            if seam.abs() < 0.009 || (v - 0.409).abs() < 0.009 {
                stamp.push(gold(brass * 0.66));
                continue;
            }
            let ring = if seam < 0. {
                ((y + 0.12).powi(2) * 0.74 + (end + 0.17).powi(2)).sqrt() * 25.
            } else {
                y * 18. + (x * 4.6 + y * 7.).sin() * 0.49 + (x * 2.4).sin() * 0.7
            };
            let ripple = (ring * std::f32::consts::TAU).sin();
            let pore = fleck(i / 14, (ring * 8. + 256.) as usize);
            let noise = fleck(i, j);
            let mut t =
                0.11 + 0.48 * sheen + 0.17 * glint + 0.16 * pore + 0.09 * noise + 0.072 * ripple;
            if seam < 0. {
                t *= 0.66;
            }
            if ripple > 0.87 {
                t -= 0.1;
            }
            stamp.push((t * 127.).clamp(0., 127.) as u8);
        }
    }
    stamp
}

fn veneer(stamp: &[u8], w: usize, h: usize, spec: Inlay, tone: usize) -> Image {
    let [ink, dark, wood, honey, brass, pearl] = spec.materials.map(|c| c.to_rgba());
    let (base, face) = [(ink, wood), (dark, honey), (wood, brass)][tone];
    let colours: [Ink; 256] = std::array::from_fn(|i| match i {
        0..=127 => mix(base, face, i as f32 / 127.),
        128 => ink,
        129 => dark,
        130..=191 => mix(dark, honey, (i - 130) as f32 / 61.),
        192..=236 => mix(dark, brass, (i - 192) as f32 / 44.),
        _ => mix(brass, pearl, (i - 236) as f32 / 25.),
    });
    let mut pixels = Vec::with_capacity(w * h);
    let side = h.min(112);
    let columns = (0..w).map(|i| i * 2 * side / w).collect::<Vec<_>>();
    for j in 0..h {
        let start = (j * side / h) * 2 * side;
        pixels.extend(columns.iter().map(|&i| colours[stamp[start + i] as usize]));
    }
    image(w, pixels)
}

pub(super) struct Stock {
    output: OutputGrid,
    ground: RasterSceneElement,
    /// Cell side in whole device pixels.
    pitch: i32,
    plate: Arc<[u8]>,
    veneers: [[Image; 2]; 3],
    stud: Image,
    stringing: [[Image; 2]; 2],
}

impl Stock {
    // Stock is borrowed only from this frame's first cabinet, under the
    // same theme and grant. No window geometry goes into these textures.
    pub fn new(output: OutputGrid, grid: Grid, spec: Inlay, other: Option<&Self>) -> Self {
        let pitch = (grid.pitch as f32 * output.scale()).floor() as i32;
        // Keep long cuts slim at high magnification. The shoulders
        // always reach both cell centres, including the longest cut.
        let h = (pitch as usize).min(140).min(48_000 / pitch as usize);
        let w = pitch as usize + h;
        let orientations = |tile: Image| {
            let vertical = turned(&tile);
            [tile, vertical]
        };
        let side = h.min(112);
        let plate = other
            .filter(|s| s.plate.len() == 2 * side * side)
            .map(|s| s.plate.clone())
            .unwrap_or_else(|| Arc::from(stamp(spec.motif, side)));
        let stud = other
            .filter(|s| s.stud.width as usize == h)
            .map(|s| s.stud.clone())
            .unwrap_or_else(|| stud(h, spec));
        let same_pitch = other.filter(|s| s.pitch == pitch);
        let veneers = same_pitch.map(|s| s.veneers.clone()).unwrap_or_else(|| {
            std::array::from_fn(|tone| orientations(veneer(&plate, w, h, spec, tone)))
        });
        let colours = spec.materials.map(|c| c.to_rgba());
        let stringing = same_pitch.map(|s| s.stringing.clone()).unwrap_or_else(|| {
            [colours[4], colours[5]].map(|colour| {
                let mut pixels = Vec::new();
                for a in [38, 81, 143, 255, 255, 143, 81, 38] {
                    let ink = colour.map(|c| (c as u16 * a / 255) as u8);
                    pixels.extend(std::iter::repeat_n(ink, pitch as usize));
                }
                orientations(image(pitch as usize, pixels))
            })
        });
        Self {
            output,
            ground: cabinet(output, grid, spec),
            pitch,
            plate,
            veneers,
            stud,
            stringing,
        }
    }

    fn centre(&self, grid: Grid, i: usize) -> [i32; 2] {
        let r = grid.cell(i);
        [
            self.output.device_x(r.x) + self.pitch / 2,
            self.output.device_y(r.y) + self.pitch / 2,
        ]
    }

    fn place(&self, centre: [i32; 2], tile: &Image) -> RasterSceneElement {
        let (w, h) = (tile.width as i32, tile.height as i32);
        RasterSceneElement {
            rectangle: self
                .output
                .device_rect(centre[0] - w / 2, centre[1] - h / 2, w, h),
            image: tile.clone(),
            pointer_opaque: false,
            solid_elements_before: 0,
        }
    }

    fn join(&self, grid: Grid, a: usize, b: usize, tiles: &[Image; 2]) -> RasterSceneElement {
        let [x, y] = self.centre(grid, a);
        let [u, v] = self.centre(grid, b);
        self.place([(x + u) / 2, (y + v) / 2], &tiles[usize::from(y != v)])
    }

    fn wood(&self, grid: Grid, pin: usize) -> &[Image; 2] {
        let (x, y) = (pin % grid.cols, pin / grid.cols);
        let daylight = 1.
            - (1.7 * x as f32 / grid.cols as f32 + 0.9 * y as f32 / grid.rows as f32 - 0.89).abs();
        let hue = fleck(x, y) + 0.64 * daylight;
        &self.veneers[usize::from(hue > 0.52) + usize::from(hue > 1.05)]
    }

    pub fn lay(&self, board: &Board) -> Vec<RasterSceneElement> {
        let g = board.grid;
        let mut layers = Vec::with_capacity(g.count() + 3);
        if let Some(change) = board.current() {
            // A pale thread crosses each new seam, a gold one follows
            // the existing joint. Only draw as far as the next pearl.
            for step in &board.path[board.index..] {
                layers.push(self.join(g, step.gap, step.pin, &self.stringing[1]));
                let Joint(freed) = board.cells[step.pin] else {
                    break;
                };
                layers.push(self.join(g, step.pin, freed, &self.stringing[0]));
            }
            layers.push(self.moving(board, change));
        }
        for (i, &cell) in board.cells.iter().enumerate() {
            match cell {
                Joint(j) if !g.even(i) => {
                    if board.current().is_some_and(|step| step.pin == i) {
                        // The advancing piece uncovers this pearl at
                        // precisely the point where it frees the cell.
                        layers.push(self.place(self.centre(g, j), &self.stud));
                    } else {
                        layers.push(self.join(g, i, j, self.wood(g, i)));
                    }
                }
                Stud => layers.push(self.place(self.centre(g, i), &self.stud)),
                Joint(_) | Hole => {}
            }
        }
        layers.push(self.ground.clone());
        layers
    }

    fn moving(&self, board: &Board, change: fit::Exchange) -> RasterSceneElement {
        let g = board.grid;
        let [x, y] = self.centre(g, change.pin);
        let [tx, ty] = self.centre(g, change.gap);
        let (dx, dy) = ((tx - x).signum(), (ty - y).signum());
        let f = board.fraction;
        let t = f * f * (3. - 2. * f);
        let tile = &self.wood(g, change.pin)[0];
        let (w, h) = (tile.width as i32, tile.height as i32);
        let p = self.pitch as f32;
        let (cx, cy, cos, sin, scale) = if let Joint(freed) = board.cells[change.pin] {
            let [fx, fy] = self.centre(g, freed);
            let (ax, ay) = ((fx - x).signum(), (fy - y).signum());
            let cross = ax * dy - ay * dx;
            if cross == 0 {
                // A collinear exchange slides through the pin.
                (
                    x as f32 + dx as f32 * p * (t - 0.5),
                    y as f32 + dy as f32 * p * (t - 0.5),
                    dx as f32,
                    dy as f32,
                    1.,
                )
            } else {
                let (s, c) = (t * std::f32::consts::FRAC_PI_2).sin_cos();
                let u = c * ax as f32 + s * dx as f32;
                let v = c * ay as f32 + s * dy as f32;
                (x as f32 + u * p * 0.5, y as f32 + v * p * 0.5, u, v, 1.)
            }
        } else {
            // Last joint drops between two uncovered studs.
            (
                (tx + x) as f32 * 0.5,
                (ty + y) as f32 * 0.5,
                dx as f32,
                dy as f32,
                0.02 + 0.98 * t,
            )
        };
        let width = (cos.abs() * w as f32 + sin.abs() * h as f32) * scale;
        let height = (sin.abs() * w as f32 + cos.abs() * h as f32) * scale;
        let left = ((cx - 0.5 * width).floor() as i32).max(0);
        let top = ((cy - 0.5 * height).floor() as i32).max(0);
        let right = ((cx + 0.5 * width).ceil() as i32)
            .min(self.output.device_offset(self.output.output.width) - 1);
        let bottom = ((cy + 0.5 * height).ceil() as i32)
            .min(self.output.device_offset(self.output.output.height) - 1);
        let mut pixels = Vec::with_capacity(((right - left) * (bottom - top)) as usize);
        let samples = tile.pixels.as_chunks::<4>().0;
        // Preserve the face's orientation as the piece seats. The
        // moving bevel catches a little extra light halfway through.
        let sign = if dx + dy < 0 { -1. } else { 1. };
        let a = cos * sign / scale;
        let b = sin * sign / scale;
        let lift = (t * (1. - t) * 128.) as u8;
        for j in top..bottom {
            let py = j as f32 + 0.5 - cy;
            for i in left..right {
                let px = i as f32 + 0.5 - cx;
                let u = (px * a + py * b + 0.5 * w as f32).floor() as i32;
                let v = ((py * a - px * b) * if dy == 0 { 1. } else { -1. } + 0.5 * h as f32)
                    .floor() as i32;
                if (0..w).contains(&u) && (0..h).contains(&v) {
                    pixels.push(samples[(v * w + u) as usize].map(|c| c.saturating_add(lift)));
                } else {
                    pixels.push([0; 4]);
                }
            }
        }
        let tile = image((right - left) as usize, pixels);
        self.place([left + (right - left) / 2, top + (bottom - top) / 2], &tile)
    }
}

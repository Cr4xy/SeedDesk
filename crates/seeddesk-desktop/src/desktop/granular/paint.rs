//! A single opaque wash under the cabinet. The cut glass hopper, scales
//! and grains use device pixels. Repaint only the occupied part of a tile
//! whose grains or exposed faces changed.

use super::*;

type Ink = [u8; 4];

fn mix(a: Ink, b: Ink, t: f32) -> Ink {
    let t = t.clamp(0., 1.);
    let mut c = a;
    for i in 0..3 {
        c[i] = (f32::from(a[i]) + t * (f32::from(b[i]) - f32::from(a[i]))) as u8;
    }
    c
}

fn layer(rectangle: SceneRect, w: i32, pixels: Vec<Ink>) -> RasterSceneElement {
    let width = w as u32;
    let height = (pixels.len() / w as usize) as u32;
    let pixels = pixels.into_flattened();
    RasterSceneElement {
        rectangle,
        pointer_opaque: false,
        solid_elements_before: 0,
        image: Arc::new(RasterImage {
            width,
            height,
            id: raster_image_identity(width, height, &pixels),
            pixels: pixels.into(),
        }),
    }
}

fn glass(grid: OutputGrid, bed: &Bed) -> RasterSceneElement {
    // Soft pool of skylight, paired reflections and polished, folded
    // seams of agate at the lower corners. No temporal noise.
    let [ink, light, amber, coral, _] = bed.spec.colours.map(|c| c.to_rgba());
    let mut pixels = Vec::with_capacity(192 * 160);
    let source = (bed.x(bed.source) - grid.output.x) as f32 / grid.output.width as f32;
    for i in 0..160 {
        let y = (i as f32 + 0.5) / 160.;
        for j in 0..192 {
            let x = (j as f32 + 0.5) / 192.;
            let dx = (x - source) * 1.8;
            let pool = 1. / (1. + 3.4 * dx * dx + 3. * (y - 0.18).powi(2));
            let mut c = mix(ink, light, pool * 0.8);
            let fold = (x * 6.8 + y * 3.1).sin();
            let depth =
                y + 0.64 * (x - 0.49).abs() + 0.062 * fold + 0.019 * (18. * x - 3. * y).sin();
            if depth > 0.85 {
                let d = depth - 0.85;
                let wave = (d * 48. + 2. * fold).sin();
                c = mix(c, ink, (0.46 + 0.3 * wave) * (d * 15.).min(1.));
                c = mix(
                    c,
                    mix(coral, amber, x),
                    (0.06 + 0.10 * wave.max(0.).powi(6)) * (d * 24.).min(1.),
                );
                c = mix(c, ink, (d - 0.25) * 3.);
            }
            let streak = x + 0.32 * y;
            let sheen = |a: f32, w: f32| (1. - ((streak - a) / w).abs()).max(0.);
            c = mix(
                c,
                light,
                0.19 * sheen(0.34, 0.09) + 0.12 * sheen(0.45, 0.013) + 0.11 * sheen(1.04, 0.05),
            );
            let edge = x.min(1. - x).min(y).min(1. - y);
            pixels.push(mix(c, ink, (0.05 - edge) * 9.));
        }
    }
    layer(SceneRect::from_logical(grid.output), 192, pixels)
}

fn native(
    grid: OutputGrid,
    r: Rect,
    mut sample: impl FnMut(f32, f32) -> Ink,
) -> RasterSceneElement {
    let x = grid.device_x(r.x);
    let y = grid.device_y(r.y);
    let w = grid.device_x(r.right()) - x;
    let h = grid.device_y(r.bottom()) - y;
    let mut pixels = Vec::with_capacity((w * h) as usize);
    for j in 0..h {
        for i in 0..w {
            pixels.push(sample(
                (i as f32 + 0.5) / grid.scale(),
                (j as f32 + 0.5) / grid.scale(),
            ));
        }
    }
    layer(grid.device_rect(x, y, w, h), w, pixels)
}

pub(super) fn level(bed: &Bed) -> usize {
    let total = bed.spec.charge();
    (35 * (total - bed.issued)).div_ceil(total)
}

pub(super) fn hopper_rect(bed: &Bed) -> Rect {
    let centre = bed.x(bed.source) + bed.dx / 2;
    let mouth = 3.5 * bed.dx as f32;
    let half = (mouth as i32 + 49).min((centre - bed.area.x).min(bed.area.right() - centre));
    Rect {
        x: centre - half,
        y: bed.y(0) - 72,
        width: 2 * half,
        height: 72,
    }
}

pub(super) fn hopper(grid: OutputGrid, bed: &Bed) -> RasterSceneElement {
    let fill = level(bed) as f32;
    let [ink, light, gold, coral, pearl] = bed.spec.colours.map(|c| c.to_rgba());
    let bronze = mix(ink, gold, 0.52);
    let mouth = 3.5 * bed.dx as f32;
    let body = hopper_rect(bed);
    let half = body.width / 2;
    native(grid, body, |x, y| {
        let x = x - half as f32;
        let a = x.abs();
        let neck = mouth + 2.;
        let bevel = ((y - 20.) * 0.025).clamp(0., 1.);
        let side = neck + 33. * (1. - bevel);
        let brass = mix(
            bronze,
            pearl,
            0.13 + 0.8 * (1. - (x / 18. + 1.4).abs()).max(0.),
        );
        let trim = |d: f32| {
            if d < 1. {
                pearl
            } else if d < 2. {
                gold
            } else if d < 4. {
                brass
            } else {
                ink
            }
        };
        if (12.0..18.).contains(&y) && a < neck + 40. {
            return trim(y - 12.);
        }
        if (64.0..72.).contains(&y) && a < neck + 4. {
            return trim(y - 64.);
        }
        if y < 12. || a > side + 3. {
            // Suspension wires and the paired end stops.
            if (a - neck - 30.).abs() < 0.65 && y < 12. {
                return brass;
            }
            if (a - neck - 40.).abs() + (y - 15.).abs() < 4. {
                return gold;
            }
            return [0; 4];
        }
        if a > side {
            return mix(brass, pearl, 0.36 + (a - side - 1.).abs() * -0.32);
        }
        let t = x / side;
        let mut c = mix(light, ink, 0.57 + 0.3 * t);
        let depth = y - (61. - fill) - (t * 4.).sin() * 1.8;
        if fill > 0. && y < 61. && depth > 0. {
            let mineral = if depth < 6. - t * 3. {
                coral
            } else if depth < 11. - t * 3. {
                pearl
            } else {
                gold
            };
            c = mix(c, mineral, 0.64 - 0.24 * t);
        }
        let facet = ((t + 1.) * 4.).fract();
        c = mix(c, light, 0.26 * facet);
        if (t + 0.62).abs() < 0.053 || (t - 0.83).abs() < 0.016 {
            c = mix(c, pearl, 0.64);
        }
        if a + (y - 38.).abs() < 8. {
            c = if a + (y - 38.).abs() > 6. { pearl } else { ink };
        }
        if a + (y - 38.).abs() < 3. {
            c = gold;
        }
        c
    })
}

pub(super) fn cabinet(grid: OutputGrid, bed: &Bed) -> Vec<RasterSceneElement> {
    let [ink, light, gold, _, _] = bed.spec.colours.map(|c| c.to_rgba());
    let mut layers = Vec::with_capacity(3);
    for right in [false, true] {
        let area = bed.area;
        let ruler = Rect {
            x: if right {
                area.right() - 34
            } else {
                area.x + 10
            },
            y: area.y + 16,
            width: 24,
            height: area.height - 32,
        };
        let mark = mix(light, gold, 0.52);
        layers.push(native(grid, ruler, |x, y| {
            let x = if right { 24. - x } else { x };
            let y = y.min(ruler.height as f32 - y);
            if (x - 6.).abs() + (y - 6.).abs() < 4. {
                return mark;
            }
            if (x - 6.).abs() < 0.55 && y > 9. {
                return mix(ink, mark, 0.43);
            }
            let length = if (y as i32 / 20) % 5 == 0 { 17. } else { 10. };
            if y >= 20. && y % 20. < 1. && x > 6. && x < length {
                return mark;
            }
            [0; 4]
        }));
    }
    layers.push(glass(grid, bed));
    layers
}

// Small tiles keep the gaps in a breaking column out of the raster
// budget, even when the falling grains are spread over a 2× output.
const SIDE: usize = 8;
const MAX_PIXELS: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stone {
    index: usize,
    mineral: u8,
    facet: u8,
    exposed: bool,
}

#[derive(Default)]
struct Tile {
    drawn: Vec<Stone>,
    next: Vec<Stone>,
    image: Option<RasterSceneElement>,
}

#[derive(Default)]
pub(super) struct Sand {
    tiles: Vec<Tile>,
    pub images: Vec<RasterSceneElement>,
}

impl Sand {
    pub fn update(&mut self, grid: OutputGrid, bed: &Bed) {
        let across = bed.cols.div_ceil(SIDE);
        self.tiles
            .resize_with(across * bed.rows.div_ceil(SIDE), Tile::default);
        for (i, g) in bed.cells.iter().enumerate() {
            if g.mineral == 0 || bed.covered[i] {
                continue;
            }
            let tile = (i / bed.cols / SIDE) * across + i % bed.cols / SIDE;
            self.tiles[tile].next.push(Stone {
                index: i,
                mineral: g.mineral,
                facet: g.facet,
                exposed: i < bed.cols
                    || bed.cells[i - bed.cols].mineral == 0
                    || bed.covered[i - bed.cols],
            });
        }
        self.images.clear();
        let mut remaining = MAX_PIXELS;
        for tile in &mut self.tiles {
            if tile.drawn != tile.next {
                std::mem::swap(&mut tile.drawn, &mut tile.next);
                tile.image = if tile.drawn.is_empty() {
                    None
                } else {
                    draw(grid, bed, &tile.drawn, remaining)
                };
            }
            tile.next.clear();
            if let Some(r) = &tile.image {
                if let Some(n) = remaining.checked_sub(r.image.pixels.len() / 4) {
                    remaining = n;
                    self.images.push(r.clone());
                    continue;
                }
            } else if tile.drawn.is_empty() {
                continue;
            }
            // Never publish a partial pile or keep an old tile when
            // a very large scale exceeds the drawing budget.
            self.tiles.clear();
            self.images.clear();
            break;
        }
    }
}

fn draw(
    grid: OutputGrid,
    bed: &Bed,
    stones: &[Stone],
    budget: usize,
) -> Option<RasterSceneElement> {
    let left = stones.iter().map(|s| s.index % bed.cols).min()?;
    let right = stones.iter().map(|s| s.index % bed.cols).max()? + 1;
    let top = stones.first()?.index / bed.cols;
    let bottom = stones.last()?.index / bed.cols + 1;
    let x = grid.device_x(bed.x(left));
    let y = grid.device_y(bed.y(top));
    let w = grid.device_x(bed.x(right)) - x;
    let h = grid.device_y(bed.y(bottom)) - y;
    if (w * h) as usize > budget {
        return None;
    }
    let mut pixels = vec![[0; 4]; (w * h) as usize];
    let palette = bed.spec.colours.map(|c| c.to_rgba());
    let glint = palette[4].map(|c| c + (u8::MAX - c) / 2);
    for s in stones {
        let col = s.index % bed.cols;
        let row = s.index / bed.cols;
        let l = grid.device_x(bed.x(col)) - x;
        let r = grid.device_x(bed.x(col + 1)) - x;
        let t = grid.device_y(bed.y(row)) - y;
        let b = grid.device_y(bed.y(row + 1)) - y;
        let hue = palette[1 + s.mineral as usize];
        // Break up the packing grid with two slanting planes. Each
        // grain keeps its own cut as it rolls down the face of the pile.
        let level = f32::from(s.facet) / 255.;
        let mut base = mix(hue, palette[0], 0.04 + 0.24 * level);
        if s.exposed {
            base = mix(base, palette[4], 0.24);
        }
        let shadow = mix(base, palette[0], 0.21);
        let rim = mix(base, glint, if s.exposed { 0.76 } else { 0.16 });
        let width = r - l;
        let height = b - t;
        let shine = width * (2 + i32::from(s.facet % 6)) / 8;
        let bevel = width * (2 + i32::from((s.facet >> 3) % 5)) / 8;
        for j in t..b {
            let slice = &mut pixels[(j * w + l) as usize..(j * w + r) as usize];
            let slope = (j - t) * width / height;
            let bright = (shine - slope).max(0) as usize;
            let dark = (width - bevel + width - slope).min(width) as usize;
            slice[..bright].fill(rim);
            slice[bright..dark].fill(base);
            slice[dark..].fill(shadow);
            if j == t && s.facet.is_multiple_of(7) && bright > 0 {
                slice[bright - 1] = glint;
            }
            if s.exposed && width >= 4 && height >= 3 {
                let cut = (width / 3 - slope).max(0) as usize;
                slice[..cut].fill([0; 4]);
                slice[width as usize - cut..].fill([0; 4]);
                if j == b - 1 {
                    slice[(width - 1) as usize] = [0; 4];
                }
            }
        }
    }
    Some(layer(grid.device_rect(x, y, w, h), w, pixels))
}

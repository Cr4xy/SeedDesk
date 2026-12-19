//! Static native tiles for the graduated rotary stage and crown-glass prism
//! above a single opaque radial wash. Dynamic dispersed beams and window-edge
//! reflections are rendered by `seeddesk-render` from `NodeKind::Optics`.

use super::*;

type Ink = [u8; 4];

fn mix(a: Ink, b: Ink, t: f64) -> Ink {
    let t = t.clamp(0., 1.);
    std::array::from_fn(|i| (f64::from(a[i]) * (1. - t) + f64::from(b[i]) * t + 0.5) as u8)
}

fn alpha(mut ink: Ink, a: f64) -> Ink {
    ink[3] = (a * 255.) as u8;
    ink
}

fn layer(rectangle: SceneRect, width: i32, height: i32, pixels: Vec<u8>) -> RasterSceneElement {
    let (width, height) = (width as u32, height as u32);
    RasterSceneElement {
        solid_elements_before: 0,
        rectangle,
        pointer_opaque: false,
        image: Arc::new(RasterImage {
            width,
            height,
            id: raster_image_identity(width, height, &pixels),
            pixels: pixels.into(),
        }),
    }
}

// Sparse tiles keep the static instrument compact at high scale factors.
const TILE: i32 = 128;
const TILES: usize = 192;

#[derive(Clone)]
struct Tile {
    pixels: Vec<u8>,
    bounds: [i32; 4],
}

impl Tile {
    fn touch(&mut self, left: i32, top: i32, right: i32, bottom: i32) {
        let [x, y, r, b] = self.bounds;
        self.bounds = [x.min(left), y.min(top), r.max(right), b.max(bottom)];
    }
}

struct Canvas {
    grid: OutputGrid,
    w: i32,
    h: i32,
    across: i32,
    tiles: Vec<Tile>,
    used: usize,
}

impl Canvas {
    fn new(grid: OutputGrid) -> Self {
        let w = grid.device_offset(grid.output.width);
        let h = grid.device_offset(grid.output.height);
        let across = (w + TILE - 1) / TILE;
        let tiles = vec![
            Tile {
                pixels: vec![],
                bounds: [TILE, TILE, 0, 0],
            };
            (across * ((h + TILE - 1) / TILE)) as usize
        ];
        Self {
            grid,
            w,
            h,
            across,
            tiles,
            used: 0,
        }
    }

    fn finish(self) -> Option<Vec<RasterSceneElement>> {
        if self.used > TILES {
            return None;
        }
        let mut out = Vec::with_capacity(self.used);
        for (i, tile) in self.tiles.into_iter().enumerate() {
            if tile.pixels.is_empty() {
                continue;
            }
            let [left, top, right, bottom] = tile.bounds;
            let x = i as i32 % self.across * TILE + left;
            let y = i as i32 / self.across * TILE + top;
            let width = right - left;
            let height = bottom - top;
            let mut pixels = Vec::with_capacity((width * height * 4) as usize);
            for row in top..bottom {
                let start = ((row * TILE + left) * 4) as usize;
                pixels.extend_from_slice(&tile.pixels[start..start + width as usize * 4]);
            }
            if pixels.iter().all(|&channel| channel == 0) {
                continue;
            }
            let mut rect = self.grid.device_rect(x, y, width, height);
            let bounds = SceneRect::from_logical(self.grid.output);
            rect.width = rect.width.min(bounds.x + bounds.width - rect.x);
            rect.height = rect.height.min(bounds.y + bounds.height - rect.y);
            out.push(layer(rect, width, height, pixels));
        }
        Some(out)
    }

    fn row(&mut self, y: i32, left: i32, right: i32, mut f: impl FnMut(i32, &mut Ink)) {
        let mut x = left.max(0);
        let end = right.min(self.w);
        while x < end && self.used <= TILES {
            let index = (y / TILE * self.across + x / TILE) as usize;
            let tile = &mut self.tiles[index];
            if tile.pixels.is_empty() {
                self.used += 1;
                if self.used > TILES {
                    return;
                }
                tile.pixels.resize((TILE * TILE * 4) as usize, 0);
            }
            let count = (end - x).min(TILE - x % TILE);
            tile.touch(x % TILE, y % TILE, x % TILE + count, y % TILE + 1);
            let i = ((y % TILE * TILE + x % TILE) * 4) as usize;
            for pixel in tile.pixels[i..i + count as usize * 4]
                .as_chunks_mut::<4>()
                .0
            {
                f(x, pixel);
                x += 1;
            }
        }
    }

    fn stroke(&mut self, a: V, b: V, radius: f64, colour: Ink, soft: bool) {
        let scale = f64::from(self.grid.scale());
        let (a, b, r) = (a * scale, b * scale, radius * scale);
        let d = b - a;
        let length = d.length();
        let unit = d * (1. / length.max(1e-8));
        let radius = r + 1.;
        let dx = radius / unit.1.abs().max(1e-8);
        let x0 = a.0.min(b.0) - radius;
        let x1 = a.0.max(b.0) + radius;
        for y in ((a.1.min(b.1) - radius) as i32).max(0)
            ..((a.1.max(b.1) + radius).ceil() as i32).min(self.h)
        {
            let dy = f64::from(y) + 0.5 - a.1;
            let centre = if unit.1.abs() < 1e-8 {
                a.0
            } else {
                a.0 + dy * unit.0 / unit.1
            };
            self.row(
                y,
                x0.max(centre - dx) as i32,
                x1.min(centre + dx).ceil() as i32,
                |x, pixel| {
                    let q = V(f64::from(x) + 0.5 - a.0, dy);
                    let distance = (q - unit * q.dot(unit).clamp(0., length)).length();
                    let coverage = if soft {
                        (1. - distance / r).max(0.).powi(2)
                    } else {
                        (r + 0.5 - distance).clamp(0., 1.)
                    };
                    if coverage > 0. {
                        over(pixel, colour, coverage)
                    }
                },
            );
        }
    }

    fn line(&mut self, a: V, b: V, width: f64, colour: Ink) {
        self.stroke(a, b, width * 0.5, colour, false)
    }
    fn disc(&mut self, p: V, r: f64, colour: Ink) {
        self.stroke(p, p, r, colour, false)
    }
    fn glow(&mut self, p: V, r: f64, colour: Ink) {
        self.stroke(p, p, r, colour, true)
    }

    fn patch(&mut self, points: [V; 4], colours: [Ink; 4]) {
        let p = points.map(|v| v * f64::from(self.grid.scale()));
        let bottom = p.iter().map(|v| v.1).fold(0., f64::max);
        let top = p.iter().map(|v| v.1).fold(bottom, f64::min);
        for y in (top as i32).max(0)..(bottom.ceil() as i32).min(self.h) {
            let yc = f64::from(y) + 0.5;
            let mut left = (f64::INFINITY, [0; 4]);
            let mut right = (f64::NEG_INFINITY, [0; 4]);
            for i in 0..4 {
                let j = (i + 1) % 4;
                if (p[i].1 > yc) == (p[j].1 > yc) {
                    continue;
                }
                let t = (yc - p[i].1) / (p[j].1 - p[i].1);
                let x = p[i].0 + (p[j].0 - p[i].0) * t;
                let point = (x, mix(colours[i], colours[j], t));
                if point.0 < left.0 {
                    left = point
                }
                if point.0 > right.0 {
                    right = point
                }
            }
            let (x0, c0) = left;
            let (x1, c1) = right;
            if x1 <= x0 {
                continue;
            }
            let step = 1. / (x1 - x0);
            self.row(y, x0 as i32, x1.ceil() as i32, |x, pixel| {
                let x = f64::from(x);
                let coverage = x1.min(x + 1.) - x0.max(x);
                let c = mix(c0, c1, (x + 0.5 - x0) * step);
                over(pixel, c, coverage);
            });
        }
    }
}

fn over(pixel: &mut Ink, c: Ink, coverage: f64) {
    let a = (f64::from(c[3]) * coverage + 0.5) as u16;
    for k in 0..3 {
        pixel[k] = ((u16::from(c[k]) * a + u16::from(pixel[k]) * (255 - a) + 127) / 255) as u8;
    }
    pixel[3] = (a + (u16::from(pixel[3]) * (255 - a) + 127) / 255) as u8;
}

fn wash(grid: OutputGrid, bench: &Bench) -> RasterSceneElement {
    let [ink, pool, ..] = bench.spec.colours.map(|c| c.to_rgba());
    let middle = (bench.prism[0] + bench.prism[2]) * 0.25 + bench.prism[1] * 0.5;
    let mut pixels = Vec::with_capacity(256 * 160 * 4);
    for y in 0..160 {
        for x in 0..256 {
            let point = V(
                (f64::from(x) + 0.5) * bench.size.0 / 256.,
                (f64::from(y) + 0.5) * bench.size.1 / 160.,
            );
            let d = (point - middle).length() / bench.size.1;
            pixels.extend(mix(ink, pool, 1. / (1. + 11. * d * d)));
        }
    }
    layer(SceneRect::from_logical(grid.output), 256, 160, pixels)
}

pub(super) fn instrument(grid: OutputGrid, bench: &Bench) -> Option<Vec<RasterSceneElement>> {
    let [ink, pool, rule, glass, warm] = bench.spec.colours.map(|c| c.to_rgba());
    let [a, b, c] = bench.prism;
    let h = a.1 - b.1;
    let centre = (a + b + c) * (1. / 3.);
    let mut canvas = Canvas::new(grid);
    // A graduated rotary stage, with paired index lines and three
    // slotted adjusters outside the glass.
    let r = (centre - a).length().max((centre - b).length()) + 0.08 * h;
    let at = |angle: f64, radius: f64| centre + V(angle.cos(), angle.sin()) * radius;
    for i in 0..240 {
        let angle = f64::from(i) * std::f64::consts::TAU / 240.;
        let next = angle + std::f64::consts::TAU / 240.;
        let major = i % 10 == 0;
        let length = if major {
            0.045
        } else if i % 5 == 0 {
            0.03
        } else {
            0.012
        };
        canvas.line(
            at(angle, r),
            at(angle, r + h * length),
            if major { 1.4 } else { 0.85 },
            alpha(rule, if major { 0.68 } else { 0.34 }),
        );
        for (radius, opacity) in [(r - 4., 0.45), (r - 9., 0.16), (r + 0.056 * h, 0.24)] {
            canvas.line(
                at(angle, radius),
                at(next, radius),
                1.,
                alpha(rule, opacity),
            );
        }
    }
    for i in [30_f64, 150., 270.] {
        let theta = i.to_radians();
        let q = at(theta, r + 0.09 * h);
        let arm = V(theta.cos(), theta.sin()) * (0.012 * h);
        canvas.disc(q, 0.023 * h, alpha(rule, 0.5));
        canvas.disc(q, 0.019 * h, ink);
        canvas.line(q - arm, q + arm, 1.5, rule);
        canvas.line(at(theta, r - 0.095 * h), at(theta, r - 0.03 * h), 1.5, warm);
    }
    // Dark crown glass with three differently lit facets, a ground
    // bevel, internal ghost edges and small specular catches.
    let high = mix(pool, glass, 0.57);
    let low = mix(ink, pool, 0.48);
    let ghost = mix(pool, glass, 0.18);
    let ridge = centre + V(-h * 0.19, h * 0.17);
    for (p, q, start, end, join) in [
        (a, b, ghost, high, low),
        (b, c, ghost, low, pool),
        (c, a, high, low, ghost),
    ] {
        canvas.patch([p, q, ridge, ridge], [start, end, join, join]);
    }
    for (p, q) in [(a, b), (b, c), (c, a)] {
        let inset = |p: V, f: f64| p + (centre - p) * f;
        canvas.patch(
            [p, q, inset(q, 0.046), inset(p, 0.046)],
            [
                alpha(glass, 0.83),
                alpha(glass, 0.26),
                alpha(ink, 0.7),
                alpha(glass, 0.3),
            ],
        );
        canvas.line(inset(p, 0.11), inset(q, 0.11), 1., alpha(rule, 0.3));
        canvas.line(inset(p, 0.044), inset(q, 0.044), 1.2, alpha(glass, 0.85));
        canvas.line(p, q, 1.8, glass);
        canvas.line(p, p + (q - p) * 0.19, 2.1, [255; 4]);
        canvas.glow(p, h * 0.072, alpha(glass, 0.58));
    }
    let mut layers = canvas.finish()?;
    layers.push(wash(grid, bench));
    Some(layers)
}

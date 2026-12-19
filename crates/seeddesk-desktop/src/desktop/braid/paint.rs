//! One tile per stitch. Straight runs share a single image. On ordinary
//! drag frames only the bobbin placements and lengths of the leads change.
use super::{
    word::{Crossing, Word, LENGTH, STRANDS},
    *,
};
use theme::braid::Material;

type Ink = [u8; 4];
type Image = Arc<RasterImage>;

fn mix(a: Ink, b: Ink, t: f32) -> Ink {
    // Both pigments are opaque. One fixed-point weight for all channels.
    let amount = (256. * t.clamp(0., 1.) + 0.5) as u16;
    let mut out = [255; 4];
    for k in 0..3 {
        out[k] = ((u16::from(a[k]) * (256 - amount) + u16::from(b[k]) * amount + 128) >> 8) as u8;
    }
    out
}

fn image(w: usize, h: usize, pixels: Vec<Ink>) -> Image {
    let pixels = pixels.into_flattened();
    let (width, height) = (w as u32, h as u32);
    Arc::new(RasterImage {
        id: raster_image_identity(width, height, &pixels),
        width,
        height,
        pixels: pixels.into(),
    })
}

fn tile(w: usize, h: usize, mut paint: impl FnMut(usize, usize) -> Ink) -> Image {
    let mut pixels = Vec::with_capacity(w * h);
    for j in 0..h {
        for i in 0..w {
            pixels.push(paint(i, j))
        }
    }
    image(w, h, pixels)
}

fn grain(i: usize, j: usize) -> f32 {
    ((i * 37 + j * 157 + i * j * 31) % 239) as f32 / 239. - 0.5
}

fn bell(x: f32) -> f32 {
    (1. - x * x).max(0.).powi(2)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stitch {
    dyes: [usize; STRANDS],
    step: Option<Crossing>,
}

pub(super) struct Tiles {
    grid: OutputGrid,
    spec: Braid,
    shade: Ink,
    pearl: Ink,
    scale: f32,
    pitch: usize,
    lane: usize,
    count: usize,
    stitches: Vec<(Stitch, Image)>,
    plain: Option<Image>,
    rail: Option<Image>,
    shuttle: [Option<Image>; STRANDS],
}

impl Tiles {
    pub fn new(grid: OutputGrid, spec: Braid) -> Self {
        let scale = (grid.device_offset(grid.output.width) as f32 / 1280.)
            .min(grid.device_offset(grid.output.height) as f32 / 720.)
            .min(1.55);
        Self {
            grid,
            spec,
            shade: mix(spec.wood.to_rgba(), theme::Color::BLACK.to_rgba(), 0.84),
            pearl: mix(spec.metal.to_rgba(), [u8::MAX; 4], 0.76),
            scale,
            pitch: (scale * spec.pitch as f32).round() as usize,
            lane: (scale * (spec.width as f32 + 10.)).round() as usize,
            count: 0,
            stitches: Vec::new(),
            plain: None,
            rail: None,
            shuttle: Default::default(),
        }
    }

    fn height(&self) -> usize {
        self.lane * self.count + 2 * (19. * self.scale).round() as usize
    }

    fn frame(&self) -> Vec<Ink> {
        let metal = self.spec.metal.to_rgba();
        let wood = self.spec.wood.to_rgba();
        let h = self.height();
        let w = self.pitch;
        let mut pixels = vec![mix(wood, self.shade, 0.88); w * h];
        // Wooden fence with gilt seams. The interior is shadowed velvet.
        for j in 0..h {
            let edge = (j.min(h - j - 1) as f32 + 0.5) / self.scale;
            if edge >= 16. {
                continue;
            }
            let trim = match edge {
                e if e < 1. => mix(wood, metal, 0.74),
                e if e < 3. => mix(wood, metal, 0.12),
                e if e < 5. => mix(wood, self.shade, 0.54),
                e if e < 13. => wood,
                e if e < 14.5 => metal,
                e if e < 16. => mix(metal, self.shade, 0.68),
                _ => mix(wood, self.shade, 0.88),
            };
            for i in 0..w {
                let u = i as f32 / w as f32;
                let v = grain(i, j);
                let diamond = ((u * 6.).fract() - 0.5).abs() * 12. + (edge - 8.7).abs();
                let tint = if diamond < 2.6 { 0.8 } else { 0.09 + v * 0.12 };
                pixels[j * w + i] = mix(trim, metal, tint + 0.08 * bell((u - 0.38) * 3.));
            }
        }
        pixels
    }

    fn section(&self, stitch: Stitch) -> Image {
        let w = self.pitch;
        let h = self.height();
        let metal = self.spec.metal.to_rgba();
        // A crossing changes just two lanes. Move the untouched silk in
        // complete rows from the original warp instead of shading it again.
        let mut pixels = if let Some(plain) = &self.plain {
            let source = plain.pixels.as_chunks::<4>().0;
            let mut pixels = source.to_vec();
            let inset = (h - self.count * self.lane) / 2;
            for (k, &dye) in stitch.dyes.iter().take(self.count).enumerate() {
                let dest = (inset + k * self.lane) * w;
                let range = dest..dest + self.lane * w;
                if stitch
                    .step
                    .is_some_and(|step| k == step.lane || k == step.lane + 1)
                {
                    pixels[range].fill(mix(self.spec.wood.to_rgba(), self.shade, 0.88));
                } else if k != dye {
                    let start = (inset + dye * self.lane) * w;
                    pixels[range].copy_from_slice(&source[start..start + self.lane * w]);
                }
            }
            pixels
        } else {
            self.frame()
        };
        // Parameterize both centrelines with matching endpoint tangents.
        // Widen the projected cross section on the bias. Lay the higher
        // ribbon down last so its shadow follows the bend across the lower.
        let mut stack = word::initial_order();
        if let Some(c) = stitch.step {
            if c.first_over {
                stack.swap(c.lane, c.lane + 1);
            }
        }
        let half = self.spec.width as f32 * self.scale * 0.5;
        let silk = self.spec.material == Material::Silk;
        let lane = self.lane as f32;
        for &k in &stack[..self.count] {
            let dye = self.spec.dyes[stitch.dyes[k]].to_rgba();
            let centre = (h - self.count * self.lane) as f32 * 0.5 + (k as f32 + 0.5) * lane;
            let step = stitch.step.filter(|s| k == s.lane || k == s.lane + 1);
            if self.plain.is_some() && step.is_none() {
                continue;
            }
            let delta = step.map_or(0., |s| if k == s.lane { lane } else { -lane });
            let over = step.is_some_and(|s| (k == s.lane) == s.first_over);
            for i in 0..w {
                let u = (i as f32 + 0.5) / w as f32;
                let bend = (u * 1.32 - 0.16).clamp(0., 1.);
                let mid = centre + delta * bend * bend * (3. - 2. * bend);
                let slope = delta * bend * (1. - bend) * 7.92 / w as f32;
                let radius = half * (1. + slope * slope).sqrt();
                let lift = if over { bell((u - 0.5) * 2.7) } else { 0. };
                let throw = (3. + 4. * lift) * self.scale;
                let glint = if step.is_none() {
                    0.
                } else {
                    bell((u - 0.38) * 6.) - 0.42 * bell((u - 0.66) * 5.)
                };
                for j in (mid - radius - throw) as usize
                    ..h.min((mid + radius + throw * 1.7 + 1.) as usize)
                {
                    let pixel = &mut pixels[j * w + i];
                    let y = j as f32 + 0.5 - mid;
                    let edge = radius - y.abs();
                    if edge < 0.5 {
                        let distance = (y - throw * 0.40).abs() - radius;
                        let shadow = (1. - (distance / throw).clamp(0., 1.)).powi(2);
                        *pixel = mix(*pixel, theme::Color::BLACK.to_rgba(), shadow * 0.9);
                        if edge <= -0.5 {
                            continue;
                        }
                    }
                    let t = y / radius;
                    let s = (t + 1.) * half;
                    let fibre = (s * 3.64).sin() * 0.12 + grain(i, (s * 2.) as usize) * 0.11;
                    let rib = (i as f32 * 2.75 + s * 1.24).sin();
                    let shimmer = if silk {
                        0.26 * bell((t + 0.38) * 2.6)
                            + glint * 0.35
                            + lift * 0.20
                            + fibre
                            + 0.03 * rib
                    } else {
                        0.15 + rib * 0.13 + fibre * 1.4
                    };
                    let mut ink = mix(dye, self.shade, 0.08 + 0.43 * t * t + 0.22 * t);
                    ink = mix(ink, self.pearl, shimmer);
                    let piping = edge / self.scale;
                    if piping < 1.0 {
                        ink = mix(ink, self.shade, 0.48)
                    } else if piping < 2.3 {
                        ink = mix(
                            ink,
                            metal,
                            if (i as f32 / self.scale) % 6. < 4.5 {
                                0.83
                            } else {
                                0.28
                            },
                        );
                    }
                    *pixel = if edge >= 0.5 {
                        ink
                    } else {
                        mix(*pixel, ink, edge + 0.5)
                    };
                }
            }
        }
        image(w, h, pixels)
    }

    fn rail(&self) -> Image {
        let w = (36. * self.scale).round() as usize;
        let h = self.height() + (12. * self.scale).round() as usize;
        let metal = self.spec.metal.to_rgba();
        let wood = self.spec.wood.to_rgba();
        tile(w, h, |i, j| {
            let x = (i as f32 + 0.5) / w as f32;
            let y = (j.min(h - j - 1) as f32 + 0.5) / self.scale;
            let brass = mix(
                mix(metal, self.shade, 0.75),
                self.pearl,
                0.65 * bell((x - 0.33) * 3.) + 0.14,
            );
            let r = ((x * 36. - 18.).powi(2) + (y - 16.).powi(2)).sqrt();
            if y < 2. || (23. ..=25.).contains(&y) || (4. ..6.).contains(&r) {
                return brass;
            }
            if r < 4. {
                return mix(metal, self.shade, 0.34 + 0.52 * bell((r - 1.) * 0.8));
            }
            if !(0.06..=0.94).contains(&x) {
                return self.shade;
            }
            let streak = (x * 88. + (y * 0.11).sin() * 0.65).sin();
            let light = 0.35 + 0.45 * bell((x - 0.4) * 2.3) + 0.07 * streak + 0.15 * grain(i, j);
            mix(
                mix(self.shade, wood, light),
                metal,
                0.33 * bell((x - 0.29) * 5.),
            )
        })
    }

    fn bobbin(&self, k: usize) -> Image {
        let w = (62. * self.scale).round() as usize;
        let h = (38. * self.scale).round() as usize;
        let dye = self.spec.dyes[k].to_rgba();
        let brass = self.spec.metal.to_rgba();
        tile(w, h, |i, j| {
            let x = ((i as f32 + 0.5) / w as f32 - 0.5) * 62.;
            let y = (j as f32 + 0.5) / h as f32 * 38.;
            let v = (y - 19.) / 10.;
            if (21. ..=27.).contains(&x.abs()) && v.abs() < 1.32 {
                return mix(
                    mix(brass, self.shade, 0.75),
                    brass,
                    0.26 + 0.9 * bell((v + 0.42) * 1.2),
                );
            }
            if x.abs() < 21. && v.abs() <= 1. {
                let fibre = 0.12 * (x * 2.7 + v * 0.9).sin();
                return mix(
                    mix(dye, self.shade, 0.48 * v * v + 0.19 * v + fibre),
                    self.pearl,
                    0.52 * bell((v + 0.33) * 2.3),
                );
            }
            if x.abs() < 2.2 && y < 10. || x.abs() > 26. && v.abs() < 0.25 {
                return brass;
            }
            if x.abs() < 1.5 && y > 25. || x.abs() + (y - 34.).abs() < 4. {
                return dye;
            }
            [0; 4]
        })
    }

    fn place(&self, layers: &mut Vec<RasterSceneElement>, x: i32, y: i32, image: Image) {
        layers.push(RasterSceneElement {
            rectangle: self
                .grid
                .device_rect(x, y, image.width as i32, image.height as i32),
            image,
            solid_elements_before: 0,
            pointer_opaque: false,
        });
    }

    pub fn draw(&mut self, word: &Word, rows: &[Rect], layers: &mut Vec<RasterSceneElement>) {
        if self.count != rows.len() {
            self.count = rows.len();
            self.stitches.clear();
            self.rail = Some(self.rail());
            self.plain = None;
            let key = Stitch {
                dyes: word::initial_order(),
                step: None,
            };
            let plain = self.section(key);
            self.stitches.push((key, plain.clone()));
            self.plain = Some(plain);
        }
        let grid = self.grid;
        let w = grid.device_offset(grid.output.width);
        let h = grid.device_offset(grid.output.height);
        let left = (w - (LENGTH * self.pitch) as i32) / 2;
        let top = h - (63. * self.scale).round() as i32 - self.height() as i32;
        let mut dyes = word.start;
        let first = (LENGTH - word.steps.len()) / 2;
        let mut keep = Vec::new();
        for n in 0..LENGTH {
            let step = n
                .checked_sub(first)
                .and_then(|index| word.steps.get(index))
                .copied();
            let key = Stitch { dyes, step };
            let section = if let Some((_, image)) = self.stitches.iter().find(|s| s.0 == key) {
                image.clone()
            } else {
                let image = self.section(key);
                self.stitches.push((key, image.clone()));
                image
            };
            keep.push(key);
            self.place(layers, left + (n * self.pitch) as i32, top, section);
            if let Some(c) = step {
                dyes.swap(c.lane, c.lane + 1)
            }
        }
        self.stitches.retain(|s| keep.contains(&s.0));
        let rail = self.rail.as_ref().unwrap();
        for x in [
            left - rail.width as i32,
            left + (LENGTH * self.pitch) as i32,
        ] {
            self.place(
                layers,
                x,
                top - (rail.height as i32 - self.height() as i32) / 2,
                rail.clone(),
            );
        }
        for (&r, &k) in rows.iter().zip(&word.end) {
            let x = grid.device_x(r.x + r.width / 2);
            let y = grid.device_y(r.bottom());
            if self.shuttle[k].is_none() {
                self.shuttle[k] = Some(self.bobbin(k))
            }
            let bobbin = self.shuttle[k].as_ref().unwrap();
            // Let a clipped window keep its tag visible without crossing
            // the output boundary or drawing on a neighbouring wallpaper.
            let bx = (x - bobbin.width as i32 / 2).clamp(1, w - bobbin.width as i32 - 1);
            if y < 0 || y >= h - bobbin.height as i32 {
                continue;
            }
            let end = y + bobbin.height as i32;
            if x >= left && x < w - left && top > end {
                let colour = self.spec.dyes[k].to_rgba();
                let lead = tile(
                    (2. * self.scale).round() as usize,
                    (top - end) as usize,
                    |i, j| {
                        mix(
                            colour,
                            self.shade,
                            0.15 + 0.35 * (i as f32) + grain(i, j) * 0.2,
                        )
                    },
                );
                self.place(layers, x, end, lead);
            }
            self.place(layers, bx, y, bobbin.clone());
        }
    }
}

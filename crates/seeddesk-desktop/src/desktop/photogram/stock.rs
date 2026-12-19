//! Everything made away from the request thread is blank stock: fibres,
//! cut brass and a developer table. No window information crosses here.
use super::*;

pub(super) const STRIP: usize = 16;
const BORDER: i32 = 58;

pub(super) struct Stock {
    pub width: usize,
    pub mask: mask::Stencil,
    pub tones: Vec<Ink>,
    pub border: Vec<([i32; 2], Image)>,
    pub blue: Vec<Image>,
    pub meniscus: Vec<f32>,
}

fn noise(x: i32, y: i32) -> i32 {
    let v = (x as u32).wrapping_mul(0x85ebca6b) ^ (y as u32).wrapping_mul(0x9e3779b9);
    ((v ^ (v >> 16)).wrapping_mul(0x27d4eb2d) >> 24) as i32 - 128
}

fn grain(mut ink: Ink, n: i32) -> Ink {
    for channel in &mut ink[..3] {
        *channel = (i32::from(*channel) + n).clamp(0, 255) as u8;
    }
    ink
}

fn border_pixel(spec: Photogram, w: i32, x: i32, y: i32) -> Ink {
    let h = w * 2 / 3;
    let dx = x.min(w - 1 - x);
    let dy = y.min(h - 1 - y);
    let d = dx.min(dy);
    let n = noise(x, y);
    let fibre = noise(x / 6, y);
    let edge = d + 40 + noise(x / 31, y / 23) / 78 + fibre / 95 + n / 80;
    if edge < 0 {
        let a = ((d + 53 + x.signum() * 2 + y.signum() * 3) * 5).clamp(0, 74) as u8;
        return [a / 10, a / 5, a / 3, a];
    }
    let [ink, cyan, _] = spec.pigments.map(|c| c.to_rgba());
    let paper = spec.paper.to_rgba();
    let blue = spec.emulsion.to_rgba();
    let mut c = paper;
    // Fibres catch the first and last strokes at different depths.
    let tooth = if dx < dy {
        fibre / 22 + noise(x / 4, y / 19) / 55
    } else {
        noise(x, y / 6) / 28 + noise(x / 13, y / 5) / 57
    };
    let brush = d + 8 + tooth;
    if brush >= 0 {
        c = mix(blue, ink, ((7 - brush) as f32 * 0.09).clamp(0., 0.88));
    } else if edge < 3 {
        c = mix(paper, ink, 0.20);
    } else if dx >= -33 && dy >= -33 && (dx + 25).abs().max((dy + 25).abs()) <= 8 {
        if dx == -25 || dy == -25 || ((dx + 25).pow(2) + (dy + 25).pow(2) - 25).abs() <= 5 {
            c = ink;
        }
    } else if (y - h - 25).abs() <= 5 && (x - w / 2).abs() < 90 {
        let step = (x - w / 2 + 90) / 18;
        if (x - w / 2 + 90) % 18 < 16 {
            c = if step < 5 {
                mix(blue, ink, step as f32 / 5.)
            } else {
                mix(ink, cyan, (step - 5) as f32 / 4.)
            }
        }
    } else if y < 0 && (x - w / 2).abs() < 13 && (y + 25).abs() + (x - w / 2).abs() <= 7 {
        c = spec.stencil.to_rgba();
    } else if (dx + 24).abs() <= if (y / 16) % 5 == 0 { 5 } else { 2 } && y % 16 == 0 && dy >= 0 {
        c = ink;
    } else if (dy + 25).abs() <= 1 && dx > 0 && dx < 82 {
        c = if dx < 22 { spec.stencil.to_rgba() } else { ink };
    }
    grain(c, n / 23 + fibre / 34)
}

impl Stock {
    pub fn make(w: usize, spec: Photogram) -> Self {
        let width = w as i32;
        let h = width * 2 / 3;
        let b = BORDER;
        let mut border = Vec::new();
        for (left, top, cols, rows) in [
            (-b, -b, width + 2 * b, b),
            (-b, h, width + 2 * b, b),
            (-b, 0, b, h),
            (width, 0, b, h),
        ] {
            let mut pixels = Vec::with_capacity((cols * rows) as usize);
            for y in top..top + rows {
                for x in left..left + cols {
                    pixels.push(border_pixel(spec, width, x, y));
                }
            }
            border.push(([left, top], image(cols as usize, pixels)));
        }
        let mut blue = Vec::new();
        for strip in 0..h as usize / STRIP {
            let mut pixels = Vec::with_capacity(STRIP * w);
            for j in 0..STRIP {
                let y = (strip * STRIP + j) as i32;
                let ny = y as f32 / h as f32;
                let brush = noise(1, y) / 58 + noise(3, y / 7) / 50;
                for x in 0..width {
                    let nx = x as f32 / width as f32;
                    let texture = noise(x, y) / 30 + noise(x / 5, y) / 55 + brush;
                    let bloom =
                        (1. - (nx - 0.55).powi(2) * 2. - (ny - 0.39).powi(2) * 1.65).max(0.);
                    let c = mix(
                        spec.emulsion.to_rgba(),
                        spec.pigments[0].to_rgba(),
                        0.27 * bloom,
                    );
                    pixels.push(grain(c, texture));
                }
            }
            blue.push(image(w, pixels));
        }
        let meniscus = (0..w)
            .map(|x| {
                let u = x as f32 / w as f32;
                7. * (u * 12.).sin()
                    + 4. * (u * 26.5).cos()
                    + 1.6 * (u * 81.).sin()
                    + noise(x as i32, 17) as f32 / 155.
            })
            .collect();
        Self {
            width: w,
            mask: mask::Stencil::cut(w * usize::from(spec.span_percent) / 200 * 2, spec),
            tones: dose::tones(spec),
            blue,
            border,
            meniscus,
        }
    }

    pub fn develop(&self, dose: &dose::Field, index: usize, front: f32) -> Image {
        let w = self.width;
        // Include the +1 neighbour row sampled by bilinear interpolation when skipping untouched
        // strips.
        if front >= ((index + 1) * STRIP) as f32 + 38. {
            let first = index * STRIP / 2 * dose.width;
            let end = (first + (STRIP / 2 + 1) * dose.width).min(dose.dose.len());
            if dose.dose[first..end].iter().all(|d| *d == 0) {
                return self.blue[index].clone();
            }
        }
        let mut pixels = Vec::with_capacity(w * STRIP);
        let blank = self.blue[index].pixels.as_chunks::<4>().0;
        let wet = *self.tones.last().unwrap();
        let stride = dose.width;
        for j in 0..STRIP {
            let y = index * STRIP + j;
            let row = y / 2 * stride;
            let next = (row + stride * (y % 2)).min(dose.dose.len() - stride);
            for x in 0..w {
                let behind = front + self.meniscus[x] - y as f32;
                let ground = blank[j * w + x];
                let mut pixel = ground;
                if behind > 0. {
                    let a = x / 2;
                    let b = (a + x % 2).min(stride - 1);
                    let sum = |i: usize| (dose.dose[i + a] >> 2) + (dose.dose[i + b] >> 2);
                    let value = ((sum(row) + sum(next)) >> 4) as usize;
                    if value > 0 {
                        let ink = self.tones[value.min(self.tones.len() - 1)];
                        let tinted = grain(ink, noise(x as i32, y as i32) / 29);
                        pixel = if value < 120 {
                            mix(ground, tinted, value as f32 / 120.)
                        } else {
                            tinted
                        };
                    }
                    if behind < 24. {
                        pixel = mix(ground, pixel, behind / 24.);
                        let glint = (1. - (behind - 3.).abs() * 0.4).max(0.);
                        pixel = mix(pixel, wet, glint * 0.48 + 0.24 * (1. - behind / 24.));
                    }
                }
                pixels.push(pixel);
            }
        }
        image(w, pixels)
    }
}

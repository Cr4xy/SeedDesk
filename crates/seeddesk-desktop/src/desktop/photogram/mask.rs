//! The same holes and spars determine the suspended cutout and its transmission.
//! Coordinates on the drawing board are fractions of the full span.
use super::*;
use theme::photogram::Mask;

pub(super) struct Stencil {
    pub width: i32,
    pub height: i32,
    pub face: Image,
    // Area averages at the pitch of the photosensitive layer.
    pub light: Vec<u8>,
}

// A wing is a ruled surface between its two long spars. Cross veins
// alternate their junctions with each new cell bank. The pterostigma
// (dark weight by the leading edge) casts a separate crescent.
fn wing(x: f32, y: f32, hind: bool) -> f32 {
    let u = (x - 0.011) / if hind { 0.441 } else { 0.473 };
    if !(0.0..1.).contains(&u) {
        return 0.;
    }
    let bow = (u * (1. - u)).sqrt();
    let (spine, half) = if hind {
        (0.27 + 0.20 * u - 0.015 * bow, bow * (0.126 + 0.037 * u))
    } else {
        (0.252 - 0.13 * u - 0.06 * bow, bow * (0.068 + 0.115 * u))
    };
    let reach = y - spine;
    if reach.abs() >= half {
        return 0.;
    }
    let v = (reach / half + 1.) * 0.5;
    // Longitudinal veins fan from the thorax. Each intervening bank
    // has a different number of bowed struts, with closer forks at the tip.
    let bend = 0.48 * (u * 4.8 + v * 3.).sin() + 0.13 * (u * 30. - v * 7.).sin();
    let band = v * 5. + bend * v * (1. - v) * 4.;
    let bank = band.floor();
    let forks = 14. + 3.8 * (1.9 * bank + 0.4).sin();
    let cell = forks * u * (0.86 + 0.14 * u)
        + 0.55 * bank
        + 0.28 * (u * 26. + bank * 2.1 + v * 4.).sin()
        + 0.38 * (u * 9.5 - v * 7. + bank * 4.).cos();
    let cross = (cell - cell.round()).abs();
    let along = (band - band.round()).abs() * half;
    if half - reach.abs() < 0.0035 || (v - 0.15).abs() * half < 0.0013 {
        1.
    } else if (0.76..0.87).contains(&u) && v < 0.16 {
        0.07
    } else if along < 0.0055 || cross < 0.052 || u < 0.07 {
        0.03
    } else {
        0.77 + 0.13 * (band.floor() * 2. + cell.floor()).sin() + 0.09 * u
    }
}

fn dragonfly(x: f32, y: f32) -> f32 {
    let x = (x - 0.5).abs();
    let eye = (x - 0.015).hypot(y - 0.186);
    if eye < 0.016 {
        return if (0.005..0.010).contains(&eye) {
            0.32
        } else {
            1.
        };
    }
    if (x * 1.85).hypot(y - 0.251) < 0.060 {
        return if (x - 0.012).abs() < 0.003 { 0.20 } else { 1. };
    }
    let tail = (y - 0.30) / 0.348;
    if (0.0..1.).contains(&tail) && x < 0.014 - tail * 0.007 + 0.002 * (tail * 56.).cos() {
        return if (tail * 9.).fract() < 0.13 { 0.19 } else { 1. };
    }
    if x < 0.086 {
        for (root, slope) in [(0.21, -0.77), (0.26, 1.4), (0.28, 1.95)] {
            if (y - root - x * slope + (x - 0.055).max(0.) * slope * 1.2).abs() < 0.0022 {
                return 0.94;
            }
        }
    }
    wing(x, y, false).max(wing(x, y, true))
}

fn fern(x: f32, y: f32) -> f32 {
    // A bowed rachis with alternating pinnate leaflets.
    let u = x * 0.86 + (0.64 - y) * 0.52 - 0.055;
    if !(0.0..1.).contains(&u) {
        return 0.;
    }
    let v = y * 0.86 + x * 0.52 - 0.56 + 0.35 * u * (1. - u);
    if v.abs() < 0.009 - 0.006 * u {
        return 1.;
    }
    let s = v.abs();
    let index = (u - s * 0.71) * 17. + 0.22 * v.signum();
    let base = index.round() / 17.;
    let length = 0.26 * (1. - base) * (5. * base).min(1.);
    if s >= length || base < 0.1 {
        return 0.;
    }
    let d = (index - index.round()).abs();
    let width = 0.44 * (1. - (s / length).powi(3));
    if d < 0.041 && s > 0.014 {
        0.05
    } else if d < width {
        0.7 + 0.28 * (s * 236. - d * 3.).cos()
    } else {
        0.
    }
}

impl Stencil {
    pub fn cut(width: usize, spec: Photogram) -> Self {
        let height = (width / 3) * 2;
        let mut light = vec![0_u16; width * height / 4];
        let mut pixels = Vec::with_capacity(width * height);
        let sample = match spec.mask {
            Mask::Dragonfly => dragonfly,
            Mask::Fern => fern,
        };
        for j in 0..height {
            for i in 0..width {
                let x = (i as f32 + 0.5) / width as f32;
                let y = (j as f32 + 0.5) / width as f32;
                let t = sample(x, y);
                light[(j / 2) * (width / 2) + i / 2] += (t * 255.).round() as u16;
                let mut c = mix(
                    spec.stencil.to_rgba(),
                    spec.paper.to_rgba(),
                    (0.76 - y + 0.24 * (x * 21. + y * 31.).sin()).clamp(0., 1.),
                );
                let alpha = if t == 0. { 0 } else { (28. + 227. * t) as u8 };
                for value in &mut c[..3] {
                    *value = ((u16::from(*value) * u16::from(alpha)) / 255) as u8;
                }
                c[3] = alpha;
                pixels.push(c);
            }
        }
        Self {
            width: width as i32,
            height: height as i32,
            face: image(width, pixels),
            light: light.into_iter().map(|v| ((v + 2) / 4) as u8).collect(),
        }
    }
}

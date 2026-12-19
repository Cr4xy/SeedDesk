//! The emulsion keeps a scalar fluence at each two-by-two device pixel cell.
//! Neither a frame count nor a per-frame opacity controls development.
use super::*;

// Quadrature on the exposure's time axis, independent of presentation.
// Complete bins sample the same linear sweep at any refresh rate.
// Very long gaps keep the full elapsed dose but group adjacent bins.
const BIN: u64 = 20_000;
const MAX_STEPS: u64 = 48;

pub(super) struct Contact {
    pub key: theme_access::DragKey,
    pub origin: [i32; 2],
    pub start: u64,
    pub last: u64,
    covered: Vec<bool>,
}

impl Contact {
    pub fn new(key: theme_access::DragKey, origin: [i32; 2], now: u64) -> Self {
        Self {
            key,
            origin,
            start: now,
            last: now,
            covered: Vec::new(),
        }
    }

    // Only the union on the coating survives this sample. It stays with
    // the contact, so the first wash step cannot retain any occluders.
    pub fn shade(&mut self, field: &Field, shadows: impl Iterator<Item = Rect>) {
        self.covered.clear();
        for r in shadows {
            if self.covered.is_empty() {
                self.covered.resize(field.dose.len(), false);
            }
            for y in r.y..r.bottom() {
                let begin = y as usize * field.width + r.x as usize;
                self.covered[begin..begin + r.width as usize].fill(true);
            }
        }
    }
}

pub(super) struct Field {
    pub width: usize,
    pub dose: Vec<u32>,
}

impl Field {
    pub fn new(w: usize) -> Self {
        Self {
            width: w / 2,
            dose: vec![0; w * w / 6],
        }
    }

    pub fn expose(&mut self, mask: &mask::Stencil, contact: &Contact, to: [i32; 2], now: u64) {
        let tick = |time: u64| time.saturating_sub(contact.start) / BIN;
        let first = tick(contact.last);
        let n = tick(now).saturating_sub(first);
        if n == 0 {
            return;
        }
        let steps = if contact.origin == to {
            1
        } else {
            n.min(MAX_STEPS)
        };
        for i in 0..steps {
            let left = n * i / steps;
            let right = n * (i + 1) / steps;
            let sample = (first + (left + right).div_ceil(2)) * BIN;
            let dt = sample.saturating_sub(contact.last - contact.start);
            let length = now - contact.last;
            let axis = |j: usize| {
                let start = contact.origin[j];
                let position =
                    f64::from(start) + f64::from(to[j] - start) * dt as f64 / length as f64;
                (position * 0.5).round() as i32
            };
            let weight = (right - left).min(u64::from(u32::MAX) / 255) as u32;
            self.add(mask, axis(0), axis(1), weight, &contact.covered);
        }
    }

    fn add(&mut self, mask: &mask::Stencil, x: i32, y: i32, weight: u32, covered: &[bool]) {
        let stride = mask.width / 2;
        let left = x.max(0);
        let right = (x + stride).min(self.width as i32);
        let end = (y + mask.height / 2).min((self.dose.len() / self.width) as i32);
        if left >= right {
            return;
        }
        let n = (right - left) as usize;
        for row in y.max(0)..end {
            let src = ((row - y) * stride + left - x) as usize;
            let dst = row as usize * self.width + left as usize;
            let layer = &mut self.dose[dst..dst + n];
            let light = &mask.light[src..src + n];
            if covered.is_empty() {
                for (d, &t) in layer.iter_mut().zip(light) {
                    *d = d.saturating_add(weight * u32::from(t));
                }
            } else {
                for ((d, &t), &blocked) in layer.iter_mut().zip(light).zip(&covered[dst..dst + n]) {
                    if !blocked {
                        *d = d.saturating_add(weight * u32::from(t));
                    }
                }
            }
        }
    }
}

pub(super) fn tones(spec: Photogram) -> Vec<Ink> {
    let [first, body, white] = spec.pigments.map(|c| c.to_rgba());
    let blue = spec.emulsion.to_rgba();
    // One stop table entry per 1/16 of a full bin. The toe makes brief
    // sweeps just perceptible. The shoulder retains overlap at high dose.
    let half = f32::from(spec.half_dose_ms) * 1000. / BIN as f32 * 255. / 16.;
    (0..=(half * 6.).ceil() as usize)
        .map(|i| {
            let x = i as f32 / half;
            let q = match spec.response {
                theme::photogram::Response::Steep => x * x,
                theme::photogram::Response::Soft => x,
            };
            let t = q / (1. + q);
            if t < 0.25 {
                mix(blue, first, (4. * t).sqrt())
            } else if t < 0.55 {
                mix(first, body, (t - 0.25) / 0.30)
            } else {
                mix(body, white, ((t - 0.55) / 0.30).min(1.))
            }
        })
        .collect()
}

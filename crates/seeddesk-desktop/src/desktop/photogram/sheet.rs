//! Only the current contact is spatial. After lifting the stencil there
//! is just the coating, and after rinsing there are only fixed pixels.
use super::*;
use dose::{Contact, Field};
use stock::{Stock, STRIP};

enum Phase {
    Clean,
    Exposing(Contact, Field),
    Washing {
        since: u64,
        front: f32,
        field: Field,
    },
    Fixed,
}

pub(super) struct Sheet {
    grid: OutputGrid,
    left: i32,
    top: i32,
    stock: Stock,
    strips: Vec<Image>,
    suspended: Option<RasterSceneElement>,
    phase: Phase,
}

impl Sheet {
    pub fn new(grid: OutputGrid, stock: Stock) -> Self {
        let w = grid.device_offset(grid.output.width);
        let h = grid.device_offset(grid.output.height);
        let width = stock.width as i32;
        Self {
            grid,
            left: ((w - width) * 4 / 5).min(w - width - 60),
            top: (h - 2 * width / 3) / 2,
            strips: stock.blue.clone(),
            stock,
            suspended: None,
            phase: Phase::Clean,
        }
    }

    fn shadow(&self, r: Rect) -> Option<Rect> {
        let g = self.grid;
        let o = g.output;
        let width = self.stock.width as i32;
        let x = |v| (g.device_x(i32::clamp(v, o.x, o.right())) - self.left).clamp(0, width);
        let y = |v| (g.device_y(i32::clamp(v, o.y, o.bottom())) - self.top).clamp(0, width * 2 / 3);
        let left = x(r.x) / 2;
        let top = y(r.y) / 2;
        let width = (x(r.right()) + 1) / 2 - left;
        let height = (y(r.bottom()) + 1) / 2 - top;
        (width > 0 && height > 0).then_some(Rect {
            x: left,
            y: top,
            width,
            height,
        })
    }

    fn layer(&self, x: i32, y: i32, image: &Image) -> RasterSceneElement {
        RasterSceneElement {
            solid_elements_before: 0,
            rectangle: self.grid.device_rect(
                self.left + x,
                self.top + y,
                image.width as i32,
                image.height as i32,
            ),
            image: image.clone(),
            pointer_opaque: false,
        }
    }

    fn suspend(&self, origin: [i32; 2]) -> Option<RasterSceneElement> {
        let mask = &self.stock.mask;
        let [x, y] = origin;
        let g = self.grid;
        let left = (-self.left - x).max(0);
        let top = (-self.top - y).max(0);
        let end = (g.device_offset(g.output.width) - self.left - x).min(mask.width);
        let bottom = (g.device_offset(g.output.height) - self.top - y).min(mask.height);
        if left >= end || top >= bottom {
            return None;
        }
        if (left, top, end, bottom) == (0, 0, mask.width, mask.height) {
            return Some(self.layer(x, y, &mask.face));
        }
        let mut pixels = Vec::with_capacity(((end - left) * (bottom - top)) as usize);
        for j in top..bottom {
            let row = j * mask.width;
            pixels.extend_from_slice(
                &mask.face.pixels.as_chunks::<4>().0[(row + left) as usize..(row + end) as usize],
            );
        }
        if !pixels.iter().any(|pixel| pixel[3] != 0) {
            return None;
        }
        Some(self.layer(x + left, y + top, &image((end - left) as usize, pixels)))
    }

    fn wash(&mut self, field: &Field, old: f32, front: f32) {
        // The crest meanders by at most 14 pixels, with a 24-pixel
        // diffusion zone behind it. Finished strips are immutable.
        for (i, strip) in self.strips.iter_mut().enumerate() {
            let top = (i * STRIP) as f32;
            if top < front + 14. && top + STRIP as f32 > old - 38. {
                *strip = self.stock.develop(field, i, front);
            }
        }
    }

    fn clean(&mut self) {
        self.phase = Phase::Clean;
        self.suspended = None;
        self.strips.clone_from(&self.stock.blue);
    }

    pub fn advance(
        &mut self,
        now: u64,
        spec: Photogram,
        moving: Option<(theme_access::DragKey, Rect)>,
        extents: &[Rect],
    ) -> bool {
        let g = self.grid;
        let o = g.output;
        let local = moving.filter(|(_, r)| {
            o.contains(Point {
                x: f64::from(r.x) + f64::from(r.width) * 0.5,
                y: f64::from(r.y) + f64::from(r.height) * 0.5,
            })
        });
        if moving.is_some() && local.is_none() && matches!(self.phase, Phase::Exposing(..)) {
            self.clean();
            return false;
        }
        if local.is_none() && matches!(self.phase, Phase::Fixed | Phase::Clean) {
            return false;
        }
        let phase = std::mem::replace(&mut self.phase, Phase::Clean);
        if let Some((key, r)) = local {
            let origin = [
                g.device_x(r.right().min(o.right())) + 12 - self.left,
                g.device_y(r.y + r.height / 2) - self.stock.mask.height / 2 - self.top,
            ];
            let (mut contact, field) = match phase {
                Phase::Exposing(mut contact, mut field)
                    if contact.key.same_carry(key) && contact.last <= now =>
                {
                    // A new shadow cannot cover light already received.
                    field.expose(&self.stock.mask, &contact, origin, now);
                    if origin != contact.origin {
                        self.suspended = self.suspend(origin);
                    }
                    contact.key = key;
                    contact.origin = origin;
                    contact.last = now;
                    (contact, field)
                }
                _ => {
                    self.clean();
                    self.suspended = self.suspend(origin);
                    (Contact::new(key, origin, now), Field::new(self.stock.width))
                }
            };
            contact.shade(
                &field,
                extents
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| key.index != *i)
                    .filter_map(|(_, &r)| self.shadow(r)),
            );
            self.phase = Phase::Exposing(contact, field);
            return false;
        }
        let (since, old, field) = match phase {
            Phase::Exposing(contact, mut field) => {
                field.expose(&self.stock.mask, &contact, contact.origin, now);
                self.suspended = None;
                (now, -14., field)
            }
            Phase::Washing {
                since,
                front,
                field,
            } => (since, front, field),
            _ => return false,
        };
        let t = (now.saturating_sub(since) as f32 / (1000. * f32::from(spec.wash_ms))).min(1.);
        let front = (self.stock.blue.len() as f32 * STRIP as f32 + 56.) * t - 14.;
        if front > old {
            self.wash(&field, old, front);
        }
        self.phase = if t < 1. {
            Phase::Washing {
                since,
                front,
                field,
            }
        } else {
            Phase::Fixed
        };
        t < 1.
    }

    pub fn append(&self, out: &mut Vec<RasterSceneElement>) {
        out.extend(self.suspended.iter().cloned());
        out.extend(
            self.stock
                .border
                .iter()
                .map(|&([x, y], ref image)| self.layer(x, y, image)),
        );
        out.extend(
            self.strips
                .iter()
                .enumerate()
                .map(|(i, image)| self.layer(0, (i * STRIP) as i32, image)),
        );
    }
}

//! A clockwork in unused bar space. Two pointer-transparent rasters: the
//! instrument and a hairline from the engaged button along the inner margin.
//! Art is in local coordinates along/across the strip, even on a side bar.

use super::*;
use seeddesk_ui::appearance::{icon_set::ink::segment_distance, motion::blend, theme::Color};
use std::f32::consts::TAU;

#[derive(PartialEq)]
pub(super) struct Place {
    case: Rect,
    rail: Rect,
    edge: BarEdge,
    pixels: [[i32; 2]; 2],
}

pub(super) struct Art {
    pub(super) place: Place,
    images: [Arc<RasterImage>; 2],
}

impl Art {
    pub(super) fn owns(&self, raster: &PendingRasterSceneElement) -> bool {
        self.images
            .iter()
            .any(|image| Arc::ptr_eq(image, &raster.image))
    }

    pub(super) fn push(&self, scene: &mut SceneLayers<'_>) {
        for (image, rect) in self.images.iter().zip([self.place.case, self.place.rail]) {
            scene.rasters.push(PendingRasterSceneElement::new(
                scene.solids.len(),
                SceneRect::from_logical(rect),
                Arc::clone(image),
                false,
            ));
        }
    }
}

fn gearing(link: &Link) -> (&[u8], u8) {
    (
        &link.model.teeth[..link.order.len()],
        link.model.flywheel_teeth,
    )
}

/// Leave room for the longest open chip even while all chips are closed.
/// If the space disappears the entire coupling, including sound, lets go.
pub(super) fn place(
    grid: OutputGrid,
    output: ShellOutput,
    view: &BarProjection,
    link: &Link,
) -> Option<Place> {
    let edge = view.edge;
    let bar = bar_rect(output);
    let depth = if edge.is_side() {
        bar.width
    } else {
        bar.height
    };
    if !(24..=64).contains(&depth) || window_button_margin() < 2 {
        return None;
    }
    let end = edge.end(view.buttons.last()?.rectangle);
    let spare = if edge.is_side()
        || view
            .buttons
            .iter()
            .any(|b| b.open || b.rectangle.width >= window_button_width())
    {
        0
    } else {
        (window_button_width() - window_button_mark_width()).max(0)
    };
    let start = end + window_button_gap().max(2) + spare;
    let (teeth, flywheel) = gearing(link);
    let sum = teeth.iter().map(|n| i32::from(*n)).sum::<i32>() + i32::from(flywheel);
    // Short bars can take a smaller train at the same gear ratio.
    // Keep at least one logical pixel per tooth and never take chip space.
    let available = edge.end(view.strip) - start;
    if available < sum + 14 {
        return None;
    }
    let length = ((sum + 14) * depth / 25).min(available);
    let case = edge.span(edge.inset_across(bar, 1), start, length);
    let (_, button) = linked(view, link.order.len()).nth(link.train.active())?;
    let from = edge.start(button) + edge.length(button) / 2;
    if !(1..=2048).contains(&(start - from)) {
        return None;
    }
    let inner = match edge {
        BarEdge::Bottom => BarEdge::Top,
        BarEdge::Top => BarEdge::Bottom,
        BarEdge::Left => BarEdge::Right,
        BarEdge::Right => BarEdge::Left,
    };
    let rail = edge.span(
        inner.strip(
            edge.inset_across(bar, 1),
            (window_button_margin() - 1).min(3),
        ),
        from,
        start - from,
    );
    // Native device edges matter at fractional scale. A raster must
    // cover exactly the pixels the broker computes from its placement.
    let pixels = [case, rail].map(|r| {
        let w = grid.device_x(r.right()) - grid.device_x(r.x);
        let h = grid.device_y(r.bottom()) - grid.device_y(r.y);
        if edge.is_side() {
            [h, w]
        } else {
            [w, h]
        }
    });
    if pixels[0][0] > 1024 || pixels[0][1] > 192 || pixels[1][0] > 8192 || pixels[1][1] > 12 {
        return None;
    }
    Some(Place {
        case,
        rail,
        edge,
        pixels,
    })
}

type Position = (f32, f32);

struct Plate {
    side: bool,
    flip: bool,
    length: i32,
    depth: i32,
    pixels: Vec<u8>,
}

impl Plate {
    fn new(edge: BarEdge, [length, depth]: [i32; 2], ink: Color) -> Self {
        Self {
            length,
            depth,
            side: edge.is_side(),
            flip: matches!(edge, BarEdge::Left | BarEdge::Top),
            pixels: ink.premultiplied().repeat((length * depth) as usize),
        }
    }

    fn finish(self) -> Arc<RasterImage> {
        let (width, height) = if self.side {
            (self.depth, self.length)
        } else {
            (self.length, self.depth)
        };
        let (width, height) = (width as u32, height as u32);
        Arc::new(RasterImage {
            id: raster_image_identity(width, height, &self.pixels),
            width,
            height,
            pixels: self.pixels.into(),
        })
    }

    fn stroke(&mut self, a: Position, b: Position, width: f32, ink: Color) {
        let reach = width * 0.5 + 0.5;
        let rgb = ink.rgb_channels();
        let xs = ((a.0.min(b.0) - reach) as i32).max(0)
            ..((a.0.max(b.0) + reach).ceil() as i32).min(self.length);
        let ys = ((a.1.min(b.1) - reach) as i32).max(0)
            ..((a.1.max(b.1) + reach).ceil() as i32).min(self.depth);
        for y in ys {
            for x in xs.clone() {
                let coverage = (reach - segment_distance(x as f32 + 0.5, y as f32 + 0.5, a, b))
                    .clamp(0.0, 1.0);
                if coverage <= 0.0 {
                    continue;
                }
                let row = if self.flip { self.depth - 1 - y } else { y };
                let pixel = if self.side {
                    x * self.depth + row
                } else {
                    row * self.length + x
                };
                let start = pixel as usize * 4;
                for (channel, source) in self.pixels[start..start + 4]
                    .iter_mut()
                    .zip(rgb.into_iter().chain([255]))
                {
                    *channel = (f32::from(*channel) * (1.0 - coverage)
                        + f32::from(source) * coverage)
                        .round() as u8;
                }
            }
        }
    }

    fn disc(&mut self, at: Position, radius: f32, ink: Color) {
        self.stroke(at, at, 2.0 * radius, ink);
    }
}

pub(super) fn draw(place: Place, link: &Link) -> Art {
    let [ground, metal, enamel, index] = link.model.colours;
    let (teeth, flywheel) = gearing(link);
    let mut face = Plate::new(place.edge, place.pixels[0], ground);
    let mut rail = Plate::new(place.edge, place.pixels[1], Color::TRANSPARENT);
    let module = (face.depth as f32 / 24.0).min(
        face.length as f32
            / (teeth.iter().map(|&n| f32::from(n)).sum::<f32>() + f32::from(flywheel) + 14.0),
    );
    let y = face.depth as f32 * 0.5 + 0.7 * module;
    let rim = blend(ground, metal, 0.56);
    let shade = blend(ground, metal, 0.25);
    let mut x = 3.5 * module;
    // Both rasters start at exactly the same inner device edge. Match
    // stroke centres even when a fractional scale rounds the rail depth.
    let half = rail.depth as f32 * 0.5;
    let line = (half * 0.59).max(1.0);
    let terminal = (half * 0.9).min(module);
    let trace = blend(ground, enamel, 0.72);
    rail.stroke((half, half), (rail.length as f32, half), line, trace);
    rail.disc((half, half), terminal, enamel);
    rail.disc((half, half), terminal * 0.44, ground);
    for (i, n) in teeth.iter().copied().chain([flywheel]).enumerate() {
        let wheel = i == teeth.len();
        let active = i == link.train.active();
        // Only the outer gear meshes. A pin in the inner flywheel's
        // slot takes up the backlash before it can carry that mass.
        let mesh = link.train.pinion(i);
        let phase = if wheel { link.train.flywheel(i) } else { mesh };
        let pitch = TAU / f32::from(n);
        let angle = (phase.rem_euclid(f64::from(n)) as f32) * pitch;
        let r = f32::from(n) * module * 0.5;
        x += r;
        let centre = (x, y);
        let ring = if active {
            enamel
        } else if wheel {
            index
        } else {
            metal
        };
        let spoke = |theta: f32, length: f32| (x + theta.cos() * length, y + theta.sin() * length);
        if active {
            face.stroke((0.0, half), (x, half), line, trace);
            face.stroke((x, half), (x, y - r), line, trace);
            face.disc((x, half), terminal, enamel);
            face.disc((x, half), terminal * 0.44, ground);
        }
        // The demarcation between rim and tooth lies below the pitch
        // circle. Leave running clearance for the neighbouring tooth tip.
        face.disc(centre, r - 0.66 * module, ring);
        for j in 0..n {
            let theta = (mesh.rem_euclid(f64::from(n)) as f32 + f32::from(j)) * pitch;
            face.stroke(
                spoke(theta, r - 0.78 * module),
                spoke(theta, r - 0.04 * module),
                1.22 * module,
                ring,
            );
        }
        face.disc(centre, r - 1.68 * module, ground);
        if wheel {
            face.disc(centre, r - 2.2 * module, shade);
            face.disc(centre, r - 3.15 * module, ground);
            // A spring follower rises over the crown of each passing tooth.
            let offset = if i.is_multiple_of(2) {
                phase
            } else {
                0.5 - phase
            };
            let lift = (1.0 - (offset * std::f64::consts::TAU).cos() as f32) * 0.9 * module;
            for notch in 0..n {
                let a = angle
                    + (f32::from(notch) + if i.is_multiple_of(2) { 0.0 } else { 0.5 }) * pitch;
                face.disc(spoke(a, r - 2.2 * module), 0.42 * module, metal);
            }
            let pivot = (x + r + 6.6 * module, y - 5.6 * module);
            let tip = (x + r - 2.1 * module + lift, y);
            let knee = (tip.0 + 2.3 * module, tip.1 - 0.3 * module);
            face.stroke(knee, pivot, 2.1 * module, ground);
            face.stroke(knee, pivot, 1.35 * module, metal);
            face.stroke(tip, knee, 1.4 * module, enamel);
            face.disc(pivot, 2.4 * module, shade);
            face.disc(pivot, 1.78 * module, metal);
            face.disc(pivot, 1.14 * module, ground);
            face.disc(pivot, 0.54 * module, index);
        }
        for j in 0..3 {
            let theta = angle + TAU * (j as f32) / 3.0;
            let colour = if j == 0 {
                if wheel {
                    enamel
                } else {
                    index
                }
            } else {
                rim
            };
            face.stroke(
                centre,
                spoke(theta, r - 1.55 * module),
                if j == 0 { 1.22 * module } else { 0.86 * module },
                colour,
            );
        }
        face.disc(centre, 1.82 * module, ring);
        face.disc(centre, 0.92 * module, ground);
        let pin = mesh.rem_euclid(f64::from(n)) as f32 * pitch;
        if wheel {
            let reach = pitch * link.model.backlash as f32 * 0.5;
            let cut = |a| spoke(a, r - 1.25 * module);
            face.stroke(
                cut(angle - reach),
                cut(angle + reach),
                1.65 * module,
                ground,
            );
            face.disc(cut(pin), 0.73 * module, enamel);
        } else {
            face.disc(
                spoke(pin, r - module * 1.1),
                0.72 * module,
                if active { ground } else { index },
            );
        }
        x += r;
    }
    Art {
        place,
        images: [face.finish(), rail.finish()],
    }
}

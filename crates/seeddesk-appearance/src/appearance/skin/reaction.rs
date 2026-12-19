//! Pure, clockless renderer for `theme::reactions` (`Act` and notification `Style`) via `Painter`
//! (gated by `plays()`). Custom strokes/dots/stripes scale by `Painter::unit`, whereas glows and
//! edges stay in logical pixels.

use super::super::theme::reactions::{Act, Personality, Reaction, Style};
use super::super::theme::{Color, FaceRole, TextStyle};
use super::{Align, Area, Corner, Corners, Edge, Fill, Glow, Painter, Part, Point, Shaped, Text};

#[must_use]
pub fn plays() -> bool {
    !super::super::reduced_motion()
        && !super::super::high_contrast()
        && super::super::screen_effects()
}

#[must_use]
pub fn playing(reaction: &Reaction, elapsed_micros: u64) -> bool {
    elapsed_micros < reaction.duration_micros()
}

/// Whether `personality`, `elapsed_micros` after its card began to arrive
/// on an arrival `arrival_micros` long, is still playing: from the card's
/// arrival until it has played for its duration once the card stands.
#[must_use]
pub fn personality_playing(
    personality: &Personality,
    elapsed_micros: u64,
    arrival_micros: u64,
) -> bool {
    elapsed_micros < arrival_micros.saturating_add(personality.duration_micros())
}

/// Normalized [0, 1) post-landing progress from `elapsed_micros` since arrival start; returns
/// `None` while still arriving (broker moves the card as one picture that external decoration
/// cannot track) or once finished.
fn landed(personality: &Personality, card: &Card<'_>, elapsed_micros: u64) -> Option<f32> {
    let after = elapsed_micros.checked_sub(card.arrival_micros)?;
    let duration = personality.duration_micros().max(1);
    (after < duration).then(|| after as f32 / duration as f32)
}

/// Which pulse of `reaction` is playing `elapsed_micros` after it began,
/// and how far through it, from 0 to 1; nothing once it has played.
#[must_use]
pub fn pulse(reaction: &Reaction, elapsed_micros: u64) -> Option<(u32, f32)> {
    if !playing(reaction, elapsed_micros) {
        return None;
    }
    let pulses = reaction.pulses.max(1);
    let each = (reaction.duration_micros() / u64::from(pulses)).max(1);
    let index = u32::try_from(elapsed_micros / each)
        .unwrap_or(u32::MAX)
        .min(pulses - 1);
    let into = elapsed_micros.saturating_sub(u64::from(index) * each);
    Some((index, (into as f32 / each as f32).clamp(0.0, 1.0)))
}

#[must_use]
pub fn colour(colours: &[Color], index: usize, fallback: Color) -> Color {
    colours.get(index).copied().unwrap_or(fallback)
}

/// Draws `reaction` over `area`, `elapsed_micros` after it began, in its
/// colours or `fallback`; `corners` are the corners of what it decorates,
/// `word` what a stamp says and `seed` what scatters its ink. Nothing is
/// drawn once it has played, or for an act this build does not know.
#[allow(clippy::too_many_arguments)] // One reaction, the box it decorates and how it is said.
pub fn draw(
    painter: &mut impl Painter,
    reaction: &Reaction,
    area: Area,
    corners: Corners,
    elapsed_micros: u64,
    fallback: Color,
    word: &str,
    seed: u64,
) {
    let Some((_, t)) = pulse(reaction, elapsed_micros) else {
        return;
    };
    if area.is_empty() {
        return;
    }
    painter.part(Part::State);
    let main = colour(&reaction.colours, 0, fallback);
    match reaction.act {
        Act::Sweep => sweep(painter, area, t, main, colour(&reaction.colours, 1, main)),
        Act::Alert => alert(painter, area, corners, t, main),
        Act::Stamp => stamp(painter, area, t, main, word, seed),
        Act::Groove => groove(painter, area, t, &reaction.colours, fallback),
        Act::Scan => scan(painter, area, t, main),
        Act::Flash => flash(painter, area, t, main, colour(&reaction.colours, 1, main)),
        Act::Ripple => ripple(painter, area, t, main),
        Act::Prism => prism(painter, area, corners, t, &reaction.colours, fallback),
        Act::Unknown => {}
    }
}

#[must_use]
pub fn faded(colour: Color, share: f32) -> Color {
    let share = if share.is_finite() {
        share.clamp(0.0, 1.0)
    } else {
        0.0
    };
    colour.with_alpha((f32::from(colour.alpha()) * share).round() as u8)
}

#[must_use]
pub fn mixed(from: Color, to: Color, toward: f32) -> Color {
    let toward = toward.clamp(0.0, 1.0);
    let [a, b] = [from.to_rgba(), to.to_rgba()];
    let channel = |index: usize| {
        (f32::from(a[index]) + (f32::from(b[index]) - f32::from(a[index])) * toward).round() as u8
    };
    Color::rgba(channel(0), channel(1), channel(2), channel(3))
}

fn envelope(t: f32, rise: f32, fall: f32) -> f32 {
    let up = if rise > 0.0 { t / rise } else { 1.0 };
    let down = if fall > 0.0 { (1.0 - t) / fall } else { 1.0 };
    up.min(down).clamp(0.0, 1.0)
}

fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Overshooting a little and settling: a bounce onto its place.
fn ease_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0) - 1.0;
    let overshoot = 1.70158;
    1.0 + t * t * ((overshoot + 1.0) * t + overshoot)
}

fn boxed(left: f32, top: f32, width: f32, height: f32) -> Area {
    let (x, y) = (left.round() as i32, top.round() as i32);
    Area::new(
        x,
        y,
        ((left + width).round() as i32 - x).max(1),
        ((top + height).round() as i32 - y).max(1),
    )
}

fn within(inner: Area, outer: Area) -> Option<Area> {
    let left = inner.x.max(outer.x);
    let top = inner.y.max(outer.y);
    let right = inner.right().min(outer.right());
    let bottom = inner.bottom().min(outer.bottom());
    (right > left && bottom > top).then(|| Area::new(left, top, right - left, bottom - top))
}

fn scatter(seed: u64, index: u32) -> f32 {
    let mut value = seed ^ (u64::from(index).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    value ^= value >> 33;
    value = value.wrapping_mul(0xff51_afd7_ed55_8ccd);
    value ^= value >> 33;
    (value % 10_000) as f32 / 10_000.0
}

fn glowing(area: Area, colour: Color, blur: f32, glow: Color) -> Shaped {
    Shaped {
        area,
        corners: Corners::SQUARE,
        fill: Fill::Solid(colour),
        edge: None,
        glow: Some(Glow {
            offset: [0.0, 0.0],
            blur,
            spread: 0.0,
            color: glow,
        }),
    }
}

fn sweep(painter: &mut impl Painter, area: Area, t: f32, main: Color, trail: Color) {
    let unit = painter.unit() as f32;
    let strength = envelope(t, 0.08, 0.3);
    let head = area.x as f32 + area.width as f32 * ease_in_out(t);
    let tail = (area.width as f32 * 0.35).max(24.0 * unit);
    if let Some(band) = within(
        boxed(head - tail, area.y as f32, tail, area.height as f32),
        area,
    ) {
        painter.shaped(&Shaped {
            area: band,
            corners: Corners::SQUARE,
            fill: Fill::Linear {
                from: [0.0, 0.5],
                to: [1.0, 0.5],
                colors: [faded(trail, 0.0), faded(trail, 0.4 * strength)],
            },
            edge: None,
            glow: None,
        });
    }
    let line = 3.0 * unit;
    if let Some(edge) = within(
        boxed(head - line / 2.0, area.y as f32, line, area.height as f32),
        area,
    ) {
        painter.shaped(&glowing(
            edge,
            faded(main, strength),
            14.0,
            faded(main, 0.8 * strength),
        ));
    }
    let foot = 2.0 * unit;
    if let Some(lit) = within(
        boxed(
            area.x as f32,
            area.bottom() as f32 - foot,
            head - area.x as f32,
            foot,
        ),
        area,
    ) {
        painter.shaped(&glowing(
            lit,
            faded(main, 0.9 * strength),
            8.0,
            faded(main, 0.6 * strength),
        ));
    }
}

fn alert(painter: &mut impl Painter, area: Area, corners: Corners, t: f32, main: Color) {
    let strength = (std::f32::consts::PI * t).sin().max(0.0);
    painter.shaped(&Shaped {
        area,
        corners,
        fill: Fill::Solid(faded(main, 0.14 * strength)),
        edge: Some(Edge::new(2.0, faded(main, 0.9 * strength))),
        glow: Some(Glow {
            offset: [0.0, 0.0],
            blur: 16.0,
            spread: 2.0,
            color: faded(main, 0.7 * strength),
        }),
    });
}

/// How a stamp stands `t` of the way: how large against its resting size,
/// and how much ink it has.
fn stamp_pose(t: f32) -> (f32, f32) {
    let landing = 0.14;
    if t < landing {
        let along = ease_out(t / landing);
        (2.2 - 1.2 * along, 0.35 + 0.65 * along)
    } else if t > 0.72 {
        (1.0, ((1.0 - t) / 0.28).clamp(0.0, 1.0))
    } else {
        // The slam squashes it a little, and it springs back.
        let after = ((t - landing) / 0.1).clamp(0.0, 1.0);
        (
            1.0 - 0.06 * (1.0 - after) * (after * std::f32::consts::PI).sin(),
            1.0,
        )
    }
}

fn stamp(painter: &mut impl Painter, area: Area, t: f32, main: Color, word: &str, seed: u64) {
    if word.is_empty() {
        return;
    }
    let unit = painter.unit() as f32;
    let (scale, ink) = stamp_pose(t);
    let ink = 0.92 * ink;
    let height = (area.height as f32 * 0.8).min(40.0 * unit);
    let size = height / unit * 0.48;
    let width = ((word.chars().count() as f32 * size * 0.74 + size * 1.8) * unit)
        .min(area.width as f32 * 0.92);
    let drift = (scatter(seed, 0) - 0.5) * (area.width as f32 - width).max(0.0) * 0.5;
    let centre = [
        area.x as f32 + area.width as f32 / 2.0 + drift,
        area.y as f32 + area.height as f32 / 2.0,
    ];
    let (w, h) = (width * scale, height * scale);
    let frame = boxed(centre[0] - w / 2.0, centre[1] - h / 2.0, w, h);
    let bend = Corners::all(Corner::Round(4.0 * scale));
    painter.shaped(&Shaped {
        area: frame,
        corners: bend,
        fill: Fill::Solid(faded(main, 0.08 * ink)),
        edge: Some(Edge::new(3.0 * scale, faded(main, ink))),
        glow: None,
    });
    let inset = (4.0 * unit * scale).round() as i32;
    painter.shaped(&Shaped {
        area: frame.inset(inset),
        corners: Corners::all(Corner::Round(2.0 * scale)),
        fill: Fill::Solid(Color::TRANSPARENT),
        edge: Some(Edge::new(1.0 * scale, faded(main, 0.8 * ink))),
        glow: None,
    });
    painter.part(Part::Label);
    painter.text(
        frame,
        &Text {
            text: word,
            style: TextStyle::new(size * scale, (h / unit).round() as i32),
            color: faded(main, ink),
            align: Align::Center,
            face: FaceRole::Heading,
        },
    );
    painter.part(Part::State);
    if t >= 0.14 {
        let spread = 1.0 + 0.25 * ((t - 0.14) / 0.86).clamp(0.0, 1.0);
        for index in 1..=8 {
            let angle = scatter(seed, index) * std::f32::consts::TAU;
            let reach = 0.55 + 0.35 * scatter(seed, index + 16);
            let dot = (1.5 + 3.0 * scatter(seed, index + 32)) * unit;
            let x = centre[0] + angle.cos() * w * reach * spread;
            let y = centre[1] + angle.sin() * h * reach * spread * 1.4;
            painter.shaped(&Shaped {
                area: boxed(x - dot, y - dot, dot * 2.0, dot * 2.0),
                corners: Corners::all(Corner::Round(dot / unit)),
                fill: Fill::Solid(faded(main, 0.8 * ink)),
                edge: None,
                glow: None,
            });
        }
    }
}

fn groove(painter: &mut impl Painter, area: Area, t: f32, colours: &[Color], fallback: Color) {
    let unit = painter.unit() as f32;
    let shades: Vec<Color> = if colours.is_empty() {
        vec![
            fallback,
            mixed(fallback, Color::rgba(255, 255, 255, fallback.alpha()), 0.35),
            mixed(fallback, Color::rgba(0, 0, 0, fallback.alpha()), 0.35),
        ]
    } else {
        colours.to_vec()
    };
    let count = shades.len() as f32;
    let stripe = (area.height as f32 / (count * 2.0)).clamp(2.0 * unit, 7.0 * unit);
    let stagger = 0.08;
    let span = 1.0 - stagger * (count - 1.0);
    for (index, shade) in shades.iter().enumerate() {
        let local = ((t - stagger * index as f32) / span).clamp(0.0, 1.0);
        if local <= 0.0 || local >= 1.0 {
            continue;
        }
        let (left, right) = if local < 0.45 {
            let along = ease_back(local / 0.45);
            (area.x as f32, area.x as f32 + area.width as f32 * along)
        } else if local < 0.7 {
            (area.x as f32, area.right() as f32)
        } else {
            let along = ease_in_out((local - 0.7) / 0.3);
            (
                area.x as f32 + area.width as f32 * along,
                area.right() as f32,
            )
        };
        let top = area.bottom() as f32 - stripe * (count - index as f32);
        let Some(band) = within(boxed(left, top, right - left, stripe), area) else {
            continue;
        };
        let round = Corner::Round(stripe / unit / 2.0);
        painter.shaped(&Shaped {
            area: band,
            corners: Corners([Corner::Square, round, round, Corner::Square]),
            fill: Fill::Solid(faded(*shade, 0.9)),
            edge: None,
            glow: None,
        });
    }
}

fn scan(painter: &mut impl Painter, area: Area, t: f32, main: Color) {
    let unit = painter.unit() as f32;
    let strength = envelope(t, 0.06, 0.18);
    let y = area.y as f32 + area.height as f32 * ease_in_out(t);
    let trail = (28.0 * unit).min(y - area.y as f32);
    if trail >= 1.0 {
        painter.shaped(&Shaped {
            area: boxed(area.x as f32, y - trail, area.width as f32, trail),
            corners: Corners::SQUARE,
            fill: Fill::Linear {
                from: [0.5, 0.0],
                to: [0.5, 1.0],
                colors: [faded(main, 0.0), faded(main, 0.3 * strength)],
            },
            edge: None,
            glow: None,
        });
    }
    let line = 2.0 * unit;
    if let Some(lit) = within(
        boxed(area.x as f32, y - line / 2.0, area.width as f32, line),
        area,
    ) {
        painter.shaped(&glowing(
            lit,
            faded(main, strength),
            10.0,
            faded(main, 0.8 * strength),
        ));
    }
    brackets(painter, area, faded(main, strength));
}

fn brackets(painter: &mut impl Painter, area: Area, colour: Color) {
    let unit = painter.unit() as f32;
    let arm = (24.0 * unit)
        .min(area.width as f32 / 4.0)
        .min(area.height as f32 / 4.0);
    let thick = 2.0 * unit;
    let (left, top) = (area.x as f32, area.y as f32);
    let (right, bottom) = (area.right() as f32, area.bottom() as f32);
    for (x, y, across, down) in [
        (left, top, 1.0, 1.0),
        (right, top, -1.0, 1.0),
        (right, bottom, -1.0, -1.0),
        (left, bottom, 1.0, -1.0),
    ] {
        let horizontal = if across > 0.0 { x } else { x - arm };
        let vertical = if down > 0.0 { y } else { y - arm };
        painter.fill(
            boxed(
                horizontal,
                if down > 0.0 { y } else { y - thick },
                arm,
                thick,
            ),
            colour,
        );
        painter.fill(
            boxed(
                if across > 0.0 { x } else { x - thick },
                vertical,
                thick,
                arm,
            ),
            colour,
        );
    }
}

fn flash(painter: &mut impl Painter, area: Area, t: f32, light: Color, mount: Color) {
    let unit = painter.unit() as f32;
    let burst = (1.0 - t / 0.35).clamp(0.0, 1.0);
    if burst > 0.0 {
        painter.fill(area, faded(light, 0.6 * burst * burst));
    }
    if t < 0.1 {
        return;
    }
    let settle = ease_out((t - 0.1) / 0.2);
    let ink = envelope((t - 0.1) / 0.9, 0.15, 0.25);
    let size = (22.0 * unit)
        .min(area.width as f32 / 5.0)
        .min(area.height as f32 / 5.0)
        * (1.5 - 0.5 * settle);
    let (left, top) = (area.x as f32, area.y as f32);
    let (right, bottom) = (area.right() as f32, area.bottom() as f32);
    // Each mount is a square cut away along its diagonal facing the middle
    // of the picture: a triangle holding the picture's corner.
    let cut = Corner::Cut(size / unit);
    let square = Corner::Square;
    for (x, y, corners) in [
        (left, top, [square, square, cut, square]),
        (right - size, top, [square, square, square, cut]),
        (right - size, bottom - size, [cut, square, square, square]),
        (left, bottom - size, [square, cut, square, square]),
    ] {
        painter.shaped(&Shaped {
            area: boxed(x, y, size, size),
            corners: Corners(corners),
            fill: Fill::Solid(faded(mount, ink)),
            edge: None,
            glow: None,
        });
    }
}

fn ripple(painter: &mut impl Painter, area: Area, t: f32, main: Color) {
    let unit = painter.unit() as f32;
    let centre = [
        area.x as f32 + area.width as f32 / 2.0,
        area.y as f32 + area.height as f32 / 2.0,
    ];
    let reach = (area.width.max(area.height) as f32 / 2.0).max(8.0 * unit);
    for ring in 0..3 {
        let phase = (t - 0.18 * ring as f32) / 0.64;
        if !(0.0..1.0).contains(&phase) {
            continue;
        }
        let radius = (reach * ease_out(phase)).max(2.0 * unit);
        painter.shaped(&Shaped {
            area: boxed(
                centre[0] - radius,
                centre[1] - radius,
                radius * 2.0,
                radius * 2.0,
            ),
            corners: Corners::all(Corner::Round(radius / unit)),
            fill: Fill::Solid(Color::TRANSPARENT),
            edge: Some(Edge::new(2.0, faded(main, 0.9 * (1.0 - phase)))),
            glow: Some(Glow {
                offset: [0.0, 0.0],
                blur: 6.0,
                spread: 0.0,
                color: faded(main, 0.5 * (1.0 - phase)),
            }),
        });
    }
}

fn prism(
    painter: &mut impl Painter,
    area: Area,
    corners: Corners,
    t: f32,
    colours: &[Color],
    fallback: Color,
) {
    let unit = painter.unit() as f32;
    let strength = envelope(t, 0.1, 0.28);
    let main = colour(colours, 0, fallback);
    let second = colour(colours, 1, main);
    let third = colour(colours, 2, second);
    let crest = colour(colours, 3, main);
    let head = area.x as f32 + area.width as f32 * ease_in_out(t);
    let pane_w = (area.width as f32 * 0.14).max(12.0 * unit);
    let jewels = [main, second, third];
    for (idx, jewel) in jewels.iter().copied().enumerate() {
        let right = head - pane_w * idx as f32;
        if let Some(band) = within(
            boxed(right - pane_w, area.y as f32, pane_w, area.height as f32),
            area,
        ) {
            let fade = 1.0 - 0.24 * idx as f32;
            painter.shaped(&Shaped {
                area: band,
                corners: Corners::SQUARE,
                fill: Fill::Linear {
                    from: [0.0, 0.5],
                    to: [1.0, 0.5],
                    colors: [
                        faded(jewel, 0.05 * strength * fade),
                        faded(jewel, 0.36 * strength * fade),
                    ],
                },
                edge: None,
                glow: None,
            });
        }
    }
    let gem_r = (area.height as f32 * 0.28).clamp(4.0 * unit, 11.0 * unit);
    let cy = area.y as f32 + area.height as f32 / 2.0;
    if let Some(gem_box) = within(
        boxed(head - gem_r, cy - gem_r, gem_r * 2.0, gem_r * 2.0),
        area,
    ) {
        let cut = Corner::Cut((gem_r / unit).max(1.0));
        painter.shaped(&Shaped {
            area: gem_box,
            corners: Corners::all(cut),
            fill: Fill::Solid(faded(crest, 0.92 * strength)),
            edge: None,
            glow: Some(Glow {
                offset: [0.0, 0.0],
                blur: 10.0,
                spread: 0.0,
                color: faded(crest, 0.72 * strength),
            }),
        });
    }
    let rim = (std::f32::consts::PI * t).sin().max(0.0);
    painter.shaped(&Shaped {
        area,
        corners,
        fill: Fill::Solid(Color::TRANSPARENT),
        edge: Some(Edge::new(1.5, faded(crest, 0.75 * rim))),
        glow: Some(Glow {
            offset: [0.0, 0.0],
            blur: 10.0,
            spread: 0.0,
            color: faded(main, 0.45 * rim),
        }),
    });
}

/// One line of words on a notification card: the box it is set in and how
/// wide its words actually are, both in the painter's units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub area: Area,
    pub width: i32,
}

/// The card a personality decorates: its box and corners, the colour its
/// ground is, its lines of words in reading order, and how long its
/// arrival transition takes.
#[derive(Clone, Debug, PartialEq)]
pub struct Card<'a> {
    pub area: Area,
    pub corners: Corners,
    pub ground: Color,
    pub lines: &'a [Line],
    pub arrival_micros: u64,
}

/// The colours a personality is drawn in when the theme names none: the
/// surface's accent and the ink its words are set in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inks {
    pub accent: Color,
    pub ink: Color,
}

impl Personality {
    /// Clockwise tilt in degrees for `seed` (`StickyNote` leans up to +-2.5 deg). Unused by
    /// surfaces yet because the broker cannot rotate presentations; future rotation support will
    /// read this directly.
    #[must_use]
    pub fn tilt_degrees(&self, seed: u64) -> f32 {
        match self.style {
            Style::StickyNote => (scatter(seed, 99) - 0.5) * 5.0,
            Style::Transmission | Style::Cushion | Style::StainedGlass | Style::Unknown => 0.0,
        }
    }
}

/// The share of its time after which a transmission has typed every word,
/// its cursor then resting after the last.
const TYPED_BY: f32 = 0.8;

/// Draws decorations baked into the card itself so they move with the broker's arrival transition
/// (e.g., `StickyNote` tape, and `Transmission` word-masking ground while `arriving` is true).
pub fn personality_inside(
    painter: &mut impl Painter,
    personality: &Personality,
    card: &Card<'_>,
    inks: Inks,
    arriving: bool,
) {
    match personality.style {
        Style::StickyNote => {
            let unit = painter.unit() as f32;
            let tape = colour(&personality.colours, 1, faded(inks.accent, 0.3));
            let width = (card.area.width as f32 * 0.3).min(96.0 * unit);
            let height = 18.0 * unit;
            painter.part(Part::State);
            painter.fill(
                boxed(
                    card.area.x as f32 + (card.area.width as f32 - width) / 2.0,
                    card.area.y as f32 - height * 0.45,
                    width,
                    height,
                ),
                tape,
            );
        }
        Style::Transmission if arriving => {
            painter.part(Part::Ground);
            for line in card.lines {
                painter.fill(line.area, card.ground);
            }
        }
        Style::StainedGlass => {
            // Miniature cathedral crown diamond crest inlaid along the card's
            // top rim so the card carries a jewel seal from its first frame.
            let unit = painter.unit() as f32;
            let primary = colour(&personality.colours, 0, inks.accent);
            let gold = colour(&personality.colours, 2, inks.ink);
            let cx = card.area.x as f32 + card.area.width as f32 / 2.0;
            let top = card.area.y as f32;
            let gem = 4.0 * unit;
            painter.part(Part::State);
            for (dx, col, r) in [
                (-16.0 * unit, primary, gem * 0.75),
                (0.0, gold, gem),
                (16.0 * unit, primary, gem * 0.75),
            ] {
                let cut = Corner::Cut((r / unit).max(1.0));
                painter.shaped(&Shaped {
                    area: boxed(cx + dx - r, top - r, r * 2.0, r * 2.0),
                    corners: Corners::all(cut),
                    fill: Fill::Solid(col),
                    edge: None,
                    glow: None,
                });
            }
        }
        Style::Transmission | Style::Cushion | Style::Unknown => {}
    }
}

/// Draws what plays under a card of `personality` once it has landed,
/// `elapsed_micros` after it began to arrive: a cushion's warm glow and the
/// dust it puffs up, the smudge of a sticky note's slap.
pub fn personality_under(
    painter: &mut impl Painter,
    personality: &Personality,
    card: &Card<'_>,
    inks: Inks,
    elapsed_micros: u64,
    seed: u64,
) {
    let Some(t) = landed(personality, card, elapsed_micros) else {
        return;
    };
    let unit = painter.unit() as f32;
    painter.part(Part::State);
    match personality.style {
        Style::Cushion => {
            let warm = colour(&personality.colours, 0, inks.accent);
            let swell = (std::f32::consts::PI * t).sin().max(0.0);
            painter.glow(
                card.area,
                card.corners,
                Glow {
                    offset: [0.0, 0.0],
                    blur: 26.0,
                    spread: 10.0 * swell,
                    color: faded(warm, 0.75 * swell),
                },
            );
            if t < 0.5 {
                let puff = t / 0.5;
                let dust = colour(&personality.colours, 1, faded(inks.ink, 0.5));
                for index in 0..6 {
                    let side = if index % 2 == 0 { -1.0 } else { 1.0 };
                    let reach = (14.0 + 26.0 * scatter(seed, index)) * unit * ease_out(puff);
                    let rise = (4.0 + 12.0 * scatter(seed, index + 8)) * unit * ease_out(puff);
                    let dot = (2.0 + 3.0 * scatter(seed, index + 16)) * unit * (1.0 - 0.5 * puff);
                    let x = if side < 0.0 {
                        card.area.x as f32 - reach
                    } else {
                        card.area.right() as f32 + reach
                    };
                    let y = card.area.bottom() as f32 - rise;
                    painter.shaped(&Shaped {
                        area: boxed(x - dot, y - dot, dot * 2.0, dot * 2.0),
                        corners: Corners::all(Corner::Round(dot / unit)),
                        fill: Fill::Solid(faded(dust, 1.0 - puff)),
                        edge: None,
                        glow: None,
                    });
                }
            }
        }
        Style::StickyNote => {
            let slap = (t / 0.45).clamp(0.0, 1.0);
            if slap < 1.0 {
                let smudge = colour(&personality.colours, 2, faded(inks.ink, 0.45));
                painter.glow(
                    card.area,
                    card.corners,
                    Glow {
                        offset: [0.0, 3.0],
                        blur: 18.0,
                        spread: 12.0 * ease_out(slap),
                        color: faded(smudge, 1.0 - slap),
                    },
                );
            }
        }
        Style::StainedGlass => {
            let primary = colour(&personality.colours, 0, inks.accent);
            let second = colour(&personality.colours, 1, primary);
            let gold = colour(&personality.colours, 2, inks.ink);
            let swell = (std::f32::consts::PI * t).sin().max(0.0);
            painter.glow(
                card.area,
                card.corners,
                Glow {
                    offset: [0.0, 0.0],
                    blur: 24.0,
                    spread: 8.0 * swell,
                    color: faded(primary, 0.72 * swell),
                },
            );
            if t < 0.75 {
                let lift = t / 0.75;
                let jewels = [primary, second, gold];
                for index in 0..8 {
                    let side = if index % 2 == 0 { -1.0 } else { 1.0 };
                    let reach = (10.0 + 28.0 * scatter(seed, index)) * unit * ease_out(lift);
                    let rise = (6.0 + 22.0 * scatter(seed, index + 12)) * unit * ease_out(lift);
                    let r = (2.5 + 3.0 * scatter(seed, index + 24)) * unit * (1.0 - 0.45 * lift);
                    let x = if side < 0.0 {
                        card.area.x as f32 - reach
                    } else {
                        card.area.right() as f32 + reach
                    };
                    let y = card.area.y as f32
                        + card.area.height as f32 * scatter(seed, index + 36)
                        - rise * 0.5;
                    let col = jewels[index as usize % jewels.len()];
                    painter.shaped(&Shaped {
                        area: boxed(x - r, y - r, r * 2.0, r * 2.0),
                        corners: Corners::all(Corner::Cut((r / unit).max(1.0))),
                        fill: Fill::Solid(faded(col, (1.0 - lift) * 0.92)),
                        edge: None,
                        glow: None,
                    });
                }
            }
        }
        Style::Transmission | Style::Unknown => {}
    }
}

/// Draws post-landing decorations over the card (`elapsed_micros` since arrival start):
/// `Transmission` sweep/typewriter reveal/cursor, `StickyNote` slap lines, or `StainedGlass`
/// rails/keystones.
pub fn personality_over(
    painter: &mut impl Painter,
    personality: &Personality,
    card: &Card<'_>,
    inks: Inks,
    elapsed_micros: u64,
) {
    let Some(t) = landed(personality, card, elapsed_micros) else {
        return;
    };
    let unit = painter.unit() as f32;
    let main = colour(&personality.colours, 0, inks.accent);
    match personality.style {
        Style::Transmission => {
            let strength = envelope(t, 0.0, 0.12);
            painter.part(Part::Ground);
            let shown = (t / TYPED_BY).clamp(0.0, 1.0);
            let total: i32 = card.lines.iter().map(|line| line.width.max(0)).sum();
            let mut left = shown * total as f32;
            let mut cursor = None;
            for line in card.lines {
                let width = line.width.max(0) as f32;
                let here = left.clamp(0.0, width);
                left -= width;
                if here < width && cursor.is_none() {
                    cursor = Some((line.area, here));
                }
                // Only the words still to come are hidden, not the room after
                // them.
                let from = line.area.x as f32 + here;
                if let Some(hidden) = within(
                    boxed(
                        from,
                        line.area.y as f32,
                        width - here,
                        line.area.height as f32,
                    ),
                    line.area,
                )
                .filter(|_| here < width)
                {
                    painter.fill(hidden, card.ground);
                }
            }
            painter.part(Part::State);
            // Once everything is typed the cursor rests after the last word,
            // blinking slowly: well under three times a second.
            let resting = cursor.is_none();
            let (line, here) = cursor.unwrap_or_else(|| {
                card.lines.last().map_or((card.area, 0.0), |line| {
                    (line.area, line.width.max(0) as f32)
                })
            });
            let after = (t - TYPED_BY).max(0.0) * personality.duration_micros() as f32;
            let lit = !resting || ((after / 400_000.0) as u32).is_multiple_of(2);
            if lit && !card.lines.is_empty() {
                let width = (line.height as f32 * 0.5).max(4.0 * unit);
                painter.shaped(&glowing(
                    boxed(
                        line.x as f32 + here,
                        line.y as f32,
                        width,
                        line.height as f32,
                    ),
                    faded(main, 0.9 * strength),
                    8.0,
                    faded(main, 0.7 * strength),
                ));
            }
            let sweep_in = ease_out(t / 0.3);
            let bar = 3.0 * unit;
            let inset = 6.0 * unit;
            painter.shaped(&glowing(
                boxed(
                    card.area.x as f32 + inset,
                    card.area.y as f32 + 2.0 * unit,
                    (card.area.width as f32 - 2.0 * inset) * sweep_in,
                    bar,
                ),
                faded(main, strength),
                10.0,
                faded(main, 0.7 * strength),
            ));
            if t < 0.4 {
                let down = card.area.y as f32 + card.area.height as f32 * (t / 0.4);
                if let Some(lit) = within(
                    boxed(card.area.x as f32, down, card.area.width as f32, unit),
                    card.area,
                ) {
                    painter.fill(lit, faded(main, 0.5 * (1.0 - t / 0.4)));
                }
            }
        }
        Style::StickyNote => {
            let burst = (t / 0.3).clamp(0.0, 1.0);
            if burst >= 1.0 {
                return;
            }
            let ink = colour(&personality.colours, 0, inks.ink);
            let strength = 1.0 - burst;
            let reach = 6.0 * unit + 14.0 * unit * ease_out(burst);
            let length = 10.0 * unit;
            let (left, top) = (card.area.x as f32, card.area.y as f32);
            let right = card.area.right() as f32;
            // Short lines flying off the two top corners, as a comic draws
            // a slap.
            for (x, side) in [(left, -1.0_f32), (right, 1.0)] {
                for (across, up) in [(1.0_f32, 0.35_f32), (0.75, 0.75), (0.35, 1.0)] {
                    let norm = (across * across + up * up).sqrt();
                    let (dx, dy) = (side * across / norm, -up / norm);
                    let from = Point::new(x + dx * reach, top + dy * reach);
                    let to = Point::new(x + dx * (reach + length), top + dy * (reach + length));
                    painter.stroke(from, to, 2.0 * unit, faded(ink, 0.8 * strength));
                }
            }
        }
        Style::StainedGlass => {
            painter.part(Part::State);
            let gold = colour(&personality.colours, 2, inks.ink);
            let second = colour(&personality.colours, 1, main);
            let beam_t = (t / 0.72).clamp(0.0, 1.0);
            let strength =
                envelope(beam_t, 0.12, 0.35) * (1.0 - ((t - 0.72) / 0.28).clamp(0.0, 1.0));
            if strength > 0.0 {
                let sweep_x = card.area.x as f32 + card.area.width as f32 * ease_in_out(beam_t);
                let tail = (card.area.width as f32 * 0.28).max(18.0 * unit);
                let rail_h = 2.0 * unit;
                for y in [card.area.y as f32, card.area.bottom() as f32 - rail_h] {
                    if let Some(lit) = within(boxed(sweep_x - tail, y, tail, rail_h), card.area) {
                        painter.shaped(&glowing(
                            lit,
                            faded(gold, 0.88 * strength),
                            8.0,
                            faded(main, 0.65 * strength),
                        ));
                    }
                }
                let gem = 3.5 * unit * (0.65 + 0.35 * strength);
                let cut = Corner::Cut((gem / unit).max(1.0));
                for (index, (cx, cy)) in [
                    (card.area.x as f32, card.area.y as f32),
                    (card.area.right() as f32, card.area.y as f32),
                    (card.area.right() as f32, card.area.bottom() as f32),
                    (card.area.x as f32, card.area.bottom() as f32),
                ]
                .into_iter()
                .enumerate()
                {
                    let col = if index % 2 == 0 { gold } else { second };
                    painter.shaped(&Shaped {
                        area: boxed(cx - gem, cy - gem, gem * 2.0, gem * 2.0),
                        corners: Corners::all(cut),
                        fill: Fill::Solid(faded(col, 0.9 * strength)),
                        edge: None,
                        glow: Some(Glow {
                            offset: [0.0, 0.0],
                            blur: 8.0,
                            spread: 0.0,
                            color: faded(col, 0.6 * strength),
                        }),
                    });
                }
            }
        }
        Style::Cushion | Style::Unknown => {}
    }
}

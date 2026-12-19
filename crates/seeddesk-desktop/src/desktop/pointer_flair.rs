//! On-screen-only pointer flair (excluded from capture, lock/credential screens, high contrast, and
//! Screen effects off; Reduce motion freezes reticle and drops bursts/trails). Not placed on broker
//! tracks (display-sized textures would crowd out menus) and kept out of `DesktopState` because
//! motion-clock readings cannot cross reloads.

use super::*;
use seeddesk_ui::appearance::motion::frame_micros;
use seeddesk_ui::appearance::skin::{
    Area, Corner, Corners, Edge, Fill, Painter, Point as SkinPoint, Shaped,
};
use seeddesk_ui::appearance::theme::pointer_flair::{
    click_styles, draws, reticle_styles, trail_styles, Click, Reticle, Trail,
};
use seeddesk_ui::appearance::theme::Color as ThemeColor;
use std::collections::VecDeque;

/// The most bursts spreading at once, so that a flurry of presses replaces
/// its oldest rather than piling up.
pub(super) const MAX_BURSTS: usize = 3;
/// The most points a trail is drawn through. A trail keeps the pointer's
/// positions only while they fade, so this bounds a fast flick of a
/// high-rate mouse rather than an ordinary one.
pub(super) const MAX_TRAIL_POINTS: usize = 48;
/// How far apart, in logical pixels, two positions must be for the trail to
/// keep both; a hand resting on the mouse leaves no ink.
const TRAIL_STEP: f64 = 1.5;
/// How far the pointer may jump between two positions and still be drawn as
/// one stroke. A jump farther than this — the pointer warped, or crossed to
/// a display far away — starts the trail afresh.
const TRAIL_JUMP: f64 = 400.0;

#[derive(Clone, Copy, Debug)]
struct Burst {
    at: Point,
    /// When it landed, on the motion clock.
    since: u64,
}

#[derive(Clone, Copy, Debug)]
struct TrailPoint {
    at: Point,
    since: u64,
    /// Whether the pointer jumped here rather than moving, so nothing joins
    /// this point to the one before it.
    jumped: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct ReticleWay {
    /// The control it is closing on, in logical pixels.
    target: Option<[f32; 4]>,
    from: Option<[f32; 4]>,
    since: u64,
}

#[derive(Default)]
struct Flair {
    bursts: Vec<Burst>,
    trail: VecDeque<TrailPoint>,
    reticle: ReticleWay,
    /// Where the trail last took the pointer's position, kept after that
    /// point has faded: a hand that rests on the mouse and twitches leaves
    /// nothing however long it rested.
    laid: Option<Point>,
    /// How soon the last composition asked to be drawn again for the
    /// decoration's own sake, if it asked at all.
    asked: Option<u64>,
}

thread_local! {
    static FLAIR: RefCell<Flair> = RefCell::new(Flair::default());
}

pub(super) fn forget_pointer_flair() {
    FLAIR.with(|flair| *flair.borrow_mut() = Flair::default());
}

#[cfg(test)]
pub(super) fn pointer_flair_counts() -> (usize, usize) {
    FLAIR.with(|flair| {
        let flair = flair.borrow();
        (flair.bursts.len(), flair.trail.len())
    })
}

#[cfg(test)]
pub(super) fn pointer_flair_asks() -> Option<u64> {
    FLAIR.with(|flair| flair.borrow().asked)
}

fn ask_again(micros: u64) {
    FLAIR.with(|flair| {
        let asked = &mut flair.borrow_mut().asked;
        *asked = Some(asked.map_or(micros, |asked| asked.min(micros)));
    });
    redraw_motion_in(micros);
}

pub(super) fn pointer_flair_active() -> bool {
    let active = FLAIR.with(|flair| {
        let flair = flair.borrow();
        !flair.bursts.is_empty() || !flair.trail.is_empty() || flair.asked.is_some()
    });
    if active {
        return true;
    }
    let (click, trail, reticle) = theme_flair();
    click.is_some() || trail.is_some() || reticle.is_some()
}

fn theme_flair() -> (Option<Click>, Option<Trail>, Option<Reticle>) {
    seeddesk_ui::appearance::theme::with(|theme| {
        let pointer = &theme.icons.pointer;
        (
            pointer.click.clone(),
            pointer.trail.clone(),
            pointer.reticle.clone(),
        )
    })
}

/// Whether anything may be drawn around the pointer at all: never under
/// high contrast, with Screen effects off, or over an exclusive plane or
/// credential prompt.
fn decorated(state: &DesktopState) -> bool {
    seeddesk_ui::appearance::screen_effects()
        && !seeddesk_ui::appearance::high_contrast()
        && !super::exclusive_or_auth(state)
}

fn moving(state: &DesktopState) -> bool {
    decorated(state) && !seeddesk_ui::appearance::reduced_motion()
}

/// Whether anything moving may be drawn around the pointer now, for the
/// pointer's other decorations: its companion is kept away exactly as a
/// trail is.
pub(super) fn pointer_decoration_moves(state: &DesktopState) -> bool {
    moving(state)
}

/// Single entry point for pointer-press decorations (bursts and theme click particles), gated on
/// `private_input_shown_at`.
pub(super) fn note_press(state: &DesktopState, at: Point) {
    if shown_text::theme_effects_paused_at(state, at) {
        return;
    }
    super::particles::pointer_pressed(at);
    let (click, _, _) = theme_flair();
    if !click.is_some_and(|click| draws(&click.style, &click_styles::ALL)) || !moving(state) {
        return;
    }
    let since = motion_now();
    FLAIR.with(|flair| {
        let bursts = &mut flair.borrow_mut().bursts;
        if bursts.len() >= MAX_BURSTS {
            bursts.remove(0);
        }
        bursts.push(Burst { at, since });
    });
}

pub(super) fn note_motion(state: &DesktopState, at: Point) {
    if shown_text::theme_effects_paused_at(state, at) {
        return;
    }
    let (_, trail, _) = theme_flair();
    if !trail.is_some_and(|trail| draws(&trail.style, &trail_styles::ALL)) || !moving(state) {
        return;
    }
    let since = motion_now();
    FLAIR.with(|flair| {
        let flair = &mut *flair.borrow_mut();
        let distance = flair.laid.map(|laid| (at.x - laid.x).hypot(at.y - laid.y));
        if distance.is_some_and(|distance| distance < TRAIL_STEP) {
            return;
        }
        flair.laid = Some(at);
        let trail = &mut flair.trail;
        if trail.len() >= MAX_TRAIL_POINTS {
            trail.pop_front();
        }
        // Nothing joins a point to one that has already faded.
        let jumped = trail.is_empty() || distance.is_none_or(|distance| distance > TRAIL_JUMP);
        trail.push_back(TrailPoint { at, since, jumped });
    });
}

/// Draws the pointer's decoration over the on-screen scene: the reticle
/// under the trail, and the bursts over both.
pub(super) fn push_pointer_flair(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let (click, trail, reticle) = theme_flair();
    let now = motion_now();
    if !decorated(state) {
        forget_pointer_flair();
        return;
    }
    FLAIR.with(|flair| flair.borrow_mut().asked = None);
    let still = !moving(state);
    match reticle.filter(|reticle| draws(&reticle.style, &reticle_styles::ALL)) {
        Some(reticle) => push_reticle(elements, state, &reticle, now, still),
        None => FLAIR.with(|flair| flair.borrow_mut().reticle = ReticleWay::default()),
    }
    match trail.filter(|trail| draws(&trail.style, &trail_styles::ALL) && !still) {
        Some(trail) => push_trail(elements, state, &trail, now),
        None => FLAIR.with(|flair| flair.borrow_mut().trail.clear()),
    }
    match click.filter(|click| draws(&click.style, &click_styles::ALL) && !still) {
        Some(click) => push_bursts(elements, state, &click, now),
        None => FLAIR.with(|flair| flair.borrow_mut().bursts.clear()),
    }
}

/// A painter over `elements` on the display `at` stands on, cut to the
/// displays so that nothing reaches past an edge.
fn painter_at<'a>(
    elements: &'a mut Vec<SolidSceneElement>,
    state: &'a DesktopState,
    at: Point,
) -> ScenePainter<'a> {
    ScenePainter::solids(elements, OutputGrid::under(state, at)).clipped_to(&state.outputs)
}

fn faded(colour: ThemeColor, share: f32) -> ThemeColor {
    let alpha = (f32::from(colour.alpha()) * share.clamp(0.0, 1.0)).round() as u8;
    colour.with_alpha(alpha)
}

fn lit(colour: ThemeColor, share: f32) -> ThemeColor {
    let [red, green, blue] = colour.rgb_channels();
    let toward = |channel: u8| {
        (f32::from(channel) + (255.0 - f32::from(channel)) * share.clamp(0.0, 1.0)).round() as u8
    };
    ThemeColor::rgba(toward(red), toward(green), toward(blue), colour.alpha())
}

/// A hash of `seed` spread over 0..1, the same every time it is asked, so a
/// sparkle twinkles the same in every composition and every test.
fn scatter(seed: u64) -> f32 {
    let mut value = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    value ^= value >> 31;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 29;
    (value >> 40) as f32 / (1u64 << 24) as f32
}

/// Where a burst stands `elapsed` into its way: how large, as a share of the
/// radius it is drawn at, and how opaque.
fn burst_pose(click: &Click, elapsed: u64) -> (f32, f32) {
    let fraction = click.spread.fraction(elapsed);
    (click.share_at(fraction), (1.0 - fraction).powf(1.4))
}

fn push_bursts(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    click: &Click,
    now: u64,
) {
    let duration = click.spread.duration_micros();
    let bursts = FLAIR.with(|flair| {
        let bursts = &mut flair.borrow_mut().bursts;
        bursts.retain(|burst| now.saturating_sub(burst.since) < duration);
        bursts.clone()
    });
    for burst in &bursts {
        let elapsed = now.saturating_sub(burst.since);
        let (scale, opacity) = burst_pose(click, elapsed);
        draw_burst(
            &mut painter_at(elements, state, burst.at),
            click,
            burst,
            scale,
            opacity,
        );
        // Drawn again a frame later, and woken once more when it has run,
        // which takes it away.
        ask_again(frame_micros().min(click.spread.remaining_micros(elapsed)));
    }
}

fn disc(centre: SkinPoint, radius: f32) -> (Area, Corners) {
    let radius = radius.max(1.0);
    let side = (radius * 2.0).round() as i32;
    let area = Area::new(
        (centre.x - radius).round() as i32,
        (centre.y - radius).round() as i32,
        side,
        side,
    );
    (area, Corners::all(Corner::Round(side as f32 / 2.0)))
}

fn draw_burst(painter: &mut impl Painter, click: &Click, burst: &Burst, scale: f32, opacity: f32) {
    let centre = SkinPoint::new(burst.at.x as f32, burst.at.y as f32);
    let radius = click.radius * scale;
    let width = click.width * scale.max(0.25);
    let colour = faded(click.colour, opacity);
    let ring = |painter: &mut dyn Painter, radius: f32, width: f32, colour: ThemeColor| {
        let (area, corners) = disc(centre, radius);
        painter.shaped(&Shaped {
            area,
            corners,
            fill: Fill::Solid(ThemeColor::TRANSPARENT),
            edge: Some(Edge::new(width.min(radius), colour)),
            glow: None,
        });
    };
    match click.style.as_ref() {
        click_styles::RING => ring(painter, radius, width, colour),
        click_styles::DROP => {
            // Ink landing on paper: a wet pool under a darker rim, and the
            // drops it splashed out around it.
            let (area, corners) = disc(centre, radius);
            painter.shaped(&Shaped {
                area,
                corners,
                fill: Fill::Solid(faded(colour, 0.35)),
                edge: Some(Edge::new(width.min(radius), colour)),
                glow: None,
            });
            let seed = burst.since ^ (burst.at.x.to_bits() >> 7) ^ burst.at.y.to_bits();
            for drop in 0..4_u64 {
                let turn = (drop as f32 + scatter(seed + drop) * 0.7) * std::f32::consts::FRAC_PI_2;
                let reach = radius * (1.15 + 0.35 * scatter(seed + 10 + drop));
                let (area, corners) = disc(
                    SkinPoint::new(centre.x + reach * turn.cos(), centre.y + reach * turn.sin()),
                    (width * (0.6 + scatter(seed + 20 + drop))).max(1.0),
                );
                painter.shaped(&Shaped {
                    area,
                    corners,
                    fill: Fill::Solid(colour),
                    edge: None,
                    glow: None,
                });
            }
        }
        click_styles::BLOOM => {
            // A soft glow, brightest at the press and gone at its rim, with
            // a warm halo just inside the rim.
            let (area, corners) = disc(centre, radius);
            painter.shaped(&Shaped {
                area,
                corners,
                fill: Fill::Radial {
                    center: [0.5, 0.5],
                    radius: 0.5, // theme-ratchet: content; the glow's reach across its own disc, not a corner.
                    colors: [colour, faded(colour, 0.0)],
                },
                edge: None,
                glow: None,
            });
            ring(painter, radius * 0.7, width, faded(lit(colour, 0.35), 0.45));
        }
        click_styles::TARGET => {
            // A targeting ring: an outer ring, a fine inner one, and four
            // ticks aimed at the press.
            ring(painter, radius, width, colour);
            ring(
                painter,
                radius * 0.45,
                (width * 0.5).max(0.5),
                faded(colour, 0.8),
            );
            let (outer, inner) = (radius + width * 2.5, radius * 0.62);
            for (x, y) in [(0.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)] {
                painter.stroke(
                    SkinPoint::new(centre.x + x * outer, centre.y + y * outer),
                    SkinPoint::new(centre.x + x * inner, centre.y + y * inner),
                    width,
                    colour,
                );
            }
        }
        click_styles::PRISM => {
            // Faceted stained-glass diamond starburst: concentric leaded
            // crystal lozenges, eight refraction rays, and four diamond shards.
            let diamond_ring = |painter: &mut dyn Painter, r: f32, line: f32, col: ThemeColor| {
                let pts = [
                    SkinPoint::new(centre.x, centre.y - r),
                    SkinPoint::new(centre.x + r, centre.y),
                    SkinPoint::new(centre.x, centre.y + r),
                    SkinPoint::new(centre.x - r, centre.y),
                ];
                for i in 0..4 {
                    painter.stroke(pts[i], pts[(i + 1) % 4], line, col);
                }
            };
            diamond_ring(painter, radius, width, colour);
            diamond_ring(
                painter,
                radius * 0.56,
                (width * 0.65).max(0.75),
                faded(lit(colour, 0.48), 0.85),
            );
            let glint = lit(colour, 0.68);
            let inner = radius * 0.28;
            let outer = radius * 1.18;
            for (x, y) in [(0.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)] {
                painter.stroke(
                    SkinPoint::new(centre.x + x * inner, centre.y + y * inner),
                    SkinPoint::new(centre.x + x * outer, centre.y + y * outer),
                    (width * 0.85).max(0.75),
                    glint,
                );
            }
            let diag_inner = radius * 0.42;
            let diag_outer = radius * 0.88;
            let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
            for (sx, sy) in [(1.0, -1.0), (1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0)] {
                let (dx, dy) = (sx * inv_sqrt2, sy * inv_sqrt2);
                painter.stroke(
                    SkinPoint::new(centre.x + dx * diag_inner, centre.y + dy * diag_inner),
                    SkinPoint::new(centre.x + dx * diag_outer, centre.y + dy * diag_outer),
                    (width * 0.6).max(0.6),
                    faded(colour, 0.8),
                );
            }
            let shard_reach = radius * 1.04;
            let shard_side = (width * 2.4).max(4.0).round() as i32;
            let half = shard_side / 2;
            for (i, (sx, sy)) in [(1.0, -1.0), (1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0)]
                .into_iter()
                .enumerate()
            {
                let (dx, dy) = (sx * inv_sqrt2 * shard_reach, sy * inv_sqrt2 * shard_reach);
                let area = Area::new(
                    (centre.x + dx).round() as i32 - half,
                    (centre.y + dy).round() as i32 - half,
                    shard_side,
                    shard_side,
                );
                let fill = if i % 2 == 0 { glint } else { colour };
                painter.shaped(&Shaped {
                    area,
                    corners: Corners::all(Corner::Cut(half.max(1) as f32)),
                    fill: Fill::Solid(fill),
                    edge: None,
                    glow: None,
                });
            }
        }
        _ => {}
    }
}

fn push_trail(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    trail: &Trail,
    now: u64,
) {
    let fade = trail.fade_micros();
    let points = FLAIR.with(|flair| {
        let points = &mut flair.borrow_mut().trail;
        while points
            .front()
            .is_some_and(|point| now.saturating_sub(point.since) >= fade)
        {
            points.pop_front();
        }
        points.iter().copied().collect::<Vec<_>>()
    });
    let Some(newest) = points.last() else {
        return;
    };
    ask_again(frame_micros().min(fade.saturating_sub(now.saturating_sub(newest.since))));
    let life = |point: &TrailPoint| 1.0 - now.saturating_sub(point.since) as f32 / fade as f32;
    let at = |point: &TrailPoint| SkinPoint::new(point.at.x as f32, point.at.y as f32);
    match trail.style.as_ref() {
        trail_styles::INK | trail_styles::STREAK => {
            let streak = trail.style == trail_styles::STREAK;
            for pair in points.windows(2) {
                let (older, newer) = (&pair[0], &pair[1]);
                if newer.jumped {
                    continue;
                }
                let left = life(older).max(0.0);
                // Ink thins as it dries; light thins faster and stays bright
                // along its core.
                let width = trail.width * if streak { left * left } else { left.sqrt() };
                if width < 0.25 {
                    continue;
                }
                let mut painter = painter_at(elements, state, older.at);
                painter.stroke(at(older), at(newer), width, faded(trail.colour, left));
                if streak {
                    painter.stroke(
                        at(older),
                        at(newer),
                        (width * 0.4).max(0.5),
                        faded(lit(trail.colour, 0.7), left),
                    );
                }
            }
        }
        trail_styles::SPARKLES => {
            for point in &points {
                let left = life(point).max(0.0);
                let seed = point.since ^ point.at.x.to_bits() ^ (point.at.y.to_bits() << 1);
                // Not every position sparkles, and each sparkle stands a
                // little off the pointer's way and twinkles as it fades.
                if scatter(seed) < 0.45 {
                    continue;
                }
                let spread = trail.width * 1.5;
                let centre = SkinPoint::new(
                    point.at.x as f32 + (scatter(seed + 1) - 0.5) * spread * 2.0,
                    point.at.y as f32 + (scatter(seed + 2) - 0.5) * spread * 2.0,
                );
                let twinkle = 0.6 + 0.4 * (left * 9.0 + scatter(seed + 3) * 6.0).sin().abs();
                let arm = trail.width * (0.6 + scatter(seed + 4)) * left * twinkle;
                if arm < 0.5 {
                    continue;
                }
                let colour = faded(trail.colour, left);
                let line = (trail.width * 0.25).max(0.75);
                let mut painter = painter_at(elements, state, point.at);
                painter.stroke(
                    SkinPoint::new(centre.x - arm, centre.y),
                    SkinPoint::new(centre.x + arm, centre.y),
                    line,
                    colour,
                );
                painter.stroke(
                    SkinPoint::new(centre.x, centre.y - arm),
                    SkinPoint::new(centre.x, centre.y + arm),
                    line,
                    colour,
                );
                let (area, corners) = disc(centre, (line * 1.2).max(1.0));
                painter.shaped(&Shaped {
                    area,
                    corners,
                    fill: Fill::Solid(lit(colour, 0.6)),
                    edge: None,
                    glow: None,
                });
            }
        }
        trail_styles::PRISM => {
            for point in &points {
                let left = life(point).max(0.0);
                let seed = point.since ^ point.at.x.to_bits() ^ (point.at.y.to_bits() << 1);
                if scatter(seed) < 0.42 {
                    continue;
                }
                let spread = trail.width * 1.45;
                let centre = SkinPoint::new(
                    point.at.x as f32 + (scatter(seed + 1) - 0.5) * spread * 2.0,
                    point.at.y as f32 + (scatter(seed + 2) - 0.5) * spread * 2.0,
                );
                let twinkle = 0.65 + 0.35 * (left * 10.0 + scatter(seed + 3) * 6.0).sin().abs();
                let size = trail.width * (0.95 + 0.85 * scatter(seed + 4)) * left * twinkle;
                if size < 1.5 {
                    continue;
                }
                let colour = faded(trail.colour, left);
                let side = (size * 2.0).round().max(3.0) as i32;
                let half = side / 2;
                let mut painter = painter_at(elements, state, point.at);
                painter.shaped(&Shaped {
                    area: Area::new(
                        centre.x.round() as i32 - half,
                        centre.y.round() as i32 - half,
                        side,
                        side,
                    ),
                    corners: Corners::all(Corner::Cut(half.max(1) as f32)),
                    fill: Fill::Solid(faded(colour, 0.72)),
                    edge: Some(Edge::new(1.0, lit(colour, 0.65))),
                    glow: None,
                });
                let ray = size * 1.35;
                let line = (trail.width * 0.22).max(0.65);
                painter.stroke(
                    SkinPoint::new(centre.x - ray, centre.y),
                    SkinPoint::new(centre.x + ray, centre.y),
                    line,
                    colour,
                );
                painter.stroke(
                    SkinPoint::new(centre.x, centre.y - ray),
                    SkinPoint::new(centre.x, centre.y + ray),
                    line,
                    colour,
                );
            }
        }
        _ => {}
    }
}

/// The shell control under the pointer that a press would land on, in
/// logical pixels: the innermost pressable node of the very hierarchy the
/// shell hit-tests presses against.
fn control_under_pointer(state: &DesktopState) -> Option<[f32; 4]> {
    let inspection = shell_widget_inspection(state)?;
    let node = inspection.nodes.last().filter(|node| node.interactive)?;
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    node.region
        .spans
        .iter()
        .filter(|span| span.coverage > 0)
        .map(|span| {
            let r = span.rectangle;
            [
                r.x as f32 / unit,
                r.y as f32 / unit,
                (r.x + r.width) as f32 / unit,
                (r.y + r.height) as f32 / unit,
            ]
        })
        .reduce(|one, other| {
            [
                one[0].min(other[0]),
                one[1].min(other[1]),
                one[2].max(other[2]),
                one[3].max(other[3]),
            ]
        })
        .filter(|[left, top, right, bottom]| right > left && bottom > top)
}

fn push_reticle(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    reticle: &Reticle,
    now: u64,
    still: bool,
) {
    let target = control_under_pointer(state);
    let way = FLAIR.with(|flair| {
        let way = &mut flair.borrow_mut().reticle;
        if way.target != target {
            // Set off from wherever it stands now: a reticle still on its way
            // turns toward the new control from the middle of its travel.
            let standing = standing_reticle(way, reticle, now, still).map(|(edges, _)| edges);
            *way = ReticleWay {
                target,
                from: standing,
                since: now,
            };
        }
        *way
    });
    let Some((edges, closing)) = standing_reticle(&way, reticle, now, still) else {
        return;
    };
    if closing < 1.0 {
        ask_again(frame_micros());
    }
    let gap = reticle.gap + (1.0 - closing) * reticle.arm;
    let [mut left, mut top, mut right, mut bottom] = [
        edges[0] - gap,
        edges[1] - gap,
        edges[2] + gap,
        edges[3] + gap,
    ];
    // A control against a display's edge — every button on the bar — keeps
    // its brackets on the display, standing just inside the edge rather
    // than cut off past it.
    let middle = Point {
        x: f64::from((edges[0] + edges[2]) / 2.0),
        y: f64::from((edges[1] + edges[3]) / 2.0),
    };
    if let Some(output) = state.outputs.iter().find(|output| output.contains(middle)) {
        let inset = reticle.width;
        left = left.max(output.x as f32 + inset);
        top = top.max(output.y as f32 + inset);
        right = right.min(output.right() as f32 - inset);
        bottom = bottom.min(output.bottom() as f32 - inset);
    }
    if right <= left || bottom <= top {
        return;
    }
    let arm = reticle
        .arm
        .min((right - left) / 2.0)
        .min((bottom - top) / 2.0)
        .max(1.0);
    let colour = faded(reticle.colour, 0.35 + 0.65 * closing);
    let centre = Point {
        x: f64::from((left + right) / 2.0),
        y: f64::from((top + bottom) / 2.0),
    };
    let mut painter = painter_at(elements, state, centre);
    let width = reticle.width;
    match reticle.style.as_ref() {
        reticle_styles::PRISM => {
            // Bevelled Gothic diagonal corner clasps with diamond jewel pips.
            let bevel = (arm * 0.72).max(2.0);
            let gem = (width * 2.6).max(4.0).round() as i32;
            let half = gem / 2;
            let glint = lit(colour, 0.58);
            for (x, y, across, down) in [
                (left, top, 1.0, 1.0),
                (right, top, -1.0, 1.0),
                (right, bottom, -1.0, -1.0),
                (left, bottom, 1.0, -1.0),
            ] {
                let p_h = SkinPoint::new(x + across * bevel, y);
                let p_v = SkinPoint::new(x, y + down * bevel);
                painter.stroke(p_h, p_v, width, colour);
                painter.stroke(
                    p_h,
                    SkinPoint::new(x + across * arm, y),
                    (width * 0.85).max(0.75),
                    colour,
                );
                painter.stroke(
                    p_v,
                    SkinPoint::new(x, y + down * arm),
                    (width * 0.85).max(0.75),
                    colour,
                );
                let gem_x = (x + across * bevel * 0.35).round() as i32 - half;
                let gem_y = (y + down * bevel * 0.35).round() as i32 - half;
                painter.shaped(&Shaped {
                    area: Area::new(gem_x, gem_y, gem, gem),
                    corners: Corners::all(Corner::Cut(half.max(1) as f32)),
                    fill: Fill::Solid(glint),
                    edge: None,
                    glow: None,
                });
            }
        }
        _ => {
            for (x, y, across, down) in [
                (left, top, 1.0, 1.0),
                (right, top, -1.0, 1.0),
                (right, bottom, -1.0, -1.0),
                (left, bottom, 1.0, -1.0),
            ] {
                let corner = SkinPoint::new(x, y);
                painter.stroke(corner, SkinPoint::new(x + across * arm, y), width, colour);
                painter.stroke(corner, SkinPoint::new(x, y + down * arm), width, colour);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RetainedReticleSnapshot {
    pub(super) target: [f32; 4],
    pub(super) from: Option<[f32; 4]>,
    pub(super) since_micros: u64,
    pub(super) duration_micros: u64,
    pub(super) arm: f32,
    pub(super) gap: f32,
    pub(super) width: f32,
    pub(super) colour: [u8; 4],
    pub(super) moving: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RetainedBurstSnapshot {
    pub(super) at: [f32; 2],
    pub(super) since_micros: u64,
    pub(super) duration_micros: u64,
    pub(super) extent: f32,
    pub(super) width: f32,
    pub(super) colour: [u8; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct RetainedPointerFlairSnapshot {
    pub(super) now_micros: u64,
    pub(super) reduced_motion: bool,
    pub(super) reticle: Option<RetainedReticleSnapshot>,
    pub(super) trail_enabled: bool,
    pub(super) trail_colour: [u8; 4],
    pub(super) trail_width: f32,
    pub(super) active_trail_points: usize,
    pub(super) bursts: Vec<RetainedBurstSnapshot>,
}

pub(super) fn retained_flair_snapshot(
    state: &DesktopState,
) -> Option<RetainedPointerFlairSnapshot> {
    if !decorated(state) {
        return None;
    }
    let (click, trail, reticle) = theme_flair();
    let still = !moving(state);
    let now_micros = motion_now();
    let reticle_cfg = reticle.filter(|r| draws(&r.style, &reticle_styles::ALL));
    let trail_cfg = trail.filter(|t| draws(&t.style, &trail_styles::ALL) && !still);
    let click_cfg = click.filter(|c| draws(&c.style, &click_styles::ALL) && !still);
    if reticle_cfg.is_none() && trail_cfg.is_none() && click_cfg.is_none() {
        return None;
    }
    FLAIR.with(|flair| {
        let flair = flair.borrow();
        let reticle_snap = reticle_cfg.and_then(|cfg| {
            let target = flair.reticle.target?;
            let duration_micros = cfg
                .snap
                .filter(|_| !still)
                .map_or(0, |snap| snap.duration_micros());
            let moving = !still
                && duration_micros > 0
                && now_micros.saturating_sub(flair.reticle.since) < duration_micros;
            Some(RetainedReticleSnapshot {
                target,
                from: if still { None } else { flair.reticle.from },
                since_micros: flair.reticle.since,
                duration_micros,
                arm: cfg.arm,
                gap: cfg.gap,
                width: cfg.width,
                colour: cfg.colour.to_rgba(),
                moving,
            })
        });
        let (trail_enabled, trail_colour, trail_width, active_trail_points) = match trail_cfg {
            Some(cfg) => {
                let fade = cfg.fade_micros();
                let active = flair
                    .trail
                    .iter()
                    .filter(|point| now_micros.saturating_sub(point.since) < fade)
                    .count();
                (true, cfg.colour.to_rgba(), cfg.width, active)
            }
            None => (false, ThemeColor::TRANSPARENT.to_rgba(), 0.0, 0),
        };
        let bursts = match click_cfg {
            Some(cfg) => {
                let duration_micros = cfg.spread.duration_micros();
                flair
                    .bursts
                    .iter()
                    .filter(|burst| now_micros.saturating_sub(burst.since) < duration_micros)
                    .map(|burst| RetainedBurstSnapshot {
                        at: [burst.at.x as f32, burst.at.y as f32],
                        since_micros: burst.since,
                        duration_micros,
                        extent: cfg.radius,
                        width: cfg.width,
                        colour: cfg.colour.to_rgba(),
                    })
                    .collect()
            }
            None => Vec::new(),
        };
        if reticle_snap.is_none() && !trail_enabled && bursts.is_empty() {
            return None;
        }
        Some(RetainedPointerFlairSnapshot {
            now_micros,
            reduced_motion: still,
            reticle: reticle_snap,
            trail_enabled,
            trail_colour,
            trail_width,
            active_trail_points,
            bursts,
        })
    })
}

/// Where the reticle stands at `now` — the edges it frames — and how far it
/// has closed on them, from 0 setting off to 1 closed; nothing once no
/// control is under the pointer.
fn standing_reticle(
    way: &ReticleWay,
    reticle: &Reticle,
    now: u64,
    still: bool,
) -> Option<([f32; 4], f32)> {
    let target = way.target?;
    let Some(snap) = reticle.snap.filter(|_| !still) else {
        return Some((target, 1.0));
    };
    let elapsed = now.saturating_sub(way.since);
    let eased = snap.eased(elapsed);
    let closing = snap.fraction(elapsed);
    let edges = match way.from {
        Some(from) => std::array::from_fn(|side| from[side] + (target[side] - from[side]) * eased),
        None => target,
    };
    Some((
        edges,
        if snap.done(elapsed) {
            1.0
        } else {
            closing.min(eased.max(0.0))
        },
    ))
}

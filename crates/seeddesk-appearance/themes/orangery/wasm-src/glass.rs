//! The house: daylight through a glazed vault, the shrubs behind its panes,
//! the shade the windows cast, and the tiled floor.

use crate::easel::{
    Easel, Ink, Path, BARK, CAMBIUM, DESIGN, FRUIT, GLASS, IVORY, LEAF, LIME, SUN, WHITE,
};
use crate::model::Sky;
use seeddesk_theme_kit::math::{clamp, floor, sin, sin_cos};

const FLOOR: f32 = 628.0;
/// The rail the panes stand on, and the posts, from the middle.
const RAIL: f32 = 563.0;
const POST: f32 = 467.0;
const MIDDLE: f32 = DESIGN[0] * 0.5;

/// The upright bars: how far apart, and where the first one stands.
const PANE: f32 = 140.0;
const FIRST: f32 = -55.0;
/// The ribs of the vault: how far apart, and how much one falls from the
/// middle of the drawing to its side. Past the sides they run level.
const RIB: f32 = 120.0;
const FALL: f32 = 240.0;
/// Where the great arch stands.
const CREST: f32 = 60.0;
/// The most ribs above the arch, on a very tall display.
const RIBS_ABOVE: i32 = 16;

const BANDS: usize = 28;
/// The most shades told apart.
const SHADES: usize = 12;

const DARK: Ink = BARK.with(LEAF, 164);
const TEAL: Ink = GLASS.with(LEAF, 90);

/// How far below its crest a rib lies at `x`.
fn fall(x: f32) -> f32 {
    let aside = (x - MIDDLE) / MIDDLE;
    FALL * aside * aside
}

/// Adds the part of a rib between two places, exactly.
fn rib(easel: &Easel, path: &mut Path, crest: f32, [from, to]: [f32; 2]) {
    let slope = (from - MIDDLE) * 2.0 * FALL / (MIDDLE * MIDDLE);
    let (start, end) = (crest + fall(from), crest + fall(to));
    let half = (to - from) * 0.5;
    path.move_to(easel.at([from, start])).quad_to(
        easel.at([from + half, start + slope * half]),
        easel.at([to, end]),
    );
}

fn wash(easel: &Easel) {
    let [left, top, right, bottom] = easel.edges;
    let high = bottom - top;
    let end = FLOOR.min(bottom);
    let step = (end - top) / BANDS as f32;
    for band in 0..BANDS {
        let from = top + step * band as f32;
        let y = from + step * 0.5;
        let down = (y - top) / high;
        let aside = (down - 0.46) * (down - 0.46) * 2.0;
        let ink = GLASS
            .mix(IVORY, 0.13 + 0.58 * down)
            .mix(SUN, 0.49 - 0.45 * aside)
            .mix(GLASS, (y - 385.0) / 410.0)
            .mix(LEAF, (y - 510.0) / 320.0)
            .mix(SUN, 0.72 - 0.36 * down);
        easel.block([left, from, right, from + step], ink, 1.0);
    }
}

/// Every upright bar's place, the first one left of the output.
fn bars(easel: &Easel) -> impl Iterator<Item = f32> {
    let first = floor((easel.edges[0] - FIRST) / PANE);
    let right = easel.edges[2];
    // No output is so wide that it shows more.
    (0..48)
        .map(move |bar| FIRST + (first + bar as f32) * PANE)
        .take_while(move |bar| *bar < right)
}

/// The aisles beyond the posts lie darker than the nave, and what a wide
/// display shows beside them darker still.
fn aisles(easel: &Easel) {
    let [left, top, right, _] = easel.edges;
    for [from, to] in [
        [left, MIDDLE - POST],
        [MIDDLE + POST, right],
        [left, 0.0],
        [DESIGN[0], right],
    ] {
        easel.block([from, top, to, FLOOR], TEAL, 0.24);
    }
}

/// Clipped shrubs behind the frosted panes, taller to the sides.
fn shrubs(easel: &Easel) {
    for bar in bars(easel) {
        for (at, wide, lower) in [(38.0, 58.0, 0.0), (104.0, 40.0, 52.0)] {
            let x = bar + at;
            // Beside the drawing one to a pane will do.
            if lower > 0.0 && !(0.0..DESIGN[0]).contains(&x) {
                continue;
            }
            let aside = ((x - MIDDLE).abs() / MIDDLE).min(1.0);
            let top = 486.0 - 130.0 * aside - 30.0 * sin(x * 0.021 + 1.0) + lower;
            // The floor covers the rounded foot.
            easel.pill([x - wide, top, x + wide, FLOOR + wide], LEAF, 0.19);
        }
    }
}

fn shade(easel: &Easel, sky: &Sky) {
    let top = easel.edges[1];
    sky.shades(SHADES, |shade| {
        // A window at the drawing's upper edge takes the light above it too.
        let from = if shade.top > 0.0 { shade.top } else { top };
        easel.block([shade.left, from, shade.right, FLOOR], TEAL, 0.34);
    });
}

/// Slanting gleams in a few of the panes.
fn gleams(easel: &Easel) {
    for [x, y] in [
        [262.0, 226.0],
        [402.0, 330.0],
        [822.0, 196.0],
        [962.0, 300.0],
    ] {
        let mut path = Path::new();
        for (aside, wide) in [(0.0, 26.0), (38.0, 9.0)] {
            let x = x + aside;
            let corners = [
                [x + 52.0, y],
                [x + 52.0 + wide, y],
                [x + wide, y + 80.0],
                [x, y + 80.0],
            ];
            easel.outline(&mut path, corners);
        }
        easel.paint(&path, Some(WHITE), None, 0.2);
    }
}

/// The ironwork's bars and ribs.
fn iron(easel: &Easel) {
    let [left, top, right, _] = easel.edges;
    let within = [left.max(0.0), right.min(DESIGN[0])];
    // How many panes one path spans, and how high it may be.
    let longest = easel.longest();
    let panes = clamp(floor(longest / (PANE * 1.5)), 1.0, 5.0) * PANE;
    let mut from = within[0];
    let mut end = FIRST;
    while from < within[1] {
        while end <= from + 0.5 {
            end += panes;
        }
        let to = end.min(within[1]);
        let mut path = Path::new();
        let mut above = 0.0;
        for crest in ribs() {
            let (a, b) = (crest + fall(from), crest + fall(to));
            let middle = if from < MIDDLE && to > MIDDLE {
                crest
            } else {
                a.min(b)
            };
            let (high, low) = (middle.min(a).min(b), a.max(b));
            if low < top || high > RAIL {
                continue;
            }
            if !path.is_empty() && (low - above > longest || path.remaining() < 2) {
                easel.paint(&path, None, Some((DARK, 4.4)), 0.4);
                path.clear();
            }
            if path.is_empty() {
                above = high;
            }
            rib(easel, &mut path, crest, [from, to]);
        }
        if !path.is_empty() {
            easel.paint(&path, None, Some((DARK, 4.4)), 0.4);
        }
        from = to;
    }
    // Beside the vault the ribs go on level.
    for side in [[left, 0.0], [DESIGN[0], right]] {
        if side[1] > side[0] {
            for crest in ribs().filter(|crest| crest + FALL > top && crest + FALL < RAIL) {
                easel.level(side, crest + FALL, 4.4, DARK, 0.4);
            }
        }
    }
    for bar in bars(easel).filter(|bar| *bar > left) {
        if (0.0..DESIGN[0]).contains(&bar) {
            easel.upright(bar + 5.0, [top, RAIL], 4.0, IVORY, 0.34);
        }
        easel.upright(bar, [top, RAIL], 5.0, DARK, 0.42);
    }
}

/// The crest of every rib, from the top; the great arch takes one's place.
fn ribs() -> impl Iterator<Item = f32> {
    (-RIBS_ABOVE..5)
        .filter(|rib| *rib != 0)
        .map(|rib| CREST + rib as f32 * RIB)
}

/// The great arch, its posts and the rail: gilt, then iron, then a line of
/// glass, each in one piece over the one before.
fn frame(easel: &Easel) {
    let [left, top, right, _] = easel.edges;
    for (width, ink) in [
        (30.0, SUN.with(CAMBIUM, 60)),
        (19.0, DARK),
        (4.5, GLASS.with(IVORY, 40)),
    ] {
        easel.level([left, right], RAIL, width - 5.0 * (width / 30.0), ink, 1.0);
        for post in [MIDDLE - POST, MIDDLE + POST] {
            easel.upright(post, [top, FLOOR], width, ink, 1.0);
        }
        for side in [[left, 0.0], [DESIGN[0], right]] {
            if side[1] > side[0] {
                easel.level(side, CREST + FALL, width, ink, 1.0);
            }
        }
        // It ends out of sight, or in the beams beside the vault.
        let past = if left < 0.0 { 4.0 } else { 12.0 };
        let end = DESIGN[0] + past;
        // The widest line reaches past either end of its piece.
        let step = clamp(easel.longest() - 32.0, 24.0, 180.0);
        let mut from = -past;
        while from < end {
            let to = (from + step).min(end);
            let mut path = Path::new();
            // A little overlap leaves no seam.
            rib(easel, &mut path, CREST, [from, (to + 1.0).min(end)]);
            easel.paint(&path, None, Some((ink, width)), 1.0);
            from = to;
        }
    }
}

fn floor_tiles(easel: &Easel) {
    let [left, _, right, bottom] = easel.edges;
    if bottom <= FLOOR {
        return;
    }
    easel.block([left, FLOOR, right, bottom], DARK.with(GLASS, 102), 1.0);
    let light = DARK.with(GLASS, 166);
    let mut top = FLOOR;
    // Tiles grow towards the viewer. The most a tall display shows.
    for row in 0..6 {
        if top >= bottom {
            break;
        }
        let high = 92.0 + 14.0 * row as f32;
        let wide = 140.0 + 80.0 * row as f32;
        let first = floor((left - MIDDLE) / (wide * 2.0));
        for tile in 0..12 {
            let x = MIDDLE + (first + tile as f32) * wide * 2.0 + wide * (row % 2) as f32;
            if x >= right {
                break;
            }
            let tile = [
                x.max(left),
                top,
                (x + wide).min(right),
                (top + high).min(bottom),
            ];
            easel.block(tile, light, 1.0);
        }
        top += high;
    }
    easel.block([left, FLOOR, right, FLOOR + 8.0], SUN.with(IVORY, 102), 1.0);
    easel.block([left, FLOOR + 8.0, right, FLOOR + 13.0], BARK, 0.35);
}

pub fn draw(easel: &Easel, sky: &Sky) {
    wash(easel);
    aisles(easel);
    shrubs(easel);
    shade(easel, sky);
    gleams(easel);
    iron(easel);
    frame(easel);
    floor_tiles(easel);
}

/// The tub the tree stands in.
pub fn planter(easel: &Easel) {
    let dark = BARK.with(LEAF, 154);
    let around = |half: f32| [MIDDLE - half, MIDDLE + half];
    easel.pill([503.0, 648.0, 777.0, 670.0], DARK, 0.75);
    for (wide, ink) in [
        (92.0, dark),
        (87.0, GLASS),
        (77.0, LEAF.with(GLASS, 77)),
        (67.0, GLASS.with(IVORY, 64)),
        (54.0, GLASS),
    ] {
        let [left, right] = around(wide);
        let foot = if wide > 90.0 { 660.0 } else { 656.0 };
        if right - left > easel.longest() {
            // In two halves, which overlap so that no seam shows.
            for (side, inner) in [(left, 1.0), (right, -1.0)] {
                let mut path = Path::new();
                let slant = side + 20.0 * inner;
                let end = MIDDLE + inner;
                easel.outline(
                    &mut path,
                    [[side, 588.0], [end, 588.0], [end, foot], [slant, foot]],
                );
                easel.paint(&path, Some(ink), None, 1.0);
            }
            continue;
        }
        let mut path = Path::new();
        easel.outline(
            &mut path,
            [
                [left, 588.0],
                [right, 588.0],
                [right - 20.0, foot],
                [left + 20.0, foot],
            ],
        );
        easel.paint(&path, Some(ink), None, 1.0);
    }
    let mut lozenges = Path::new();
    for place in -2..=2 {
        let x = MIDDLE + place as f32 * 29.0;
        easel.outline(
            &mut lozenges,
            [[x, 611.0], [x + 13.0, 626.0], [x, 641.0], [x - 13.0, 626.0]],
        );
    }
    easel.paint(&lozenges, Some(LEAF.with(BARK, 90)), None, 1.0);
    for place in -2..=2 {
        let centre = [MIDDLE + place as f32 * 29.0, 626.0];
        for petal in 0..5 {
            let (sin, cos) = sin_cos(0.21 + 1.2566 * petal as f32);
            easel.dot([centre[0] + 5.2 * sin, centre[1] - 5.2 * cos], 3.6, IVORY);
        }
        easel.dot(centre, 2.2, FRUIT);
    }
    for (y, half, width, ink) in [
        (651.0, 70.0, 4.0, SUN),
        (644.0, 72.0, 2.0, SUN),
        (608.0, 82.0, 2.0, IVORY),
        (595.0, 96.0, 18.0, BARK),
        (592.0, 94.0, 13.0, CAMBIUM),
        (587.0, 94.0, 6.0, SUN),
    ] {
        easel.level(around(half), y, width, ink, 1.0);
    }
    easel.pill([544.0, 574.0, 736.0, 593.0], CAMBIUM.with(LIME, 20), 1.0);
    easel.pill([549.0, 575.0, 731.0, 590.0], BARK, 1.0);
}

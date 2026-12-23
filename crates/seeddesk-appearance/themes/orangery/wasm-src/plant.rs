//! The tree: wood with a lit side, two leaves to a joint, and a blossom or
//! an orange at its end.
//!
//! What a joint looks like follows from its age alone, so one that is ripe is
//! drawn the same in every frame, and one that withers takes its growth back.

use crate::easel::{
    shows, Easel, Path, BARK, CAMBIUM, FRUIT, GLASS, IVORY, LEAF, LIME, SUN, WHITE,
};
use crate::model::{axis, Node, Tree};
use seeddesk_theme_kit::math::{atan2, clamp01, sin, sin_cos, TAU};

type Point = [f32; 2];

fn along(from: Point, way: Point, distance: f32) -> Point {
    [from[0] + way[0] * distance, from[1] + way[1] * distance]
}

/// A quarter turn to the right on screen.
const fn across([x, y]: Point) -> Point {
    [-y, x]
}

/// Which way `degrees` to the right of straight up points.
fn heading(degrees: f32) -> Point {
    let (sin, cos) = sin_cos(degrees.to_radians());
    [sin, -cos]
}

/// The bent centre line of a joint, and how thick it is.
struct Stem {
    start: Point,
    way: Point,
    length: f32,
    /// How far it swings to either side, and its radius where it starts.
    bend: f32,
    radius: f32,
    /// How much of it has grown.
    grown: f32,
}

impl Stem {
    /// `side` radii beside the place at `share` of the way.
    fn at(&self, share: f32, side: f32) -> Point {
        let aside = self.bend * sin(share * TAU) + side * self.radius * (1.0 - 0.42 * share);
        along(
            along(self.start, self.way, self.length * share),
            across(self.way),
            aside,
        )
    }

    /// The way the line beside the stem runs there, per whole length.
    fn run(&self, share: f32, side: f32) -> Point {
        let (_, cos) = sin_cos(share * TAU);
        let aside = self.bend * TAU * cos - side * self.radius * 0.42;
        let straight = self.way.map(|part| part * self.length);
        along(straight, across(self.way), aside)
    }

    fn curve(&self, easel: &Easel, path: &mut Path, from: f32, to: f32, side: f32) {
        let third = (to - from) / 3.0;
        path.cubic_to(
            easel.at(along(self.at(from, side), self.run(from, side), third)),
            easel.at(along(self.at(to, side), self.run(to, side), -third)),
            easel.at(self.at(to, side)),
        );
    }

    /// Adds the band between two lines beside the stem.
    fn band(&self, easel: &Easel, path: &mut Path, [low, high]: [f32; 2]) {
        let (end, half) = (self.grown, self.grown * 0.5);
        path.move_to(easel.at(self.at(0.0, low)));
        self.curve(easel, path, 0.0, half, low);
        self.curve(easel, path, half, end, low);
        path.line_to(easel.at(self.at(end, high)));
        self.curve(easel, path, end, half, high);
        self.curve(easel, path, half, 0.0, high);
        path.close();
    }
}

struct Leaf {
    stalk: Point,
    way: Point,
    length: f32,
    width: f32,
}

impl Leaf {
    /// `side` widths beside the place at `share` of the bent middle.
    fn at(&self, share: f32, side: f32) -> Point {
        let bow = 0.3 * share * (1.0 - share);
        along(
            along(self.stalk, self.way, self.length * share),
            across(self.way),
            self.width * (bow + side),
        )
    }

    /// Adds one edge, from the stalk to the tip or back.
    fn edge(&self, easel: &Easel, path: &mut Path, side: f32, back: bool) {
        let near = easel.at(self.at(0.14, side * 1.5));
        let far = easel.at(self.at(0.66, side * 1.12));
        if back {
            path.cubic_to(far, near, easel.at(self.stalk));
        } else {
            path.cubic_to(near, far, easel.at(self.at(1.0, 0.0)));
        }
    }

    /// Adds the whole leaf. All leaves run the same way round, so where two
    /// overlap nothing is cut out.
    fn whole(&self, easel: &Easel, path: &mut Path) {
        path.move_to(easel.at(self.stalk));
        self.edge(easel, path, -1.0, false);
        self.edge(easel, path, 1.0, true);
        path.close();
    }

    /// Adds the half towards the light, the same way round, and its veins.
    fn lit(&self, easel: &Easel, path: &mut Path) {
        let side = if self.way[0] < 0.0 { 1.0 } else { -1.0 };
        let middle = |share: f32| easel.at(self.at(share, 0.0));
        path.move_to(easel.at(self.stalk));
        if side < 0.0 {
            self.edge(easel, path, side, false);
            path.quad_to(middle(0.5), easel.at(self.stalk));
        } else {
            path.quad_to(middle(0.5), middle(1.0));
            self.edge(easel, path, side, true);
        }
        path.close();
        for vein in [0.2, 0.42] {
            for side in [-1.0, 1.0] {
                path.move_to(middle(vein))
                    .line_to(easel.at(self.at(vein + 0.2, side * (0.86 - vein * 0.7))));
            }
        }
    }
}

/// Few dots, as a whole tree of them has to fit into one picture.
fn blossom(easel: &Easel, centre: Point, radius: f32) {
    for petal in 0..5 {
        let way = heading(12.0 + petal as f32 * 72.0);
        let middle = along(centre, way, radius * 0.59);
        easel.dot(middle, radius * 0.47, BARK.with(LEAF, 128));
        easel.dot(middle, radius * 0.41, WHITE.with(IVORY, 70));
    }
    easel.dot(centre, radius * 0.25, FRUIT.with(SUN, 40));
}

/// An orange cut open.
fn orange(easel: &Easel, centre: Point, radius: f32) {
    easel.dot(centre, radius, BARK);
    easel.dot(centre, radius * 0.94, FRUIT);
    easel.dot(centre, radius * 0.8, IVORY);
    let mut segments = Path::new();
    for segment in 0..9 {
        let turn = segment as f32 * TAU / 9.0;
        let to = |turn: f32, share: f32| {
            let (sin, cos) = sin_cos(turn);
            easel.at(along(centre, [cos, sin], radius * share))
        };
        segments
            .move_to(to(turn, 0.13))
            .line_to(to(turn - 0.28, 0.7))
            .quad_to(to(turn, 0.8), to(turn + 0.28, 0.7))
            .close();
    }
    easel.paint(&segments, Some(FRUIT.with(SUN, 62)), None, 1.0);
}

fn joint(easel: &Easel, tree: &Tree, node: &Node) {
    let start = tree.start(node);
    let (step, ripe) = node.growth();
    let grown = clamp01((step - 0.15) / 0.85);
    let (length, way) = axis(start, node.end);
    let sign = if node.seed.is_multiple_of(2) {
        1.0
    } else {
        -1.0
    };
    let trunk = node.parent.is_none();
    let arm = node.depth == 0;
    let (bend, size) = if trunk {
        (9.0, 13.0)
    } else if arm {
        (3.0, 7.5)
    } else {
        (
            3.6 + 1.5 * sin(f32::from(node.seed)),
            4.6 - 0.28 * f32::from(node.depth),
        )
    };
    let stem = Stem {
        start,
        way,
        length,
        bend: sign * bend,
        radius: size * (0.65 + 0.35 * ripe),
        grown,
    };
    let end = stem.at(grown, 0.0);
    let sap = LIME.mix(CAMBIUM, ripe);
    if shows(grown) {
        let mut path = Path::new();
        stem.band(easel, &mut path, [-0.92, 0.92]);
        let bark = LEAF.mix(BARK, ripe);
        let body = bark.mix(sap, 0.3);
        if arm && !trunk {
            // Rounds the elbow where thick wood meets thick wood.
            easel.dot(start, stem.radius * 0.95, body);
        }
        easel.paint(&path, Some(body), Some((bark, 1.2)), 1.0);
        path.clear();
        // The light comes from above, and a little from the left.
        let [x, y] = across(way);
        let lit = if x * 0.6 + y < 0.0 { 1.0 } else { -1.0 };
        stem.band(easel, &mut path, [lit * 0.72, lit * -0.02]);
        easel.paint(&path, Some(sap), Some((SUN.mix(CAMBIUM, 0.34), 0.5)), 1.0);
    }
    if trunk {
        easel.dot(end, stem.radius * 0.58, BARK.mix(CAMBIUM, 0.3));
        return;
    }

    let fruit = if arm {
        0.0
    } else {
        clamp01((ripe - 0.15) / 0.85)
    };
    let hangs = along(end, [sign * 11.0, 13.0], fruit);
    let leaf = clamp01((step - 0.62) * 1.35 + ripe * 0.8);
    if shows(leaf) {
        let points = if arm {
            65.0 * way[0].signum()
        } else {
            atan2(way[0], -way[1]).to_degrees()
        };
        let leaves = [
            Leaf {
                stalk: stem.at(0.56 * grown, 0.0),
                way: heading(points + sign * (21.0 + 49.0 * leaf)),
                length: leaf * (43.0 + 5.0 * sign),
                width: 13.0 * leaf * leaf,
            },
            Leaf {
                stalk: end,
                way: heading(points - sign * (19.0 + 42.0 * leaf)),
                length: leaf * 49.0,
                width: 14.0 * leaf * leaf,
            },
        ];
        let mut path = Path::new();
        for leaf in &leaves {
            leaf.whole(easel, &mut path);
        }
        if shows(fruit) {
            // What the fruit hangs on, the same way round as the leaves.
            let (_, down) = axis(end, hangs);
            let aside = across(down);
            easel.outline(
                &mut path,
                [
                    along(end, aside, -1.2),
                    along(hangs, aside, -0.8),
                    along(hangs, aside, 0.8),
                    along(end, aside, 1.2),
                ],
            );
        }
        let edge = BARK.with(LEAF, 205);
        easel.paint(&path, Some(LEAF.with(GLASS, 70)), Some((edge, 1.2)), 1.0);
        path.clear();
        for leaf in &leaves {
            leaf.lit(easel, &mut path);
        }
        let face = LEAF.mix(LIME, 0.28 + (1.0 - ripe) * 0.46);
        let glow = LIME.with(IVORY, 61);
        easel.paint(&path, Some(face), Some((glow, 0.8)), 1.0);
    }

    let bud = 4.0 + (1.0 - grown) * step.min(0.15) * 26.0;
    let bud = bud * (step * 8.0).min(1.0);
    easel.dot(end, bud, LEAF);
    easel.dot(end, bud * 0.78, LIME);
    if shows(fruit) {
        if node.depth.is_multiple_of(3) {
            orange(easel, along(hangs, [0.0, 16.0], fruit), 23.0 * fruit);
        } else {
            blossom(easel, hangs, 14.0 * fruit);
        }
    }
}

pub fn draw(easel: &Easel, tree: &Tree) {
    for node in tree.nodes() {
        joint(easel, tree, node);
    }
}

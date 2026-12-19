//! The Keimling: a seed with two sprout leaves, SeedDesk's own companion.
//!
//! Every measure here is in the creature's logical pixels, from the middle of
//! its feet, `y` growing downwards: at its designed size it is 26 pixels wide
//! and 30 tall. A [`Look`] says how it stands — squashed or stretched, turned,
//! lifted — and what it feels: eyes and mouth from the hand-placed sprites,
//! and the leaves as a second channel (up is lively, drooping is tired,
//! flopped over is dizzy). [`draw`] paints a look facing the viewer;
//! [`draw_side`] paints it from the side, facing right, as it crouches on the
//! pointer, split into what lies behind the pointer and what lies in front.

use super::raster::{Canvas, DeviceRun, Pt, Rgba, Shape};
use super::sprites::{self, Sprite};
use std::f64::consts::{PI, TAU};

const BODY: Rgba = [0xf7, 0xdc, 0xa6, 255];
const SHADE: Rgba = [0xeb, 0xc2, 0x83, 255];
const HIGHLIGHT: Rgba = [0xff, 0xf3, 0xd6, 255];
const OUTLINE: Rgba = [0x87, 0x56, 0x2c, 255];
const FEET: Rgba = [0xee, 0xc2, 0x7f, 255];
const FAR_FOOT: Rgba = [0xd9, 0xac, 0x6c, 255];
const ARM_SIDE: Rgba = [0xef, 0xc9, 0x8a, 255];
const LEAF: Rgba = [0x94, 0xdc, 0x6a, 255];
const FAR_LEAF: Rgba = [0x7c, 0xc4, 0x5a, 255];
const VEIN: Rgba = [0x6c, 0xbf, 0x4e, 255];
const LEAF_OUTLINE: Rgba = [0x2f, 0x6b, 0x2c, 255];
const DUST: Rgba = [0xb9, 0xa5, 0x8a, 170];
const SHADOW: Rgba = [0, 0, 0, 55]; // theme-ratchet: content
const SQUISH: Rgba = [190, 170, 140, 200]; // theme-ratchet: content
const INK: Rgba = [36, 24, 46, 255]; // theme-ratchet: content
const INK_TINT: Rgba = [92, 74, 128, 255]; // theme-ratchet: content
const WHITE: Rgba = [255, 255, 255, 255]; // theme-ratchet: content
const MOUTH_INSIDE: Rgba = [122, 36, 52, 255]; // theme-ratchet: content
const TONGUE: Rgba = [255, 132, 150, 255]; // theme-ratchet: content
const CHEEK: Rgba = [255, 128, 156, 150]; // theme-ratchet: content
const SLEEP_BLUE: Rgba = [0xb7, 0xc2, 0xff, 255];
const STAR_YELLOW: Rgba = [0xff, 0xd8, 0x4a, 255];
const SPARK_ORANGE: Rgba = [0xff, 0xb3, 0x47, 255];
const SPARK_CORE: Rgba = [0xff, 0xfb, 0xe6, 255];
const MARK_OUTLINE: Rgba = [0x2a, 0x21, 0x40, 255];

/// Logical-pixel bounds [left, top, right, bottom] from the feet.
pub const REACH: [i32; 4] = [-36, -56, 36, 24];
/// How far a mark drawn about its own centre may reach.
const MARK_REACH: [i32; 4] = [-8, -8, 8, 8];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Eyes {
    Neutral,
    Big,
    Sparkle,
    Happy,
    Sleepy,
    Closed,
    Spiral,
    Wince,
    Determined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mouth {
    None,
    Smile,
    Open,
    O,
    Yawn,
    Wavy,
    Sleep,
    Side,
    SideOpen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Leaves {
    Normal,
    Perky,
    Bounce,
    Curious,
    Stream,
    Wilt,
    Fold,
    Flop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arms {
    Down,
    Limp,
    Up,
    Run,
    Out,
    Reach,
    Tuck,
    /// From the side: one hand gripping the pointer's edge.
    Grip,
    /// From the side: the hand hugging itself as it dozes.
    Hug,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Legs {
    Stand,
    Run,
    Run2,
    Air,
    Trail,
    Wobble,
    Tuck,
    /// From the side: both feet hanging over the edge.
    Hang,
    /// From the side: feet splayed by a landing.
    Splay,
    /// From the side: the far foot kicking.
    Kick,
}

/// A mark drawn with a look, moving with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mark {
    None,
    /// Dust puffs behind running feet.
    Dust,
    Question,
    /// Squash lines beside a landing.
    Squish,
}

/// Quantized for drawing caching: scales in thousandths, turn in tenths of a degree, offsets in
/// tenths of a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Look {
    pub scale_x: i32,
    pub scale_y: i32,
    pub turn: i32,
    pub shift: [i32; 2],
    /// The point the look turns about, in tenths of a pixel from the feet.
    pub pivot: [i32; 2],
    /// Where its gaze leans, in tenths of a pixel.
    pub gaze: [i32; 2],
    pub eyes: Eyes,
    pub mouth: Mouth,
    pub leaves: Leaves,
    pub arms: Arms,
    pub legs: Legs,
    pub mark: Mark,
    pub shadow: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            scale_x: 1000,
            scale_y: 1000,
            turn: 0,
            shift: [0, 0],
            pivot: [0, -60],
            gaze: [0, 0],
            eyes: Eyes::Neutral,
            mouth: Mouth::Smile,
            leaves: Leaves::Normal,
            arms: Arms::Down,
            legs: Legs::Stand,
            mark: Mark::None,
            shadow: true,
        }
    }
}

impl Look {
    #[must_use]
    pub fn neutral() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn happy() -> Self {
        Self {
            shift: [0, -30],
            scale_y: 1050,
            scale_x: 960,
            eyes: Eyes::Happy,
            mouth: Mouth::Open,
            arms: Arms::Up,
            legs: Legs::Air,
            leaves: Leaves::Perky,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn chase() -> Self {
        Self {
            turn: 200,
            scale_x: 1040,
            scale_y: 950,
            shift: [0, -10],
            eyes: Eyes::Sparkle,
            mouth: Mouth::Open,
            arms: Arms::Run,
            legs: Legs::Run,
            leaves: Leaves::Stream,
            gaze: [14, 2],
            ..Self::default()
        }
    }

    #[must_use]
    pub fn curious() -> Self {
        Self {
            turn: -120,
            eyes: Eyes::Big,
            mouth: Mouth::O,
            gaze: [9, -9],
            leaves: Leaves::Curious,
            mark: Mark::Question,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn sleepy() -> Self {
        Self {
            scale_y: 900,
            scale_x: 1070,
            turn: 30,
            eyes: Eyes::Sleepy,
            mouth: Mouth::Yawn,
            leaves: Leaves::Wilt,
            arms: Arms::Limp,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn asleep() -> Self {
        Self {
            scale_y: 700,
            scale_x: 1220,
            eyes: Eyes::Closed,
            mouth: Mouth::Sleep,
            arms: Arms::Tuck,
            legs: Legs::Tuck,
            leaves: Leaves::Fold,
            ..Self::default()
        }
    }

    /// Lying on its side, head and leaves towards the left, fast asleep: how
    /// it sleeps beside a sleeping pointer.
    #[must_use]
    pub fn lie() -> Self {
        Self {
            turn: -850,
            pivot: [0, -104],
            shift: [0, -12],
            eyes: Eyes::Closed,
            mouth: Mouth::Sleep,
            arms: Arms::Tuck,
            legs: Legs::Tuck,
            leaves: Leaves::Fold,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn dizzy() -> Self {
        Self {
            turn: -170,
            shift: [-10, 0],
            eyes: Eyes::Spiral,
            mouth: Mouth::Wavy,
            arms: Arms::Out,
            legs: Legs::Wobble,
            leaves: Leaves::Flop,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn pounce() -> Self {
        Self {
            turn: 260,
            scale_y: 1120,
            scale_x: 900,
            shift: [0, -50],
            eyes: Eyes::Big,
            mouth: Mouth::Open,
            gaze: [12, -8],
            arms: Arms::Reach,
            legs: Legs::Trail,
            leaves: Leaves::Stream,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn hop() -> Self {
        Self {
            scale_y: 1060,
            scale_x: 950,
            turn: -80,
            pivot: [0, 0],
            eyes: Eyes::Happy,
            mouth: Mouth::Open,
            arms: Arms::Up,
            legs: Legs::Air,
            leaves: Leaves::Perky,
            shadow: false,
            ..Self::default()
        }
    }

    /// Crouching on the pointer, content; seen from the side.
    #[must_use]
    pub fn sit() -> Self {
        Self {
            turn: 160,
            scale_x: 1000,
            scale_y: 960,
            pivot: [0, 0],
            mouth: Mouth::Side,
            arms: Arms::Grip,
            legs: Legs::Hang,
            shadow: false,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn sit_land() -> Self {
        Self {
            scale_x: 1130,
            scale_y: 840,
            eyes: Eyes::Happy,
            leaves: Leaves::Bounce,
            legs: Legs::Splay,
            mark: Mark::Squish,
            ..Self::sit()
        }
    }

    /// Looking up and back at the pointer's tip.
    #[must_use]
    pub fn sit_look() -> Self {
        Self {
            turn: 80,
            scale_x: 980,
            scale_y: 1000,
            eyes: Eyes::Big,
            mouth: Mouth::SideOpen,
            leaves: Leaves::Curious,
            gaze: [-6, -14],
            ..Self::sit()
        }
    }

    #[must_use]
    pub fn sit_swing() -> Self {
        Self {
            turn: 140,
            eyes: Eyes::Happy,
            mouth: Mouth::SideOpen,
            leaves: Leaves::Perky,
            legs: Legs::Kick,
            ..Self::sit()
        }
    }

    #[must_use]
    pub fn sit_doze() -> Self {
        Self {
            turn: 260,
            scale_x: 1040,
            scale_y: 920,
            eyes: Eyes::Closed,
            leaves: Leaves::Wilt,
            arms: Arms::Hug,
            ..Self::sit()
        }
    }
}

/// A look's transform: squash and stretch about the feet, a turn about the
/// pivot, then a shift.
struct Pose {
    scale: [f64; 2],
    cos: f64,
    sin: f64,
    pivot: Pt,
    shift: Pt,
}

impl Pose {
    fn of(look: &Look) -> Self {
        let turn = f64::from(look.turn) / 10.0 * PI / 180.0;
        let scale = [
            f64::from(look.scale_x) / 1000.0,
            f64::from(look.scale_y) / 1000.0,
        ];
        Self {
            scale,
            cos: turn.cos(),
            sin: turn.sin(),
            pivot: [
                f64::from(look.pivot[0]) / 10.0,
                f64::from(look.pivot[1]) / 10.0 * scale[1],
            ],
            shift: [
                f64::from(look.shift[0]) / 10.0,
                f64::from(look.shift[1]) / 10.0,
            ],
        }
    }

    fn apply(&self, point: Pt) -> Pt {
        let x = point[0] * self.scale[0] - self.pivot[0];
        let y = point[1] * self.scale[1] - self.pivot[1];
        [
            x * self.cos - y * self.sin + self.pivot[0] + self.shift[0],
            x * self.sin + y * self.cos + self.pivot[1] + self.shift[1],
        ]
    }

    fn all(&self, points: &[Pt]) -> Vec<Pt> {
        points.iter().map(|point| self.apply(*point)).collect()
    }
}

fn ellipse(centre: Pt, radius: [f64; 2], degrees: f64) -> Vec<Pt> {
    let (sin, cos) = degrees.to_radians().sin_cos();
    (0..48)
        .map(|index| {
            let t = TAU * f64::from(index) / 48.0;
            let (x, y) = (radius[0] * t.cos(), radius[1] * t.sin());
            [centre[0] + x * cos - y * sin, centre[1] + x * sin + y * cos]
        })
        .collect()
}

fn body() -> Vec<Pt> {
    (0..64)
        .map(|index| {
            let t = TAU * f64::from(index) / 64.0;
            let sin = t.sin();
            [11.6 * t.cos() * (1.0 + 0.05 * sin), -10.4 + 10.4 * sin]
        })
        .collect()
}

fn bezier(from: Pt, control: Pt, to: Pt) -> Vec<Pt> {
    (0..=8)
        .map(|index| {
            let t = f64::from(index) / 8.0;
            let u = 1.0 - t;
            [
                u * u * from[0] + 2.0 * u * t * control[0] + t * t * to[0],
                u * u * from[1] + 2.0 * u * t * control[1] + t * t * to[1],
            ]
        })
        .collect()
}

/// A pointed leaf from `base` towards `degrees`, curling by `bend`; or, with
/// `spine`, the vein along its first `spine` of the way.
fn leaf(base: Pt, degrees: f64, length: f64, width: f64, bend: f64, spine: Option<f64>) -> Vec<Pt> {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let normal = [-sin, cos];
    let at = |t: f64| {
        let off = bend * (PI * t).sin() * length * 0.25 + bend * t * t * length * 0.2;
        [
            base[0] + cos * length * t + normal[0] * off,
            base[1] + sin * length * t + normal[1] * off,
        ]
    };
    if let Some(upto) = spine {
        return (0..=8)
            .map(|index| at(upto * f64::from(index) / 8.0))
            .collect();
    }
    let mut left = Vec::with_capacity(21);
    let mut right = Vec::with_capacity(21);
    for index in 0..=20 {
        let t = f64::from(index) / 20.0;
        let half = width / 2.0 * (PI * t).sin().powf(0.75);
        let centre = at(t);
        left.push([centre[0] + normal[0] * half, centre[1] + normal[1] * half]);
        right.push([centre[0] - normal[0] * half, centre[1] - normal[1] * half]);
    }
    right.reverse();
    left.extend(right);
    left
}

/// The leaves facing the viewer: left and right angle, left and right bend,
/// the stem's top and the leaves' length.
fn front_leaves(leaves: Leaves) -> (f64, f64, f64, f64, Pt, f64) {
    match leaves {
        Leaves::Normal => (-150.0, -30.0, -0.4, 0.4, [0.0, -24.2], 7.8),
        Leaves::Perky => (-126.0, -54.0, -0.5, 0.5, [0.0, -24.6], 8.0),
        Leaves::Bounce => (-165.0, -15.0, -0.2, 0.2, [0.0, -23.6], 8.0),
        Leaves::Curious => (-170.0, -72.0, -0.3, 0.6, [0.0, -24.2], 7.8),
        Leaves::Stream => (-186.0, -168.0, 0.6, 0.7, [-1.6, -23.0], 8.4),
        Leaves::Wilt => (128.0, 52.0, 0.7, -0.7, [0.0, -22.4], 7.6),
        Leaves::Fold => (175.0, 5.0, 0.5, -0.5, [-0.6, -22.6], 7.8),
        Leaves::Flop => (-112.0, 62.0, 0.8, -0.9, [0.4, -23.6], 7.8),
    }
}

/// The leaves from the side: near and far angle, near and far bend, length.
fn side_leaves(leaves: Leaves) -> (f64, f64, f64, f64, f64) {
    match leaves {
        Leaves::Perky => (-62.0, -118.0, 0.5, -0.5, 8.0),
        Leaves::Bounce => (-22.0, -158.0, 0.2, -0.2, 8.0),
        Leaves::Curious => (-78.0, -150.0, 0.6, -0.3, 7.8),
        Leaves::Wilt | Leaves::Fold => (35.0, 150.0, -0.6, 0.6, 7.4),
        _ => (-48.0, -132.0, 0.4, -0.4, 7.8),
    }
}

/// Arm nubs facing the viewer: centre, radii and turn of each.
fn arms(arms: Arms) -> &'static [(Pt, [f64; 2], f64)] {
    match arms {
        Arms::Down => &[
            ([-11.2, -7.5], [2.1, 3.0], 20.0),
            ([11.2, -7.5], [2.1, 3.0], -20.0),
        ],
        Arms::Limp => &[
            ([-10.6, -5.0], [2.0, 3.0], 8.0),
            ([10.6, -5.0], [2.0, 3.0], -8.0),
        ],
        Arms::Up => &[
            ([-11.6, -14.5], [2.0, 3.0], -35.0),
            ([11.6, -14.5], [2.0, 3.0], 35.0),
        ],
        Arms::Run => &[
            ([-11.0, -8.5], [2.0, 3.0], 60.0),
            ([11.4, -12.5], [2.0, 3.0], 55.0),
        ],
        Arms::Out => &[
            ([-12.6, -11.0], [2.0, 3.0], 80.0),
            ([12.6, -11.0], [2.0, 3.0], -80.0),
        ],
        Arms::Reach => &[
            ([-10.0, -18.0], [2.0, 3.2], 20.0),
            ([8.5, -20.5], [2.0, 3.2], 40.0),
        ],
        Arms::Grip => &[([7.6, -3.6], [1.8, 2.6], -25.0)],
        Arms::Hug => &[([6.8, -4.6], [1.8, 2.6], 40.0)],
        Arms::Tuck => &[],
    }
}

fn feet(legs: Legs) -> &'static [(Pt, [f64; 2], f64)] {
    match legs {
        Legs::Stand => &[
            ([-5.0, -0.6], [3.2, 2.0], 0.0),
            ([5.0, -0.6], [3.2, 2.0], 0.0),
        ],
        Legs::Run => &[
            ([-8.0, -3.2], [3.0, 1.9], -40.0),
            ([6.0, 0.2], [3.2, 1.9], 15.0),
        ],
        Legs::Run2 => &[
            ([-4.5, 0.2], [3.2, 1.9], -10.0),
            ([8.0, -2.6], [3.0, 1.9], 35.0),
        ],
        Legs::Air => &[
            ([-4.5, 0.4], [2.6, 2.2], 0.0),
            ([4.5, 0.4], [2.6, 2.2], 0.0),
        ],
        Legs::Trail => &[
            ([-6.5, 0.8], [2.6, 2.0], -50.0),
            ([-2.0, 1.6], [2.6, 2.0], -30.0),
        ],
        Legs::Wobble => &[
            ([-7.0, -0.6], [3.0, 1.9], -15.0),
            ([6.5, -0.4], [3.0, 1.9], 20.0),
        ],
        _ => &[],
    }
}

/// Feet from the side: the near foot and the far foot, each a centre and a
/// turn.
fn side_feet(legs: Legs) -> ((Pt, f64), (Pt, f64)) {
    match legs {
        Legs::Splay => (([-3.6, 1.0], 20.0), ([3.8, 1.4], 10.0)),
        Legs::Kick => (([-2.4, 1.2], 15.0), ([5.4, -0.2], -30.0)),
        _ => (([-2.4, 1.2], 15.0), ([2.6, 1.6], 15.0)),
    }
}

/// How many device pixels one logical pixel of the creature covers, and
/// which sprite set at which whole multiple keeps its face crisp there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Density {
    pub factor: f64,
    pub large: bool,
    pub block: i32,
}

impl Density {
    /// Device pixel density at `size_percent` and display `scale_percent`: picks the nearest sprite
    /// set and integer multiple (small set wins ties).
    #[must_use]
    pub fn of(size_percent: u32, scale_percent: u32) -> Self {
        let factor = f64::from(size_percent) / 100.0 * f64::from(scale_percent) / 100.0;
        let mut best = Self {
            factor,
            large: false,
            block: 1,
        };
        let mut nearest = f64::MAX;
        for block in 1..=8 {
            for (large, designed) in [(false, 1.0), (true, 1.5)] {
                let distance = (factor - designed * f64::from(block)).abs();
                if distance < nearest - 1e-9 {
                    nearest = distance;
                    best = Self {
                        factor,
                        large,
                        block,
                    };
                }
            }
        }
        best
    }

    fn rows(&self, sprite: &Sprite) -> &'static [&'static str] {
        if self.large {
            sprite.large
        } else {
            sprite.small
        }
    }

    /// The device pixel a sprite `rows` centred on `centre` starts at.
    fn corner(&self, rows: &[&str], centre: Pt) -> [i32; 2] {
        let width = f64::from(rows.first().map_or(0, |row| row.len() as i32) * self.block);
        let height = f64::from(rows.len() as i32 * self.block);
        [
            (centre[0] * self.factor - width / 2.0 + 0.5).floor() as i32,
            (centre[1] * self.factor - height / 2.0 + 0.5).floor() as i32,
        ]
    }
}

fn face_palette(pixel: char) -> Option<Rgba> {
    match pixel {
        'k' => Some(INK),
        'w' => Some(WHITE),
        'c' => Some(INK_TINT),
        'r' => Some(MOUTH_INSIDE),
        'p' => Some(TONGUE),
        _ => None,
    }
}

fn cheek_palette(pixel: char) -> Option<Rgba> {
    (pixel == 'p').then_some(CHEEK)
}

fn mark_palette(pixel: char) -> Option<Rgba> {
    match pixel {
        'z' => Some(SLEEP_BLUE),
        's' => Some(STAR_YELLOW),
        'y' => Some(SPARK_ORANGE),
        'W' => Some(SPARK_CORE),
        'q' => Some(WHITE),
        _ => None,
    }
}

/// How far below a neutral eye's centre an expression's sprite is centred.
fn eye_drop(eyes: Eyes) -> f64 {
    match eyes {
        Eyes::Big | Eyes::Happy => -0.5,
        Eyes::Sleepy => 1.5,
        Eyes::Closed => 1.0,
        Eyes::Determined => 0.5,
        _ => 0.0,
    }
}

fn eye_sprite(eyes: Eyes) -> &'static Sprite {
    match eyes {
        Eyes::Neutral => &sprites::EYE_NEUTRAL,
        Eyes::Big => &sprites::EYE_BIG,
        Eyes::Sparkle => &sprites::EYE_SPARKLE,
        Eyes::Happy => &sprites::EYE_HAPPY,
        Eyes::Sleepy => &sprites::EYE_SLEEPY,
        Eyes::Closed => &sprites::EYE_CLOSED,
        Eyes::Spiral => &sprites::EYE_SPIRAL,
        Eyes::Wince => &sprites::EYE_WINCE,
        Eyes::Determined => &sprites::EYE_DETERMINED,
    }
}

fn mouth_sprite(mouth: Mouth) -> Option<&'static Sprite> {
    Some(match mouth {
        Mouth::None => return None,
        Mouth::Smile => &sprites::MOUTH_SMILE,
        Mouth::Open => &sprites::MOUTH_OPEN,
        Mouth::O => &sprites::MOUTH_O,
        Mouth::Yawn => &sprites::MOUTH_YAWN,
        Mouth::Wavy => &sprites::MOUTH_WAVY,
        Mouth::Sleep => &sprites::MOUTH_SLEEP,
        Mouth::Side => &sprites::MOUTH_SIDE,
        Mouth::SideOpen => &sprites::MOUTH_SIDE_OPEN,
    })
}

struct Painter {
    canvas: Canvas,
    density: Density,
}

impl Painter {
    fn new(density: Density) -> Self {
        Self::reaching(density, REACH)
    }

    fn reaching(density: Density, reach: [i32; 4]) -> Self {
        let device = |logical: i32| (f64::from(logical) * density.factor).round() as i32;
        let (left, top) = (device(reach[0]), device(reach[1]));
        let (right, bottom) = (device(reach[2]), device(reach[3]));
        Self {
            canvas: Canvas::new(left, top, (right - left) as usize, (bottom - top) as usize),
            density,
        }
    }

    fn device(&self, points: &[Pt]) -> Vec<Pt> {
        let factor = self.density.factor;
        points
            .iter()
            .map(|point| [point[0] * factor, point[1] * factor])
            .collect()
    }

    fn polygon(&self, points: &[Pt]) -> Shape {
        Shape::Polygon(self.device(points))
    }

    fn stroke(&self, points: &[Pt], width: f64) -> Shape {
        Shape::Stroke(self.device(points), width * self.density.factor)
    }

    fn fill(&mut self, points: &[Pt], colour: Rgba) {
        let shape = self.polygon(points);
        self.canvas.paint(&shape, colour);
    }

    fn line(&mut self, points: &[Pt], colour: Rgba, width: f64) {
        let shape = self.stroke(points, width);
        self.canvas.paint(&shape, colour);
    }

    fn group(&mut self, parts: &[(Vec<Pt>, Rgba)], outline: Rgba, width: f64) {
        let parts = parts
            .iter()
            .map(|(points, colour)| (self.polygon(points), *colour))
            .collect::<Vec<_>>();
        self.canvas
            .paint_group(&parts, outline, width * self.density.factor);
    }

    fn shade(&mut self, clip: &[Pt], points: &[Pt], colour: Rgba) {
        let (shape, clip) = (self.polygon(points), self.polygon(clip));
        self.canvas.paint_clipped(&shape, &clip, colour);
    }

    fn face(&mut self, sprite: &Sprite, centre: Pt, flip: bool, palette: fn(char) -> Option<Rgba>) {
        let rows = self.density.rows(sprite);
        let flipped = rows
            .iter()
            .map(|row| {
                if flip {
                    row.chars().rev().collect::<String>()
                } else {
                    (*row).to_owned()
                }
            })
            .collect::<Vec<_>>();
        let rows = flipped.iter().map(String::as_str).collect::<Vec<_>>();
        let corner = self.density.corner(&rows, centre);
        self.canvas
            .stamp(&rows, &palette, corner, self.density.block, None);
    }

    /// Stamps an outlined mark centred on `centre`.
    fn mark(&mut self, rows: &[&str], centre: Pt) {
        let corner = self.density.corner(rows, centre);
        self.canvas.stamp(
            rows,
            &mark_palette,
            corner,
            self.density.block,
            Some(MARK_OUTLINE),
        );
    }
}

/// The creature facing the viewer, as runs on device pixels from its feet,
/// front to back, mirrored to face left when `mirror`; a question mark over
/// its head moves to the side it faces but still reads as one.
#[must_use]
pub fn draw(look: &Look, density: Density, mirror: bool) -> Vec<DeviceRun> {
    let mut painter = Painter::new(density);
    let pose = Pose::of(look);
    if look.shadow {
        let lift = -f64::from(look.shift[1]) / 10.0;
        let shrink = (1.0 - lift * 0.08).max(0.5);
        let width = 9.5
            * if look.legs == Legs::Tuck {
                f64::from(look.scale_x) / 1000.0
            } else {
                1.0
            };
        painter.fill(
            &ellipse([0.0, 0.3], [width * shrink, 1.6 * shrink], 0.0),
            SHADOW,
        );
    }
    let (left_angle, right_angle, left_bend, right_bend, stem_top, length) =
        front_leaves(look.leaves);
    let feet = feet(look.legs)
        .iter()
        .map(|(centre, radius, turn)| (pose.all(&ellipse(*centre, *radius, *turn)), FEET))
        .collect::<Vec<_>>();
    if !feet.is_empty() {
        painter.group(&feet, OUTLINE, 0.9);
    }
    let stem = pose.all(&bezier([0.0, -19.5], [0.2, -22.0], stem_top));
    painter.line(&stem, LEAF_OUTLINE, 2.6);
    painter.line(&stem, VEIN, 1.0);
    let outline = pose.all(&body());
    painter.group(&[(outline.clone(), BODY)], OUTLINE, 1.0);
    painter.shade(
        &outline,
        &pose.all(&ellipse([3.0, -1.5], [14.0, 6.5], 0.0)),
        SHADE,
    );
    painter.shade(
        &outline,
        &pose.all(&ellipse([-5.5, -16.0], [3.2, 2.0], -30.0)),
        HIGHLIGHT,
    );
    let leaves = [(left_angle, left_bend), (right_angle, right_bend)];
    let blades = leaves
        .iter()
        .map(|(angle, bend)| {
            (
                pose.all(&leaf(stem_top, *angle, length, 4.6, *bend, None)),
                LEAF,
            )
        })
        .collect::<Vec<_>>();
    painter.group(&blades, LEAF_OUTLINE, 0.9);
    for (angle, bend) in leaves {
        painter.line(
            &pose.all(&leaf(stem_top, angle, length, 4.6, bend, Some(0.7))),
            VEIN,
            0.6,
        );
    }
    let gaze = [
        f64::from(look.gaze[0]) / 10.0,
        f64::from(look.gaze[1]) / 10.0,
    ];
    for x in [-7.8, 7.8] {
        let at = pose.apply([x + gaze[0], -6.9 + gaze[1]]);
        painter.face(&sprites::CHEEK, at, false, cheek_palette);
    }
    for (side, x) in [(false, -4.7), (true, 4.7)] {
        let at = pose.apply([x + gaze[0], -10.2 + gaze[1]]);
        let at = [at[0], at[1] + eye_drop(look.eyes)];
        // Expressions drawn for the left eye are mirrored for the right.
        let mirrored = side && matches!(look.eyes, Eyes::Wince | Eyes::Determined);
        painter.face(eye_sprite(look.eyes), at, mirrored, face_palette);
    }
    if let Some(mouth) = mouth_sprite(look.mouth) {
        let at = pose.apply([gaze[0], -5.9 + gaze[1]]);
        painter.face(mouth, at, false, face_palette);
    }
    for (centre, radius, turn) in arms(look.arms) {
        painter.group(
            &[(pose.all(&ellipse(*centre, *radius, *turn)), BODY)],
            OUTLINE,
            0.9,
        );
    }
    match look.mark {
        Mark::Dust => {
            for (x, y, radius) in [(-14.5, -1.2, 1.9), (-18.5, -2.6, 1.4), (-21.5, -1.0, 1.0)] {
                painter.fill(&ellipse([x, y], [radius, radius * 0.85], 0.0), DUST);
            }
        }
        // Drawn below, never mirrored.
        Mark::Question => {}
        Mark::Squish => squish(&mut painter, -3.0),
        Mark::None => {}
    }
    let creature = painter.canvas.runs(mirror);
    if look.mark != Mark::Question {
        return creature;
    }
    // A question mark is a sign to be read, so it is never mirrored with the
    // creature: it stands upright above its head on the side it faces, in
    // front of everything else.
    let top = pose.apply([0.0, -27.0]);
    let beside = top[0] + 9.0;
    let mut sign = Painter::new(density);
    sign.mark(
        sprites::QUESTION,
        [if mirror { -beside } else { beside }, top[1] - 3.0],
    );
    let mut runs = sign.canvas.runs(false);
    runs.extend(creature);
    runs
}

fn squish(painter: &mut Painter, y: f64) {
    for side in [-1.0, 1.0] {
        painter.line(&[[side * 14.5, y], [side * 17.0, y - 1.0]], SQUISH, 0.7);
        painter.line(
            &[[side * 14.0, y + 2.4], [side * 16.8, y + 2.4]],
            SQUISH,
            0.7,
        );
    }
}

/// Creature from the side facing right, bottom at origin, astride an edge.
/// Returns device-pixel runs (behind_pointer_far_foot, in_front_everything_else).
#[must_use]
pub fn draw_side(look: &Look, density: Density) -> (Vec<DeviceRun>, Vec<DeviceRun>) {
    let pose = Pose::of(look);
    let (near_angle, far_angle, near_bend, far_bend, length) = side_leaves(look.leaves);
    let ((near_foot, near_turn), (far_foot, far_turn)) = side_feet(look.legs);
    let mut behind = Painter::new(density);
    behind.group(
        &[(pose.all(&ellipse(far_foot, [3.0, 1.8], far_turn)), FAR_FOOT)],
        OUTLINE,
        0.9,
    );
    let mut front = Painter::new(density);
    let stem_top = [0.6, -24.0];
    front.group(
        &[(
            pose.all(&leaf(
                stem_top,
                far_angle,
                length * 0.9,
                4.2,
                far_bend,
                None,
            )),
            FAR_LEAF,
        )],
        LEAF_OUTLINE,
        0.9,
    );
    let stem = pose.all(&bezier([0.0, -19.5], [0.4, -22.0], stem_top));
    front.line(&stem, LEAF_OUTLINE, 2.6);
    front.line(&stem, VEIN, 1.0);
    let outline = pose.all(&body());
    front.group(&[(outline.clone(), BODY)], OUTLINE, 1.0);
    front.shade(
        &outline,
        &pose.all(&ellipse([-3.0, -1.0], [14.0, 6.0], 0.0)),
        SHADE,
    );
    front.shade(
        &outline,
        &pose.all(&ellipse([-4.5, -16.0], [3.4, 2.0], -25.0)),
        HIGHLIGHT,
    );
    front.group(
        &[(
            pose.all(&leaf(stem_top, near_angle, length, 4.6, near_bend, None)),
            LEAF,
        )],
        LEAF_OUTLINE,
        0.9,
    );
    front.line(
        &pose.all(&leaf(
            stem_top,
            near_angle,
            length,
            4.6,
            near_bend,
            Some(0.7),
        )),
        VEIN,
        0.6,
    );
    let gaze = [
        f64::from(look.gaze[0]) / 10.0,
        f64::from(look.gaze[1]) / 10.0,
    ];
    front.face(
        &sprites::CHEEK,
        pose.apply([5.6 + gaze[0], -6.6 + gaze[1]]),
        false,
        cheek_palette,
    );
    let eye = pose.apply([4.9 + gaze[0], -10.4 + gaze[1]]);
    front.face(
        eye_sprite(look.eyes),
        [eye[0], eye[1] + eye_drop(look.eyes)],
        matches!(look.eyes, Eyes::Wince | Eyes::Determined),
        face_palette,
    );
    if let Some(mouth) = mouth_sprite(look.mouth) {
        front.face(
            mouth,
            pose.apply([9.2 + gaze[0] * 0.5, -6.4 + gaze[1] * 0.5]),
            false,
            face_palette,
        );
    }
    front.group(
        &[(pose.all(&ellipse(near_foot, [3.0, 1.9], near_turn)), FEET)],
        OUTLINE,
        0.9,
    );
    for (centre, radius, turn) in arms(look.arms) {
        front.group(
            &[(pose.all(&ellipse(*centre, *radius, *turn)), ARM_SIDE)],
            OUTLINE,
            0.9,
        );
    }
    if look.mark == Mark::Squish {
        squish(&mut front, -9.0);
    }
    (behind.canvas.runs(false), front.canvas.runs(false))
}

/// A sleep letter of `size` (0 smallest to 2 largest) centred on `centre`,
/// in the creature's logical pixels.
#[must_use]
pub fn draw_sleep_letter(size: u8, centre: Pt, density: Density) -> Vec<DeviceRun> {
    let rows = match size {
        0 => sprites::Z_SMALL,
        1 => sprites::Z_MEDIUM,
        _ => sprites::Z_LARGE,
    };
    mark(rows, centre, density)
}

#[must_use]
pub fn draw_star(centre: Pt, density: Density) -> Vec<DeviceRun> {
    mark(sprites::STAR, centre, density)
}

/// A comet spark centred on `centre`, or, when `small`, one of the dots a
/// caught spark bursts into.
#[must_use]
pub fn draw_spark(centre: Pt, small: bool, density: Density) -> Vec<DeviceRun> {
    mark(
        if small { sprites::DOT } else { sprites::SPARK },
        centre,
        density,
    )
}

#[must_use]
pub fn draw_dust(centre: Pt, radius: f64, alpha: u8, density: Density) -> Vec<DeviceRun> {
    let mut painter = Painter::reaching(density, MARK_REACH);
    let mut colour = DUST;
    colour[3] = alpha;
    painter.fill(&ellipse(centre, [radius, radius * 0.85], 0.0), colour);
    painter.canvas.runs(false)
}

fn mark(rows: &[&str], centre: Pt, density: Density) -> Vec<DeviceRun> {
    let mut painter = Painter::reaching(density, MARK_REACH);
    painter.mark(rows, centre);
    painter.canvas.runs(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(runs: &[DeviceRun], x: i32, y: i32) -> [u8; 4] {
        runs.iter()
            .find(|run| run.y == y && (run.x..run.x + run.width).contains(&x))
            .map_or([0; 4], |run| run.rgba)
    }

    #[test]
    fn each_density_takes_the_nearest_crisp_sprite_set() {
        let pick = |size, scale| {
            let density = Density::of(size, scale);
            (density.large, density.block)
        };
        assert_eq!(pick(100, 100), (false, 1));
        assert_eq!(pick(150, 100), (true, 1));
        assert_eq!(pick(100, 125), (false, 1));
        assert_eq!(pick(100, 150), (true, 1));
        assert_eq!(pick(100, 200), (false, 2));
        assert_eq!(pick(150, 200), (true, 2));
        assert_eq!(pick(100, 300), (true, 2));
    }

    /// At its real size the creature is 26 pixels wide and its eyes are the
    /// hand-placed 5x6 sprites, ink and a pure white 2x2 highlight on whole
    /// pixels.
    #[test]
    fn the_real_size_creature_has_crisp_hand_placed_eyes() {
        let density = Density::of(100, 100);
        let mut look = Look::neutral();
        look.shadow = false;
        let runs = draw(&look, density, false);
        let left = runs.iter().map(|run| run.x).min().unwrap();
        let right = runs.iter().map(|run| run.x + run.width).max().unwrap();
        // The body is 26 pixels wide, its little arms reach out to 30.
        assert!((28..=31).contains(&(right - left)), "{left}..{right}");
        let top = runs.iter().map(|run| run.y).min().unwrap();
        let bottom = runs.iter().map(|run| run.y + 1).max().unwrap();
        assert!((30..=34).contains(&(bottom - top)), "{top}..{bottom}");
        let corner = density.corner(sprites::EYE_NEUTRAL.small, [-4.7, -10.2]);
        let at = |column: i32, row: i32| pixel(&runs, corner[0] + column, corner[1] + row);
        for (column, row) in [(1, 1), (2, 1), (1, 2), (2, 2)] {
            assert_eq!(at(column, row), [255, 255, 255, 255]);
        }
        assert_eq!(at(3, 3), [36, 24, 46, 255]);
    }

    #[test]
    fn a_double_density_display_doubles_every_eye_pixel() {
        let density = Density::of(100, 200);
        let runs = draw(&Look::neutral(), density, false);
        let corner = density.corner(sprites::EYE_NEUTRAL.small, [-4.7, -10.2]);
        for row in 2..6 {
            for column in 2..6 {
                assert_eq!(
                    pixel(&runs, corner[0] + column, corner[1] + row),
                    [255, 255, 255, 255]
                );
            }
        }
    }

    #[test]
    fn a_mirrored_creature_is_the_drawing_turned_about_its_feet() {
        let density = Density::of(100, 100);
        let look = Look::chase();
        let right = draw(&look, density, false);
        let left = draw(&look, density, true);
        for run in &right {
            for x in run.x..run.x + run.width {
                assert_eq!(pixel(&left, -x - 1, run.y), run.rgba);
            }
        }
    }

    #[test]
    fn a_left_facing_curious_creature_shows_an_unmirrored_question_mark() {
        for scale in [100, 200] {
            let density = Density::of(100, scale);
            let look = Look::curious();
            // The question mark's white, above the eyes' white highlights.
            let sign = |runs: &[DeviceRun]| {
                let above = (-22.0 * density.factor) as i32;
                let mut pixels = runs
                    .iter()
                    .filter(|run| run.rgba == WHITE && run.y < above)
                    .flat_map(|run| (run.x..run.x + run.width).map(move |x| (x, run.y)))
                    .collect::<Vec<_>>();
                pixels.sort_unstable();
                pixels
            };
            let right = sign(&draw(&look, density, false));
            let left = sign(&draw(&look, density, true));
            assert!(right.len() > 4, "no question mark facing right");
            assert_eq!(right.len(), left.len());
            let shift = left[0].0 - right[0].0;
            assert!(shift < 0, "the question mark did not move to the left");
            assert_eq!(
                left,
                right
                    .iter()
                    .map(|(x, y)| (x + shift, *y))
                    .collect::<Vec<_>>(),
                "facing left, the question mark at {scale} % is mirrored"
            );
            assert!(
                left.iter().all(|(x, _)| *x < 0),
                "facing left, the question mark is not on the side it faces"
            );
        }
    }

    /// From the side, only the far foot lies behind the pointer, below the
    /// seat, and the face looks right.
    #[test]
    fn sitting_puts_only_the_far_foot_behind_the_pointer() {
        let (behind, front) = draw_side(&Look::sit(), Density::of(100, 100));
        assert!(!behind.is_empty() && !front.is_empty());
        assert!(behind.iter().all(|run| run.y >= -4 && run.y <= 5));
        let ink = front
            .iter()
            .filter(|run| run.rgba == [36, 24, 46, 255])
            .collect::<Vec<_>>();
        assert!(ink.iter().all(|run| run.x >= 0), "the face looks right");
    }
}

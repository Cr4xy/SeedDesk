//! Stateless window-deformer library sampling a `Lattice` at progress 0 (far end) to 1 (drawn/flat)
//! for the broker (`Deformation`). Unknown deformers bend nothing and unknown parameters are
//! ignored for forward theme compatibility.

mod concertina;
#[cfg(test)]
mod concertina_tests;
pub use concertina::ContactSide;

mod fabric;
#[cfg(test)]
mod fabric_tests;
pub use fabric::Sheet;

use serde::de::{self, Deserializer};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::f32::consts::PI;

pub const PARAMETER_SLOTS: usize = 6;

/// The most control points a lattice holds along either side, as the
/// broker allows.
pub const MAX_SIDE: u8 = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Genie,
    Fold,
    PaperPlane,
    Crumple,
    Curl,
    Flip,
    Swing,
    Jelly,
    Ripple,
    Twist,
    Flag,
    CathedralArch,
    RoseVault,
    LancetFunnel,
    /// A deformer this build does not know, which bends nothing.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parameter {
    pub name: &'static str,
    pub least: f32,
    pub most: f32,
    pub default: f32,
    pub whole: bool,
}

const fn number(name: &'static str, least: f32, most: f32, default: f32) -> Parameter {
    Parameter {
        name,
        least,
        most,
        default,
        whole: false,
    }
}

const fn whole(name: &'static str, least: f32, most: f32, default: f32) -> Parameter {
    Parameter {
        name,
        least,
        most,
        default,
        whole: true,
    }
}

/// How far a deformer that turns a window in perspective stands its eye
/// from it, in the window's longer side; and how strongly it shades it.
const DEPTH: Parameter = number("depth", 0.8, 6.0, 2.5);
const SHADE: Parameter = number("shade", -1.0, 1.0, 0.4);

const GENIE: &[Parameter] = &[
    // How far behind the side nearest the button the far side follows, as
    // a share of the whole way.
    number("lag", 0.0, 2.0, 0.8),
    // How wide the window is as it enters the button, as a share of its own
    // width.
    number("pinch", 0.02, 0.5, 0.08),
];
const FOLD: &[Parameter] = &[
    whole("folds", 2.0, 6.0, 3.0),
    // The edge the panels close onto: 0 the top, 1 the bottom.
    whole("toward", 0.0, 1.0, 0.0),
    DEPTH,
    SHADE,
];
const PAPER_PLANE: &[Parameter] = &[
    // Share of the path to the button the plane flies itself; 0 lets the minimise transition carry
    // it while it only folds and aims.
    number("flight", 0.0, 1.0, 1.0),
    // How high the plane's flight arcs, as a share of how far it flies.
    number("lift", 0.0, 1.0, 0.35),
    // How large the plane is as it reaches the button, as a share of the
    // window: 1 where the minimise already shrinks it.
    number("arrive", 0.02, 1.0, 0.08),
    SHADE,
];
const CRUMPLE: &[Parameter] = &[
    // How large the ball is, as a share of the window.
    number("ball", 0.05, 0.8, 0.22),
    number("creases", 0.0, 1.0, 0.6),
    SHADE,
];
const CURL: &[Parameter] = &[
    // Where it peels from: 0 the bottom right corner, 1 the bottom left, 2
    // the top right, 3 the top left; 4 the bottom edge, 5 the top, 6 the
    // left, 7 the right.
    whole("from", 0.0, 7.0, 0.0),
    // How tight the curl is, as a share of the window's diagonal.
    number("radius", 0.02, 0.3, 0.1),
    DEPTH,
    SHADE,
];
const FLIP: &[Parameter] = &[
    // How far it stands turned at the far end, in degrees.
    number("angle", -180.0, 180.0, 90.0),
    // The line it turns about: 0 upright, turning it side to side; 1 level,
    // tipping it top over bottom.
    whole("axis", 0.0, 1.0, 0.0),
    DEPTH,
    SHADE,
];
const SWING: &[Parameter] = &[
    number("angle", -120.0, 120.0, 70.0),
    // The edge it swings on: 0 the top, 1 the bottom, 2 the left, 3 the
    // right.
    whole("hinge", 0.0, 3.0, 1.0),
    DEPTH,
    SHADE,
];
const JELLY: &[Parameter] = &[
    // How far it squashes down at the far end, as a share of its height.
    number("squash", 0.0, 0.6, 0.3),
    // How far its middle bulges out as it squashes, as a share of its
    // width.
    number("bulge", 0.0, 0.6, 0.2),
    number("wobbles", 0.5, 6.0, 2.5),
    // What stays put: 0 its bottom edge, 1 its top edge, 2 its middle.
    whole("anchor", 0.0, 2.0, 0.0),
];
const RIPPLE: &[Parameter] = &[
    number("waves", 1.0, 8.0, 3.0),
    // How far the rings move it, in logical pixels.
    number("amplitude", 0.0, 48.0, 14.0),
    SHADE,
];
const TWIST: &[Parameter] = &[
    // How many whole turns its middle swirls through at the far end.
    number("turns", -2.0, 2.0, 0.75),
    number("shrink", 0.0, 1.0, 0.6),
];
const FLAG: &[Parameter] = &[
    number("waves", 0.5, 4.0, 1.5),
    // How far the waves move it, in logical pixels.
    number("amplitude", 0.0, 64.0, 24.0),
    // The edge held still, as on a pole: 0 the left, 1 the right, 2 the
    // top, 3 the bottom.
    whole("pole", 0.0, 3.0, 0.0),
    SHADE,
];
const CATHEDRAL_ARCH: &[Parameter] = &[
    // How high the pointed Gothic lancet crown lifts, as a share of height.
    number("crown", 0.0, 0.45, 0.24),
    number("taper", 0.0, 0.65, 0.36),
    number("vault", 0.0, 0.6, 0.24),
    DEPTH,
    SHADE,
];
const ROSE_VAULT: &[Parameter] = &[
    number("dome", 0.0, 0.55, 0.26),
    number("pinch", 0.0, 0.65, 0.34),
    number("ribs", 0.0, 0.40, 0.16),
    DEPTH,
    SHADE,
];
const LANCET_FUNNEL: &[Parameter] = &[
    number("lag", 0.0, 2.0, 0.78),
    number("pinch", 0.02, 0.5, 0.08),
    number("spire", 0.0, 0.6, 0.28),
    DEPTH,
    SHADE,
];

impl Kind {
    /// Every deformer, in the order a person reads them.
    pub const ALL: [Self; 14] = [
        Self::Genie,
        Self::Fold,
        Self::PaperPlane,
        Self::Crumple,
        Self::Curl,
        Self::Flip,
        Self::Swing,
        Self::Jelly,
        Self::Ripple,
        Self::Twist,
        Self::Flag,
        Self::CathedralArch,
        Self::RoseVault,
        Self::LancetFunnel,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Genie => "genie",
            Self::Fold => "fold",
            Self::PaperPlane => "paper_plane",
            Self::Crumple => "crumple",
            Self::Curl => "curl",
            Self::Flip => "flip",
            Self::Swing => "swing",
            Self::Jelly => "jelly",
            Self::Ripple => "ripple",
            Self::Twist => "twist",
            Self::Flag => "flag",
            Self::CathedralArch => "cathedral_arch",
            Self::RoseVault => "rose_vault",
            Self::LancetFunnel => "lancet_funnel",
            Self::Unknown => "unknown",
        }
    }

    #[must_use]
    pub fn named(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|kind| kind.name() == name)
            .unwrap_or(Self::Unknown)
    }

    #[must_use]
    pub const fn parameters(self) -> &'static [Parameter] {
        match self {
            Self::Genie => GENIE,
            Self::Fold => FOLD,
            Self::PaperPlane => PAPER_PLANE,
            Self::Crumple => CRUMPLE,
            Self::Curl => CURL,
            Self::Flip => FLIP,
            Self::Swing => SWING,
            Self::Jelly => JELLY,
            Self::Ripple => RIPPLE,
            Self::Twist => TWIST,
            Self::Flag => FLAG,
            Self::CathedralArch => CATHEDRAL_ARCH,
            Self::RoseVault => ROSE_VAULT,
            Self::LancetFunnel => LANCET_FUNNEL,
            Self::Unknown => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Deform {
    pub kind: Kind,
    /// The parameters in packing order, every slot past the last zero.
    pub values: [f32; PARAMETER_SLOTS],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Context {
    /// The window and its title bar, in logical pixels.
    pub size: [f32; 2],
    /// Where it is bent toward, relative to its middle, in logical pixels:
    /// its button on the bar while it is minimised; nothing otherwise.
    pub toward: Option<[f32; 2]>,
    /// What tells one window's creases from another's.
    pub seed: u64,
}

/// A deformer's control points: `columns` across and `rows` down, laid
/// evenly over the window from its top left, row by row, each moved by its
/// offset in logical pixels and shaded from -1, white, to 1, black.
#[derive(Clone, Debug, PartialEq)]
pub struct Lattice {
    pub columns: u8,
    pub rows: u8,
    /// Whether the bend passes smoothly through the points or runs straight
    /// between them, keeping a crease on each of the lattice's lines.
    pub smooth: bool,
    pub offsets: Vec<[f32; 2]>,
    pub shade: Vec<f32>,
}

impl Lattice {
    #[must_use]
    pub fn is_flat(&self) -> bool {
        self.offsets.iter().all(|offset| *offset == [0.0, 0.0])
            && self.shade.iter().all(|shade| *shade == 0.0)
    }

    /// A lattice `columns` by `rows` over a window `size` large, each point
    /// at `(across, down)`, both 0 to 1, put where `place` says and shaded
    /// as it says.
    fn of(
        columns: u8,
        rows: u8,
        smooth: bool,
        size: [f32; 2],
        place: impl Fn(f32, f32) -> ([f32; 2], f32),
    ) -> Self {
        let mut offsets = Vec::with_capacity(usize::from(columns) * usize::from(rows));
        let mut shade = Vec::with_capacity(offsets.capacity());
        for row in 0..rows {
            for column in 0..columns {
                let across = f32::from(column) / f32::from(columns - 1);
                let down = f32::from(row) / f32::from(rows - 1);
                let (at, shaded) = place(across, down);
                let offset = [at[0] - across * size[0], at[1] - down * size[1]];
                offsets.push(if offset.iter().all(|value| value.is_finite()) {
                    offset
                } else {
                    [0.0, 0.0]
                });
                shade.push(if shaded.is_finite() {
                    shaded.clamp(-1.0, 1.0)
                } else {
                    0.0
                });
            }
        }
        Self {
            columns,
            rows,
            smooth,
            offsets,
            shade,
        }
    }

    #[must_use]
    pub fn flat() -> Self {
        Self {
            columns: 2,
            rows: 2,
            smooth: false,
            offsets: vec![[0.0, 0.0]; 4],
            shade: vec![0.0; 4],
        }
    }
}

impl Deform {
    #[must_use]
    pub fn of(kind: Kind) -> Self {
        let mut values = [0.0; PARAMETER_SLOTS];
        for (slot, parameter) in kind.parameters().iter().enumerate() {
            values[slot] = parameter.default;
        }
        Self { kind, values }
    }

    /// The deformer with the parameters a theme `written`, each within its
    /// bounds; one left out takes its default and one it does not take is
    /// passed over ([`Self::unknown_parameters`] names them).
    pub fn new(kind: Kind, written: &BTreeMap<String, f32>) -> Result<Self, String> {
        let mut deform = Self::of(kind);
        let name = kind.name();
        for (slot, parameter) in kind.parameters().iter().enumerate() {
            let Some(value) = written.get(parameter.name).copied() else {
                continue;
            };
            if !value.is_finite() || !(parameter.least..=parameter.most).contains(&value) {
                return Err(format!(
                    "its {name} deformer's {} is {value}, outside {} to {}",
                    parameter.name, parameter.least, parameter.most
                ));
            }
            if parameter.whole && value.fract() != 0.0 {
                return Err(format!(
                    "its {name} deformer's {} is {value}, where a whole number is needed",
                    parameter.name
                ));
            }
            deform.values[slot] = value;
        }
        Ok(deform)
    }

    #[must_use]
    pub fn value(&self, name: &str) -> Option<f32> {
        self.kind
            .parameters()
            .iter()
            .position(|parameter| parameter.name == name)
            .map(|slot| self.values[slot])
    }

    fn get(&self, name: &str) -> f32 {
        self.value(name).unwrap_or(0.0)
    }

    #[must_use]
    pub fn written(&self) -> BTreeMap<String, f32> {
        self.kind
            .parameters()
            .iter()
            .zip(self.values)
            .map(|(parameter, value)| (parameter.name.to_owned(), value))
            .collect()
    }

    #[must_use]
    pub fn bends(&self) -> bool {
        self.kind != Kind::Unknown
    }

    /// The lattice it bends a window to, `shown` of the way from its far
    /// end, 0, to the window as drawn, 1, where it stands flat. A curve that
    /// overshoots carries it a little past either end.
    #[must_use]
    pub fn lattice(&self, shown: f32, context: &Context) -> Lattice {
        let shown = if shown.is_finite() {
            shown.clamp(-0.5, 1.5)
        } else {
            1.0
        };
        let size = context.size.map(|side| side.max(1.0));
        let away = (1.0 - shown).clamp(0.0, 1.0);
        let mut lattice = match self.kind {
            Kind::Genie => genie(self, away, size, context.toward),
            Kind::Fold => fold(self, away, size),
            Kind::PaperPlane => paper_plane(self, away, size, context.toward),
            Kind::Crumple => crumple(self, away, size, context.seed),
            Kind::Curl => curl(self, away, size),
            Kind::Flip => flip(self, away, size),
            Kind::Swing => swing(self, away, size),
            Kind::Jelly => jelly(self, 1.0 - shown, size),
            Kind::Ripple => ripple(self, away, size),
            Kind::Twist => twist(self, away, size),
            Kind::Flag => flag(self, away, size),
            Kind::CathedralArch => cathedral_arch(self, away, size),
            Kind::RoseVault => rose_vault(self, away, size),
            Kind::LancetFunnel => lancet_funnel(self, away, size, context.toward),
            Kind::Unknown => Lattice::flat(),
        };
        // As drawn, every deformer stands exactly flat, on the same points
        // it bends on its way.
        if away == 0.0 && self.kind != Kind::Jelly {
            lattice.offsets.fill([0.0, 0.0]);
            lattice.shade.fill(0.0);
        }
        lattice
    }

    #[must_use]
    pub fn unknown_parameters(kind: Kind, written: &BTreeMap<String, f32>) -> Vec<String> {
        written
            .keys()
            .filter(|key| !kind.parameters().iter().any(|known| known.name == *key))
            .cloned()
            .collect()
    }
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

/// A point `point` of a window `size` large, given in logical pixels from
/// its top left with `z` away from the eye, as an eye `depth` window sides
/// in front of its middle sees it.
fn project(point: [f32; 3], size: [f32; 2], depth: f32) -> [f32; 2] {
    let eye = depth * size[0].max(size[1]);
    let scale = eye / (eye + point[2]).max(eye * 0.05);
    let middle = [size[0] / 2.0, size[1] / 2.0];
    [
        middle[0] + (point[0] - middle[0]) * scale,
        middle[1] + (point[1] - middle[1]) * scale,
    ]
}

/// A number from 0 to 1 for `index` of the window `seed`, the same every
/// time it is asked.
fn hash(seed: u64, index: u64) -> f32 {
    let mut x = seed ^ index.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    (x >> 40) as f32 / (1u64 << 24) as f32
}

fn genie(deform: &Deform, away: f32, size: [f32; 2], toward: Option<[f32; 2]>) -> Lattice {
    let lag = deform.get("lag");
    let pinch = deform.get("pinch");
    let toward = toward.unwrap_or([0.0, size[1]]);
    let target = [size[0] / 2.0 + toward[0], size[1] / 2.0 + toward[1]];
    let upright = toward[1].abs() >= toward[0].abs();
    let (columns, rows) = if upright { (5, 9) } else { (9, 5) };
    Lattice::of(columns, rows, true, size, |across, down| {
        let (along, side, length, breadth, aim_along, aim_side, ahead) = if upright {
            (
                down,
                across,
                size[1],
                size[0],
                target[1],
                target[0],
                toward[1] > 0.0,
            )
        } else {
            (
                across,
                down,
                size[0],
                size[1],
                target[0],
                target[1],
                toward[0] > 0.0,
            )
        };
        let behind = if ahead { 1.0 - along } else { along };
        let phase = (away * (1.0 + lag) - behind * lag).clamp(0.0, 1.0);
        let reach = smoothstep(phase);
        let narrow = smoothstep((phase * 1.4).min(1.0));
        let at_along = mix(along * length, aim_along, reach);
        let at_side = mix(
            side * breadth,
            aim_side + (side - 0.5) * breadth * pinch,
            narrow,
        );
        let at = if upright {
            [at_side, at_along]
        } else {
            [at_along, at_side]
        };
        (at, 0.15 * narrow)
    })
}

fn fold(deform: &Deform, away: f32, size: [f32; 2]) -> Lattice {
    let panels = deform.get("folds").round().clamp(2.0, 6.0) as u8;
    let upward = deform.get("toward") < 0.5;
    let depth = deform.get("depth");
    let shade = deform.get("shade");
    let angle = smoothstep(away) * PI / 2.0 * 0.97;
    let panel = size[1] / f32::from(panels);
    Lattice::of(3, panels + 1, false, size, |across, down| {
        let index = (down * f32::from(panels)).round();
        let from_edge = if upward {
            index
        } else {
            f32::from(panels) - index
        };
        let along = from_edge * panel * angle.cos();
        let ridge = (from_edge as u32) % 2 == 1;
        let z = if ridge { panel * angle.sin() } else { 0.0 };
        let y = if upward { along } else { size[1] - along };
        let at = project([across * size[0], y, z], size, depth);
        let shaded = if ridge { shade } else { -shade * 0.35 } * angle.sin();
        (at, shaded)
    })
}

fn paper_plane(deform: &Deform, away: f32, size: [f32; 2], toward: Option<[f32; 2]>) -> Lattice {
    let flight = deform.get("flight");
    let lift = deform.get("lift");
    let arrive = deform.get("arrive");
    let shade = deform.get("shade");
    let folded = smoothstep(away / 0.45);
    let flown = smoothstep((away - 0.45) / 0.55);
    let middle = [size[0] / 2.0, size[1] / 2.0];
    let toward = toward.unwrap_or([size[0] * 0.8, -size[1] * 1.2]);
    let heading = toward[0].atan2(-toward[1]);
    let toward = [toward[0] * flight, toward[1] * flight];
    let target = [middle[0] + toward[0], middle[1] + toward[1]];
    let turn = heading * smoothstep(flown * 1.6);
    let shrink = mix(1.0, arrive, flown);
    let arc = [
        middle[0] + (target[0] - middle[0]) / 2.0,
        middle[1] + (target[1] - middle[1]) / 2.0 - lift * (toward[0].hypot(toward[1])),
    ];
    let along = |from: f32, control: f32, to: f32| {
        let rest = 1.0 - flown;
        rest * rest * from + 2.0 * rest * flown * control + flown * flown * to
    };
    let centre = [
        along(middle[0], arc[0], target[0]),
        along(middle[1], arc[1], target[1]),
    ];
    Lattice::of(5, 5, false, size, |across, down| {
        let wing = 0.12 + 0.55 * down;
        let dart = [
            middle[0] + (across - 0.5) * size[0] * wing,
            middle[1] + (down - 0.5) * size[1] * 0.85,
        ];
        let shaped = [
            mix(across * size[0], dart[0], folded),
            mix(down * size[1], dart[1], folded),
        ];
        let relative = [
            (shaped[0] - middle[0]) * shrink,
            (shaped[1] - middle[1]) * shrink,
        ];
        let (sin, cos) = turn.sin_cos();
        let at = [
            centre[0] + relative[0] * cos - relative[1] * sin,
            centre[1] + relative[0] * sin + relative[1] * cos,
        ];
        let keel = if across < 0.5 {
            shade
        } else if across > 0.5 {
            -shade * 0.5
        } else {
            0.0
        };
        (at, keel * folded)
    })
}

fn crumple(deform: &Deform, away: f32, size: [f32; 2], seed: u64) -> Lattice {
    let ball = deform.get("ball");
    let creases = deform.get("creases");
    let shade = deform.get("shade");
    let crushed = smoothstep(away);
    let middle = [size[0] / 2.0, size[1] / 2.0];
    let squeeze = mix(1.0, ball, crushed);
    let reach = creases * size[0].min(size[1]) * 0.09 * crushed;
    Lattice::of(7, 7, false, size, |across, down| {
        let point = (down * 6.0).round() as u64 * 7 + (across * 6.0).round() as u64;
        let edge = across == 0.0 || across == 1.0 || down == 0.0 || down == 1.0;
        let angle = hash(seed, point * 3) * 2.0 * PI;
        // The edge creases less than the inside, so the ball keeps a rim.
        let jolt = reach * (0.4 + 0.6 * hash(seed, point * 3 + 1)) * if edge { 0.5 } else { 1.0 };
        let at = [
            middle[0] + (across * size[0] - middle[0]) * squeeze + angle.cos() * jolt,
            middle[1] + (down * size[1] - middle[1]) * squeeze + angle.sin() * jolt,
        ];
        let facet = (hash(seed, point * 3 + 2) * 2.0 - 1.0) * shade * crushed;
        (at, facet)
    })
}

fn curl(deform: &Deform, away: f32, size: [f32; 2]) -> Lattice {
    let from = deform.get("from").round() as u8;
    let diagonal = size[0].hypot(size[1]);
    let radius = deform.get("radius") * diagonal;
    let depth = deform.get("depth");
    let shade = deform.get("shade");
    let (start, direction) = match from {
        0 => ([size[0], size[1]], [-size[0], -size[1]]),
        1 => ([0.0, size[1]], [size[0], -size[1]]),
        2 => ([size[0], 0.0], [-size[0], size[1]]),
        3 => ([0.0, 0.0], [size[0], size[1]]),
        4 => ([0.0, size[1]], [0.0, -1.0]),
        5 => ([0.0, 0.0], [0.0, 1.0]),
        6 => ([0.0, 0.0], [1.0, 0.0]),
        _ => ([size[0], 0.0], [-1.0, 0.0]),
    };
    let norm = direction[0].hypot(direction[1]).max(f32::EPSILON);
    let direction = [direction[0] / norm, direction[1] / norm];
    let span = [
        [0.0, 0.0],
        [size[0], 0.0],
        [0.0, size[1]],
        [size[0], size[1]],
    ]
    .iter()
    .map(|corner| (corner[0] - start[0]) * direction[0] + (corner[1] - start[1]) * direction[1])
    .fold(0.0_f32, f32::max);
    let line = smoothstep(away) * (span + PI * radius);
    Lattice::of(9, 9, true, size, |across, down| {
        let point = [across * size[0], down * size[1]];
        let along = (point[0] - start[0]) * direction[0] + (point[1] - start[1]) * direction[1];
        let behind = line - along;
        if behind <= 0.0 {
            return (point, 0.0);
        }
        let (moved, z, shaded) = if behind < PI * radius {
            let turn = behind / radius;
            (
                line - radius * turn.sin(),
                -radius * (1.0 - turn.cos()),
                if turn < PI / 2.0 {
                    shade * 0.6 * turn.sin()
                } else {
                    -shade * 0.5
                },
            )
        } else {
            (line + (behind - PI * radius), -2.0 * radius, -shade * 0.4)
        };
        let shift = moved - along;
        let at = project(
            [
                point[0] + direction[0] * shift,
                point[1] + direction[1] * shift,
                z,
            ],
            size,
            depth,
        );
        (at, shaded)
    })
}

/// A window turned by `angle` radians about a line through `pivot` (in
/// logical pixels from its top left) running up and down when `upright`,
/// side to side otherwise.
fn turned(
    angle: f32,
    upright: bool,
    pivot: [f32; 2],
    depth: f32,
    shade: f32,
    size: [f32; 2],
) -> Lattice {
    let (sin, cos) = angle.sin_cos();
    Lattice::of(7, 7, true, size, |across, down| {
        let point = [across * size[0], down * size[1]];
        let at = if upright {
            let from = point[0] - pivot[0];
            project([pivot[0] + from * cos, point[1], from * sin], size, depth)
        } else {
            let from = point[1] - pivot[1];
            project([point[0], pivot[1] + from * cos, from * sin], size, depth)
        };
        (at, shade * (1.0 - cos.abs()))
    })
}

fn flip(deform: &Deform, away: f32, size: [f32; 2]) -> Lattice {
    let angle = deform.get("angle").to_radians() * smoothstep(away);
    turned(
        angle,
        deform.get("axis") < 0.5,
        [size[0] / 2.0, size[1] / 2.0],
        deform.get("depth"),
        deform.get("shade"),
        size,
    )
}

fn swing(deform: &Deform, away: f32, size: [f32; 2]) -> Lattice {
    let angle = deform.get("angle").to_radians() * smoothstep(away);
    let hinge = deform.get("hinge").round() as u8;
    let (upright, pivot, sign) = match hinge {
        0 => (false, [0.0, 0.0], 1.0),
        1 => (false, [0.0, size[1]], -1.0),
        2 => (true, [0.0, 0.0], 1.0),
        _ => (true, [size[0], 0.0], -1.0),
    };
    turned(
        angle * sign,
        upright,
        pivot,
        deform.get("depth"),
        deform.get("shade"),
        size,
    )
}

fn jelly(deform: &Deform, away: f32, size: [f32; 2]) -> Lattice {
    let squash = deform.get("squash");
    let bulge = deform.get("bulge");
    let wobbles = deform.get("wobbles");
    let anchor = deform.get("anchor").round() as u8;
    let away = away.clamp(-0.5, 1.0);
    let swing = away.max(0.0) * (wobbles * PI * (1.0 - away)).cos() + away.min(0.0);
    Lattice::of(5, 5, true, size, |across, down| {
        let held = match anchor {
            0 => 1.0 - down,
            1 => down,
            _ => (down - 0.5) * 2.0,
        };
        let sign = if anchor == 1 { -1.0 } else { 1.0 };
        let y = down * size[1] + sign * held * size[1] * squash * swing;
        let x = across * size[0] + (across - 0.5) * size[0] * bulge * swing * (PI * down).sin();
        ([x, y], 0.0)
    })
}

fn ripple(deform: &Deform, away: f32, size: [f32; 2]) -> Lattice {
    let waves = deform.get("waves");
    let amplitude = deform.get("amplitude");
    let shade = deform.get("shade");
    let middle = [size[0] / 2.0, size[1] / 2.0];
    let reach = middle[0].hypot(middle[1]).max(1.0);
    Lattice::of(9, 9, true, size, |across, down| {
        let point = [across * size[0], down * size[1]];
        let from = [point[0] - middle[0], point[1] - middle[1]];
        let distance = from[0].hypot(from[1]);
        let out = if distance > 0.0 {
            [from[0] / distance, from[1] / distance]
        } else {
            [0.0, 0.0]
        };
        let phase = 2.0 * PI * (waves * distance / reach - (1.0 - away) * 2.0);
        let push = amplitude * away * phase.sin() * (1.0 - 0.5 * distance / reach);
        (
            [point[0] + out[0] * push, point[1] + out[1] * push],
            shade * away * phase.cos() * 0.6,
        )
    })
}

fn twist(deform: &Deform, away: f32, size: [f32; 2]) -> Lattice {
    let turns = deform.get("turns");
    let shrink = deform.get("shrink");
    let swirled = smoothstep(away);
    let middle = [size[0] / 2.0, size[1] / 2.0];
    let reach = middle[0].hypot(middle[1]).max(1.0);
    Lattice::of(9, 9, true, size, |across, down| {
        let from = [across * size[0] - middle[0], down * size[1] - middle[1]];
        let distance = from[0].hypot(from[1]);
        let inner = (1.0 - distance / reach).clamp(0.0, 1.0);
        let angle = turns * 2.0 * PI * swirled * (0.25 + 0.75 * inner * inner);
        let (sin, cos) = angle.sin_cos();
        let scale = 1.0 - shrink * swirled;
        (
            [
                middle[0] + (from[0] * cos - from[1] * sin) * scale,
                middle[1] + (from[0] * sin + from[1] * cos) * scale,
            ],
            0.0,
        )
    })
}

fn flag(deform: &Deform, away: f32, size: [f32; 2]) -> Lattice {
    let waves = deform.get("waves");
    let amplitude = deform.get("amplitude");
    let pole = deform.get("pole").round() as u8;
    let shade = deform.get("shade");
    let across_pole = pole < 2;
    let (columns, rows) = if across_pole { (9, 3) } else { (3, 9) };
    Lattice::of(columns, rows, true, size, |across, down| {
        let along = match pole {
            0 => across,
            1 => 1.0 - across,
            2 => down,
            _ => 1.0 - down,
        };
        let phase = 2.0 * PI * (waves * along - (1.0 - away) * 1.5);
        let lift = amplitude * away * phase.sin() * along;
        let point = [across * size[0], down * size[1]];
        let at = if across_pole {
            [point[0], point[1] + lift]
        } else {
            [point[0] + lift, point[1]]
        };
        (at, shade * away * phase.cos() * along * 0.6)
    })
}

fn cathedral_arch(deform: &Deform, away: f32, size: [f32; 2]) -> Lattice {
    let crown = deform.get("crown");
    let taper = deform.get("taper");
    let vault = deform.get("vault");
    let depth = deform.get("depth");
    let shade = deform.get("shade");
    let bend = smoothstep(away);
    let middle_x = size[0] * 0.5;
    let span = size[0].min(size[1]);
    Lattice::of(9, 7, true, size, |across, down| {
        let dist = ((across - 0.5) * 2.0).abs();
        let arch_zone = (1.0 - down).powf(1.35);
        let ogive = (1.0 - dist).powf(1.45);
        let lift = -crown * size[1] * bend * ogive * arch_zone
            + crown * 0.32 * size[1] * bend * dist * dist * arch_zone;
        let width_scale = 1.0 - taper * bend * arch_zone * (0.35 + 0.65 * dist);
        let x = middle_x + (across - 0.5) * size[0] * width_scale;
        let y = down * size[1] + lift;
        let rib_z = vault * span * bend * (dist * dist - 0.35) * (0.45 + 0.55 * arch_zone);
        let at = project([x, y, rib_z], size, depth);
        let shaded = shade * bend * (dist * dist * 0.85 - (1.0 - dist) * 0.38 * arch_zone);
        (at, shaded)
    })
}

fn rose_vault(deform: &Deform, away: f32, size: [f32; 2]) -> Lattice {
    let dome = deform.get("dome");
    let pinch = deform.get("pinch");
    let ribs = deform.get("ribs");
    let depth = deform.get("depth");
    let shade = deform.get("shade");
    let bend = smoothstep(away);
    let middle = [size[0] * 0.5, size[1] * 0.5];
    let span = size[0].min(size[1]);
    Lattice::of(9, 9, true, size, |across, down| {
        let u = (across - 0.5) * 2.0;
        let v = (down - 0.5) * 2.0;
        let r = u.hypot(v);
        let rn = (r / std::f32::consts::SQRT_2).clamp(0.0, 1.0);
        let corner_pull = u * u * v * v;
        let theta = if r > 1e-5 { v.atan2(u) } else { 0.0 };
        let petal = (4.0 * theta).cos();
        let radial_scale =
            1.0 - pinch * bend * (0.25 * rn + 0.75 * corner_pull) + ribs * 0.14 * bend * petal * rn;
        let x = middle[0] + (across * size[0] - middle[0]) * radial_scale;
        let y = middle[1] + (down * size[1] - middle[1]) * radial_scale;
        let dome_z = dome * span * bend * (rn * rn - 0.55 - ribs * 0.35 * petal * rn);
        let at = project([x, y, dome_z], size, depth);
        let shaded = shade * bend * (rn * rn * 0.90 - (1.0 - rn) * 0.42 - ribs * 0.55 * petal * rn);
        (at, shaded)
    })
}

fn lancet_funnel(deform: &Deform, away: f32, size: [f32; 2], toward: Option<[f32; 2]>) -> Lattice {
    let lag = deform.get("lag");
    let pinch = deform.get("pinch");
    let spire = deform.get("spire");
    let depth = deform.get("depth");
    let shade = deform.get("shade");
    let toward = toward.unwrap_or([0.0, size[1]]);
    let target = [size[0] / 2.0 + toward[0], size[1] / 2.0 + toward[1]];
    let upright = toward[1].abs() >= toward[0].abs();
    let (columns, rows) = if upright { (5, 9) } else { (9, 5) };
    Lattice::of(columns, rows, true, size, |across, down| {
        let (along, side, length, breadth, aim_along, aim_side, ahead) = if upright {
            (
                down,
                across,
                size[1],
                size[0],
                target[1],
                target[0],
                toward[1] > 0.0,
            )
        } else {
            (
                across,
                down,
                size[0],
                size[1],
                target[0],
                target[1],
                toward[0] > 0.0,
            )
        };
        let centre_dist = ((side - 0.5) * 2.0).abs();
        let chevron = spire * centre_dist * centre_dist;
        let behind = (if ahead { 1.0 - along } else { along }) + chevron * 0.55;
        let phase = (away * (1.0 + (1.0 + spire * 0.55) * lag) - behind * lag).clamp(0.0, 1.0);
        let reach = smoothstep(phase);
        let narrow = smoothstep((phase * 1.45).min(1.0));
        let at_along = mix(along * length, aim_along, reach);
        let at_side = mix(
            side * breadth,
            aim_side + (side - 0.5) * breadth * pinch,
            narrow,
        );
        let raw = if upright {
            [at_side, at_along]
        } else {
            [at_along, at_side]
        };
        let rib_z = (centre_dist * centre_dist - 0.35) * breadth * 0.24 * narrow * (1.0 - reach);
        let at = project([raw[0], raw[1], rib_z], size, depth);
        let shaded =
            shade * narrow * (centre_dist * centre_dist * 0.75 - (1.0 - centre_dist) * 0.30);
        (at, shaded)
    })
}

impl Serialize for Deform {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("name", self.kind.name())?;
        map.serialize_entry("parameters", &self.written())?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for Deform {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File {
            name: String,
            #[serde(default)]
            parameters: BTreeMap<String, f32>,
        }
        let file = File::deserialize(deserializer)?;
        Self::new(Kind::named(&file.name), &file.parameters).map_err(de::Error::custom)
    }
}

#[cfg(test)]
#[path = "window_deform/tests.rs"]
mod tests;

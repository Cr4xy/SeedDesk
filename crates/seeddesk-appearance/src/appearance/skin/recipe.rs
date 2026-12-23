//! Declarative control skins: a theme writes down what a control is drawn with, and this evaluates
//! it through the same [`Painter`] every built-in skin draws with.
//!
//! The vocabulary is geometry, colour arithmetic, repetition, conditions and the live readings a
//! title bar has. Everything a recipe can ask for is bounded twice: [`SkinRecipe::validate`]
//! refuses one written past the limits, and the evaluation itself stops at [`MAX_CALLS`], at
//! [`MAX_TILED`] marks of a pattern and at what its painter would spend on pixels, so no theme can
//! stall a paint.
//!
//! A control stays usable whatever its recipe says. A recipe that draws nothing leaves the standard
//! skin standing, and the ground a press lands on and the outline of keyboard focus are always
//! there. A frame's art never reaches into what the frame surrounds, a title bar's leaves its
//! buttons alone but for a thin strip along the top and the foot, and a veil or curtain always
//! covers all it was asked to. High contrast, a [`TrustedSurface`](super::super::TrustedSurface) and the passphrase
//! field never evaluate one ([`Kind::recipe`]).

use super::super::motion::blend;
use super::super::theme::{Color, FaceRole, Theme};
use super::super::{metric, reduced_motion, text_pixels, text_size};
use super::windows::{readout_code, readout_code_width, readout_style, scattered, READOUT_BUSY};
use super::{Align, Area, Bevel, Corner, Corners, Edge, Family, Fill, Glow, Icon, Kind, Look};
use super::{Painter, Part, Point, Shaped, State, Text, TitleLive, MAX_TITLE_ACTIVITY};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::cell::Cell;
use std::collections::BTreeMap;

pub const MAX_RECIPES: usize = 64;
/// Operations in one recipe, those inside its repetitions included.
pub const MAX_OPS: usize = 64;
/// Cells one repetition lays out.
pub const MAX_REPEAT: u32 = 64;
/// How deep repetitions stand inside one another: two make a lattice.
pub const MAX_REPEAT_DEPTH: usize = 2;
/// How deep repetitions and groups stand inside one another together.
pub const MAX_NESTING: usize = 4;
/// Lengths one length is made of.
pub const MAX_LENGTH_PARTS: usize = 8;
/// Marks in one tile of a pattern.
pub const MAX_TILE_MARKS: usize = 8;
/// Marks of all a control's patterns together, on the largest display. They are plain fills and
/// counted apart from [`MAX_CALLS`]; a pattern that would need more has its tiles drawn apart.
pub const MAX_TILED: u32 = 4096;
/// The smallest tile, in logical pixels.
pub const MIN_TILE: f32 = 2.0;
/// Corners of one line or polygon.
pub const MAX_POINTS: usize = 64;
/// Painter calls one control is drawn with; a shaped box and a sloped outline count for two, a
/// shadow for more.
pub const MAX_CALLS: u32 = 256;
/// Conditions one operation lists.
pub const MAX_CONDITIONS: usize = 8;
/// References, mixes and literals one colour is made of.
pub const MAX_COLOR_PARTS: usize = 24;
/// Every recipe of a theme together, written down. Keeps a published theme well inside
/// [`MAX_PUBLISHED_BYTES`](super::super::theme::MAX_PUBLISHED_BYTES).
pub const MAX_RECIPE_BYTES: usize = 1024 * 1024;

const MAX_EVALUATED: u32 = 1024;
/// Lengths worked out for one control, whether or not anything is drawn by them.
const MAX_MEASURED: u32 = 16_384;
const MAX_LENGTH: f32 = 4096.0;
const MAX_SHARE: f32 = 8.0;
const MAX_BLEED: f32 = 64.0;
/// Kept back for the standard skin, the ground and the keyboard outline, which are always drawn.
const RESERVED_CALLS: u32 = 32;
/// The same for a frame, which has no ground and takes no keyboard.
const RESERVED_FRAME_CALLS: u32 = 16;
const SHAPED_CALLS: u32 = 2;
const SOFT_CALLS: u32 = 8;
/// Device pixels of shaped boxes and shadows a small control may have worked out one by one. A
/// large one may have [`SHADED_LAYERS`] times its own.
const SHADED_PIXELS: f32 = 524_288.0;
const SHADED_LAYERS: f32 = 4.0;
/// Device pixels, times the sides measured from each, inside which slopes are smoothed.
const SLOPED_TESTS: f32 = 131_072.0;
/// Device pixels along all sloped sides together: what a scene holds a slope in as runs.
const SLOPED_RUNS: f32 = 2048.0;
/// Absorbs the single-precision error of a share that comes out whole.
const ROUNDING: f64 = 1e-3;
/// What a small control may lay down in patterns, and how many logical pixels of a large one make
/// up for one mark more.
const TILED_LEAST: u32 = 256;
const TILED_PIXELS: i64 = 64;
/// How far past a frame's outline its art may stand, always away from what the frame surrounds.
const FRAME_OVERHANG: f32 = 16.0;
/// How deep the strips along the top and the foot of a whole title bar are, which run over its
/// buttons as well. Never more than a quarter of the bar.
const TITLE_RIM: f32 = 4.0;
/// The least blur a ring's art may ask of the look's own shadow.
const MAX_RING_BLUR: f32 = 4.0;
/// The buttons at the end of a title bar, and how many times the size of the body face a badge on
/// it needs to say that a chat controls the window.
const TITLE_BUTTONS: i32 = 3;
const BADGE_WORDS: f32 = 3.0;
/// The most of a title bar a recipe keeps its window's name out of.
const MAX_RESERVED: f32 = 160.0;
/// How far a recipe may move what a control carries, and how far in it may draw the keyboard's
/// outline.
const MAX_CONTENT_OFFSET: i32 = 4;
const MAX_FOCUS_INSET: f32 = 8.0;
const MAX_ICON: f32 = 32.0;
/// What a pixel of an icon costs against [`SLOPED_TESTS`].
const ICON_TESTS: f32 = 4.0;
const MAX_JITTER_STEPS: u32 = 1024;
const MAX_SWEEP_STEPS: u32 = 12;
/// A shadow or blur taken from the control's own look.
const MAX_CAST: f32 = 256.0;

/// The recipes a theme draws its controls by, under each control kind's name. A kind without one,
/// or whose recipe a SeedDesk cannot read, is drawn by the standard skin.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SkinRecipes(#[serde(deserialize_with = "a_recipe_a_kind")] BTreeMap<String, SkinRecipe>);

impl SkinRecipes {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn with(mut self, kind: Kind, recipe: SkinRecipe) -> Self {
        self.0.insert(kind.name().to_owned(), recipe);
        self
    }

    #[must_use]
    pub fn get(&self, kind: Kind) -> Option<&SkinRecipe> {
        self.0.get(kind.name())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.0.len() > MAX_RECIPES {
            return Err(format!("it has more than {MAX_RECIPES} skin recipes"));
        }
        for (name, recipe) in &self.0 {
            let kind = Kind::named(name)
                .ok_or_else(|| format!("skin_recipes names no control called {name:?}"))?;
            if !kind.takes_recipes() {
                return Err(format!("{name} is always drawn by SeedDesk itself"));
            }
            recipe
                .validate(kind)
                .map_err(|reason| format!("the skin recipe for {name} {reason}"))?;
        }
        if !self.0.is_empty() && written_bytes(self) > MAX_RECIPE_BYTES {
            return Err("its skin recipes are too long together".into());
        }
        Ok(())
    }

    /// The published recipes this build can draw. One for a control it does not have, or using an
    /// operation it lacks, is passed over alone.
    #[must_use]
    pub fn readable(written: Value) -> Self {
        let Value::Object(entries) = written else {
            return Self::default();
        };
        let recipes = Self(
            entries
                .into_iter()
                .filter_map(|(name, recipe)| {
                    let kind = Kind::named(&name).filter(|kind| kind.takes_recipes())?;
                    let recipe = serde_json::from_value::<SkinRecipe>(recipe).ok()?;
                    recipe.validate(kind).ok()?;
                    Some((name, recipe))
                })
                .collect(),
        );
        if recipes.validate().is_ok() {
            recipes
        } else {
            Self::default()
        }
    }
}

/// Stops counting past the limit.
fn written_bytes(recipes: &SkinRecipes) -> usize {
    struct Counted(usize);
    impl std::io::Write for Counted {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            if self.0 > MAX_RECIPE_BYTES {
                return Err(std::io::ErrorKind::FileTooLarge.into());
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counted = Counted(0);
    match serde_json::to_writer_pretty(&mut counted, recipes) {
        Ok(()) => counted.0,
        Err(_) => usize::MAX,
    }
}

/// What one kind of control is drawn with, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkinRecipe {
    /// What a veil is laid down as, instead of as its plain dim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<VeilBase>,
    /// The room a title bar keeps beside its buttons, clear of the window's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve: Option<Reserve>,
    /// Where what a button carries stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<ContentOffset>,
    /// Where the outline of keyboard focus runs, which no recipe can leave out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<FocusOutline>,
    /// Whether a menu panel casts the theme's layered menu shadow
    /// (`elevation.widgets.menu_shadow_layers`) down and to the right of it, past its own box, as
    /// the bevelled skin's menus do ([`super::menu_panel_casts_shadow`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drop_shadow: bool,
    #[serde(deserialize_with = "at_most::<_, _, MAX_OPS>")]
    pub ops: Vec<RecipeOp>,
}

/// A veil's ground: what it stands over, blurred under a tint. It covers all of the veil, at least
/// as densely as the plain dim would, and takes the pointer the same way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VeilBase {
    #[serde(skip_serializing_if = "is_zero")]
    pub blur: f32,
    /// Times the blur of the veil's own look, beside `blur`.
    #[serde(skip_serializing_if = "is_zero")]
    pub look_blur: f32,
    #[serde(skip_serializing_if = "is_face")]
    pub tint: ColorExpr,
}

impl Default for VeilBase {
    fn default() -> Self {
        Self {
            blur: 0.0,
            look_blur: 0.0,
            tint: ColorExpr::Face,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reserve {
    /// Made of logical pixels and widths of the window's code alone.
    pub width: Length,
    /// A narrower bar keeps no room and draws nothing there.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub min_bar: f32,
    /// What must be left of the bar between the room and its other end, or nothing is drawn there.
    #[serde(default, skip_serializing_if = "is_default")]
    pub keep: Length,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentOffset {
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "at_most::<_, _, MAX_CONDITIONS>"
    )]
    pub when: Vec<When>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub x: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub y: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FocusOutline {
    /// How far inside the control it stands. Less, where a small control would lose it.
    #[serde(skip_serializing_if = "is_default")]
    pub inset: Length,
    /// The corners it runs round, for a look that shows the keys by recolouring its own outline;
    /// that look's where unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corners: Option<CornersExpr>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeOp {
    /// Drawn while any one of these holds, and always when none is listed.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "at_most::<_, _, MAX_CONDITIONS>"
    )]
    pub when: Vec<When>,
    /// The part of the control the geometry is measured in. Inside a repetition it is the cell.
    #[serde(default, skip_serializing_if = "is_default")]
    pub within: Place,
    pub draw: Draw,
}

/// Everything named here must hold.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct When {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hovered: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressed: Option<bool>,
    /// Chosen, checked, current or on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    /// Holding the keyboard; for a title bar, its window being the active one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attention: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mixed: Option<bool>,
    /// Whether the control's look gives this state a face of its own, rather than letting what it
    /// stands on show.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub faced: Option<bool>,
    /// Whether the place drawn in is at least as wide as it is high.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wide: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_width: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_height: Option<f32>,
    /// Whether the control itself, whatever part of it is drawn in, is at least this long on its
    /// shorter side.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<Length>,
    /// The outline the control shows, as [`Length::outline`] measures it, in logical pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_outline: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_outline: Option<f32>,
    /// The kind of surface the control stands on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<Family>,
    /// Whether this is one of the first or last `ends` cells of the repetition around it. Outside
    /// one, everything is both.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_cell: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_cell: Option<bool>,
    /// One where unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends: Option<u32>,
    /// Whether the display a title bar's window stands on is being drawn to more than now and then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub busy: Option<bool>,
    /// Whether a title bar is drawn large enough to show the marks on its buttons.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marks: Option<bool>,
}

/// The parts a control hands its recipe. One it does not have at the moment draws nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// The whole control: a title bar up to its buttons, and for a ring or frame each of its four
    /// bands in turn.
    #[default]
    Whole,
    /// The length done of a reading or slider, and the track behind a switch's thumb.
    Filled,
    /// What moves: a switch's knob, a slider's handle, a scrollbar's thumb.
    Thumb,
    /// The corners of a ring or frame, each as wide and high as the frame is deep, and its sides:
    /// the top and the bottom from corner to corner, the left and the right between them. What is
    /// drawn in one may stand past the frame by a bounded length, and never inside it.
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    /// A strip along the top and the foot of a whole title bar, running over its buttons too.
    Head,
    Foot,
    /// What a title bar's recipe keeps of it clear of the window's name ([`Reserve`]), at the end
    /// the theme's layout names.
    Reserved,
}

/// A distance, summed from shares of the place and lengths in logical pixels at 100% text.
///
/// The sum is taken no longer than `cap`, then no shorter than `floor`, then between `least` and
/// `most`; `plus` and `less` are added and taken away last. Each is a length of its own, rounded on
/// its own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Length {
    /// A share of the place along the direction measured.
    #[serde(skip_serializing_if = "is_zero")]
    pub share: f32,
    /// A share of the place across it.
    #[serde(skip_serializing_if = "is_zero")]
    pub cross: f32,
    /// A share of the whole control's shorter side, or of its longer one, whatever part of it is
    /// drawn in; for a ring or frame, of everything inside its outline.
    #[serde(skip_serializing_if = "is_zero")]
    pub short: f32,
    #[serde(skip_serializing_if = "is_zero")]
    pub long: f32,
    #[serde(skip_serializing_if = "is_zero")]
    pub px: f32,
    /// Times the largest corner of the control's look.
    #[serde(skip_serializing_if = "is_zero")]
    pub corner: f32,
    /// Times the width of the look's outline.
    #[serde(skip_serializing_if = "is_zero")]
    pub edge: f32,
    /// Times the depth of the outline the control shows in its present state: a ring's or frame's
    /// own depth, and otherwise the look's outline or, while that is deeper, the keyboard's.
    #[serde(skip_serializing_if = "is_zero")]
    pub outline: f32,
    /// Times the depth of the look's bevel.
    #[serde(skip_serializing_if = "is_zero")]
    pub bevel: f32,
    /// Times the width a window's code is set in ([`Draw::Code`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub code: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jitter: Option<Box<Jitter>>,
    /// The whole is at least and at most this many logical pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub least: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub most: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap: Option<Box<Length>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floor: Option<Box<Length>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plus: Option<Box<Length>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub less: Option<Box<Length>>,
}

/// Unevenness that is the same in every frame: a whole number from nothing up to `steps`, worked
/// out from `seed` and the cell of the repetition around it alone, times `px` and `share`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Jitter {
    /// How many numbers there are to draw from, the first being nothing.
    pub steps: u32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub seed: u32,
    /// How far apart the seeds of neighbouring cells are.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub stride: u32,
    /// Draws another number from the same seed.
    #[serde(default, skip_serializing_if = "is_default")]
    pub shift: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub px: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub share: f32,
}

impl Jitter {
    fn drawn(&self, scatter: u32) -> u32 {
        let seed = scatter.wrapping_mul(self.stride).wrapping_add(self.seed);
        (scattered(seed) >> self.shift.min(31)) % self.steps.max(1)
    }
}

impl Length {
    #[must_use]
    pub const fn share(share: f32) -> Self {
        Self {
            share,
            cross: 0.0,
            short: 0.0,
            long: 0.0,
            px: 0.0,
            corner: 0.0,
            edge: 0.0,
            outline: 0.0,
            bevel: 0.0,
            code: 0.0,
            jitter: None,
            least: None,
            most: None,
            cap: None,
            floor: None,
            plus: None,
            less: None,
        }
    }

    const fn full() -> Self {
        Self::share(1.0)
    }

    fn is_full(&self) -> bool {
        *self == Self::full()
    }

    fn parts(&self) -> impl Iterator<Item = &Self> {
        [&self.cap, &self.floor, &self.plus, &self.less]
            .into_iter()
            .filter_map(Option::as_deref)
    }

    /// Whether it comes to something else in a larger control.
    fn follows_size(&self) -> bool {
        ![self.share, self.cross, self.short, self.long]
            .iter()
            .all(is_zero)
            || self.jitter.is_some()
            || self.parts().any(Self::follows_size)
    }

    /// Whether it is made of logical pixels and widths of the window's code alone, and so is the
    /// same length in every place.
    fn is_fixed(&self) -> bool {
        let Self {
            share,
            cross,
            short,
            long,
            corner,
            edge,
            outline,
            bevel,
            ..
        } = self;
        [share, cross, short, long, corner, edge, outline, bevel]
            .into_iter()
            .all(is_zero)
            && self.jitter.is_none()
            && self.parts().all(Self::is_fixed)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    #[default]
    Start,
    Center,
    End,
}

/// A box inside a place: its size, the side it is anchored to, and how far it stands in from there,
/// all measured in what a trim on both sides leaves. It never reaches outside the place.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RectExpr {
    #[serde(skip_serializing_if = "is_default")]
    pub trim_x: Length,
    #[serde(skip_serializing_if = "is_default")]
    pub trim_y: Length,
    #[serde(skip_serializing_if = "is_default")]
    pub align_x: Anchor,
    #[serde(skip_serializing_if = "is_default")]
    pub align_y: Anchor,
    #[serde(skip_serializing_if = "is_default")]
    pub x: Length,
    #[serde(skip_serializing_if = "is_default")]
    pub y: Length,
    #[serde(skip_serializing_if = "Length::is_full")]
    pub width: Length,
    #[serde(skip_serializing_if = "Length::is_full")]
    pub height: Length,
}

impl Default for RectExpr {
    fn default() -> Self {
        Self {
            trim_x: Length::default(),
            trim_y: Length::default(),
            align_x: Anchor::Start,
            align_y: Anchor::Start,
            x: Length::default(),
            y: Length::default(),
            width: Length::full(),
            height: Length::full(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PointExpr {
    #[serde(skip_serializing_if = "is_default")]
    pub x: Length,
    #[serde(skip_serializing_if = "is_default")]
    pub y: Length,
}

/// A colour of the control or its theme, or one made of them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorExpr {
    Transparent,
    /// The control's face in its present state; its other faces follow, each falling back to it.
    Face,
    Rest,
    Hover,
    Pressed,
    Selected,
    Disabled,
    Attention,
    Border,
    Focus,
    /// What marks, thumbs and filled lengths are drawn in.
    Mark,
    /// The two tones of the control's bevel.
    Highlight,
    Shadow,
    /// What the control's look casts its own shadow or glow in; nothing where it casts none.
    Glow,
    /// The ring round the active window, or the light a title bar is lit in.
    Accent,
    Secondary,
    Success,
    Warning,
    Error,
    Text,
    Panel,
    Page,
    Literal(Color),
    /// A colour as the theme names it for the desktop, whatever the control's look or the surface
    /// it stands on make of it.
    Theme(Box<ColorExpr>),
    /// From the first towards the second by a share from 0 to 1.
    Mix(Box<ColorExpr>, Box<ColorExpr>, f32),
    /// The colour at an opacity from 0 to 1.
    WithAlpha(Box<ColorExpr>, f32),
    /// Towards black below zero and white above, keeping its opacity.
    Shade(Box<ColorExpr>, f32),
    /// One colour after another through the cells of the repetition around it.
    Cycle(#[serde(deserialize_with = "at_most::<_, _, MAX_COLOR_PARTS>")] Vec<ColorExpr>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FillExpr {
    Solid(ColorExpr),
    Linear {
        from: [f32; 2],
        to: [f32; 2],
        colors: [ColorExpr; 2],
    },
    Radial {
        center: [f32; 2],
        radius: f32,
        colors: [ColorExpr; 2],
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CornerForm {
    #[default]
    Square,
    /// The control's own corners, whatever the size says.
    Look,
    /// The theme's own corner style at this size.
    Themed,
    Round,
    Cut,
    Scoop,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CornersExpr {
    #[serde(skip_serializing_if = "is_default")]
    pub form: CornerForm,
    /// Measured against the shorter side of the box, so a share of a half is a full pill.
    #[serde(skip_serializing_if = "is_default")]
    pub size: Length,
    /// Which corners take the form, clockwise from the top left.
    #[serde(skip_serializing_if = "all_four")]
    pub keep: [bool; 4],
}

impl Default for CornersExpr {
    fn default() -> Self {
        Self {
            form: CornerForm::Square,
            size: Length::default(),
            keep: [true; 4],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeExpr {
    pub width: Length,
    pub color: ColorExpr,
}

/// A shadow or glow around a box: the one thing allowed to reach past the place, by its bounded
/// offset, spread and blur. A ring round a window casts what its look does and no more, and none of
/// it on the window; a frame round what is captured casts nothing; and what would leave a title bar
/// or reach its buttons is not cast.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlowExpr {
    #[serde(default, skip_serializing_if = "is_default")]
    pub offset: [f32; 2],
    #[serde(default)]
    pub blur: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub spread: f32,
    /// Times the offset, blur and spread of what the control's look casts itself, each beside the
    /// length above.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub look_offset: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub look_blur: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub look_spread: f32,
    /// The least blur the two come to.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub least_blur: f32,
    pub color: ColorExpr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    X,
    Y,
}

/// How a repetition divides its box. Wherever more cells than [`MAX_REPEAT`] or `most` would be
/// needed, the cells grow so that the pattern still reaches the end.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Cells {
    /// This many, sharing the box equally.
    Count(u32),
    /// Cells of one size, the last cut where the box ends.
    Every { size: Length },
    /// As many of about this size as fit, sharing the box equally.
    About {
        size: Length,
        least: u32,
        most: u32,
        /// The length that many are counted in; the box's own where unset.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        of: Option<Length>,
    },
}

/// One mark of a pattern, drawn in every tile of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TileMark {
    /// Measured in the tile. A mark as long as its tile joins its neighbours into one line.
    #[serde(default, skip_serializing_if = "is_default")]
    pub rect: RectExpr,
    /// Centred where four tiles meet rather than standing in one: shown for every such point inside
    /// the box, and moved in from its left and top sides rather than cut by them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub crossing: bool,
    pub color: ColorExpr,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Draw {
    /// What this control is drawn with when a theme says nothing.
    Standard,
    /// A box, with a fill, an outline just inside it and a shadow or glow, each optional.
    Box {
        #[serde(default, skip_serializing_if = "is_default")]
        rect: RectExpr,
        #[serde(default, skip_serializing_if = "is_default")]
        corners: CornersExpr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<FillExpr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edge: Option<EdgeExpr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        glow: Option<GlowExpr>,
    },
    /// A strip along one side, `offset` in from it and shortened at either end.
    EdgeBand {
        side: Side,
        thickness: Length,
        #[serde(default, skip_serializing_if = "is_default")]
        offset: Length,
        #[serde(default, skip_serializing_if = "is_default")]
        start: Length,
        #[serde(default, skip_serializing_if = "is_default")]
        end: Length,
        color: ColorExpr,
    },
    /// Segments joined end to end, cut off at the edges of the place.
    Line {
        #[serde(deserialize_with = "at_most::<_, _, MAX_POINTS>")]
        points: Vec<PointExpr>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        closed: bool,
        /// Logical pixels at 100% text.
        width: f32,
        color: ColorExpr,
    },
    Polygon {
        #[serde(deserialize_with = "at_most::<_, _, MAX_POINTS>")]
        points: Vec<PointExpr>,
        color: ColorExpr,
    },
    /// The operations once in every cell along one axis.
    Repeat {
        #[serde(default, skip_serializing_if = "is_default")]
        rect: RectExpr,
        axis: Axis,
        cells: Cells,
        #[serde(default, skip_serializing_if = "is_default")]
        gap: Length,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap_color: Option<ColorExpr>,
        #[serde(deserialize_with = "at_most::<_, _, MAX_OPS>")]
        ops: Vec<RecipeOp>,
    },
    /// What lies behind, blurred under a tint. A painter that cannot see behind draws the tint.
    Backdrop {
        #[serde(default, skip_serializing_if = "is_default")]
        rect: RectExpr,
        #[serde(default, skip_serializing_if = "is_default")]
        corners: CornersExpr,
        #[serde(default)]
        blur: f32,
        /// Times the blur of the control's own look, beside `blur`.
        #[serde(default, skip_serializing_if = "is_zero")]
        look_blur: f32,
        tint: ColorExpr,
    },
    /// The operations measured in a box of their own. They may reach past it, up to the sides of
    /// the place it stands in.
    Group {
        rect: RectExpr,
        #[serde(deserialize_with = "at_most::<_, _, MAX_OPS>")]
        ops: Vec<RecipeOp>,
    },
    /// A pattern counted from the corner of the surface rather than of the control, so that
    /// controls side by side carry it on. It is unbroken in a direction without a period.
    Tiles {
        #[serde(default, skip_serializing_if = "is_default")]
        rect: RectExpr,
        /// How wide and how high a tile is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        across: Option<Length>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        down: Option<Length>,
        #[serde(deserialize_with = "at_most::<_, _, MAX_TILE_MARKS>")]
        marks: Vec<TileMark>,
    },
    /// The mark that says what the control is for: a check box's check, a title button's sign. It
    /// is drawn in the whole box, up to a bounded size.
    Icon {
        #[serde(default, skip_serializing_if = "is_default")]
        rect: RectExpr,
        color: ColorExpr,
    },
    /// A window's short code, in the fixed-width face.
    Code {
        #[serde(default, skip_serializing_if = "is_default")]
        rect: RectExpr,
        #[serde(default, skip_serializing_if = "is_default")]
        align: Anchor,
        color: ColorExpr,
    },
    /// How busy the display a window stands on has been, as [`MAX_TITLE_ACTIVITY`] bars on the foot
    /// of the box, the latest last.
    Trace {
        #[serde(default, skip_serializing_if = "is_default")]
        rect: RectExpr,
        #[serde(default, skip_serializing_if = "is_default")]
        gap: Length,
        color: ColorExpr,
    },
    /// The light that crosses a title bar as its window takes the keyboard, while it does, and never
    /// where the person asked for less motion: as many strips rising to `strength` as falling.
    Sweep {
        strip: Length,
        steps: u32,
        strength: f32,
        color: ColorExpr,
    },
}

/// Reads a list, refusing it at the first entry too many: a few written bytes make a large value,
/// so the length is checked before the rest is held.
fn at_most<'de, D, T, const MOST: usize>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct List<T, const MOST: usize>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const MOST: usize> serde::de::Visitor<'de> for List<T, MOST> {
        type Value = Vec<T>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "a list of at most {MOST}")
        }
        fn visit_seq<S: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: S,
        ) -> Result<Self::Value, S::Error> {
            let mut entries = Vec::new();
            while let Some(entry) = sequence.next_element()? {
                if entries.len() == MOST {
                    return Err(serde::de::Error::invalid_length(MOST + 1, &self));
                }
                entries.push(entry);
            }
            Ok(entries)
        }
    }
    deserializer.deserialize_seq(List::<T, MOST>(std::marker::PhantomData))
}

/// Reads a theme's recipes, refusing them at the first too many.
fn a_recipe_a_kind<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, SkinRecipe>, D::Error> {
    struct Recipes;
    impl<'de> serde::de::Visitor<'de> for Recipes {
        type Value = BTreeMap<String, SkinRecipe>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                formatter,
                "at most {MAX_RECIPES} skin recipes by their control"
            )
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut map: M,
        ) -> Result<Self::Value, M::Error> {
            let mut recipes = BTreeMap::new();
            while let Some(name) = map.next_key::<String>()? {
                if recipes.len() == MAX_RECIPES {
                    return Err(serde::de::Error::invalid_length(MAX_RECIPES + 1, &self));
                }
                recipes.insert(name, map.next_value()?);
            }
            Ok(recipes)
        }
    }
    deserializer.deserialize_map(Recipes)
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

fn is_face(color: &ColorExpr) -> bool {
    *color == ColorExpr::Face
}

const fn one() -> u32 {
    1
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde hands the field by reference.
fn is_one(value: &u32) -> bool {
    *value == 1
}

fn all_four(keep: &[bool; 4]) -> bool {
    *keep == [true; 4]
}

fn within(value: f32, limit: std::ops::RangeInclusive<f32>, what: &str) -> Result<(), String> {
    // A NaN is in no range.
    if limit.contains(&value) {
        Ok(())
    } else {
        Err(format!(
            "has {what} outside {} to {}",
            limit.start(),
            limit.end()
        ))
    }
}

impl SkinRecipe {
    /// Refuses a recipe past any limit, or measuring in a part `kind` does not have.
    pub fn validate(&self, kind: Kind) -> Result<(), String> {
        if self.ops.is_empty() && self.base.is_none() {
            return Err("draws nothing".into());
        }
        for (written, at, what) in [
            (self.base.is_some(), Kind::Veil, "lays a base of its own"),
            (self.reserve.is_some(), Kind::TitleBar, "keeps room free"),
            (self.content.is_some(), Kind::Button, "moves its content"),
            (self.drop_shadow, Kind::MenuPanel, "casts a drop shadow"),
        ] {
            if written && kind != at {
                return Err(format!("{what}, which only the {} may", at.name()));
            }
        }
        if let Some(base) = &self.base {
            within(base.blur, 0.0..=MAX_BLEED, "a blur")?;
            within(base.look_blur, 0.0..=MAX_SHARE, "a blur")?;
            base.tint.validate()?;
        }
        if let Some(reserve) = &self.reserve {
            reserve.width.validate()?;
            reserve.keep.validate()?;
            within(reserve.min_bar, 0.0..=MAX_LENGTH, "a length")?;
            if !reserve.width.is_fixed() {
                return Err("keeps room free that changes with the bar".into());
            }
        }
        if let Some(content) = &self.content {
            validate_conditions(&content.when)?;
            let most = MAX_CONTENT_OFFSET as f32;
            within(content.x, -most..=most, "a content offset")?;
            within(content.y, -most..=most, "a content offset")?;
        }
        if let Some(focus) = &self.focus {
            focus.inset.validate()?;
            // Told to whoever divides the control into segments, before it has a size.
            if focus.inset.follows_size() {
                return Err("insets its outline by more or less as the control grows".into());
            }
            if let Some(corners) = &focus.corners {
                corners.size.validate()?;
            }
        }
        let mut seen = Seen::default();
        validate_ops(&self.ops, kind, Nest::default(), &mut seen)
    }

    /// Whether what it draws changes by itself while the control stays as it is.
    #[must_use]
    pub fn is_live(&self) -> bool {
        fn live(ops: &[RecipeOp]) -> bool {
            ops.iter().any(|op| {
                op.when.iter().any(|when| when.busy.is_some())
                    || match &op.draw {
                        Draw::Trace { .. } | Draw::Sweep { .. } => true,
                        Draw::Repeat { ops, .. } | Draw::Group { ops, .. } => live(ops),
                        _ => false,
                    }
            })
        }
        live(&self.ops)
    }
}

#[derive(Default)]
struct Seen {
    ops: usize,
    standard: bool,
}

impl Seen {
    fn count(&mut self, ops: usize) -> Result<(), String> {
        self.ops += ops;
        if self.ops > MAX_OPS {
            Err(format!("uses more than {MAX_OPS} operations"))
        } else {
            Ok(())
        }
    }
}

/// How deep an operation stands in repetitions, and in those and groups together.
#[derive(Clone, Copy, Default)]
struct Nest {
    repeats: usize,
    depth: usize,
}

/// The parts a kind is made of besides the whole.
const fn places(kind: Kind) -> &'static [Place] {
    match kind {
        Kind::Progress => &[Place::Filled],
        Kind::Switch | Kind::Slider => &[Place::Filled, Place::Thumb],
        Kind::Scrollbar => &[Place::Thumb],
        Kind::FocusBorder | Kind::CaptureOutline => &[
            Place::TopLeft,
            Place::Top,
            Place::TopRight,
            Place::Right,
            Place::BottomRight,
            Place::Bottom,
            Place::BottomLeft,
            Place::Left,
        ],
        Kind::TitleBar => &[Place::Head, Place::Foot, Place::Reserved],
        _ => &[],
    }
}

/// Kinds drawn across displays, whose painters cut boxes to each display but not sloped lines.
const fn crosses_displays(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::FocusBorder | Kind::CaptureOutline | Kind::Veil | Kind::Curtain
    )
}

const fn has_icon(kind: Kind) -> bool {
    matches!(kind, Kind::CheckBox | Kind::TitleButton)
}

fn validate_conditions(conditions: &[When]) -> Result<(), String> {
    if conditions.len() > MAX_CONDITIONS {
        return Err(format!("lists more than {MAX_CONDITIONS} conditions"));
    }
    for when in conditions {
        for size in [
            when.min_width,
            when.min_height,
            when.min_outline,
            when.max_outline,
        ]
        .into_iter()
        .flatten()
        {
            within(size, 0.0..=MAX_LENGTH, "a size condition")?;
        }
        when.room.as_ref().map_or(Ok(()), Length::validate)?;
        if when
            .ends
            .is_some_and(|ends| !(1..=MAX_REPEAT).contains(&ends))
        {
            return Err(format!("counts end cells outside 1 to {MAX_REPEAT}"));
        }
    }
    Ok(())
}

fn validate_ops(ops: &[RecipeOp], kind: Kind, nest: Nest, seen: &mut Seen) -> Result<(), String> {
    for op in ops {
        seen.count(1)?;
        validate_conditions(&op.when)?;
        if op.within != Place::Whole
            && (nest.depth > 0
                || matches!(op.draw, Draw::Standard)
                || !places(kind).contains(&op.within))
        {
            return Err("measures in a part this control does not have there".into());
        }
        op.draw.validate(kind, nest, seen)?;
    }
    Ok(())
}

impl Jitter {
    fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_JITTER_STEPS).contains(&self.steps) || self.shift > 31 {
            return Err(format!(
                "draws from outside 1 to {MAX_JITTER_STEPS} numbers, or from past their last bit"
            ));
        }
        within(self.px, -MAX_LENGTH..=MAX_LENGTH, "a length")?;
        within(self.share, -MAX_SHARE..=MAX_SHARE, "a share")
    }
}

impl Length {
    fn validate(&self) -> Result<(), String> {
        let mut parts = 0;
        self.count(&mut parts)
    }

    fn count(&self, parts: &mut usize) -> Result<(), String> {
        *parts += 1;
        if *parts > MAX_LENGTH_PARTS {
            return Err(format!(
                "has a length made of more than {MAX_LENGTH_PARTS} others"
            ));
        }
        for share in [
            self.share,
            self.cross,
            self.short,
            self.long,
            self.corner,
            self.edge,
            self.outline,
            self.bevel,
            self.code,
        ] {
            within(share, -MAX_SHARE..=MAX_SHARE, "a share")?;
        }
        within(self.px, -MAX_LENGTH..=MAX_LENGTH, "a length")?;
        for bound in [self.least, self.most].into_iter().flatten() {
            within(bound, 0.0..=MAX_LENGTH, "a length")?;
        }
        if let (Some(least), Some(most)) = (self.least, self.most) {
            if least > most {
                return Err("has a length whose least is more than its most".into());
            }
        }
        self.jitter
            .as_ref()
            .map_or(Ok(()), |jitter| jitter.validate())?;
        self.parts().try_for_each(|part| part.count(parts))
    }

    /// Refuses a tile written smaller than [`MIN_TILE`]. One that only comes out smaller in some
    /// place is drawn at that size.
    fn validate_tile(&self) -> Result<(), String> {
        self.validate()?;
        let plain = self.is_fixed() && self.code == 0.0 && self.parts().next().is_none();
        let size = self.px.max(self.least.unwrap_or(0.0));
        if plain && size.min(self.most.unwrap_or(size)) < MIN_TILE {
            return Err(format!("tiles smaller than {MIN_TILE} pixels"));
        }
        Ok(())
    }
}

impl RectExpr {
    fn validate(&self) -> Result<(), String> {
        [
            &self.trim_x,
            &self.trim_y,
            &self.x,
            &self.y,
            &self.width,
            &self.height,
        ]
        .into_iter()
        .try_for_each(Length::validate)
    }
}

impl ColorExpr {
    fn validate(&self) -> Result<(), String> {
        let mut parts = 0;
        self.count(&mut parts)
    }

    fn count(&self, parts: &mut usize) -> Result<(), String> {
        *parts += 1;
        if *parts > MAX_COLOR_PARTS {
            return Err(format!(
                "has a colour made of more than {MAX_COLOR_PARTS} parts"
            ));
        }
        match self {
            Self::Mix(from, to, share) => {
                within(*share, 0.0..=1.0, "a mix")?;
                from.count(parts)?;
                to.count(parts)
            }
            Self::Theme(color) => color.count(parts),
            Self::WithAlpha(color, alpha) => {
                within(*alpha, 0.0..=1.0, "an opacity")?;
                color.count(parts)
            }
            Self::Shade(color, share) => {
                within(*share, -1.0..=1.0, "a shade")?;
                color.count(parts)
            }
            Self::Cycle(colors) => {
                if colors.is_empty() {
                    return Err("has an empty cycle of colours".into());
                }
                colors.iter().try_for_each(|color| color.count(parts))
            }
            _ => Ok(()),
        }
    }
}

impl FillExpr {
    fn validate(&self) -> Result<(), String> {
        let (places, colors) = match self {
            Self::Solid(color) => return color.validate(),
            Self::Linear { from, to, colors } => ([from[0], from[1], to[0], to[1]], colors),
            Self::Radial {
                center,
                radius,
                colors,
            } => {
                within(*radius, 0.0..=MAX_SHARE, "a gradient")?;
                ([center[0], center[1], 0.0, 0.0], colors)
            }
        };
        for place in places {
            within(place, -MAX_SHARE..=MAX_SHARE, "a gradient")?;
        }
        colors.iter().try_for_each(ColorExpr::validate)
    }
}

impl GlowExpr {
    /// Whether it asks for what the control's look casts itself, or for less of it.
    fn is_look_s_own(&self) -> bool {
        self.offset == [0.0; 2]
            && self.blur == 0.0
            && self.spread == 0.0
            && self.least_blur <= MAX_RING_BLUR
            && [self.look_offset, self.look_blur, self.look_spread]
                .iter()
                .all(|share| (0.0..=1.0).contains(share))
            && self.color == ColorExpr::Glow
    }

    fn validate(&self) -> Result<(), String> {
        for offset in self.offset {
            within(offset, -MAX_BLEED..=MAX_BLEED, "a shadow offset")?;
        }
        within(self.blur, 0.0..=MAX_BLEED, "a blur")?;
        within(self.spread, -MAX_BLEED..=MAX_BLEED, "a shadow spread")?;
        within(self.least_blur, 0.0..=MAX_BLEED, "a blur")?;
        for share in [self.look_offset, self.look_blur, self.look_spread] {
            within(share, 0.0..=MAX_SHARE, "a share")?;
        }
        self.color.validate()
    }
}

fn validate_points(points: &[PointExpr], least: usize) -> Result<(), String> {
    if !(least..=MAX_POINTS).contains(&points.len()) {
        return Err(format!(
            "has a line or polygon of fewer than {least} or more than {MAX_POINTS} points"
        ));
    }
    points
        .iter()
        .flat_map(|point| [&point.x, &point.y])
        .try_for_each(Length::validate)
}

impl Cells {
    fn validate(&self) -> Result<(), String> {
        let counted = |count: u32| (1..=MAX_REPEAT).contains(&count);
        match self {
            Self::Count(count) if counted(*count) => Ok(()),
            Self::Every { size } => size.validate(),
            Self::About {
                size,
                least,
                most,
                of,
            } if counted(*least) && counted(*most) && least <= most => {
                of.as_ref().map_or(Ok(()), Length::validate)?;
                size.validate()
            }
            _ => Err(format!("repeats outside 1 to {MAX_REPEAT} times")),
        }
    }
}

impl Draw {
    fn validate(&self, kind: Kind, nest: Nest, seen: &mut Seen) -> Result<(), String> {
        let deeper = |repeats: usize| {
            if nest.depth >= MAX_NESTING {
                return Err(format!("nests operations more than {MAX_NESTING} deep"));
            }
            Ok(Nest {
                repeats,
                depth: nest.depth + 1,
            })
        };
        match self {
            Self::Standard => {
                if nest.depth > 0 || std::mem::replace(&mut seen.standard, true) {
                    return Err("may draw the standard control once, outside repetitions".into());
                }
                Ok(())
            }
            Self::Box {
                rect,
                corners,
                fill,
                edge,
                glow,
            } => {
                rect.validate()?;
                corners.size.validate()?;
                fill.as_ref().map_or(Ok(()), FillExpr::validate)?;
                if let Some(edge) = edge {
                    edge.width.validate()?;
                    edge.color.validate()?;
                }
                match glow {
                    Some(_) if kind == Kind::CaptureOutline => {
                        Err("casts a shadow or glow on what is captured".into())
                    }
                    Some(glow) if kind == Kind::FocusBorder && !glow.is_look_s_own() => {
                        Err("casts more than its look's own shadow on a window".into())
                    }
                    Some(glow) => glow.validate(),
                    None => Ok(()),
                }
            }
            Self::EdgeBand {
                thickness,
                offset,
                start,
                end,
                color,
                ..
            } => {
                [thickness, offset, start, end]
                    .into_iter()
                    .try_for_each(Length::validate)?;
                color.validate()
            }
            Self::Line { .. } | Self::Polygon { .. } if crosses_displays(kind) => {
                Err("may not slope across displays; use boxes and bands".into())
            }
            Self::Line {
                points,
                width,
                color,
                ..
            } => {
                validate_points(points, 2)?;
                within(*width, 0.0..=MAX_BLEED, "a line width")?;
                color.validate()
            }
            Self::Polygon { points, color } => {
                validate_points(points, 3)?;
                color.validate()
            }
            Self::Repeat {
                rect,
                cells,
                gap,
                gap_color,
                ops,
                ..
            } => {
                if nest.repeats >= MAX_REPEAT_DEPTH {
                    return Err(format!(
                        "nests repetitions more than {MAX_REPEAT_DEPTH} deep"
                    ));
                }
                if ops.is_empty() && gap_color.is_none() {
                    return Err("repeats nothing".into());
                }
                rect.validate()?;
                cells.validate()?;
                gap.validate()?;
                gap_color.as_ref().map_or(Ok(()), ColorExpr::validate)?;
                validate_ops(ops, kind, deeper(nest.repeats + 1)?, seen)
            }
            Self::Group { rect, ops } => {
                rect.validate()?;
                validate_ops(ops, kind, deeper(nest.repeats)?, seen)
            }
            Self::Backdrop {
                rect,
                corners,
                blur,
                look_blur,
                tint,
            } => {
                rect.validate()?;
                corners.size.validate()?;
                within(*blur, 0.0..=MAX_BLEED, "a blur")?;
                within(*look_blur, 0.0..=MAX_SHARE, "a blur")?;
                tint.validate()
            }
            Self::Tiles {
                rect,
                across,
                down,
                marks,
            } => {
                if nest.depth > 0 {
                    return Err("may lay a pattern only outside repetitions and groups".into());
                }
                if across.is_none() && down.is_none() {
                    return Err("has a pattern that repeats in no direction".into());
                }
                if !(1..=MAX_TILE_MARKS).contains(&marks.len()) {
                    return Err(format!(
                        "has a tile of other than 1 to {MAX_TILE_MARKS} marks"
                    ));
                }
                seen.count(marks.len())?;
                rect.validate()?;
                for period in [across, down].into_iter().flatten() {
                    period.validate_tile()?;
                }
                for mark in marks {
                    if mark.crossing && (across.is_none() || down.is_none()) {
                        return Err("marks where tiles meet in a pattern without tiles".into());
                    }
                    mark.rect.validate()?;
                    mark.color.validate()?;
                }
                Ok(())
            }
            Self::Icon { .. } if !has_icon(kind) => {
                Err("draws the icon of a control that has none".into())
            }
            Self::Code { .. } | Self::Trace { .. } | Self::Sweep { .. }
                if kind != Kind::TitleBar =>
            {
                Err("shows what only a title bar knows".into())
            }
            Self::Icon { rect, color } | Self::Code { rect, color, .. } => {
                rect.validate()?;
                color.validate()
            }
            Self::Trace { rect, gap, color } => {
                rect.validate()?;
                gap.validate()?;
                color.validate()
            }
            Self::Sweep {
                strip,
                steps,
                strength,
                color,
            } => {
                if !(1..=MAX_SWEEP_STEPS).contains(steps) {
                    return Err(format!("sweeps in other than 1 to {MAX_SWEEP_STEPS} steps"));
                }
                within(*strength, 0.0..=1.0, "an opacity")?;
                strip.validate()?;
                color.validate()
            }
        }
    }
}

/// What a control hands its recipe: the state it is in and where its parts stand.
pub(super) struct Subject<'a> {
    pub kind: Kind,
    pub look: &'a Look,
    pub state: State,
    /// One box, or the four bands of a ring: top, bottom, left and right.
    pub whole: &'a [Area],
    pub filled: Option<Area>,
    pub thumb: Option<Area>,
    /// The light a title bar is lit in; the theme's accent everywhere else.
    pub accent: Option<Color>,
    /// What a control that only outlines itself in its attention colour would be drawn in.
    pub attention: Option<Color>,
    pub frame: Option<Framed>,
    pub title: Option<Titled<'a>>,
    /// The mark that says what the control is for.
    pub icon: Option<Icon>,
}

/// Everything inside a ring's or frame's outline, and how deep that is in painter units.
#[derive(Clone, Copy)]
pub(super) struct Framed {
    pub outer: Area,
    pub depth: i32,
}

/// What a title bar knows beyond its box, which is the bar beside its buttons at whichever end
/// they stand.
pub(super) struct Titled<'a> {
    /// The whole bar, its buttons included.
    pub bar: Area,
    pub live: &'a TitleLive<'a>,
    pub buttons: bool,
    pub marks: bool,
    /// Whether the room it keeps ([`Place::Reserved`]) stands at the left end of its box rather
    /// than the right: the theme's layout puts it beside the buttons or away from them.
    pub room_at_left: bool,
}

impl<'a> Subject<'a> {
    pub fn new(kind: Kind, whole: &'a [Area], look: &'a Look, state: State) -> Self {
        Self {
            kind,
            look,
            state,
            whole,
            filled: None,
            thumb: None,
            accent: None,
            attention: look.attention,
            frame: None,
            title: None,
            icon: None,
        }
    }
}

pub(super) type Standard<'a> = &'a mut dyn FnMut(&mut dyn Painter);

/// Draws `subject` by its theme's recipe, or answers false when it has none. `standard` draws it
/// the ordinary way; a control whose base must always be there has drawn it and passes `None`.
pub(super) fn drawn<'a>(
    painter: &'a mut dyn Painter,
    theme: &'a Theme,
    subject: &'a Subject<'a>,
    standard: Option<Standard<'a>>,
) -> bool {
    let Some(recipe) = subject.kind.recipe(theme) else {
        return false;
    };
    let mut run = Run::new(painter, theme, subject, standard);
    run.recipe(recipe);
    true
}

/// The blur and the tint a veil's recipe lays it down as, where it does not keep the plain `dim`.
/// The tint is never thinner than that.
pub(super) fn veil_base(
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
    dim: Color,
) -> Option<(f32, Color)> {
    let base = Kind::Veil.recipe(theme)?.base.as_ref()?;
    let whole = [area];
    let subject = Subject::new(Kind::Veil, &whole, look, state);
    let at = Measure::new(theme, &subject, 1);
    let tint = at.color(&base.tint, 0);
    Some((
        at.blur(base.blur, base.look_blur),
        tint.with_alpha(tint.alpha().max(dim.alpha())),
    ))
}

/// How far a recipe moves what a control carries, in logical pixels.
pub(super) fn content_offset(
    kind: Kind,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) -> (i32, i32) {
    let Some(content) = kind
        .recipe(theme)
        .and_then(|recipe| recipe.content.as_ref())
    else {
        return (0, 0);
    };
    let whole = [area];
    let subject = Subject::new(kind, &whole, look, state);
    let at = Measure::new(theme, &subject, 1);
    if !at.applies(&content.when, &Frame::of(area)) {
        return (0, 0);
    }
    let offset = |px: f32| {
        at.logical(px)
            .clamp(-MAX_CONTENT_OFFSET, MAX_CONTENT_OFFSET)
    };
    (offset(content.x), offset(content.y))
}

/// How far inside `kind` its recipe draws the outline of keyboard focus, in logical pixels.
pub(super) fn focus_inset(kind: Kind, theme: &Theme, look: &Look) -> i32 {
    let Some(focus) = kind.recipe(theme).and_then(|recipe| recipe.focus.as_ref()) else {
        return 0;
    };
    let subject = Subject::new(kind, &[], look, State::REST);
    Measure::new(theme, &subject, 1).focus_inset(focus)
}

/// How many logical pixels of a title bar `width` of them wide its recipe keeps free beside the
/// buttons. Nothing, where that would leave less of it than a name needs beside the badge that says
/// a chat controls the window.
pub(super) fn reserved_width(theme: &Theme, look: &Look, width: i32) -> i32 {
    let Some(reserve) = Kind::TitleBar
        .recipe(theme)
        .and_then(|recipe| recipe.reserve.as_ref())
    else {
        return 0;
    };
    let subject = Subject::new(Kind::TitleBar, &[], look, State::REST);
    let at = Measure::new(theme, &subject, 1);
    let kept = at
        .length(&reserve.width, 0, 0, 0)
        .clamp(0, at.logical(MAX_RESERVED));
    let spacing = &theme.spacing.shell;
    let padding = metric(spacing.title_bar_padding).max(0);
    let buttons = metric(spacing.title_button_width)
        .max(0)
        .saturating_mul(TITLE_BUTTONS);
    let clear = width.saturating_sub(buttons);
    let height = metric(spacing.title_bar_height).max(0);
    let keep = at.length(&reserve.keep, clear, height, 0).max(0);
    // The badge takes half of what is left at most: its dot, three gaps and its first words.
    let body = theme.typography.shell.body;
    let badge = (metric(body.line_height) / 2)
        .max(4)
        .saturating_add(padding.saturating_mul(3))
        .saturating_add((text_pixels(body.size) * BADGE_WORDS).ceil() as i32);
    let left = clear
        .saturating_sub(padding.saturating_mul(2))
        .saturating_sub(kept);
    if width < at.logical(reserve.min_bar)
        || clear < kept.saturating_add(keep)
        || left < badge.saturating_mul(2)
    {
        0
    } else {
        kept
    }
}

/// Kinds whose standard skin lays a ground the pointer lands on.
const fn has_ground(kind: Kind) -> bool {
    !matches!(
        kind,
        Kind::FocusBorder | Kind::CaptureOutline | Kind::MenuItem | Kind::Veil | Kind::Curtain
    )
}

/// What a control may still spend on slopes and on boxes worked out pixel by pixel, in the device
/// pixels of the display it stands on.
struct Pixels {
    /// Device pixels in one painter unit.
    density: f32,
    shaded: f32,
    tests: f32,
    runs: f32,
}

impl Pixels {
    fn new(painter: &dyn Painter, unit: i32, subject: &Subject<'_>) -> Self {
        let density = painter.density();
        let density = if density.is_finite() { density } else { 1.0 }.clamp(0.25, 8.0);
        let device = density / unit as f32;
        let length = |units: i32| units.max(0) as f32 * device;
        let largest = match subject.frame {
            // A ring is thin, but what it casts is as long as it is.
            Some(Framed { outer, depth }) => {
                let around = 2.0 * (length(outer.width) + length(outer.height));
                around * (length(depth) + 2.0 * MAX_BLEED * density) / SHADED_LAYERS
            }
            None => subject
                .whole
                .iter()
                .map(|area| length(area.width) * length(area.height))
                .fold(0.0, f32::max),
        };
        Self {
            density: device,
            shaded: (largest * SHADED_LAYERS).max(SHADED_PIXELS),
            tests: SLOPED_TESTS,
            runs: SLOPED_RUNS,
        }
    }

    /// Takes a box of this size in painter units, reaching `bleed` logical pixels past its sides.
    fn shade(&mut self, area: Area, bleed: f32, unit: i32) -> bool {
        let reach = 2.0 * bleed * unit as f32;
        let side = |length: i32| (length as f32 + reach) * self.density;
        take(&mut self.shaded, side(area.width) * side(area.height))
    }

    /// Takes an outline through `points`, drawn `width` painter units wide where it is a line.
    fn slope(&mut self, points: &[Point], width: f32, closed: bool) -> bool {
        let Some((across, down)) = extent(points) else {
            return false;
        };
        let side = |length: f32| (length + width) * self.density + 2.0;
        let tests = side(across) * side(down) * points.len() as f32;
        let last = closed.then(|| [points[points.len() - 1], points[0]]);
        let long: f32 = points
            .windows(2)
            .map(|pair| [pair[0], pair[1]])
            .chain(last)
            .map(|[from, to]| (to.x - from.x).abs() + (to.y - from.y).abs())
            .sum();
        // A line has a side on either hand and a cap at either end.
        let sides = if closed {
            long
        } else {
            2.0 * long + 4.0 * width
        };
        let runs = sides * self.density + 8.0;
        self.sloped(tests, runs)
    }

    fn icon(&mut self, area: Area) -> bool {
        let (width, height) = (
            area.width as f32 * self.density,
            area.height as f32 * self.density,
        );
        self.sloped(width * height * ICON_TESTS, width.min(height) * 4.0)
    }

    fn sloped(&mut self, tests: f32, runs: f32) -> bool {
        if !tests.is_finite() || tests > self.tests {
            return false;
        }
        take(&mut self.runs, runs) && take(&mut self.tests, tests)
    }
}

/// Takes `cost` out of `left`, or refuses once too little is.
fn take(left: &mut f32, cost: f32) -> bool {
    // A cost that is not a number is never within what is left.
    let fits = cost <= *left;
    if fits {
        *left -= cost;
    }
    fits
}

/// Where an operation is measured, what it is cut to, and which cell of a repetition it stands in.
#[derive(Clone, Copy)]
struct Frame {
    place: Area,
    bounds: Area,
    cell: usize,
    /// Cells in that repetition.
    cells: usize,
    /// Tells the cell from those of every repetition around it; its own number in a single one.
    scatter: u32,
}

impl Frame {
    const fn of(place: Area) -> Self {
        Self {
            place,
            bounds: place,
            cell: 0,
            cells: 1,
            scatter: 0,
        }
    }
}

/// Works out what a recipe's lengths, colours and conditions come to for one control, without
/// drawing anything.
struct Measure<'a> {
    theme: &'a Theme,
    subject: &'a Subject<'a>,
    unit: i32,
    /// Painter units per logical pixel at 100% text.
    scale: f32,
    corner: f32,
    /// Whole logical pixels.
    outline: f32,
    /// The control's two sides, in painter units.
    short: i32,
    long: i32,
    /// Lengths worked out so far.
    measured: Cell<u32>,
}

impl<'a> Measure<'a> {
    fn new(theme: &'a Theme, subject: &'a Subject<'a>, unit: i32) -> Self {
        let Subject {
            look, whole, state, ..
        } = *subject;
        let corner = look
            .corners
            .0
            .iter()
            .map(|corner| corner.size())
            .filter(|size| size.is_finite())
            .fold(0.0, f32::max);
        let outline = match subject.frame {
            Some(frame) => frame.depth as f32 / unit as f32,
            None => [look.edge, look.focus.filter(|_| state.focused)]
                .into_iter()
                .flatten()
                .map(|edge| edge.width)
                .filter(|width| width.is_finite())
                .fold(0.0, f32::max)
                .ceil(),
        };
        let own = match subject.frame {
            Some(frame) => Some(frame.outer),
            None => whole.first().copied().or(subject.thumb),
        }
        .unwrap_or_default();
        let (width, height) = (own.width.max(0), own.height.max(0));
        Self {
            theme,
            subject,
            unit,
            scale: text_size().percent() as f32 / 100.0 * unit as f32,
            corner,
            outline,
            short: width.min(height),
            long: width.max(height),
            measured: Cell::new(0),
        }
    }

    fn count_length(&self) {
        self.measured.set(self.measured.get().saturating_add(1));
    }

    /// Logical pixels in one at 100% text.
    fn text(&self) -> f32 {
        self.scale / self.unit as f32
    }

    /// Where a part other than the whole stands, and what is drawn in it is cut to.
    fn part(&self, place: Place) -> Option<(Area, Area)> {
        let own = |area: Area| (area, area);
        match place {
            Place::Whole => None,
            Place::Filled => self.subject.filled.map(own),
            Place::Thumb => self.subject.thumb.map(own),
            Place::Head | Place::Foot => {
                let bar = self.subject.title.as_ref()?.bar;
                if bar.is_empty() {
                    return None;
                }
                let quarter = bar.height / 4 / self.unit * self.unit;
                let height = self.logical(TITLE_RIM).min(quarter.max(self.unit));
                Some(own(Area {
                    y: if place == Place::Foot {
                        bar.bottom().saturating_sub(height)
                    } else {
                        bar.y
                    },
                    height,
                    ..bar
                }))
            }
            Place::Reserved => self.reserved().map(own),
            _ => self.side(place),
        }
    }

    fn reserved(&self) -> Option<Area> {
        let title = self.subject.title.as_ref()?;
        let clear = *self.subject.whole.first()?;
        if !title.marks || !title.buttons {
            return None;
        }
        let width = reserved_width(
            self.theme,
            self.subject.look,
            title.bar.width / self.unit.max(1),
        )
        .saturating_mul(self.unit);
        let keep = self.subject.kind.recipe(self.theme)?.reserve.as_ref()?;
        let keep = self.length(&keep.keep, clear.width, clear.height, 0).max(0);
        (width > 0 && clear.width >= width.saturating_add(keep)).then(|| Area {
            x: if title.room_at_left {
                clear.x
            } else {
                clear.right().saturating_sub(width)
            },
            width,
            ..clear
        })
    }

    /// A corner or side of a frame. It is cut to what lies outward of it, so nothing drawn there
    /// reaches into what the frame surrounds.
    fn side(&self, place: Place) -> Option<(Area, Area)> {
        let Framed { outer, depth } = self.subject.frame?;
        let [top, bottom, left, right] = *self.subject.whole else {
            return None;
        };
        let over = self.logical(FRAME_OVERHANG);
        let corner = |x: i32, y: i32| Area::new(x, y, depth, depth);
        let (far, foot) = (
            outer.right().saturating_sub(depth),
            outer.bottom().saturating_sub(depth),
        );
        // Which sides it may reach past: left, top, right and bottom.
        let (area, open) = match place {
            Place::TopLeft => (corner(outer.x, outer.y), [true, true, false, false]),
            Place::Top => (top, [true, true, true, false]),
            Place::TopRight => (corner(far, outer.y), [false, true, true, false]),
            Place::Right => (right, [false, true, true, true]),
            Place::BottomRight => (corner(far, foot), [false, false, true, true]),
            Place::Bottom => (bottom, [true, false, true, true]),
            Place::BottomLeft => (corner(outer.x, foot), [true, false, false, true]),
            Place::Left => (left, [true, true, false, true]),
            _ => return None,
        };
        let [west, north, east, south] = open.map(|open| if open { over } else { 0 });
        let bounds = Area {
            x: area.x.saturating_sub(west),
            y: area.y.saturating_sub(north),
            width: area.width.saturating_add(west).saturating_add(east),
            height: area.height.saturating_add(north).saturating_add(south),
        };
        Some((area, bounds))
    }

    fn applies(&self, when: &[When], frame: &Frame) -> bool {
        if when.is_empty() {
            return true;
        }
        let state = self.subject.state;
        let place = frame.place;
        let is = |asked: Option<bool>, actual: bool| asked.is_none_or(|asked| asked == actual);
        let reaches = |asked: Option<f32>, actual: i32| {
            asked.is_none_or(|asked| actual >= self.logical(asked))
        };
        let title = self.subject.title.as_ref();
        let busy = || {
            title.is_some_and(|title| {
                title
                    .live
                    .activity
                    .last()
                    .is_some_and(|newest| *newest >= READOUT_BUSY)
            })
        };
        when.iter().any(|when| {
            let ends = when.ends.unwrap_or(1) as usize;
            is(when.hovered, state.hovered)
                && is(when.pressed, state.pressed)
                && is(when.selected, state.selected)
                && is(when.focused, state.focused)
                && is(when.disabled, state.disabled)
                && is(when.attention, state.attention)
                && is(when.mixed, state.mixed)
                && is(when.faced, self.subject.look.face(state).is_some())
                && is(when.wide, place.width >= place.height)
                && reaches(when.min_width, place.width)
                && reaches(when.min_height, place.height)
                && when.room.as_ref().is_none_or(|room| {
                    self.short >= self.length(room, self.short, self.long, frame.scatter)
                })
                && when.min_outline.is_none_or(|least| self.outline >= least)
                && when.max_outline.is_none_or(|most| self.outline <= most)
                && when
                    .family
                    .is_none_or(|family| family == self.subject.look.family)
                && is(when.first_cell, frame.cell < ends)
                && is(when.last_cell, frame.cell + ends >= frame.cells)
                && is(when.busy, busy())
                && is(when.marks, title.is_none_or(|title| title.marks))
        })
    }

    /// Logical pixels at 100% text in painter units, as whole logical pixels, and never nothing.
    fn logical(&self, px: f32) -> i32 {
        let whole = (px.abs() * self.scale / self.unit as f32 + 0.5).floor() as i32;
        let whole = if px == 0.0 { 0 } else { whole.max(1) };
        if px < 0.0 {
            (-whole).saturating_mul(self.unit)
        } else {
            whole.saturating_mul(self.unit)
        }
    }

    /// A length in painter units, its parts rounded the way the built-in skins round theirs, so
    /// that hairlines stay on the logical pixel grid.
    fn length(&self, length: &Length, along: i32, across: i32, scatter: u32) -> i32 {
        self.count_length();
        let jitter = length.jitter.as_deref();
        let drawn = jitter.map_or(0, |jitter| jitter.drawn(scatter));
        let scattered = jitter.map_or(0.0, |jitter| f64::from(jitter.share) * f64::from(drawn));
        let sides = [
            (length.share, along),
            (length.cross, across),
            (length.short, self.short),
            (length.long, self.long),
        ];
        let shares = sides
            .iter()
            .map(|(share, side)| f64::from(*share) * f64::from(*side))
            .sum::<f64>()
            + scattered * f64::from(along);
        let shares = if scattered == 0.0 && sides.iter().all(|(share, _)| share.fract() == 0.0) {
            shares as i32
        } else {
            ((shares / f64::from(self.unit) + ROUNDING).floor() as i32).saturating_mul(self.unit)
        };
        let units = |value: f32| (value as i32).saturating_mul(self.unit);
        let mut value = shares
            .saturating_add(self.logical(length.px))
            .saturating_add(units((length.corner * self.corner).ceil()))
            .saturating_add(units((length.edge * self.edge()).round()))
            .saturating_add(units((length.outline * self.outline).round()))
            .saturating_add(units((length.bevel * self.bevel(length)).round()))
            .saturating_add(units((length.code * self.code(length)).round()));
        if let Some(jitter) = jitter.filter(|_| drawn > 0) {
            value = value.saturating_add(self.logical(jitter.px * drawn as f32));
        }
        let nested = |part: &Length| self.length(part, along, across, scatter);
        value = part_of(&length.cap).map_or(value, |cap| value.min(nested(cap)));
        value = part_of(&length.floor).map_or(value, |floor| value.max(nested(floor)));
        value = length
            .least
            .map_or(value, |least| value.max(self.logical(least)));
        value = length
            .most
            .map_or(value, |most| value.min(self.logical(most)));
        value = part_of(&length.plus).map_or(value, |plus| value.saturating_add(nested(plus)));
        part_of(&length.less).map_or(value, |less| value.saturating_sub(nested(less)))
    }

    /// A length in logical pixels, unrounded: what corners and outlines are measured in.
    fn exact(&self, length: &Length, along: i32, across: i32, scatter: u32) -> f32 {
        self.count_length();
        let unit = self.unit as f32;
        let text = self.text();
        let jitter = length.jitter.as_deref();
        let drawn = jitter.map_or(0.0, |jitter| jitter.drawn(scatter) as f32);
        let (share, px) = jitter.map_or((0.0, 0.0), |jitter| (jitter.share, jitter.px));
        let mut value = ((length.share + share * drawn) * along as f32
            + length.cross * across as f32
            + length.short * self.short as f32
            + length.long * self.long as f32)
            / unit
            + (length.px + px * drawn) * text
            + length.corner * self.corner
            + length.edge * self.edge()
            + length.outline * self.outline
            + length.bevel * self.bevel(length)
            + length.code * self.code(length);
        let nested = |part: &Length| self.exact(part, along, across, scatter);
        value = part_of(&length.cap).map_or(value, |cap| value.min(nested(cap)));
        value = part_of(&length.floor).map_or(value, |floor| value.max(nested(floor)));
        value = length.least.map_or(value, |least| value.max(least * text));
        value = length.most.map_or(value, |most| value.min(most * text));
        value += part_of(&length.plus).map_or(0.0, nested);
        value - part_of(&length.less).map_or(0.0, nested)
    }

    fn edge(&self) -> f32 {
        self.subject.look.edge.map_or(0.0, |edge| edge.width)
    }

    fn bevel(&self, length: &Length) -> f32 {
        if length.bevel == 0.0 {
            0.0
        } else {
            self.subject.look.bevel_in(self.theme).width
        }
    }

    fn code(&self, length: &Length) -> f32 {
        if length.code == 0.0 {
            0.0
        } else {
            readout_code_width(self.theme) as f32
        }
    }

    fn focus_inset(&self, focus: &FocusOutline) -> i32 {
        self.length(&focus.inset, self.short, self.long, 0)
            .clamp(0, self.logical(MAX_FOCUS_INSET))
    }

    fn rect(&self, rect: &RectExpr, frame: &Frame) -> Area {
        inside(self.measured(rect, frame), frame.bounds)
    }

    /// The box an expression describes, also where it reaches past the place.
    fn measured(&self, rect: &RectExpr, frame: &Frame) -> Area {
        let place = frame.place;
        let length = |length: &Length, along: i32, across: i32| {
            self.length(length, along, across, frame.scatter)
        };
        let trim_x = length(&rect.trim_x, place.width, place.height);
        let trim_y = length(&rect.trim_y, place.height, place.width);
        let (x, y) = (
            place.x.saturating_add(trim_x),
            place.y.saturating_add(trim_y),
        );
        let left_of = |extent: i32, trim: i32| extent.saturating_sub(trim.saturating_mul(2)).max(0);
        let (width, height) = (left_of(place.width, trim_x), left_of(place.height, trim_y));
        let along = |align: Anchor, at: i32, extent: i32, offset: i32, size: i32| match align {
            Anchor::Start => at.saturating_add(offset),
            Anchor::Center => at
                .saturating_add(extent.saturating_sub(size) / 2)
                .saturating_add(offset),
            Anchor::End => at
                .saturating_add(extent)
                .saturating_sub(size)
                .saturating_sub(offset),
        };
        let (w, h) = (
            length(&rect.width, width, height).max(0),
            length(&rect.height, height, width).max(0),
        );
        let left = along(rect.align_x, x, width, length(&rect.x, width, height), w);
        let top = along(rect.align_y, y, height, length(&rect.y, height, width), h);
        Area::new(left, top, w, h)
    }

    fn band(
        &self,
        side: Side,
        [thickness, offset, start, end]: [&Length; 4],
        frame: &Frame,
    ) -> Area {
        let Area {
            x,
            y,
            width,
            height,
        } = frame.place;
        let length = |length: &Length, along: i32, across: i32| {
            self.length(length, along, across, frame.scatter)
        };
        let flat = matches!(side, Side::Top | Side::Bottom);
        // Depth is measured away from the side, length along it.
        let (depth, along) = if flat {
            (height, width)
        } else {
            (width, height)
        };
        let thickness = length(thickness, depth, along).max(0);
        let offset = length(offset, depth, along);
        let start = length(start, along, depth);
        let long = along
            .saturating_sub(start)
            .saturating_sub(length(end, along, depth));
        let far = |extent: i32| extent.saturating_sub(offset).saturating_sub(thickness);
        let area = match side {
            Side::Top => Area::new(
                x.saturating_add(start),
                y.saturating_add(offset),
                long,
                thickness,
            ),
            Side::Bottom => Area::new(
                x.saturating_add(start),
                y.saturating_add(far(height)),
                long,
                thickness,
            ),
            Side::Left => Area::new(
                x.saturating_add(offset),
                y.saturating_add(start),
                thickness,
                long,
            ),
            Side::Right => Area::new(
                x.saturating_add(far(width)),
                y.saturating_add(start),
                thickness,
                long,
            ),
        };
        inside(area, frame.bounds)
    }

    fn points(&self, points: &[PointExpr], frame: &Frame) -> Vec<Point> {
        let (place, scatter) = (frame.place, frame.scatter);
        points
            .iter()
            .map(|point| {
                let unit = self.unit as f32;
                let x = self.exact(&point.x, place.width, place.height, scatter);
                let y = self.exact(&point.y, place.height, place.width, scatter);
                Point::new(place.x as f32 + x * unit, place.y as f32 + y * unit)
            })
            .collect()
    }

    fn corners(&self, corners: &CornersExpr, area: Area, scatter: u32) -> Corners {
        let shorter = area.width.min(area.height);
        let size = || {
            self.exact(&corners.size, shorter, shorter, scatter)
                .max(0.0)
        };
        let all = match corners.form {
            CornerForm::Square => return Corners::SQUARE,
            CornerForm::Look => self.subject.look.corners,
            CornerForm::Themed => Corners::all(Corner::themed(&self.theme.shape, size())),
            CornerForm::Round => Corners::all(Corner::Round(size())),
            CornerForm::Cut => Corners::all(Corner::Cut(size())),
            CornerForm::Scoop => Corners::all(Corner::Scoop(size())),
        };
        all.only(corners.keep)
    }

    fn glow(&self, glow: &GlowExpr, cell: usize) -> Option<Glow> {
        let color = self.color(&glow.color, cell);
        let text = self.text();
        let look = self.subject.look.glow.unwrap_or(Glow {
            offset: [0.0; 2],
            blur: 0.0,
            spread: 0.0,
            color,
        });
        let cast = |own: f32, times: f32, look: f32| {
            let look = if times == 0.0 { 0.0 } else { look * times };
            let cast = own * text + look;
            if cast.is_finite() {
                cast.clamp(-MAX_CAST, MAX_CAST)
            } else {
                0.0
            }
        };
        (color.alpha() > 0).then(|| Glow {
            offset: [0, 1].map(|axis| cast(glow.offset[axis], glow.look_offset, look.offset[axis])),
            blur: cast(glow.blur, glow.look_blur, look.blur).max(glow.least_blur * text),
            spread: cast(glow.spread, glow.look_spread, look.spread),
            color,
        })
    }

    /// Logical pixels.
    fn blur(&self, own: f32, times: f32) -> f32 {
        let look = if times == 0.0 {
            0.0
        } else {
            self.subject.look.blur * times
        };
        let blur = own * self.text() + look;
        if blur.is_finite() {
            blur.clamp(0.0, MAX_CAST)
        } else {
            0.0
        }
    }

    fn fill_of(&self, fill: &FillExpr, cell: usize) -> Fill {
        let pair =
            |colors: &[ColorExpr; 2]| [self.color(&colors[0], cell), self.color(&colors[1], cell)];
        match fill {
            FillExpr::Solid(color) => Fill::Solid(self.color(color, cell)),
            FillExpr::Linear { from, to, colors } => Fill::Linear {
                from: *from,
                to: *to,
                colors: pair(colors),
            },
            FillExpr::Radial {
                center,
                radius,
                colors,
            } => Fill::Radial {
                center: *center,
                radius: *radius,
                colors: pair(colors),
            },
        }
    }

    fn color(&self, color: &ColorExpr, cell: usize) -> Color {
        self.color_for(color, cell, false)
    }

    /// `plain` takes what a control's look or surface may change from the theme instead.
    fn color_for(&self, color: &ColorExpr, cell: usize, plain: bool) -> Color {
        let look = self.subject.look;
        let face = || look.face(self.subject.state);
        let faced = |own: Option<Color>| own.or_else(face).unwrap_or(Color::TRANSPARENT);
        let shell = &self.theme.palette.shell;
        let widgets = &self.theme.palette.widgets;
        let on_shell = plain || look.family == Family::Shell;
        let bevel = || {
            if plain {
                Bevel::of(self.theme)
            } else {
                look.bevel_in(self.theme)
            }
        };
        let of = |color: &ColorExpr| self.color_for(color, cell, plain);
        match color {
            ColorExpr::Transparent => Color::TRANSPARENT,
            ColorExpr::Face => faced(None),
            ColorExpr::Rest => faced(look.rest),
            ColorExpr::Hover => faced(look.hover),
            ColorExpr::Pressed => faced(look.pressed),
            ColorExpr::Selected => faced(look.selected),
            ColorExpr::Disabled => faced(look.disabled),
            ColorExpr::Attention => faced(self.subject.attention),
            ColorExpr::Border => look.edge.map_or(Color::TRANSPARENT, |edge| edge.color),
            ColorExpr::Focus => look
                .focus
                .filter(|_| !plain)
                .map_or(shell.focus_border, |focus| focus.color),
            ColorExpr::Mark => look.mark,
            ColorExpr::Highlight => bevel().light,
            ColorExpr::Shadow => bevel().shade,
            ColorExpr::Glow => look.glow.map_or(Color::TRANSPARENT, |glow| glow.color),
            ColorExpr::Accent => self
                .subject
                .accent
                .filter(|_| !plain)
                .unwrap_or(shell.focus_border),
            ColorExpr::Secondary => shell.remote_control,
            ColorExpr::Success => shell.status_active,
            ColorExpr::Warning => shell.status.warning,
            ColorExpr::Error => shell.status.error,
            ColorExpr::Text if on_shell => shell.text,
            ColorExpr::Text => widgets.shared_text,
            ColorExpr::Panel if on_shell => shell.panel,
            ColorExpr::Panel => widgets.shared_background,
            ColorExpr::Page if on_shell => shell.file_page,
            ColorExpr::Page => widgets.shared_paper,
            ColorExpr::Literal(color) => *color,
            ColorExpr::Theme(color) => self.color_for(color, cell, true),
            ColorExpr::Mix(from, to, share) => blend(of(from), of(to), *share),
            ColorExpr::WithAlpha(color, alpha) => {
                of(color).with_alpha((alpha * 255.0).round() as u8)
            }
            ColorExpr::Shade(color, share) => {
                let color = of(color);
                let towards = if *share < 0.0 { 0 } else { 255 };
                blend(
                    color,
                    Color::rgba(towards, towards, towards, color.alpha()),
                    share.abs(),
                )
            }
            ColorExpr::Cycle(colors) => colors
                .get(cell % colors.len().max(1))
                .map_or(Color::TRANSPARENT, of),
        }
    }
}

fn part_of(part: &Option<Box<Length>>) -> Option<&Length> {
    part.as_deref()
}

struct Run<'a> {
    painter: &'a mut dyn Painter,
    at: Measure<'a>,
    standard: Option<Standard<'a>>,
    calls: u32,
    /// Marks the control's patterns may still lay down.
    tiled: u32,
    evaluated: u32,
    pixels: Pixels,
    drew: bool,
    /// Whether the ground a press lands on is there, the standard skin's or the recipe's own.
    grounded: bool,
    /// Whether art was laid where the standard skin's keyboard outline is, or instead of it.
    covered: bool,
    focus: Option<&'a FocusOutline>,
}

impl<'a> Run<'a> {
    fn new(
        painter: &'a mut dyn Painter,
        theme: &'a Theme,
        subject: &'a Subject<'a>,
        standard: Option<Standard<'a>>,
    ) -> Self {
        let unit = painter.unit().max(1);
        let at = Measure::new(theme, subject, unit);
        let pixels = Pixels::new(painter, unit, subject);
        // A control that has drawn its base, or has no ground of its own, needs none.
        let grounded = standard.is_none()
            || !has_ground(subject.kind)
            || !subject
                .whole
                .first()
                .is_some_and(|area| subject.look.shaped(*area, subject.state).is_some());
        let reserved = if subject.frame.is_some() {
            RESERVED_FRAME_CALLS
        } else {
            RESERVED_CALLS
        };
        let (short, long) = (i64::from(at.short / unit), i64::from(at.long / unit));
        let tiled = (short * long / TILED_PIXELS)
            .max(long)
            .clamp(i64::from(TILED_LEAST), i64::from(MAX_TILED)) as u32;
        Self {
            painter,
            at,
            standard,
            calls: MAX_CALLS - reserved,
            tiled,
            evaluated: MAX_EVALUATED,
            pixels,
            drew: false,
            grounded,
            covered: false,
            focus: None,
        }
    }

    fn recipe(&mut self, recipe: &'a SkinRecipe) {
        self.focus = recipe.focus.as_ref();
        let whole = self.at.subject.whole;
        for op in &recipe.ops {
            if matches!(op.draw, Draw::Standard) {
                // At most one, so no budget spent before it can leave it out. Where the base
                // already stands it adds nothing.
                let place = whole.first().copied().or(self.at.subject.thumb);
                if self
                    .at
                    .applies(&op.when, &Frame::of(place.unwrap_or_default()))
                {
                    self.draw_standard();
                    self.drew = true;
                }
                continue;
            }
            if op.within == Place::Whole {
                for area in whole {
                    self.op(op, &Frame::of(*area));
                }
            } else if let Some((place, bounds)) = self.at.part(op.within) {
                self.op(
                    op,
                    &Frame {
                        bounds,
                        ..Frame::of(place)
                    },
                );
            }
        }
        if !self.drew {
            self.draw_standard();
        } else if self.covered && self.at.subject.state.focused {
            self.outline_focus();
        }
    }

    /// Draws the keyboard outline over a recipe's art, the way the standard skin does: in a colour
    /// of its own, or for a control that only recolours its outline, as that outline.
    fn outline_focus(&mut self) {
        let Subject {
            kind, look, whole, ..
        } = *self.at.subject;
        // Title bars use `State::focused` to mean the active window rather than a keyboard focus
        // ring; their `whole` ends before the buttons and keeps `look.edge` for `ColorExpr::Border`.
        if kind == Kind::TitleBar {
            return;
        }
        let alone = self.at.subject.thumb.filter(|_| whole.is_empty());
        let unit = self.at.unit;
        let inset = self.focus.map_or(0, |focus| self.at.focus_inset(focus));
        let corners = self.focus.and_then(|focus| focus.corners.as_ref());
        self.painter.part(Part::Edge);
        for area in whole.iter().copied().chain(alone) {
            let width = look.focus.or(look.edge).map_or(0.0, |edge| edge.width);
            // The outline keeps its whole depth on every side, and something inside it.
            let ring = (width.max(0.0).ceil() as i32).saturating_mul(unit);
            let room = area.width.min(area.height).saturating_sub(unit);
            let spare = room.saturating_sub(ring.saturating_mul(2)) / 2;
            let inset = inset.min(spare / unit * unit).max(0);
            let area = area.inset(inset);
            if let Some(focus) = look.focus {
                self.painter
                    .outline(area, focus.width as i32 * unit, focus.color);
            } else if let Some(edge) = look.edge {
                let corners = corners.map_or_else(
                    || {
                        let own = super::controls::outline_corners(kind, area, look);
                        shrunk(own, inset as f32 / unit as f32)
                    },
                    |corners| self.at.corners(corners, area, 0),
                );
                self.painter.shaped(&Shaped {
                    area,
                    corners,
                    fill: Fill::Solid(Color::TRANSPARENT),
                    edge: Some(edge),
                    glow: None,
                });
            }
        }
    }

    /// At most once: a second call finds it taken.
    fn draw_standard(&mut self) {
        if let Some(standard) = self.standard.take() {
            standard(&mut *self.painter);
            self.grounded = true;
            self.covered = false;
        }
    }

    fn op(&mut self, op: &RecipeOp, frame: &Frame) {
        if self.evaluated == 0 || self.at.measured.get() > MAX_MEASURED {
            return;
        }
        self.evaluated -= 1;
        if !self.at.applies(&op.when, frame) {
            return;
        }
        if frame.place.is_empty() || frame.bounds.is_empty() {
            return;
        }
        let cell = frame.cell;
        match &op.draw {
            Draw::Standard => {}
            Draw::Box {
                rect,
                corners,
                fill,
                edge,
                glow,
            } => {
                let area = self.at.rect(rect, frame);
                let corners = self.at.corners(corners, area, frame.scatter);
                let fill = fill
                    .as_ref()
                    .map_or(Fill::Solid(Color::TRANSPARENT), |fill| {
                        self.at.fill_of(fill, cell)
                    });
                let edge = edge.as_ref().and_then(|edge| {
                    let width = self
                        .at
                        .exact(&edge.width, area.width, area.height, frame.scatter);
                    let color = self.at.color(&edge.color, cell);
                    (width > 0.0 && color.alpha() > 0).then(|| Edge::new(width, color))
                });
                let glow = glow.as_ref().and_then(|glow| self.at.glow(glow, cell));
                self.shaped(&Shaped {
                    area,
                    corners,
                    fill,
                    edge,
                    glow,
                });
            }
            Draw::EdgeBand {
                side,
                thickness,
                offset,
                start,
                end,
                color,
            } => {
                let area = self.at.band(*side, [thickness, offset, start, end], frame);
                let color = self.at.color(color, cell);
                self.fill(Part::Edge, area, color);
            }
            Draw::Line {
                points,
                closed,
                width,
                color,
            } => {
                let points = self.at.points(points, frame);
                let color = self.at.color(color, cell);
                let width = (width * self.at.text()).max(0.0);
                self.line(&points, *closed, width, color, frame.bounds);
            }
            Draw::Polygon { points, color } => {
                let points = clipped_polygon(self.at.points(points, frame), frame.bounds);
                let color = self.at.color(color, cell);
                self.polygon(&points, color);
            }
            Draw::Repeat {
                rect,
                axis,
                cells,
                gap,
                gap_color,
                ops,
            } => {
                let region = self.at.rect(rect, frame);
                let gap_color = gap_color.as_ref().map(|color| self.at.color(color, cell));
                self.repeat(region, *axis, cells, gap, gap_color, ops, frame.scatter);
            }
            Draw::Group { rect, ops } => {
                let inner = Frame {
                    place: self.at.measured(rect, frame),
                    ..*frame
                };
                for op in ops {
                    self.op(op, &inner);
                }
            }
            Draw::Backdrop {
                rect,
                corners,
                blur,
                look_blur,
                tint,
            } => {
                let area = self.at.rect(rect, frame);
                let corners = self.at.corners(corners, area, frame.scatter);
                let tint = self.at.color(tint, cell);
                let blur = self.at.blur(*blur, *look_blur);
                if !area.is_empty()
                    && self.pixels.shade(area, blur, self.at.unit)
                    && self.spend(SOFT_CALLS)
                {
                    self.painter.part(Part::State);
                    self.painter.backdrop(area, corners, blur, tint);
                }
            }
            Draw::Tiles {
                rect,
                across,
                down,
                marks,
            } => {
                let region = self.at.rect(rect, frame);
                let least = self.at.unit.saturating_mul(MIN_TILE as i32);
                let period = |length: &Option<Length>, along: i32, across: i32| {
                    let length = length.as_ref()?;
                    Some(self.at.length(length, along, across, 0).max(least))
                };
                let periods = [
                    period(across, region.width, region.height),
                    period(down, region.height, region.width),
                ];
                self.tiles(region, periods, marks);
            }
            Draw::Icon { rect, color } => {
                let Some(icon) = self.at.subject.icon else {
                    return;
                };
                let area = self.at.rect(rect, frame);
                // An icon is as large as its box's shorter side.
                let over = area.width.min(area.height) - self.at.logical(MAX_ICON);
                let area = area.inset(over.max(0) / 2);
                let color = self.at.color(color, cell);
                if !area.is_empty()
                    && color.alpha() > 0
                    && self.pixels.icon(area)
                    && self.spend(SOFT_CALLS)
                {
                    self.painter.part(Part::Mark);
                    self.painter.icon(area, icon, color);
                }
            }
            Draw::Code { rect, align, color } => {
                let code = self.at.subject.title.as_ref().and_then(|t| t.live.code);
                let area = self.at.rect(rect, frame);
                let color = self.at.color(color, cell);
                if let Some(code) = code.filter(|_| !area.is_empty() && color.alpha() > 0) {
                    if self.spend(SOFT_CALLS) {
                        self.painter.part(Part::Label);
                        self.painter.text(
                            area,
                            &Text {
                                text: &readout_code(code),
                                style: readout_style(self.at.theme),
                                color,
                                align: match align {
                                    Anchor::Start => Align::Start,
                                    Anchor::Center => Align::Center,
                                    Anchor::End => Align::End,
                                },
                                face: FaceRole::Monospace,
                            },
                        );
                    }
                }
            }
            Draw::Trace { rect, gap, color } => {
                let area = self.at.rect(rect, frame);
                let gap = self
                    .at
                    .length(gap, area.width, area.height, frame.scatter)
                    .max(0);
                let color = self.at.color(color, cell);
                self.trace(area, gap, color);
            }
            Draw::Sweep {
                strip,
                steps,
                strength,
                color,
            } => {
                let place = frame.place;
                let strip = self
                    .at
                    .length(strip, place.width, place.height, frame.scatter);
                let color = self.at.color(color, cell);
                self.sweep(place, strip, *steps as i32, *strength, color);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn repeat(
        &mut self,
        region: Area,
        axis: Axis,
        cells: &Cells,
        gap: &Length,
        gap_color: Option<Color>,
        ops: &[RecipeOp],
        scatter: u32,
    ) {
        if region.is_empty() || self.calls == 0 {
            return;
        }
        let (extent, across) = match axis {
            Axis::X => (region.width, region.height),
            Axis::Y => (region.height, region.width),
        };
        let length = |length: &Length| self.at.length(length, extent, across, scatter);
        let gap = length(gap).max(0);
        let (size, counted) = match cells {
            Cells::Count(_) => (0, extent),
            Cells::Every { size } => (length(size), extent),
            Cells::About { size, of, .. } => (length(size), of.as_ref().map_or(extent, length)),
        };
        let laid: Vec<_> =
            laid_out(extent, counted.max(0), gap, self.at.unit, cells, size).collect();
        let count = laid.len();
        for (cell, (at, size)) in laid.into_iter().enumerate() {
            if self.calls == 0 || self.evaluated == 0 {
                return;
            }
            let part = |at: i32, size: i32| match axis {
                Axis::X => Area {
                    x: region.x + at,
                    width: size,
                    ..region
                },
                Axis::Y => Area {
                    y: region.y + at,
                    height: size,
                    ..region
                },
            };
            let frame = Frame {
                place: part(at, size),
                bounds: region,
                cell,
                cells: count,
                scatter: scatter.wrapping_mul(MAX_REPEAT).wrapping_add(cell as u32),
            };
            for op in ops {
                self.op(op, &frame);
            }
            let after = at + size;
            if let (Some(color), true) = (gap_color, gap > 0 && after < extent) {
                self.evaluated = self.evaluated.saturating_sub(1);
                self.fill(Part::Edge, part(after, gap.min(extent - after)), color);
            }
        }
    }

    /// Lays a pattern down mark by mark, each as fills alone.
    fn tiles(&mut self, region: Area, [across, down]: [Option<i32>; 2], marks: &[TileMark]) {
        if region.is_empty() {
            return;
        }
        let tile = Area::new(
            0,
            0,
            across.unwrap_or(region.width),
            down.unwrap_or(region.height),
        );
        let laid: Vec<_> = marks
            .iter()
            .filter_map(|mark| {
                self.evaluated = self.evaluated.saturating_sub(1);
                let frame = Frame::of(tile);
                let color = self.at.color(&mark.color, 0);
                let rect = if mark.crossing {
                    // No larger than its tile, so that one mark never lies on the next.
                    let mark = self.at.measured(&mark.rect, &frame);
                    Area {
                        width: mark.width.min(tile.width),
                        height: mark.height.min(tile.height),
                        ..mark
                    }
                } else {
                    self.at.rect(&mark.rect, &frame)
                };
                (!rect.is_empty() && color.alpha() > 0).then_some((mark.crossing, rect, color))
            })
            .collect();
        let unit = self.at.unit;
        // Every mark stands as many tiles apart as the others, so the pattern keeps its shape
        // where there are too many of them, and its place on the surface.
        for stretch in (0..31).map(|doubled| 1_i64 << doubled) {
            let placed: Vec<_> = laid
                .iter()
                .map(|(crossing, rect, color)| {
                    let columns = Stations::new(
                        (region.x, region.right()),
                        across,
                        stretch,
                        (rect.x, rect.width),
                        crossing.then_some(unit),
                    );
                    let rows = Stations::new(
                        (region.y, region.bottom()),
                        down,
                        stretch,
                        (rect.y, rect.height),
                        crossing.then_some(unit),
                    );
                    (columns, rows, *color)
                })
                .collect();
            let wanted: i64 = placed
                .iter()
                .map(|(columns, rows, _)| columns.count.saturating_mul(rows.count))
                .fold(0, i64::saturating_add);
            if wanted > i64::from(self.tiled) {
                continue;
            }
            if wanted == 0 {
                return;
            }
            self.tiled -= wanted as u32;
            self.begin();
            self.painter.part(Part::State);
            for (columns, rows, color) in placed {
                for (y, height) in rows.iter() {
                    for (x, width) in columns.iter() {
                        self.painter.fill(Area::new(x, y, width, height), color);
                    }
                }
            }
            return;
        }
    }

    fn trace(&mut self, area: Area, gap: i32, color: Color) {
        let Some(title) = self.at.subject.title.as_ref() else {
            return;
        };
        if area.is_empty() {
            return;
        }
        let activity = title.live.activity;
        let samples = &activity[activity.len().saturating_sub(MAX_TITLE_ACTIVITY)..];
        let cells = Cells::Count(MAX_TITLE_ACTIVITY as u32);
        let bars: Vec<_> = laid_out(area.width, area.width, gap, self.at.unit, &cells, 0).collect();
        for ((at, width), sample) in bars
            .into_iter()
            .skip(MAX_TITLE_ACTIVITY - samples.len())
            .zip(samples)
        {
            let height = (i64::from(*sample) * i64::from(area.height) / 255) as i32;
            let bar = Area {
                x: area.x + at,
                y: area.bottom() - height,
                width,
                height,
            };
            self.fill(Part::Mark, bar, color);
        }
    }

    fn sweep(&mut self, place: Area, strip: i32, steps: i32, strength: f32, color: Color) {
        let scan = self
            .at
            .subject
            .title
            .as_ref()
            .and_then(|title| title.live.scan);
        let Some(scan) = scan.filter(|scan| (0.0..=1.0).contains(scan) && !reduced_motion()) else {
            return;
        };
        let unit = self.at.unit;
        let strip = strip.max(unit);
        let band = strip.saturating_mul(steps).saturating_mul(2);
        let travel = place.width.saturating_add(band) as f32;
        let start = place
            .x
            .saturating_sub(band)
            .saturating_add((scan * travel) as i32 / unit * unit);
        for index in 0..steps * 2 {
            let rank = if index < steps {
                index + 1
            } else {
                steps * 2 - index
            };
            let share = strength * rank as f32 / steps as f32;
            let area = Area {
                x: start.saturating_add(index.saturating_mul(strip)),
                width: strip,
                ..place
            };
            self.fill(
                Part::State,
                inside(area, place),
                blend(Color::TRANSPARENT, color, share),
            );
        }
    }

    /// Says something is about to be drawn, laying the ground first that a press lands on.
    fn begin(&mut self) {
        self.drew = true;
        self.covered = true;
        if !self.grounded {
            self.grounded = true;
            self.painter.part(Part::Ground);
            for area in self.at.subject.whole {
                self.painter.fill(*area, Color::TRANSPARENT);
            }
        }
    }

    /// Takes `calls` out of what is left, or refuses once too little is.
    fn spend(&mut self, calls: u32) -> bool {
        let Some(left) = self.calls.checked_sub(calls) else {
            return false;
        };
        self.calls = left;
        self.begin();
        true
    }

    fn fill(&mut self, part: Part, area: Area, color: Color) {
        if !area.is_empty() && color.alpha() > 0 && self.spend(1) {
            self.painter.part(part);
            self.painter.fill(area, color);
        }
    }

    /// The box with what it may cast where it stands. A capture's frame casts nothing, and a title
    /// bar's art nothing that leaves the strip before its buttons.
    fn lit(&self, mut shaped: Shaped) -> Shaped {
        let Subject { kind, whole, .. } = *self.at.subject;
        let stays = |glow: Glow| match kind {
            Kind::CaptureOutline => false,
            Kind::TitleBar => whole
                .first()
                .is_some_and(|clear| cast_stays(shaped.area, glow, *clear, self.at.unit)),
            _ => true,
        };
        shaped.glow = shaped.glow.filter(|glow| stays(*glow));
        shaped
    }

    fn shaped(&mut self, shaped: &Shaped) {
        if shaped.area.is_empty() {
            return;
        }
        let shaped = &self.lit(*shaped);
        let seen = match shaped.fill {
            Fill::Solid(color) => color.alpha() > 0,
            Fill::Linear { colors, .. } | Fill::Radial { colors, .. } => {
                colors.iter().any(|color| color.alpha() > 0)
            }
        };
        if !seen && shaped.edge.is_none() && shaped.glow.is_none() {
            return;
        }
        if let (true, None, Some(color)) = (shaped.is_plain(), shaped.edge, shaped.fill.solid()) {
            self.fill(Part::State, shaped.area, color);
            return;
        }
        let bleed = shaped.glow.map_or(0.0, |glow| {
            let offset = glow.offset[0].abs().max(glow.offset[1].abs());
            offset + glow.spread.max(0.0) + glow.blur
        });
        let calls = if shaped.glow.is_some() {
            SOFT_CALLS
        } else {
            SHAPED_CALLS
        };
        if self.pixels.shade(shaped.area, bleed, self.at.unit) && self.spend(calls) {
            self.painter
                .part(if seen { Part::State } else { Part::Edge });
            let inner = self
                .at
                .subject
                .frame
                .filter(|_| shaped.glow.is_some())
                .map(|frame| frame.outer.inset(frame.depth))
                .filter(|inner| !inner.is_empty());
            if inner.is_some() {
                self.painter.cast_outside(inner);
            }
            self.painter.shaped(shaped);
            if inner.is_some() {
                self.painter.cast_outside(None);
            }
        }
    }

    fn line(&mut self, points: &[Point], closed: bool, width: f32, color: Color, bounds: Area) {
        if points.len() < 2 || width <= 0.0 || color.alpha() == 0 {
            return;
        }
        // Keep the round caps inside as well.
        let reach = width * self.at.unit as f32 / 2.0;
        let room = (bounds.width.min(bounds.height)) as f32 / 2.0;
        let reach = reach.min(room);
        let cut = [
            bounds.x as f32 + reach,
            bounds.y as f32 + reach,
            bounds.right() as f32 - reach,
            bounds.bottom() as f32 - reach,
        ];
        let last = closed.then(|| [points[points.len() - 1], points[0]]);
        for [from, to] in points.windows(2).map(|pair| [pair[0], pair[1]]).chain(last) {
            let Some((from, to)) = clipped_segment(from, to, cut) else {
                continue;
            };
            if from.x == to.x || from.y == to.y {
                self.fill(
                    Part::Edge,
                    inside(self.straight(from, to, width), bounds),
                    color,
                );
            } else if self
                .pixels
                .slope(&[from, to], width * self.at.unit as f32, false)
                && self.spend(SHAPED_CALLS)
            {
                self.painter.part(Part::Edge);
                self.painter.stroke(from, to, width, color);
            }
        }
    }

    /// A level or upright line as the box it fills, on whole logical pixels.
    fn straight(&self, from: Point, to: Point, width: f32) -> Area {
        let unit = self.at.unit as f32;
        let thick = width.round().max(1.0) * unit;
        let snap = |value: f32| ((value / unit).round() * unit) as i32;
        let span = |a: f32, b: f32| (snap(a.min(b)), snap(a.max(b)));
        if from.y == to.y {
            let (left, right) = span(from.x, to.x);
            Area::new(left, snap(from.y - thick / 2.0), right - left, thick as i32)
        } else {
            let (top, bottom) = span(from.y, to.y);
            Area::new(snap(from.x - thick / 2.0), top, thick as i32, bottom - top)
        }
    }

    fn polygon(&mut self, points: &[Point], color: Color) {
        if points.len() >= 3
            && color.alpha() > 0
            && self.pixels.slope(points, 0.0, true)
            && self.spend(SHAPED_CALLS)
        {
            self.painter.part(Part::State);
            self.painter.polygon(points, color);
        }
    }
}

/// Where one mark of a pattern stands along one axis, between two ends of its box.
struct Stations {
    from: i64,
    to: i64,
    first: i64,
    apart: i64,
    count: i64,
    size: i64,
    /// How far before its point a mark centred on one starts.
    centred: Option<i64>,
}

impl Stations {
    /// A mark `size` long at `at` in each tile, the tiles `period` long and `stretch` of those
    /// apart; with `crossing`, centred on the corners of the tiles in steps of that unit.
    fn new(
        (from, to): (i32, i32),
        period: Option<i32>,
        stretch: i64,
        (at, size): (i32, i32),
        crossing: Option<i32>,
    ) -> Self {
        let [from, to, at, size] = [from, to, at, size].map(i64::from);
        let single = |first: i64, size: i64| Self {
            from,
            to,
            first,
            apart: 1,
            count: 1,
            size,
            centred: None,
        };
        let Some(period) = period.map(i64::from) else {
            return single(from + at, size);
        };
        if crossing.is_none() && at == 0 && size >= period {
            return single(from, to - from);
        }
        let apart = period * stretch;
        // The least whole number of tiles that comes to `length`.
        let tiles =
            |length: i64| length.div_euclid(apart) + i64::from(length.rem_euclid(apart) > 0);
        let (first, end, centred) = match crossing.map(i64::from) {
            Some(unit) => (tiles(from), tiles(to), Some(size / unit / 2 * unit)),
            // From the first whose end is past the start of the box.
            None => (tiles(from - at - size + 1), tiles(to - at), None),
        };
        Self {
            from,
            to,
            first: first * apart + if crossing.is_none() { at } else { 0 },
            apart,
            count: (end - first).max(0),
            size,
            centred,
        }
    }

    /// Where each stands and how much of it lies in the box.
    fn iter(&self) -> impl Iterator<Item = (i32, i32)> + '_ {
        (0..self.count).filter_map(|index| {
            let at = self.first + index * self.apart;
            let (start, end) = match self.centred {
                Some(before) => {
                    let start = (at - before).max(self.from);
                    (start, start + self.size)
                }
                None => (at.max(self.from), at + self.size),
            };
            let size = end.min(self.to) - start;
            (size > 0).then_some((start as i32, size as i32))
        })
    }
}

/// Whether nothing `area` casts shows outside `bounds`.
fn cast_stays(area: Area, glow: Glow, bounds: Area, unit: i32) -> bool {
    let unit = unit as f32;
    let reach = (glow.spread.max(0.0) + glow.blur.max(1.0)) * unit;
    let [x, y] = glow.offset.map(|offset| offset * unit);
    area.x as f32 + x - reach >= bounds.x as f32
        && area.y as f32 + y - reach >= bounds.y as f32
        && area.right() as f32 + x + reach <= bounds.right() as f32
        && area.bottom() as f32 + y + reach <= bounds.bottom() as f32
}

/// Corners as they run `by` logical pixels further in.
fn shrunk(corners: Corners, by: f32) -> Corners {
    if by <= 0.0 {
        return corners;
    }
    Corners(corners.0.map(|corner| match corner {
        Corner::Square => Corner::Square,
        Corner::Round(size) => Corner::Round((size - by).max(0.0)),
        Corner::Cut(size) => Corner::Cut((size - by).max(0.0)),
        Corner::Scoop(size) => Corner::Scoop((size - by).max(0.0)),
    }))
}

fn inside(area: Area, bounds: Area) -> Area {
    let (x, y) = (area.x.max(bounds.x), area.y.max(bounds.y));
    Area {
        x,
        y,
        width: area.right().min(bounds.right()).saturating_sub(x).max(0),
        height: area.bottom().min(bounds.bottom()).saturating_sub(y).max(0),
    }
}

/// Where each cell starts and how long it is, at most [`MAX_REPEAT`] of them; `size` is what the
/// cells ask for, and `counted` the length about that many are to fill.
fn laid_out(
    extent: i32,
    counted: i32,
    gap: i32,
    unit: i32,
    cells: &Cells,
    size: i32,
) -> impl Iterator<Item = (i32, i32)> {
    let most = MAX_REPEAT as i32;
    let (count, pitch) = match cells {
        Cells::Count(count) => ((*count as i32).clamp(1, most), None),
        Cells::About { least, most, .. } => {
            let pitch = size.max(unit).saturating_add(gap);
            let bounds = (
                (*least).max(1) as i32,
                (*most as i32).min(MAX_REPEAT as i32),
            );
            (
                (counted / pitch).clamp(bounds.0, bounds.1.max(bounds.0)),
                None,
            )
        }
        Cells::Every { .. } => {
            let pitch = size.max(unit).saturating_add(gap);
            // Widened to whole logical pixels, so the last cell still reaches the end.
            let widest = extent.div_ceil_by(most).div_ceil_by(unit) * unit;
            let pitch = pitch.max(widest);
            (extent.div_ceil_by(pitch), Some(pitch))
        }
    };
    let shared = extent.saturating_sub(gap.saturating_mul(count - 1));
    // Too many to give every one a pixel: none is drawn rather than a smear.
    let count = if pitch.is_none() && shared < count.saturating_mul(unit) {
        0
    } else {
        count
    };
    (0..count).map(move |index| match pitch {
        Some(pitch) => {
            let at = index * pitch;
            (at, (pitch - gap).max(unit).min(extent - at))
        }
        None => {
            // In 64 bits: the gap past the last cell may lie beyond every coordinate.
            let edge = |index: i32| {
                let index = i64::from(index);
                index * i64::from(shared) / i64::from(count) + index * i64::from(gap)
            };
            let (at, next) = (edge(index), edge(index + 1));
            (at as i32, (next - i64::from(gap) - at) as i32)
        }
    })
}

trait DivCeil {
    fn div_ceil_by(self, by: Self) -> Self;
}

impl DivCeil for i32 {
    fn div_ceil_by(self, by: Self) -> Self {
        let by = by.max(1);
        self / by + i32::from(self % by > 0)
    }
}

fn extent(points: &[Point]) -> Option<(f32, f32)> {
    let first = *points.first()?;
    let (mut low, mut high) = (first, first);
    for point in points {
        low = Point::new(low.x.min(point.x), low.y.min(point.y));
        high = Point::new(high.x.max(point.x), high.y.max(point.y));
    }
    Some((high.x - low.x, high.y - low.y))
}

/// The part of a segment inside `[left, top, right, bottom]`.
fn clipped_segment(from: Point, to: Point, cut: [f32; 4]) -> Option<(Point, Point)> {
    let (run, rise) = (to.x - from.x, to.y - from.y);
    let (mut enter, mut leave) = (0.0_f32, 1.0_f32);
    for (towards, room) in [
        (-run, from.x - cut[0]),
        (run, cut[2] - from.x),
        (-rise, from.y - cut[1]),
        (rise, cut[3] - from.y),
    ] {
        if towards == 0.0 {
            if room < 0.0 {
                return None;
            }
        } else if towards < 0.0 {
            enter = enter.max(room / towards);
        } else {
            leave = leave.min(room / towards);
        }
    }
    // A level or upright line stays exactly so.
    let at = |share: f32| {
        Point::new(
            if run == 0.0 {
                from.x
            } else {
                from.x + run * share
            },
            if rise == 0.0 {
                from.y
            } else {
                from.y + rise * share
            },
        )
    };
    (enter < leave).then(|| (at(enter), at(leave)))
}

/// The part of a polygon inside `bounds`, one side of them after another.
fn clipped_polygon(mut points: Vec<Point>, bounds: Area) -> Vec<Point> {
    let sides: [(bool, f32, f32); 4] = [
        (true, bounds.x as f32, 1.0),
        (true, bounds.right() as f32, -1.0),
        (false, bounds.y as f32, 1.0),
        (false, bounds.bottom() as f32, -1.0),
    ];
    for (across, line, inward) in sides {
        let depth = |point: Point| (if across { point.x } else { point.y } - line) * inward;
        let Some(mut previous) = points.last().copied() else {
            return points;
        };
        let mut kept = Vec::with_capacity(points.len() + 1);
        for point in points {
            let (before, here) = (depth(previous), depth(point));
            if (before < 0.0) != (here < 0.0) {
                let share = before / (before - here);
                kept.push(Point::new(
                    previous.x + (point.x - previous.x) * share,
                    previous.y + (point.y - previous.y) * share,
                ));
            }
            if here >= 0.0 {
                kept.push(point);
            }
            previous = point;
        }
        points = kept;
    }
    points
}

//! Shared icon set drawn uniformly from the theme's Style via Design: shell marks use centered f32
//! `ink` predicates matching legacy pixels, and app icons use unit-square `sketch` SDFs.
//! Style::ORIGINAL leaves every shape untouched so painters cover the exact same pixels as before;
//! every Icon::all() member is tested for non-empty, in-bounds drawing under all styles.

use super::theme::{self, IconCorners, IconFill, Icons};

pub mod apps;
pub mod ink;
pub mod pages;
pub mod raster;
pub mod shell;
pub mod sketch;
#[cfg(test)]
mod tests;

pub use apps::{CommandIcon, Common, PrinterIcon};
pub use ink::Pen;
pub use pages::Page;
pub use raster::{mask, Softening};
pub use shell::{PatchMark, ProgramMark, StatusMark};
pub use sketch::{Picture, Sketch};

pub type Corners = IconCorners;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    stroke: f32,
    corners: IconCorners,
    fill: IconFill,
}

// A theme's stroke is a finite number, which equals itself.
impl Eq for Style {}

impl std::hash::Hash for Style {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.stroke.to_bits().hash(state);
        self.corners.hash(state);
        self.fill.hash(state);
    }
}

impl Default for Style {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

impl Style {
    pub const ORIGINAL: Self = Self {
        stroke: 1.0,
        corners: IconCorners::Drawn,
        fill: IconFill::Solid,
    };

    #[must_use]
    pub fn of(icons: &Icons) -> Self {
        Self {
            stroke: icons.stroke,
            corners: icons.corners,
            fill: icons.fill,
        }
    }

    #[must_use]
    pub const fn new(stroke: f32, corners: IconCorners, fill: IconFill) -> Self {
        Self {
            stroke,
            corners,
            fill,
        }
    }

    /// The style the theme this thread adopted draws the set with.
    #[must_use]
    pub fn current() -> Self {
        theme::with(|theme| Self::of(&theme.icons))
    }

    /// How much heavier than designed every line is drawn.
    #[must_use]
    pub const fn weight(&self) -> f32 {
        self.stroke
    }

    #[must_use]
    pub const fn corners(&self) -> IconCorners {
        self.corners
    }

    #[must_use]
    pub const fn fill(&self) -> IconFill {
        self.fill
    }

    /// The pen every line is drawn with, or none where each mark keeps its
    /// own.
    #[must_use]
    pub const fn pen(&self) -> Option<Pen> {
        Pen::of(self.corners)
    }

    #[must_use]
    pub fn outlines_solids(&self) -> bool {
        self.fill == IconFill::Outline
    }

    #[must_use]
    pub fn is_as_designed(&self) -> bool {
        *self == Self::ORIGINAL
    }
}

#[derive(Clone, Debug)]
pub enum Design {
    /// Written in the shell's way, around its own centre, reaching `half`
    /// across and down in its own units.
    Ink {
        figure: ink::Figure,
        half: (f32, f32),
    },
    /// Written in the applications' way, in the unit square.
    Sketch(Sketch),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Close,
    Minimize,
    Maximize,
    Restore,
    Check,
    Dot,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    Status(StatusMark),
    Power,
    Search,
    /// The mark that stands for a program the shell has no picture of.
    Program(ProgramMark),
    WarningBadge,
    /// One of the shell's small marks designed as whole logical rectangles.
    Patch(PatchMark),
    Common(Common),
    Page(Page),
}

impl Icon {
    #[must_use]
    pub fn design(self, style: &Style) -> Design {
        match self {
            Self::Close
            | Self::Minimize
            | Self::Maximize
            | Self::Restore
            | Self::Status(_)
            | Self::Power
            | Self::Search
            | Self::Program(_)
            | Self::WarningBadge
            | Self::Patch(_) => shell::design(self, style),
            Self::Check
            | Self::Dot
            | Self::ArrowLeft
            | Self::ArrowRight
            | Self::ArrowUp
            | Self::ArrowDown => sketched(&shell::ControlMark(self), style),
            Self::Common(common) => sketched(&common, style),
            Self::Page(page) => sketched(&page, style),
        }
    }

    #[must_use]
    pub fn all() -> Vec<Self> {
        let mut all = vec![
            Self::Close,
            Self::Minimize,
            Self::Maximize,
            Self::Restore,
            Self::Check,
            Self::Dot,
            Self::ArrowLeft,
            Self::ArrowRight,
            Self::ArrowUp,
            Self::ArrowDown,
            Self::Power,
            Self::Search,
            Self::WarningBadge,
        ];
        all.extend(StatusMark::ALL.into_iter().map(Self::Status));
        all.extend(ProgramMark::ALL.into_iter().map(Self::Program));
        all.extend(PatchMark::ALL.into_iter().map(Self::Patch));
        all.extend(Common::ALL.into_iter().map(Self::Common));
        all.extend(Page::ALL.into_iter().map(Self::Page));
        all
    }
}

fn sketched(picture: &impl Picture, style: &Style) -> Design {
    let mut sketch = Sketch::under(*style);
    picture.sketch(&mut sketch);
    Design::Sketch(sketch)
}

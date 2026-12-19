//! Themes configure `appearance::icon_set` globally (stroke weight, corner treatment, solid/outline
//! fill, pointer) rather than redrawing individual marks across bars, title bars, menus, and
//! toolbars.
//! `Icons::ORIGINAL` draws every member exactly as designed.

use super::pointer_flair::{Click, Reticle, Trail};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// The heaviest a theme may draw the set's lines, as a multiple of their
/// designed weight. Past it a mark's lines run into one another.
pub const MAX_STROKE: f32 = 3.0;

/// The lightest a theme may draw them; below it a line is a hairline that
/// no longer reads at a bar's size.
pub const MIN_STROKE: f32 = 0.25;

/// The widest outline a theme may draw around the pointer, in the pointer's
/// own pixels at its nominal size.
pub const MAX_POINTER_OUTLINE: f32 = 4.0;

/// The pointer's drawings every build carries.
pub const STANDARD_POINTER: &str = "standard";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Icons {
    /// How heavy every line of every mark is drawn, as a multiple of the
    /// weight the mark was designed with: `1.0` draws each as designed.
    pub stroke: f32,
    pub corners: IconCorners,
    /// Whether the shapes a mark fills — a speaker's body, an arrow's head, a
    /// dot — are filled or drawn as outlines.
    pub fill: IconFill,
    pub page_pictures: PagePictures,
    pub pointer: Pointer,
}

impl Icons {
    pub const ORIGINAL: Self = Self {
        stroke: 1.0,
        corners: IconCorners::Drawn,
        fill: IconFill::Solid,
        page_pictures: PagePictures::Artwork,
        pointer: Pointer::ORIGINAL,
    };

    #[must_use]
    pub fn draws_as_designed(&self) -> bool {
        self.stroke == 1.0 && self.corners == IconCorners::Drawn && self.fill == IconFill::Solid
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(MIN_STROKE..=MAX_STROKE).contains(&self.stroke) {
            return Err(format!(
                "its icons' stroke must be between {MIN_STROKE} and {MAX_STROKE}"
            ));
        }
        if !(0.0..=MAX_POINTER_OUTLINE).contains(&self.pointer.outline) {
            return Err(format!(
                "its pointer's outline must be between 0 and {MAX_POINTER_OUTLINE}"
            ));
        }
        if self.pointer.shapes.trim().is_empty() {
            return Err("its pointer needs a set of shapes".into());
        }
        if let Some(click) = &self.pointer.click {
            click.validate()?;
        }
        if let Some(trail) = &self.pointer.trail {
            trail.validate()?;
        }
        if let Some(reticle) = &self.pointer.reticle {
            reticle.validate()?;
        }
        Ok(())
    }
}

impl Default for Icons {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

/// How the corners and ends of a mark's lines, its dots and its boxes are
/// turned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconCorners {
    /// Each mark keeps the corners it was designed with: the bar's marks
    /// round, a title bar's square.
    #[default]
    Drawn,
    /// Every line ends and turns in a quarter circle, and every box's corners
    /// are rounded.
    Round,
    /// Every line ends and turns square, and every dot is a square.
    Square,
    /// Every line ends and turns with one straight cut across the corner, and
    /// every dot is an octagon.
    Cut,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconFill {
    #[default]
    Solid,
    /// Drawn as an outline in the mark's own line weight, wherever the shape
    /// is large enough to hold one; a dot too small to be hollow stays a dot.
    Outline,
}

/// What stands for each page of Settings in its sidebar, its search results
/// and the page's heading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PagePictures {
    /// The coloured tile each page has always been shown with, drawn as it
    /// is whatever the theme's colours and the icon set's tokens are.
    #[default]
    Artwork,
    /// The page's mark from the icon set, in the theme's text colour and
    /// drawn the way the rest of the set is.
    Marks,
}

/// The pointer: which drawings it is made of and how wide the outline
/// around them is. Its colours are the shell palette's `pointer_fill` and
/// `pointer_outline`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pointer {
    /// The set of drawings, by name: [`STANDARD_POINTER`], or one a build
    /// carries beside it. A set this build does not carry draws standard,
    /// as a skin variant does.
    pub shapes: Cow<'static, str>,
    /// How wide the outline around the pointer's fill is, in the pointer's
    /// own pixels at its nominal size.
    pub outline: f32,
    /// The burst drawn where a press lands. Written only by a theme that
    /// draws one, as are the trail and the reticle, so a theme file from
    /// before the pointer had any reads as it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<Click>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trail: Option<Trail>,
    /// What closes around the shell control under the pointer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reticle: Option<Reticle>,
}

impl Pointer {
    pub const ORIGINAL: Self = Self {
        shapes: Cow::Borrowed(STANDARD_POINTER),
        outline: 1.25,
        click: None,
        trail: None,
        reticle: None,
    };
}

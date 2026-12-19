//! Compact current-owner focus geometry, independent of reader inventories.
//! Coordinates belong to the reporting surface; only the compositor can place
//! them on the desktop. Missing geometry never supplies a guessed center.
use crate::composition::CursorRectangle;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FocusGeometry {
    /// An owner-defined stable control identity, never a translated label.
    pub target: String,
    pub rectangle: Option<CursorRectangle>,
    /// A real current target exists but is outside the owner's visible area.
    pub offscreen: bool,
}

impl FocusGeometry {
    #[must_use]
    pub fn visible(target: impl Into<String>, rectangle: CursorRectangle) -> Self {
        Self {
            target: target.into(),
            rectangle: Some(rectangle),
            offscreen: false,
        }
    }

    #[must_use]
    pub fn offscreen(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            rectangle: None,
            offscreen: true,
        }
    }

    /// Reject ambiguous or impossible producer facts. This validates geometry,
    /// not a person's content; the transport separately bounds wire input.
    #[must_use]
    pub fn valid(&self) -> bool {
        if self.target.is_empty() {
            return self.rectangle.is_none() && !self.offscreen;
        }
        !self.target.chars().any(char::is_control)
            && match self.rectangle {
                Some(rectangle) => {
                    !self.offscreen
                        && rectangle.width > 0
                        && rectangle.height > 0
                        && rectangle.x.checked_add(rectangle.width).is_some()
                        && rectangle.y.checked_add(rectangle.height).is_some()
                }
                None => true,
            }
    }
}

pub(crate) use seeddesk_mutator_paint::theme::*;

use crate::Color;
use seeddesk_ui::appearance::{
    self,
    theme::{
        self,
        mutator::{MutatorPalette, MutatorShape, MutatorSpacing, MutatorTypography},
        Theme,
    },
};
use std::sync::Arc;

/// Snapshot of the calling thread's active Mutator theme, read once per layout
/// or paint scope so callers avoid repeated TLS lookups and trivial getter
/// wrappers while remaining reactive to live theme and text-size changes.
pub(crate) struct MutatorTheme(Arc<Theme>);

#[inline]
pub(crate) fn mutator_theme() -> MutatorTheme {
    MutatorTheme(theme::current())
}

impl MutatorTheme {
    #[inline]
    pub(crate) fn palette(&self) -> &MutatorPalette {
        &self.0.palette.mutator
    }

    #[inline]
    pub(crate) fn typography(&self) -> &MutatorTypography {
        &self.0.typography.mutator
    }

    #[inline]
    pub(crate) fn shape(&self) -> &MutatorShape {
        &self.0.shape.mutator
    }

    #[inline]
    pub(crate) fn spacing(&self) -> &MutatorSpacing {
        &self.0.spacing.mutator
    }

    #[inline]
    pub(crate) fn color(&self, color: theme::Color) -> Color {
        Color::from_theme(color)
    }

    #[inline]
    pub(crate) fn veil(&self, color: theme::Color) -> (Color, u8) {
        (Color::from_theme(color), color.alpha())
    }

    #[inline]
    pub(crate) fn text(&self, size: f32) -> f32 {
        appearance::text_pixels(size)
    }

    #[inline]
    pub(crate) fn metric(&self, distance: i32) -> i32 {
        appearance::metric(distance)
    }
}

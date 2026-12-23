use super::*;

mod appearance;
mod background_program;
mod chrome_slots;
mod composition;
mod cursor;
mod cursor_comet;
mod cursor_companion;
mod cursor_dizzy;
mod cursor_sleep;
mod cursor_swing;
mod deformation;
mod geometry;
mod output_color;
mod particles;
mod primitives;
mod raster;
mod solid;

pub use appearance::*;
pub use background_program::*;
pub use chrome_slots::*;
pub use composition::*;
pub use cursor::*;
pub use cursor_comet::*;
pub use cursor_companion::*;
pub use cursor_dizzy::*;
pub use cursor_sleep::*;
pub use cursor_swing::*;
pub use deformation::*;
pub use geometry::*;
pub use output_color::*;
pub use particles::*;
pub use primitives::*;
pub(super) use raster::validate_raster_elements;
pub use raster::*;
pub use solid::*;

#[cfg(test)]
mod deformation_tests;
#[cfg(test)]
mod particle_tests;
#[cfg(test)]
mod primitive_tests;

#[cfg(test)]
pub(crate) use crate::scene_primitives as generation_primitives;

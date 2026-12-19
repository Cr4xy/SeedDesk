//! The pointer's companion: the Keimling, a little seed creature that
//! chases the pointer, sits on it and falls asleep with it.
//!
//! [`behaviour`] simulates it from the pointer's motion, [`art`] draws it,
//! [`paint`] puts the drawing into the pointer's, [`raster`] is the small
//! rasterizer the drawing uses, and [`sprites`] holds its hand-placed pixel
//! faces. The broker plays it at every display's refresh; the desktop only
//! says whether there is one, how large, and where on the pointer it may
//! sit.

pub mod art;
pub mod behaviour;
pub mod paint;
pub mod raster;
mod sprites;

#[cfg(test)]
mod gallery_tests;

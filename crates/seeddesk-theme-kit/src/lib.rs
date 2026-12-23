//! What themes are authored with: randomness, motion, colour, outlines, window
//! warps and 3D meshes.
//!
//! Everything here is a pure function of its arguments, allocates nothing and
//! needs no `std`, so the same code runs in a theme's WebAssembly module and
//! in a program that bakes a theme's files. The same input gives the same
//! output on every computer.
//!
//! Apart from plain interpolation ([`math::lerp`]), no function answers NaN or
//! infinity, whatever it is given: numbers are held to a sensible range, and
//! shapes that cannot be drawn are refused.
//!
//! - [`math`]: interpolation and the float functions `core` lacks.
//! - [`rand`]: seeded generators and hashes.
//! - [`noise`]: value and gradient noise in one to three dimensions.
//! - [`motion`]: easing curves and springs.
//! - [`color`]: sRGB, linear light, HSL, HSV, perceptual mixing and contrast.
//! - [`geom2d`]: outlines for the SDK's `VectorPathBuilder`.
//! - [`lattice_curves`]: warps for the SDK's `LatticeWriter`.
//! - [`deform_curves`]: warps that take a whole window away: funnels, folds,
//!   peels, turns, ripples, arches.
//! - [`accordion`]: the folds of a window pressed against a wall.
//! - [`wobble`] and [`cloth`]: a dragged window that swings, or hangs like
//!   cloth, until it rests.
//! - [`hand`]: which window the person drags with the pointer, and the
//!   windows a drag sets swinging.
//! - [`mesh3d`]: indexed triangle meshes.

#![no_std]

#[cfg(test)]
extern crate std;

pub mod accordion;
pub mod cloth;
pub mod color;
pub mod deform_curves;
pub mod geom2d;
pub mod hand;
pub mod lattice_curves;
pub mod math;
pub mod mesh3d;
pub mod motion;
pub mod noise;
pub mod rand;
pub mod wobble;

#[cfg(test)]
mod deform_tests;
#[cfg(test)]
mod shape_tests;
#[cfg(test)]
mod tests;

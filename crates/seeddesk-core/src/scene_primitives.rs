//! Generation-side primitive construction and deterministic reference drawing.
//! The stable broker reaches only the wire types, validation and GLES primitives.
use crate::desktop_protocol::{
    BackdropBlur, BackgroundProgram, BoxCorner, BoxFill, BoxShape, FullScreenEffect, SceneRect,
    ShapedBox, WindowVisualTransform, EFFECT_PARAMETER_COUNT, MAX_BLUR_RADIUS,
};
use anyhow::Result;
#[path = "scene_primitives/builders.rs"]
pub mod builders;
#[path = "scene_primitives/reference.rs"]
pub mod reference;

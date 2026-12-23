//! Generation-side constructors. Decisions about using these primitives stay in the generation.
use super::*;

#[must_use]
pub fn shaped_box(rectangle: SceneRect, rgba: [u8; 4]) -> ShapedBox {
    ShapedBox {
        shape: BoxShape {
            rectangle,
            corners: [BoxCorner::Square; 4],
        },
        fill: BoxFill::Solid { rgba },
        border_width: 0,
        border_rgba: [0; 4],
        shadow: None,
    }
}
#[must_use]
pub fn backdrop_blur(shape: BoxShape, blur_radius: u32, tint: [u8; 4]) -> BackdropBlur {
    BackdropBlur {
        shape,
        blur_radius,
        tint,
    }
}
#[must_use]
pub fn window_transform(window: u64) -> WindowVisualTransform {
    WindowVisualTransform {
        window,
        opacity: 1000,
        scale: [1000; 2],
        pivot: [0; 2],
        translation: [0; 2],
        effect: None,
        track: None,
        deform: None,
        catch: None,
        toward: None,
    }
}
#[must_use]
pub fn background_program(
    source: impl Into<String>,
    parameters: [i32; EFFECT_PARAMETER_COUNT],
    step_millis: u32,
) -> BackgroundProgram {
    BackgroundProgram {
        source: source.into(),
        parameters,
        step_millis,
    }
}
#[must_use]
pub fn full_screen_effect(
    source: impl Into<String>,
    parameters: [i32; EFFECT_PARAMETER_COUNT],
) -> FullScreenEffect {
    FullScreenEffect {
        source: source.into(),
        parameters,
    }
}

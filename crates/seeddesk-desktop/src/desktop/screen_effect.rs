//! Maps Theme::effect to GpuScene.effect, clearing it when screen effects are off or high contrast
//! is active.
//! Under Reduce motion or on battery, uses the still variant (time at 0, moving layers omitted) so
//! no time uniform forces per-refresh redraws.

use crate::scene_primitives::builders::full_screen_effect;
use seeddesk_core::desktop_protocol::FullScreenEffect;
use seeddesk_ui::appearance::{self as visual, effect, theme};
use std::cell::RefCell;

/// The program last written, and what it was written for: writing one is a
/// few kilobytes of text, and a composition asks for it every time.
type Written = (Vec<effect::Layer>, bool, Option<FullScreenEffect>);

thread_local! {
    static WRITTEN: RefCell<Option<Written>> = const { RefCell::new(None) };
}

/// The effect the broker draws over every display for the appearance this
/// thread adopted, or nothing; held still `on_battery`.
pub(super) fn chosen(on_battery: bool) -> Option<FullScreenEffect> {
    if !visual::screen_effects() || visual::high_contrast() {
        return None;
    }
    let theme = theme::current();
    let layers = theme.effect.as_deref()?;
    let still = visual::reduced_motion() || on_battery;
    WRITTEN.with(|written| {
        let mut written = written.borrow_mut();
        if let Some((for_layers, for_still, effect)) = written.as_ref() {
            if for_layers.as_slice() == layers && *for_still == still {
                return effect.clone();
            }
        }
        // A theme is validated as it is read, so a program that cannot be
        // written is one no theme reaching here names; it draws nothing.
        let effect = effect::program(layers, still)
            .ok()
            .flatten()
            .map(|program| full_screen_effect(program.source, program.parameters));
        *written = Some((layers.to_vec(), still, effect.clone()));
        effect
    })
}

/// How far into its time the style gallery draws a moving effect: a sweep
/// at its example's pace stands across the middle of the screen then.
#[cfg(test)]
pub(super) const GALLERY_SECONDS: f32 = 6.0;

/// Composites the active effect over opaque RGBA pixels for output at scale percent using the CPU
/// evaluator at GALLERY_SECONDS (style gallery preview).
/// Leaves pixels untouched if no effect is active.
#[cfg(test)]
pub(super) fn draw_over(
    pixels: &mut [u8],
    size: [u32; 2],
    output: seeddesk_core::model::Rect,
    scale: u32,
    state: &super::DesktopState,
) {
    use crate::scene_primitives::reference;
    use seeddesk_core::desktop_protocol::SceneRect;
    let Some(sent) = state.appearance.gpu_scene.effect.as_ref() else {
        return;
    };
    let theme = theme::current();
    let program = theme
        .effect
        .as_deref()
        .and_then(|layers| {
            effect::program(layers, visual::reduced_motion() || on_battery(state))
                .ok()
                .flatten()
        })
        .expect("an effect the desktop sends is the adopted theme's");
    assert_eq!(
        (&program.source, &program.parameters),
        (&sent.source, &sent.parameters),
        "the gallery draws exactly the effect the broker is sent"
    );
    let composed = pixels.to_vec();
    #[allow(clippy::cast_precision_loss)]
    let uniforms = effect::Uniforms {
        time_seconds: GALLERY_SECONDS,
        output_size: [size[0] as f32, size[1] as f32],
    };
    let mut canvas = reference::RgbaCanvas {
        pixels,
        size,
        viewport: SceneRect::from_logical(output),
        scale_percent: scale,
    };
    #[allow(clippy::cast_possible_truncation)]
    let narrow = |values: [f64; 4]| values.map(|value| value as f32);
    reference::draw_full_screen_effect(
        &mut canvas,
        &reference::EffectUniforms {
            time_seconds: uniforms.time_seconds,
            output_size: uniforms.output_size,
            pointer: [0.0; 2],
            parameters: sent.parameters.map(|value| {
                #[allow(clippy::cast_precision_loss)]
                let value = value as f32 / effect::FIXED_POINT;
                value
            }),
        },
        |uv, colour, _| {
            #[allow(clippy::cast_possible_truncation)]
            let uv = [uv[0] as f32, uv[1] as f32];
            program
                .evaluate(uv, narrow(colour), &uniforms, &|at| {
                    narrow(reference::sample_rgba(
                        &composed,
                        size,
                        [f64::from(at[0]), f64::from(at[1])],
                    ))
                })
                .map(f64::from)
        },
    )
    .expect("a gallery picture is a canvas the reference draws on");
}

/// One layer of the active full-screen theme effect, as the retained scene
/// draws it: a `MaterialPass` naming the built-in effect
/// `seeddesk:screen/<layer>` with that layer's own parameters.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ActiveScreenEffect {
    pub(super) material_uri: String,
    pub(super) uniforms: [f32; seeddesk_core::desktop_protocol::EFFECT_PARAMETER_COUNT],
    pub(super) animated: bool,
    pub(super) pointer_reactive: bool,
    pub(super) quality_cost: u16,
    /// Drawn with its clock held at zero (Reduce motion or on battery), so
    /// its pass names the still variant of the effect's shader.
    pub(super) still: bool,
}

/// The layers last described, and what they were described for: each layer
/// writes a program of a few kilobytes, and a composition asks every time.
type Described = (Vec<effect::Layer>, bool, Vec<ActiveScreenEffect>);

thread_local! {
    static DESCRIBED: RefCell<Option<Described>> = const { RefCell::new(None) };
}

/// Returns per-layer retained-scene materials in theme layer order with exact broker program
/// parameters (empty for Original, screen effects off, or high contrast).
/// Layers omitted by the still program are also omitted here when still.
pub(super) fn active_materials(on_battery: bool) -> Vec<ActiveScreenEffect> {
    if !visual::screen_effects() || visual::high_contrast() {
        return Vec::new();
    }
    let theme = theme::current();
    let Some(layers) = theme.effect.as_deref() else {
        return Vec::new();
    };
    let still = visual::reduced_motion() || on_battery;
    DESCRIBED.with(|described| {
        let mut described = described.borrow_mut();
        if let Some((for_layers, for_still, materials)) = described.as_ref() {
            if for_layers.as_slice() == layers && *for_still == still {
                return materials.clone();
            }
        }
        let materials: Vec<ActiveScreenEffect> = layers
            .iter()
            .filter_map(|layer| layer_material(layer, still))
            .collect();
        *described = Some((layers.to_vec(), still, materials.clone()));
        materials
    })
}

fn layer_material(layer: &effect::Layer, still: bool) -> Option<ActiveScreenEffect> {
    let program = effect::program(std::slice::from_ref(layer), still)
        .ok()
        .flatten()?;
    #[allow(clippy::cast_precision_loss)]
    let uniforms = program
        .parameters
        .map(|value| value as f32 / effect::FIXED_POINT);
    Some(ActiveScreenEffect {
        material_uri: format!("seeddesk:screen/{}", layer.name),
        uniforms,
        animated: !still && program.source.contains(effect::MOVING_UNIFORMS[0]),
        pointer_reactive: !still && program.source.contains(effect::MOVING_UNIFORMS[1]),
        quality_cost: 25,
        still,
    })
}

/// Whether the machine runs on battery, as far as the broker knows: an
/// unknown power source is not one.
pub(super) fn on_battery(state: &super::DesktopState) -> bool {
    state.power.on_battery == Some(true)
}

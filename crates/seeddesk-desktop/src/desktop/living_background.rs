//! Declares `GpuScene.background_program` only when unlocked with a display showing the theme's
//! built-in background, screen effects on, and high contrast off; under Reduce motion emits the
//! untimed still program so redraws happen only when foreground layers move, and battery slows
//! steps.
//! Passes the hour's desktop colour, 5-minute rounded local time, and forecast rain only when the
//! background uses rain.

use super::*;
use crate::scene_primitives::builders::background_program;
use seeddesk_core::desktop_protocol::BackgroundProgram;
use seeddesk_ui::appearance::{self as visual, living_background, theme, Background};

/// The program last written and what it was written for: writing one is a
/// few kilobytes of text, and every composition asks for it.
type Written = (
    living_background::Spec,
    living_background::Surroundings,
    Option<BackgroundProgram>,
);

thread_local! {
    static WRITTEN: RefCell<Option<Written>> = const { RefCell::new(None) };
}

/// How finely the time of day reaches a background: five minutes, so a
/// background following the hour is declared anew a dozen times an hour.
const DAY_STEPS: u16 = 24 * 12;

/// The time of day `time` stands at, zero at midnight to one, to the
/// nearest five minutes before it.
fn day_of(time: Option<WallClockTime>) -> f32 {
    let Some(time) = time else {
        return 0.5;
    };
    let minutes = u16::from(time.hour.min(23)) * 60 + u16::from(time.minute.min(59));
    f32::from(minutes / 5) / f32::from(DAY_STEPS)
}

/// True while any display shows the theme's own background; user-chosen pictures or colours draw
/// above the theme layer and hide living backgrounds, materials, and corner accents.
pub(super) fn shows_built_in(state: &DesktopState) -> bool {
    let preferences = visual::current().preferences;
    state
        .displays
        .iter()
        .filter(|display| display.mirror_of.is_none())
        .any(|display| *preferences.background_for(&display.name, false) == Background::BuiltIn)
}

/// True if `output_index` (shared by `state.outputs` and `state.displays`) shows the theme's
/// background; mirrors follow their source display and missing entries use the global choice.
pub(super) fn output_shows_built_in(state: &DesktopState, output_index: usize) -> bool {
    let preferences = visual::current().preferences;
    let background = match state.displays.get(output_index) {
        Some(display) => {
            preferences.background_for(display.mirror_of.as_deref().unwrap_or(&display.name), false)
        }
        None => &preferences.background,
    };
    *background == Background::BuiltIn
}

pub(super) fn chosen(state: &DesktopState) -> Option<BackgroundProgram> {
    if !visual::screen_effects() || visual::high_contrast() {
        return None;
    }
    if generation_state(state).locked() || !shows_built_in(state) {
        return None;
    }
    let theme = theme::current();
    let spec = theme.living_background.as_ref()?;
    let surroundings = living_background::Surroundings {
        base: theme.palette.shell.desktop_background,
        day: day_of(generation_state(state).clock),
        rain: spec.name == "desk_light" && raining_now(),
        still: visual::reduced_motion(),
        on_battery: super::screen_effect::on_battery(state),
    };
    WRITTEN.with(|written| {
        let mut written = written.borrow_mut();
        if let Some((for_spec, for_surroundings, program)) = written.as_ref() {
            if for_spec == spec && *for_surroundings == surroundings {
                return program.clone();
            }
        }
        // A theme is validated as it is read, so a background that cannot
        // be written is one no theme reaching here names; it draws nothing.
        let program = living_background::program(spec, &surroundings)
            .ok()
            .map(|program| {
                background_program(program.source, program.parameters, program.step_millis)
            });
        *written = Some((spec.clone(), surroundings, program.clone()));
        program
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ActiveLivingBackground {
    pub(super) material_uri: String,
    pub(super) uniforms: [f32; seeddesk_core::desktop_protocol::EFFECT_PARAMETER_COUNT],
    pub(super) animated: bool,
    pub(super) quality_cost: u16,
}

pub(super) fn active_material(state: &DesktopState) -> Option<ActiveLivingBackground> {
    let sent = chosen(state)?;
    let theme = theme::current();
    let spec = theme.living_background.as_ref()?;
    let material_uri = format!("seeddesk:background/{}", spec.name);
    let animated = !visual::reduced_motion()
        && sent
            .source
            .contains(seeddesk_ui::appearance::effect::MOVING_UNIFORMS[0]);
    #[allow(clippy::cast_precision_loss)]
    let uniforms = sent
        .parameters
        .map(|value| value as f32 / seeddesk_ui::appearance::effect::FIXED_POINT);
    Some(ActiveLivingBackground {
        material_uri,
        uniforms,
        animated,
        quality_cost: 30,
    })
}

/// How far into its time the style gallery draws a moving background.
#[cfg(test)]
pub(super) const GALLERY_SECONDS: f32 = 6.0;

/// Renders `state`'s `background_program` into RGBA `pixels` (`size` device px) `GALLERY_SECONDS`
/// in using the CPU evaluator beside its GLSL for the style gallery; leaves `pixels` unchanged if
/// none.
#[cfg(test)]
pub(super) fn fill(pixels: &mut [u8], size: [u32; 2], state: &DesktopState) {
    let Some(sent) = state.appearance.gpu_scene.background_program.as_ref() else {
        return;
    };
    let theme = theme::current();
    let spec = theme
        .living_background
        .as_ref()
        .expect("a background the desktop sends is the adopted theme's");
    let surroundings = WRITTEN.with(|written| {
        written
            .borrow()
            .as_ref()
            .map(|(_, surroundings, _)| *surroundings)
            .expect("a background sent was written here")
    });
    let program = living_background::program(spec, &surroundings)
        .expect("the adopted theme's background is valid");
    assert_eq!(
        (&program.source, &program.parameters),
        (&sent.source, &sent.parameters),
        "the gallery draws exactly the background the broker is sent"
    );
    #[allow(clippy::cast_precision_loss)]
    let extent = [size[0] as f32, size[1] as f32];
    for y in 0..size[1] {
        for x in 0..size[0] {
            let at = ((y * size[0] + x) * 4) as usize;
            #[allow(clippy::cast_precision_loss)]
            let uv = [(x as f32 + 0.5) / extent[0], (y as f32 + 0.5) / extent[1]];
            let colour = program.evaluate(uv, extent, GALLERY_SECONDS);
            for (channel, value) in colour.into_iter().enumerate() {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let byte = (value * 255.0).round() as u8;
                pixels[at + channel] = byte;
            }
        }
    }
}

#[cfg(test)]
mod tests;

/// One active GPU wave-field output published into the retained scene.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ActiveWaveFieldOutput {
    /// Monotonic epoch bumped whenever the basin restarts after a grant,
    /// theme change, or private/inaccessible frame, ensuring the renderer
    /// starts from calm water without replaying stale motion.
    pub(super) epoch: u64,
    pub(super) output: Rect,
    pub(super) base: [u8; 4],
    pub(super) field: living_background::WaveField,
    pub(super) walls: Vec<Rect>,
}

struct Water {
    theme: Arc<theme::Theme>,
    epoch: u64,
    outputs: Vec<ActiveWaveFieldOutput>,
}

thread_local! {
    static WATER: RefCell<Option<Water>> = const { RefCell::new(None) };
    static WATER_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

// The renderer receives only the clipped extents. A dialog, hidden client
// or a surface the desktop controls cannot act as a moving boundary.
fn ordinary_walls(state: &DesktopState, output: Rect) -> Option<Vec<Rect>> {
    theme_access::clipped_walls(state, output, 256)
}

/// Samples active wave-field outputs and window walls after scene selection (GPU runs simulation
/// and shading, so no desktop wakeups); a new grant resets walls.
pub(super) fn advance_waves(state: &DesktopState, private_input: bool) {
    let theme = theme::current();
    let Some(field) = theme.wave_field.filter(|_| {
        !private_input
            && !generation_state(state).locked()
            && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        WATER.with(|water| water.borrow_mut().take());
        return;
    };
    let preferences = visual::current().preferences;
    let base = desktop_background_rgba();
    WATER.with(|water| {
        let mut held = water.borrow_mut();
        let epoch = match held.as_ref() {
            Some(old) if Arc::ptr_eq(&theme, &old.theme) => old.epoch,
            _ => WATER_EPOCH.with(|cell| {
                let next = cell.get().wrapping_add(1).max(1);
                cell.set(next);
                next
            }),
        };
        let mut outputs = Vec::new();
        for (index, display) in state.displays.iter().enumerate() {
            if display.mirror_of.is_some()
                || *preferences.background_for(&display.name, false) != Background::BuiltIn
            {
                continue;
            }
            let Some(&output) = state.outputs.get(index) else {
                continue;
            };
            let grid = OutputGrid::of(state, index);
            let width = grid.device_offset(output.width);
            let height = grid.device_offset(output.height);
            if output.width <= 0 || output.height <= 0 || width <= 0 || height <= 0 {
                continue;
            }
            let Some(walls) = ordinary_walls(state, output) else {
                continue;
            };
            outputs.push(ActiveWaveFieldOutput {
                epoch,
                output,
                base,
                field,
                walls,
            });
            if outputs.len() == 4 {
                break;
            }
        }
        if outputs.is_empty() {
            *held = None;
        } else {
            *held = Some(Water {
                theme,
                epoch,
                outputs,
            });
        }
    });
}

pub(super) fn active_wave_fields() -> Vec<ActiveWaveFieldOutput> {
    WATER.with(|held| {
        held.borrow()
            .as_ref()
            .map(|water| water.outputs.clone())
            .unwrap_or_default()
    })
}

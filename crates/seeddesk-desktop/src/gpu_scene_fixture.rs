//! Fault-build-only scene fixture and CPU reference entry point for GPU acceptance.
//! No production build reads this file or admits these arguments.
use crate::scene_primitives::reference;
use crate::{DesktopResponse, DesktopState};
use anyhow::{ensure, Context, Result};
use seeddesk_core::desktop_protocol::{GpuScene, ScenePrimitive, SceneRect};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_FIXTURE_BYTES: u64 = 1024 * 1024;
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    pub scene: GpuScene,
    #[serde(default)]
    pub zoom_percent: Option<u32>,
    #[serde(default)]
    pub reference_window: Option<ReferenceWindow>,
    #[serde(default)]
    pub reference_only: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceWindow {
    pub image: String,
    pub size: [u32; 2],
    pub rectangle: SceneRect,
    pub transform: seeddesk_core::desktop_protocol::WindowVisualTransform,
}
fn path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .or_else(|| {
            seeddesk_core::locations::RuntimeLocations::from_session()
                .ok()
                .map(|layout| layout.home().join(".config"))
        })
        .map(|root| root.join("seeddesk/gpu-scene-fixture.json"))
}
fn read(path: &Path, bound: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(bound + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= bound,
        "GPU fixture exceeds its byte limit"
    );
    Ok(bytes)
}
pub(crate) fn apply(response: &mut DesktopResponse) -> Result<()> {
    let state = match response {
        DesktopResponse::Restored { state }
        | DesktopResponse::Key { state, .. }
        | DesktopResponse::Updated { state, .. } => state,
        _ => return Ok(()),
    };
    let Some(path) = path() else {
        return Ok(());
    };
    if !path.try_exists()? {
        return Ok(());
    }
    let fixture: Fixture = serde_json::from_slice(&read(&path, MAX_FIXTURE_BYTES)?)?;
    apply_fixture(state, fixture);
    Ok(())
}
fn apply_fixture(state: &mut DesktopState, fixture: Fixture) {
    state.appearance.gpu_scene = fixture.scene;
    state.appearance.zoom_percent = fixture.zoom_percent;
}
/// Readback references are generated in the guest by the same public CPU API
/// the style gallery uses. Only this known fixture's invert effect has an evaluator.
pub fn run_reference(arguments: &[String]) -> Result<()> {
    ensure!(
        arguments.len() == 8,
        "GPU reference needs fixture, input RGBA, output RGBA, viewport x/y/width/height"
    );
    let fixture: Fixture =
        serde_json::from_slice(&read(Path::new(&arguments[0]), MAX_FIXTURE_BYTES)?)?;
    let viewport = SceneRect {
        x: arguments[3]
            .parse::<i32>()?
            .checked_mul(1024)
            .context("reference viewport overflow")?,
        y: arguments[4]
            .parse::<i32>()?
            .checked_mul(1024)
            .context("reference viewport overflow")?,
        width: arguments[5]
            .parse::<i32>()?
            .checked_mul(1024)
            .context("reference viewport overflow")?,
        height: arguments[6]
            .parse::<i32>()?
            .checked_mul(1024)
            .context("reference viewport overflow")?,
    };
    let scale: u32 = arguments[7].parse()?;
    ensure!(
        (100..=400).contains(&scale),
        "reference scale is out of range"
    );
    let size = [
        u32::try_from(viewport.width / 1024)? * scale / 100,
        u32::try_from(viewport.height / 1024)? * scale / 100,
    ];
    let mut pixels = read(Path::new(&arguments[1]), 64 * 1024 * 1024)?;
    let mut canvas = reference::RgbaCanvas {
        pixels: &mut pixels,
        size,
        viewport,
        scale_percent: scale,
    };
    canvas.validate()?;
    // The selected compositor retains linear light between scene operations.
    // Keep the independent reference in that domain too; the encoded canvas
    // below remains the boundary of the legacy creative effect API.
    let mut linear = reference::LinearCanvas::from_srgb(&canvas)?;
    if let Some(window) = &fixture.reference_window {
        let image = read(Path::new(&window.image), 64 * 1024 * 1024)?;
        linear.draw_window_transform(&image, window.size, window.rectangle, &window.transform)?;
    }
    for element in fixture
        .scene
        .background
        .iter()
        .chain(&fixture.scene.scene)
        .filter(|_| !fixture.reference_only)
    {
        match element {
            ScenePrimitive::Box(value) => linear.draw_shaped_box(value)?,
            ScenePrimitive::Backdrop(value) => linear.draw_backdrop_blur(value)?,
        }
    }
    linear.write_srgb(canvas.pixels)?;
    if fixture.scene.effect.is_some() {
        let uniforms = reference::EffectUniforms {
            time_seconds: 0.0,
            output_size: size.map(|v| v as f32),
            pointer: [0.0; 2],
            parameters: [0.0; 16],
        };
        reference::draw_full_screen_effect(&mut canvas, &uniforms, |_, c, _| {
            [1.0 - c[0], 1.0 - c[1], 1.0 - c[2], c[3]]
        })?;
    }
    seeddesk_atomic_file::write(&arguments[2], pixels)?;
    Ok(())
}

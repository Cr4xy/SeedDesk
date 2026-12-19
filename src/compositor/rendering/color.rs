//! Prepared physical SDR destination encoding, with an honest startup encoded path.
//! Managed scenes select direct canonical encoding; startup fallback retains the
//! independent encoded adjustment compiler. Neither path owns policy or capture.
use super::*;
use crate::desktop_protocol::{
    OutputColorDeclaration, OutputColorObservation, OutputColorPipelineIdentity,
    OutputColorUnavailableReason, PhysicalOutputTarget,
};
use seeddesk_core::color::{SdrColorTransform, TransferCurve};
use smithay::backend::renderer::{
    element::RenderElementStates,
    gles::{ffi, GlesError, GlesFrame, Uniform, UniformName, UniformType},
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

// One retained RGBA8 source per prepared physical output. The active set,
// candidate set and any trial rollback references share this renderer budget.
const MAX_SCENE_BYTES: usize = 128 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

const SHADER: &str = r#"#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
precision highp float;
uniform float alpha;
varying vec2 v_coords;
uniform sampler2D color_luts;
uniform vec2 atlas_size;
uniform vec2 decode_r; uniform vec2 decode_g; uniform vec2 decode_b;
uniform vec2 encode_r; uniform vec2 encode_g; uniform vec2 encode_b;
uniform vec2 calibrate_r; uniform vec2 calibrate_g; uniform vec2 calibrate_b;
uniform vec3 row_r; uniform vec3 row_g; uniform vec3 row_b;
float entry(float index) {
    vec2 address = vec2(mod(index, atlas_size.x), floor(index / atlas_size.x));
    vec2 bytes = floor(texture2D(color_luts, (address + 0.5) / atlas_size).rg * 255.0 + 0.5);
    return (bytes.x * 256.0 + bytes.y) / 65535.0;
}
float curve(float x, vec2 descriptor) {
    float p = clamp(x, 0.0, 1.0) * (descriptor.y - 1.0);
    float low = floor(p);
    return mix(entry(descriptor.x + low), entry(descriptor.x + min(low + 1.0, descriptor.y - 1.0)), p - low);
}
void main() {
    vec3 canonical = texture2D(tex, v_coords).rgb;
    vec3 linear = vec3(curve(canonical.r, decode_r), curve(canonical.g, decode_g), curve(canonical.b, decode_b));
    vec3 device_linear = vec3(dot(row_r, linear), dot(row_g, linear), dot(row_b, linear));
    vec3 encoded = vec3(curve(device_linear.r, encode_r), curve(device_linear.g, encode_g), curve(device_linear.b, encode_b));
    gl_FragColor = vec4(curve(encoded.r, calibrate_r), curve(encoded.g, calibrate_g), curve(encoded.b, calibrate_b), 1.0) * alpha;
}
"#;

const CURVES: [&str; 9] = [
    "decode_r",
    "decode_g",
    "decode_b",
    "encode_r",
    "encode_g",
    "encode_b",
    "calibrate_r",
    "calibrate_g",
    "calibrate_b",
];

/// RG stores the high and low byte of each UNORM16 sample. Nearest sampling
/// and explicit interpolation preserve the engine's full curves on GLES2.
struct PackedAtlas {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    curves: [[f32; 2]; 9],
}
impl PackedAtlas {
    fn new(
        transform: &SdrColorTransform,
        calibration: Option<&[TransferCurve; 3]>,
        maximum: i32,
    ) -> Result<Self> {
        let identity = std::array::from_fn(|_| TransferCurve::identity());
        let calibration = calibration.unwrap_or(&identity);
        let mut pixels = Vec::new();
        let mut curves = [[0.0; 2]; 9];
        for (index, curve) in transform
            .decode_luts()
            .iter()
            .chain(transform.encode_luts())
            .chain(calibration)
            .enumerate()
        {
            curves[index] = [(pixels.len() / 4) as f32, curve.samples().len() as f32];
            for sample in curve.samples() {
                let [high, low] = sample.to_be_bytes();
                pixels.extend_from_slice(&[high, low, 0, 255]);
            }
        }
        let width = maximum.min(256);
        ensure!(width > 0, "the color atlas has no texture capacity");
        let height = (pixels.len() / 4).div_ceil(width as usize);
        ensure!(
            height <= maximum as usize,
            "the color LUT atlas exceeds the texture-size limit"
        );
        pixels.resize(width as usize * height * 4, 0);
        Ok(Self {
            pixels,
            width,
            height: height as i32,
            curves,
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct ColorLimits {
    texture_size: i32,
    texture_units: i32,
    fragment_precision: i32,
    uniform_vectors: i32,
    scene_bytes: usize,
}
impl ColorLimits {
    fn inspect(renderer: &mut GlesRenderer) -> Result<Self> {
        renderer
            .with_context(|gl| {
                let mut texture_size = 0;
                let mut texture_units = 0;
                let mut fragment_precision = 0;
                let mut uniform_vectors = 0;
                let mut range = [0; 2];
                // SAFETY: the renderer owns and has made this context current.
                unsafe {
                    gl.GetIntegerv(ffi::MAX_TEXTURE_SIZE, &mut texture_size);
                    gl.GetIntegerv(ffi::MAX_TEXTURE_IMAGE_UNITS, &mut texture_units);
                    gl.GetIntegerv(ffi::MAX_FRAGMENT_UNIFORM_VECTORS, &mut uniform_vectors);
                    gl.GetShaderPrecisionFormat(
                        ffi::FRAGMENT_SHADER,
                        ffi::HIGH_FLOAT,
                        range.as_mut_ptr(),
                        &mut fragment_precision,
                    );
                }
                Self {
                    texture_size,
                    texture_units,
                    fragment_precision,
                    uniform_vectors,
                    scene_bytes: MAX_SCENE_BYTES,
                }
            })
            .context("inspect physical color resource limits")
    }
    fn scene_bytes(self, grid: scene::OutputGrid) -> Result<usize> {
        ensure!(self.fragment_precision >= 23, "physical color requires full float fragment precision for packed UNORM16 interpolation");
        ensure!(
            self.uniform_vectors >= 16,
            "physical color shader exceeds the fragment uniform-vector capacity"
        );
        ensure!(
            self.texture_units >= 2,
            "physical color needs two fragment texture units"
        );
        ensure!(
            grid.device_width > 0
                && grid.device_height > 0
                && grid.device_width <= self.texture_size
                && grid.device_height <= self.texture_size,
            "physical color source exceeds the texture-size limit"
        );
        let bytes = grid.device_width as usize * grid.device_height as usize * 4;
        ensure!(
            bytes <= MAX_OUTPUT_BYTES,
            "physical color source exceeds its 64 MiB limit"
        );
        Ok(bytes)
    }
}

#[derive(Debug)]
pub(super) struct ColorResources {
    _charge: Rc<linear::Charge>,
    program: GlesTexProgram,
    atlas: GlesTexture,
    uniforms: Vec<Uniform<'static>>,
}
impl ColorResources {
    /// Generic legacy six-LUT compiler. Nominal declarations enter through the
    /// cold compatibility bridge; the sampler oracle also tests arbitrary LUTs
    /// here without pretending they are a valid source/device description.
    fn prepare_legacy(
        renderer: &mut GlesRenderer,
        program: &mut Option<GlesTexProgram>,
        transform: &SdrColorTransform,
        calibration: Option<&[TransferCurve; 3]>,
        maximum: i32,
    ) -> Result<Self> {
        let atlas = PackedAtlas::new(transform, calibration, maximum)?;
        if program.is_none() {
            let mut names = vec![
                UniformName::new("color_luts", UniformType::_1i),
                UniformName::new("atlas_size", UniformType::_2f),
            ];
            names.extend(CURVES.map(|name| UniformName::new(name, UniformType::_2f)));
            names.extend(
                ["row_r", "row_g", "row_b"].map(|name| UniformName::new(name, UniformType::_3f)),
            );
            *program = Some(
                super::gpu::compiled(crate::performance::GpuProgramKind::ColorTransform, || {
                    renderer.compile_custom_texture_shader(SHADER, &names)
                })
                .context("prepare physical SDR color shader")?,
            );
        }
        let charge = managed::process_budget()
            .charge(atlas.pixels.len())
            .map_err(|error| anyhow!("{error}"))?;
        let texture = renderer
            .import_memory(
                &atlas.pixels,
                SUPPORTED_CAPTURE_FORMAT,
                (atlas.width, atlas.height).into(),
                false,
            )
            .context("prepare full-precision physical color LUT atlas")?;
        renderer.with_context(|gl| unsafe {
            let mut active = 0;
            let mut binding = 0;
            gl.GetIntegerv(ffi::ACTIVE_TEXTURE, &mut active);
            gl.ActiveTexture(ffi::TEXTURE1);
            gl.GetIntegerv(ffi::TEXTURE_BINDING_2D, &mut binding);
            gl.BindTexture(ffi::TEXTURE_2D, texture.tex_id());
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_MIN_FILTER,
                ffi::NEAREST as i32,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_MAG_FILTER,
                ffi::NEAREST as i32,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_WRAP_S,
                ffi::CLAMP_TO_EDGE as i32,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_WRAP_T,
                ffi::CLAMP_TO_EDGE as i32,
            );
            gl.BindTexture(ffi::TEXTURE_2D, binding as u32);
            gl.ActiveTexture(active as u32);
        })?;
        let mut uniforms = vec![
            Uniform::new("color_luts", 1i32),
            Uniform::new("atlas_size", [atlas.width as f32, atlas.height as f32]),
        ];
        uniforms.extend(
            CURVES
                .into_iter()
                .zip(atlas.curves)
                .map(|(name, value)| Uniform::new(name, value)),
        );
        uniforms.extend(
            ["row_r", "row_g", "row_b"]
                .into_iter()
                .zip(transform.shader_matrix())
                .map(|(name, value)| Uniform::new(name, value)),
        );
        Ok(Self {
            _charge: charge,
            program: program.as_ref().unwrap().clone(),
            atlas: texture,
            uniforms,
        })
    }
    pub(super) fn draw(
        &self,
        texture: &GlesTexture,
        frame: &mut GlesFrame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
    ) -> std::result::Result<(), GlesError> {
        // Smithay binds the primary texture on unit zero. Save and restore the
        // additional unit, including on draw error; no GL state escapes here.
        let saved = frame.with_context(|gl| unsafe {
            let mut active = 0;
            let mut binding = 0;
            gl.GetIntegerv(ffi::ACTIVE_TEXTURE, &mut active);
            gl.ActiveTexture(ffi::TEXTURE1);
            gl.GetIntegerv(ffi::TEXTURE_BINDING_2D, &mut binding);
            gl.BindTexture(ffi::TEXTURE_2D, self.atlas.tex_id());
            gl.ActiveTexture(active as u32);
            (active, binding)
        })?;
        let result = frame.render_texture_from_to(
            texture,
            src,
            dst,
            damage,
            &[],
            Transform::Normal,
            1.0,
            Some(&self.program),
            &self.uniforms,
        );
        frame.with_context(|gl| unsafe {
            gl.ActiveTexture(ffi::TEXTURE1);
            gl.BindTexture(ffi::TEXTURE_2D, saved.1 as u32);
            gl.ActiveTexture(saved.0 as u32);
        })?;
        result
    }
}

#[derive(Debug)]
struct ColorScene {
    _charge: Rc<linear::Charge>,
    texture: GlesTexture,
    tracker: OutputDamageTracker,
    grid: Option<scene::OutputGrid>,
    damage: DamageBag<i32, Physical>,
    clear: Option<[u32; 4]>,
    bytes: usize,
}

#[derive(Clone, Debug)]
pub(in crate::compositor) struct PreparedOutputColor {
    pub(in crate::compositor) declaration: OutputColorDeclaration,
    identity: OutputColorPipelineIdentity,
    id: Id,
    grid: scene::OutputGrid,
    resources: Option<Rc<ColorResources>>,
    managed: Option<managed::PreparedColorOutput>,
    context_id: smithay::backend::renderer::ContextId<GlesTexture>,
    scene: Option<Rc<RefCell<ColorScene>>>,
}
impl PreparedOutputColor {
    pub(in crate::compositor) fn rebound(
        &self,
        declaration: &OutputColorDeclaration,
        grid: scene::OutputGrid,
    ) -> Option<Self> {
        if self.grid.device_width != grid.device_width
            || self.grid.device_height != grid.device_height
            || !self.declaration.same_pixel_math(declaration)
        {
            return None;
        }
        let mut prepared = self.clone();
        prepared.declaration = declaration.clone();
        prepared.grid = grid;
        Some(prepared)
    }
}

#[derive(Debug, Default)]
pub(in crate::compositor) struct OutputColorPrograms {
    program: Option<GlesTexProgram>,
    prepared: Vec<PreparedOutputColor>,
    scenes: Vec<Weak<RefCell<ColorScene>>>,
    #[cfg(test)]
    limits_override: Option<ColorLimits>,
}
impl OutputColorPrograms {
    #[cfg(test)]
    pub(in crate::compositor) fn constrain_for_test(
        &mut self,
        texture_size: i32,
        texture_units: i32,
        scene_bytes: usize,
    ) {
        self.limits_override = Some(ColorLimits {
            texture_size,
            texture_units,
            fragment_precision: 23,
            uniform_vectors: 16,
            scene_bytes,
        });
    }
    pub(in crate::compositor) fn keep(
        &mut self,
        prepared: PreparedOutputColor,
        context_id: smithay::backend::renderer::ContextId<GlesTexture>,
    ) {
        if prepared.context_id != context_id {
            return;
        }
        if let Some(scene) = &prepared.scene {
            if !self
                .scenes
                .iter()
                .any(|kept| kept.ptr_eq(&Rc::downgrade(scene)))
            {
                self.scenes.push(Rc::downgrade(scene));
            }
        }
        if self.get(&prepared.declaration, prepared.grid).is_none() {
            self.prepared.push(prepared);
        }
    }
    pub(in crate::compositor) fn get(
        &self,
        value: &OutputColorDeclaration,
        grid: scene::OutputGrid,
    ) -> Option<PreparedOutputColor> {
        self.prepared
            .iter()
            .find(|p| {
                p.declaration.target.name == value.target.name
                    && p.declaration.same_pixel_math(value)
                    && p.grid.device_width == grid.device_width
                    && p.grid.device_height == grid.device_height
            })
            .map(|prepared| {
                let mut prepared = prepared.clone();
                prepared.declaration = value.clone();
                prepared.grid = grid;
                prepared
            })
    }
    /// Prepare candidates atomically; old resources stay usable after any error.
    pub(in crate::compositor) fn prepare(
        &mut self,
        renderer: &mut GlesRenderer,
        requests: &[(OutputColorDeclaration, scene::OutputGrid)],
        active: &[OutputColorDeclaration],
    ) -> Result<()> {
        ensure!(
            requests.len() <= crate::desktop_protocol::MAX_OUTPUT_COLOR_DECLARATIONS,
            "too many physical color resources"
        );
        // Disposable unadopted candidates must not consume the next candidate's
        // admission budget. Active and trial-held sources remain counted by Rc.
        self.prepared.retain(|p| active.contains(&p.declaration));
        renderer
            .cleanup_texture_cache()
            .context("release disposable physical color resources")?;
        let limits = ColorLimits::inspect(renderer)?;
        #[cfg(test)]
        let limits = {
            let mut limits = limits;
            if let Some(override_) = self.limits_override {
                limits.texture_size = limits.texture_size.min(override_.texture_size);
                limits.texture_units = limits.texture_units.min(override_.texture_units);
                limits.scene_bytes = limits.scene_bytes.min(override_.scene_bytes);
            }
            limits
        };
        if let Some(context) = managed::current() {
            let mut prepared = Vec::new();
            for (value, grid) in requests {
                if let Some(existing) = self.get(value, *grid).filter(|p| {
                    p.managed
                        .as_ref()
                        .is_some_and(|m| m.context.domain == context.domain)
                }) {
                    prepared.push(existing);
                    continue;
                }
                let bytes = limits.scene_bytes(*grid)?;
                ensure!(
                    bytes <= limits.scene_bytes,
                    "physical color target exceeds its admission limit"
                );
                let stage = seeddesk_core::color::WorkingToDestination::new(
                    &value.encoding,
                    seeddesk_core::color::SdrGamutMap::Perceptual,
                )?
                .with_linear_adjustment(value.linear_adjustment)?;
                let native = context.prepare_output(
                    renderer,
                    &stage,
                    value.calibration.as_ref(),
                    *grid,
                    &value.target.name,
                )?;
                prepared.push(PreparedOutputColor {
                    declaration: value.clone(),
                    identity: value.pipeline_identity(),
                    id: Id::new(),
                    grid: *grid,
                    resources: None,
                    managed: Some(native),
                    context_id: renderer.context_id(),
                    scene: None,
                });
            }
            self.prepared.retain(|p| active.contains(&p.declaration));
            for candidate in prepared {
                self.prepared
                    .retain(|p| p.declaration != candidate.declaration);
                self.prepared.push(candidate);
            }
            return Ok(());
        }
        self.scenes.retain(|scene| scene.strong_count() > 0);
        let mut working_bytes: usize = self
            .scenes
            .iter()
            .filter_map(Weak::upgrade)
            .map(|s| s.borrow().bytes)
            .sum();
        let mut prepared = Vec::new();
        for (value, grid) in requests.iter().filter(|(v, _)| !v.is_identity()) {
            if let Some(existing) = self.get(value, *grid) {
                prepared.push(existing);
                continue;
            }
            let bytes = limits.scene_bytes(*grid)?;
            let retained = self
                .prepared
                .iter()
                .find(|p| {
                    p.declaration.target.name == value.target.name
                        && p.grid.device_width == grid.device_width
                        && p.grid.device_height == grid.device_height
                })
                .and_then(|p| p.scene.clone());
            ensure!(working_bytes.saturating_add(if retained.is_some() { 0 } else { bytes }) <= limits.scene_bytes, "physical color active, candidate and rollback sources exceed their 128 MiB working limit");
            let transform = value.legacy_transform()?;
            let resources = ColorResources::prepare_legacy(
                renderer,
                &mut self.program,
                &transform,
                value.calibration.as_ref(),
                limits.texture_size,
            )?;
            let scene = if let Some(retained) = retained {
                retained
            } else {
                let charge = managed::process_budget()
                    .charge(bytes)
                    .map_err(|error| anyhow!("{error}"))?;
                let mut source: GlesTexture = renderer
                    .create_buffer(
                        SUPPORTED_CAPTURE_FORMAT,
                        (grid.device_width, grid.device_height).into(),
                    )
                    .context("prepare retained physical color source")?;
                // Binding validates render-target completeness before adoption.
                drop(
                    renderer
                        .bind(&mut source)
                        .context("validate physical color render target")?,
                );
                let scene = Rc::new(RefCell::new(ColorScene {
                    _charge: charge,
                    texture: source,
                    tracker: OutputDamageTracker::new(
                        (grid.device_width, grid.device_height),
                        grid.scale_percent as f64 / 100.0,
                        Transform::Normal,
                    ),
                    grid: None,
                    damage: DamageBag::default(),
                    clear: None,
                    bytes,
                }));
                self.scenes.push(Rc::downgrade(&scene));
                working_bytes += bytes;
                scene
            };
            prepared.push(PreparedOutputColor {
                declaration: value.clone(),
                identity: value.pipeline_identity(),
                id: Id::new(),
                grid: *grid,
                resources: Some(Rc::new(resources)),
                managed: None,
                context_id: renderer.context_id(),
                scene: Some(scene),
            });
        }
        // At most one active set and one prepared candidate set; trial-held
        // scenes are outside this cache but included in the byte budget above.
        self.prepared.retain(|p| active.contains(&p.declaration));
        for candidate in prepared {
            if !self
                .prepared
                .iter()
                .any(|p| p.declaration == candidate.declaration && p.grid == candidate.grid)
            {
                self.prepared.push(candidate);
            }
        }
        Ok(())
    }
}

render_elements! {
    pub(in crate::compositor) OutputColorElement<=GlesRenderer, E>;
    Unchanged=E,
    Color=GpuRenderElement,
}

/// Exactly once after fitting/effects. Returns source presentation custody as
/// well as the composed element, so callbacks and release fences retain it.
pub(in crate::compositor) fn apply_output_color<E: RenderElement<GlesRenderer>>(
    renderer: &mut GlesRenderer,
    prepared: Option<&PreparedOutputColor>,
    grid: scene::OutputGrid,
    elements: Vec<E>,
    clear: [f32; 4],
) -> Result<(Vec<OutputColorElement<E>>, Option<RenderElementStates>)> {
    if let Some(context) = managed::current() {
        let output = match prepared {
            Some(prepared) => prepared
                .managed
                .clone()
                .context("selected color resources belong to the legacy rendering domain")?,
            None => context.default_output(grid)?,
        };
        let (element, states) = output.compose(renderer, grid, &elements, clear)?;
        return Ok((vec![OutputColorElement::Color(element)], Some(states)));
    }
    let Some(prepared) = prepared else {
        return Ok((
            elements
                .into_iter()
                .map(OutputColorElement::Unchanged)
                .collect(),
            None,
        ));
    };
    ensure!(
        prepared.grid == grid,
        "physical color resources were not prepared for this output grid"
    );
    let mut scene = prepared
        .scene
        .as_ref()
        .context("legacy output has no encoded scene")?
        .borrow_mut();
    if scene.grid != Some(grid) {
        scene.tracker = OutputDamageTracker::new(
            (grid.device_width, grid.device_height),
            grid.scale_percent as f64 / 100.0,
            Transform::Normal,
        );
        scene.clear = None;
        scene.grid = Some(grid);
    }
    let clear_bits = clear.map(f32::to_bits);
    let age = usize::from(scene.clear == Some(clear_bits));
    let ColorScene {
        texture,
        tracker,
        damage,
        clear: saved_clear,
        ..
    } = &mut *scene;
    let mut target = renderer.bind(texture)?;
    let result = tracker.render_output(renderer, &mut target, age, &elements, clear)?;
    let states = result.states.clone();
    if let Some(changed) = result.damage {
        damage.add(changed.iter().copied());
    }
    *saved_clear = Some(clear_bits);
    drop(target);
    let quad = gpu::color_element(
        prepared.id.clone(),
        texture.clone(),
        prepared
            .resources
            .clone()
            .context("legacy output shader was not prepared")?,
        grid,
        damage.snapshot(),
    );
    Ok((vec![OutputColorElement::Color(quad)], Some(states)))
}

/// Exact color-content custody carried by one submission through completion.
/// Color changes leave the output's physical incarnation alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct OutputColorSubmission {
    target: Option<PhysicalOutputTarget>,
    revision: u64,
    identity: OutputColorPipelineIdentity,
}

#[derive(Clone, Debug, Default)]
pub(in crate::compositor) struct OutputColorStage {
    pub(in crate::compositor) declaration: Option<OutputColorDeclaration>,
    pub(in crate::compositor) managed_off: Option<managed::PreparedColorOutput>,
    pub(in crate::compositor) prepared: Option<PreparedOutputColor>,
    pub(in crate::compositor) observation: Option<OutputColorObservation>,
    selected: Option<OutputColorSubmission>,
    pub(in crate::compositor) frame_failure: Option<(usize, u64)>,
}
impl OutputColorStage {
    pub(in crate::compositor) fn select(
        &mut self,
        declaration: Option<OutputColorDeclaration>,
        prepared: Option<PreparedOutputColor>,
        display: &DesktopDisplay,
        revision: u64,
    ) {
        if declaration
            .as_ref()
            .is_some_and(|value| !value.target.matches_display(display))
        {
            self.declaration = declaration;
            self.unavailable(OutputColorUnavailableReason::StaleTarget);
            return;
        }
        let needs_stage = declaration
            .as_ref()
            .is_some_and(|value| !value.is_identity())
            || prepared.as_ref().is_some_and(|p| p.managed.is_some());
        let ready = declaration
            .as_ref()
            .zip(prepared.as_ref())
            .is_some_and(|(value, p)| {
                value.target == p.declaration.target
                    && value.same_pixel_math(&p.declaration)
                    && display
                        .orientation
                        .size(display.mode.width, display.mode.height)
                        == (p.grid.device_width, p.grid.device_height)
            });
        if needs_stage != prepared.is_some() || (needs_stage && !ready) {
            self.declaration = declaration;
            self.unavailable(OutputColorUnavailableReason::PreparationFailed);
            return;
        }
        let identity = prepared
            .as_ref()
            .map_or(OutputColorPipelineIdentity::Unadjusted, |p| {
                p.identity.clone()
            });
        let target = display.physical_target();
        if self
            .selected
            .as_ref()
            .is_some_and(|s| s.target == target && s.identity == identity)
            && self.prepared.as_ref().map(|p| p.grid) == prepared.as_ref().map(|p| p.grid)
        {
            self.declaration = declaration;
            self.prepared = prepared;
            return;
        }
        self.selected = Some(OutputColorSubmission {
            target,
            revision,
            identity: identity.clone(),
        });
        self.declaration = declaration;
        self.prepared = prepared;
        self.observation = display.physical.as_ref().map(|_| OutputColorObservation {
            prepared: Some(identity),
            presented: None,
            unavailable: None,
        });
    }
    pub(in crate::compositor) fn unavailable(&mut self, reason: OutputColorUnavailableReason) {
        self.prepared = None;
        self.selected = None;
        self.observation = Some(OutputColorObservation {
            unavailable: Some(reason),
            ..Default::default()
        });
    }
    pub(in crate::compositor) fn interrupted(&mut self) {
        if let Some(observation) = &mut self.observation {
            observation.presented = None;
        }
    }
    /// A missing selected proof is an unavailable adopted pipeline, including
    /// Off. Only a previous frame's transient application failure is retryable.
    pub(in crate::compositor) fn managed_frame_ready(&self) -> bool {
        self.selected.is_some()
            && self.observation.as_ref().is_none_or(|o| {
                o.unavailable.is_none()
                    || o.unavailable == Some(OutputColorUnavailableReason::ApplicationFailed)
            })
    }
    pub(in crate::compositor) fn application_failed(&mut self) {
        if self.selected.is_some() {
            self.observation = Some(OutputColorObservation {
                unavailable: Some(OutputColorUnavailableReason::ApplicationFailed),
                ..Default::default()
            });
        }
    }
    pub(in crate::compositor) fn application_ready(&mut self) {
        if self
            .observation
            .as_ref()
            .is_some_and(|o| o.unavailable == Some(OutputColorUnavailableReason::ApplicationFailed))
        {
            self.observation = self
                .selected
                .as_ref()
                .map(|selected| OutputColorObservation {
                    prepared: Some(selected.identity.clone()),
                    ..Default::default()
                });
        }
    }
    pub(in crate::compositor) fn ensure_current(&mut self, display: &DesktopDisplay) {
        if self
            .selected
            .as_ref()
            .is_some_and(|s| s.target != display.physical_target())
        {
            self.unavailable(OutputColorUnavailableReason::StaleTarget);
        }
    }
    pub(in crate::compositor) fn observation_for(
        &self,
        display: &DesktopDisplay,
    ) -> Option<OutputColorObservation> {
        if self
            .selected
            .as_ref()
            .is_some_and(|s| s.target != display.physical_target())
        {
            return Some(OutputColorObservation {
                unavailable: Some(OutputColorUnavailableReason::StaleTarget),
                ..Default::default()
            });
        }
        self.observation.clone()
    }
    pub(in crate::compositor) fn submission(&self) -> Option<OutputColorSubmission> {
        self.selected.clone()
    }
    pub(in crate::compositor) fn matches_submission(
        &self,
        submission: &Option<OutputColorSubmission>,
        display: &DesktopDisplay,
        state_revision: u64,
    ) -> bool {
        submission == &self.selected
            && submission.as_ref().is_none_or(|s| {
                s.target == display.physical_target() && state_revision >= s.revision
            })
    }
    pub(in crate::compositor) fn complete(
        &mut self,
        submission: Option<OutputColorSubmission>,
        display: &DesktopDisplay,
        state_revision: u64,
    ) {
        if self.matches_submission(&submission, display, state_revision) {
            if let (Some(observation), Some(submission)) = (&mut self.observation, submission) {
                if observation.unavailable.is_none()
                    && observation.prepared.as_ref() == Some(&submission.identity)
                {
                    observation.presented = Some(submission.identity);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "color_tests.rs"]
mod tests;

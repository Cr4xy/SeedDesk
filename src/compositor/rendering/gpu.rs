//! Generic GLES primitives. Programs are prepared at the generation transaction boundary.
//!
//! This is the broker's own drawing path, kept whole as the fallback beside
//! the unified engine. `seeddesk-renderer` draws an output when the generation
//! publishes a retained scene and the device's render daemon runs
//! (`hardware::outputs::submit_retained_scene_frame`). These primitives draw
//! every other frame: `HeadlessSession`, VKMS, a generation without a
//! retained scene, and a device whose daemon is missing or has failed.
use super::*;
use crate::desktop_protocol::{BackdropBlur, SceneBackdrop, WindowEffect};
use smithay::backend::renderer::gles::{GlesPixelProgram, Uniform, UniformName, UniformType};
use smithay::backend::renderer::Texture;

#[path = "particles.rs"]
mod particles;
pub(in crate::compositor) use particles::{particle_elements, PreparedCustomParticleSprite};
#[path = "gpu/background.rs"]
mod background;
pub(in crate::compositor) use background::BackgroundLayer;

#[path = "gpu/timing.rs"]
mod timing;
use crate::performance::{GpuPass, GpuProgramKind};
pub(in crate::compositor) use timing::{
    collect_gpu_timings, timed, timed_on, GpuTimer, GpuTimingScope, SharedGpuTimer,
};

/// Compiles one GPU program of `kind`, counting the compilation and timing
/// it under the kind alone: what the program is made of stays out of the
/// performance record.
pub(in crate::compositor) fn compiled<T, E>(
    kind: GpuProgramKind,
    compile: impl FnOnce() -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let started = crate::clock::measurement();
    let result = compile();
    let recorder = performance::recorder();
    match &result {
        Ok(_) => recorder.record_gpu_program_compiled(kind, crate::clock::measured_since(started)),
        Err(_) => recorder.increment(Counter::GpuProgramCompileFailures),
    }
    result
}

pub(in crate::compositor) fn program_kept() {
    performance::recorder().increment(Counter::GpuProgramCacheHits);
}

const SHAPE_FUNCTION: &str = r#"
uniform vec4 shape_rect;
uniform vec4 corners;
float box_distance(vec2 point) {
    vec2 p = point - shape_rect.xy - shape_rect.zw * 0.5;
    vec2 q = abs(p) - shape_rect.zw * 0.5;
    float c = p.y < 0.0 ? (p.x < 0.0 ? corners.x : corners.y) : (p.x < 0.0 ? corners.w : corners.z);
    float rect = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0);
    if (c < -65536.0) {
        float reach = min(shape_rect.z, shape_rect.w) * 0.5;
        float s = min(-(c + 65536.0), reach);
        if (q.x <= 0.0 && q.y <= 0.0) return max(rect, s - length(q));
        if (q.x <= -s || q.y <= -s) return rect;
        return min(length(vec2(q.x + s, q.y)), length(vec2(q.x, q.y + s)));
    }
    if (c < 0.0) return max(rect, (q.x + q.y - c) * 0.7071067811865476);
    q += c;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - c;
}
float coverage(float d) { return clamp(0.5 - d, 0.0, 1.0); }
vec4 premultiply(vec4 c) { return vec4(c.rgb*c.a,c.a); }
vec4 over(vec4 a, vec4 b) { return a + b*(1.0-a.a); }
"#;
const BOX_MAIN: &str = r#"
uniform float linear_scene;
float srgb_forward(float x) { return x <= 0.04045 ? x/12.92 : pow((x+0.055)/1.055,2.4); }
float canonical_srgb(float x) {
    float p=clamp(x,0.0,1.0)*4095.0;float lo=floor(p);
    float a=floor(srgb_forward(lo/4095.0)*65535.0+0.5)/65535.0;
    float b=floor(srgb_forward(min(lo+1.0,4095.0)/4095.0)*65535.0+0.5)/65535.0;
    return mix(a,b,p-lo);
}
vec4 source_color(vec4 c) {
    if (linear_scene > 0.5) c.rgb=vec3(canonical_srgb(c.r),canonical_srgb(c.g),canonical_srgb(c.b));
    return c;
}
uniform vec2 region_origin;
uniform vec4 fill_a;
uniform vec4 fill_b;
uniform vec4 gradient;
uniform float fill_kind;
uniform float border_width;
uniform vec4 border_color;
uniform vec4 shadow_color;
uniform vec3 shadow_geometry;
void main() {
    vec2 p = region_origin + v_coords * size;
    float d = box_distance(p);
    float body = coverage(d);
    float inner = coverage(d + border_width);
    vec2 uv = (p-shape_rect.xy)/shape_rect.zw;
    float t = 0.0;
    if (fill_kind == 1.0) { vec2 delta=gradient.zw-gradient.xy; t=clamp(dot(uv-gradient.xy,delta)/dot(delta,delta),0.0,1.0); }
    if (fill_kind == 2.0) t=clamp(length(uv-gradient.xy)/gradient.z,0.0,1.0);
    vec4 fill = source_color(mix(fill_a,fill_b,t)); fill.a *= inner;
    vec4 border = source_color(border_color); border.a *= max(body-inner,0.0);
    float shadow_d = max(box_distance(p-shadow_geometry.xy),0.0);
    float sigma = max(shadow_geometry.z,1.0)/3.0;
    vec4 shadow = source_color(shadow_color); shadow.a *= exp(-0.5*shadow_d*shadow_d/(sigma*sigma));
    gl_FragColor = over(premultiply(fill)+premultiply(border),premultiply(shadow)) * alpha;
}
"#;
const TEXTURE_HEADER: &str = r#"#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
#if defined(EXTERNAL)
uniform highp samplerExternalOES tex;
#else
uniform highp sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;
varying float v_shade;
"#;
const BLUR_MAIN: &str = r#"
uniform vec2 blur_step;
uniform vec2 output_size;
uniform float masking;
uniform vec4 blur_tint;
void main() {
    vec4 c=vec4(0.0); float total=0.0;
    for (int i=-8;i<=8;i++) {
        float d=float(i)/8.0; float weight=exp(-4.5*d*d);
        c += texture2D(tex,clamp(v_coords+d*blur_step,vec2(0.0),vec2(1.0)))*weight; total+=weight;
    }
    c /= total;
    if (masking == 1.0) c=over(premultiply(blur_tint),c)*coverage(box_distance(v_coords*output_size));
    gl_FragColor=c*alpha;
}
"#;
fn uniforms(names: &[(&'static str, UniformType)]) -> Vec<UniformName<'static>> {
    names
        .iter()
        .map(|(name, kind)| UniformName::new(*name, *kind))
        .collect()
}

#[derive(Debug, Default)]
pub(in crate::compositor) struct GpuPrograms {
    shaped: Option<GlesPixelProgram>,
    particle: Option<GlesPixelProgram>,
    particle_sprite: Option<GlesTexProgram>,
    custom_particle_sprites: HashMap<u64, PreparedCustomParticleSprite>,
    blur: Option<GlesTexProgram>,
    effects: HashMap<String, GlesTexProgram>,
    backgrounds: HashMap<String, GlesPixelProgram>,
    /// Ordered programs declared by the last prepared scene (effect, background);
    /// cache hits are counted only when this list changes so unchanged re-prepares count nothing.
    declared: Vec<String>,
}
impl GpuPrograms {
    pub(super) fn box_program(&self) -> Option<GlesPixelProgram> {
        self.shaped.clone()
    }

    pub(in crate::compositor) fn particle_program(&self) -> Option<&GlesPixelProgram> {
        self.particle.as_ref()
    }

    pub(in crate::compositor) fn particle_sprite_program(&self) -> Option<&GlesTexProgram> {
        self.particle_sprite.as_ref()
    }

    pub(in crate::compositor) fn custom_particle_sprites(
        &self,
    ) -> &HashMap<u64, PreparedCustomParticleSprite> {
        &self.custom_particle_sprites
    }

    pub(in crate::compositor) fn prepare(
        &mut self,
        renderer: &mut GlesRenderer,
        scene: &GpuScene,
        active_scene: Option<&GpuScene>,
    ) -> Result<()> {
        let active = active_scene
            .and_then(|s| s.effect.as_ref())
            .map(|effect| effect.source.as_str());
        let declared = scene
            .effect
            .iter()
            .map(|effect| effect.source.as_str())
            .chain(
                scene
                    .background_program
                    .iter()
                    .map(|background| background.source.as_str()),
            );
        let newly_declared = !declared
            .clone()
            .eq(self.declared.iter().map(String::as_str));
        if newly_declared {
            self.declared = declared.map(str::to_owned).collect();
        }
        if self.shaped.is_none() {
            let source=format!("precision highp float;\nuniform vec2 size;\nuniform float alpha;\nvarying vec2 v_coords;\n{SHAPE_FUNCTION}{BOX_MAIN}");
            self.shaped = Some(
                compiled(GpuProgramKind::ShapedBox, || {
                    renderer.compile_custom_pixel_shader(
                        source,
                        &uniforms(&[
                            ("linear_scene", UniformType::_1f),
                            ("shape_rect", UniformType::_4f),
                            ("corners", UniformType::_4f),
                            ("region_origin", UniformType::_2f),
                            ("fill_a", UniformType::_4f),
                            ("fill_b", UniformType::_4f),
                            ("gradient", UniformType::_4f),
                            ("fill_kind", UniformType::_1f),
                            ("border_width", UniformType::_1f),
                            ("border_color", UniformType::_4f),
                            ("shadow_color", UniformType::_4f),
                            ("shadow_geometry", UniformType::_3f),
                        ]),
                    )
                })
                .context("prepare the shaped box shader")?,
            );
        }
        // Compiled with the device rather than when particles are first
        // declared, which is the first frame of a theme's first burst.
        if self.particle.is_none() {
            self.particle = Some(
                compiled(GpuProgramKind::Particle, || {
                    renderer.compile_custom_pixel_shader(
                        format!(
                            "precision highp float;\nuniform vec2 size;\nuniform float alpha;\n\
                             varying vec2 v_coords;\n{}",
                            particles::PARTICLE_MAIN
                        ),
                        &uniforms(&particles::PARTICLE_UNIFORMS),
                    )
                })
                .context("prepare the particle shader")?,
            );
        }
        if self.particle_sprite.is_none() {
            self.particle_sprite = Some(
                compiled(GpuProgramKind::Particle, || {
                    renderer.compile_custom_texture_shader(
                        format!("{TEXTURE_HEADER}{}", particles::PARTICLE_SPRITE_MAIN),
                        &uniforms(&particles::PARTICLE_SPRITE_UNIFORMS),
                    )
                })
                .context("prepare the custom particle sprite shader")?,
            );
        }
        // Keep active scene's custom sprite textures alive alongside the candidate's so a failed
        // migration never drops the standing scene's textures.
        self.custom_particle_sprites.retain(|id, _| {
            scene
                .custom_particle_sprites
                .iter()
                .any(|sprite| sprite.id == *id)
                || active_scene.is_some_and(|standing| {
                    standing
                        .custom_particle_sprites
                        .iter()
                        .any(|sprite| sprite.id == *id)
                })
        });
        for sprite in &scene.custom_particle_sprites {
            let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
            for &b in sprite.rgba.iter() {
                digest = (digest ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
            }
            if self
                .custom_particle_sprites
                .get(&sprite.id)
                .is_some_and(|kept| {
                    kept.width == sprite.width
                        && kept.height == sprite.height
                        && kept.tumble_shade == sprite.tumble_shade
                        && kept.digest == digest
                })
            {
                continue;
            }
            let texture = renderer
                .import_memory(
                    &sprite.rgba,
                    SUPPORTED_CAPTURE_FORMAT,
                    (sprite.width as i32, sprite.height as i32).into(),
                    false,
                )
                .context("prepare custom particle sprite texture")?;
            self.custom_particle_sprites.insert(
                sprite.id,
                PreparedCustomParticleSprite {
                    texture,
                    width: sprite.width,
                    height: sprite.height,
                    tumble_shade: sprite.tumble_shade,
                    digest,
                },
            );
        }
        if self.blur.is_none() {
            self.blur = Some(
                compiled(GpuProgramKind::BackdropBlur, || {
                    renderer.compile_custom_texture_shader(
                        format!("{TEXTURE_HEADER}{SHAPE_FUNCTION}{BLUR_MAIN}"),
                        &uniforms(&[
                            ("shape_rect", UniformType::_4f),
                            ("corners", UniformType::_4f),
                            ("blur_step", UniformType::_2f),
                            ("output_size", UniformType::_2f),
                            ("masking", UniformType::_1f),
                            ("blur_tint", UniformType::_4f),
                        ]),
                    )
                })
                .context("prepare the backdrop blur shader")?,
            );
        }
        if let Some(effect) = &scene.effect {
            if self.effects.contains_key(&effect.source) {
                if newly_declared {
                    program_kept();
                }
            } else {
                let mut names = vec![
                    ("time_seconds", UniformType::_1f),
                    ("output_size", UniformType::_2f),
                    ("pointer_position", UniformType::_2f),
                ];
                names.extend([
                    ("theme_parameters[0]", UniformType::_4f),
                    ("theme_parameters[1]", UniformType::_4f),
                    ("theme_parameters[2]", UniformType::_4f),
                    ("theme_parameters[3]", UniformType::_4f),
                ]);
                let source=format!("{TEXTURE_HEADER}\nuniform float time_seconds;\nuniform vec2 output_size;\nuniform vec2 pointer_position;\nuniform vec4 theme_parameters[4];\n{}\nvoid main() {{ gl_FragColor=clamp(seeddesk_effect(v_coords,texture2D(tex,v_coords)),0.0,1.0)*alpha; }}",effect.source);
                let program = compiled(GpuProgramKind::ScreenEffect, || {
                    renderer.compile_custom_texture_shader(source, &uniforms(&names))
                })
                .context("prepare the full-screen effect shader")?;
                // At most the active program and this prepared candidate survive.
                self.effects
                    .retain(|source, _| Some(source.as_str()) == active);
                self.effects.insert(effect.source.clone(), program);
            }
        } else {
            self.effects
                .retain(|source, _| Some(source.as_str()) == active);
        }
        self.prepare_background(renderer, scene, newly_declared)?;
        Ok(())
    }
}

/// A shader quad in exact output device pixels; it never offers a hardware plane.
#[derive(Debug)]
pub(in crate::compositor) struct GpuRenderElement {
    id: Id,
    rectangle: SmithayRectangle<i32, Physical>,
    program: GpuProgram,
    pass: GpuPass,
    uniforms: Vec<Uniform<'static>>,
    /// Where in `rectangle`, measured from its corner, the quad may draw:
    /// disjoint rectangles, or nothing for all of it.
    clip: Vec<SmithayRectangle<i32, Physical>>,
    /// Per-commit damage for retained quads (`BackdropCache`); `None` indicates a freshly created
    /// quad damaged whole.
    damage: Option<DamageSnapshot<i32, Physical>>,
}
#[derive(Debug)]
enum GpuProgram {
    Destination(linear::WorkingTexture, managed::PreparedColorOutput),
    Scene(SceneTexture),
    Box(GlesPixelProgram),
    Texture(SceneTexture, GlesTexProgram),
    CustomParticle(GlesTexture, GlesTexProgram),
    Color(GlesTexture, std::rc::Rc<super::color::ColorResources>),
}
impl Element for GpuRenderElement {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.damage
            .as_ref()
            .map_or_else(CommitCounter::default, DamageSnapshot::current_commit)
    }
    fn src(&self) -> SmithayRectangle<f64, BufferCoord> {
        SmithayRectangle::from_size(SmithaySize::from((
            self.rectangle.size.w as f64,
            self.rectangle.size.h as f64,
        )))
    }
    fn geometry(&self, _scale: SmithayScale<f64>) -> SmithayRectangle<i32, Physical> {
        self.rectangle
    }
    fn damage_since(
        &self,
        _scale: SmithayScale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        let whole = || DamageSet::from_slice(&[SmithayRectangle::from_size(self.rectangle.size)]);
        match &self.damage {
            // A commit too old for the history to answer is the whole quad.
            Some(damage) => damage.damage_since(commit).unwrap_or_else(whole),
            None if commit == Some(self.current_commit()) => DamageSet::default(),
            None => whole(),
        }
    }
}
impl RenderElement<GlesRenderer> for GpuRenderElement {
    fn draw(
        &self,
        frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
        _opaque: &[SmithayRectangle<i32, Physical>],
    ) -> std::result::Result<(), <GlesRenderer as RendererSuper>::Error> {
        let clipped;
        let damage = if self.clip.is_empty() {
            damage
        } else {
            clipped = damage
                .iter()
                .flat_map(|region| self.clip.iter().filter_map(|cut| region.intersection(*cut)))
                .collect::<Vec<_>>();
            if clipped.is_empty() {
                return Ok(());
            }
            &clipped
        };
        let _span = record_draw(damage);
        timed(self.pass, || match &self.program {
            GpuProgram::Scene(texture) => {
                texture.draw(frame, src, dst, damage, &[], Transform::Normal, 1.0, None)
            }
            GpuProgram::Destination(texture, output) => {
                output.draw(texture, frame, src, dst, damage)
            }
            GpuProgram::Color(texture, resources) => {
                resources.draw(texture, frame, src, dst, damage)
            }
            GpuProgram::Box(program) => frame.render_pixel_shader_to(
                program,
                src,
                dst,
                SmithaySize::from((self.rectangle.size.w, self.rectangle.size.h)),
                Some(damage),
                1.0,
                &self.uniforms,
            ),
            GpuProgram::Texture(texture, program) => frame.render_texture_from_to(
                texture.native(),
                src,
                dst,
                damage,
                &[],
                Transform::Normal,
                1.0,
                Some(program),
                &self.uniforms,
            ),
            GpuProgram::CustomParticle(texture, program) => {
                let tex_size = texture.size();
                let scale_x = tex_size.w as f64 / f64::from(self.rectangle.size.w.max(1));
                let scale_y = tex_size.h as f64 / f64::from(self.rectangle.size.h.max(1));
                let tex_src = SmithayRectangle::new(
                    (src.loc.x * scale_x, src.loc.y * scale_y).into(),
                    (src.size.w * scale_x, src.size.h * scale_y).into(),
                );
                frame.render_texture_from_to(
                    texture,
                    tex_src,
                    dst,
                    damage,
                    &[],
                    Transform::Normal,
                    1.0,
                    Some(program),
                    &self.uniforms,
                )
            }
        })
    }
}
pub(super) fn destination_element(
    id: Id,
    texture: linear::WorkingTexture,
    output: managed::PreparedColorOutput,
    grid: scene::OutputGrid,
    damage: DamageSnapshot<i32, Physical>,
) -> GpuRenderElement {
    GpuRenderElement {
        id,
        rectangle: full_rect(grid),
        program: GpuProgram::Destination(texture, output),
        pass: GpuPass::ColorTransform,
        uniforms: Vec::new(),
        clip: Vec::new(),
        damage: Some(damage),
    }
}

pub(super) fn color_element(
    id: Id,
    texture: GlesTexture,
    resources: std::rc::Rc<super::color::ColorResources>,
    grid: scene::OutputGrid,
    damage: DamageSnapshot<i32, Physical>,
) -> GpuRenderElement {
    GpuRenderElement {
        id,
        rectangle: full_rect(grid),
        program: GpuProgram::Color(texture, resources),
        pass: GpuPass::ColorTransform,
        uniforms: Vec::new(),
        clip: Vec::new(),
        damage: Some(damage),
    }
}
fn full_rect(grid: scene::OutputGrid) -> SmithayRectangle<i32, Physical> {
    SmithayRectangle::from_size((grid.device_width, grid.device_height).into())
}
fn shape_uniforms(shape: &BoxShape, grid: scene::OutputGrid) -> Vec<Uniform<'static>> {
    let scale = grid.scale_percent as f32 / 100.0 / SCENE_UNITS_PER_PIXEL as f32;
    let r = shape.rectangle;
    let corners = shape.corners.map(|c| match c {
        BoxCorner::Square => 0.0,
        BoxCorner::Radius(v) => v as f32 * scale,
        BoxCorner::Cut(v) => -(v as f32) * scale,
        BoxCorner::Scoop(v) if v > 0 => -(v as f32 * scale + 65536.0),
        BoxCorner::Scoop(_) => 0.0,
    });
    vec![
        Uniform::new(
            "shape_rect",
            [
                ((i64::from(r.x) - i64::from(grid.rectangle.x) * i64::from(SCENE_UNITS_PER_PIXEL))
                    as f32)
                    * scale,
                ((i64::from(r.y) - i64::from(grid.rectangle.y) * i64::from(SCENE_UNITS_PER_PIXEL))
                    as f32)
                    * scale,
                r.width as f32 * scale,
                r.height as f32 * scale,
            ],
        ),
        Uniform::new("corners", corners),
    ]
}
pub(super) fn box_element(
    value: &ShapedBox,
    grid: scene::OutputGrid,
    program: &GlesPixelProgram,
) -> GpuRenderElement {
    let scale = grid.scale_percent as f32 / 100.0 / SCENE_UNITS_PER_PIXEL as f32;
    let r = value.shape.rectangle;
    let shadow = value.shadow.as_ref();
    let padding = shadow.map_or(1.0, |s| {
        (2.0 * s.blur_radius as f32
            + s.offset[0].unsigned_abs().max(s.offset[1].unsigned_abs()) as f32)
            * scale
            + 1.0
    });
    let x = (((r.x as i64 - i64::from(grid.rectangle.x) * 1024) as f32) * scale - padding)
        .floor()
        .max(0.0) as i32;
    let y = (((r.y as i64 - i64::from(grid.rectangle.y) * 1024) as f32) * scale - padding)
        .floor()
        .max(0.0) as i32;
    let right = (((r.right() - i64::from(grid.rectangle.x) * 1024) as f32) * scale + padding)
        .ceil()
        .min(grid.device_width as f32) as i32;
    let bottom = (((r.bottom() - i64::from(grid.rectangle.y) * 1024) as f32) * scale + padding)
        .ceil()
        .min(grid.device_height as f32) as i32;
    let mut values = shape_uniforms(&value.shape, grid);
    let (kind, a, b, gradient) = match value.fill {
        BoxFill::Solid { rgba } => (0.0, rgba, rgba, [0.0; 4]),
        BoxFill::Linear { start, end, colors } => (
            1.0,
            colors[0],
            colors[1],
            [
                start[0] as f32 / 1024.0,
                start[1] as f32 / 1024.0,
                end[0] as f32 / 1024.0,
                end[1] as f32 / 1024.0,
            ],
        ),
        BoxFill::Radial {
            center,
            radius,
            colors,
        } => (
            2.0,
            colors[0],
            colors[1],
            [
                center[0] as f32 / 1024.0,
                center[1] as f32 / 1024.0,
                radius as f32 / 1024.0,
                0.0,
            ],
        ),
    };
    values.extend([
        Uniform::new("linear_scene", if managed::active() { 1.0 } else { 0.0 }),
        Uniform::new("region_origin", [x as f32, y as f32]),
        Uniform::new("fill_kind", kind),
        Uniform::new("fill_a", rgba_f32(a)),
        Uniform::new("fill_b", rgba_f32(b)),
        Uniform::new("gradient", gradient),
        Uniform::new("border_width", value.border_width as f32 * scale),
        Uniform::new("border_color", rgba_f32(value.border_rgba)),
        Uniform::new("shadow_color", rgba_f32(shadow.map_or([0; 4], |s| s.rgba))),
        Uniform::new(
            "shadow_geometry",
            shadow.map_or([0.0; 3], |s| {
                [
                    s.offset[0] as f32 * scale,
                    s.offset[1] as f32 * scale,
                    s.blur_radius as f32 * scale,
                ]
            }),
        ),
    ]);
    GpuRenderElement {
        id: Id::new(),
        rectangle: SmithayRectangle::new((x, y).into(), (right - x, bottom - y).into()),
        program: GpuProgram::Box(program.clone()),
        pass: GpuPass::Shell,
        uniforms: values,
        clip: Vec::new(),
        damage: None,
    }
}
fn compose_texture<E: RenderElement<GlesRenderer>>(
    renderer: &mut GlesRenderer,
    grid: scene::OutputGrid,
    elements: &[E],
    clear: [f32; 4],
) -> Result<SceneTexture> {
    compose_texture_with_states(renderer, grid, elements, clear).map(|(texture, _)| texture)
}
fn compose_texture_with_states<E: RenderElement<GlesRenderer>>(
    renderer: &mut GlesRenderer,
    grid: scene::OutputGrid,
    elements: &[E],
    clear: [f32; 4],
) -> Result<(
    SceneTexture,
    smithay::backend::renderer::element::RenderElementStates,
)> {
    let mut texture = managed::scratch(renderer, (grid.device_width, grid.device_height).into())?;
    let mut framebuffer = renderer.bind(texture.native_mut())?;
    let mut tracker = OutputDamageTracker::new(
        full_rect(grid).size,
        grid.scale_percent as f64 / 100.0,
        Transform::Normal,
    );
    let result = tracker.render_output(renderer, &mut framebuffer, 0, elements, clear)?;
    let states = result.states.clone();
    drop(framebuffer);
    Ok((texture, states))
}
fn texture_element(
    texture: SceneTexture,
    program: GlesTexProgram,
    grid: scene::OutputGrid,
    uniforms: Vec<Uniform<'static>>,
) -> SeedDeskRenderElement {
    SeedDeskRenderElement::Gpu(GpuRenderElement {
        id: Id::new(),
        rectangle: full_rect(grid),
        program: GpuProgram::Texture(texture, program),
        pass: GpuPass::BackdropBlur,
        uniforms,
        clip: Vec::new(),
        damage: None,
    })
}

/// Blurs `below` and tints/masks to `value` as an output-sized element clipped to `clip` (output
/// device pixels, or whole if empty), with the second pass drawn inline.
fn backdrop_element(
    renderer: &mut GlesRenderer,
    programs: &GpuPrograms,
    grid: scene::OutputGrid,
    below: &[SeedDeskRenderElement],
    value: &BackdropBlur,
    clip: Vec<SmithayRectangle<i32, Physical>>,
    clear: [f32; 4],
) -> Result<SeedDeskRenderElement> {
    let mut element = blur_passes(renderer, programs, grid, below, value, clear)?;
    if let SeedDeskRenderElement::Gpu(element) = &mut element {
        element.clip = clip;
    }
    Ok(element)
}

fn blur_passes(
    renderer: &mut GlesRenderer,
    programs: &GpuPrograms,
    grid: scene::OutputGrid,
    below: &[SeedDeskRenderElement],
    value: &BackdropBlur,
    clear: [f32; 4],
) -> Result<SeedDeskRenderElement> {
    let program = programs
        .blur
        .as_ref()
        .context("backdrop program was not prepared")?;
    timed_on(renderer, GpuPass::BackdropBlur, |renderer| {
        blur_passes_timed(renderer, program, grid, below, value, clear)
    })
}

fn blur_passes_timed(
    renderer: &mut GlesRenderer,
    program: &GlesTexProgram,
    grid: scene::OutputGrid,
    below: &[SeedDeskRenderElement],
    value: &BackdropBlur,
    clear: [f32; 4],
) -> Result<SeedDeskRenderElement> {
    let source = compose_texture(renderer, grid, below, clear)?;
    let radius = value.blur_radius as f32 * grid.scale_percent as f32 / 100.0 / 1024.0;
    let mut horizontal = shape_uniforms(&value.shape, grid);
    horizontal.extend([
        Uniform::new("blur_step", [radius / grid.device_width as f32, 0.0]),
        Uniform::new(
            "output_size",
            [grid.device_width as f32, grid.device_height as f32],
        ),
        Uniform::new("masking", 0.0),
        Uniform::new("blur_tint", [0.0; 4]),
    ]);
    let temporary = texture_element(source, program.clone(), grid, horizontal);
    let texture = compose_texture(renderer, grid, &[temporary], [0.0; 4])?;
    let mut vertical = shape_uniforms(&value.shape, grid);
    vertical.extend([
        Uniform::new("blur_step", [0.0, radius / grid.device_height as f32]),
        Uniform::new(
            "output_size",
            [grid.device_width as f32, grid.device_height as f32],
        ),
        Uniform::new("masking", 1.0),
        Uniform::new("blur_tint", managed::shell_rgba(value.tint)),
    ]);
    Ok(texture_element(texture, program.clone(), grid, vertical))
}

/// Caches a display-sized finished blur and a stand-in `OutputDamageTracker` of what sits behind
/// it, re-blurring only on behind-damage or blur/tint/shape/clear/grid changes. Drops the old
/// texture before allocating a replacement so peak memory matches uncached blurring.
#[derive(Debug)]
pub(in crate::compositor) struct BackdropCache {
    behind: Option<OutputDamageTracker>,
    made_for: Option<BlurMadeFor>,
    blurred: Option<SceneTexture>,
    id: Id,
    damage: DamageBag<i32, Physical>,
    /// Where the last frame drew it.
    clip: Vec<SmithayRectangle<i32, Physical>>,
}

#[derive(Debug, PartialEq)]
struct BlurMadeFor {
    grid: scene::OutputGrid,
    clear: [u32; 4],
    value: BackdropBlur,
}

impl Default for BackdropCache {
    fn default() -> Self {
        Self {
            behind: None,
            made_for: None,
            blurred: None,
            id: Id::new(),
            damage: DamageBag::default(),
            clip: Vec::new(),
        }
    }
}

/// Where a quad covering `whole` draws inside `clip`, an empty clip being all
/// of it.
fn drawn_inside(
    clip: &[SmithayRectangle<i32, Physical>],
    whole: SmithayRectangle<i32, Physical>,
) -> Vec<SmithayRectangle<i32, Physical>> {
    if clip.is_empty() {
        vec![whole]
    } else {
        clip.to_vec()
    }
}

fn clip_changes(
    old: &[SmithayRectangle<i32, Physical>],
    new: &[SmithayRectangle<i32, Physical>],
    whole: SmithayRectangle<i32, Physical>,
) -> Vec<SmithayRectangle<i32, Physical>> {
    let (old, new) = (drawn_inside(old, whole), drawn_inside(new, whole));
    let mut changed = SmithayRectangle::subtract_rects_many(old.clone(), new.iter().copied());
    changed.extend(SmithayRectangle::subtract_rects_many(new, old));
    changed
}

/// [`backdrop_element`], kept in `cache` from one frame to the next and
/// drawn again as it stands while nothing behind it, the blur nor the
/// display changed. `program` samples the kept blur where a frame draws it.
#[allow(clippy::too_many_arguments)]
fn cached_backdrop_element(
    renderer: &mut GlesRenderer,
    programs: &GpuPrograms,
    program: &GlesTexProgram,
    grid: scene::OutputGrid,
    below: &[SeedDeskRenderElement],
    value: &BackdropBlur,
    clip: Vec<SmithayRectangle<i32, Physical>>,
    clear: [f32; 4],
    cache: &mut BackdropCache,
) -> Result<SeedDeskRenderElement> {
    let whole = full_rect(grid);
    let made_for = BlurMadeFor {
        grid,
        clear: clear.map(f32::to_bits),
        value: value.clone(),
    };
    if cache.made_for.as_ref().is_none_or(|made| made.grid != grid)
        || cache
            .blurred
            .as_ref()
            .is_some_and(|texture| !texture.matches_current_domain())
    {
        cache.made_for = None;
        cache.behind = Some(OutputDamageTracker::new(
            whole.size,
            grid.scale_percent as f64 / 100.0,
            Transform::Normal,
        ));
    }
    // Asked every frame, so it answers for what changed since the last one.
    let changed_behind = cache
        .behind
        .as_mut()
        .is_none_or(|tracker| !matches!(tracker.damage_output(1, below), Ok((None, _))));
    let recorder = performance::recorder();
    if changed_behind || cache.made_for.as_ref() != Some(&made_for) || cache.blurred.is_none() {
        cache.blurred = None;
        cache.made_for = None;
        let passes = timed_on(renderer, GpuPass::BackdropBlur, |renderer| {
            blur_passes(renderer, programs, grid, below, value, clear)
                .and_then(|vertical| compose_texture(renderer, grid, &[vertical], [0.0; 4]))
        });
        let blurred = match passes {
            Ok(blurred) => blurred,
            Err(error) => {
                // What the tracker recorded was never blurred.
                cache.behind = None;
                return Err(error);
            }
        };
        cache.blurred = Some(blurred);
        cache.made_for = Some(made_for);
        // A new blur changes every pixel the last frame drew it in and every
        // pixel this one draws it in.
        let mut changed = drawn_inside(&cache.clip, whole);
        changed.extend(drawn_inside(&clip, whole));
        cache.damage.add(changed);
        recorder.increment(Counter::BackdropBlurs);
    } else {
        cache.damage.add(clip_changes(&cache.clip, &clip, whole));
        recorder.increment(Counter::BackdropBlursKept);
    }
    cache.clip.clone_from(&clip);
    let texture = cache
        .blurred
        .clone()
        .context("a kept backdrop holds its blur")?;
    Ok(SeedDeskRenderElement::Gpu(GpuRenderElement {
        id: cache.id.clone(),
        rectangle: whole,
        program: if matches!(texture, SceneTexture::Linear { .. }) {
            // Retained working content uses the signed high-precision sampler
            // and exact-grid copy path, never the encoded legacy copy program.
            GpuProgram::Scene(texture)
        } else {
            GpuProgram::Texture(texture, program.clone())
        },
        pass: GpuPass::BackdropBlur,
        uniforms: Vec::new(),
        clip,
        damage: Some(cache.damage.snapshot()),
    }))
}

/// Insert a backdrop placed among the shell's own art at `at`, where it
/// samples exactly what the frame holds behind it there: the shell art past
/// its insertion point, every client and the desktop. With a `cache` and the
/// `program` that draws what it keeps, it is blurred again only when that
/// changed ([`BackdropCache`]); without one, every frame blurs it.
#[allow(clippy::too_many_arguments)]
pub(in crate::compositor) fn insert_placed_backdrop(
    renderer: &mut GlesRenderer,
    programs: &GpuPrograms,
    grid: scene::OutputGrid,
    elements: &mut Vec<SeedDeskRenderElement>,
    at: usize,
    placement: &SceneBackdrop,
    clear: [f32; 4],
    kept: Option<(&GlesTexProgram, &mut BackdropCache)>,
) -> Result<()> {
    let Some(clip) = super::shell_boxes::placed_clip(
        placement.value.shape.rectangle,
        placement.value.shape.rectangle,
        &placement.clip,
        grid,
    ) else {
        return Ok(());
    };
    let element = match kept {
        Some((program, cache)) => cached_backdrop_element(
            renderer,
            programs,
            program,
            grid,
            &elements[at..],
            &placement.value,
            clip,
            clear,
            cache,
        )?,
        None => backdrop_element(
            renderer,
            programs,
            grid,
            &elements[at..],
            &placement.value,
            clip,
            clear,
        )?,
    };
    elements.insert(at, element);
    Ok(())
}
/// Insert an ordered generation layer. Each backdrop samples exactly what precedes it.
pub(in crate::compositor) fn insert_primitives(
    renderer: &mut GlesRenderer,
    programs: &GpuPrograms,
    grid: scene::OutputGrid,
    elements: &mut Vec<SeedDeskRenderElement>,
    at: usize,
    primitives: &[ScenePrimitive],
    clear: [f32; 4],
) -> Result<()> {
    for primitive in primitives {
        let element = match primitive {
            ScenePrimitive::Box(value) => {
                let element = box_element(
                    value,
                    grid,
                    programs
                        .shaped
                        .as_ref()
                        .context("shaped box program was not prepared")?,
                );
                // The silhouette can be on a neighbouring output while its
                // shadow/glow still reaches this one.
                if element.rectangle.is_empty() {
                    continue;
                }
                SeedDeskRenderElement::Gpu(element)
            }
            ScenePrimitive::Backdrop(value) => {
                if !value.shape.rectangle.intersects(grid.rectangle) {
                    continue;
                }
                backdrop_element(
                    renderer,
                    programs,
                    grid,
                    &elements[at..],
                    value,
                    Vec::new(),
                    clear,
                )?
            }
        };
        elements.insert(at, element);
    }
    Ok(())
}
render_elements! {
    pub(in crate::compositor) OutputEffectElement<=GlesRenderer, E>;
    Unchanged=E,
    Effect=GpuRenderElement,
}

/// Effects are display-only and follow magnification and output fitting.
pub(in crate::compositor) fn apply_output_effect<E: RenderElement<GlesRenderer>>(
    renderer: &mut GlesRenderer,
    programs: &GpuPrograms,
    grid: scene::OutputGrid,
    elements: Vec<E>,
    effect: Option<&FullScreenEffect>,
    pointer: [f32; 2],
    clear: [f32; 4],
) -> Result<(
    Vec<OutputEffectElement<E>>,
    Option<smithay::backend::renderer::element::RenderElementStates>,
)> {
    let Some(effect) = effect else {
        return Ok((
            elements
                .into_iter()
                .map(OutputEffectElement::Unchanged)
                .collect(),
            None,
        ));
    };
    let program = programs
        .effects
        .get(&effect.source)
        .context("effect program was not prepared")?;
    timed_on(renderer, GpuPass::ScreenEffect, |renderer| {
        effect_elements(renderer, program, grid, &elements, effect, pointer, clear)
    })
}

fn effect_elements<E: RenderElement<GlesRenderer>>(
    renderer: &mut GlesRenderer,
    program: &GlesTexProgram,
    grid: scene::OutputGrid,
    elements: &[E],
    effect: &FullScreenEffect,
    pointer: [f32; 2],
    clear: [f32; 4],
) -> Result<(
    Vec<OutputEffectElement<E>>,
    Option<smithay::backend::renderer::element::RenderElementStates>,
)> {
    let (texture, states) = compose_texture_with_states(renderer, grid, elements, clear)?;
    let mut values = vec![
        Uniform::new(
            "time_seconds",
            crate::clock::drawing_monotonic().as_secs_f32(),
        ),
        Uniform::new(
            "output_size",
            [grid.device_width as f32, grid.device_height as f32],
        ),
        Uniform::new("pointer_position", pointer),
    ];
    for (i, parameters) in effect.parameters.as_chunks::<4>().0.iter().enumerate() {
        values.push(Uniform::new(
            format!("theme_parameters[{i}]"),
            [
                parameters[0] as f32 / 1024.0,
                parameters[1] as f32 / 1024.0,
                parameters[2] as f32 / 1024.0,
                parameters[3] as f32 / 1024.0,
            ],
        ));
    }
    let managed = managed::active();
    let texture = if managed {
        managed::effect_input(renderer, texture)?
    } else {
        texture
    };
    let mut element = GpuRenderElement {
        id: Id::new(),
        rectangle: full_rect(grid),
        program: GpuProgram::Texture(texture, program.clone()),
        pass: GpuPass::ScreenEffect,
        uniforms: values,
        clip: Vec::new(),
        damage: None,
    };
    if managed {
        let mut target =
            managed::effect_target(renderer, (grid.device_width, grid.device_height).into())?;
        let mut framebuffer = renderer.bind(target.native_mut())?;
        OutputDamageTracker::new(
            full_rect(grid).size,
            grid.scale_percent as f64 / 100.0,
            Transform::Normal,
        )
        .render_output(renderer, &mut framebuffer, 0, &[element], [0.0; 4])?;
        drop(framebuffer);
        element = GpuRenderElement {
            id: Id::new(),
            rectangle: full_rect(grid),
            program: GpuProgram::Scene(managed::effect_result(renderer, target)?),
            pass: GpuPass::ScreenEffect,
            uniforms: Vec::new(),
            clip: Vec::new(),
            damage: None,
        };
    }
    Ok((vec![OutputEffectElement::Effect(element)], Some(states)))
}

/// The fitted upright output and where its source pointer is shown in that output.
pub(in crate::compositor) fn effect_grid(
    surface: &SurfaceRuntime,
    source: scene::OutputGrid,
    pointer: crate::model::Point,
) -> (scene::OutputGrid, [f32; 2]) {
    let native = surface.mode.size();
    let (width, height) = surface
        .orientation
        .size(i32::from(native.0), i32::from(native.1));
    let factor = (width as f32 / source.device_width as f32)
        .min(height as f32 / source.device_height as f32);
    let scale = source.scale_percent as f32 / 100.0;
    let pointer = [
        (width as f32 - source.device_width as f32 * factor) / 2.0
            + (pointer.x as f32 - source.rectangle.x as f32) * scale * factor,
        (height as f32 - source.device_height as f32 * factor) / 2.0
            + (pointer.y as f32 - source.rectangle.y as f32) * scale * factor,
    ];
    (
        scene::OutputGrid {
            rectangle: source.rectangle,
            device_width: width,
            device_height: height,
            scale_percent: source.scale_percent,
        },
        pointer,
    )
}

/// GLSL ES 1.00 has no token pasting, so substring checks safely detect all uniform reads (comments
/// only cause extra redraws).
pub(in crate::compositor) const MOVING_EFFECT_UNIFORMS: [&str; 2] =
    ["time_seconds", "pointer_position"];

/// Deterministic watchdog state; a source change rearms a previously dropped effect.
#[derive(Debug, Default)]
pub(in crate::compositor) struct EffectWatchdog {
    source: Option<String>,
    /// Whether the source names a uniform that moves.
    moving: bool,
    overruns: u8,
    scanout_overruns: u8,
    pub(in crate::compositor) dropped: bool,
    pub(in crate::compositor) sampling: bool,
}
impl EffectWatchdog {
    /// Only moving effects schedule another frame after a flip while content underneath is
    /// unchanged, leaving static desktops idle.
    pub(in crate::compositor) fn owes_frame_after_flip(&self) -> bool {
        self.sampling && self.moving && !self.dropped
    }

    pub(in crate::compositor) fn enabled(&mut self, effect: Option<&FullScreenEffect>) -> bool {
        let source = effect.map(|e| e.source.as_str());
        if self.source.as_deref() != source {
            self.source = source.map(str::to_owned);
            self.moving = source.is_some_and(|source| {
                MOVING_EFFECT_UNIFORMS
                    .iter()
                    .any(|uniform| source.contains(uniform))
            });
            self.overruns = 0;
            self.scanout_overruns = 0;
            self.dropped = false;
        }
        source.is_some() && !self.dropped
    }
    pub(in crate::compositor) fn scanout_frame(
        &mut self,
        elapsed: Duration,
        budget: Duration,
    ) -> bool {
        if self.source.is_none() || self.dropped {
            return false;
        }
        self.scanout_overruns = if elapsed > budget {
            self.scanout_overruns.saturating_add(1)
        } else {
            0
        };
        if self.scanout_overruns >= 3 {
            self.dropped = true;
            true
        } else {
            false
        }
    }
    pub(in crate::compositor) fn frame(&mut self, elapsed: Duration, budget: Duration) -> bool {
        if self.source.is_none() || self.dropped {
            return false;
        }
        if elapsed > budget {
            self.overruns = self.overruns.saturating_add(1);
        } else {
            self.overruns = 0;
        }
        if self.overruns >= 3 {
            self.dropped = true;
            return true;
        }
        false
    }
}

/// Source pixels and canonical geometry remain owned by the wrapped client element.
pub(in crate::compositor) struct PresentedWindowElement {
    inner: Box<SeedDeskRenderElement>,
    pivot: [f64; 2],
    factor: [f64; 2],
    translation: [f64; 2],
    /// Pure physical-pixel geometric morph crop (`None` when uncropped).
    crop: Option<CroppedPresentation>,
    bent: Option<BentSurface>,
}

/// Pre-resolved geometric morph crop on a broker-rendered element.
#[derive(Debug)]
struct CroppedPresentation {
    /// Fresh Id per frame so the damage tracker redraws across morph steps cleanly.
    id: Id,
    /// Clipped physical destination geometry (non-empty).
    geometry: SmithayRectangle<i32, Physical>,
    /// Proportionally cropped buffer-space source rectangle (accounting for `Transform`).
    src: SmithayRectangle<f64, BufferCoord>,
}

/// Surface drawn through `bend`'s mesh from `unbent` into `bounds`; uses a fresh `Id` each frame
/// because bending alters pixels even when the surface stands still.
#[derive(Debug)]
pub(in crate::compositor) struct BentSurface {
    pub(in crate::compositor) bend: Bend,
    pub(in crate::compositor) unbent: SmithayRectangle<i32, Physical>,
    pub(in crate::compositor) bounds: SmithayRectangle<i32, Physical>,
    pub(in crate::compositor) id: Id,
}

impl BentSurface {
    pub(in crate::compositor) fn new(bend: Bend, unbent: SmithayRectangle<i32, Physical>) -> Self {
        Self {
            bounds: bend.bounds(unbent),
            bend,
            unbent,
            id: Id::new(),
        }
    }
}

/// Maps `effect.morph` onto an output at `origin` with `scale` via `place`, yielding a
/// physical-pixel geometric crop rectangle (possibly empty if clipped away).
pub(in crate::compositor) fn morph_crop_physical(
    effect: &WindowEffect,
    origin: Rect,
    scale: f64,
    place: impl Fn(usize, f64) -> f64,
) -> Option<SmithayRectangle<i32, Physical>> {
    let morph = effect.morph?;
    let (_, _, [fx, fy, fw, fh]) = morph.crop_rect(effect.progress, effect.frame);
    let x = (f64::from(fx) - origin.x as f64) * scale;
    let y = (f64::from(fy) - origin.y as f64) * scale;
    let x0 = place(0, x).round() as i32;
    let y0 = place(1, y).round() as i32;
    let x1 = place(0, x + f64::from(fw) * scale).round() as i32;
    let y1 = place(1, y + f64::from(fh) * scale).round() as i32;
    Some(SmithayRectangle::new(
        (x0, y0).into(),
        ((x1 - x0).max(0), (y1 - y0).max(0)).into(),
    ))
}

/// Intersects `uncropped` with `crop` and computes the matching buffer-space source rectangle,
/// accounting for `transform`. Returns `None` if the intersection is empty.
pub(in crate::compositor) fn crop_geometry_and_src(
    uncropped: SmithayRectangle<i32, Physical>,
    crop: SmithayRectangle<i32, Physical>,
    src: SmithayRectangle<f64, BufferCoord>,
    transform: Transform,
) -> Option<(
    SmithayRectangle<i32, Physical>,
    SmithayRectangle<f64, BufferCoord>,
)> {
    if uncropped.size.w <= 0 || uncropped.size.h <= 0 {
        return None;
    }
    let cropped = uncropped.intersection(crop)?;
    if cropped.size.w <= 0 || cropped.size.h <= 0 {
        return None;
    }
    if cropped == uncropped {
        return Some((cropped, src));
    }
    let u0 = f64::from(cropped.loc.x - uncropped.loc.x) / f64::from(uncropped.size.w);
    let v0 = f64::from(cropped.loc.y - uncropped.loc.y) / f64::from(uncropped.size.h);
    let du = f64::from(cropped.size.w) / f64::from(uncropped.size.w);
    let dv = f64::from(cropped.size.h) / f64::from(uncropped.size.h);
    let rel_dst = SmithayRectangle::<f64, BufferCoord>::new((u0, v0).into(), (du, dv).into());
    let rel_buf = transform.transform_rect_in(rel_dst, &SmithaySize::from((1.0, 1.0)));
    let cropped_src = SmithayRectangle::new(
        (
            src.loc.x + rel_buf.loc.x * src.size.w,
            src.loc.y + rel_buf.loc.y * src.size.h,
        )
            .into(),
        (rel_buf.size.w * src.size.w, rel_buf.size.h * src.size.h).into(),
    );
    Some((cropped, cropped_src))
}

fn transformed_geometry(
    before: SmithayRectangle<i32, Physical>,
    pivot: [f64; 2],
    factor: [f64; 2],
    translation: [f64; 2],
) -> SmithayRectangle<i32, Physical> {
    let map = |axis: usize, v: i32| {
        (pivot[axis] + (v as f64 - pivot[axis]) * factor[axis] + translation[axis]).round() as i32
    };
    let left = map(0, before.loc.x);
    let top = map(1, before.loc.y);
    SmithayRectangle::new(
        (left, top).into(),
        (
            map(0, before.loc.x.saturating_add(before.size.w)) - left,
            map(1, before.loc.y.saturating_add(before.size.h)) - top,
        )
            .into(),
    )
}

impl Element for PresentedWindowElement {
    fn id(&self) -> &Id {
        if let Some(bent) = &self.bent {
            return &bent.id;
        }
        self.crop
            .as_ref()
            .map_or_else(|| self.inner.id(), |crop| &crop.id)
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn src(&self) -> SmithayRectangle<f64, BufferCoord> {
        self.crop
            .as_ref()
            .map_or_else(|| self.inner.src(), |crop| crop.src)
    }
    fn transform(&self) -> Transform {
        self.inner.transform()
    }
    fn geometry(&self, scale: SmithayScale<f64>) -> SmithayRectangle<i32, Physical> {
        if let Some(bent) = &self.bent {
            return bent.bounds;
        }
        if let Some(crop) = &self.crop {
            return crop.geometry;
        }
        transformed_geometry(
            self.inner.geometry(scale),
            self.pivot,
            self.factor,
            self.translation,
        )
    }
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
}
impl RenderElement<GlesRenderer> for PresentedWindowElement {
    fn draw(
        &self,
        frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
        opaque: &[SmithayRectangle<i32, Physical>],
    ) -> std::result::Result<(), <GlesRenderer as RendererSuper>::Error> {
        timed(GpuPass::Windows, || {
            if let Some(bent) = &self.bent {
                // Drawn whole from where it stands unbent, and bent on its way
                // to the screen within what this frame redraws.
                let whole = [SmithayRectangle::from_size(bent.unbent.size)];
                return frame.with_texture_mesh(bent.bend.mesh(bend_clip(dst, damage)), |frame| {
                    self.inner.draw(frame, src, bent.unbent, &whole, &[])
                });
            }
            self.inner.draw(frame, src, dst, damage, opaque)
        })
    }
}

/// Wraps a window's `elements` with `visual`'s presentation and optional pure geometric morph
/// crop (zero GLSL shaders).
pub(in crate::compositor) fn present_window_elements(
    elements: Vec<SeedDeskRenderElement>,
    visual: Option<&WindowVisualTransform>,
    origin: Rect,
    scale: f64,
) -> Vec<SeedDeskRenderElement> {
    let Some(value) = visual.filter(|v| !v.is_identity()) else {
        return elements;
    };
    let factor = value.scale.map(|v| v as f64 / 1000.0);
    let pivot = [
        (value.pivot[0] as f64 / 1024.0 - origin.x as f64) * scale,
        (value.pivot[1] as f64 / 1024.0 - origin.y as f64) * scale,
    ];
    let translation = value.translation.map(|v| v as f64 / 1024.0 * scale);
    let bend = value
        .deform
        .as_ref()
        .and_then(|deform| Bend::new(deform, origin, scale, pivot, factor, translation));
    let flat =
        |axis: usize, v: f64| pivot[axis] + (v - pivot[axis]) * factor[axis] + translation[axis];
    // Bent surfaces draw unbent then warp via mesh, so any morph crop stays in unbent space.
    let place = |axis: usize, v: f64| if bend.is_some() { v } else { flat(axis, v) };
    let crop_rect = value
        .effect
        .as_ref()
        .and_then(|effect| morph_crop_physical(effect, origin, scale, place));
    let smithay_scale = SmithayScale::from(scale);
    elements
        .into_iter()
        .filter_map(|inner| {
            let raw_geom = inner.geometry(smithay_scale);
            let inner_src = inner.src();
            let inner_transform = inner.transform();
            if let Some(bend) = bend.clone() {
                let (unbent, crop) = if let Some(crop_rect) = crop_rect {
                    let (cropped_unbent, cropped_src) =
                        crop_geometry_and_src(raw_geom, crop_rect, inner_src, inner_transform)?;
                    (
                        cropped_unbent,
                        Some(CroppedPresentation {
                            id: Id::new(),
                            geometry: cropped_unbent,
                            src: cropped_src,
                        }),
                    )
                } else {
                    (raw_geom, None)
                };
                let bent = BentSurface::new(bend, unbent);
                return Some(SeedDeskRenderElement::Presented(PresentedWindowElement {
                    inner: Box::new(inner),
                    factor,
                    pivot,
                    translation,
                    crop,
                    bent: Some(bent),
                }));
            }
            let crop = if let Some(crop_rect) = crop_rect {
                let uncropped = transformed_geometry(raw_geom, pivot, factor, translation);
                let (geometry, src) =
                    crop_geometry_and_src(uncropped, crop_rect, inner_src, inner_transform)?;
                Some(CroppedPresentation {
                    id: Id::new(),
                    geometry,
                    src,
                })
            } else {
                None
            };
            Some(SeedDeskRenderElement::Presented(PresentedWindowElement {
                inner: Box::new(inner),
                factor,
                pivot,
                translation,
                crop,
                bent: None,
            }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_geometry_and_src_matches_smithay_to_buffer_for_all_transforms() {
        let uncropped = SmithayRectangle::<i32, Physical>::new((100, 50).into(), (200, 300).into());
        let crop = SmithayRectangle::<i32, Physical>::new((125, 95).into(), (90, 140).into());
        let src =
            SmithayRectangle::<f64, BufferCoord>::new((12.0, 30.0).into(), (600.0, 400.0).into());
        let transforms = [
            Transform::Normal,
            Transform::_90,
            Transform::_180,
            Transform::_270,
            Transform::Flipped,
            Transform::Flipped90,
            Transform::Flipped180,
            Transform::Flipped270,
        ];
        for transform in transforms {
            let (got_geom, got_src) =
                crop_geometry_and_src(uncropped, crop, src, transform).expect("non-empty overlap");
            let expected_geom = uncropped.intersection(crop).expect("overlap");
            assert_eq!(got_geom, expected_geom, "{transform:?}");

            // Mirror vendored Smithay's `CropRenderElement::from_element` verbatim.
            let mut rel = expected_geom;
            rel.loc -= uncropped.loc;
            let physical_to_buffer_scale =
                src.size / transform.invert().transform_size(uncropped.size).to_f64();
            let mut expected_src = rel.to_f64().to_logical(1.0).to_buffer(
                physical_to_buffer_scale,
                transform,
                &uncropped.size.to_f64().to_logical(1.0),
            );
            expected_src.loc += src.loc;

            assert!(
                (got_src.loc.x - expected_src.loc.x).abs() < 1e-9
                    && (got_src.loc.y - expected_src.loc.y).abs() < 1e-9
                    && (got_src.size.w - expected_src.size.w).abs() < 1e-9
                    && (got_src.size.h - expected_src.size.h).abs() < 1e-9,
                "{transform:?}: got {got_src:?}, expected {expected_src:?}"
            );
        }

        // Disjoint crop returns None; containing crop preserves `src` verbatim.
        let disjoint = SmithayRectangle::<i32, Physical>::new((500, 500).into(), (50, 50).into());
        assert!(crop_geometry_and_src(uncropped, disjoint, src, Transform::_90).is_none());
        let containing = SmithayRectangle::<i32, Physical>::new((0, 0).into(), (500, 500).into());
        assert_eq!(
            crop_geometry_and_src(uncropped, containing, src, Transform::_270),
            Some((uncropped, src))
        );
    }
}

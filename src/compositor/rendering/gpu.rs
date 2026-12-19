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

#[path = "particles.rs"]
mod particles;
pub(in crate::compositor) use particles::particle_elements;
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

/// Window-effect uniforms and `seeddesk_window_sample`: returns premultiplied colour within the
/// effect's frame and nothing outside the surface, isolating screen contents.
const WINDOW_EFFECT_UNIFORMS: &str = r#"uniform vec4 window_map;
uniform vec2 window_size;
uniform float window_progress;
uniform float window_time;
uniform vec4 window_parameters[4];
"#;
const WINDOW_EFFECT_SAMPLE: &str = r#"
vec4 seeddesk_window_sample(vec2 point) {
    vec2 at = (point - window_map.xy) / window_map.zw;
    if (at.x < 0.0 || at.y < 0.0 || at.x > 1.0 || at.y > 1.0) {
        return vec4(0.0);
    }
    vec4 colour = texture2D(tex, at);
#if defined(NO_ALPHA)
    colour = vec4(colour.rgb, 1.0);
#endif
    return colour;
}
"#;

/// Window-effect `main`: maps surface texture coordinates to the effect frame via `window_map` and
/// passes each pixel to `seeddesk_window_effect`.
const WINDOW_EFFECT_MAIN: &str = r#"
void main() {
    vec4 colour = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    colour = vec4(colour.rgb, 1.0);
#endif
    vec2 point = window_map.xy + v_coords * window_map.zw;
    vec4 shown = clamp(seeddesk_window_effect(point, colour), 0.0, 1.0) * alpha;
    if (v_shade != 0.0)
        shown.rgb = mix(shown.rgb, vec3(v_shade < 0.0 ? shown.a : 0.0), abs(v_shade));
    gl_FragColor = shown;
}
"#;

/// Window-overlay header: widens the frame by overlay margins; `seeddesk_window_overlay` returns
/// premultiplied encoded sRGB (linearized if colour-managed) and `seeddesk_window_sample` returns
/// nothing.
const WINDOW_OVERLAY_HEADER: &str = r#"precision highp float;
uniform vec2 size;
uniform float alpha;
varying vec2 v_coords;
uniform float linear_scene;
"#;
const WINDOW_OVERLAY_SAMPLE: &str = r#"
vec4 seeddesk_window_sample(vec2 point) {
    return vec4(0.0);
}
"#;
const WINDOW_OVERLAY_MAIN: &str = r#"
float seeddesk_overlay_decode(float c) {
    return c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4);
}
void main() {
    vec2 point = window_map.xy + v_coords * window_map.zw;
    vec4 shown = clamp(seeddesk_window_overlay(point), 0.0, 1.0);
    shown.rgb = min(shown.rgb, vec3(shown.a));
    if (linear_scene > 0.5 && shown.a > 0.0) {
        vec3 straight = shown.rgb / shown.a;
        shown.rgb = vec3(
            seeddesk_overlay_decode(straight.r),
            seeddesk_overlay_decode(straight.g),
            seeddesk_overlay_decode(straight.b)) * shown.a;
    }
    gl_FragColor = shown * alpha;
}
"#;

/// The most window-effect programs kept compiled at once: the library's
/// effects, with room for a theme changing its own.
const KEPT_WINDOW_EFFECTS: usize = 8;

#[derive(Debug, Default)]
pub(in crate::compositor) struct GpuPrograms {
    shaped: Option<GlesPixelProgram>,
    particle: Option<GlesPixelProgram>,
    blur: Option<GlesTexProgram>,
    effects: HashMap<String, GlesTexProgram>,
    window_effects: HashMap<String, WindowEffectPrograms>,
    backgrounds: HashMap<String, GlesPixelProgram>,
    /// Ordered programs declared by the last prepared scene (effect, background, window effects);
    /// cache hits are counted only when this list changes so unchanged re-prepares count nothing.
    declared: Vec<String>,
}

#[derive(Clone, Debug)]
pub(in crate::compositor) struct WindowEffectPrograms {
    pub(in crate::compositor) encoded: GlesTexProgram,
    pub(in crate::compositor) linear: GlesTexProgram,
    overlay: Option<GlesPixelProgram>,
}
impl GpuPrograms {
    pub(super) fn box_program(&self) -> Option<GlesPixelProgram> {
        self.shaped.clone()
    }

    pub(in crate::compositor) fn particle_program(&self) -> Option<&GlesPixelProgram> {
        self.particle.as_ref()
    }

    pub(in crate::compositor) fn window_effect(
        &self,
        source: &str,
    ) -> Option<WindowEffectPrograms> {
        self.window_effects.get(source).cloned()
    }

    pub(in crate::compositor) fn prepare(
        &mut self,
        renderer: &mut GlesRenderer,
        scene: &GpuScene,
        active: Option<&str>,
    ) -> Result<()> {
        let declared = scene
            .effect
            .iter()
            .map(|effect| effect.source.as_str())
            .chain(
                scene
                    .background_program
                    .iter()
                    .map(|background| background.source.as_str()),
            )
            .chain(scene.window_effects.iter().map(String::as_str));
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
        for source in &scene.window_effects {
            if self.window_effects.contains_key(source) {
                if newly_declared {
                    program_kept();
                }
                continue;
            }
            let effect_uniforms = [
                ("window_map", UniformType::_4f),
                ("window_size", UniformType::_2f),
                ("window_progress", UniformType::_1f),
                ("window_time", UniformType::_1f),
                ("window_parameters[0]", UniformType::_4f),
                ("window_parameters[1]", UniformType::_4f),
                ("window_parameters[2]", UniformType::_4f),
                ("window_parameters[3]", UniformType::_4f),
            ];
            let encoded = compiled(GpuProgramKind::WindowEffectEncoded, || {
                renderer.compile_custom_texture_shader(
                    format!(
                        "{TEXTURE_HEADER}{WINDOW_EFFECT_UNIFORMS}{WINDOW_EFFECT_SAMPLE}\
                         {source}\n{WINDOW_EFFECT_MAIN}"
                    ),
                    &uniforms(&effect_uniforms),
                )
            })
            .context("prepare a window effect shader")?;
            let mut linear_uniforms = effect_uniforms.to_vec();
            linear_uniforms.extend([
                ("working_size", UniformType::_2f),
                ("nearest_sample", UniformType::_1f),
            ]);
            let linear = compiled(GpuProgramKind::WindowEffectLinear, || {
                renderer.compile_custom_texture_shader(
                    format!(
                        "{}{WINDOW_EFFECT_UNIFORMS}{}{source}\n{}",
                        super::linear::SAMPLE_EFFECT_HEADER,
                        super::linear::SAMPLE_EFFECT_SAMPLE,
                        super::linear::SAMPLE_EFFECT_MAIN
                    ),
                    &uniforms(&linear_uniforms),
                )
            })
            .context("prepare a linear window effect shader")?;
            let overlay = if source.contains(crate::desktop_protocol::WINDOW_OVERLAY_FUNCTION) {
                let mut overlay_uniforms = effect_uniforms.to_vec();
                overlay_uniforms.push(("linear_scene", UniformType::_1f));
                Some(
                    compiled(GpuProgramKind::WindowEffectOverlay, || {
                        renderer.compile_custom_pixel_shader(
                            format!(
                                "{WINDOW_OVERLAY_HEADER}{WINDOW_EFFECT_UNIFORMS}\
                                 {WINDOW_OVERLAY_SAMPLE}{source}\n{WINDOW_OVERLAY_MAIN}"
                            ),
                            &uniforms(&overlay_uniforms),
                        )
                    })
                    .context("prepare a window effect's overlay shader")?,
                )
            } else {
                None
            };
            let program = WindowEffectPrograms {
                encoded,
                linear,
                overlay,
            };
            if self.window_effects.len() >= KEPT_WINDOW_EFFECTS {
                self.window_effects
                    .retain(|kept, _| scene.window_effects.contains(kept));
            }
            self.window_effects.insert(source.clone(), program);
        }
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
    /// A window effect's overlay, at its opacity.
    Overlay(GlesPixelProgram, f32),
    Texture(SceneTexture, GlesTexProgram),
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
            GpuProgram::Overlay(program, alpha) => frame.render_pixel_shader_to(
                program,
                src,
                dst,
                SmithaySize::from((self.rectangle.size.w, self.rectangle.size.h)),
                Some(damage),
                *alpha,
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
    effect: Option<PresentedEffect>,
    bent: Option<BentSurface>,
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

#[derive(Debug)]
pub(in crate::compositor) struct PresentedEffect {
    pub(in crate::compositor) programs: WindowEffectPrograms,
    /// Fresh Id per frame so the damage tracker redraws the whole effected surface each frame.
    id: Id,
    /// The effect's frame where the presentation puts it, in the output's
    /// physical pixels.
    frame: [f64; 4],
    /// The frame in logical pixels, as the source measures it.
    size: [f32; 2],
    progress: f32,
    /// The effect's clock, in seconds.
    time: f32,
    parameters: [f32; WINDOW_EFFECT_SLOTS],
    /// Where the effect's overlay draws, in the output's physical pixels,
    /// when it declares one its program can draw.
    overlay: Option<SmithayRectangle<i32, Physical>>,
}

const WINDOW_EFFECT_SLOTS: usize = crate::desktop_protocol::WINDOW_EFFECT_PARAMETER_COUNT
    + crate::desktop_protocol::WINDOW_EFFECT_MORE_PARAMETER_COUNT;

impl PresentedEffect {
    /// Resolves `effect` in `window_effects` and maps its frame from the scene grid (`origin`,
    /// `scale`) to physical pixels via `place`; returns `None` if uncompiled.
    pub(in crate::compositor) fn of(
        programs: &GpuPrograms,
        window_effects: &[String],
        effect: &WindowEffect,
        origin: Rect,
        scale: f64,
        place: impl Fn(usize, f64) -> f64,
    ) -> Option<Self> {
        let source = window_effects.get(usize::try_from(effect.program).ok()?)?;
        let programs = programs.window_effect(source)?;
        let [left, top, width, height] = effect.frame.map(|v| f64::from(v) / 1024.0);
        let corners = |left: f64, top: f64, right: f64, bottom: f64| {
            let x = (left - origin.x as f64) * scale;
            let y = (top - origin.y as f64) * scale;
            let (x0, y0) = (place(0, x), place(1, y));
            let (x1, y1) = (
                place(0, x + (right - left) * scale),
                place(1, y + (bottom - top) * scale),
            );
            [x0, y0, x1 - x0, y1 - y0]
        };
        let frame = corners(left, top, left + width, top + height);
        let overlay = effect
            .overlay
            .filter(|_| programs.overlay.is_some())
            .and_then(|margins| {
                let [ml, mt, mr, mb] = margins.map(|v| f64::from(v) / 1024.0);
                let [x, y, w, h] =
                    corners(left - ml, top - mt, left + width + mr, top + height + mb);
                let (x0, y0) = (x.floor(), y.floor());
                let (x1, y1) = ((x + w).ceil(), (y + h).ceil());
                (x1 > x0 && y1 > y0).then(|| {
                    SmithayRectangle::new(
                        (x0 as i32, y0 as i32).into(),
                        ((x1 - x0) as i32, (y1 - y0) as i32).into(),
                    )
                })
            });
        let mut parameters = [0.0; WINDOW_EFFECT_SLOTS];
        for (slot, value) in parameters
            .iter_mut()
            .zip(effect.parameters.iter().chain(&effect.more_parameters))
        {
            *slot = *value as f32 / 1024.0;
        }
        Some(Self {
            programs,
            id: Id::new(),
            frame,
            size: [width as f32, height as f32],
            progress: f32::from(effect.progress) / 1000.0,
            time: effect.seconds(),
            parameters,
            overlay,
        })
    }

    pub(in crate::compositor) fn id(&self) -> &Id {
        &self.id
    }

    /// The uniforms every program of the effect shares, with `map` taking
    /// what the program is drawn over to the effect's frame.
    fn shared_uniforms(&self, map: [f32; 4]) -> Vec<Uniform<'static>> {
        let p = &self.parameters;
        vec![
            Uniform::new("window_map", map),
            Uniform::new("window_size", self.size),
            Uniform::new("window_progress", self.progress),
            Uniform::new("window_time", self.time),
            Uniform::new("window_parameters[0]", [p[0], p[1], p[2], p[3]]),
            Uniform::new("window_parameters[1]", [p[4], p[5], p[6], p[7]]),
            Uniform::new("window_parameters[2]", [p[8], p[9], p[10], p[11]]),
            Uniform::new("window_parameters[3]", [p[12], p[13], p[14], p[15]]),
        ]
    }

    pub(in crate::compositor) fn uniforms(
        &self,
        texture: SmithaySize<i32, BufferCoord>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
    ) -> Option<Vec<Uniform<'static>>> {
        let [left, top, width, height] = self.frame;
        if src.size.w <= 0.0 || src.size.h <= 0.0 || width <= 0.0 || height <= 0.0 {
            return None;
        }
        let axis =
            |dst_at: i32, dst_len: i32, src_at: f64, src_len: f64, tex: i32, at: f64, len: f64| {
                let per_texel = f64::from(dst_len) / src_len;
                let origin = f64::from(dst_at) - src_at * per_texel;
                [
                    ((origin - at) / len) as f32,
                    (f64::from(tex) * per_texel / len) as f32,
                ]
            };
        let [x0, xs] = axis(
            dst.loc.x, dst.size.w, src.loc.x, src.size.w, texture.w, left, width,
        );
        let [y0, ys] = axis(
            dst.loc.y, dst.size.h, src.loc.y, src.size.h, texture.h, top, height,
        );
        Some(self.shared_uniforms([x0, y0, xs, ys]))
    }

    pub(in crate::compositor) fn overlay_element(&self, alpha: f32) -> Option<GpuRenderElement> {
        let rectangle = self.overlay?;
        let program = self.programs.overlay.clone()?;
        let [left, top, width, height] = self.frame;
        if width <= 0.0 || height <= 0.0 || alpha <= 0.0 {
            return None;
        }
        let map = [
            ((f64::from(rectangle.loc.x) - left) / width) as f32,
            ((f64::from(rectangle.loc.y) - top) / height) as f32,
            (f64::from(rectangle.size.w) / width) as f32,
            (f64::from(rectangle.size.h) / height) as f32,
        ];
        let mut uniforms = self.shared_uniforms(map);
        uniforms.push(Uniform::new(
            "linear_scene",
            if managed::active() { 1.0 } else { 0.0 },
        ));
        Some(GpuRenderElement {
            id: Id::new(),
            rectangle,
            program: GpuProgram::Overlay(program, alpha),
            pass: GpuPass::WindowEffect,
            uniforms,
            clip: Vec::new(),
            damage: None,
        })
    }
}

impl PresentedWindowElement {
    fn effect_uniforms(
        &self,
        effect: &PresentedEffect,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
    ) -> Option<Vec<Uniform<'static>>> {
        let SeedDeskRenderElement::Window(window) = self.inner.as_ref() else {
            return None;
        };
        effect.uniforms(window.texture_size()?, src, dst)
    }
}

impl Element for PresentedWindowElement {
    fn id(&self) -> &Id {
        if let Some(bent) = &self.bent {
            return &bent.id;
        }
        self.effect
            .as_ref()
            .map_or_else(|| self.inner.id(), |effect| &effect.id)
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn src(&self) -> SmithayRectangle<f64, BufferCoord> {
        self.inner.src()
    }
    fn transform(&self) -> Transform {
        self.inner.transform()
    }
    fn geometry(&self, scale: SmithayScale<f64>) -> SmithayRectangle<i32, Physical> {
        if let Some(bent) = &self.bent {
            return bent.bounds;
        }
        let before = self.inner.geometry(scale);
        let map = |axis: usize, v: i32| {
            (self.pivot[axis]
                + (v as f64 - self.pivot[axis]) * self.factor[axis]
                + self.translation[axis])
                .round() as i32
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
        let pass = if self.effect.is_some() {
            GpuPass::WindowEffect
        } else {
            GpuPass::Windows
        };
        timed(pass, || {
            if let Some(bent) = &self.bent {
                // Drawn whole from where it stands unbent, and bent on its way
                // to the screen within what this frame redraws.
                let whole = [SmithayRectangle::from_size(bent.unbent.size)];
                return frame.with_texture_mesh(bent.bend.mesh(bend_clip(dst, damage)), |frame| {
                    self.draw_flat(frame, src, bent.unbent, &whole, &[])
                });
            }
            self.draw_flat(frame, src, dst, damage, opaque)
        })
    }
}

impl PresentedWindowElement {
    fn draw_flat(
        &self,
        frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
        opaque: &[SmithayRectangle<i32, Physical>],
    ) -> std::result::Result<(), <GlesRenderer as RendererSuper>::Error> {
        let Some(uniforms) = self
            .effect
            .as_ref()
            .and_then(|effect| Some((effect, self.effect_uniforms(effect, src, dst)?)))
        else {
            return self.inner.draw(frame, src, dst, damage, opaque);
        };
        let (effect, uniforms) = uniforms;
        let SeedDeskRenderElement::Window(window) = self.inner.as_ref() else {
            return self.inner.draw(frame, src, dst, damage, opaque);
        };
        // The effect makes holes in what it covers, so nothing it draws is
        // opaque.
        window.draw_through_effect(frame, src, dst, damage, &effect.programs, uniforms)
    }
}
/// Wraps a window's `elements` with `visual`'s presentation and window effect, placing the effect's
/// overlay in front of all surfaces when `overlay` is true.
pub(in crate::compositor) fn present_window_elements(
    programs: &GpuPrograms,
    window_effects: &[String],
    elements: Vec<SeedDeskRenderElement>,
    visual: Option<&WindowVisualTransform>,
    origin: Rect,
    scale: f64,
    overlay: bool,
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
    // Bent surfaces draw unbent then warp via mesh, so the effect frame stays un-transformed.
    let place = |axis: usize, v: f64| if bend.is_some() { v } else { flat(axis, v) };
    let effect = || {
        value.effect.as_ref().and_then(|effect| {
            PresentedEffect::of(programs, window_effects, effect, origin, scale, place)
        })
    };
    // The overlay is one quad the bend does not reach, so it stands where the
    // window's scale and move alone carry its frame.
    let front = overlay
        .then(|| {
            value.effect.as_ref().and_then(|effect| {
                PresentedEffect::of(programs, window_effects, effect, origin, scale, flat)
            })
        })
        .flatten()
        .filter(|_| !elements.is_empty())
        .and_then(|effect| effect.overlay_element(f32::from(value.opacity) / 1000.0))
        .map(SeedDeskRenderElement::Gpu);
    front
        .into_iter()
        .chain(elements.into_iter().map(|inner| {
            let bent = bend
                .clone()
                .map(|bend| BentSurface::new(bend, inner.geometry(SmithayScale::from(scale))));
            SeedDeskRenderElement::Presented(PresentedWindowElement {
                inner: Box::new(inner),
                factor,
                pivot,
                translation,
                effect: effect(),
                bent,
            })
        }))
        .collect()
}

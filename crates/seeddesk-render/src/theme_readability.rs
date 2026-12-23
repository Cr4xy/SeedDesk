//! Headless GPU-swatch theme readability checker measuring WCAG 2.1 contrast via SceneRenderer.
//! Evaluates bundle `ScreenPost` and `LivingBackground` WGSL shaders directly through
//! `SceneRenderer` (with `mp.env.z = 1.0` ground-only sampling for living backgrounds).

use std::collections::HashMap;

use anyhow::{bail, Context};
use seeddesk_appearance::appearance::theme::readability::{self, Need, Pair, Shown};
use seeddesk_appearance::appearance::theme::{
    BundleMaterial, BundleMaterialRole, Color, Scheme, Theme,
};
use seeddesk_appearance::appearance::{contrast_ratio, contrasted_in, luminance, Ink};
use seeddesk_scene::{
    BoxFill, ColorRgba, CornerSpec, FrameEvalContext, MaterialInput, NodeId, NodeKind, RectF,
    SceneId, SceneNode, SceneTree, ShaderId, SurfaceId, TileCacheHint, Transform3D,
};
use serde::{Deserialize, Serialize};

use crate::engine::{SceneRenderer, SurfaceAlpha};
use crate::pass3d::pingpong::{RegisteredMaterialShader, VerifiedMaterialShader};
use crate::quality::AccessibilityOverrides;
use crate::readability::{swatch_colours, SwatchSpec};
use crate::theme_bundle::{
    bundle_file_sha256, derive_bundle_shader_id, shipped_bundle_source, BundleAssetSource,
    PreparedBundleMaterial, MAX_MATERIAL_WGSL_BYTES,
};
use crate::wgsl::{validate_and_compile_with_policy, ShaderPolicy};

pub const CHECKED_SIZE: [f32; 2] = readability::CHECKED_SIZE;

/// How far apart, in device pixels each way, a text's pixel and the ground
/// beside it may stand.
pub const CHECKED_REACH: i32 = readability::CHECKED_REACH;

const FIELD: SurfaceId = SurfaceId(0x5EED_5A7C);

/// Probe timestamps for moving bundle `ScreenPost` shaders.
const MOVING_POST_TIMES: [f32; 6] = [0.0, 0.25, 0.5, 0.75, 1.5, 3.0];

/// Probe timestamps for moving bundle `LivingBackground` shaders.
const MOVING_BG_TIMES: [f64; 4] = [0.0, 31.0, 113.0, 271.0];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SwatchShortfall {
    /// What is drawn, by its role's path below `palette`.
    pub ink: String,
    pub ground: String,
    /// What the ground stands on, when it is see-through.
    pub under: Option<String>,
    pub needed: f64,
    pub ratio: f64,
    pub high_contrast: bool,
}

impl std::fmt::Display for SwatchShortfall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} on {} renders {:.2}:1 where it needs {:.1}:1{}",
            self.ink,
            self.ground,
            self.ratio,
            self.needed,
            if self.high_contrast {
                " (high contrast)"
            } else {
                ""
            }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThemeReadabilityReport {
    pub theme: String,
    pub high_contrast: bool,
    pub pairs_measured: usize,
    pub swatches_rendered: usize,
    pub shortfalls: Vec<SwatchShortfall>,
}

impl ThemeReadabilityReport {
    pub fn reads(&self) -> bool {
        self.shortfalls.is_empty()
    }
}

/// Renders and measures every declared pair for `theme` using its bundle `ScreenPost` and
/// `LivingBackground` WGSL shaders, applying
/// `high_contrast` while preserving `renderer`'s other accessibility overrides.
pub fn evaluate_theme_readability(
    renderer: &mut SceneRenderer,
    theme: &Theme,
    high_contrast: bool,
) -> anyhow::Result<ThemeReadabilityReport> {
    evaluate_theme_readability_inner(renderer, theme, high_contrast, &[])
}

/// Like [`evaluate_theme_readability`], reusing already-prepared bundle materials (for example
/// from [`crate::theme_bundle::ThemeBundleLoader::prepare`]) without recompiling them.
pub fn evaluate_theme_readability_with_materials(
    renderer: &mut SceneRenderer,
    theme: &Theme,
    high_contrast: bool,
    prepared_materials: &[PreparedBundleMaterial],
) -> anyhow::Result<ThemeReadabilityReport> {
    evaluate_theme_readability_inner(renderer, theme, high_contrast, prepared_materials)
}

fn evaluate_theme_readability_inner(
    renderer: &mut SceneRenderer,
    theme: &Theme,
    high_contrast: bool,
    prepared_materials: &[PreparedBundleMaterial],
) -> anyhow::Result<ThemeReadabilityReport> {
    let before_a11y = renderer.accessibility();
    let before_bg = renderer.background();
    let before_env = (
        renderer.material_shaders().env_day(),
        renderer.material_shaders().env_rain(),
        renderer.material_shaders().screen_post_still(),
    );
    let before_ground_only = renderer.material_shaders().ground_only();
    renderer.set_accessibility(AccessibilityOverrides {
        high_contrast,
        ..before_a11y
    });
    let need_bundle = !high_contrast && !before_a11y.screen_effects_off;
    let saved = if need_bundle {
        match ensure_bundle_materials(renderer, theme, prepared_materials) {
            Ok(saved) => saved,
            Err(error) => {
                renderer.set_material_ground_only(before_ground_only);
                renderer.set_material_environment(before_env.0, before_env.1, before_env.2);
                renderer.set_background(before_bg);
                renderer.set_accessibility(before_a11y);
                return Err(error);
            }
        }
    } else {
        Vec::new()
    };

    let result =
        Checker::new(renderer, theme, high_contrast, before_a11y).and_then(|mut checker| {
            let report = checker.run();
            checker.renderer.unregister_external_surface(FIELD);
            report
        });

    restore_bundle_materials(renderer, saved, before_ground_only);
    renderer.set_material_environment(before_env.0, before_env.1, before_env.2);
    renderer.set_background(before_bg);
    renderer.set_accessibility(before_a11y);
    result
}

struct SavedShader {
    id: ShaderId,
    before: Option<RegisteredMaterialShader>,
}

fn ensure_bundle_materials(
    renderer: &mut SceneRenderer,
    theme: &Theme,
    prepared_materials: &[PreparedBundleMaterial],
) -> anyhow::Result<Vec<SavedShader>> {
    let Some(bundle) = &theme.bundle else {
        return Ok(Vec::new());
    };
    let mut saved = Vec::new();
    let mut register_all = || -> anyhow::Result<()> {
        let shipped = shipped_bundle_source(&theme.name);
        for material in &bundle.materials {
            let is_living_bg = material.role == BundleMaterialRole::LivingBackground;
            let is_screen_post = material.role == BundleMaterialRole::ScreenPost;
            if !is_living_bg && !is_screen_post {
                continue;
            }
            let shader_id = derive_bundle_shader_id(&theme.name, &material.id);
            let before = renderer.material_shaders().get(shader_id).cloned();
            saved.push(SavedShader {
                id: shader_id,
                before: before.clone(),
            });
            if let Some(prepared) = prepared_materials.iter().find(|pm| pm.id == material.id) {
                renderer.register_verified_material_shader(shader_id, &prepared.verified)?;
            } else if before.is_none() {
                let Some(source) = shipped.as_ref() else {
                    bail!(
                        "theme {:?} bundle material {:?} is not registered or prepared for readability checking",
                        theme.name,
                        material.id
                    );
                };
                let bytes = source
                    .read_asset(&material.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
                    .with_context(|| {
                        format!(
                            "reading readability shader {:?} for theme {:?}",
                            material.wgsl_path, theme.name
                        )
                    })?;
                let found = bundle_file_sha256(&bytes);
                anyhow::ensure!(
                    found == material.sha256,
                    "readability shader {:?} for theme {:?} hash mismatch ({found} != {})",
                    material.wgsl_path,
                    theme.name,
                    material.sha256
                );
                let wgsl = String::from_utf8(bytes)
                    .context("readability shader WGSL source is not UTF-8")?;
                let compiled =
                    validate_and_compile_with_policy(&wgsl, &ShaderPolicy::theme_material())
                        .with_context(|| {
                            format!(
                                "compiling readability shader {:?} for theme {:?}",
                                material.id, theme.name
                            )
                        })?;
                let verified = VerifiedMaterialShader::verify(compiled)?;
                renderer.register_verified_material_shader(shader_id, &verified)?;
            }
            renderer.set_material_living_background_role(
                shader_id,
                is_living_bg,
                is_living_bg && !material.uses_clock && material.uses_rain,
            );
            renderer.set_material_screen_post_role(shader_id, is_screen_post);
            renderer.set_material_clock_allowed(
                shader_id,
                material.uses_clock || (is_living_bg && material.uses_rain),
            );
        }
        Ok(())
    };
    if let Err(error) = register_all() {
        restore_bundle_materials(renderer, saved, false);
        return Err(error);
    }
    Ok(saved)
}

fn restore_bundle_materials(
    renderer: &mut SceneRenderer,
    saved: Vec<SavedShader>,
    before_ground_only: bool,
) {
    renderer.set_material_ground_only(before_ground_only);
    for entry in saved.into_iter().rev() {
        match entry.before {
            None => renderer.unregister_material_shader(entry.id),
            Some(shader) => {
                let _ = renderer
                    .register_verified_material_shader(entry.id, &shader.verified())
                    .and_then(|()| {
                        renderer.set_material_window_effect_role(entry.id, shader.is_window_effect);
                        renderer.set_material_living_background_role(
                            entry.id,
                            shader.is_living_background,
                            shader.clock_requires_rain,
                        );
                        renderer.set_material_screen_post_role(entry.id, shader.is_screen_post);
                        renderer.set_material_clock_allowed(entry.id, shader.clock_allowed);
                        if shader.cpu_hook.is_some() {
                            renderer.set_material_shader_cpu_hook(entry.id, shader.cpu_hook.clone())
                        } else {
                            Ok(())
                        }
                    });
            }
        }
    }
}

/// What one swatch draws: the under-surface, the ground and the ink.
type SwatchKey = (Option<[u8; 4]>, [u8; 4], [u8; 4]);

const CELL: u32 = 4;

const BATCH_COLUMNS: u32 = 64;

#[derive(Clone, Debug, PartialEq)]
struct BundleScreenPass {
    shader_id: ShaderId,
    uniforms: [f32; 16],
    reads_screen: bool,
    uses_clock: bool,
    quality_cost: u16,
}

impl BundleScreenPass {
    fn node(&self, display: RectF) -> NodeKind {
        NodeKind::MaterialPass {
            bounds: display,
            shader_id: self.shader_id,
            uniforms: self.uniforms,
            inputs: if self.reads_screen {
                vec![MaterialInput::Backdrop]
            } else {
                Vec::new()
            },
            ping_pong_id: None,
            quality_cost: self.quality_cost,
        }
    }
}

enum Program {
    Bundle {
        passes: Vec<BundleScreenPass>,
        still: bool,
        reads_screen: bool,
    },
}

impl Program {
    fn reads_screen(&self) -> bool {
        match self {
            Self::Bundle { reads_screen, .. } => *reads_screen,
        }
    }

    fn probe_times(&self) -> Vec<f32> {
        match self {
            Self::Bundle { passes, still, .. } => {
                if !*still && passes.iter().any(|pass| pass.uses_clock) {
                    MOVING_POST_TIMES.to_vec()
                } else {
                    vec![0.0_f32]
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RangeKey {
    program: usize,
    centre: [i32; 2],
    time: u32,
    own: [u8; 3],
    other: Option<[u8; 3]>,
}

struct Checker<'a> {
    renderer: &'a mut SceneRenderer,
    theme: &'a Theme,
    high_contrast: bool,
    base_a11y: AccessibilityOverrides,
    programs: Vec<Program>,
    swatches: usize,
    pairs: HashMap<SwatchKey, ([u8; 3], [u8; 3])>,
    ranges: HashMap<RangeKey, (f64, f64)>,
    worst: HashMap<([u8; 3], [u8; 3]), f64>,
}

fn rgba(colour: Color) -> ColorRgba {
    ColorRgba(colour.to_rgba().map(|channel| f32::from(channel) / 255.0))
}

const fn need_ink(need: Need) -> Ink {
    match need {
        Need::Text | Need::Display | Need::Inactive => Ink::Text,
        Need::Mark => Ink::Edge,
        Need::Selection => Ink::Fill,
    }
}

const fn inks(pair: &Pair) -> (Ink, Ink) {
    match pair.shown {
        Shown::Ordinary | Shown::Kept => (need_ink(pair.need), Ink::Fill),
        Shown::Glyph => (Ink::Text, Ink::Fill),
        Shown::Cut => (Ink::Fill, Ink::Edge),
    }
}

impl<'a> Checker<'a> {
    fn new(
        renderer: &'a mut SceneRenderer,
        theme: &'a Theme,
        high_contrast: bool,
        base_a11y: AccessibilityOverrides,
    ) -> anyhow::Result<Self> {
        let mut programs = Vec::new();
        let active_effects = !high_contrast && !base_a11y.screen_effects_off;
        if active_effects {
            if let Some(bundle) = &theme.bundle {
                let all_posts: Vec<&BundleMaterial> = bundle
                    .materials
                    .iter()
                    .filter(|material| material.role == BundleMaterialRole::ScreenPost)
                    .collect();
                if !all_posts.is_empty() {
                    let build = |still: bool| -> Vec<BundleScreenPass> {
                        all_posts
                            .iter()
                            .filter(|material| !still || material.kept_under_reduce_motion)
                            .map(|material| {
                                let shader_id = derive_bundle_shader_id(&theme.name, &material.id);
                                let uses_clock = material.uses_clock
                                    || renderer
                                        .material_shaders()
                                        .get(shader_id)
                                        .is_some_and(|shader| shader.uses_time);
                                BundleScreenPass {
                                    shader_id,
                                    uniforms: material.uniforms,
                                    reads_screen: material.reads_screen,
                                    uses_clock,
                                    quality_cost: material.quality_cost,
                                }
                            })
                            .collect()
                    };
                    let moving = build(false);
                    let moving_reads = moving.iter().any(|pass| pass.reads_screen);
                    let moving_clocks = moving.iter().any(|pass| pass.uses_clock);
                    programs.push(Program::Bundle {
                        passes: moving.clone(),
                        still: false,
                        reads_screen: moving_reads,
                    });
                    let still = build(true);
                    if !still.is_empty() && (still != moving || moving_clocks) {
                        let still_reads = still.iter().any(|pass| pass.reads_screen);
                        programs.push(Program::Bundle {
                            passes: still,
                            still: true,
                            reads_screen: still_reads,
                        });
                    }
                }
            }
        }
        Ok(Self {
            renderer,
            theme,
            high_contrast,
            base_a11y,
            programs,
            swatches: 0,
            pairs: HashMap::new(),
            ranges: HashMap::new(),
            worst: HashMap::new(),
        })
    }

    fn scheme(&self) -> Scheme {
        self.theme.scheme
    }

    fn present(&self, pair: &Pair, colour: Color, ink: Ink) -> Color {
        if self.high_contrast && pair.shown != Shown::Kept {
            Color::from_rgba_array(contrasted_in(colour.to_rgba(), ink, self.scheme()))
        } else {
            colour
        }
    }

    fn key(&self, pair: &Pair, ink: Color, ground: Color, under: Option<Color>) -> SwatchKey {
        let (ink_shown, ground_shown) = inks(pair);
        let under = under.map(|under| self.present(pair, under, Ink::Fill));
        let ground = self.present(pair, ground, ground_shown);
        let ink = self.present(pair, ink, ink_shown);
        (under.map(Color::to_rgba), ground.to_rgba(), ink.to_rgba())
    }

    fn backdrop(&self) -> ColorRgba {
        match self.scheme() {
            Scheme::Dark => ColorRgba([0.0, 0.0, 0.0, 1.0]),
            Scheme::Light => ColorRgba([1.0, 1.0, 1.0, 1.0]),
        }
    }

    /// Batch-renders uncached SwatchKeys on a CELL x CELL grid over the scheme backdrop, each
    /// rendered without and with its centre ink pixel.
    fn render_batch(&mut self, keys: &[SwatchKey]) -> anyhow::Result<()> {
        let mut fresh: Vec<SwatchKey> = Vec::new();
        for key in keys {
            if !self.pairs.contains_key(key) && !fresh.contains(key) {
                fresh.push(*key);
            }
        }
        if fresh.is_empty() {
            return Ok(());
        }
        let columns = BATCH_COLUMNS.min(fresh.len() as u32);
        let rows = (fresh.len() as u32).div_ceil(columns);
        let (width, height) = (columns * CELL, rows * CELL);
        let box_node = |bounds: RectF, colour: ColorRgba| NodeKind::SdfBox {
            bounds,
            corners: [CornerSpec::Square; 4],
            fill: BoxFill::Solid(colour),
            border_width: 0.0,
            border_color: ColorRgba::TRANSPARENT,
            shadow: None,
        };
        let cell_of = |index: usize| {
            let index = index as u32;
            [(index % columns) * CELL, (index / columns) * CELL]
        };
        let mut grounds = vec![box_node(
            RectF::new(0.0, 0.0, width as f32, height as f32),
            self.backdrop(),
        )];
        let mut inks = Vec::new();
        for (index, (under, ground, ink)) in fresh.iter().enumerate() {
            let [x, y] = cell_of(index).map(|at| at as f32);
            let cell = RectF::new(x, y, CELL as f32, CELL as f32);
            if let Some(under) = under {
                grounds.push(box_node(cell, rgba(Color::from_rgba_array(*under))));
            }
            grounds.push(box_node(cell, rgba(Color::from_rgba_array(*ground))));
            inks.push(box_node(
                RectF::new(x + 1.0, y + 1.0, CELL as f32 - 2.0, CELL as f32 - 2.0),
                rgba(Color::from_rgba_array(*ink)),
            ));
        }
        let ctx = FrameEvalContext::default();
        self.renderer.invalidate_frame();
        let bare = self
            .renderer
            .render_scene(&scene(grounds.clone())?, &ctx, [width, height])?;
        grounds.extend(inks);
        self.renderer.invalidate_frame();
        let inked = self
            .renderer
            .render_scene(&scene(grounds)?, &ctx, [width, height])?;
        self.swatches += 2;
        for (index, key) in fresh.into_iter().enumerate() {
            let [x, y] = cell_of(index);
            let at = (((y + CELL / 2) * width + x + CELL / 2) * 4) as usize;
            let pick = |pixels: &[u8]| [pixels[at], pixels[at + 1], pixels[at + 2]];
            self.pairs
                .insert(key, (pick(&inked.pixels), pick(&bare.pixels)));
        }
        Ok(())
    }

    fn presented(
        &mut self,
        pair: &Pair,
        ink: Color,
        ground: Color,
        under: Option<Color>,
    ) -> anyhow::Result<([u8; 3], [u8; 3])> {
        let key = self.key(pair, ink, ground, under);
        if let Some(found) = self.pairs.get(&key) {
            return Ok(*found);
        }
        let (under, ground, ink) = key;
        let spec = SwatchSpec {
            width: 16,
            height: 16,
            backdrop: BoxFill::Solid(self.backdrop()),
            backdrop_blur: None,
            under_fill: under.map(|under| BoxFill::Solid(rgba(Color::from_rgba_array(under)))),
            surface_fill: Some(BoxFill::Solid(rgba(Color::from_rgba_array(ground)))),
            corners: [CornerSpec::Square; 4],
            foreground: rgba(Color::from_rgba_array(ink)),
            foreground_rect: RectF::new(4.0, 4.0, 8.0, 8.0),
        };
        let found = swatch_colours(self.renderer, &spec)?;
        self.swatches += 2;
        self.pairs.insert(key, found);
        Ok(found)
    }

    fn reached(
        &mut self,
        pair: &Pair,
        ink: Color,
        ground: Color,
        under: Option<Color>,
    ) -> anyhow::Result<f64> {
        let (drawn, surface) = self.presented(pair, ink, ground, under)?;
        let ratio = contrast_ratio(drawn, surface);
        if self.programs.is_empty() {
            return Ok(ratio);
        }
        Ok(ratio.min(self.worst_ratio(drawn, surface)?))
    }

    fn worst_ratio(&mut self, ink: [u8; 3], ground: [u8; 3]) -> anyhow::Result<f64> {
        if let Some(ratio) = self.worst.get(&(ink, ground)) {
            return Ok(*ratio);
        }
        let size = CHECKED_SIZE.map(|edge| edge as i32);
        let mut worst = contrast_ratio(ink, ground);
        for program in 0..self.programs.len() {
            for y in [0, size[1] / 2, size[1] - 1] {
                for x in [0, size[0] / 2, size[0] - 1] {
                    let times = self.programs[program].probe_times();
                    for time in times {
                        let ink_range = self.shown_range(program, [x, y], time, ink, ground)?;
                        let ground_range = self.shown_range(program, [x, y], time, ground, ink)?;
                        let (lighter, darker) = if luminance(ink) >= luminance(ground) {
                            (ink_range, ground_range)
                        } else {
                            (ground_range, ink_range)
                        };
                        let ratio = if lighter.0 <= darker.1 {
                            1.0
                        } else {
                            (lighter.0 + 0.05) / (darker.1 + 0.05)
                        };
                        worst = worst.min(ratio);
                    }
                }
            }
        }
        self.worst.insert((ink, ground), worst);
        Ok(worst)
    }

    fn shown_range(
        &mut self,
        program: usize,
        centre: [i32; 2],
        time: f32,
        own: [u8; 3],
        other: [u8; 3],
    ) -> anyhow::Result<(f64, f64)> {
        let mut range = self.field_range(program, centre, time, own, None)?;
        if self.programs[program].reads_screen() {
            let dotted = self.field_range(program, centre, time, own, Some(other))?;
            range = (range.0.min(dotted.0), range.1.max(dotted.1));
        }
        Ok(range)
    }

    /// Measures `own`'s luminance range within `CHECKED_REACH` of `centre`; with `other`, spaces
    /// `own` dots 3px apart so every adjacent pixel a sampling layer reads is `other`.
    fn field_range(
        &mut self,
        program: usize,
        centre: [i32; 2],
        time: f32,
        own: [u8; 3],
        other: Option<[u8; 3]>,
    ) -> anyhow::Result<(f64, f64)> {
        let key = RangeKey {
            program,
            centre,
            time: time.to_bits(),
            own,
            other,
        };
        if let Some(range) = self.ranges.get(&key) {
            return Ok(*range);
        }
        let size = CHECKED_SIZE.map(|edge| edge as i32);
        let x0 = (centre[0] - CHECKED_REACH).max(0);
        let y0 = (centre[1] - CHECKED_REACH).max(0);
        let x1 = (centre[0] + CHECKED_REACH).min(size[0] - 1);
        let y1 = (centre[1] + CHECKED_REACH).min(size[1] - 1);
        let (width, height) = ((x1 - x0 + 1) as u32, (y1 - y0 + 1) as u32);
        let is_own = |x: i32, y: i32| other.is_none() || (x % 3 == 0 && y % 3 == 0);

        let range = match &self.programs[program] {
            Program::Bundle { passes, still, .. } => {
                let mut field = Vec::with_capacity((width * height * 4) as usize);
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        let colour = if is_own(x, y) {
                            own
                        } else {
                            other.unwrap_or(own)
                        };
                        field.extend_from_slice(&[colour[0], colour[1], colour[2], 255]);
                    }
                }
                self.renderer.register_external_surface(
                    FIELD,
                    width,
                    height,
                    field,
                    SurfaceAlpha::Straight,
                )?;
                let display = RectF::new(-x0 as f32, -y0 as f32, CHECKED_SIZE[0], CHECKED_SIZE[1]);
                let mut nodes = vec![NodeKind::ExternalSurface {
                    bounds: RectF::new(0.0, 0.0, width as f32, height as f32),
                    surface_id: FIELD,
                    buffer_id: 1,
                    source_rect: RectF::new(0.0, 0.0, width as f32, height as f32),
                    opacity: 1.0,
                    color_description_id: None,
                }];
                nodes.extend(passes.iter().map(|pass| pass.node(display)));
                let prev = self.renderer.accessibility();
                self.renderer.set_accessibility(AccessibilityOverrides {
                    high_contrast: self.high_contrast,
                    reduce_motion: *still || self.base_a11y.reduce_motion,
                    ..self.base_a11y
                });
                let ctx = FrameEvalContext {
                    present_time_ns: (f64::from(time) * 1e9).round() as u64,
                    reduce_motion: *still || self.base_a11y.reduce_motion,
                    ..FrameEvalContext::default()
                };
                self.renderer.invalidate_frame();
                let rendered = self
                    .renderer
                    .render_scene(&scene(nodes)?, &ctx, [width, height]);
                self.renderer.set_accessibility(prev);
                let frame = rendered?;
                self.swatches += 1;
                let mut range = (f64::INFINITY, f64::NEG_INFINITY);
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        if !is_own(x, y) {
                            continue;
                        }
                        let at = (((y - y0) as u32 * width + (x - x0) as u32) * 4) as usize;
                        let shown = luminance([
                            frame.pixels[at],
                            frame.pixels[at + 1],
                            frame.pixels[at + 2],
                        ]);
                        range = (range.0.min(shown), range.1.max(shown));
                    }
                }
                range
            }
        };
        self.ranges.insert(key, range);
        Ok(range)
    }

    fn bundle_living_extremes(
        &mut self,
        materials: &[&BundleMaterial],
        desktop: Color,
    ) -> anyhow::Result<Vec<[u8; 3]>> {
        // 48x27 matches the checked 16:9 display shape; background ground colour is size-invariant.
        let (width, height) = (48_u32, 27_u32);
        let display = RectF::new(0.0, 0.0, width as f32, height as f32);
        let plain = NodeKind::SdfBox {
            bounds: display,
            corners: [CornerSpec::Square; 4],
            fill: BoxFill::Solid(rgba(desktop)),
            border_width: 0.0,
            border_color: ColorRgba::TRANSPARENT,
            shadow: None,
        };
        let mut darkest = ([0_u8; 3], f64::INFINITY);
        let mut lightest = ([0_u8; 3], f64::NEG_INFINITY);
        self.renderer.set_background(rgba(desktop));
        self.renderer.set_material_ground_only(true);
        let outcome = (|| -> anyhow::Result<()> {
            for material in materials {
                let shader_id = derive_bundle_shader_id(&self.theme.name, &material.id);
                let moves = material.uses_clock
                    || self
                        .renderer
                        .material_shaders()
                        .get(shader_id)
                        .is_some_and(|shader| shader.uses_time);
                let rain_cases: &[bool] = if material.uses_rain {
                    &[false, true]
                } else {
                    &[false]
                };
                let times: &[f64] = if moves { &MOVING_BG_TIMES } else { &[0.0] };
                let ground = NodeKind::MaterialPass {
                    bounds: display,
                    shader_id,
                    uniforms: material.uniforms,
                    inputs: Vec::new(),
                    ping_pong_id: None,
                    quality_cost: material.quality_cost,
                };
                let ground_scene = scene(vec![plain.clone(), ground])?;
                for &rain in rain_cases {
                    for hour in (0..24_u8).step_by(3) {
                        self.renderer
                            .set_material_environment(f32::from(hour) / 24.0, rain, false);
                        for &time in times {
                            let ctx = FrameEvalContext {
                                present_time_ns: (time * 1e9) as u64,
                                ..FrameEvalContext::default()
                            };
                            self.renderer.invalidate_frame();
                            let frame =
                                self.renderer
                                    .render_scene(&ground_scene, &ctx, [width, height])?;
                            self.swatches += 1;
                            for pixel in frame.pixels.as_chunks::<4>().0 {
                                let shown = [pixel[0], pixel[1], pixel[2]];
                                let lum = luminance(shown);
                                if lum < darkest.1 {
                                    darkest = (shown, lum);
                                }
                                if lum > lightest.1 {
                                    lightest = (shown, lum);
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        self.renderer.set_material_ground_only(false);
        outcome?;
        if darkest.1.is_finite() && lightest.1.is_finite() {
            Ok(vec![darkest.0, lightest.0])
        } else {
            Ok(Vec::new())
        }
    }

    fn run(&mut self) -> anyhow::Result<ThemeReadabilityReport> {
        let steps = self.theme.daylight_steps().map_err(anyhow::Error::msg)?;
        let active_effects = !self.high_contrast && !self.base_a11y.screen_effects_off;
        let bundle_bgs: Vec<BundleMaterial> = self
            .theme
            .bundle
            .as_ref()
            .map(|bundle| {
                bundle
                    .materials
                    .iter()
                    .filter(|material| material.role == BundleMaterialRole::LivingBackground)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let bundle_bg_refs: Vec<&BundleMaterial> = bundle_bgs.iter().collect();
        let mut living_cache: HashMap<[u8; 3], Vec<[u8; 3]>> = HashMap::new();
        let mut worst_shortfalls: HashMap<(String, String, Option<String>), SwatchShortfall> =
            HashMap::new();
        let mut pairs_measured = 0;

        for (_, step_theme) in &steps {
            let colours = readability::colours(step_theme);
            let colour = |path: &str| colours.get(path).copied();
            let lived = if let (true, Some(desktop)) =
                (active_effects, colour(readability::DESKTOP_GROUND))
            {
                let key = desktop.rgb_channels();
                if let Some(cached) = living_cache.get(&key) {
                    cached.clone()
                } else {
                    let computed = if bundle_bg_refs.is_empty() {
                        Vec::new()
                    } else {
                        self.bundle_living_extremes(&bundle_bg_refs, desktop)?
                    };
                    living_cache.insert(key, computed.clone());
                    computed
                }
            } else {
                Vec::new()
            };
            let mut wanted = Vec::new();
            for pair in readability::pairs() {
                let (Some(_), Some(ink), Some(ground)) =
                    (pair.need.ratio(), colour(pair.ink), colour(pair.ground))
                else {
                    continue;
                };
                let under = pair.under.and_then(colour);
                wanted.push(self.key(pair, ink, ground, under));
                if pair.ground == readability::DESKTOP_GROUND {
                    for lived in &lived {
                        wanted.push(self.key(pair, ink, Color::from_rgb_array(*lived), under));
                    }
                }
                if let Some((path, cue)) = pair.cue.and_then(|path| Some((path, colour(path)?))) {
                    wanted.push(self.key(&Pair::mark(path, pair.ground), cue, ground, under));
                }
            }
            self.render_batch(&wanted)?;
            for pair in readability::pairs() {
                let (Some(needed), Some(ink), Some(ground)) =
                    (pair.need.ratio(), colour(pair.ink), colour(pair.ground))
                else {
                    continue;
                };
                // High contrast collapses dark fills to black, so selections rely on text and marks
                // instead of fill contrast.
                if self.high_contrast && pair.need == Need::Selection {
                    continue;
                }
                pairs_measured += 1;
                let under = pair.under.and_then(colour);
                let mut ratio = self.reached(pair, ink, ground, under)?;
                if pair.ground == readability::DESKTOP_GROUND {
                    for ground in &lived {
                        ratio = ratio.min(self.reached(
                            pair,
                            ink,
                            Color::from_rgb_array(*ground),
                            under,
                        )?);
                    }
                }
                if ratio + 1e-9 >= needed {
                    continue;
                }
                // A cued selection that cannot stand apart by its fill is told
                // apart by its cue, which then has to stand apart from the ground.
                if let Some((path, cue)) = pair.cue.and_then(|path| Some((path, colour(path)?))) {
                    let edge = Pair::mark(path, pair.ground);
                    if self.reached(&edge, cue, ground, under)? + 1e-9 >= readability::MARK {
                        continue;
                    }
                }
                let key = (
                    pair.ink.to_owned(),
                    pair.ground.to_owned(),
                    pair.under.map(str::to_owned),
                );
                let shortfall = SwatchShortfall {
                    ink: pair.ink.to_owned(),
                    ground: pair.ground.to_owned(),
                    under: pair.under.map(str::to_owned),
                    needed,
                    ratio,
                    high_contrast: self.high_contrast,
                };
                worst_shortfalls
                    .entry(key)
                    .and_modify(|existing| {
                        if shortfall.ratio < existing.ratio {
                            *existing = shortfall.clone();
                        }
                    })
                    .or_insert(shortfall);
            }
        }
        let mut shortfalls: Vec<SwatchShortfall> = worst_shortfalls.into_values().collect();
        shortfalls
            .sort_by(|a, b| (&a.ink, &a.ground, &a.under).cmp(&(&b.ink, &b.ground, &b.under)));
        Ok(ThemeReadabilityReport {
            theme: self.theme.name.clone(),
            high_contrast: self.high_contrast,
            pairs_measured,
            swatches_rendered: self.swatches,
            shortfalls,
        })
    }
}

fn scene(nodes: Vec<NodeKind>) -> anyhow::Result<SceneTree> {
    let mut tree = SceneTree::new(SceneId(0x5EED_7EAD));
    let mut children = Vec::with_capacity(nodes.len());
    for (index, kind) in nodes.into_iter().enumerate() {
        let id = NodeId(2 + index as u64);
        tree.upsert_node(SceneNode::new(id, kind))?;
        children.push(id);
    }
    tree.upsert_node(SceneNode::new(
        NodeId(1),
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children,
        },
    ))?;
    tree.set_root(Some(NodeId(1)))?;
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::SceneRendererConfig;
    use crate::pass3d::shaders::MATERIAL_PASS_PRELUDE_WGSL;
    use crate::RenderTier;
    use seeddesk_appearance::appearance::theme::{
        named, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA, SHIPPED,
    };

    fn cpu(overrides: AccessibilityOverrides) -> SceneRenderer {
        SceneRenderer::with_tier(
            RenderTier::Cpu,
            SceneRendererConfig {
                accessibility: overrides,
                ..SceneRendererConfig::default()
            },
        )
        .unwrap()
    }

    fn bundled_theme(
        name: &str,
        role: BundleMaterialRole,
        wgsl: &str,
        reads_screen: bool,
        uniforms: [f32; 16],
    ) -> (Theme, Vec<PreparedBundleMaterial>) {
        let compiled =
            validate_and_compile_with_policy(wgsl, &ShaderPolicy::theme_material()).unwrap();
        let verified = VerifiedMaterialShader::verify(compiled).unwrap();
        let sha256 = bundle_file_sha256(wgsl.as_bytes());
        let id = "probe".to_owned();
        let shader_id = derive_bundle_shader_id(name, &id);
        let mut theme = Theme::original();
        theme.name = name.to_owned();
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: Vec::new(),
            materials: vec![BundleMaterial {
                id: id.clone(),
                role,
                wgsl_path: "materials/probe.wgsl".to_owned(),
                sha256,
                ping_pong_id: None,
                ping_pong_format: None,
                ping_pong_scale: None,
                read_ping_pong_id: None,
                quality_cost: 2,
                kept_under_reduce_motion: true,
                uniforms,
                uses_clock: false,
                uses_pointer: false,
                uses_rain: false,
                reads_screen,
            }],
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        });
        let prepared = vec![PreparedBundleMaterial {
            id,
            shader_id,
            role,
            ping_pong_id: None,
            ping_pong_format: crate::pass3d::PingPongFormat::Rgba8,
            ping_pong_scale: 1.0,
            read_ping_pong_id: None,
            uniforms,
            quality_cost: 2,
            kept_under_reduce_motion: true,
            uses_clock: false,
            uses_rain: false,
            reads_screen,
            wgsl_source: wgsl.to_owned(),
            verified,
        }];
        (theme, prepared)
    }

    #[test]
    fn every_shipped_theme_renders_every_pair_readable_with_high_contrast_off_and_on() {
        let mut renderer = cpu(AccessibilityOverrides::default());
        for shipped in SHIPPED {
            let theme = named(shipped.name).unwrap();
            for high_contrast in [false, true] {
                let report =
                    evaluate_theme_readability(&mut renderer, &theme, high_contrast).unwrap();
                assert!(report.pairs_measured > 0, "{}", shipped.name);
                let found: Vec<String> =
                    report.shortfalls.iter().map(ToString::to_string).collect();
                assert!(
                    report.reads(),
                    "{} with high contrast {high_contrast}: {found:#?}",
                    shipped.name
                );
            }
        }
        // The overrides and shader registry the renderer had are the ones it keeps.
        assert_eq!(renderer.accessibility(), AccessibilityOverrides::default());
        assert!(renderer.material_shaders().is_empty());
        assert!(!renderer.material_shaders().ground_only());
    }

    #[test]
    fn a_dimming_effect_fails_until_screen_effects_are_off_or_high_contrast_is_on() {
        let wgsl = format!(
            "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return vec4<f32>(0.5, 0.5, 0.5, 0.65);
}}
"
        );
        let (theme, prepared) = bundled_theme(
            "dim-veil",
            BundleMaterialRole::ScreenPost,
            &wgsl,
            false,
            [0.0; 16],
        );
        let mut renderer = cpu(AccessibilityOverrides::default());
        let report =
            evaluate_theme_readability_with_materials(&mut renderer, &theme, false, &prepared)
                .unwrap();
        assert!(
            !report.reads(),
            "a 65% grey ScreenPost overlay dims Original's text"
        );
        let report =
            evaluate_theme_readability_with_materials(&mut renderer, &theme, true, &prepared)
                .unwrap();
        assert!(report.reads(), "{:#?}", report.shortfalls);
        let mut off = cpu(AccessibilityOverrides {
            screen_effects_off: true,
            ..AccessibilityOverrides::default()
        });
        let report =
            evaluate_theme_readability_with_materials(&mut off, &theme, false, &prepared).unwrap();
        assert!(report.reads(), "{:#?}", report.shortfalls);
    }

    #[test]
    fn a_layer_that_reads_the_screen_elsewhere_is_measured_beside_the_other_colour() {
        let wgsl = format!(
            "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let shifted = load_input0(v.position.xy + vec2<f32>(1.0, 0.0));
    let center = load_input0(v.position.xy);
    return vec4<f32>(shifted.r, center.g, center.b, 1.0);
}}
"
        );
        let (theme, prepared) = bundled_theme(
            "fringe-post",
            BundleMaterialRole::ScreenPost,
            &wgsl,
            true,
            [0.0; 16],
        );
        let mut renderer = cpu(AccessibilityOverrides::default());
        let saved = ensure_bundle_materials(&mut renderer, &theme, &prepared).unwrap();
        let mut checker = Checker::new(
            &mut renderer,
            &theme,
            false,
            AccessibilityOverrides::default(),
        )
        .unwrap();
        assert!(checker.programs.iter().all(Program::reads_screen));
        // Red shifts 1 px right: beside white, black text is fringed red.
        let corner = checker
            .field_range(0, [0, 0], 0.0, [0, 0, 0], Some([255, 255, 255]))
            .unwrap();
        let even = checker
            .field_range(0, [0, 0], 0.0, [0, 0, 0], None)
            .unwrap();
        assert_eq!(even, (0.0, 0.0));
        assert!(corner.1 > 0.0, "{corner:?}");
        checker.renderer.unregister_external_surface(FIELD);
        restore_bundle_materials(&mut renderer, saved, false);
    }

    #[test]
    fn bundle_living_background_respects_ground_only_flag_and_catches_unreadable_ground() {
        // When ground_only (mp.env.z > 0.5) is off, paints bright white specks;
        // when ground_only is on, paints mp.params[0].rgb as broad ground.
        let wgsl = format!(
            "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    if mp.env.z < 0.5 {{
        return vec4<f32>(1.0, 1.0, 1.0, 1.0);
    }}
    return vec4<f32>(mp.params[0].rgb, 1.0);
}}
"
        );
        // Dark broad ground passes on Original (dark theme) even though specks are bright white.
        let mut dark_params = [0.0; 16];
        dark_params[0] = 0.04;
        dark_params[1] = 0.04;
        dark_params[2] = 0.06;
        let (ok_theme, ok_prepared) = bundled_theme(
            "speckled-dark",
            BundleMaterialRole::LivingBackground,
            &wgsl,
            false,
            dark_params,
        );
        let mut renderer = cpu(AccessibilityOverrides::default());
        let ok_report = evaluate_theme_readability_with_materials(
            &mut renderer,
            &ok_theme,
            false,
            &ok_prepared,
        )
        .unwrap();
        assert!(ok_report.reads(), "{:#?}", ok_report.shortfalls);

        // Bright broad ground fails dark-theme desktop readability, then passes under High Contrast.
        let mut bright_params = [0.0; 16];
        bright_params[0] = 0.92;
        bright_params[1] = 0.92;
        bright_params[2] = 0.92;
        let (bad_theme, bad_prepared) = bundled_theme(
            "washed-out-bg",
            BundleMaterialRole::LivingBackground,
            &wgsl,
            false,
            bright_params,
        );
        let bad_report = evaluate_theme_readability_with_materials(
            &mut renderer,
            &bad_theme,
            false,
            &bad_prepared,
        )
        .unwrap();
        assert!(
            !bad_report.reads(),
            "a near-white LivingBackground ground fails dark desktop readability"
        );
        let hc_report = evaluate_theme_readability_with_materials(
            &mut renderer,
            &bad_theme,
            true,
            &bad_prepared,
        )
        .unwrap();
        assert!(hc_report.reads(), "{:#?}", hc_report.shortfalls);
    }

    #[test]
    fn a_dim_text_colour_fails_with_high_contrast_off_and_reads_with_it_on() {
        let mut theme = Theme::original();
        theme.palette.shell.text = Color::rgb(60, 60, 60);
        let mut renderer = cpu(AccessibilityOverrides::default());
        let report = evaluate_theme_readability(&mut renderer, &theme, false).unwrap();
        assert!(
            report
                .shortfalls
                .iter()
                .any(|shortfall| shortfall.ink == "shell.text"),
            "{:#?}",
            report.shortfalls
        );
        let report = evaluate_theme_readability(&mut renderer, &theme, true).unwrap();
        assert!(report.reads(), "{:#?}", report.shortfalls);
    }

    #[test]
    fn daylight_step_unreadable_night_living_background_is_caught() {
        // Shader paints mp.base_color.rgb directly as its broad ground: readable by day,
        // washed-out white only in the night daylight palette override.
        let wgsl = format!(
            "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(_v: MaterialVertex) -> @location(0) vec4<f32> {{
    return vec4<f32>(mp.base_color.rgb, 1.0);
}}
"
        );
        let (mut theme, prepared) = bundled_theme(
            "daylight-probe",
            BundleMaterialRole::LivingBackground,
            &wgsl,
            false,
            [0.0; 16],
        );
        // Set night desktop_background to near-white on a dark theme so day reads, night fails.
        theme.daylight = serde_json::from_str(
            r##"{"night": {"palette": {"shell": {"desktop_background": "#f5f5f5"}}}}"##,
        )
        .unwrap();
        let mut renderer = cpu(AccessibilityOverrides::default());
        let report =
            evaluate_theme_readability_with_materials(&mut renderer, &theme, false, &prepared)
                .unwrap();
        assert!(
            report
                .shortfalls
                .iter()
                .any(|shortfall| shortfall.ground == readability::DESKTOP_GROUND),
            "night daylight step washing out desktop ground must be caught: {:#?}",
            report.shortfalls
        );
    }
}

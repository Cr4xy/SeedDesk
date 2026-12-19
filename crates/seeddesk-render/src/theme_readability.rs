//! Headless GPU-swatch theme readability checker measuring WCAG 2.1 contrast via SceneRenderer.
//! Matches seeddesk_appearance's theme::readability::{pairs,shortfalls} probe points, moments,
//! reach, and speckless living-background sampling.

use std::collections::HashMap;

use seeddesk_appearance::appearance::effect::{self, Kind, Layer, Value};
use seeddesk_appearance::appearance::living_background::{self, Spec, Surroundings};
use seeddesk_appearance::appearance::theme::readability::{self, Need, Pair, Shown};
use seeddesk_appearance::appearance::theme::{Color, Scheme, Theme};
use seeddesk_appearance::appearance::{contrast_ratio, contrasted_in, luminance, Ink};
use seeddesk_scene::{
    BoxFill, ColorRgba, CornerSpec, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode,
    SceneTree, SurfaceId, TileCacheHint, Transform3D,
};
use serde::{Deserialize, Serialize};

use crate::effects::screen::{screen_passes, ScreenPass};
use crate::engine::{SceneRenderer, SurfaceAlpha};
use crate::quality::AccessibilityOverrides;
use crate::readability::{swatch_colours, SwatchSpec};

pub const CHECKED_SIZE: [f32; 2] = effect::CHECKED_SIZE;

/// How far apart, in device pixels each way, a text's pixel and the ground
/// beside it may stand.
pub const CHECKED_REACH: i32 = effect::CHECKED_REACH;

const FIELD: SurfaceId = SurfaceId(0x5EED_5A7C);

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

/// Renders and measures every declared pair for theme using its screen effect and living
/// background, applying high_contrast while preserving renderer's other accessibility overrides.
pub fn evaluate_theme_readability(
    renderer: &mut SceneRenderer,
    theme: &Theme,
    high_contrast: bool,
) -> anyhow::Result<ThemeReadabilityReport> {
    evaluate_theme_with_effects(
        renderer,
        theme,
        high_contrast,
        theme.effect.as_deref(),
        theme.living_background.as_ref(),
    )
}

pub fn evaluate_theme_with_effects(
    renderer: &mut SceneRenderer,
    theme: &Theme,
    high_contrast: bool,
    effect: Option<&[Layer]>,
    living: Option<&Spec>,
) -> anyhow::Result<ThemeReadabilityReport> {
    let before = renderer.accessibility();
    renderer.set_accessibility(AccessibilityOverrides {
        high_contrast,
        ..before
    });
    let result = Checker::new(renderer, theme, high_contrast, effect).and_then(|mut checker| {
        let report = checker.run(living);
        checker.renderer.unregister_external_surface(FIELD);
        report
    });
    renderer.set_accessibility(before);
    result
}

/// What one swatch draws: the under-surface, the ground and the ink.
type SwatchKey = (Option<[u8; 4]>, [u8; 4], [u8; 4]);

const CELL: u32 = 4;

const BATCH_COLUMNS: u32 = 64;

struct Program {
    passes: Vec<ScreenPass>,
    reads_screen: bool,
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
    programs: Vec<Program>,
    swatches: usize,
    pairs: HashMap<SwatchKey, ([u8; 3], [u8; 3])>,
    ranges: HashMap<RangeKey, (f64, f64)>,
    worst: HashMap<([u8; 3], [u8; 3]), f64>,
}

/// Zeroes screen-reshaping parameters (e.g. curved glass) that move text spatially without altering
/// its colours.
fn flat(layers: &[Layer]) -> Vec<Layer> {
    layers
        .iter()
        .map(|layer| {
            let mut flattened = layer.clone();
            if let Some(definition) = effect::LIBRARY
                .iter()
                .find(|definition| definition.name == layer.name)
            {
                for parameter in definition.parameters {
                    if parameter.reshapes && matches!(parameter.kind, Kind::Number { .. }) {
                        flattened
                            .parameters
                            .insert(parameter.name.to_owned(), Value::Number(0.0));
                    }
                }
            }
            flattened
        })
        .collect()
}

/// When a moving pass is at its strongest at `at` of the checked display:
/// the appearance library's moments for each moving layer.
fn moments(pass: &ScreenPass, at: [f32; 2]) -> Vec<f32> {
    let v = &pass.uniforms;
    match pass.effect.library_name() {
        "scanlines" => [0.25, 0.5, 0.75].map(|rows| rows / v[2]).to_vec(),
        "grain" => [0.5, 1.5, 2.5].map(|frame| frame / v[2]).to_vec(),
        "sweep" => {
            let (width, period) = (v[1], v[2]);
            let along = (at[0] + at[1]) / (CHECKED_SIZE[0] + CHECKED_SIZE[1]);
            vec![period * (along + width) / (1.0 + 2.0 * width)]
        }
        _ => Vec::new(),
    }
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
        effect: Option<&[Layer]>,
    ) -> anyhow::Result<Self> {
        let mut programs = Vec::new();
        if let Some(layers) = effect.filter(|_| !high_contrast) {
            effect::validate(layers).map_err(|reason| anyhow::anyhow!("{reason}"))?;
            let flattened = flat(layers);
            for still in [false, true] {
                let passes = screen_passes(&flattened, still)
                    .map_err(|reason| anyhow::anyhow!("{reason}"))?;
                if passes.is_empty()
                    || programs
                        .iter()
                        .any(|known: &Program| known.passes == passes)
                {
                    continue;
                }
                let reads_screen = passes
                    .iter()
                    .any(|pass| pass.effect.reads_backdrop_elsewhere());
                programs.push(Program {
                    passes,
                    reads_screen,
                });
            }
        }
        Ok(Self {
            renderer,
            theme,
            high_contrast,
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
                    let at = [x as f32 + 0.5, y as f32 + 0.5];
                    let mut times = vec![0.0_f32];
                    for pass in self.programs[program]
                        .passes
                        .iter()
                        .filter(|pass| !pass.still)
                    {
                        times.extend(moments(pass, at));
                    }
                    times.sort_by(f32::total_cmp);
                    times.dedup();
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
        if self.programs[program].reads_screen {
            let dotted = self.field_range(program, centre, time, own, Some(other))?;
            range = (range.0.min(dotted.0), range.1.max(dotted.1));
        }
        Ok(range)
    }

    /// Measures own's luminance range within CHECKED_REACH of centre; with other, spaces own dots
    /// 3px apart so every adjacent pixel a sampling layer reads is other.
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
        nodes.extend(
            self.programs[program]
                .passes
                .iter()
                .map(|pass| pass.node(display)),
        );
        let ctx = FrameEvalContext {
            present_time_ns: (f64::from(time) * 1e9).round() as u64,
            ..FrameEvalContext::default()
        };
        self.renderer.invalidate_frame();
        let frame = self
            .renderer
            .render_scene(&scene(nodes)?, &ctx, [width, height])?;
        self.swatches += 1;
        let mut range = (f64::INFINITY, f64::NEG_INFINITY);
        for y in y0..=y1 {
            for x in x0..=x1 {
                if !is_own(x, y) {
                    continue;
                }
                let at = (((y - y0) as u32 * width + (x - x0) as u32) * 4) as usize;
                let shown =
                    luminance([frame.pixels[at], frame.pixels[at + 1], frame.pixels[at + 2]]);
                range = (range.0.min(shown), range.1.max(shown));
            }
        }
        self.ranges.insert(key, range);
        Ok(range)
    }

    fn living_extremes(&mut self, spec: &Spec, desktop: Color) -> anyhow::Result<Vec<[u8; 3]>> {
        // 48x27 matches the checked 16:9 display shape; background ground colour is size-invariant.
        let (width, height) = (48_u32, 27_u32);
        let display = RectF::new(0.0, 0.0, width as f32, height as f32);
        let mut darkest = ([0_u8; 3], f64::INFINITY);
        let mut lightest = ([0_u8; 3], f64::NEG_INFINITY);
        for rain in [false, true] {
            for hour in (0..24_u8).step_by(3) {
                let around = Surroundings {
                    base: desktop,
                    day: f32::from(hour) / 24.0,
                    rain,
                    still: false,
                    on_battery: false,
                };
                let ground =
                    crate::effects::background::background_ground_node(spec, &around, display)
                        .map_err(|reason| anyhow::anyhow!("{reason}"))?;
                let plain = NodeKind::SdfBox {
                    bounds: display,
                    corners: [CornerSpec::Square; 4],
                    fill: BoxFill::Solid(rgba(desktop)),
                    border_width: 0.0,
                    border_color: ColorRgba::TRANSPARENT,
                    shadow: None,
                };
                for time in [0.0_f64, 31.0, 113.0, 271.0] {
                    let ctx = FrameEvalContext {
                        present_time_ns: (time * 1e9) as u64,
                        ..FrameEvalContext::default()
                    };
                    self.renderer.invalidate_frame();
                    let frame = self.renderer.render_scene(
                        &scene(vec![plain.clone(), ground.clone()])?,
                        &ctx,
                        [width, height],
                    )?;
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
        Ok(vec![darkest.0, lightest.0])
    }

    fn run(&mut self, living: Option<&Spec>) -> anyhow::Result<ThemeReadabilityReport> {
        let colours = readability::colours(self.theme);
        let colour = |path: &str| colours.get(path).copied();
        let lived = match (living, colour(readability::DESKTOP_GROUND)) {
            (Some(spec), Some(desktop)) if !self.high_contrast => {
                living_background::validate(spec).map_err(|reason| anyhow::anyhow!("{reason}"))?;
                self.living_extremes(spec, desktop)?
            }
            _ => Vec::new(),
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
        let mut shortfalls = Vec::new();
        let mut pairs_measured = 0;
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
            shortfalls.push(SwatchShortfall {
                ink: pair.ink.to_owned(),
                ground: pair.ground.to_owned(),
                under: pair.under.map(str::to_owned),
                needed,
                ratio,
                high_contrast: self.high_contrast,
            });
        }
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
    use crate::RenderTier;
    use seeddesk_appearance::appearance::theme::{named, SHIPPED};
    use std::collections::BTreeMap;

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
        // The overrides the renderer had are the ones it keeps.
        assert_eq!(renderer.accessibility(), AccessibilityOverrides::default());
    }

    fn layer(name: &str, values: &[(&str, f64)], colours: &[(&str, Color)]) -> Layer {
        let mut parameters: BTreeMap<String, Value> = values
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::Number(*v)))
            .collect();
        for (k, c) in colours {
            parameters.insert((*k).to_owned(), Value::Colour(*c));
        }
        Layer {
            name: name.to_owned(),
            parameters,
        }
    }

    #[test]
    fn a_dimming_effect_fails_until_screen_effects_are_off_or_high_contrast_is_on() {
        let original = Theme::original();
        let dim = [layer(
            "vignette",
            &[("strength", 0.6), ("radius", 0.0), ("softness", 0.05)],
            &[("colour", Color::rgb(0x80, 0x80, 0x80))],
        )];
        let mut renderer = cpu(AccessibilityOverrides::default());
        let report =
            evaluate_theme_with_effects(&mut renderer, &original, false, Some(&dim), None).unwrap();
        assert!(
            !report.reads(),
            "a grey vignette at its strongest dims Original's text"
        );
        let report =
            evaluate_theme_with_effects(&mut renderer, &original, true, Some(&dim), None).unwrap();
        assert!(report.reads(), "{:#?}", report.shortfalls);
        let mut off = cpu(AccessibilityOverrides {
            screen_effects_off: true,
            ..AccessibilityOverrides::default()
        });
        let report =
            evaluate_theme_with_effects(&mut off, &original, false, Some(&dim), None).unwrap();
        assert!(report.reads(), "{:#?}", report.shortfalls);
    }

    #[test]
    fn a_layer_that_reads_the_screen_elsewhere_is_measured_beside_the_other_colour() {
        let original = Theme::original();
        let fringe = [layer("aberration", &[("offset", 2.0)], &[])];
        let mut renderer = cpu(AccessibilityOverrides::default());
        let mut checker = Checker::new(&mut renderer, &original, false, Some(&fringe)).unwrap();
        assert!(checker.programs.iter().all(|program| program.reads_screen));
        // At a corner, red is read two pixels out: beside white, black text
        // is fringed red.
        let corner = checker
            .field_range(0, [0, 0], 0.0, [0, 0, 0], Some([255, 255, 255]))
            .unwrap();
        let even = checker
            .field_range(0, [0, 0], 0.0, [0, 0, 0], None)
            .unwrap();
        assert_eq!(even, (0.0, 0.0));
        assert!(corner.1 > 0.0, "{corner:?}");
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
    fn living_background_grounds_render_as_the_appearance_checker_samples_them() {
        for (theme, spec) in SHIPPED
            .iter()
            .filter_map(|shipped| named(shipped.name))
            .filter_map(|theme| theme.living_background.clone().map(|spec| (theme, spec)))
        {
            let desktop = readability::colours(&theme)[readability::DESKTOP_GROUND];
            let mut renderer = cpu(AccessibilityOverrides::default());
            let mut checker = Checker::new(&mut renderer, &theme, false, None).unwrap();
            let rendered = checker.living_extremes(&spec, desktop).unwrap();
            let reference = living_background::extremes(&spec, desktop);
            for (ours, theirs) in rendered.iter().zip(&reference) {
                for channel in 0..3 {
                    assert!(
                        ours[channel].abs_diff(theirs[channel]) <= 2,
                        "{}: rendered {ours:?}, reference {theirs:?}",
                        theme.name
                    );
                }
            }
        }
    }
}

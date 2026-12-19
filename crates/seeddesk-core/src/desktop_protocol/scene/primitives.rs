//! Optional GPU composition. All lengths use the scene's 1/1024-pixel grid.
use super::*;
use anyhow::{ensure, Context};

pub const MAX_SHAPED_BOXES: usize = 1024;
pub const MAX_BACKDROP_REGIONS: usize = 32;
pub const MAX_WINDOW_TRANSFORMS: usize = 1024;
pub const MAX_SCENE_PRESENTATIONS: usize = 8;
pub const MAX_EFFECT_SOURCE_BYTES: usize = 64 * 1024;
pub const MAX_PRIMITIVE_EXTENT: i32 = 16384 * SCENE_UNITS_PER_PIXEL;
pub const MAX_BLUR_RADIUS: u32 = 128 * SCENE_UNITS_PER_PIXEL as u32;
pub const EFFECT_PARAMETER_COUNT: usize = 16;
pub const MAX_WINDOW_EFFECTS: usize = 4;
pub const WINDOW_EFFECT_PARAMETER_COUNT: usize = 8;
pub const WINDOW_EFFECT_MORE_PARAMETER_COUNT: usize = 8;
/// The latest a window effect's own clock may start, in milliseconds.
pub const MAX_WINDOW_EFFECT_TIME_MS: u32 = 60_000;
/// The farthest past its frame, on each side, a window effect's overlay may
/// draw, in logical pixels.
pub const MAX_WINDOW_OVERLAY_MARGIN: i32 = 256;
pub const MAX_GPU_TEXTURE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_GPU_OUTPUT_WORKING_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_GPU_DESKTOP_WORKING_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum byte length of one binary `seeddesk-scene` delta frame carried on
/// [`GpuScene`]. Fits comfortably inside the 4 MiB `SceneRing` memfd and the
/// bounded desktop protocol frame budget.
pub const MAX_RETAINED_SCENE_DELTA_BYTES: usize = 2 * 1024 * 1024;

pub const MAX_THEME_REFERENCE_BYTES: usize = 192;

/// Active theme identity and accessibility overrides from `seeddesk-desktop` on [`GpuScene`];
/// the broker independently resolves host bundle directories and repository trust (`CoDev` vs
/// `External`) from `reference`, 40-hex `commit`, and `preview`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveThemeHint {
    /// Built-in theme name or "repository:<repo>:<id>".
    pub reference: String,
    /// Exact 40-lowercase-hex commit when `reference` names an
    /// asset-repository theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Whether this theme comes from an active theme preview overlay rather
    /// than the installed catalogue.
    #[serde(default)]
    pub preview: bool,
    #[serde(default)]
    pub high_contrast: bool,
    #[serde(default)]
    pub reduce_motion: bool,
}

impl ActiveThemeHint {
    /// Whether this hint names a theme from an Asset Repository rather than
    /// Original or a theme shipped with SeedDesk.
    #[must_use]
    pub fn is_repository_theme(&self) -> bool {
        self.reference.starts_with("repository:")
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.reference.is_empty() && self.reference.len() <= MAX_THEME_REFERENCE_BYTES,
            "active theme reference length {} outside 1..={MAX_THEME_REFERENCE_BYTES}",
            self.reference.len()
        );
        ensure!(
            self.reference.bytes().all(|b| b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'-' | b'_' | b'.' | b':')),
            "active theme reference contains invalid characters"
        );
        if self.reference.starts_with("repository:") {
            let commit = self
                .commit
                .as_deref()
                .context("repository active theme hint requires a 40-hex commit")?;
            ensure!(
                commit.len() == 40
                    && commit
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "repository active theme hint commit must be 40 lowercase hex characters"
            );
        } else {
            ensure!(
                self.commit.is_none() && !self.preview,
                "built-in active theme hint must not carry a commit or preview flag"
            );
        }
        Ok(())
    }
}

/// Opaque binary `seeddesk-scene` delta frame emitted by `seeddesk-desktop`
/// and forwarded unchanged by the stable broker into `seeddesk-renderer`'s
/// `SceneRing` memfd without requiring the broker to link `seeddesk-scene`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedScenePayload {
    pub scene_id: u32,
    pub revision: u64,
    pub is_full_reset: bool,
    pub has_active_animations: bool,
    #[serde(
        serialize_with = "crate::desktop_protocol::catalog::serialize_base64_arc_bytes",
        deserialize_with = "crate::desktop_protocol::catalog::deserialize_base64_arc_bytes"
    )]
    pub delta_bytes: Arc<[u8]>,
}

impl RetainedScenePayload {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.scene_id > 0,
            "retained scene payload must carry a non-zero scene_id"
        );
        ensure!(
            !self.delta_bytes.is_empty()
                && self.delta_bytes.len() <= MAX_RETAINED_SCENE_DELTA_BYTES,
            "retained scene delta length {} is empty or exceeds {} bytes",
            self.delta_bytes.len(),
            MAX_RETAINED_SCENE_DELTA_BYTES
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "size",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum BoxCorner {
    #[default]
    Square,
    Radius(u32),
    Cut(u32),
    Scoop(u32),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoxShape {
    pub rectangle: SceneRect,
    /// Clockwise, starting at the top left.
    pub corners: [BoxCorner; 4],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BoxFill {
    Solid {
        rgba: [u8; 4],
    },
    /// Endpoints relative to the box, on a 0..1024 unit square.
    Linear {
        start: [i32; 2],
        end: [i32; 2],
        colors: [[u8; 4]; 2],
    },
    Radial {
        center: [i32; 2],
        radius: u32,
        colors: [[u8; 4]; 2],
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoxShadow {
    pub rgba: [u8; 4],
    pub blur_radius: u32,
    pub offset: [i32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShapedBox {
    pub shape: BoxShape,
    pub fill: BoxFill,
    pub border_width: u32,
    pub border_rgba: [u8; 4],
    pub shadow: Option<BoxShadow>,
}

/// At a shared insertion point boxes sit behind rasters; both lists are front to back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneBox {
    pub solid_elements_before: u32,
    pub value: ShapedBox,
    /// Disjoint clips on one output; empty draws the whole box (which must fit one output).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clip: Vec<SceneRect>,
}

/// Front to back; at a shared insertion point sits behind rasters and in front of boxes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneBackdrop {
    pub solid_elements_before: u32,
    pub value: BackdropBlur,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clip: Vec<SceneRect>,
}

pub const MAX_PLACEMENT_CLIPS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackdropBlur {
    pub shape: BoxShape,
    pub blur_radius: u32,
    pub tint: [u8; 4],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "element",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ScenePrimitive {
    Box(ShapedBox),
    Backdrop(BackdropBlur),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowVisualTransform {
    pub window: u64,
    /// 0..1000. Identity is 1000.
    pub opacity: u16,
    /// 1..8000 per axis, in thousandths. Identity is [1000, 1000].
    pub scale: [u32; 2],
    /// Absolute desktop pivot and scene-grid translation.
    pub pivot: [i32; 2],
    pub translation: [i32; 2],
    /// A program of `GpuScene::window_effects` the window's own surfaces are
    /// drawn through while it opens or closes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<WindowEffect>,
    /// How the presentation goes on changing by itself, which the broker
    /// follows at every frame it presents in place of the values above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<PresentationTrack>,
    /// How the window's surfaces are bent before they are faded, scaled and
    /// moved, on the clock of `track`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deform: Option<Deformation>,
    /// Scene-grid [left, top, width, height] before transform where pointer hits desktop instead of
    /// window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catch: Option<[i32; 4]>,
}
impl WindowVisualTransform {
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.opacity == 1000
            && self.scale == [1000, 1000]
            && self.translation == [0, 0]
            && self.effect.is_none()
            && self.track.is_none()
            && self.deform.is_none()
            && self.catch.is_none()
    }

    /// Whether the desktop catches the pointer at scene-grid `point` using [`Self::catch`]
    /// transformed by the presentation's opacity, scale, and translation.
    /// Always false for a window taking its own input.
    #[must_use]
    pub fn catches(&self, point: [f64; 2]) -> bool {
        let Some([left, top, width, height]) = self.catch else {
            return false;
        };
        if self.takes_input() {
            return false;
        }
        let unmoved: [f64; 2] = std::array::from_fn(|axis| {
            f64::from(self.pivot[axis])
                + (point[axis] - f64::from(self.pivot[axis]) - f64::from(self.translation[axis]))
                    * 1000.0
                    / f64::from(self.scale[axis].max(1))
        });
        unmoved[0] >= f64::from(left)
            && unmoved[1] >= f64::from(top)
            && unmoved[0] < f64::from(left) + f64::from(width)
            && unmoved[1] < f64::from(top) + f64::from(height)
    }

    /// Whether the window takes input: true only when unfaded, unscaled, unmoved, without an
    /// effect, and either unbent or using an input-preserving deformation.
    /// A track that fades, scales, or moves it takes input away until the generation withdraws the
    /// track.
    #[must_use]
    pub fn takes_input(&self) -> bool {
        let still = |opacity: u16, scale: [u32; 2], translation: [i32; 2]| {
            opacity == 1000 && scale == [1000, 1000] && translation == [0, 0]
        };
        match &self.deform {
            None => self.is_identity(),
            Some(deform) => {
                deform.keeps_input
                    && self.effect.is_none()
                    && still(self.opacity, self.scale, self.translation)
                    && self.track.as_ref().is_none_or(|track| {
                        track.samples.iter().all(|sample| {
                            still(sample.opacity, sample.scale, sample.translation)
                                && sample.progress == 0
                        })
                    })
            }
        }
    }

    /// The presentation as it stands `elapsed_micros` into its track, with
    /// no track of its own: what a frame presented then draws.
    #[must_use]
    pub fn at(&self, elapsed_micros: u64) -> Self {
        let Some(track) = &self.track else {
            return self.clone();
        };
        let sample = track.at(elapsed_micros);
        Self {
            opacity: sample.opacity,
            scale: sample.scale,
            translation: sample.translation,
            effect: self
                .effect
                .clone()
                .map(|effect| effect.along(track, sample.progress, elapsed_micros)),
            track: None,
            deform: self.deform.as_ref().map(|deform| deform.at(elapsed_micros)),
            ..self.clone()
        }
    }
}

pub const MAX_TRACK_SAMPLES: usize = 128;
pub const MIN_TRACK_STEP_MICROS: u32 = 1_000;
pub const MAX_TRACK_STEP_MICROS: u32 = 50_000;

/// Interpolated every step_micros from first adoption of id (holds last sample); keeping id
/// preserves start time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentationTrack {
    pub id: u64,
    pub step_micros: u32,
    /// At least one, at most [`MAX_TRACK_SAMPLES`].
    pub samples: Vec<PresentationSample>,
}

/// One moment of a [`PresentationTrack`], in the units of the presentation
/// it moves. Its pivot is the presentation's own and stands still.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentationSample {
    /// 0..1000.
    pub opacity: u16,
    /// 1..8000 per axis, in thousandths.
    pub scale: [u32; 2],
    /// Scene-grid translation after the scale.
    pub translation: [i32; 2],
    /// How far the presentation's window effect stands, 0..1000; nothing
    /// without one.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub progress: u16,
}

fn is_zero(value: &u16) -> bool {
    *value == 0
}

impl PresentationTrack {
    #[must_use]
    pub fn duration_micros(&self) -> u64 {
        u64::from(self.step_micros) * (self.samples.len().saturating_sub(1) as u64)
    }

    #[must_use]
    pub fn finished(&self, elapsed_micros: u64) -> bool {
        elapsed_micros >= self.duration_micros()
    }

    /// The presentation `elapsed_micros` after the first sample: the two
    /// samples around that moment mixed in proportion, rounded to the
    /// nearest unit, the first before it and the last after.
    #[must_use]
    pub fn at(&self, elapsed_micros: u64) -> PresentationSample {
        let step = u64::from(self.step_micros.max(1));
        let index = usize::try_from(elapsed_micros / step).unwrap_or(usize::MAX);
        let (Some(from), Some(to)) = (
            self.samples
                .get(index.min(self.samples.len().saturating_sub(1))),
            self.samples.get(index.saturating_add(1)),
        ) else {
            return self.samples.last().copied().unwrap_or(PresentationSample {
                opacity: 1000,
                scale: [1000, 1000],
                translation: [0, 0],
                progress: 0,
            });
        };
        let along = i64::try_from(elapsed_micros % step).unwrap_or(0);
        let step = i64::try_from(step).unwrap_or(i64::MAX);
        let mix = |from: i64, to: i64| {
            let span = (to - from) * along;
            from + (span + span.signum() * step / 2) / step
        };
        PresentationSample {
            opacity: mix(i64::from(from.opacity), i64::from(to.opacity)).clamp(0, 1000) as u16,
            scale: [0, 1].map(|axis| {
                mix(i64::from(from.scale[axis]), i64::from(to.scale[axis])).clamp(1, 8000) as u32
            }),
            translation: [0, 1].map(|axis| {
                mix(
                    i64::from(from.translation[axis]),
                    i64::from(to.translation[axis]),
                )
                .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
            }),
            progress: mix(i64::from(from.progress), i64::from(to.progress)).clamp(0, 1000) as u16,
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            (MIN_TRACK_STEP_MICROS..=MAX_TRACK_STEP_MICROS).contains(&self.step_micros),
            "presentation track steps outside its bounds"
        );
        ensure!(
            !self.samples.is_empty() && self.samples.len() <= MAX_TRACK_SAMPLES,
            "presentation track holds no samples or too many"
        );
        for sample in &self.samples {
            ensure!(
                sample.opacity <= 1000
                    && sample.progress <= 1000
                    && sample.scale.iter().all(|value| (1..=8000).contains(value)),
                "presentation track exceeds opacity, progress or scale limits"
            );
            ensure!(
                sample
                    .translation
                    .iter()
                    .all(|value| i64::from(*value).abs() <= i64::from(MAX_PRIMITIVE_EXTENT)),
                "presentation track translation exceeds its limit"
            );
        }
        Ok(())
    }
}

/// Window-effect program drawing each surface pixel via `seeddesk_window_effect` using `frame`,
/// `progress`, clock, and parameters.
/// With `overlay` margins, `seeddesk_window_overlay` also draws in front over `frame` widened past
/// the window's edges.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowEffect {
    /// The index of the program in `GpuScene::window_effects`.
    pub program: u32,
    /// Fixed-point values divided by 1024 when uploaded.
    pub parameters: [i32; WINDOW_EFFECT_PARAMETER_COUNT],
    /// The parameters after those, likewise: `window_parameters[2]` and
    /// `[3]`. All zero unless written.
    #[serde(default, skip_serializing_if = "all_zero")]
    pub more_parameters: [i32; WINDOW_EFFECT_MORE_PARAMETER_COUNT],
    /// How far the effect stands, 0..1000.
    pub progress: u16,
    /// Scene-grid [left, top, width, height] before transform.
    pub frame: [i32; 4],
    /// Initial effect clock in milliseconds (at most [`MAX_WINDOW_EFFECT_TIME_MS`]); shader
    /// `window_time` reads it in seconds plus track elapsed time clamped to track end.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub time_ms: u32,
    /// Overlay margins [left, top, right, bottom] past frame, capped at MAX_WINDOW_OVERLAY_MARGIN
    /// logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay: Option<[i32; 4]>,
}

fn all_zero(values: &[i32; WINDOW_EFFECT_MORE_PARAMETER_COUNT]) -> bool {
    values.iter().all(|value| *value == 0)
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

impl WindowEffect {
    fn along(self, track: &PresentationTrack, progress: u16, elapsed_micros: u64) -> Self {
        let run = elapsed_micros.min(track.duration_micros()) / 1_000;
        Self {
            progress,
            time_ms: u32::try_from(u64::from(self.time_ms) + run).unwrap_or(u32::MAX),
            ..self
        }
    }

    /// The effect's clock in seconds, as `window_time` reads it.
    #[must_use]
    pub fn seconds(&self) -> f32 {
        // Within its bounds the clock is far inside an f32's exact range.
        #[allow(clippy::cast_precision_loss)]
        let seconds = self.time_ms as f32 / 1_000.0;
        seconds
    }

    fn validate(&self, programs: &[String]) -> Result<()> {
        let program = usize::try_from(self.program)
            .ok()
            .and_then(|program| programs.get(program));
        ensure!(
            program.is_some() && self.progress <= 1000,
            "window effect names no program or exceeds its progress"
        );
        ensure!(
            self.time_ms <= MAX_WINDOW_EFFECT_TIME_MS,
            "window effect clock exceeds its limit"
        );
        let [left, top, width, height] = self.frame;
        let grid = i64::from(MAX_DESKTOP_COORDINATE) * i64::from(SCENE_UNITS_PER_PIXEL);
        ensure!(
            width > 0
                && height > 0
                && width <= MAX_PRIMITIVE_EXTENT
                && height <= MAX_PRIMITIVE_EXTENT
                && i64::from(left).abs() <= grid
                && i64::from(top).abs() <= grid,
            "window effect frame is empty or exceeds the desktop grid"
        );
        if let Some(margins) = self.overlay {
            ensure!(
                margins.iter().all(|margin| (0..=MAX_WINDOW_OVERLAY_MARGIN
                    * SCENE_UNITS_PER_PIXEL)
                    .contains(margin)),
                "window effect overlay margin exceeds its limit"
            );
            ensure!(
                program.is_some_and(|source| source.contains(WINDOW_OVERLAY_FUNCTION)),
                "window effect overlay names a program without seeddesk_window_overlay"
            );
        }
        Ok(())
    }
}

/// The function a window-effect program defines to draw an overlay:
/// `vec4 seeddesk_window_overlay(vec2 point)`.
pub const WINDOW_OVERLAY_FUNCTION: &str = "seeddesk_window_overlay";

/// Shell-art layer (`solid_elements` front-to-back range plus strictly enclosed rasters/boxes)
/// faded, scaled around `pivot`, and translated; pointer claims stay unmoved.
/// Generations place minimum-alpha end markers so rasters/boxes at start sit in front and at end
/// sit behind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenePresentation {
    /// `[start, end)` in the front-to-back solid list.
    pub solid_elements: [u32; 2],
    /// 0..1000. Identity is 1000.
    pub opacity: u16,
    /// 1..8000 per axis, in thousandths. Identity is [1000, 1000].
    pub scale: [u32; 2],
    /// Absolute scene-grid pivot the scale holds still, and the scene-grid
    /// translation after it.
    pub pivot: [i32; 2],
    pub translation: [i32; 2],
    /// A program of `GpuScene::window_effects` the run is drawn through, as
    /// a window's surfaces are: its `frame` is laid over the run as it
    /// stands and moves with the presentation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<WindowEffect>,
    /// How the presentation goes on changing by itself, which the broker
    /// follows at every frame it presents in place of the values above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<PresentationTrack>,
    /// How the run is bent before it is faded, scaled and moved, on the
    /// clock of `track`, as a window's surfaces are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deform: Option<Deformation>,
}
impl ScenePresentation {
    /// Whether the run stands exactly where and as it is drawn: unfaded,
    /// unscaled, unmoved, unbent and through no effect. Only the track is
    /// not asked about, since [`Self::at`] answers where a track has got to.
    #[must_use]
    pub fn stands_as_drawn(&self) -> bool {
        self.opacity == 1000
            && self.scale == [1000, 1000]
            && self.translation == [0, 0]
            && self.effect.is_none()
            && self.deform.is_none()
    }

    /// The presentation as it stands `elapsed_micros` into its track, with
    /// no track of its own: what a frame presented then draws.
    #[must_use]
    pub fn at(&self, elapsed_micros: u64) -> Self {
        let Some(track) = &self.track else {
            return self.clone();
        };
        let sample = track.at(elapsed_micros);
        Self {
            opacity: sample.opacity,
            scale: sample.scale,
            translation: sample.translation,
            effect: self
                .effect
                .clone()
                .map(|effect| effect.along(track, sample.progress, elapsed_micros)),
            track: None,
            deform: self.deform.as_ref().map(|deform| deform.at(elapsed_micros)),
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FullScreenEffect {
    /// GLSL ES 1.00 function vec4 seeddesk_effect(vec2 uv, vec4 composed); broker owns main().
    pub source: String,
    /// Fixed-point values divided by 1024 when uploaded.
    pub parameters: [i32; EFFECT_PARAMETER_COUNT],
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuScene {
    /// Painter order, above legacy background art and below clients.
    pub background: Vec<ScenePrimitive>,
    /// Painter order, below legacy shell art on the same scene plane.
    pub scene: Vec<ScenePrimitive>,
    /// Public shell composition for application captures (never credentials).
    pub capture: Vec<ScenePrimitive>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_boxes: Vec<SceneBox>,
    /// Noninteractive decorations in the visible scene, front to back.
    /// Each half-open solid range includes the ordering markers of its
    /// shaped boxes. No text anchors, raster images or controls belong to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_decorations: Vec<[u32; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capture_boxes: Vec<SceneBox>,
    /// Backdrops placed among the visible scene's shell art, front to back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_backdrops: Vec<SceneBackdrop>,
    /// Backdrops placed among the capture scene's shell art, front to back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capture_backdrops: Vec<SceneBackdrop>,
    /// Runs of the visible scene's shell art drawn at presentations of their
    /// own, front to back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_presentations: Vec<ScenePresentation>,
    /// The same, for the capture scene.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capture_presentations: Vec<ScenePresentation>,
    pub windows: Vec<WindowVisualTransform>,
    pub effect: Option<FullScreenEffect>,
    /// GLSL ES 1.00 sources defining vec4 seeddesk_window_effect(vec2, vec4) (using
    /// seeddesk_window_sample, window_parameters[4], window_progress, window_size, window_time) and
    /// optional seeddesk_window_overlay(vec2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub window_effects: Vec<String>,
    /// Particle emitters the broker simulates and draws at every refresh
    /// while their particles live ([`ParticleEmitter`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub particles: Vec<ParticleEmitter>,
    /// The desktop's own background, drawn by a program beneath the
    /// desktop's art and every window ([`BackgroundProgram`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_program: Option<BackgroundProgram>,
    /// Incremental binary `seeddesk-scene` delta for the visible shell scene,
    /// forwarded unchanged by the broker into `seeddesk-renderer`'s `SceneRing`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_scene: Option<RetainedScenePayload>,
    /// Incremental binary `seeddesk-scene` delta for the privacy-filtered
    /// capture scene (never credentials or exclusive planes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_retained_scene: Option<RetainedScenePayload>,
    /// Active theme identity and accessibility overrides for live Theme Bundle
    /// 2.0 staging on `seeddesk-renderer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_hint: Option<ActiveThemeHint>,
}
impl GpuScene {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
    #[must_use]
    pub fn accepts_window_input(&self, window: u64) -> bool {
        self.windows
            .iter()
            .find(|value| value.window == window)
            .is_none_or(WindowVisualTransform::takes_input)
    }
    /// Conservative admission for all retained backdrop images and two scratch textures.
    pub fn validate_texture_budget(
        &self,
        outputs: &[Rect],
        displays: &[DesktopDisplay],
    ) -> Result<()> {
        let mut desktop_bytes = 0_u64;
        for (index, output) in outputs.iter().enumerate() {
            let scale = displays
                .get(index)
                .map_or(100, |display| display.scale_percent) as u64;
            let width = (output.width.max(0) as u64 * scale + 50) / 100;
            let height = (output.height.max(0) as u64 * scale + 50) / 100;
            // Mirrored output effects run at target native resolution, which can exceed source
            // scene size.
            let native_bytes = displays.get(index).map_or(0, |display| {
                u64::try_from(display.mode.width)
                    .unwrap_or(0)
                    .saturating_mul(u64::try_from(display.mode.height).unwrap_or(0))
                    .saturating_mul(4)
            });
            let blurs = self.background.iter().chain(&self.scene).chain(&self.capture).filter(|value| matches!(value, ScenePrimitive::Backdrop(value) if value.shape.rectangle.intersects(*output))).count() as u64;
            // Placed backdrops also retain the shell art behind them in a second texture.
            let placed = self
                .scene_backdrops
                .iter()
                .chain(&self.capture_backdrops)
                .filter(|placement| placement.reaches(*output))
                .count() as u64;
            // Each presentation retains its run and the art behind it (2 textures) and counts on
            // every output.
            let presented =
                (self.scene_presentations.len() + self.capture_presentations.len()) as u64;
            let blurs = blurs + 2 * placed + 2 * presented;
            if blurs == 0 && self.effect.is_none() {
                continue;
            }
            let bytes = width
                .saturating_mul(height)
                .saturating_mul(4)
                .max(native_bytes);
            ensure!(
                bytes > 0 && bytes <= MAX_GPU_TEXTURE_BYTES,
                "GPU scene exceeds its per-texture byte limit"
            );
            let working = bytes.saturating_mul(blurs + 2 + u64::from(self.effect.is_some()));
            ensure!(
                working <= MAX_GPU_OUTPUT_WORKING_BYTES,
                "GPU scene exceeds its per-output intermediate texture limit"
            );
            desktop_bytes = desktop_bytes.saturating_add(working);
        }
        ensure!(
            desktop_bytes <= MAX_GPU_DESKTOP_WORKING_BYTES,
            "GPU scene exceeds its desktop intermediate texture limit"
        );
        Ok(())
    }
    pub fn validate(&self, windows: &[DesktopWindow], outputs: &[Rect]) -> Result<()> {
        let mut boxes = 0;
        let mut blurs = 0;
        for primitive in self
            .background
            .iter()
            .chain(&self.scene)
            .chain(&self.capture)
        {
            match primitive {
                ScenePrimitive::Box(value) => {
                    boxes += 1;
                    value.validate(outputs)?;
                }
                ScenePrimitive::Backdrop(value) => {
                    blurs += 1;
                    value.shape.validate(outputs)?;
                    ensure!(
                        value.blur_radius <= MAX_BLUR_RADIUS,
                        "backdrop blur exceeds its radius limit"
                    );
                }
            }
        }
        for placement in self.scene_boxes.iter().chain(&self.capture_boxes) {
            boxes += 1;
            placement
                .value
                .shape
                .validate_placed(&placement.clip, outputs)?;
            placement.value.validate_paint()?;
        }
        for placement in self.scene_backdrops.iter().chain(&self.capture_backdrops) {
            blurs += 1;
            placement
                .value
                .shape
                .validate_placed(&placement.clip, outputs)?;
            ensure!(
                placement.value.blur_radius <= MAX_BLUR_RADIUS,
                "backdrop blur exceeds its radius limit"
            );
        }
        ensure!(
            boxes <= MAX_SHAPED_BOXES && blurs <= MAX_BACKDROP_REGIONS,
            "GPU scene exceeds its primitive limit"
        );
        ensure!(
            self.windows.len() <= MAX_WINDOW_TRANSFORMS,
            "GPU scene exceeds its window transform limit"
        );
        let mut points = 0_usize;
        for presentations in [&self.scene_presentations, &self.capture_presentations] {
            ensure!(
                presentations.len() <= MAX_SCENE_PRESENTATIONS,
                "GPU scene exceeds its presentation limit"
            );
            for value in presentations {
                ensure!(
                    value.opacity <= 1000
                        && value.scale.iter().all(|value| (1..=8000).contains(value)),
                    "presentation exceeds opacity or scale limits"
                );
                ensure!(
                    value
                        .translation
                        .iter()
                        .all(|value| i64::from(*value).abs() <= i64::from(MAX_PRIMITIVE_EXTENT)),
                    "presentation translation exceeds its limit"
                );
                ensure!(
                    value.pivot.iter().all(|value| i64::from(*value).abs()
                        <= i64::from(MAX_DESKTOP_COORDINATE) * i64::from(SCENE_UNITS_PER_PIXEL)),
                    "presentation pivot exceeds the desktop grid"
                );
                if let Some(effect) = &value.effect {
                    effect.validate(&self.window_effects)?;
                }
                if let Some(track) = &value.track {
                    track.validate()?;
                }
                if let Some(deform) = &value.deform {
                    deform.validate(value.track.as_ref())?;
                    points += deform.points();
                }
            }
        }
        let mut seen = BTreeSet::new();
        for value in &self.windows {
            ensure!(
                seen.insert(value.window) && windows.iter().any(|window| window.id == value.window),
                "window transform names a duplicate or unknown canonical window"
            );
            ensure!(
                value.opacity <= 1000 && value.scale.iter().all(|value| (1..=8000).contains(value)),
                "window transform exceeds opacity or scale limits"
            );
            ensure!(
                value
                    .translation
                    .iter()
                    .all(|value| i64::from(*value).abs() <= i64::from(MAX_PRIMITIVE_EXTENT)),
                "window translation exceeds its limit"
            );
            ensure!(
                value.pivot.iter().all(|value| i64::from(*value).abs()
                    <= i64::from(MAX_DESKTOP_COORDINATE) * i64::from(SCENE_UNITS_PER_PIXEL)),
                "window pivot exceeds the desktop grid"
            );
            if let Some(effect) = &value.effect {
                effect.validate(&self.window_effects)?;
            }
            if let Some(track) = &value.track {
                track.validate()?;
            }
            if let Some(deform) = &value.deform {
                deform.validate(value.track.as_ref())?;
                points += deform.points();
            }
            if let Some([left, top, width, height]) = value.catch {
                let grid = i64::from(MAX_DESKTOP_COORDINATE) * i64::from(SCENE_UNITS_PER_PIXEL);
                ensure!(
                    width > 0
                        && height > 0
                        && width <= MAX_PRIMITIVE_EXTENT
                        && height <= MAX_PRIMITIVE_EXTENT
                        && i64::from(left).abs() <= grid
                        && i64::from(top).abs() <= grid,
                    "window catch area is empty or exceeds the desktop grid"
                );
                ensure!(
                    value.track.is_some(),
                    "a window catch area needs a track carrying the window"
                );
            }
        }
        ensure!(
            points <= MAX_DEFORMATION_POINTS,
            "GPU scene's deformations hold too many points"
        );
        ensure!(
            self.window_effects.len() <= MAX_WINDOW_EFFECTS,
            "GPU scene exceeds its window effect limit"
        );
        for source in &self.window_effects {
            ensure!(
                !source.is_empty()
                    && source.len() <= MAX_EFFECT_SOURCE_BYTES
                    && !source.contains('\0'),
                "window effect source is empty, oversized, or contains NUL"
            );
            ensure!(
                !source.contains("#version") && !source.contains("void main"),
                "window effect must define seeddesk_window_effect, not a version or main"
            );
        }
        validate_particles(&self.particles)?;
        if let Some(background) = &self.background_program {
            background.validate()?;
        }
        if let Some(effect) = &self.effect {
            ensure!(
                !effect.source.is_empty()
                    && effect.source.len() <= MAX_EFFECT_SOURCE_BYTES
                    && !effect.source.contains('\0'),
                "effect shader source is empty, oversized, or contains NUL"
            );
            ensure!(
                !effect.source.contains("#version") && !effect.source.contains("void main"),
                "effect shader must define seeddesk_effect, not a version or main"
            );
        }
        if let Some(retained) = &self.retained_scene {
            retained
                .validate()
                .context("GPU scene retained_scene payload is invalid")?;
        }
        if let Some(retained) = &self.capture_retained_scene {
            retained
                .validate()
                .context("GPU scene capture_retained_scene payload is invalid")?;
        }
        if let Some(theme_hint) = &self.theme_hint {
            theme_hint
                .validate()
                .context("GPU scene theme_hint is invalid")?;
        }
        Ok(())
    }
}
pub fn validate_scene_boxes(boxes: &[SceneBox], solids: usize) -> Result<()> {
    validate_insertions(
        boxes
            .iter()
            .map(|placement| placement.solid_elements_before),
        solids,
    )
    .context("shaped box has an invalid shell insertion point")
}

pub fn validate_scene_backdrops(backdrops: &[SceneBackdrop], solids: usize) -> Result<()> {
    validate_insertions(
        backdrops
            .iter()
            .map(|placement| placement.solid_elements_before),
        solids,
    )
    .context("backdrop has an invalid shell insertion point")
}

/// Presentations front to back: each a nonempty range of the solid list,
/// none overlapping or standing in front of the one before it, and none
/// holding a backdrop placed strictly inside it.
pub fn validate_scene_presentations(
    presentations: &[ScenePresentation],
    backdrops: &[SceneBackdrop],
    solids: usize,
) -> Result<()> {
    let mut previous = 0;
    for presentation in presentations {
        let [start, end] = presentation.solid_elements.map(|value| value as usize);
        ensure!(
            start >= previous && start < end && end <= solids,
            "presentation {start}..{end} is empty, out of order or past {solids} solids"
        );
        ensure!(
            !backdrops.iter().any(|placement| {
                let at = placement.solid_elements_before as usize;
                start < at && at < end
            }),
            "a backdrop is placed inside a presentation"
        );
        previous = end;
    }
    Ok(())
}

/// Insertion points front to back: never decreasing, and never past the
/// solid list they are measured in.
fn validate_insertions(insertions: impl Iterator<Item = u32>, solids: usize) -> Result<()> {
    let mut previous = 0;
    for insertion in insertions {
        let insertion = insertion as usize;
        ensure!(
            insertion >= previous && insertion <= solids,
            "insertion point {insertion} is out of order or past {solids} solids"
        );
        previous = insertion;
    }
    Ok(())
}

/// The rectangles a placed box or backdrop is cut to: no more than
/// [`MAX_PLACEMENT_CLIPS`], none of them empty, none overlapping another,
/// and all of them on one output, where the placement is then drawn.
pub fn validate_clip(clip: &[SceneRect], outputs: &[Rect]) -> Result<()> {
    ensure!(
        clip.len() <= MAX_PLACEMENT_CLIPS,
        "a placement is cut to more than {MAX_PLACEMENT_CLIPS} rectangles"
    );
    for (index, rectangle) in clip.iter().enumerate() {
        ensure!(
            rectangle.width > 0
                && rectangle.height > 0
                && rectangle.right() <= i64::from(i32::MAX)
                && rectangle.bottom() <= i64::from(i32::MAX),
            "a placement is cut to an empty or unbounded rectangle"
        );
        ensure!(
            clip[index + 1..]
                .iter()
                .all(|other| !rectangle.overlaps(*other)),
            "a placement is cut to overlapping rectangles"
        );
    }
    ensure!(
        outputs.is_empty()
            || outputs
                .iter()
                .any(|output| clip.iter().all(|rectangle| rectangle.fits(*output))),
        "a placement is cut to rectangles that do not lie on one output"
    );
    Ok(())
}

impl SceneBackdrop {
    #[must_use]
    pub fn reaches(&self, output: Rect) -> bool {
        if self.clip.is_empty() {
            self.value.shape.rectangle.intersects(output)
        } else {
            self.clip
                .iter()
                .any(|rectangle| rectangle.intersects(output))
        }
    }
}

impl BoxShape {
    pub fn validate(&self, outputs: &[Rect]) -> Result<()> {
        self.validate_extent()?;
        ensure!(
            outputs.is_empty() || outputs.iter().any(|output| self.rectangle.fits(*output)),
            "box lies outside every output"
        );
        Ok(())
    }

    /// A placed shape: wholly on one output, or anywhere on the scene grid
    /// while it is cut to `clip` ([`validate_clip`]).
    pub fn validate_placed(&self, clip: &[SceneRect], outputs: &[Rect]) -> Result<()> {
        if clip.is_empty() {
            return self.validate(outputs);
        }
        self.validate_extent()?;
        validate_clip(clip, outputs)
    }

    fn validate_extent(&self) -> Result<()> {
        let rect = self.rectangle;
        ensure!(
            rect.width > 0
                && rect.height > 0
                && rect.width <= MAX_PRIMITIVE_EXTENT
                && rect.height <= MAX_PRIMITIVE_EXTENT,
            "box has invalid or oversized dimensions"
        );
        ensure!(
            rect.right() <= i64::from(i32::MAX) && rect.bottom() <= i64::from(i32::MAX),
            "box extends beyond the scene grid"
        );
        let bound = rect.width.min(rect.height) as u32 / 2;
        for corner in &self.corners {
            match corner {
                BoxCorner::Square => (),
                BoxCorner::Radius(size) | BoxCorner::Cut(size) | BoxCorner::Scoop(size) => {
                    ensure!(*size <= bound, "box corner exceeds half its shortest side")
                }
            }
        }
        Ok(())
    }
}
impl ShapedBox {
    /// Conservative visible extent, including the analytical shadow tail.
    #[must_use]
    pub fn drawn_extent(&self) -> SceneRect {
        let r = self.shape.rectangle;
        let reach = self
            .shadow
            .as_ref()
            .map_or(i64::from(SCENE_UNITS_PER_PIXEL), |s| {
                2 * i64::from(s.blur_radius)
                    + s.offset
                        .iter()
                        .map(|v| i64::from(*v).abs())
                        .max()
                        .unwrap_or(0)
                    + i64::from(SCENE_UNITS_PER_PIXEL)
            });
        let left = (i64::from(r.x) - reach).max(i64::from(i32::MIN));
        let top = (i64::from(r.y) - reach).max(i64::from(i32::MIN));
        let right = (r.right() + reach).min(i64::from(i32::MAX));
        let bottom = (r.bottom() + reach).min(i64::from(i32::MAX));
        SceneRect {
            x: left as i32,
            y: top as i32,
            width: (right - left) as i32,
            height: (bottom - top) as i32,
        }
    }
    pub fn validate(&self, outputs: &[Rect]) -> Result<()> {
        self.shape.validate(outputs)?;
        self.validate_paint()
    }

    /// Everything about the box but where it stands.
    pub fn validate_paint(&self) -> Result<()> {
        ensure!(
            self.border_width
                <= self.shape.rectangle.width.min(self.shape.rectangle.height) as u32 / 2,
            "box border exceeds half its shortest side"
        );
        match &self.fill {
            BoxFill::Solid { .. } => (),
            BoxFill::Linear { start, end, .. } => ensure!(
                start != end && start.iter().chain(end).all(|v| (-4096..=4096).contains(v)),
                "linear gradient has invalid endpoints"
            ),
            BoxFill::Radial { center, radius, .. } => ensure!(
                *radius > 0 && *radius <= 8192 && center.iter().all(|v| (-4096..=4096).contains(v)),
                "radial gradient has invalid geometry"
            ),
        }
        if let Some(shadow) = &self.shadow {
            ensure!(
                shadow.blur_radius <= MAX_BLUR_RADIUS
                    && shadow
                        .offset
                        .iter()
                        .all(|v| i64::from(*v).abs() <= i64::from(MAX_BLUR_RADIUS)),
                "box shadow exceeds radius or offset limits"
            );
        }
        Ok(())
    }
}

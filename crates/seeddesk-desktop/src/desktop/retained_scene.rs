//! Retained scene graph (`seeddesk-scene`) builder, incremental binary delta
//! emitter, and engine-evaluated motion binding producer for the desktop shell.
//!
//! Each composition produces two strictly separated retained scene trees:
//! - Visible scene (`SceneId(1)`): full composed shell, shaped primitives,
//!   backdrops, copyable text (`GlyphRun` / `ShownLine`), cached rasters,
//!   AT-SPI control anchors, engine-evaluated motion/spring/live tracks, and
//!   theme `MaterialPass` nodes (living backgrounds, screen effects, window
//!   effects, particles).
//! - Privacy-filtered capture scene (`SceneId(2)`): ordinary capture shell
//!   without lock/exclusive-plane/credential/consent nodes, screen effects,
//!   living background shaders, window effects, particles, pointer flair, or
//!   magnification transforms.
//!
//! Each scene is assembled from independently cached segments (background,
//! primitives, legacy solids and rasters in their shared painter's order, text,
//! controls, the visible scene's foreground art and the small dynamic motion
//! layers). A static segment whose inputs are unchanged is reused as it
//! stands, so a pointer or motion turn rebuilds only the few dynamic nodes.
//! Between frames the module retains the last few emitted scenes per scene ID
//! and diffs against the one the handed state carries to emit compact
//! incremental binary `SceneDeltaBatch` payloads via
//! `seeddesk_scene::encode_batch`, skipping every shared segment. Unchanged
//! idle frames skip building, diffing and encoding, and preserve the previous
//! `RetainedScenePayload` so wire `DesktopChanges` and broker damage tracking
//! remain zero-cost. The session is shared copy-on-write, so the rollback
//! checkpoint taken before every broker request copies a pointer.

use super::pointer_flair::RetainedPointerFlairSnapshot;
use super::shell_motion::{RetainedMotionSnapshot, RetainedSurfaceTrack};
use super::title_bar_live::TitleSweepSnapshot;
use super::window_bend::{RetainedBendKind, RetainedWindowBend};
use super::*;
use seeddesk_core::desktop_protocol::{
    ActiveThemeHint, BackdropBlur as ProtocolBackdropBlur, BoxCorner, BoxFill as ProtocolBoxFill,
    BoxShadow as ProtocolBoxShadow, ParticleEmitter, ParticleLayer, ParticleSpawn,
    RetainedScenePayload, SceneBackdrop, SceneBox, ScenePrimitive, ShapedBox,
    EFFECT_PARAMETER_COUNT, MAX_RETAINED_SCENE_DELTA_BYTES,
};
use seeddesk_core::renderer_protocol::{
    panel_bar_group, window_chrome_group, window_chrome_of, WindowChromePart,
    DESKTOP_BACKGROUND_LAYER_NODE, DESKTOP_DECORATION_TAG,
};
use seeddesk_scene::{
    encode_batch, AnimatableProperty, AnimationBinding, AnimationCurve, AnimationTrack,
    AnimationValue, BoxFill, BoxShadow, ClipShape, ColorRgba, ControlAnchor, CornerSpec, FillRule,
    ImageSampling, Keyframe, LightSource, LoopMode, MaterialInput, MaterialRef, NodeId, NodeKind,
    PositionedGlyph, RectF, ResourceId, SceneBudget, SceneDelta, SceneDeltaBatch, SceneId,
    SceneNode, ShaderId, ShownLine, ShownTextMeta, SolidRun, SourceLocation, SpringSpec, StrokeCap,
    StrokeJoin, TileCacheHint, Transform3D, VectorPathCommand, VectorStroke, Vertex3D,
};
use seeddesk_ui::appearance::theme::motion::{
    Curve as ThemeCurve, Easing as ThemeEasing, SwitchStyle,
};
use seeddesk_ui::appearance::theme::{
    AccentPathCommand, BundleAccentFrame, BundleAssetKind, BundleMaterial, BundleMaterialRole,
    ThemeBundleSpec, EMBLEM_INSET_SHARE, EMBLEM_LEAST_INSET, EMBLEM_PLINTH_SHARE, EMBLEM_SHARE,
    EMBLEM_SIDES,
};
use std::collections::BTreeSet;

pub(super) const VISIBLE_SCENE_ID: SceneId = SceneId(1);
/// Retained scene identifier for the privacy-filtered capture composition.
pub(super) const CAPTURE_SCENE_ID: SceneId = SceneId(2);

pub(super) const PARTICLES_MATERIAL_URI: &str = "seeddesk:particles";

// Fixed structural group NodeIds so layer containers never churn across frames.
const ROOT_ID: NodeId = NodeId(1);
pub(super) const GROUP_LIVING_BACKGROUND: NodeId = NodeId(DESKTOP_BACKGROUND_LAYER_NODE);
const GROUP_BACKGROUND_GRID: NodeId = NodeId(3);
const GROUP_WINDOWS_MOTION: NodeId = NodeId(4);
pub(super) const GROUP_SHELL_CHROME: NodeId = NodeId(5);
const GROUP_SHELL_PRIMITIVES: NodeId = NodeId(6);
const GROUP_SHELL_PRESENTATIONS: NodeId = NodeId(7);
const GROUP_SHELL_TEXT: NodeId = NodeId(8);
pub(super) const GROUP_SHELL_CONTROLS: NodeId = NodeId(9);
pub(super) const GROUP_TITLE_BAR_LIVE: NodeId = NodeId(10);
pub(super) const GROUP_POINTER_FLAIR: NodeId = NodeId(11);
/// `ParticleLayer::Front` emitters: in front of the shell's art and live title
/// bars, behind the foreground, the pointer flair and the screen effect.
pub(super) const GROUP_PARTICLES: NodeId = NodeId(12);
pub(super) const GROUP_SCREEN_EFFECT: NodeId = NodeId(13);
/// Noninteractive generation foreground art (`appearance.foreground`): above
/// the shell's controls, live title bars and front particles, below pointer
/// flair and the screen effect. Shown only on the ordinary visible plane.
pub(super) const GROUP_FOREGROUND: NodeId = NodeId(14);
/// `ParticleLayer::Desktop` emitters: on the desktop, behind every window.
pub(super) const GROUP_PARTICLES_DESKTOP: NodeId = NodeId(15);
/// `ParticleLayer::Windows` emitters: in front of every window and the shell's
/// primitives, behind the shell's own art.
pub(super) const GROUP_PARTICLES_WINDOWS: NodeId = NodeId(16);
/// The marks of where a person types or answers: the On-screen Keyboard and
/// every dialog. They draw nothing, and are taken in before anything else, so
/// no scene is ever too full for them.
pub(super) const GROUP_PRIVATE_INPUT: NodeId = NodeId(17);
/// Hidden node carrying live material environment state `(day, rain, screen_post_still)` in its
/// translation so author `MaterialPass::uniforms[0..16]` stay 100% untouched. Matches
/// `seeddesk_render::pass3d::MATERIAL_ENV_NODE_ID`.
pub(super) const GROUP_MATERIAL_ENV: NodeId = NodeId(18);
const LAST_STRUCTURAL_ID: NodeId = GROUP_MATERIAL_ENV;

// Domain tags in the top byte of 64-bit deterministic NodeIds.
const TAG_BG_SOLID: u8 = 0x10;
const TAG_BG_RASTER: u8 = 0x11;
const TAG_SHELL_SOLID: u8 = 0x12;
const TAG_SHELL_RASTER: u8 = 0x13;
const TAG_SHAPED_BOX: u8 = 0x14;
const TAG_BACKDROP: u8 = 0x15;
const TAG_GLYPH_RUN: u8 = 0x16;
const TAG_CONTROL_ANCHOR: u8 = 0x17;
const TAG_SURFACE_MOTION: u8 = 0x19;
const TAG_WINDOW_MOTION: u8 = 0x1A;
const TAG_TITLE_SWEEP: u8 = 0x1C;
const TAG_TITLE_TRACE: u8 = 0x1D;
const TAG_FLAIR_RETICLE: u8 = 0x1E;
const TAG_FLAIR_TRAIL: u8 = 0x1F;
const TAG_FLAIR_BURST: u8 = 0x20;
const TAG_PARTICLE_PASS: u8 = 0x21;
const TAG_PRIMITIVE_CLIP: u8 = 0x24;
const TAG_FOREGROUND_SOLID: u8 = 0x25;
const TAG_BUNDLE_PASS: u8 = 0x26;
const TAG_BUNDLE_IMAGE: u8 = 0x27;
const TAG_BUNDLE_PATH: u8 = 0x28;
const TAG_BUNDLE_MESH: u8 = 0x29;

/// Max SolidRuns nodes per legacy SolidSceneElement list (up to MAX_SOLIDS_PER_NODE coalesced
/// solids each): exceeds any broker-accepted composition while staying under
/// SceneBudget::default().max_nodes (16,384).
const MAX_LEGACY_SOLID_NODES: usize = 8_192;
const MAX_GLYPH_RUN_NODES: usize = 2_048;
const MAX_RASTER_NODES: usize = 1_024;
/// Both retained trees have room for this many background placements,
/// even when several placements refer to the same image.
const MAX_BACKGROUND_RASTERS: usize = MAX_RASTER_NODES / 2;
const _: () = assert!(MAX_BACKGROUND_RASTERS <= MAX_RASTER_SCENE_ELEMENTS);
const MAX_CONTROL_ANCHOR_NODES: usize = 512;

/// Reserved flag bits cleared from built-in effect hashes, matching
/// `seeddesk-render`'s `effects::FLAG_BITS`.
const SHADER_FLAG_BITS: u64 = (1 << 63) | (1 << 62);

/// Every built-in effect the renderer registers, by the name a scene knows
/// it by (`seeddesk-render`'s `BuiltinEffect::ALL`). A bundle's ids skip
/// theirs, as the renderer's loader does.
const BUILTIN_EFFECT_NAMES: [&str; 2] = [PARTICLES_MATERIAL_URI, "seeddesk:window/deform"];

/// Built-in material ShaderId (64-bit FNV-1a hash of URI with both flag bits cleared, matching the
/// renderer).
#[must_use]
pub(super) fn material_shader_id(uri: &str) -> ShaderId {
    ShaderId((fnv1a_64(uri.as_bytes()) & !SHADER_FLAG_BITS).max(1))
}

/// The tag in the top 16 bits of a bundle material's [`ShaderId`]
/// (`seeddesk-render`'s `BUNDLE_SHADER_ID_TAG`).
const BUNDLE_SHADER_ID_TAG: u64 = 0x5EB5;
/// The tag in the top 16 bits of a bundle asset's [`ResourceId`]
/// (`seeddesk-render`'s `BUNDLE_RESOURCE_ID_TAG`).
const BUNDLE_RESOURCE_ID_TAG: u64 = 0x5EBA;
const BUNDLE_TAG_SHIFT: u32 = 48;
const BUNDLE_LOW_BITS: u64 = (1 << BUNDLE_TAG_SHIFT) - 1;

/// Derives a 64-bit id matching seeddesk-render's Theme Bundle loader (tag in top 16 bits, low 48
/// bits of SHA-256), salted past any built-in effect id after clearing flag bits.
fn derive_bundle_id(domain: &str, theme_name: &str, own_id: &str, tag: u64) -> u64 {
    let mut salt: u32 = 0;
    loop {
        let mut message = Vec::with_capacity(
            b"seeddesk-theme-bundle\0".len() + domain.len() + theme_name.len() + own_id.len() + 6,
        );
        message.extend_from_slice(b"seeddesk-theme-bundle\0");
        message.extend_from_slice(domain.as_bytes());
        message.push(0);
        message.extend_from_slice(theme_name.as_bytes());
        message.push(0);
        message.extend_from_slice(own_id.as_bytes());
        message.extend_from_slice(&salt.to_le_bytes());
        let digest = seeddesk_core::digest::sha256(&message);
        let mut low = [0u8; 8];
        low.copy_from_slice(&digest[..8]);
        let id = (tag << BUNDLE_TAG_SHIFT) | (u64::from_le_bytes(low) & BUNDLE_LOW_BITS);
        let named = id & !SHADER_FLAG_BITS;
        if !BUILTIN_EFFECT_NAMES
            .iter()
            .any(|name| fnv1a_64(name.as_bytes()) & !SHADER_FLAG_BITS == named)
        {
            return id;
        }
        salt = salt.wrapping_add(1);
    }
}

#[must_use]
pub(super) fn bundle_shader_id(theme_name: &str, material_id: &str) -> ShaderId {
    ShaderId(derive_bundle_id(
        "material",
        theme_name,
        material_id,
        BUNDLE_SHADER_ID_TAG,
    ))
}

#[must_use]
pub(super) fn bundle_resource_id(theme_name: &str, asset_id: &str) -> ResourceId {
    ResourceId(derive_bundle_id(
        "asset",
        theme_name,
        asset_id,
        BUNDLE_RESOURCE_ID_TAG,
    ))
}

// Independently cached segments; index is an ID while assembler visit order sets painter's order.
// Mixing segment index into bits 51..56 keeps NodeId spaces disjoint for isolated reuse and
// diffing.
const SEG_LIVING_BACKGROUND: usize = 0;
const SEG_BACKGROUND: usize = 1;
const SEG_WINDOWS: usize = 2;
const SEG_PRIMITIVES: usize = 3;
const SEG_CHROME: usize = 4;
// Segment 5 formerly duplicated in-place face animation above every control.
const SEG_PRESENTATIONS: usize = 6;
const SEG_TEXT: usize = 7;
const SEG_CONTROLS: usize = 8;
const SEG_TITLE_BAR_LIVE: usize = 9;
const SEG_FOREGROUND: usize = 10;
const SEG_POINTER_FLAIR: usize = 11;
const SEG_PARTICLES: usize = 12;
const SEG_SCREEN_EFFECT: usize = 13;
const SEG_PARTICLES_DESKTOP: usize = 14;
const SEG_PARTICLES_WINDOWS: usize = 15;
const SEG_PRIVATE_INPUT: usize = 16;
pub(super) const SEGMENT_COUNT: usize = 17;
const SEGMENT_BITS: u32 = 5;
const _: () = assert!(
    SEGMENT_COUNT <= 1 << SEGMENT_BITS,
    "every segment has an id space of its own"
);

/// Revisions remembered per slot so incremental diffs still start from the broker's held revision
/// after throwaway desktop compositions advance the slot unseen.
const RETAINED_HISTORY: usize = 4;

/// Leaf pushes keep this many node slots free for layer groups and the root.
const LAYER_RESERVE: usize = 32;

/// Multiplicative hasher for already well-mixed `NodeId`s and slot keys, so
/// per-composition id bookkeeping and per-segment diff maps stay cheap.
#[derive(Default)]
struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.write_u64(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type IdHashing = std::hash::BuildHasherDefault<IdHasher>;

/// What a segment was built from. A static segment is reused unchanged while
/// its inputs compare equal; a dynamic one is rebuilt every composition and
/// reused only when the rebuilt nodes equal the previous ones.
#[derive(Clone, Debug, PartialEq)]
enum SegmentKey {
    Dynamic,
    Background {
        high_contrast: bool,
        background_id: u64,
        primitives: Vec<ScenePrimitive>,
    },
    Primitives {
        high_contrast: bool,
        primitives: Vec<ScenePrimitive>,
        backdrops: Vec<SceneBackdrop>,
        veils: Vec<WindowVeil>,
    },
    /// Legacy solids and rasters, named by the composition identity the
    /// broker itself uses for them (`scene_id` / `capture_scene_id`).
    Chrome {
        boxes: Vec<SceneBox>,
        composition_id: u64,
        decorations: Vec<[u32; 2]>,
        windows: Vec<WindowChrome>,
    },
    Text {
        hash: u64,
    },
    /// The visible scene's foreground art, compared exactly: the protocol
    /// bounds it, and comparing is cheaper than hashing it.
    Foreground {
        solids: Vec<SolidSceneElement>,
    },
}

/// Borrowed form of [`SegmentKey`], compared without allocating.
enum SegmentInputs<'a> {
    Dynamic,
    Background {
        high_contrast: bool,
        background_id: u64,
        primitives: &'a [ScenePrimitive],
    },
    Primitives {
        high_contrast: bool,
        primitives: &'a [ScenePrimitive],
        backdrops: &'a [SceneBackdrop],
        veils: &'a [WindowVeil],
    },
    Chrome {
        boxes: &'a [SceneBox],
        composition_id: u64,
        decorations: &'a [[u32; 2]],
        windows: &'a [WindowChrome],
    },
    Text {
        hash: u64,
    },
    Foreground {
        solids: &'a [SolidSceneElement],
    },
}

impl SegmentInputs<'_> {
    fn is_dynamic(&self) -> bool {
        matches!(self, Self::Dynamic)
    }

    fn matches(&self, key: &SegmentKey) -> bool {
        match (self, key) {
            (
                Self::Background {
                    high_contrast,
                    background_id,
                    primitives,
                },
                SegmentKey::Background {
                    high_contrast: key_contrast,
                    background_id: key_id,
                    primitives: key_primitives,
                },
            ) => {
                high_contrast == key_contrast
                    && background_id == key_id
                    && *primitives == key_primitives.as_slice()
            }
            (
                Self::Primitives {
                    high_contrast,
                    primitives,
                    backdrops,
                    veils,
                },
                SegmentKey::Primitives {
                    high_contrast: key_contrast,
                    primitives: key_primitives,
                    backdrops: key_backdrops,
                    veils: key_veils,
                },
            ) => {
                high_contrast == key_contrast
                    && *veils == key_veils.as_slice()
                    && *primitives == key_primitives.as_slice()
                    && *backdrops == key_backdrops.as_slice()
            }
            (
                Self::Chrome {
                    boxes,
                    composition_id,
                    decorations,
                    windows,
                },
                SegmentKey::Chrome {
                    boxes: key_boxes,
                    composition_id: key_id,
                    decorations: key_decorations,
                    windows: key_windows,
                },
            ) => {
                composition_id == key_id
                    && *windows == key_windows.as_slice()
                    && *boxes == key_boxes.as_slice()
                    && *decorations == key_decorations.as_slice()
            }
            (Self::Text { hash }, SegmentKey::Text { hash: key_hash }) => hash == key_hash,
            (Self::Foreground { solids }, SegmentKey::Foreground { solids: key_solids }) => {
                *solids == key_solids.as_slice()
            }
            _ => false,
        }
    }

    fn to_key(&self) -> SegmentKey {
        match self {
            Self::Dynamic => SegmentKey::Dynamic,
            Self::Background {
                high_contrast,
                background_id,
                primitives,
            } => SegmentKey::Background {
                high_contrast: *high_contrast,
                background_id: *background_id,
                primitives: primitives.to_vec(),
            },
            Self::Primitives {
                high_contrast,
                primitives,
                backdrops,
                veils,
            } => SegmentKey::Primitives {
                veils: veils.to_vec(),
                high_contrast: *high_contrast,
                primitives: primitives.to_vec(),
                backdrops: backdrops.to_vec(),
            },
            Self::Chrome {
                boxes,
                composition_id,
                decorations,
                windows,
            } => SegmentKey::Chrome {
                windows: windows.to_vec(),
                boxes: boxes.to_vec(),
                composition_id: *composition_id,
                decorations: decorations.to_vec(),
            },
            Self::Text { hash } => SegmentKey::Text { hash: *hash },
            Self::Foreground { solids } => SegmentKey::Foreground {
                solids: solids.to_vec(),
            },
        }
    }
}

/// One segment's nodes in push order: every group follows its children, so
/// emitting them in order satisfies `SceneTree`'s child-existence invariant.
#[derive(Clone, Debug, PartialEq)]
struct Segment {
    key: SegmentKey,
    nodes: Vec<SceneNode>,
    /// The nodes its layer group lists as children.
    top: Vec<NodeId>,
    /// Nodes the scene already held before this segment was built.
    base_used: usize,
    /// A capacity check refused a push, so the output depends on `base_used`.
    truncated: bool,
    animated: bool,
}

impl Segment {
    /// Whether rebuilding at `base_used` would produce exactly these nodes.
    fn fits(&self, base_used: usize, max_nodes: usize) -> bool {
        if self.truncated {
            self.base_used == base_used
        } else {
            base_used + self.nodes.len() + LAYER_RESERVE < max_nodes
        }
    }
}

#[derive(Clone, Debug)]
struct BuiltScene {
    segments: [Option<Arc<Segment>>; SEGMENT_COUNT],
    layers: Vec<SceneNode>,
    root: SceneNode,
}

impl BuiltScene {
    fn same_as(&self, other: &Self) -> bool {
        self.segments
            .iter()
            .zip(other.segments.iter())
            .all(|pair| match pair {
                (Some(a), Some(b)) if Arc::ptr_eq(a, b) => true,
                (a, b) => segment_nodes(a) == segment_nodes(b),
            })
            && self.layers == other.layers
            && self.root == other.root
    }

    /// Sorted, deduplicated window IDs that have at least one `window_chrome_group` node in
    /// this retained scene, matching what `seeddesk-renderer::window_chrome` finds when carrying
    /// moving chrome.
    fn chrome_windows(&self) -> Vec<u64> {
        let mut windows = std::collections::BTreeSet::new();
        for segment in self.segments.iter().flatten() {
            for node in &segment.nodes {
                if let Some((window, _)) = window_chrome_of(node.id.0) {
                    windows.insert(window);
                }
            }
        }
        windows.into_iter().collect()
    }

    fn private_input_only(&self) -> Self {
        let mut kept = SceneAssembler::new(None);
        if let Some(segment) = &self.segments[SEG_PRIVATE_INPUT] {
            kept.used += segment.nodes.len();
            let children = segment.top.clone();
            kept.segments[SEG_PRIVATE_INPUT] = Some(Arc::clone(segment));
            kept.layer(
                GROUP_PRIVATE_INPUT,
                TileCacheHint::Auto,
                children,
                &[SEG_PRIVATE_INPUT],
            );
        }
        kept.finish(Transform3D::IDENTITY)
    }

    fn nodes(&self) -> impl Iterator<Item = &SceneNode> {
        self.segments
            .iter()
            .flatten()
            .flat_map(|segment| segment.nodes.iter())
            .chain(self.layers.iter())
            .chain(std::iter::once(&self.root))
    }

    fn len(&self) -> usize {
        self.segments
            .iter()
            .flatten()
            .map(|segment| segment.nodes.len())
            .sum::<usize>()
            + self.layers.len()
            + 1
    }

    /// Whether any visible node carries an active time-driven animation at
    /// `(now_ns, reduce_motion)`, agreeing with `SceneTree::evaluate`.
    fn has_active_animations(&self, now_ns: u64, reduce_motion: bool) -> bool {
        self.segments
            .iter()
            .flatten()
            .filter(|segment| segment.animated)
            .flat_map(|segment| segment.nodes.iter())
            .chain(self.layers.iter())
            .chain(std::iter::once(&self.root))
            .filter(|node| node.visible)
            .flat_map(|node| node.animations.iter())
            .any(|binding| track_is_active(&binding.track, now_ns, reduce_motion))
    }
}

fn segment_nodes(segment: &Option<Arc<Segment>>) -> &[SceneNode] {
    segment
        .as_deref()
        .map_or(&[], |segment| segment.nodes.as_slice())
}

#[derive(Clone, Debug)]
struct Emitted {
    plane: ScenePlane,
    has_active_animations: bool,
    payload: RetainedScenePayload,
    scene: Arc<BuiltScene>,
}

#[derive(Clone, Debug)]
struct RetainedSlot {
    scene_id: SceneId,
    /// Recently emitted revisions, most recent last.
    emitted: Vec<Emitted>,
    next_revision: u64,
}

/// Compares two retained scene payloads, short-circuiting the `delta_bytes`
/// comparison via `Arc::ptr_eq` so idle turns skip a multi-hundred-KiB memcmp
/// after a full reset.
fn payload_eq(a: &RetainedScenePayload, b: &RetainedScenePayload) -> bool {
    a.scene_id == b.scene_id
        && a.revision == b.revision
        && a.is_full_reset == b.is_full_reset
        && a.has_active_animations == b.has_active_animations
        && a.chrome_windows == b.chrome_windows
        && (Arc::ptr_eq(&a.delta_bytes, &b.delta_bytes) || a.delta_bytes == b.delta_bytes)
}

impl RetainedSlot {
    fn new(scene_id: SceneId) -> Self {
        Self {
            scene_id,
            emitted: Vec::new(),
            next_revision: 1,
        }
    }

    fn reset(&mut self) {
        self.emitted.clear();
    }

    /// The emitted revision the handed state carries: the scene the broker
    /// holds, and the only one an incremental delta may start from.
    fn base_index(
        &self,
        existing_on_state: Option<&RetainedScenePayload>,
        plane: ScenePlane,
    ) -> Option<usize> {
        let existing = existing_on_state?;
        self.emitted
            .iter()
            .rposition(|entry| entry.plane == plane && payload_eq(&entry.payload, existing))
    }

    fn cache_source(
        &self,
        existing_on_state: Option<&RetainedScenePayload>,
        plane: ScenePlane,
    ) -> Option<Arc<BuiltScene>> {
        self.base_index(existing_on_state, plane)
            .and_then(|index| self.emitted.get(index))
            .or_else(|| self.emitted.last())
            .map(|entry| Arc::clone(&entry.scene))
    }

    /// The payload to keep when the handed state already carries the latest
    /// revision and `scene` changes nothing: no revision, no encoding, and an
    /// identical `gpu_scene` that `DesktopChanges` leaves off the wire.
    fn unchanged(
        &self,
        existing_on_state: Option<&RetainedScenePayload>,
        plane: ScenePlane,
        scene: &BuiltScene,
        has_active_animations: bool,
    ) -> Option<RetainedScenePayload> {
        let latest = self.emitted.last()?;
        (existing_on_state.is_some_and(|existing| payload_eq(existing, &latest.payload))
            && latest.plane == plane
            && latest.has_active_animations == has_active_animations
            && latest.scene.same_as(scene))
        .then(|| latest.payload.clone())
    }

    fn update(
        &mut self,
        scene: BuiltScene,
        plane: ScenePlane,
        has_active_animations: bool,
        existing_on_state: Option<&RetainedScenePayload>,
    ) -> Option<RetainedScenePayload> {
        let base = self.base_index(existing_on_state, plane);
        if let Some(index) = base {
            let entry = &self.emitted[index];
            if entry.has_active_animations == has_active_animations && entry.scene.same_as(&scene) {
                // The broker already holds exactly this scene: keep its
                // payload and make it the latest revision again.
                let entry = self.emitted.remove(index);
                let payload = entry.payload.clone();
                self.emitted.push(entry);
                return Some(payload);
            }
        }

        let revision = self.next_revision.max(1);
        self.next_revision = revision.saturating_add(1);
        let scene_id_u32 = self.scene_id.0 as u32;
        let budget = SceneBudget::default();
        let encode = |batch: &SceneDeltaBatch| {
            encode_batch(batch, &budget)
                .ok()
                .filter(|bytes| !bytes.is_empty() && bytes.len() <= MAX_RETAINED_SCENE_DELTA_BYTES)
        };

        let incremental = base.and_then(|index| {
            encode(&diff_scenes(
                &self.emitted[index].scene,
                &scene,
                self.scene_id,
                revision,
            ))
        });
        let (scene, is_full_reset, has_active_animations, bytes) = match incremental {
            Some(bytes) => (scene, false, has_active_animations, bytes),
            None => match encode(&full_reset_batch(&scene, self.scene_id, revision)) {
                Some(bytes) => (scene, true, has_active_animations, bytes),
                None => {
                    // A scene that cannot be encoded within the limits is
                    // replaced by its private input's marks alone so the
                    // session never emits an invalid protocol payload.
                    let empty = scene.private_input_only();
                    let bytes = encode(&full_reset_batch(&empty, self.scene_id, revision))?;
                    (empty, true, false, bytes)
                }
            },
        };

        let chrome_windows = scene.chrome_windows();
        let payload = RetainedScenePayload {
            scene_id: scene_id_u32,
            revision,
            is_full_reset,
            has_active_animations,
            delta_bytes: Arc::from(bytes),
            chrome_windows,
        };
        if payload.validate().is_err() {
            return None;
        }
        self.emitted.push(Emitted {
            plane,
            has_active_animations,
            payload: payload.clone(),
            scene: Arc::new(scene),
        });
        if self.emitted.len() > RETAINED_HISTORY {
            self.emitted.remove(0);
        }
        Some(payload)
    }
}

#[derive(Clone, Debug)]
struct RetainedSession {
    visible: RetainedSlot,
    capture: RetainedSlot,
}

impl Default for RetainedSession {
    fn default() -> Self {
        Self {
            visible: RetainedSlot::new(VISIBLE_SCENE_ID),
            capture: RetainedSlot::new(CAPTURE_SCENE_ID),
        }
    }
}

/// Checkpoint for ProposalCheckpoint so WireRequest::DiscardAnswer restores the last broker-adopted
/// revision; shares the Arc<RetainedSession> lazily until a composition mutates it.
#[derive(Clone, Debug)]
pub(super) struct RetainedCheckpoint {
    session: Arc<RetainedSession>,
}

thread_local! {
    static RETAINED_SESSION: RefCell<Arc<RetainedSession>> =
        RefCell::new(Arc::new(RetainedSession::default()));
}

#[cfg(test)]
thread_local! {
    static STATIC_SEGMENT_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many static segments (background, primitives, legacy solids and
/// rasters, text, foreground) this thread has built rather than reused.
#[cfg(test)]
pub(super) fn static_segment_builds() -> u64 {
    STATIC_SEGMENT_BUILDS.with(std::cell::Cell::get)
}

/// Whether both retained scene channels already hold the exact latest emitted
/// payloads for `state` with no active retained animations.
pub(super) fn can_reuse_last_emitted(state: &DesktopState) -> bool {
    RETAINED_SESSION.with(|session| {
        let session = session.borrow();
        let matches =
            |slot: &RetainedSlot, existing: Option<&RetainedScenePayload>, plane: ScenePlane| {
                slot.emitted.last().is_some_and(|latest| {
                    !latest.has_active_animations
                        && latest.plane == plane
                        && existing.is_some_and(|existing| payload_eq(existing, &latest.payload))
                })
            };
        matches(
            &session.visible,
            state.appearance.gpu_scene.retained_scene.as_ref(),
            state.appearance.scene_plane,
        ) && matches(
            &session.capture,
            state.appearance.gpu_scene.capture_retained_scene.as_ref(),
            state.capture_scene_plane,
        )
    })
}

#[cfg(test)]
pub(super) fn checkpoint_is_current(checkpoint: &RetainedCheckpoint) -> bool {
    RETAINED_SESSION.with(|session| Arc::ptr_eq(&session.borrow(), &checkpoint.session))
}

#[cfg(test)]
pub(super) fn coalesced_solid_count(solids: &[SolidSceneElement]) -> usize {
    chrome_paint_order(solids, &[], &[], &[]).len()
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(super) enum PaintedChrome {
    Solid(RectF),
    Plate(RectF),
    Raster(String),
    /// The group of one window's chrome, by its id.
    Window(u64, Vec<PaintedChrome>),
}

#[cfg(test)]
pub(super) fn chrome_paint_order(
    solids: &[SolidSceneElement],
    rasters: &[RasterSceneElement],
    boxes: &[SceneBox],
    windows: &[WindowChrome],
) -> Vec<PaintedChrome> {
    fn painted(
        nodes: &[SceneNode],
        id: NodeId,
        rasters: &[RasterSceneElement],
    ) -> Vec<PaintedChrome> {
        let node = nodes
            .iter()
            .find(|node| node.id == id)
            .expect("emitted node exists");
        match &node.kind {
            NodeKind::SolidRuns { runs, .. } => runs
                .iter()
                .map(|run| PaintedChrome::Solid(run.rect))
                .collect(),
            NodeKind::SdfBox { bounds, .. } => vec![PaintedChrome::Plate(*bounds)],
            NodeKind::Image { resource_id, .. } => rasters
                .iter()
                .map(|raster| &raster.image.id)
                .find(|image| fnv1a_64(image.as_bytes()).max(1) == resource_id.0)
                .map(|image| PaintedChrome::Raster(image.clone()))
                .into_iter()
                .collect(),
            NodeKind::Group { children, .. } => vec![PaintedChrome::Window(
                id.0,
                children
                    .iter()
                    .flat_map(|child| painted(nodes, *child, rasters))
                    .collect(),
            )],
            other => panic!("unexpected chrome node {other:?}"),
        }
    }
    let mut builder = TreeBuilder::new(SEG_CHROME, 0, SceneBudget::default());
    let mut out = Vec::new();
    emit_chrome(
        &mut builder,
        solids,
        rasters,
        boxes,
        (&[], windows),
        &mut out,
    );
    out.iter()
        .flat_map(|id| painted(&builder.nodes, *id, rasters))
        .collect()
}

/// Resets retained scene state for a fresh generation or after `Restore`,
/// guaranteeing the next emitted payloads carry `is_full_reset: true`.
pub(super) fn reset_session() {
    RETAINED_SESSION.with(|session| {
        let mut session = session.borrow_mut();
        let session = Arc::make_mut(&mut session);
        session.visible.reset();
        session.capture.reset();
    });
}

pub(super) fn session_checkpoint() -> RetainedCheckpoint {
    RETAINED_SESSION.with(|session| RetainedCheckpoint {
        session: Arc::clone(&session.borrow()),
    })
}

pub(super) fn restore_session_checkpoint(checkpoint: RetainedCheckpoint) {
    RETAINED_SESSION.with(|session| {
        *session.borrow_mut() = checkpoint.session;
    });
}

/// Part of one window's chrome among the visible scene's shell art, by its
/// places in the front-to-back lists of solids, boxes, backdrops and rasters.
///
/// Its nodes go under a group of their own, whose id names the window
/// ([`window_chrome_group`]). A renderer that moves, fades or bends the window
/// finds its title bar, frame and ring there and takes them along.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct WindowChrome {
    pub(super) owner: ChromeOwner,
    pub(super) solids: std::ops::Range<usize>,
    pub(super) boxes: std::ops::Range<usize>,
    pub(super) backdrops: std::ops::Range<usize>,
    pub(super) rasters: Vec<usize>,
}

/// Whose chrome a run of the shell's art is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChromeOwner {
    /// `part` of a window's chrome ([`window_chrome_group`]).
    Window(u64, WindowChromePart),
    /// The panel bar of the output at this index ([`panel_bar_group`]), which a theme's chrome
    /// slot decorates at the bar's own depth.
    PanelBar(u32),
}

impl ChromeOwner {
    /// The group its nodes go under, if it can have one.
    pub(super) const fn group(self) -> Option<u64> {
        match self {
            Self::Window(window, part) => window_chrome_group(window, part),
            Self::PanelBar(output) => Some(panel_bar_group(output)),
        }
    }
}

/// The backdrops of `scene_backdrops` one window's chrome placed.
#[derive(Clone, Debug, PartialEq)]
struct WindowVeil {
    window: u64,
    backdrops: std::ops::Range<usize>,
}

fn window_veils(chrome: &[WindowChrome]) -> Vec<WindowVeil> {
    chrome
        .iter()
        .filter(|run| !run.backdrops.is_empty())
        .filter_map(|run| match run.owner {
            ChromeOwner::Window(window, _) => Some(WindowVeil {
                window,
                backdrops: run.backdrops.clone(),
            }),
            ChromeOwner::PanelBar(_) => None,
        })
        .collect()
}

/// [`emit_composed_scenes`] of a scene naming no window's chrome.
#[cfg(test)]
pub(super) fn emit_desktop_scenes(
    state: &mut DesktopState,
    scene_drawn: &[shown_text::Drawn],
    capture_drawn: &[shown_text::Drawn],
    background_drawn: &[shown_text::Drawn],
) {
    emit_composed_scenes(state, scene_drawn, capture_drawn, background_drawn, &[]);
}

/// Builds and diffs visible (SceneId(1)) and privacy-filtered capture (SceneId(2)) scenes into
/// state.appearance.gpu_scene, reusing unchanged static segments and leaving the session untouched
/// on no-ops.
pub(super) fn emit_composed_scenes(
    state: &mut DesktopState,
    scene_drawn: &[shown_text::Drawn],
    capture_drawn: &[shown_text::Drawn],
    background_drawn: &[shown_text::Drawn],
    window_chrome: &[WindowChrome],
) {
    let generation = generation_state(state);
    let locked = generation.locked() || state.appearance.lock_screen;
    let visible_plane = state.appearance.scene_plane;
    let capture_plane = state.capture_scene_plane;
    let exclusive = locked || visible_plane == ScenePlane::Exclusive;
    let capture_exclusive =
        locked || visible_plane == ScenePlane::Exclusive || capture_plane == ScenePlane::Exclusive;
    let has_credentials = generation.authentication.is_some();
    let high_contrast = seeddesk_ui::appearance::high_contrast();
    let screen_effects_on = seeddesk_ui::appearance::screen_effects();
    let reduced_motion = seeddesk_ui::appearance::reduced_motion();
    let on_battery = super::backgrounds::on_battery(state);

    let motion_snapshot = super::shell_motion::retained_motion_snapshot(state);
    let bends_snapshot = super::window_bend::retained_bends_snapshot();
    let title_sweep = super::title_bar_live::active_sweep_snapshot();
    let private_input = exclusive || has_credentials || shown_text::theme_effects_paused(state);
    // Built-in pointer flair pauses only on exclusive planes and credential
    // prompts; repository themes pause where a private surface reaches the
    // pointer.
    let flair_paused =
        exclusive || has_credentials || shown_text::theme_effects_paused_at(state, state.pointer);
    let pointer_flair = if flair_paused || high_contrast || !screen_effects_on {
        None
    } else {
        super::pointer_flair::retained_flair_snapshot(state)
    };
    let allow_particles = !exclusive
        && !has_credentials
        && !high_contrast
        && screen_effects_on
        && !reduced_motion
        && super::particles::particles_allowed();
    let theme = seeddesk_ui::appearance::theme::current();
    let theme_hint = active_theme_hint(&theme, high_contrast, reduced_motion);
    // Theme Bundle 2.0 applies to the ordinary desktop (visible and capture desktop layers):
    // excluded on Original, lock/exclusive planes, credential prompts, high contrast, and
    // screen_effects_off. Captures still omit PingPongSim trails and ScreenPost passes.
    let bundle = theme
        .bundle
        .as_ref()
        .filter(|bundle| {
            !exclusive
                && !has_credentials
                && !high_contrast
                && screen_effects_on
                && (!bundle.materials.is_empty() || bundle.accent.is_some())
        })
        .map(|bundle| ThemeBundleInputs {
            theme_name: &theme.name,
            bundle,
        });
    let shows_built_in_bg = super::backgrounds::shows_built_in(state);
    // Group panel-bar chrome only for themes whose WebAssembly module can decorate a panel-bar
    // chrome slot, and group per-window chrome whenever a theme either runs a module or defines
    // window motion (so the render daemon can carry SSD title bars with window transitions and
    // `effect_material` shaders without falling back to `ShellArtPresented`). Original has neither,
    // keeping its retained scene unchanged.
    let has_wasm_chrome = !exclusive
        && !has_credentials
        && !high_contrast
        && screen_effects_on
        && theme
            .bundle
            .as_ref()
            .is_some_and(|bundle| bundle.wasm.is_some());
    let has_window_chrome =
        !exclusive && !has_credentials && (has_wasm_chrome || theme.motion.has_window_motion());
    let filtered_chrome: Vec<WindowChrome>;
    let window_chrome: &[WindowChrome] = if has_wasm_chrome {
        window_chrome
    } else if has_window_chrome {
        filtered_chrome = window_chrome
            .iter()
            .filter(|entry| matches!(entry.owner, ChromeOwner::Window(..)))
            .cloned()
            .collect();
        &filtered_chrome
    } else {
        &[]
    };

    let now_ns = motion_snapshot.now_micros.saturating_mul(1_000);

    let session = RETAINED_SESSION.with(|session| Arc::clone(&session.borrow()));
    let visible_existing = state.appearance.gpu_scene.retained_scene.as_ref();
    let capture_existing = state.appearance.gpu_scene.capture_retained_scene.as_ref();

    let visible_previous = session
        .visible
        .cache_source(visible_existing, visible_plane);
    let visible_scene = build_visible_scene(
        state,
        VisibleBuildInputs {
            scene_drawn,
            background_drawn,
            locked,
            exclusive,
            private_input,
            high_contrast,
            reduced_motion,
            on_battery,
            allow_particles,
            motion: &motion_snapshot,
            bends: &bends_snapshot,
            title_sweep,
            pointer_flair: pointer_flair.as_ref(),
            shows_built_in_bg,
            bundle,
            window_chrome,
        },
        visible_previous.as_deref(),
    );
    let visible_active = visible_scene.has_active_animations(now_ns, reduced_motion);

    let capture_scene = if capture_exclusive {
        SceneAssembler::new(None).finish(Transform3D::IDENTITY)
    } else {
        let capture_previous = session
            .capture
            .cache_source(capture_existing, capture_plane);
        build_capture_scene(
            state,
            CaptureBuildInputs {
                capture_drawn,
                background_drawn,
                has_credentials,
                private_input,
                high_contrast,
                reduced_motion,
                on_battery,
                motion: &motion_snapshot,
                shows_built_in_bg,
                bundle,
            },
            capture_previous.as_deref(),
        )
    };
    let capture_active = capture_scene.has_active_animations(now_ns, reduced_motion);

    let unchanged = session
        .visible
        .unchanged(
            visible_existing,
            visible_plane,
            &visible_scene,
            visible_active,
        )
        .zip(session.capture.unchanged(
            capture_existing,
            capture_plane,
            &capture_scene,
            capture_active,
        ));
    drop(session);
    if unchanged.is_some() {
        // The handed state already carries both payloads; only the theme
        // hint may have changed (an accessibility override or theme switch
        // that draws the same nodes).
        if state.appearance.gpu_scene.theme_hint.as_ref() != Some(&theme_hint) {
            state.appearance.gpu_scene.theme_hint = Some(theme_hint);
        }
        return;
    }

    let (visible_payload, capture_payload) = RETAINED_SESSION.with(|session| {
        let mut session = session.borrow_mut();
        let session = Arc::make_mut(&mut session);
        let vis = session.visible.update(
            visible_scene,
            visible_plane,
            visible_active,
            visible_existing,
        );
        let cap = session.capture.update(
            capture_scene,
            capture_plane,
            capture_active,
            capture_existing,
        );
        (vis, cap)
    });

    state.appearance.gpu_scene.retained_scene = visible_payload;
    state.appearance.gpu_scene.capture_retained_scene = capture_payload;
    state.appearance.gpu_scene.theme_hint = Some(theme_hint);
}

/// Broker bundle-resolution hint (built-in name or asset-repo commit and preview flag) plus real
/// accessibility overrides; unlisted or unrepresentable repo themes fall back to Original (no
/// bundle) so the hint always validates.
pub(super) fn active_theme_hint(
    theme: &seeddesk_ui::appearance::theme::Theme,
    high_contrast: bool,
    reduce_motion: bool,
) -> ActiveThemeHint {
    let (commit, preview) = if theme.name.starts_with("repository:") {
        seeddesk_ui::appearance::theme::repository::available()
            .find(&theme.name)
            .map_or((None, false), |entry| {
                (entry.commit.clone(), entry.preview_owner.is_some())
            })
    } else {
        (None, false)
    };
    let event_sounds = seeddesk_ui::appearance::event_sounds();
    let hint = ActiveThemeHint {
        reference: theme.name.clone(),
        commit,
        preview,
        high_contrast,
        reduce_motion,
        event_sounds,
    };
    if hint.validate().is_ok() {
        hint
    } else {
        ActiveThemeHint {
            reference: seeddesk_ui::appearance::theme::ORIGINAL_NAME.to_owned(),
            commit: None,
            preview: false,
            high_contrast,
            reduce_motion,
            event_sounds,
        }
    }
}

struct VisibleBuildInputs<'a> {
    scene_drawn: &'a [shown_text::Drawn],
    background_drawn: &'a [shown_text::Drawn],
    locked: bool,
    exclusive: bool,
    private_input: bool,
    high_contrast: bool,
    reduced_motion: bool,
    on_battery: bool,
    allow_particles: bool,
    motion: &'a RetainedMotionSnapshot,
    bends: &'a [RetainedWindowBend],
    title_sweep: Option<TitleSweepSnapshot>,
    pointer_flair: Option<&'a RetainedPointerFlairSnapshot>,
    /// Whether some display shows the theme's own background rather than a
    /// picture or colour the person chose, which is drawn above the theme's
    /// desktop layer and would hide it.
    shows_built_in_bg: bool,
    bundle: Option<ThemeBundleInputs<'a>>,
    window_chrome: &'a [WindowChrome],
}

#[derive(Clone, Copy)]
struct ThemeBundleInputs<'a> {
    /// The name the renderer registered the bundle under (`Theme::name`).
    theme_name: &'a str,
    bundle: &'a ThemeBundleSpec,
}

struct CaptureBuildInputs<'a> {
    capture_drawn: &'a [shown_text::Drawn],
    background_drawn: &'a [shown_text::Drawn],
    has_credentials: bool,
    private_input: bool,
    high_contrast: bool,
    reduced_motion: bool,
    on_battery: bool,
    motion: &'a RetainedMotionSnapshot,
    shows_built_in_bg: bool,
    bundle: Option<ThemeBundleInputs<'a>>,
}

struct TreeBuilder {
    segment: usize,
    nodes: Vec<SceneNode>,
    seen_ids: std::collections::HashSet<NodeId, IdHashing>,
    slot_counts: std::collections::HashMap<(u8, u64), u32, IdHashing>,
    budget: SceneBudget,
    base_used: usize,
    truncated: bool,
}

struct GroupSpec {
    transform: Transform3D,
    clip: Option<ClipShape>,
    opacity: f32,
    tile_cache: TileCacheHint,
    children: Vec<NodeId>,
    animations: Vec<AnimationBinding>,
}

impl TreeBuilder {
    fn new(segment: usize, base_used: usize, budget: SceneBudget) -> Self {
        Self {
            segment,
            nodes: Vec::new(),
            seen_ids: std::collections::HashSet::default(),
            slot_counts: std::collections::HashMap::default(),
            budget,
            base_used,
            truncated: false,
        }
    }

    fn remaining_capacity(&self) -> usize {
        self.budget
            .max_nodes
            .saturating_sub(self.base_used + self.nodes.len())
    }

    fn alloc_id(&mut self, tag: u8, raw_key: u64) -> NodeId {
        let occurrence = self.slot_counts.entry((tag, raw_key)).or_insert(0);
        let occ = *occurrence;
        *occurrence = occurrence.saturating_add(1);
        let mut id = NodeId(mix_tagged_id(tag, self.segment, raw_key, occ));
        let mut salt = occ.saturating_add(1);
        while id.0 <= LAST_STRUCTURAL_ID.0 || !self.seen_ids.insert(id) {
            id = NodeId(mix_tagged_id(tag, self.segment, raw_key, salt));
            salt = salt.saturating_add(1);
        }
        id
    }

    fn push_leaf(&mut self, node: SceneNode) -> Option<NodeId> {
        if self.remaining_capacity() <= LAYER_RESERVE {
            self.truncated = true;
            return None;
        }
        node.validate(&self.budget).ok()?;
        let id = node.id;
        self.nodes.push(node);
        Some(id)
    }

    fn push_group(&mut self, id: NodeId, spec: GroupSpec) -> Option<NodeId> {
        if self.remaining_capacity() == 0 {
            self.truncated = true;
            return None;
        }
        let node = group_node(id, spec);
        node.validate(&self.budget).ok()?;
        self.nodes.push(node);
        Some(id)
    }

    fn into_segment(self, key: SegmentKey, top: Vec<NodeId>) -> Segment {
        let animated = self.nodes.iter().any(|node| !node.animations.is_empty());
        Segment {
            key,
            nodes: self.nodes,
            top,
            base_used: self.base_used,
            truncated: self.truncated,
            animated,
        }
    }
}

fn group_node(id: NodeId, spec: GroupSpec) -> SceneNode {
    let mut node = SceneNode::new(
        id,
        NodeKind::Group {
            transform: spec.transform,
            clip: spec.clip,
            opacity: spec.opacity.clamp(0.0, 1.0),
            tile_cache: spec.tile_cache,
            children: spec.children,
        },
    );
    node.animations = spec.animations;
    node
}

struct SceneAssembler<'p> {
    previous: Option<&'p BuiltScene>,
    segments: [Option<Arc<Segment>>; SEGMENT_COUNT],
    layers: Vec<SceneNode>,
    root_children: Vec<NodeId>,
    /// Nodes accepted so far, the root included.
    used: usize,
    budget: SceneBudget,
}

impl<'p> SceneAssembler<'p> {
    fn new(previous: Option<&'p BuiltScene>) -> Self {
        Self {
            previous,
            segments: std::array::from_fn(|_| None),
            layers: Vec::new(),
            root_children: Vec::new(),
            used: 1,
            budget: SceneBudget::default(),
        }
    }

    fn segment(
        &mut self,
        index: usize,
        inputs: SegmentInputs<'_>,
        build: impl FnOnce(&mut TreeBuilder, &mut Vec<NodeId>),
    ) -> Vec<NodeId> {
        let previous = self
            .previous
            .and_then(|scene| scene.segments[index].as_ref());
        let reusable = previous.filter(|segment| {
            !inputs.is_dynamic()
                && inputs.matches(&segment.key)
                && segment.fits(self.used, self.budget.max_nodes)
        });
        let segment = if let Some(segment) = reusable {
            Arc::clone(segment)
        } else {
            #[cfg(test)]
            if !inputs.is_dynamic() {
                STATIC_SEGMENT_BUILDS.with(|builds| builds.set(builds.get() + 1));
            }
            let mut builder = TreeBuilder::new(index, self.used, self.budget);
            let mut top = Vec::new();
            build(&mut builder, &mut top);
            let fresh = builder.into_segment(inputs.to_key(), top);
            match previous {
                Some(previous) if **previous == fresh => Arc::clone(previous),
                _ => Arc::new(fresh),
            }
        };
        self.used += segment.nodes.len();
        let top = segment.top.clone();
        self.segments[index] = Some(segment);
        top
    }

    /// Adds layer group id over children or drops owner segments if empty or out of budget; empty
    /// segments stay cached so the next composition reuses them instead of rebuilding.
    fn layer(
        &mut self,
        id: NodeId,
        tile_cache: TileCacheHint,
        children: Vec<NodeId>,
        owners: &[usize],
    ) {
        if children.is_empty() || self.used >= self.budget.max_nodes {
            for &owner in owners {
                if self.segments[owner]
                    .as_ref()
                    .is_some_and(|segment| !segment.nodes.is_empty())
                {
                    if let Some(segment) = self.segments[owner].take() {
                        self.used -= segment.nodes.len();
                    }
                }
            }
            return;
        }
        self.used += 1;
        self.layers.push(group_node(
            id,
            GroupSpec {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache,
                children,
                animations: Vec::new(),
            },
        ));
        self.root_children.push(id);
    }

    /// The marks of where a person types or answers: while one shows, the
    /// renderer keeps an external theme's overlay and module away from it.
    fn private_input(
        &mut self,
        state: &DesktopState,
        drawn: &[shown_text::Drawn],
        is_capture: bool,
    ) {
        let children = self.segment(SEG_PRIVATE_INPUT, SegmentInputs::Dynamic, |b, out| {
            emit_private_input_marks(b, state, drawn, is_capture, out);
        });
        self.layer(
            GROUP_PRIVATE_INPUT,
            TileCacheHint::Auto,
            children,
            &[SEG_PRIVATE_INPUT],
        );
    }

    /// Emits a hidden empty group (`GROUP_MATERIAL_ENV`) whose translation carries
    /// `(day, rain, screen_post_still)` for the renderer's `mp.env` and battery-still policy
    /// without clobbering any author `MaterialPass::uniforms[0..16]` slot.
    fn material_env(
        &mut self,
        state: &DesktopState,
        bundle: ThemeBundleInputs<'_>,
        screen_post_still: bool,
    ) {
        if self.used >= self.budget.max_nodes {
            return;
        }
        let has_living_bg = bundle
            .bundle
            .materials
            .iter()
            .any(|m| m.role == BundleMaterialRole::LivingBackground);
        let has_rain_bg = bundle
            .bundle
            .materials
            .iter()
            .any(|m| m.role == BundleMaterialRole::LivingBackground && m.uses_rain);
        let day = if has_living_bg {
            super::backgrounds::day_of(generation_state(state).clock)
        } else {
            0.5
        };
        let rain = has_rain_bg && raining_now();
        self.used += 1;
        let mut node = group_node(
            GROUP_MATERIAL_ENV,
            GroupSpec {
                transform: Transform3D::translation(
                    day.clamp(0.0, 1.0),
                    if rain { 1.0 } else { 0.0 },
                    if screen_post_still { 1.0 } else { 0.0 },
                ),
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children: Vec::new(),
                animations: Vec::new(),
            },
        );
        node.visible = false;
        self.layers.push(node);
        self.root_children.push(GROUP_MATERIAL_ENV);
    }

    fn finish(self, root_transform: Transform3D) -> BuiltScene {
        let transform = if root_transform.is_finite() {
            root_transform
        } else {
            Transform3D::IDENTITY
        };
        BuiltScene {
            segments: self.segments,
            layers: self.layers,
            root: group_node(
                ROOT_ID,
                GroupSpec {
                    transform,
                    clip: None,
                    opacity: 1.0,
                    tile_cache: TileCacheHint::Auto,
                    children: self.root_children,
                    animations: Vec::new(),
                },
            ),
        }
    }
}

/// Exact identity of the copyable text a text segment shows: everything
/// `emit_glyph_runs` reads from each line, and the colour it is drawn in.
fn text_segment_hash(text_rgba: [u8; 4], sources: &[&[shown_text::Drawn]]) -> u64 {
    let mut hash = fnv1a_64(&text_rgba);
    for (index, drawn) in sources.iter().enumerate() {
        hash = combine_hash(hash, 0x7465_7874_0000_0000 | index as u64);
        for (_, line) in shown_text::drawn_lines(drawn) {
            let mut line_hash = fnv1a_64(line.text.as_bytes());
            line_hash = combine_hash(
                line_hash,
                line.whole
                    .as_deref()
                    .map_or(0, |whole| fnv1a_64(whole.as_bytes())),
            );
            for area in [line.bounds(), line.extent()] {
                line_hash =
                    combine_hash(line_hash, area_key(area.x, area.y, area.width, area.height));
            }
            for value in [
                line.left,
                line.baseline,
                line.scale,
                line.layout.ascent,
                line.layout.descent,
            ] {
                line_hash = combine_hash(line_hash, u64::from(value.to_bits()));
            }
            for glyph in &line.layout.glyphs {
                line_hash = combine_hash(line_hash, glyph.face.0);
                line_hash = combine_hash(
                    line_hash,
                    (u64::from(glyph.glyph) << 32) | u64::from(glyph.x.to_bits()),
                );
                line_hash = combine_hash(
                    line_hash,
                    (u64::from(glyph.y.to_bits()) << 32) | u64::from(glyph.advance.to_bits()),
                );
            }
            hash = combine_hash(hash, line_hash);
        }
    }
    hash
}

fn build_visible_scene(
    state: &DesktopState,
    inputs: VisibleBuildInputs<'_>,
    previous: Option<&BuiltScene>,
) -> BuiltScene {
    let mut a = SceneAssembler::new(previous);
    let gpu = &state.appearance.gpu_scene;
    let desktop_rect = desktop_bounds(&state.outputs);

    // Ahead of everything, so whatever else the desktop shows leaves room for
    // it. It draws nothing.
    if !inputs.locked {
        a.private_input(state, inputs.scene_drawn, false);
    }

    // 1. Living background + desktop bundle materials/accents behind all art and windows; bundle is
    //    omitted when !shows_built_in_bg (and accents per-display) because user wallpaper/colour
    //    draws above and hides it, and omitted under private_input so the renderer can keep a
    //    library wallpaper under protected plates without bundle simulations/emblems disqualifying it.
    let desktop_bundle = inputs
        .bundle
        .filter(|_| inputs.shows_built_in_bg && !inputs.private_input);
    emit_living_background_layer(
        &mut a,
        state,
        desktop_rect,
        LivingBackgroundLayerInputs {
            desktop_bundle,
            reduced_motion: inputs.reduced_motion,
            include_ping_pong: true,
            keep_clock_alive: true,
        },
    );

    if !inputs.locked {
        let children = a.segment(
            SEG_BACKGROUND,
            SegmentInputs::Background {
                high_contrast: inputs.high_contrast,
                background_id: state.background_id,
                primitives: &gpu.background,
            },
            |b, out| emit_background(b, state, inputs.high_contrast, out),
        );
        a.layer(
            GROUP_BACKGROUND_GRID,
            TileCacheHint::Cache,
            children,
            &[SEG_BACKGROUND],
        );
    }

    particle_layer(
        &mut a,
        &inputs,
        &gpu.particles,
        desktop_rect,
        (SEG_PARTICLES_DESKTOP, GROUP_PARTICLES_DESKTOP),
        ParticleLayer::Desktop,
    );

    if !inputs.exclusive {
        let children = a.segment(SEG_WINDOWS, SegmentInputs::Dynamic, |b, out| {
            emit_window_motion_nodes(
                b,
                state,
                inputs.motion,
                inputs.bends,
                inputs.reduced_motion,
                out,
            );
        });
        a.layer(
            GROUP_WINDOWS_MOTION,
            TileCacheHint::Dynamic,
            children,
            &[SEG_WINDOWS],
        );
    }

    {
        let veils = window_veils(inputs.window_chrome);
        let children = a.segment(
            SEG_PRIMITIVES,
            SegmentInputs::Primitives {
                high_contrast: inputs.high_contrast,
                primitives: &gpu.scene,
                backdrops: &gpu.scene_backdrops,
                veils: &veils,
            },
            |b, out| {
                emit_shell_primitives(
                    b,
                    (&gpu.scene, &gpu.scene_backdrops, &veils),
                    inputs.high_contrast,
                    out,
                );
            },
        );
        a.layer(
            GROUP_SHELL_PRIMITIVES,
            TileCacheHint::Auto,
            children,
            &[SEG_PRIMITIVES],
        );
    }

    // 4b. `ParticleLayer::Windows` emitters, in front of every window and the
    //     shell's primitives, behind the shell's own art — where the broker
    //     splices them, in front of the primitives it inserts at that spot.
    particle_layer(
        &mut a,
        &inputs,
        &gpu.particles,
        desktop_rect,
        (SEG_PARTICLES_WINDOWS, GROUP_PARTICLES_WINDOWS),
        ParticleLayer::Windows,
    );

    {
        let children = a.segment(
            SEG_CHROME,
            SegmentInputs::Chrome {
                boxes: &gpu.scene_boxes,
                composition_id: state.scene_id,
                decorations: &gpu.scene_decorations,
                windows: inputs.window_chrome,
            },
            |b, out| {
                emit_chrome(
                    b,
                    &state.scene,
                    &state.scene_rasters,
                    &gpu.scene_boxes,
                    (&gpu.scene_decorations, inputs.window_chrome),
                    out,
                )
            },
        );
        // Faces already ease inside their real controls via settle_shell_face.
        // A second absolute rectangle would cover labels and scale around (0, 0).
        a.layer(
            GROUP_SHELL_CHROME,
            TileCacheHint::Cache,
            children,
            &[SEG_CHROME],
        );
    }

    if !inputs.motion.surfaces.is_empty() || !gpu.scene_presentations.is_empty() {
        let children = a.segment(SEG_PRESENTATIONS, SegmentInputs::Dynamic, |b, out| {
            emit_surface_motion_nodes(
                b,
                &inputs.motion.surfaces,
                &gpu.scene_presentations,
                inputs.reduced_motion,
                out,
            );
        });
        a.layer(
            GROUP_SHELL_PRESENTATIONS,
            TileCacheHint::Dynamic,
            children,
            &[SEG_PRESENTATIONS],
        );
    }

    if !inputs.locked {
        let rgba = text_rgba();
        let children = a.segment(
            SEG_TEXT,
            SegmentInputs::Text {
                hash: text_segment_hash(rgba, &[inputs.background_drawn, inputs.scene_drawn]),
            },
            |b, out| emit_text(b, rgba, inputs.background_drawn, inputs.scene_drawn, out),
        );
        a.layer(
            GROUP_SHELL_TEXT,
            TileCacheHint::Cache,
            children,
            &[SEG_TEXT],
        );
    }

    {
        let children = a.segment(SEG_CONTROLS, SegmentInputs::Dynamic, |b, out| {
            emit_control_anchors(b, state, false, inputs.locked, out);
        });
        a.layer(
            GROUP_SHELL_CONTROLS,
            TileCacheHint::Auto,
            children,
            &[SEG_CONTROLS],
        );
    }

    if !inputs.private_input && !inputs.high_contrast {
        let children = a.segment(SEG_TITLE_BAR_LIVE, SegmentInputs::Dynamic, |b, out| {
            emit_title_bar_live_nodes(b, state, inputs.title_sweep, inputs.reduced_motion, out);
        });
        a.layer(
            GROUP_TITLE_BAR_LIVE,
            TileCacheHint::Dynamic,
            children,
            &[SEG_TITLE_BAR_LIVE],
        );
    }

    // 9b. `ParticleLayer::Front` emitters, in front of the shell's art and
    //     behind the foreground, pointer flair and screen effect, as the
    //     broker stands them behind only the pointer and the foreground.
    particle_layer(
        &mut a,
        &inputs,
        &gpu.particles,
        desktop_rect,
        (SEG_PARTICLES, GROUP_PARTICLES),
        ParticleLayer::Front,
    );

    // Generation foreground art (other people's pointers/annotations): sits above all shell layers
    // and below pointer flair. Like the broker, never emitted on the exclusive plane or in the
    // capture scene.
    if !inputs.exclusive {
        let foreground = &state.appearance.foreground;
        let children = a.segment(
            SEG_FOREGROUND,
            SegmentInputs::Foreground { solids: foreground },
            |b, out| {
                emit_layered(
                    b,
                    (foreground, &[]),
                    &[],
                    (&[], &[]),
                    (TAG_FOREGROUND_SOLID, TAG_SHELL_RASTER),
                    (MAX_LEGACY_SOLID_NODES / 4, 0),
                    out,
                );
            },
        );
        a.layer(
            GROUP_FOREGROUND,
            TileCacheHint::Auto,
            children,
            &[SEG_FOREGROUND],
        );
    }

    let overlay = &state.appearance.decorative_overlay;
    if !inputs.exclusive && (inputs.pointer_flair.is_some() || !overlay.is_empty()) {
        let children = a.segment(SEG_POINTER_FLAIR, SegmentInputs::Dynamic, |b, out| {
            if !overlay.is_empty() {
                let all_decorative = [[0_u32, overlay.elements.len().saturating_add(1) as u32]];
                emit_layered(
                    b,
                    (&overlay.elements, &[]),
                    &overlay.boxes,
                    (&all_decorative, &[]),
                    (DESKTOP_DECORATION_TAG, TAG_SHELL_RASTER),
                    (MAX_LEGACY_SOLID_NODES / 4, 0),
                    out,
                );
            }
            if let Some(flair) = inputs.pointer_flair {
                emit_pointer_flair_nodes(b, flair, inputs.reduced_motion, out);
            }
        });
        a.layer(
            GROUP_POINTER_FLAIR,
            TileCacheHint::Dynamic,
            children,
            &[SEG_POINTER_FLAIR],
        );
    }

    if let Some(bundle) = inputs.bundle.filter(|_| !desktop_rect.is_empty()) {
        let children = a.segment(SEG_SCREEN_EFFECT, SegmentInputs::Dynamic, |b, out| {
            emit_bundle_screen_posts(
                b,
                state,
                bundle,
                inputs.reduced_motion || inputs.on_battery,
                out,
            );
        });
        a.layer(
            GROUP_SCREEN_EFFECT,
            TileCacheHint::Dynamic,
            children,
            &[SEG_SCREEN_EFFECT],
        );
        a.material_env(state, bundle, inputs.reduced_motion || inputs.on_battery);
    }

    // Visible scene carries magnification transform when active (capture NEVER does).
    a.finish(magnification_transform(state))
}

struct LivingBackgroundLayerInputs<'a> {
    desktop_bundle: Option<ThemeBundleInputs<'a>>,
    reduced_motion: bool,
    include_ping_pong: bool,
    keep_clock_alive: bool,
}

fn emit_living_background_layer(
    a: &mut SceneAssembler<'_>,
    state: &DesktopState,
    desktop_rect: RectF,
    inputs: LivingBackgroundLayerInputs<'_>,
) {
    let Some(bundle) = inputs.desktop_bundle.filter(|_| !desktop_rect.is_empty()) else {
        return;
    };
    let children = a.segment(SEG_LIVING_BACKGROUND, SegmentInputs::Dynamic, |b, out| {
        emit_bundle_living_backgrounds(
            b,
            state,
            bundle,
            inputs.reduced_motion,
            inputs.keep_clock_alive,
            out,
        );
        emit_bundle_surface_materials(
            b,
            bundle,
            desktop_rect,
            inputs.reduced_motion,
            inputs.include_ping_pong,
            inputs.keep_clock_alive,
            out,
        );
        emit_bundle_accents(
            b,
            bundle,
            &state.outputs,
            |index| super::backgrounds::output_shows_built_in(state, index),
            inputs.reduced_motion,
            out,
        );
    });
    a.layer(
        GROUP_LIVING_BACKGROUND,
        TileCacheHint::Dynamic,
        children,
        &[SEG_LIVING_BACKGROUND],
    );
}

/// What a bundle pass of `material` reads: the simulation it declares in `read_ping_pong_id`
/// first, as `input0`, then what its role reads of its own.
fn bundle_pass_inputs(material: &BundleMaterial, own: Vec<MaterialInput>) -> Vec<MaterialInput> {
    match material.read_ping_pong_id {
        Some(id) => std::iter::once(MaterialInput::PingPong(id))
            .chain(own)
            .collect(),
        None => own,
    }
}

/// Emits each `LivingBackground` bundle material per non-mirrored display showing the built-in
/// background, preserving all 16 author `uniforms` intact (the engine feeds `mp.base_color` from
/// `background_rgba`, `mp.env` from `GROUP_MATERIAL_ENV`, and `mp.pointer` directly).
fn emit_bundle_living_backgrounds(
    b: &mut TreeBuilder,
    state: &DesktopState,
    bundle: ThemeBundleInputs<'_>,
    reduced_motion: bool,
    keep_clock_alive: bool,
    out: &mut Vec<NodeId>,
) {
    for material in &bundle.bundle.materials {
        if material.role != BundleMaterialRole::LivingBackground
            || (reduced_motion && !material.kept_under_reduce_motion)
        {
            continue;
        }
        let shader_id = bundle_shader_id(bundle.theme_name, &material.id);
        let raining = material.uses_rain && raining_now();
        let timed = material.uses_clock || raining;
        for (index, rect) in state.outputs.iter().copied().enumerate() {
            if state
                .displays
                .get(index)
                .is_some_and(|d| d.mirror_of.is_some())
                || !super::backgrounds::output_shows_built_in(state, index)
                || rect.width <= 0
                || rect.height <= 0
            {
                continue;
            }
            let id = b.alloc_id(TAG_BUNDLE_PASS, combine_hash(shader_id.0, index as u64));
            let mut node = SceneNode::new(
                id,
                NodeKind::MaterialPass {
                    bounds: logical_rect_to_rect_f(rect),
                    shader_id,
                    uniforms: material.uniforms,
                    inputs: bundle_pass_inputs(material, Vec::new()),
                    ping_pong_id: None,
                    quality_cost: material.quality_cost,
                },
            );
            if timed && keep_clock_alive && !reduced_motion {
                keep_drawing_with_the_clock(&mut node, 15);
            }
            if material.uses_pointer
                && !reduced_motion
                && !bundle.theme_name.starts_with("repository:")
            {
                keep_drawing_with_the_pointer(&mut node);
            }
            out.extend(b.push_leaf(node));
        }
    }
}

/// Emits `SurfaceMaterial` and `PingPongSim` bundle passes in declaration order; under Reduce
/// motion, non-persistent materials are omitted and the rest are drawn still. Captures omit
/// `PingPongSim` pointer trails and skip clock keep-alive bindings while still evaluating timed
/// shaders at capture time.
#[allow(clippy::too_many_arguments)]
fn emit_bundle_surface_materials(
    b: &mut TreeBuilder,
    bundle: ThemeBundleInputs<'_>,
    bounds: RectF,
    reduced_motion: bool,
    include_ping_pong: bool,
    keep_clock_alive: bool,
    out: &mut Vec<NodeId>,
) {
    for material in &bundle.bundle.materials {
        let is_surface = material.role == BundleMaterialRole::SurfaceMaterial;
        let is_ping_pong = material.role == BundleMaterialRole::PingPongSim;
        if (!is_surface && !is_ping_pong)
            || (!include_ping_pong && is_ping_pong)
            || (reduced_motion && !material.kept_under_reduce_motion)
        {
            continue;
        }
        let shader_id = bundle_shader_id(bundle.theme_name, &material.id);
        let (inputs, ping_pong_id) = if is_ping_pong {
            (
                material
                    .ping_pong_id
                    .map_or_else(Vec::new, |id| vec![MaterialInput::PingPong(id)]),
                material.ping_pong_id,
            )
        } else {
            (
                bundle_pass_inputs(material, vec![MaterialInput::Backdrop]),
                None,
            )
        };
        let id = b.alloc_id(TAG_BUNDLE_PASS, shader_id.0);
        let mut node = SceneNode::new(
            id,
            NodeKind::MaterialPass {
                bounds,
                shader_id,
                uniforms: material.uniforms,
                inputs,
                ping_pong_id,
                quality_cost: material.quality_cost,
            },
        );
        let timed = material.uses_clock || is_ping_pong;
        if timed && keep_clock_alive && !reduced_motion {
            keep_drawing_with_the_clock(&mut node, 15);
        }
        if material.uses_pointer && !reduced_motion && !bundle.theme_name.starts_with("repository:")
        {
            keep_drawing_with_the_pointer(&mut node);
        }
        out.extend(b.push_leaf(node));
    }
}

/// Whether a `ScreenPost` bundle overlay must be suppressed on `rect`.
/// Built-in themes only pause on exclusive/auth planes (already filtered out of
/// `inputs.bundle`); repository themes pause everywhere for shell dialogs,
/// notices, warnings, and unplaced private surfaces, and only on displays
/// reached by a placed client card or private field.
fn screen_post_paused_on_output(state: &DesktopState, rect: Rect) -> bool {
    if !shown_text::theme_effects_paused(state) {
        return false;
    }
    if shown_text::client_private_areas(state).is_some_and(|areas| !areas.is_empty()) {
        let center = Point {
            x: f64::from(rect.x + rect.width / 2),
            y: f64::from(rect.y + rect.height / 2),
        };
        shown_text::theme_effects_paused_at(state, center)
    } else {
        true
    }
}

/// Emits `ScreenPost` bundle passes per non-mirrored output so overlays (vignettes, arches,
/// scanlines) frame each monitor in its own coordinates. Pure overlays omit `Backdrop` unless
/// `reads_screen` is declared; under Reduce motion or on battery (`still`), non-persistent passes
/// are omitted and clock/pointer bindings are withheld.
fn emit_bundle_screen_posts(
    b: &mut TreeBuilder,
    state: &DesktopState,
    bundle: ThemeBundleInputs<'_>,
    still: bool,
    out: &mut Vec<NodeId>,
) {
    for material in &bundle.bundle.materials {
        if material.role != BundleMaterialRole::ScreenPost
            || (still && !material.kept_under_reduce_motion)
        {
            continue;
        }
        let shader_id = bundle_shader_id(bundle.theme_name, &material.id);
        let inputs = bundle_pass_inputs(
            material,
            if material.reads_screen {
                vec![MaterialInput::Backdrop]
            } else {
                Vec::new()
            },
        );
        for (index, rect) in state.outputs.iter().copied().enumerate() {
            if state
                .displays
                .get(index)
                .is_some_and(|d| d.mirror_of.is_some())
                || rect.width <= 0
                || rect.height <= 0
                || screen_post_paused_on_output(state, rect)
            {
                continue;
            }
            let id = b.alloc_id(TAG_BUNDLE_PASS, combine_hash(shader_id.0, index as u64));
            let mut node = SceneNode::new(
                id,
                NodeKind::MaterialPass {
                    bounds: logical_rect_to_rect_f(rect),
                    shader_id,
                    uniforms: material.uniforms,
                    inputs: inputs.clone(),
                    ping_pong_id: None,
                    quality_cost: material.quality_cost,
                },
            );
            if material.uses_clock && !still {
                keep_drawing_with_the_clock(&mut node, 15);
            }
            if material.uses_pointer && !still && !bundle.theme_name.starts_with("repository:") {
                keep_drawing_with_the_pointer(&mut node);
            }
            out.extend(b.push_leaf(node));
        }
    }
}

/// Holds uniform slots 13 and 14 at their authored values via pointer bindings purely to signal
/// pointer liveness while the renderer supplies `mp.pointer` directly, never overwriting author
/// `params[0..16]`.
fn keep_drawing_with_the_pointer(node: &mut SceneNode) {
    let values = match &node.kind {
        NodeKind::MaterialPass { uniforms, .. } => [uniforms[13], uniforms[14]],
        _ => [0.0, 0.0],
    };
    for ((slot, source), value) in [
        (13, seeddesk_scene::LiveSource::PointerX),
        (14, seeddesk_scene::LiveSource::PointerY),
    ]
    .into_iter()
    .zip(values)
    {
        node.animations.push(AnimationBinding {
            property: AnimatableProperty::Uniform(slot),
            track: AnimationTrack::Live {
                source,
                scale: 0.0,
                bias: value,
                min: None,
                max: None,
            },
        });
    }
}

/// The emblem's square in the lower-right corner of `output`, inset well
/// clear of the screen's edges, the top bar and the desktop's icon grid, or
/// nothing on an output too small to hold it quietly.
fn emblem_rect(output: RectF) -> Option<RectF> {
    let side =
        (output.width.min(output.height) * EMBLEM_SHARE).clamp(EMBLEM_SIDES[0], EMBLEM_SIDES[1]);
    let inset = (side * EMBLEM_INSET_SHARE).max(EMBLEM_LEAST_INSET);
    if output.width < side * 6.0 || output.height < side * 4.0 {
        return None;
    }
    Some(RectF::new(
        output.x + output.width - inset - side,
        output.y + output.height - inset - side,
        side,
        side,
    ))
}

thread_local! {
    /// Caches the most recently parsed normalized SVG accent frame path so steady-state
    /// frames scale pre-parsed commands without reparsing the path string every frame.
    static ACCENT_FRAME_PATH_CACHE: RefCell<Option<(String, Vec<AccentPathCommand>)>> =
        const { RefCell::new(None) };
}

fn with_cached_accent_frame_commands<R>(
    frame_spec: &BundleAccentFrame,
    f: impl FnOnce(&[AccentPathCommand]) -> R,
) -> Option<R> {
    ACCENT_FRAME_PATH_CACHE.with(|cache| {
        let mut slot = cache.borrow_mut();
        let matches = slot
            .as_ref()
            .is_some_and(|(cached_path, _)| cached_path.as_str() == frame_spec.path.as_str());
        if !matches {
            let parsed = frame_spec.parse_commands().ok()?;
            *slot = Some((frame_spec.path.clone(), parsed));
        }
        let (_, commands) = slot.as_ref()?;
        Some(f(commands))
    })
}

/// Emits the declarative lower-right desktop accent from `ThemeBundleSpec::accent`
/// (optional 2.5D plinth, optional SVG emblem, optional vector frame) on every
/// output where `shows_built_in` is true.
fn emit_bundle_accents(
    b: &mut TreeBuilder,
    bundle: ThemeBundleInputs<'_>,
    outputs: &[Rect],
    shows_built_in: impl Fn(usize) -> bool,
    reduced_motion: bool,
    out: &mut Vec<NodeId>,
) {
    let Some(accent) = bundle.bundle.accent.as_ref() else {
        return;
    };
    let emblem = match accent.emblem_asset.as_deref() {
        Some(id) => bundle
            .bundle
            .assets
            .iter()
            .find(|asset| asset.id == id && asset.kind == BundleAssetKind::Svg)
            .map(|asset| bundle_resource_id(bundle.theme_name, &asset.id)),
        None => bundle
            .bundle
            .assets
            .iter()
            .find(|asset| asset.kind == BundleAssetKind::Svg)
            .map(|asset| bundle_resource_id(bundle.theme_name, &asset.id)),
    };
    let has_valid_frame = accent
        .frame
        .as_ref()
        .is_some_and(|frame_spec| with_cached_accent_frame_commands(frame_spec, |_| ()).is_some());
    if emblem.is_none() && accent.plinth.is_none() && !has_valid_frame {
        return;
    }
    for (_, output) in outputs
        .iter()
        .copied()
        .enumerate()
        .filter(|(index, _)| shows_built_in(*index))
    {
        let Some(rect) = emblem_rect(logical_rect_to_rect_f(output)) else {
            continue;
        };
        let key = area_key(rect.x as i32, rect.y as i32, rect.width as i32, 0);
        if let Some(plinth) = &accent.plinth {
            let id = b.alloc_id(TAG_BUNDLE_MESH, key);
            let pad = rect.width * EMBLEM_PLINTH_SHARE;
            let base = RectF::new(
                rect.x - pad,
                rect.y - pad,
                rect.width + pad * 2.0,
                rect.height + pad * 2.0,
            );
            let (vertices, indices) = bevelled_slab(base, rect.width * 0.12, rect.width * 0.1);
            let mut lights = vec![LightSource::Directional {
                direction: [-0.4, -0.6, -0.7],
                color: ColorRgba::WHITE,
                intensity: 0.6,
            }];
            if let Some(pointer_light) = plinth.pointer_light.filter(|_| !reduced_motion) {
                lights.push(LightSource::PointerBound {
                    z_height: rect.width,
                    color: straight_rgba(pointer_light.to_rgba()),
                    intensity: 0.35,
                    radius: rect.width * 3.0,
                });
            }
            out.extend(b.push_leaf(SceneNode::new(
                id,
                NodeKind::Mesh3D {
                    bounds: base,
                    vertices,
                    indices,
                    material: MaterialRef {
                        roughness: plinth.roughness,
                        ..MaterialRef::solid(straight_rgba(plinth.color.to_rgba()))
                    },
                    lights,
                },
            )));
        }
        if let Some(resource_id) = emblem.filter(|_| accent.emblem_opacity > 0.0) {
            let id = b.alloc_id(TAG_BUNDLE_IMAGE, key);
            out.extend(b.push_leaf(SceneNode::new(
                id,
                NodeKind::Image {
                    bounds: rect,
                    // Empty: the whole rasterized picture, whatever size the
                    // renderer rasterized it at.
                    source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                    resource_id,
                    tint: ColorRgba([1.0, 1.0, 1.0, accent.emblem_opacity]),
                    sampling: ImageSampling::Bilinear,
                },
            )));
        }
        if let Some(frame_spec) = accent.frame.as_ref().filter(|_| has_valid_frame) {
            let margin = rect.width * 0.12;
            let frame = RectF::new(
                rect.x - margin,
                rect.y - margin,
                rect.width + margin * 2.0,
                rect.height + margin * 2.0,
            );
            if let Some(commands) = with_cached_accent_frame_commands(frame_spec, |parsed| {
                scale_accent_frame_commands(parsed, frame)
            }) {
                let id = b.alloc_id(TAG_BUNDLE_PATH, key);
                out.extend(b.push_leaf(SceneNode::new(
                    id,
                    NodeKind::VectorPath {
                        bounds: frame,
                        commands,
                        fill: None,
                        stroke: Some(VectorStroke {
                            color: straight_rgba(frame_spec.color.to_rgba()),
                            width: frame_spec.width,
                            cap: StrokeCap::Round,
                            join: StrokeJoin::Round,
                            miter_limit: 4.0,
                        }),
                        fill_rule: FillRule::NonZero,
                    },
                )));
            }
        }
    }
}

fn scale_accent_frame_commands(
    commands: &[AccentPathCommand],
    frame: RectF,
) -> Vec<VectorPathCommand> {
    let sx = |u: f32| frame.x + frame.width * (u / 100.0);
    let sy = |v: f32| frame.y + frame.height * (v / 100.0);
    commands
        .iter()
        .map(|command| match *command {
            AccentPathCommand::MoveTo { x, y } => VectorPathCommand::MoveTo { x: sx(x), y: sy(y) },
            AccentPathCommand::LineTo { x, y } => VectorPathCommand::LineTo { x: sx(x), y: sy(y) },
            AccentPathCommand::QuadTo { x1, y1, x, y } => VectorPathCommand::QuadTo {
                x1: sx(x1),
                y1: sy(y1),
                x: sx(x),
                y: sy(y),
            },
            AccentPathCommand::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => VectorPathCommand::CubicTo {
                x1: sx(x1),
                y1: sy(y1),
                x2: sx(x2),
                y2: sy(y2),
                x: sx(x),
                y: sy(y),
            },
            AccentPathCommand::Close => VectorPathCommand::Close,
        })
        .collect()
}

/// A shallow slab over `base`, `depth` pixels toward the viewer, its top
/// inset by `bevel` on every side and its four bevels sloping down to the
/// base: flat-shaded, each face with its own vertices and outward normal.
fn bevelled_slab(base: RectF, depth: f32, bevel: f32) -> (Vec<Vertex3D>, Vec<u32>) {
    let (x0, y0) = (base.x, base.y);
    let (x1, y1) = (base.x + base.width, base.y + base.height);
    let (i0, j0, i1, j1) = (x0 + bevel, y0 + bevel, x1 - bevel, y1 - bevel);
    let normal = |n: [f32; 3]| {
        let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-6);
        n.map(|c| c / length)
    };
    // Each face: four corners, clockwise on screen from its top left.
    let faces: [([[f32; 3]; 4], [f32; 3]); 5] = [
        (
            [
                [i0, j0, depth],
                [i1, j0, depth],
                [i1, j1, depth],
                [i0, j1, depth],
            ],
            [0.0, 0.0, 1.0],
        ),
        (
            [
                [x0, y0, 0.0],
                [x1, y0, 0.0],
                [i1, j0, depth],
                [i0, j0, depth],
            ],
            normal([0.0, -depth, bevel]),
        ),
        (
            [
                [i1, j0, depth],
                [x1, y0, 0.0],
                [x1, y1, 0.0],
                [i1, j1, depth],
            ],
            normal([depth, 0.0, bevel]),
        ),
        (
            [
                [i0, j1, depth],
                [i1, j1, depth],
                [x1, y1, 0.0],
                [x0, y1, 0.0],
            ],
            normal([0.0, depth, bevel]),
        ),
        (
            [
                [x0, y0, 0.0],
                [i0, j0, depth],
                [i0, j1, depth],
                [x0, y1, 0.0],
            ],
            normal([-depth, 0.0, bevel]),
        ),
    ];
    let mut vertices = Vec::with_capacity(20);
    let mut indices = Vec::with_capacity(30);
    for (corners, face_normal) in faces {
        let first = vertices.len() as u32;
        for (corner, uv) in
            corners
                .into_iter()
                .zip([[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]])
        {
            vertices.push(Vertex3D {
                pos: corner,
                normal: face_normal,
                uv,
            });
        }
        indices.extend([first, first + 1, first + 2, first, first + 2, first + 3]);
    }
    (vertices, indices)
}

fn build_capture_scene(
    state: &DesktopState,
    inputs: CaptureBuildInputs<'_>,
    previous: Option<&BuiltScene>,
) -> BuiltScene {
    let mut a = SceneAssembler::new(previous);
    let gpu = &state.appearance.gpu_scene;
    let desktop_rect = desktop_bounds(&state.outputs);

    // Capture carries the desktop's theme background (living background, static desktop
    // bundle materials, and corner accents) while strictly omitting full-screen post
    // effects, stateful GPU simulations (`PingPongSim` pointer trails), window
    // effects, particles, pointer flair, remote-control
    // foreground art, lock/exclusive planes, credential prompts, and magnification
    // transforms.

    if !inputs.has_credentials {
        a.private_input(state, inputs.capture_drawn, true);

        let desktop_bundle = inputs
            .bundle
            .filter(|_| inputs.shows_built_in_bg && !inputs.private_input);
        emit_living_background_layer(
            &mut a,
            state,
            desktop_rect,
            LivingBackgroundLayerInputs {
                desktop_bundle,
                reduced_motion: inputs.reduced_motion,
                include_ping_pong: false,
                keep_clock_alive: false,
            },
        );
        if let Some(bundle) = desktop_bundle.filter(|_| !desktop_rect.is_empty()) {
            a.material_env(state, bundle, inputs.reduced_motion || inputs.on_battery);
        }
    }

    {
        let children = a.segment(
            SEG_BACKGROUND,
            SegmentInputs::Background {
                high_contrast: inputs.high_contrast,
                background_id: state.background_id,
                primitives: &gpu.background,
            },
            |b, out| emit_background(b, state, inputs.high_contrast, out),
        );
        a.layer(
            GROUP_BACKGROUND_GRID,
            TileCacheHint::Cache,
            children,
            &[SEG_BACKGROUND],
        );
    }

    {
        let children = a.segment(
            SEG_PRIMITIVES,
            SegmentInputs::Primitives {
                high_contrast: inputs.high_contrast,
                primitives: &gpu.capture,
                backdrops: &gpu.capture_backdrops,
                veils: &[],
            },
            |b, out| {
                emit_shell_primitives(
                    b,
                    (&gpu.capture, &gpu.capture_backdrops, &[]),
                    inputs.high_contrast,
                    out,
                );
            },
        );
        a.layer(
            GROUP_SHELL_PRIMITIVES,
            TileCacheHint::Auto,
            children,
            &[SEG_PRIMITIVES],
        );
    }

    // 3. Capture shell chrome solids + rasters (privacy-filtered by `compose_desktop`).
    {
        let children = a.segment(
            SEG_CHROME,
            SegmentInputs::Chrome {
                boxes: &gpu.capture_boxes,
                composition_id: state.capture_scene_id,
                decorations: &[],
                windows: &[],
            },
            |b, out| {
                emit_chrome(
                    b,
                    &state.capture_scene,
                    &state.capture_scene_rasters,
                    &gpu.capture_boxes,
                    (&[], &[]),
                    out,
                );
            },
        );
        a.layer(
            GROUP_SHELL_CHROME,
            TileCacheHint::Cache,
            children,
            &[SEG_CHROME],
        );
    }

    if !inputs.has_credentials
        && (!inputs.motion.surfaces.is_empty() || !gpu.capture_presentations.is_empty())
    {
        let children = a.segment(SEG_PRESENTATIONS, SegmentInputs::Dynamic, |b, out| {
            emit_surface_motion_nodes(
                b,
                &inputs.motion.surfaces,
                &gpu.capture_presentations,
                inputs.reduced_motion,
                out,
            );
        });
        a.layer(
            GROUP_SHELL_PRESENTATIONS,
            TileCacheHint::Dynamic,
            children,
            &[SEG_PRESENTATIONS],
        );
    }

    // 5. Capture copyable text (from `capture_drawn` + `background_drawn` ONLY,
    //    never from visible `scene_drawn` or credential prompts).
    if !inputs.has_credentials {
        let rgba = text_rgba();
        let children = a.segment(
            SEG_TEXT,
            SegmentInputs::Text {
                hash: text_segment_hash(rgba, &[inputs.background_drawn, inputs.capture_drawn]),
            },
            |b, out| emit_text(b, rgba, inputs.background_drawn, inputs.capture_drawn, out),
        );
        a.layer(
            GROUP_SHELL_TEXT,
            TileCacheHint::Cache,
            children,
            &[SEG_TEXT],
        );
    }

    // 6. Privacy-filtered AT-SPI control anchors (never credential/consent prompts).
    if !inputs.has_credentials {
        let children = a.segment(SEG_CONTROLS, SegmentInputs::Dynamic, |b, out| {
            emit_control_anchors(b, state, true, false, out);
        });
        a.layer(
            GROUP_SHELL_CONTROLS,
            TileCacheHint::Auto,
            children,
            &[SEG_CONTROLS],
        );
    }

    // Capture always uses identity root transform (never magnification).
    a.finish(Transform3D::IDENTITY)
}

fn emit_background(
    b: &mut TreeBuilder,
    state: &DesktopState,
    high_contrast: bool,
    out: &mut Vec<NodeId>,
) {
    emit_primitives(
        b,
        &state.appearance.gpu_scene.background,
        high_contrast,
        out,
    );
    emit_layered(
        b,
        (&state.background, &state.background_rasters),
        &[],
        (&[], &[]),
        (TAG_BG_SOLID, TAG_BG_RASTER),
        (MAX_LEGACY_SOLID_NODES / 4, MAX_BACKGROUND_RASTERS),
        out,
    );
}

fn emit_shell_primitives(
    b: &mut TreeBuilder,
    (primitives, backdrops, veils): (&[ScenePrimitive], &[SceneBackdrop], &[WindowVeil]),
    high_contrast: bool,
    out: &mut Vec<NodeId>,
) {
    emit_primitives(b, primitives, high_contrast, out);
    if !high_contrast {
        emit_placed_backdrops(b, backdrops, veils, out);
    }
}

fn emit_chrome(
    b: &mut TreeBuilder,
    solids: &[SolidSceneElement],
    rasters: &[RasterSceneElement],
    boxes: &[SceneBox],
    (decorations, windows): (&[[u32; 2]], &[WindowChrome]),
    out: &mut Vec<NodeId>,
) {
    emit_layered(
        b,
        (solids, rasters),
        boxes,
        (decorations, windows),
        (TAG_SHELL_SOLID, TAG_SHELL_RASTER),
        (MAX_LEGACY_SOLID_NODES, MAX_RASTER_NODES),
        out,
    );
}

fn emit_text(
    b: &mut TreeBuilder,
    text_rgba: [u8; 4],
    background_drawn: &[shown_text::Drawn],
    drawn: &[shown_text::Drawn],
    out: &mut Vec<NodeId>,
) {
    let text_color = straight_rgba_from_premultiplied(text_rgba);
    emit_glyph_runs(
        b,
        background_drawn,
        text_color,
        MAX_GLYPH_RUN_NODES / 2,
        out,
    );
    emit_glyph_runs(b, drawn, text_color, MAX_GLYPH_RUN_NODES, out);
}

/// Joins `next` onto `run` when the two are painted one after the other, in
/// the same colour, and together cover exactly one rectangle: drawing the
/// union then paints precisely what drawing both did.
fn coalesce_solid(run: &SolidSceneElement, next: &SolidSceneElement) -> Option<SceneRect> {
    if run.rgba != next.rgba || run.pointer_opaque != next.pointer_opaque {
        return None;
    }
    let (a, b) = (run.rectangle, next.rectangle);
    let span = |start_a: i32, len_a: i32, start_b: i32, len_b: i32| -> Option<(i32, i32)> {
        let end_a = i64::from(start_a) + i64::from(len_a);
        let end_b = i64::from(start_b) + i64::from(len_b);
        if end_a == i64::from(start_b) || end_b == i64::from(start_a) {
            let start = start_a.min(start_b);
            let len = i32::try_from(i64::from(len_a) + i64::from(len_b)).ok()?;
            Some((start, len))
        } else {
            None
        }
    };
    if a.y == b.y && a.height == b.height {
        let (x, width) = span(a.x, a.width, b.x, b.width)?;
        return Some(SceneRect { x, width, ..a });
    }
    if a.x == b.x && a.width == b.width {
        let (y, height) = span(a.y, a.height, b.y, b.height)?;
        return Some(SceneRect { y, height, ..a });
    }
    None
}

/// Emits front-to-back solids/rasters in back-to-front painter's order matching broker's
/// visit_with_boxes: each raster lies before solid[solid_elements_before] (same-slot rasters keep
/// order; past-end/out-of-order emit when reached).
/// Adjacent same-colour solids coalesce only without an intervening raster; each list enforces its
/// own node limit until the segment is full.
///
/// Where `windows` names chrome, what stands between the same two solids is painted window by window
/// ([`place_images_by_window`]), so that each run is contiguous and fills one group.
fn emit_layered(
    b: &mut TreeBuilder,
    (solids_front_to_back, rasters_front_to_back): (&[SolidSceneElement], &[RasterSceneElement]),
    boxes: &[SceneBox],
    (decorations, windows): (&[[u32; 2]], &[WindowChrome]),
    (solid_tag, raster_tag): (u8, u8),
    (solid_limit, raster_limit): (usize, usize),
    out: &mut Vec<NodeId>,
) {
    let mut runs = SolidRuns::new(solid_tag, solid_limit);
    let mut placements = boxes.iter().enumerate().rev().peekable();
    let mut group = WindowGroup::default();
    let run_of = |holds: &dyn Fn(&WindowChrome) -> bool| windows.iter().position(holds);
    let named = |run: Option<usize>| {
        run.map(|run| &windows[run])
            .and_then(|run| run.owner.group())
    };
    let mut ranges = decorations;
    let mut rasters_left = rasters_front_to_back.len();
    let mut rasters_emitted = 0usize;
    'scene: for slot in (0..=solids_front_to_back.len()).rev() {
        if let Some(solid) = solids_front_to_back.get(slot) {
            // Never coalesce decorative art with a neighboring control,
            // even if the two happen to have the very same colour.
            while ranges.last().is_some_and(|range| slot < range[0] as usize) {
                ranges = &ranges[..ranges.len() - 1];
            }
            let tag = if ranges.last().is_some_and(|range| slot < range[1] as usize) {
                DESKTOP_DECORATION_TAG
            } else {
                solid_tag
            };
            let chrome = named(run_of(&|run| run.solids.contains(&slot)));
            if tag != runs.tag || !group.holds(chrome) {
                if !runs.flush(b, out) {
                    break 'scene;
                }
                runs.tag = tag;
                group.enter(b, chrome, out);
            }
            if !runs.add(b, solid, out) {
                break 'scene;
            }
        }
        // Match the broker's visit_with_boxes. An edge can follow flat
        // button fills, yet precede their marks at this very slot.
        let mut placed_here = Vec::new();
        while let Some((index, placed)) =
            placements.next_if(|(_, p)| p.solid_elements_before as usize == slot)
        {
            placed_here.push((
                run_of(&|run| run.boxes.contains(&index)),
                PlacedArt::Box(placed),
            ));
        }
        let mut images_here = Vec::new();
        while rasters_left > 0
            && rasters_front_to_back[rasters_left - 1].solid_elements_before as usize >= slot
        {
            rasters_left -= 1;
            images_here.push((
                run_of(&|run| run.rasters.contains(&rasters_left)),
                PlacedArt::Raster(&rasters_front_to_back[rasters_left]),
            ));
        }
        // The run the solid in front of this place belongs to.
        let opening = slot
            .checked_sub(1)
            .and_then(|front| run_of(&|run| run.solids.contains(&front)));
        place_images_by_window(&mut placed_here, images_here, opening);
        for (run, art) in placed_here {
            // It paints over the run so far: nothing behind it may merge with
            // anything in front of it.
            if !runs.flush(b, out) {
                break 'scene;
            }
            match art {
                PlacedArt::Box(placed) => {
                    group.enter(b, named(run), out);
                    let decorative = decorations
                        .iter()
                        .any(|&[start, end]| (start..end).contains(&placed.solid_elements_before));
                    push_shaped_box(b, &placed.value, &placed.clip, decorative, out);
                }
                PlacedArt::Raster(_) if rasters_emitted >= raster_limit => {}
                PlacedArt::Raster(raster) => {
                    group.enter(b, named(run), out);
                    match push_raster(b, raster, raster_tag) {
                        Some(Some(id)) => {
                            out.push(id);
                            rasters_emitted += 1;
                        }
                        Some(None) => {}
                        None => break 'scene,
                    }
                }
            }
        }
    }
    runs.flush(b, out);
    group.enter(b, None, out);
}

/// A box or an image that stands between two solids.
enum PlacedArt<'a> {
    Box(&'a SceneBox),
    Raster(&'a RasterSceneElement),
}

/// Adds `images` to the boxes that stand with them between the same two solids,
/// so that every run of a window's chrome stays contiguous.
///
/// The lists say that both lie there, not which came first, and one window's
/// title bar may end and the next begin in one such place. Images are painted
/// after the boxes, as the broker does, but for two kinds: one of a window's
/// chrome follows the last box of its run, and one of no window's comes before
/// the run that goes on in front of this place, `opening`.
fn place_images_by_window<T>(
    placed: &mut Vec<(Option<usize>, T)>,
    images: Vec<(Option<usize>, T)>,
    opening: Option<usize>,
) {
    for (run, image) in images {
        let after_last_of = |run| {
            placed
                .iter()
                .rposition(|(of, _)| *of == run)
                .map(|at| at + 1)
        };
        let at = match run {
            // A run without a box here has either ended behind this place, or
            // begins with this image.
            Some(_) => after_last_of(run).unwrap_or(if run == opening { placed.len() } else { 0 }),
            None => opening
                .and_then(|_| placed.iter().position(|(of, _)| *of == opening))
                .unwrap_or(placed.len()),
        };
        placed.insert(at, (run, image));
    }
}

/// Gathers the nodes of one window's chrome, which the painter comes to one
/// after another, under the group that names them.
#[derive(Default)]
struct WindowGroup {
    /// The group being filled, and how many nodes `out` held before it.
    open: Option<(u64, usize)>,
}

impl WindowGroup {
    fn holds(&self, chrome: Option<u64>) -> bool {
        self.open.map(|(id, _)| id) == chrome
    }

    /// Everything pushed onto `out` from here on belongs to `chrome`, or to no
    /// window. A group no node or no room is left for stays out, and what it
    /// would have held stands among the shell's other art.
    fn enter(&mut self, b: &mut TreeBuilder, chrome: Option<u64>, out: &mut Vec<NodeId>) {
        if self.holds(chrome) {
            return;
        }
        if let Some((id, first)) = self.open.take().filter(|(_, first)| *first < out.len()) {
            let id = NodeId(id);
            let children = out.split_off(first);
            let grouped = b
                .seen_ids
                .insert(id)
                .then(|| {
                    b.push_group(
                        id,
                        GroupSpec {
                            transform: Transform3D::IDENTITY,
                            clip: None,
                            opacity: 1.0,
                            tile_cache: TileCacheHint::Auto,
                            children: children.clone(),
                            animations: Vec::new(),
                        },
                    )
                })
                .flatten();
            match grouped {
                Some(group) => out.push(group),
                None => out.extend(children),
            }
        }
        self.open = chrome.map(|id| (id, out.len()));
    }
}

const MAX_SOLIDS_PER_NODE: usize = 1024;

/// The fewest coalesced solids a `SolidRuns` node carries before a
/// content-chosen boundary may end it.
const MIN_SOLIDS_PER_NODE: usize = 32;

/// A run ends a `SolidRuns` node when its key is a multiple of this, so the
/// boundaries follow the art itself: a change moves only the nodes around
/// it, and every other node keeps its id and is not sent again.
const SOLID_NODE_BOUNDARY: u64 = 64;

/// Batches coalesced back-to-front solids into SolidRuns nodes.
/// One node per anti-aliased glyph/picture coverage run caused a Start menu across HiDPI displays
/// to exceed the scene node limit, dropping front-most text.
struct SolidRuns {
    tag: u8,
    limit: usize,
    emitted: usize,
    pending: Option<SolidSceneElement>,
    gathered: Vec<SolidRun>,
    gathered_key: u64,
    gathered_bounds: Option<RectF>,
}

impl SolidRuns {
    fn new(tag: u8, limit: usize) -> Self {
        Self {
            tag,
            limit,
            emitted: 0,
            pending: None,
            gathered: Vec::new(),
            gathered_key: 0,
            gathered_bounds: None,
        }
    }

    /// Adds the next solid in back-to-front order; `false` once the segment
    /// is full.
    fn add(
        &mut self,
        b: &mut TreeBuilder,
        solid: &SolidSceneElement,
        out: &mut Vec<NodeId>,
    ) -> bool {
        // Skip empty rectangles and invisible presentation-boundary markers.
        if solid.rectangle.width <= 0 || solid.rectangle.height <= 0 || solid.rgba[3] <= 1 {
            return true;
        }
        if let Some(run) = self.pending.as_mut() {
            if let Some(rectangle) = coalesce_solid(run, solid) {
                run.rectangle = rectangle;
                return true;
            }
        }
        match self.pending.replace(solid.clone()) {
            Some(run) => self.gather(b, &run, out),
            None => true,
        }
    }

    /// Emits everything gathered, the pending run included, so nothing
    /// behind this point shares a node with anything in front of it; `false`
    /// once the segment is full.
    fn flush(&mut self, b: &mut TreeBuilder, out: &mut Vec<NodeId>) -> bool {
        if let Some(run) = self.pending.take() {
            if !self.gather(b, &run, out) {
                return false;
            }
        }
        self.emit(b, out)
    }

    fn gather(
        &mut self,
        b: &mut TreeBuilder,
        run: &SolidSceneElement,
        out: &mut Vec<NodeId>,
    ) -> bool {
        let rect = scene_rect_to_rect_f(run.rectangle);
        if rect.is_empty() {
            return true;
        }
        let key = combine_hash(
            solid_rect_key(run.rectangle, run.pointer_opaque),
            u64::from(u32::from_le_bytes(run.rgba)),
        );
        self.gathered.push(SolidRun {
            rect,
            rgba: run.rgba,
        });
        self.gathered_key = combine_hash(self.gathered_key, key);
        self.gathered_bounds = Some(match self.gathered_bounds {
            Some(bounds) => bounds.union(rect),
            None => rect,
        });
        let full = self.gathered.len() >= MAX_SOLIDS_PER_NODE;
        let boundary =
            self.gathered.len() >= MIN_SOLIDS_PER_NODE && key.is_multiple_of(SOLID_NODE_BOUNDARY);
        if full || boundary {
            return self.emit(b, out);
        }
        true
    }

    /// Emits the gathered runs as one node; `false` once the segment is full.
    fn emit(&mut self, b: &mut TreeBuilder, out: &mut Vec<NodeId>) -> bool {
        let runs = std::mem::take(&mut self.gathered);
        let key = std::mem::take(&mut self.gathered_key);
        let Some(bounds) = self.gathered_bounds.take() else {
            return true;
        };
        if self.emitted >= self.limit {
            // Past its own limit a list stops; the other list goes on.
            return true;
        }
        let id = b.alloc_id(self.tag, key);
        match b.push_leaf(SceneNode::new(id, NodeKind::SolidRuns { bounds, runs })) {
            Some(id) => {
                out.push(id);
                self.emitted += 1;
                true
            }
            None => false,
        }
    }
}

/// `None` when the segment is full, `Some(None)` for a raster with no area.
fn push_raster(
    b: &mut TreeBuilder,
    raster: &RasterSceneElement,
    tag: u8,
) -> Option<Option<NodeId>> {
    let bounds = scene_rect_to_rect_f(raster.rectangle);
    if bounds.is_empty() || raster.image.width == 0 || raster.image.height == 0 {
        return Some(None);
    }
    let image_hash = fnv1a_64(raster.image.id.as_bytes()).max(1);
    let key = combine_hash(image_hash, rect_key(raster.rectangle));
    let id = b.alloc_id(tag, key);
    let source_rect = RectF::new(
        0.0,
        0.0,
        raster.image.width as f32,
        raster.image.height as f32,
    );
    let node = SceneNode::new(
        id,
        NodeKind::Image {
            bounds,
            source_rect,
            resource_id: ResourceId(image_hash),
            tint: ColorRgba::WHITE,
            sampling: ImageSampling::ExactBox,
        },
    );
    b.push_leaf(node).map(Some)
}

fn emit_primitives(
    b: &mut TreeBuilder,
    primitives: &[ScenePrimitive],
    high_contrast: bool,
    out: &mut Vec<NodeId>,
) {
    for primitive in primitives {
        match primitive {
            ScenePrimitive::Box(shaped) => {
                push_shaped_box(b, shaped, &[], false, out);
            }
            ScenePrimitive::Backdrop(backdrop) if !high_contrast => {
                push_backdrop(b, backdrop, &[], out);
            }
            ScenePrimitive::Backdrop(_) => {}
        }
    }
}

fn emit_placed_backdrops(
    b: &mut TreeBuilder,
    backdrops: &[SceneBackdrop],
    veils: &[WindowVeil],
    out: &mut Vec<NodeId>,
) {
    let mut group = WindowGroup::default();
    for (index, placed) in backdrops.iter().enumerate().rev() {
        let veil = veils
            .iter()
            .find(|veil| veil.backdrops.contains(&index))
            .and_then(|veil| window_chrome_group(veil.window, WindowChromePart::Veil));
        group.enter(b, veil, out);
        push_backdrop(b, &placed.value, &placed.clip, out);
    }
    group.enter(b, None, out);
}

fn push_shaped_box(
    b: &mut TreeBuilder,
    shaped: &ShapedBox,
    clip_rects: &[SceneRect],
    decorative: bool,
    out: &mut Vec<NodeId>,
) {
    let bounds = scene_rect_to_rect_f(shaped.shape.rectangle);
    if bounds.is_empty() {
        return;
    }
    let key = rect_key(shaped.shape.rectangle);
    let leaf_tag = if decorative {
        DESKTOP_DECORATION_TAG
    } else {
        TAG_SHAPED_BOX
    };
    let group_tag = if decorative {
        DESKTOP_DECORATION_TAG
    } else {
        TAG_PRIMITIVE_CLIP
    };
    let kind = NodeKind::SdfBox {
        bounds,
        corners: convert_corners(shaped.shape.corners),
        fill: convert_box_fill(&shaped.fill),
        border_width: scene_units_to_px_u32(shaped.border_width),
        border_color: straight_rgba(shaped.border_rgba),
        shadow: shaped.shadow.as_ref().map(convert_box_shadow),
    };
    push_clipped_leaf(
        b,
        (leaf_tag, group_tag),
        key,
        kind,
        shaped.drawn_extent(),
        clip_rects,
        out,
    );
}

fn push_backdrop(
    b: &mut TreeBuilder,
    backdrop: &ProtocolBackdropBlur,
    clip_rects: &[SceneRect],
    out: &mut Vec<NodeId>,
) {
    let bounds = scene_rect_to_rect_f(backdrop.shape.rectangle);
    if bounds.is_empty() {
        return;
    }
    let key = rect_key(backdrop.shape.rectangle);
    let kind = NodeKind::BackdropBlur {
        bounds,
        corners: convert_corners(backdrop.shape.corners),
        blur_radius: scene_units_to_px_u32(backdrop.blur_radius),
        tint: straight_rgba(backdrop.tint),
    };
    push_clipped_leaf(
        b,
        (TAG_BACKDROP, TAG_PRIMITIVE_CLIP),
        key,
        kind,
        backdrop.shape.rectangle,
        clip_rects,
        out,
    );
}

/// Emits `kind` directly when unclipped, or once per non-empty disjoint piece in
/// `clip_rects` intersected with `extent`, each in its own `ClipShape::Rect`
/// group. Collapsing disjoint clip spans with `RectF::union` would paint
/// occluded background chrome (such as a server title bar or its shadow) across
/// a covering window in front of it.
fn push_clipped_leaf(
    b: &mut TreeBuilder,
    (leaf_tag, group_tag): (u8, u8),
    key: u64,
    kind: NodeKind,
    extent: SceneRect,
    clip_rects: &[SceneRect],
    out: &mut Vec<NodeId>,
) {
    if clip_rects.is_empty() {
        let leaf_id = b.alloc_id(leaf_tag, key);
        if let Some(pushed) = b.push_leaf(SceneNode::new(leaf_id, kind)) {
            out.push(pushed);
        }
        return;
    }
    for &raw_clip in clip_rects {
        let Some(clipped) = raw_clip.intersection(extent) else {
            continue;
        };
        let clip_rect = scene_rect_to_rect_f(clipped);
        if clip_rect.is_empty() {
            continue;
        }
        if b.remaining_capacity() <= LAYER_RESERVE + 1 {
            b.truncated = true;
            return;
        }
        let leaf_id = b.alloc_id(leaf_tag, key);
        let Some(pushed) = b.push_leaf(SceneNode::new(leaf_id, kind.clone())) else {
            continue;
        };
        let group_id = b.alloc_id(group_tag, key);
        let Some(group) = b.push_group(
            group_id,
            GroupSpec {
                transform: Transform3D::IDENTITY,
                clip: Some(ClipShape::Rect(clip_rect)),
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children: vec![pushed],
                animations: Vec::new(),
            },
        ) else {
            b.nodes.pop();
            continue;
        };
        out.push(group);
    }
}

fn emit_glyph_runs(
    b: &mut TreeBuilder,
    drawn: &[shown_text::Drawn],
    color: ColorRgba,
    limit: usize,
    out: &mut Vec<NodeId>,
) {
    let mut emitted = 0usize;
    for (_, line) in shown_text::drawn_lines(drawn) {
        if emitted >= limit {
            break;
        }
        let raw_area = {
            let clipped = line.bounds();
            if clipped.is_empty() {
                line.extent()
            } else {
                clipped
            }
        };
        let bounds = RectF::new(
            raw_area.x as f32,
            raw_area.y as f32,
            raw_area.width.max(0) as f32,
            raw_area.height.max(0) as f32,
        );
        if !bounds.is_valid() {
            continue;
        }
        let copy_text = line
            .whole
            .as_deref()
            .unwrap_or(line.text.as_ref())
            .to_owned();
        if copy_text.is_empty() {
            continue;
        }
        let line_key = line.key();
        let id = b.alloc_id(TAG_GLYPH_RUN, line_key);
        let scale = if line.scale.is_finite() && line.scale > 0.0 {
            line.scale
        } else {
            1.0
        };
        let font_id = line
            .layout
            .glyphs
            .first()
            .map_or(0, |glyph| (glyph.face.0 & u64::from(u32::MAX)) as u32);
        let font_size_px = ((line.layout.ascent + line.layout.descent) * scale).max(0.0);
        // Pixels come from the chrome segment's coverage runs (matching the broker), so empty
        // glyphs carries copyable text without requiring shell glyphs in the renderer's atlas.
        let glyphs: Vec<PositionedGlyph> = Vec::new();
        let origin_x = if line.left.is_finite() {
            line.left
        } else {
            0.0
        };
        let origin_y = if line.baseline.is_finite() {
            line.baseline
        } else {
            0.0
        };
        let shown_line = ShownLine {
            text: copy_text.clone(),
            baseline: origin_y,
            bounds,
            language: None,
        };
        let mut node = SceneNode::new(
            id,
            NodeKind::GlyphRun {
                bounds,
                origin: [origin_x, origin_y],
                color,
                font_id,
                font_size_px,
                glyphs,
                shown_line: Some(shown_line),
            },
        );
        node.shown_text = Some(ShownTextMeta {
            node: id,
            text: copy_text,
            language: None,
        });
        if let Some(node_id) = b.push_leaf(node) {
            out.push(node_id);
            emitted += 1;
        } else {
            break;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_control_anchor(
    b: &mut TreeBuilder,
    emitted: &mut usize,
    out: &mut Vec<NodeId>,
    control_id: String,
    role: &str,
    name: String,
    rect: Rect,
    site: WidgetSite,
) {
    if *emitted >= MAX_CONTROL_ANCHOR_NODES || rect.width <= 0 || rect.height <= 0 {
        return;
    }
    let bounds = logical_rect_to_rect_f(rect);
    let id = b.alloc_id(TAG_CONTROL_ANCHOR, fnv1a_64(control_id.as_bytes()));
    let src = site.source();
    let mut node = SceneNode::new(
        id,
        NodeKind::ControlAnchorNode {
            control_id,
            role: role.to_owned(),
            name: name.clone(),
            bounds,
            source: Some(SourceLocation {
                file: src.file.clone(),
                line: src.line,
                col: 1,
            }),
        },
    );
    node.control_anchor = Some(ControlAnchor {
        node: id,
        role: role.to_owned(),
        name,
        bounds,
    });
    if let Some(node_id) = b.push_leaf(node) {
        out.push(node_id);
        *emitted += 1;
    }
}

fn emit_private_input_marks(
    b: &mut TreeBuilder,
    state: &DesktopState,
    drawn: &[shown_text::Drawn],
    is_capture: bool,
    out: &mut Vec<NodeId>,
) {
    let mut emitted = 0usize;
    // Picking a key can reveal what is being typed on any display.
    if let Some(panel) = scene_keyboard::drawn_keyboard_panel(state) {
        push_control_anchor(
            b,
            &mut emitted,
            out,
            "onscreen-keyboard".to_owned(),
            seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE,
            "On-screen Keyboard".to_owned(),
            panel,
            scene_keyboard::ONSCREEN_KEYBOARD_DRAW,
        );
    }
    // Shared dialog skin records every plate it draws so no dialog is missed; the renderer disables
    // all theme effects on every output a dialog plate stands on.
    let mut plates: Vec<Rect> = Vec::new();
    for plate in shown_text::drawn_dialogs(drawn) {
        // Mirrored displays draw one dialog twice in one place.
        if plates.contains(&plate) {
            continue;
        }
        plates.push(plate);
        push_control_anchor(
            b,
            &mut emitted,
            out,
            format!(
                "dialog:{}:{}:{}:{}",
                plate.x, plate.y, plate.width, plate.height
            ),
            seeddesk_scene::DIALOG_CONTROL_ROLE,
            "Dialog".to_owned(),
            plate,
            OUTPUT_DRAW,
        );
    }
    // While a credential prompt shows, each display's whole curtain is a
    // protected zone, so the renderer shows no theme decoration over it. A
    // capture shows no prompt.
    if !is_capture && generation_state(state).authentication.is_some() {
        let mut curtains: Vec<Rect> = Vec::new();
        for (index, output) in state.outputs.iter().copied().enumerate() {
            // Mirrored displays share one curtain.
            if curtains.contains(&output) {
                continue;
            }
            curtains.push(output);
            push_control_anchor(
                b,
                &mut emitted,
                out,
                format!("authentication:{index}:curtain"),
                seeddesk_scene::AUTHENTICATION_CONTROL_ROLE,
                "Administrator prompt".to_owned(),
                output,
                OUTPUT_DRAW,
            );
        }
    }
}

fn emit_control_anchors(
    b: &mut TreeBuilder,
    state: &DesktopState,
    is_capture: bool,
    locked: bool,
    out: &mut Vec<NodeId>,
) {
    let mut emitted = 0usize;
    let mut push_anchor = |b: &mut TreeBuilder,
                           control_id: String,
                           role: &str,
                           name: String,
                           rect: Rect,
                           site: WidgetSite| {
        push_control_anchor(b, &mut emitted, out, control_id, role, name, rect, site);
    };

    if locked {
        // Lock controls only exist on visible scene (`SceneId(1)`), never capture.
        if !is_capture {
            if let Some(prompt_output) = lock_text_output(state) {
                if let Some(output) = state.outputs.get(prompt_output).copied() {
                    push_anchor(
                        b,
                        format!("lock:{prompt_output}:curtain"),
                        "panel",
                        "Lock screen".to_owned(),
                        output,
                        OUTPUT_DRAW,
                    );
                }
            }
        }
        return;
    }

    for (index, output) in shell_outputs(state).into_iter().enumerate() {
        if state
            .displays
            .get(index)
            .is_some_and(|display| display.mirror_of.is_some())
        {
            continue;
        }
        if !output.shows_bar() {
            continue;
        }
        let output_label = state
            .displays
            .get(index)
            .map_or_else(|| index.to_string(), |d| d.name.clone());
        let menu_rect = menu_button_rect(output);
        push_anchor(
            b,
            format!("bar:{output_label}:menu"),
            "push button",
            "Menu".to_owned(),
            menu_rect,
            OUTPUT_DRAW,
        );
        for (btn_idx, button) in displayed_window_buttons(state, index)
            .into_iter()
            .enumerate()
        {
            let slot_id = match &button.entry.slot {
                BarTarget::Window(win_id) => format!("window:{win_id}"),
                BarTarget::Pinned(app_id) => format!("pinned:{app_id:?}:{btn_idx}"),
            };
            push_anchor(
                b,
                format!("bar:{output_label}:{slot_id}"),
                "push button",
                button.entry.label.to_string(),
                button.rectangle,
                OUTPUT_DRAW,
            );
        }
    }

    if let Some((index, output)) = open_menu_output(state) {
        if let Some(layout) = menu_layout(output) {
            push_anchor(
                b,
                format!("start_menu:{index}:search"),
                "text",
                "Search applications".to_owned(),
                layout.search,
                OUTPUT_DRAW,
            );
            for (rail_idx, (rect, filter)) in layout.rail_rows.iter().enumerate() {
                push_anchor(
                    b,
                    format!("start_menu:{index}:rail:{rail_idx}"),
                    "list item",
                    format!("{filter:?}"),
                    *rect,
                    OUTPUT_DRAW,
                );
            }
            for (row_idx, row) in layout.rows.iter().enumerate() {
                push_anchor(
                    b,
                    format!("start_menu:{index}:row:{row_idx}"),
                    "menu item",
                    format!("Application row {}", row_idx + 1),
                    row.rectangle,
                    OUTPUT_DRAW,
                );
            }
            for (footer_idx, (rect, _)) in layout.footer_buttons.iter().enumerate() {
                push_anchor(
                    b,
                    format!("start_menu:{index}:footer:{footer_idx}"),
                    "push button",
                    format!("Session action {}", footer_idx + 1),
                    *rect,
                    OUTPUT_DRAW,
                );
            }
        }
    }

    for window in &state.windows {
        if !window.mapped || !window.presentation.shown {
            continue;
        }
        if let Some(title_rect) = window_title_bar(window) {
            let title_name = if window.title.is_empty() {
                format!("Window {}", window.id)
            } else {
                window.title.clone()
            };
            push_anchor(
                b,
                format!("window:{}:title_bar", window.id),
                "title bar",
                title_name,
                title_rect,
                WINDOW_DRAW,
            );
        }
    }
}

fn emit_surface_motion_nodes(
    b: &mut TreeBuilder,
    surfaces: &[RetainedSurfaceTrack],
    presentations: &[seeddesk_core::desktop_protocol::ScenePresentation],
    reduced_motion: bool,
    out: &mut Vec<NodeId>,
) {
    for surface in surfaces {
        let id = b.alloc_id(TAG_SURFACE_MOTION, surface.key);
        let mut animations = Vec::new();
        if !reduced_motion && surface.duration_micros > 0 {
            let start_ns = surface.since_micros.saturating_mul(1_000);
            let duration_ns = surface.duration_micros.saturating_mul(1_000);
            let curve = convert_easing(surface.easing);
            push_scalar_keyframe_if_moving(
                &mut animations,
                AnimatableProperty::Opacity,
                surface.from_opacity.clamp(0.0, 1.0),
                surface.to_opacity.clamp(0.0, 1.0),
                start_ns,
                duration_ns,
                curve,
            );
            push_scalar_keyframe_if_moving(
                &mut animations,
                AnimatableProperty::ScaleX,
                surface.from_scale[0],
                surface.to_scale[0],
                start_ns,
                duration_ns,
                curve,
            );
            push_scalar_keyframe_if_moving(
                &mut animations,
                AnimatableProperty::ScaleY,
                surface.from_scale[1],
                surface.to_scale[1],
                start_ns,
                duration_ns,
                curve,
            );
            push_scalar_keyframe_if_moving(
                &mut animations,
                AnimatableProperty::TranslationX,
                surface.from_offset[0],
                surface.to_offset[0],
                start_ns,
                duration_ns,
                curve,
            );
            push_scalar_keyframe_if_moving(
                &mut animations,
                AnimatableProperty::TranslationY,
                surface.from_offset[1],
                surface.to_offset[1],
                start_ns,
                duration_ns,
                curve,
            );
        }
        let opacity = if reduced_motion {
            surface.to_opacity
        } else {
            surface.from_opacity
        }
        .clamp(0.0, 1.0);
        let transform = if reduced_motion {
            Transform3D::translation(surface.to_offset[0], surface.to_offset[1], 0.0).then(
                Transform3D::scale(surface.to_scale[0], surface.to_scale[1], 1.0),
            )
        } else {
            Transform3D::IDENTITY
        };
        if let Some(group_id) = b.push_group(
            id,
            GroupSpec {
                transform,
                clip: None,
                opacity,
                tile_cache: TileCacheHint::Dynamic,
                children: Vec::new(),
                animations,
            },
        ) {
            out.push(group_id);
        }
    }

    // Mirror any extra protocol presentation runs (e.g., notifications/launch
    // placeholders) that are not already represented by `surfaces`.
    for (idx, pres) in presentations.iter().enumerate() {
        let track_key = pres
            .track
            .as_ref()
            .map_or((0x200u64 << 32) | idx as u64, |t| (0x300u64 << 32) | t.id);
        let id = b.alloc_id(TAG_SURFACE_MOTION, track_key);
        let mut animations = Vec::new();
        if !reduced_motion {
            if let Some(track) = &pres.track {
                if let (Some(first), Some(last)) = (track.samples.first(), track.samples.last()) {
                    let duration_ns = track.duration_micros().saturating_mul(1_000);
                    if duration_ns > 0 {
                        let start_ns = super::shell_motion::motion_now().saturating_mul(1_000);
                        push_scalar_keyframe_if_moving(
                            &mut animations,
                            AnimatableProperty::Opacity,
                            f32::from(first.opacity) / 1_000.0,
                            f32::from(last.opacity) / 1_000.0,
                            start_ns,
                            duration_ns,
                            AnimationCurve::EaseOut,
                        );
                        push_scalar_keyframe_if_moving(
                            &mut animations,
                            AnimatableProperty::ScaleX,
                            first.scale[0] as f32 / 1_000.0,
                            last.scale[0] as f32 / 1_000.0,
                            start_ns,
                            duration_ns,
                            AnimationCurve::EaseOut,
                        );
                        push_scalar_keyframe_if_moving(
                            &mut animations,
                            AnimatableProperty::ScaleY,
                            first.scale[1] as f32 / 1_000.0,
                            last.scale[1] as f32 / 1_000.0,
                            start_ns,
                            duration_ns,
                            AnimationCurve::EaseOut,
                        );
                        push_scalar_keyframe_if_moving(
                            &mut animations,
                            AnimatableProperty::TranslationX,
                            scene_units_to_px_i32(first.translation[0]),
                            scene_units_to_px_i32(last.translation[0]),
                            start_ns,
                            duration_ns,
                            AnimationCurve::EaseOut,
                        );
                        push_scalar_keyframe_if_moving(
                            &mut animations,
                            AnimatableProperty::TranslationY,
                            scene_units_to_px_i32(first.translation[1]),
                            scene_units_to_px_i32(last.translation[1]),
                            start_ns,
                            duration_ns,
                            AnimationCurve::EaseOut,
                        );
                    }
                }
            }
        }
        let opacity = (f32::from(pres.opacity) / 1_000.0).clamp(0.0, 1.0);
        let transform = Transform3D::translation(
            scene_units_to_px_i32(pres.translation[0]),
            scene_units_to_px_i32(pres.translation[1]),
            0.0,
        )
        .then(Transform3D::scale(
            pres.scale[0] as f32 / 1_000.0,
            pres.scale[1] as f32 / 1_000.0,
            1.0,
        ));
        if let Some(group_id) = b.push_group(
            id,
            GroupSpec {
                transform,
                clip: None,
                opacity,
                tile_cache: TileCacheHint::Dynamic,
                children: Vec::new(),
                animations,
            },
        ) {
            out.push(group_id);
        }
    }
}

fn emit_window_motion_nodes(
    b: &mut TreeBuilder,
    state: &DesktopState,
    motion: &RetainedMotionSnapshot,
    bends: &[RetainedWindowBend],
    reduced_motion: bool,
    out: &mut Vec<NodeId>,
) {
    let mut handled_windows = BTreeSet::new();

    for track in &motion.windows {
        handled_windows.insert(track.window);
        let mut animations = Vec::new();
        if !reduced_motion && track.duration_micros > 0 {
            let start_ns = track.since_micros.saturating_mul(1_000);
            let duration_ns = track.duration_micros.saturating_mul(1_000);
            let curve = convert_easing(track.easing);
            push_scalar_keyframe_if_moving(
                &mut animations,
                AnimatableProperty::Opacity,
                track.from_opacity.clamp(0.0, 1.0),
                track.to_opacity.clamp(0.0, 1.0),
                start_ns,
                duration_ns,
                curve,
            );
            push_scalar_keyframe_if_moving(
                &mut animations,
                AnimatableProperty::ScaleX,
                track.from_scale[0],
                track.to_scale[0],
                start_ns,
                duration_ns,
                curve,
            );
            push_scalar_keyframe_if_moving(
                &mut animations,
                AnimatableProperty::ScaleY,
                track.from_scale[1],
                track.to_scale[1],
                start_ns,
                duration_ns,
                curve,
            );
            push_scalar_keyframe_if_moving(
                &mut animations,
                AnimatableProperty::TranslationX,
                track.from_offset[0],
                track.to_offset[0],
                start_ns,
                duration_ns,
                curve,
            );
            push_scalar_keyframe_if_moving(
                &mut animations,
                AnimatableProperty::TranslationY,
                track.from_offset[1],
                track.to_offset[1],
                start_ns,
                duration_ns,
                curve,
            );
        }

        let group_id = b.alloc_id(TAG_WINDOW_MOTION, track.window);
        let opacity = if reduced_motion {
            track.to_opacity
        } else {
            track.from_opacity
        }
        .clamp(0.0, 1.0);
        if let Some(group) = b.push_group(
            group_id,
            GroupSpec {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity,
                tile_cache: TileCacheHint::Dynamic,
                children: Vec::new(),
                animations,
            },
        ) {
            out.push(group);
        }
    }

    for bend in bends {
        if handled_windows.contains(&bend.window) {
            continue;
        }
        let Some(window) = state.windows.iter().find(|w| w.id == bend.window) else {
            continue;
        };
        let output_width = state
            .outputs
            .first()
            .map_or(1280.0, |r| r.width.max(1) as f32);
        let mut animations = Vec::new();
        let mut transform = Transform3D::IDENTITY;
        let mut opacity = 1.0_f32;

        match bend.kind {
            RetainedBendKind::DesktopSwitch {
                style,
                direction,
                leaving,
                since_micros,
                duration_micros,
                start_progress,
                interactive_progress,
            } => {
                let side = if leaving { -direction } else { direction };
                let away_start = if leaving {
                    start_progress
                } else {
                    1.0 - start_progress
                };
                let away_end = if leaving { 1.0 } else { 0.0 };
                if let Some(progress) = interactive_progress {
                    let away = if leaving { progress } else { 1.0 - progress };
                    match style {
                        SwitchStyle::Slide | SwitchStyle::Unknown => {
                            transform = Transform3D::translation(
                                side * away * (output_width + 32.0),
                                0.0,
                                0.0,
                            );
                        }
                        SwitchStyle::Cube => {
                            let angle = side * away * std::f32::consts::FRAC_PI_2;
                            transform = Transform3D::rotation_y(angle);
                        }
                        SwitchStyle::Warp => {
                            opacity = (1.0 - away * away).clamp(0.0, 1.0);
                            let sc = (1.0 - 0.25 * away).max(0.1);
                            transform = Transform3D::scale(sc, sc, 1.0);
                        }
                        SwitchStyle::Triptych => {
                            opacity = (1.0 - away * away).clamp(0.0, 1.0);
                            let angle = side * away * (0.38 * std::f32::consts::PI);
                            let sc = (1.0 - 0.14 * away).max(0.2);
                            transform = Transform3D::scale(sc, sc, 1.0)
                                .then(Transform3D::rotation_y(angle));
                        }
                    }
                } else if !reduced_motion && duration_micros > 0 {
                    let start_ns = since_micros.saturating_mul(1_000);
                    let dur_ns = duration_micros.saturating_mul(1_000);
                    match style {
                        SwitchStyle::Slide | SwitchStyle::Unknown => {
                            push_scalar_keyframe_if_moving(
                                &mut animations,
                                AnimatableProperty::TranslationX,
                                side * away_start * (output_width + 32.0),
                                side * away_end * (output_width + 32.0),
                                start_ns,
                                dur_ns,
                                AnimationCurve::EaseOut,
                            );
                        }
                        SwitchStyle::Cube => {
                            push_scalar_keyframe_if_moving(
                                &mut animations,
                                AnimatableProperty::RotationY,
                                side * away_start * std::f32::consts::FRAC_PI_2,
                                side * away_end * std::f32::consts::FRAC_PI_2,
                                start_ns,
                                dur_ns,
                                AnimationCurve::EaseInOut,
                            );
                        }
                        SwitchStyle::Warp => {
                            push_scalar_keyframe_if_moving(
                                &mut animations,
                                AnimatableProperty::Opacity,
                                (1.0 - away_start * away_start).clamp(0.0, 1.0),
                                (1.0 - away_end * away_end).clamp(0.0, 1.0),
                                start_ns,
                                dur_ns,
                                AnimationCurve::EaseOut,
                            );
                            push_scalar_keyframe_if_moving(
                                &mut animations,
                                AnimatableProperty::ScaleX,
                                (1.0 - 0.25 * away_start).max(0.1),
                                (1.0 - 0.25 * away_end).max(0.1),
                                start_ns,
                                dur_ns,
                                AnimationCurve::EaseOut,
                            );
                        }
                        SwitchStyle::Triptych => {
                            push_scalar_keyframe_if_moving(
                                &mut animations,
                                AnimatableProperty::Opacity,
                                (1.0 - away_start * away_start).clamp(0.0, 1.0),
                                (1.0 - away_end * away_end).clamp(0.0, 1.0),
                                start_ns,
                                dur_ns,
                                AnimationCurve::EaseInOut,
                            );
                            push_scalar_keyframe_if_moving(
                                &mut animations,
                                AnimatableProperty::RotationY,
                                side * away_start * (0.38 * std::f32::consts::PI),
                                side * away_end * (0.38 * std::f32::consts::PI),
                                start_ns,
                                dur_ns,
                                AnimationCurve::EaseInOut,
                            );
                            push_scalar_keyframe_if_moving(
                                &mut animations,
                                AnimatableProperty::ScaleX,
                                (1.0 - 0.14 * away_start).max(0.2),
                                (1.0 - 0.14 * away_end).max(0.2),
                                start_ns,
                                dur_ns,
                                AnimationCurve::EaseInOut,
                            );
                        }
                    }
                }
            }
        }

        if animations.is_empty()
            && transform == Transform3D::IDENTITY
            && (opacity - 1.0).abs() < 1e-4
        {
            continue;
        }
        let group_id = b.alloc_id(TAG_WINDOW_MOTION, window.id);
        if let Some(group) = b.push_group(
            group_id,
            GroupSpec {
                transform,
                clip: None,
                opacity,
                tile_cache: TileCacheHint::Dynamic,
                children: Vec::new(),
                animations,
            },
        ) {
            out.push(group);
        }
    }
}

fn emit_title_bar_live_nodes(
    b: &mut TreeBuilder,
    state: &DesktopState,
    sweep: Option<TitleSweepSnapshot>,
    reduced_motion: bool,
    out: &mut Vec<NodeId>,
) {
    if !super::title_bar_live::title_live_enabled() {
        return;
    }
    let accent = straight_rgba_from_premultiplied(seed_rgba());

    if let Some(sweep) = sweep {
        if !reduced_motion {
            if let Some(title_rect) = state
                .windows
                .iter()
                .find(|w| w.id == sweep.window && w.mapped && w.presentation.shown)
                .and_then(window_title_bar)
            {
                let sweep_w = (title_rect.width as f32 * 0.25).clamp(16.0, 120.0);
                let bounds = RectF::new(
                    title_rect.x as f32,
                    title_rect.y as f32,
                    sweep_w,
                    title_rect.height.max(1) as f32,
                );
                let id = b.alloc_id(TAG_TITLE_SWEEP, sweep.window);
                let start_ns = sweep.since_micros.saturating_mul(1_000);
                let duration_ns = sweep.duration_micros.saturating_mul(1_000);
                let travel = (title_rect.width as f32 - sweep_w).max(1.0);
                let mut node = SceneNode::new(
                    id,
                    NodeKind::SdfBox {
                        bounds,
                        corners: square_corners(),
                        fill: BoxFill::Solid(accent),
                        border_width: 0.0,
                        border_color: ColorRgba::TRANSPARENT,
                        shadow: None,
                    },
                );
                node.animations.push(AnimationBinding {
                    property: AnimatableProperty::TranslationX,
                    track: AnimationTrack::Keyframes {
                        start_time_ns: start_ns,
                        duration_ns,
                        loop_mode: LoopMode::Once,
                        keyframes: vec![
                            Keyframe {
                                offset: 0.0,
                                value: AnimationValue::Scalar(0.0),
                                curve: AnimationCurve::EaseInOut,
                            },
                            Keyframe {
                                offset: 1.0,
                                value: AnimationValue::Scalar(travel),
                                curve: AnimationCurve::Linear,
                            },
                        ],
                        reduce_motion_snap: true,
                    },
                });
                node.animations.push(AnimationBinding {
                    property: AnimatableProperty::Opacity,
                    track: AnimationTrack::Keyframes {
                        start_time_ns: start_ns,
                        duration_ns,
                        loop_mode: LoopMode::Once,
                        keyframes: vec![
                            Keyframe {
                                offset: 0.0,
                                value: AnimationValue::Scalar(0.0),
                                curve: AnimationCurve::EaseOut,
                            },
                            Keyframe {
                                offset: 0.5,
                                value: AnimationValue::Scalar(0.65),
                                curve: AnimationCurve::EaseIn,
                            },
                            Keyframe {
                                offset: 1.0,
                                value: AnimationValue::Scalar(0.0),
                                curve: AnimationCurve::Linear,
                            },
                        ],
                        reduce_motion_snap: true,
                    },
                });
                if let Some(leaf) = b.push_leaf(node) {
                    out.push(leaf);
                }
            }
        }
    }

    for window in &state.windows {
        if !window.mapped || !window.presentation.shown {
            continue;
        }
        let Some(title_rect) = window_title_bar(window) else {
            continue;
        };
        let trace = super::title_bar_live::title_trace(state, window);
        let Some(&latest) = trace.last() else {
            continue;
        };
        let ratio = f32::from(latest) / 255.0;
        let bar_h = ((title_rect.height.max(4) as f32 - 4.0) * ratio).max(1.0);
        let bounds = RectF::new(
            (title_rect.right() - 12).max(title_rect.x) as f32,
            (title_rect.bottom() as f32 - 2.0 - bar_h).max(title_rect.y as f32),
            4.0,
            bar_h,
        );
        let id = b.alloc_id(TAG_TITLE_TRACE, window.id);
        let node = SceneNode::new(
            id,
            NodeKind::SdfBox {
                bounds,
                corners: square_corners(),
                fill: BoxFill::Solid(accent),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        );
        if let Some(leaf) = b.push_leaf(node) {
            out.push(leaf);
        }
    }
}

fn emit_pointer_flair_nodes(
    b: &mut TreeBuilder,
    flair: &RetainedPointerFlairSnapshot,
    reduced_motion: bool,
    out: &mut Vec<NodeId>,
) {
    if let Some(reticle) = flair.reticle {
        let target_w = (reticle.target[2] - reticle.target[0]).max(1.0);
        let target_h = (reticle.target[3] - reticle.target[1]).max(1.0);
        let bounds = RectF::new(reticle.target[0], reticle.target[1], target_w, target_h);
        let id = b.alloc_id(TAG_FLAIR_RETICLE, 1);
        let colour = straight_rgba(reticle.colour);
        let mut node = SceneNode::new(
            id,
            NodeKind::SdfBox {
                bounds,
                corners: square_corners(),
                fill: BoxFill::Solid(ColorRgba::TRANSPARENT),
                border_width: reticle.width.max(0.5),
                border_color: colour,
                shadow: None,
            },
        );
        if !reduced_motion && !flair.reduced_motion && reticle.moving {
            let start_ns = reticle.since_micros.saturating_mul(1_000);
            if let Some(from) = reticle.from {
                let from_w = (from[2] - from[0]).max(1.0);
                let from_h = (from[3] - from[1]).max(1.0);
                let stiffness = 360.0_f32;
                let damping = 30.0_f32;
                let make_spring = |from_v: f32, to_v: f32| AnimationTrack::Spring {
                    start_time_ns: start_ns,
                    spec: SpringSpec {
                        from: from_v,
                        to: to_v,
                        initial_velocity: 0.0,
                        stiffness,
                        damping,
                        mass: 1.0,
                        settle_epsilon: 0.2,
                    },
                    reduce_motion_snap: true,
                };
                node.animations.push(AnimationBinding {
                    property: AnimatableProperty::BoundsX,
                    track: make_spring(from[0], reticle.target[0]),
                });
                node.animations.push(AnimationBinding {
                    property: AnimatableProperty::BoundsY,
                    track: make_spring(from[1], reticle.target[1]),
                });
                node.animations.push(AnimationBinding {
                    property: AnimatableProperty::BoundsWidth,
                    track: make_spring(from_w, target_w),
                });
                node.animations.push(AnimationBinding {
                    property: AnimatableProperty::BoundsHeight,
                    track: make_spring(from_h, target_h),
                });
            }
            node.animations.push(AnimationBinding {
                property: AnimatableProperty::Opacity,
                track: AnimationTrack::Live {
                    source: seeddesk_scene::LiveSource::PointerDistanceToNodeCenter,
                    scale: -0.002,
                    bias: 1.0,
                    min: Some(0.35),
                    max: Some(1.0),
                },
            });
        }
        if let Some(leaf) = b.push_leaf(node) {
            out.push(leaf);
        }
    }

    // Reactive pointer trail anchor bound to LiveSource::Pointer* signals, which are event-driven
    // (not time-driven).
    // They report has_active_animations == false when idle while smoothly tracking pointer motion
    // at 144+ Hz on the renderer side.
    if flair.trail_enabled && !reduced_motion && !flair.reduced_motion {
        let side = flair.trail_width.max(2.0);
        let half = side * 0.5;
        let leaf_id = b.alloc_id(TAG_FLAIR_TRAIL, 1);
        let leaf = SceneNode::new(
            leaf_id,
            NodeKind::SdfBox {
                bounds: RectF::new(-half, -half, side, side),
                corners: [CornerSpec::Radius(half); 4],
                fill: BoxFill::Solid(straight_rgba(flair.trail_colour)),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        );
        if let Some(child_id) = b.push_leaf(leaf) {
            let group_id = b.alloc_id(TAG_FLAIR_TRAIL, 2);
            let mut bindings = vec![
                AnimationBinding {
                    property: AnimatableProperty::TranslationX,
                    track: AnimationTrack::Live {
                        source: seeddesk_scene::LiveSource::PointerX,
                        scale: 1.0,
                        bias: 0.0,
                        min: None,
                        max: None,
                    },
                },
                AnimationBinding {
                    property: AnimatableProperty::TranslationY,
                    track: AnimationTrack::Live {
                        source: seeddesk_scene::LiveSource::PointerY,
                        scale: 1.0,
                        bias: 0.0,
                        min: None,
                        max: None,
                    },
                },
                AnimationBinding {
                    property: AnimatableProperty::ScaleX,
                    track: AnimationTrack::Live {
                        source: seeddesk_scene::LiveSource::PointerVelocityX,
                        scale: 0.0005,
                        bias: 1.0,
                        min: Some(0.5),
                        max: Some(2.5),
                    },
                },
                AnimationBinding {
                    property: AnimatableProperty::ScaleY,
                    track: AnimationTrack::Live {
                        source: seeddesk_scene::LiveSource::PointerVelocityY,
                        scale: 0.0005,
                        bias: 1.0,
                        min: Some(0.5),
                        max: Some(2.5),
                    },
                },
            ];
            if flair.active_trail_points > 0 {
                bindings.push(AnimationBinding {
                    property: AnimatableProperty::Opacity,
                    track: AnimationTrack::Live {
                        source: seeddesk_scene::LiveSource::TimeSeconds,
                        scale: 0.0,
                        bias: 1.0,
                        min: Some(0.0),
                        max: Some(1.0),
                    },
                });
            }
            if let Some(group) = b.push_group(
                group_id,
                GroupSpec {
                    transform: Transform3D::IDENTITY,
                    clip: None,
                    opacity: 1.0,
                    tile_cache: TileCacheHint::Dynamic,
                    children: vec![child_id],
                    animations: bindings,
                },
            ) {
                out.push(group);
            }
        }
    }

    if !reduced_motion && !flair.reduced_motion {
        for burst in &flair.bursts {
            let span = burst.extent.max(1.0);
            let side = span * 2.0;
            let bounds = RectF::new(burst.at[0] - span, burst.at[1] - span, side, side);
            let id = b.alloc_id(TAG_FLAIR_BURST, burst.since_micros);
            let colour = straight_rgba(burst.colour);
            let mut node = SceneNode::new(
                id,
                NodeKind::SdfBox {
                    bounds,
                    corners: [CornerSpec::Radius(span); 4],
                    fill: BoxFill::Solid(ColorRgba::TRANSPARENT),
                    border_width: burst.width.max(1.0),
                    border_color: colour,
                    shadow: None,
                },
            );
            if burst.duration_micros > 0 {
                let start_ns = burst.since_micros.saturating_mul(1_000);
                let duration_ns = burst.duration_micros.saturating_mul(1_000);
                for prop in [AnimatableProperty::ScaleX, AnimatableProperty::ScaleY] {
                    node.animations.push(AnimationBinding {
                        property: prop,
                        track: AnimationTrack::Keyframes {
                            start_time_ns: start_ns,
                            duration_ns,
                            loop_mode: LoopMode::Once,
                            keyframes: vec![
                                Keyframe {
                                    offset: 0.0,
                                    value: AnimationValue::Scalar(0.2),
                                    curve: AnimationCurve::EaseOut,
                                },
                                Keyframe {
                                    offset: 1.0,
                                    value: AnimationValue::Scalar(1.0),
                                    curve: AnimationCurve::Linear,
                                },
                            ],
                            reduce_motion_snap: true,
                        },
                    });
                }
                node.animations.push(AnimationBinding {
                    property: AnimatableProperty::Opacity,
                    track: AnimationTrack::Keyframes {
                        start_time_ns: start_ns,
                        duration_ns,
                        loop_mode: LoopMode::Once,
                        keyframes: vec![
                            Keyframe {
                                offset: 0.0,
                                value: AnimationValue::Scalar(1.0),
                                curve: AnimationCurve::EaseOut,
                            },
                            Keyframe {
                                offset: 1.0,
                                value: AnimationValue::Scalar(0.0),
                                curve: AnimationCurve::Linear,
                            },
                        ],
                        reduce_motion_snap: true,
                    },
                });
            }
            if let Some(leaf) = b.push_leaf(node) {
                out.push(leaf);
            }
        }
    }
}

fn particle_layer(
    a: &mut SceneAssembler<'_>,
    inputs: &VisibleBuildInputs<'_>,
    emitters: &[ParticleEmitter],
    desktop_rect: RectF,
    (segment, group): (usize, NodeId),
    layer: ParticleLayer,
) {
    if !inputs.allow_particles
        || desktop_rect.is_empty()
        || !emitters.iter().any(|emitter| emitter.layer == layer)
    {
        return;
    }
    let children = a.segment(segment, SegmentInputs::Dynamic, |b, out| {
        emit_particle_passes(b, emitters, layer, desktop_rect, inputs.reduced_motion, out);
    });
    a.layer(group, TileCacheHint::Dynamic, children, &[segment]);
}

fn emit_particle_passes(
    b: &mut TreeBuilder,
    emitters: &[ParticleEmitter],
    layer: ParticleLayer,
    desktop_rect: RectF,
    reduced_motion: bool,
    out: &mut Vec<NodeId>,
) {
    let shader_id = material_shader_id(PARTICLES_MATERIAL_URI);
    for emitter in emitters.iter().filter(|emitter| emitter.layer == layer) {
        let id = b.alloc_id(TAG_PARTICLE_PASS, emitter.id);
        let mut uniforms = [0.0_f32; EFFECT_PARAMETER_COUNT];
        let (ox, oy, ow, oh) = match &emitter.spawn {
            ParticleSpawn::Point { at } => (
                scene_units_to_px_i32(at[0]),
                scene_units_to_px_i32(at[1]),
                0.0,
                0.0,
            ),
            ParticleSpawn::Line { from, to } => (
                scene_units_to_px_i32(from[0]),
                scene_units_to_px_i32(from[1]),
                scene_units_to_px_i32(to[0] - from[0]),
                scene_units_to_px_i32(to[1] - from[1]),
            ),
            ParticleSpawn::Edges { rectangle, .. } | ParticleSpawn::Area { rectangle } => {
                let r = scene_rect_to_rect_f(*rectangle);
                (r.x, r.y, r.width, r.height)
            }
        };
        uniforms[0] = ox;
        uniforms[1] = oy;
        uniforms[2] = ow;
        uniforms[3] = oh;
        uniforms[4] = f32::from(emitter.burst);
        uniforms[5] = emitter.life_micros[1] as f32 / 1_000_000.0;
        uniforms[6] = scene_units_to_px_u32(emitter.speed[0]);
        uniforms[7] = scene_units_to_px_u32(emitter.speed[1]);
        uniforms[8] = emitter.direction as f32 / 1_000.0;
        uniforms[9] = emitter.spread as f32 / 1_000.0;
        uniforms[10] = scene_units_to_px_i32(emitter.gravity[0]);
        uniforms[11] = scene_units_to_px_i32(emitter.gravity[1]);
        if let Some(&first_color) = emitter.colours.first() {
            let c = straight_rgba(first_color);
            uniforms[12] = c.0[0];
            uniforms[13] = c.0[1];
            uniforms[14] = c.0[2];
        }
        let mut node = SceneNode::new(
            id,
            NodeKind::MaterialPass {
                bounds: desktop_rect,
                shader_id,
                uniforms,
                inputs: Vec::new(),
                ping_pong_id: None,
                quality_cost: 20,
            },
        );
        if !reduced_motion {
            keep_drawing_with_the_clock(&mut node, 15);
        }
        if let Some(leaf) = b.push_leaf(node) {
            out.push(leaf);
        }
    }
}

fn track_is_active(track: &AnimationTrack, now_ns: u64, reduce_motion: bool) -> bool {
    match track {
        AnimationTrack::Keyframes {
            start_time_ns,
            duration_ns,
            loop_mode,
            keyframes,
            reduce_motion_snap: _,
        } => {
            if keyframes.is_empty() || reduce_motion {
                return false;
            }
            if *duration_ns == 0 {
                return now_ns < *start_time_ns;
            }
            if now_ns < *start_time_ns {
                return true;
            }
            let elapsed = now_ns - *start_time_ns;
            match *loop_mode {
                LoopMode::Once => elapsed < *duration_ns,
                LoopMode::Repeat { count: None } | LoopMode::PingPong { count: None } => true,
                LoopMode::Repeat { count: Some(0) } | LoopMode::PingPong { count: Some(0) } => {
                    false
                }
                LoopMode::Repeat { count: Some(n) } | LoopMode::PingPong { count: Some(n) } => {
                    elapsed < duration_ns.saturating_mul(u64::from(n))
                }
            }
        }
        AnimationTrack::Spring {
            start_time_ns,
            spec,
            reduce_motion_snap: _,
        } => {
            if reduce_motion {
                return false;
            }
            if now_ns < *start_time_ns {
                return true;
            }
            let elapsed_s = (now_ns - *start_time_ns) as f64 / 1_000_000_000.0;
            !spec.is_settled(elapsed_s)
        }
        AnimationTrack::Live { source, .. } => {
            matches!(source, seeddesk_scene::LiveSource::TimeSeconds) && !reduce_motion
        }
    }
}

fn nodes_structurally_equal(a: &SceneNode, b: &SceneNode) -> bool {
    a.id == b.id
        && a.visible == b.visible
        && a.kind == b.kind
        && a.animations == b.animations
        && a.shown_text == b.shown_text
        && a.control_anchor == b.control_anchor
}

fn full_reset_batch(scene: &BuiltScene, scene_id: SceneId, sequence: u64) -> SceneDeltaBatch {
    let mut deltas = Vec::with_capacity(scene.len().saturating_add(3));
    deltas.push(SceneDelta::Reset { scene_id });
    deltas.extend(scene.nodes().cloned().map(SceneDelta::UpsertNode));
    deltas.push(SceneDelta::SetRoot(Some(scene.root.id)));
    deltas.push(SceneDelta::Commit { sequence });
    SceneDeltaBatch {
        scene_id,
        sequence,
        deltas,
    }
}

/// Emits a minimal SceneDeltaBatch from prev to next while preserving SceneTree::apply_batch
/// child-existence and acyclicity invariants at every step.
/// Shared Arc::ptr_eq segments are skipped without inspecting their nodes.
fn diff_scenes(
    prev: &BuiltScene,
    next: &BuiltScene,
    scene_id: SceneId,
    sequence: u64,
) -> SceneDeltaBatch {
    let mut deltas = Vec::new();
    let mut removed = Vec::new();

    // 1. Added or modified segment nodes, children before parents.
    for (prev_segment, next_segment) in prev.segments.iter().zip(next.segments.iter()) {
        match (prev_segment, next_segment) {
            (Some(p), Some(n)) if Arc::ptr_eq(p, n) => {}
            (None, None) => {}
            (Some(p), None) => removed.extend(p.nodes.iter().map(|node| node.id)),
            (None, Some(n)) => deltas.extend(n.nodes.iter().cloned().map(SceneDelta::UpsertNode)),
            (Some(p), Some(n)) => {
                let before: std::collections::HashMap<NodeId, &SceneNode, IdHashing> =
                    p.nodes.iter().map(|node| (node.id, node)).collect();
                for node in &n.nodes {
                    match before.get(&node.id) {
                        None => deltas.push(SceneDelta::UpsertNode(node.clone())),
                        Some(previous) => emit_minimal_node_diff(previous, node, &mut deltas),
                    }
                }
                let after: std::collections::HashSet<NodeId, IdHashing> =
                    n.nodes.iter().map(|node| node.id).collect();
                removed.extend(
                    p.nodes
                        .iter()
                        .map(|node| node.id)
                        .filter(|id| !after.contains(id)),
                );
            }
        }
    }

    // 2. Layer groups, then the root, once every child they list exists.
    for layer in &next.layers {
        match prev.layers.iter().find(|previous| previous.id == layer.id) {
            None => deltas.push(SceneDelta::UpsertNode(layer.clone())),
            Some(previous) => emit_minimal_node_diff(previous, layer, &mut deltas),
        }
    }
    removed.extend(
        prev.layers
            .iter()
            .map(|layer| layer.id)
            .filter(|id| !next.layers.iter().any(|layer| layer.id == *id)),
    );
    emit_minimal_node_diff(&prev.root, &next.root, &mut deltas);

    // 3. Removed nodes, after surviving parents dropped references to them.
    deltas.extend(removed.into_iter().map(SceneDelta::RemoveNode));

    deltas.push(SceneDelta::Commit { sequence });
    SceneDeltaBatch {
        scene_id,
        sequence,
        deltas,
    }
}

fn emit_minimal_node_diff(prev: &SceneNode, next: &SceneNode, deltas: &mut Vec<SceneDelta>) {
    if nodes_structurally_equal(prev, next) {
        return;
    }
    let meta_same =
        prev.shown_text == next.shown_text && prev.control_anchor == next.control_anchor;
    if meta_same && prev.kind == next.kind {
        let vis_diff = prev.visible != next.visible;
        let anim_diff = prev.animations != next.animations;
        if vis_diff && !anim_diff {
            deltas.push(SceneDelta::SetVisible {
                node: next.id,
                visible: next.visible,
            });
            return;
        }
        if anim_diff && !vis_diff {
            deltas.push(SceneDelta::SetAnimations {
                node: next.id,
                animations: next.animations.clone(),
            });
            return;
        }
        if vis_diff && anim_diff {
            deltas.push(SceneDelta::SetVisible {
                node: next.id,
                visible: next.visible,
            });
            deltas.push(SceneDelta::SetAnimations {
                node: next.id,
                animations: next.animations.clone(),
            });
            return;
        }
    }

    if meta_same && prev.visible == next.visible && prev.animations == next.animations {
        match (&prev.kind, &next.kind) {
            (
                NodeKind::Group {
                    transform: pt,
                    clip: pc,
                    opacity: po,
                    tile_cache: ptc,
                    children: pch,
                },
                NodeKind::Group {
                    transform: nt,
                    clip: nc,
                    opacity: no,
                    tile_cache: ntc,
                    children: nch,
                },
            ) if pc == nc && ptc == ntc => {
                let t_diff = pt != nt;
                let o_diff = po != no;
                let c_diff = pch != nch;
                if t_diff || o_diff || c_diff {
                    if t_diff {
                        deltas.push(SceneDelta::SetTransform {
                            node: next.id,
                            transform: *nt,
                        });
                    }
                    if o_diff {
                        deltas.push(SceneDelta::SetOpacity {
                            node: next.id,
                            opacity: *no,
                        });
                    }
                    if c_diff {
                        deltas.push(SceneDelta::SetChildren {
                            parent: next.id,
                            children: nch.clone(),
                        });
                    }
                    return;
                }
            }
            (
                NodeKind::ExternalSurface {
                    bounds: pb,
                    surface_id: ps,
                    buffer_id: pbuf,
                    source_rect: psr,
                    opacity: po,
                    color_description_id: pcd,
                },
                NodeKind::ExternalSurface {
                    bounds: nb,
                    surface_id: ns,
                    buffer_id: nbuf,
                    source_rect: nsr,
                    opacity: no,
                    color_description_id: ncd,
                },
            ) if pb == nb && ps == ns && pbuf == nbuf && psr == nsr && pcd == ncd && po != no => {
                deltas.push(SceneDelta::SetOpacity {
                    node: next.id,
                    opacity: *no,
                });
                return;
            }
            _ => {}
        }
    }

    deltas.push(SceneDelta::UpsertNode(next.clone()));
}

/// Holds uniform slot at its own value via a clock binding purely to signal liveness while the
/// renderer supplies mp.time/clock.
/// Writing the clock into the slot would overwrite parameters (like living-background rain), and an
/// f32 uptime would step by milliseconds.
fn keep_drawing_with_the_clock(node: &mut SceneNode, slot: u8) {
    let value = match &node.kind {
        NodeKind::MaterialPass { uniforms, .. } => uniforms[usize::from(slot)],
        _ => 0.0,
    };
    node.animations.push(AnimationBinding {
        property: AnimatableProperty::Uniform(slot),
        track: AnimationTrack::Live {
            source: seeddesk_scene::LiveSource::TimeSeconds,
            scale: 0.0,
            bias: value,
            min: None,
            max: None,
        },
    });
}

fn push_scalar_keyframe_if_moving(
    out: &mut Vec<AnimationBinding>,
    property: AnimatableProperty,
    from: f32,
    to: f32,
    start_time_ns: u64,
    duration_ns: u64,
    curve: AnimationCurve,
) {
    if !from.is_finite() || !to.is_finite() || (from - to).abs() < 1e-4 {
        return;
    }
    out.push(AnimationBinding {
        property,
        track: AnimationTrack::Keyframes {
            start_time_ns,
            duration_ns,
            loop_mode: LoopMode::Once,
            keyframes: vec![
                Keyframe {
                    offset: 0.0,
                    value: AnimationValue::Scalar(from),
                    curve,
                },
                Keyframe {
                    offset: 1.0,
                    value: AnimationValue::Scalar(to),
                    curve: AnimationCurve::Linear,
                },
            ],
            reduce_motion_snap: true,
        },
    });
}

fn convert_easing(easing: ThemeEasing) -> AnimationCurve {
    match easing {
        ThemeEasing::Curve(ThemeCurve::Linear) => AnimationCurve::Linear,
        ThemeEasing::Curve(ThemeCurve::EaseOutQuad)
        | ThemeEasing::Curve(ThemeCurve::EaseOutCubic) => AnimationCurve::EaseOut,
        ThemeEasing::Curve(ThemeCurve::Smoothstep) => AnimationCurve::EaseInOut,
        ThemeEasing::CubicBezier([x1, y1, x2, y2]) => {
            AnimationCurve::CubicBezier { x1, y1, x2, y2 }
        }
    }
}

fn magnification_transform(state: &DesktopState) -> Transform3D {
    let Some(percent) = state.appearance.zoom_percent.filter(|&p| p > 100) else {
        return Transform3D::IDENTITY;
    };
    let factor = (percent as f32 / 100.0).clamp(1.0, 16.0);
    let anchor = state.appearance.zoom_anchor.map_or(
        [state.pointer.x as f32, state.pointer.y as f32],
        |rect| {
            [
                rect.x as f32 + rect.width as f32 * 0.5,
                rect.y as f32 + rect.height as f32 * 0.5,
            ]
        },
    );
    Transform3D::translation(anchor[0], anchor[1], 0.0)
        .then(Transform3D::scale(factor, factor, 1.0))
        .then(Transform3D::translation(-anchor[0], -anchor[1], 0.0))
}

fn desktop_bounds(outputs: &[Rect]) -> RectF {
    outputs
        .iter()
        .copied()
        .map(logical_rect_to_rect_f)
        .filter(|r| !r.is_empty())
        .reduce(RectF::union)
        .unwrap_or(RectF::EMPTY)
}

fn logical_rect_to_rect_f(rect: Rect) -> RectF {
    RectF::new(
        rect.x as f32,
        rect.y as f32,
        rect.width.max(0) as f32,
        rect.height.max(0) as f32,
    )
}

fn scene_units_to_px_i32(units: i32) -> f32 {
    units as f32 / SCENE_UNITS_PER_PIXEL as f32
}

fn scene_units_to_px_u32(units: u32) -> f32 {
    units as f32 / SCENE_UNITS_PER_PIXEL as f32
}

fn scene_rect_to_rect_f(rect: SceneRect) -> RectF {
    RectF::new(
        scene_units_to_px_i32(rect.x),
        scene_units_to_px_i32(rect.y),
        scene_units_to_px_i32(rect.width.max(0)),
        scene_units_to_px_i32(rect.height.max(0)),
    )
}

fn square_corners() -> [CornerSpec; 4] {
    [CornerSpec::Square; 4]
}

fn convert_corners(corners: [BoxCorner; 4]) -> [CornerSpec; 4] {
    corners.map(|c| match c {
        BoxCorner::Square => CornerSpec::Square,
        BoxCorner::Radius(sz) => CornerSpec::Radius(scene_units_to_px_u32(sz)),
        BoxCorner::Cut(sz) => CornerSpec::Cut(scene_units_to_px_u32(sz)),
        BoxCorner::Scoop(sz) => CornerSpec::Scoop(scene_units_to_px_u32(sz)),
    })
}

fn convert_box_fill(fill: &ProtocolBoxFill) -> BoxFill {
    match fill {
        ProtocolBoxFill::Solid { rgba } => BoxFill::Solid(straight_rgba(*rgba)),
        ProtocolBoxFill::Linear { start, end, colors } => BoxFill::LinearGradient {
            start: [
                scene_units_to_px_i32(start[0]),
                scene_units_to_px_i32(start[1]),
            ],
            end: [scene_units_to_px_i32(end[0]), scene_units_to_px_i32(end[1])],
            from: straight_rgba(colors[0]),
            to: straight_rgba(colors[1]),
        },
        ProtocolBoxFill::Radial {
            center,
            radius: span,
            colors,
        } => {
            let grad_span = scene_units_to_px_u32(*span).max(0.0);
            BoxFill::RadialGradient {
                center: [
                    scene_units_to_px_i32(center[0]),
                    scene_units_to_px_i32(center[1]),
                ],
                radius: grad_span,
                from: straight_rgba(colors[0]),
                to: straight_rgba(colors[1]),
            }
        }
    }
}

fn convert_box_shadow(shadow: &ProtocolBoxShadow) -> BoxShadow {
    let blur_px = scene_units_to_px_u32(shadow.blur_radius).max(0.0);
    BoxShadow {
        offset: [
            scene_units_to_px_i32(shadow.offset[0]),
            scene_units_to_px_i32(shadow.offset[1]),
        ],
        blur_radius: blur_px,
        spread: 0.0,
        color: straight_rgba(shadow.rgba),
    }
}

fn straight_rgba(rgba: [u8; 4]) -> ColorRgba {
    ColorRgba([
        f32::from(rgba[0]) / 255.0,
        f32::from(rgba[1]) / 255.0,
        f32::from(rgba[2]) / 255.0,
        f32::from(rgba[3]) / 255.0,
    ])
}

fn straight_rgba_from_premultiplied(rgba: [u8; 4]) -> ColorRgba {
    let a = f32::from(rgba[3]) / 255.0;
    if a <= 0.0 {
        return ColorRgba::TRANSPARENT;
    }
    ColorRgba([
        (f32::from(rgba[0]) / 255.0 / a).clamp(0.0, 1.0),
        (f32::from(rgba[1]) / 255.0 / a).clamp(0.0, 1.0),
        (f32::from(rgba[2]) / 255.0 / a).clamp(0.0, 1.0),
        a.clamp(0.0, 1.0),
    ])
}

pub(super) fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn combine_hash(a: u64, b: u64) -> u64 {
    let mut h = a ^ b.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

fn rect_key(rect: SceneRect) -> u64 {
    let a = (u64::from(rect.x as u32) << 32) | u64::from(rect.y as u32);
    let b = (u64::from(rect.width as u32) << 32) | u64::from(rect.height as u32);
    combine_hash(a, b)
}

fn area_key(x: i32, y: i32, w: i32, h: i32) -> u64 {
    let a = (u64::from(x as u32) << 32) | u64::from(y as u32);
    let b = (u64::from(w as u32) << 32) | u64::from(h as u32);
    combine_hash(a, b)
}

fn solid_rect_key(rect: SceneRect, pointer_opaque: bool) -> u64 {
    combine_hash(rect_key(rect), u64::from(pointer_opaque))
}

pub(super) fn mix_tagged_id(tag: u8, segment: usize, raw_key: u64, occ: u32) -> u64 {
    const BODY_BITS: u32 = 56 - SEGMENT_BITS;
    let body = combine_hash(raw_key, u64::from(occ)) & ((1 << BODY_BITS) - 1);
    (u64::from(tag) << 56) | ((segment as u64) << BODY_BITS) | body
}

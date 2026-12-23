//! Zero-I/O `"seeddesk_theme_v1"` WebAssembly host interface for Theme Bundles 2.0.
//!
//! Theme modules may read bounded frame inputs and emit visual-only scene
//! decorations (`Group`, `SdfBox`, `Image`, `MaterialPass`, `Mesh3D`), plus
//! strictly `DecorationLayer::Background`-only decorative `GlyphRun` lines
//! and bounded `VectorPath`s during `world_render_output`, and a world module
//! may write bounded float data textures. Deliberately no host imports exist for
//! non-background `GlyphRun`, `ShownLine`, `ShownTextMeta`,
//! `ControlAnchorNode`, `ExternalSurface`, `BackdropBlur`, filesystem,
//! network, clocks, or OS syscalls.

use std::sync::Arc;

use anyhow::Context;
use seeddesk_scene::{
    BoxFill, ColorRgba, CornerSpec, ImageSampling, MaterialInput, MaterialRef, NodeId, NodeKind,
    RectF, ResourceId, SceneNode, ShaderId, TileCacheHint, Transform3D, Vertex3D,
};
use wasmi::{AsContext, AsContextMut};

use crate::sandbox::anti_spoof::SandboxPlanePolicy;
use crate::sandbox::chrome_slots::{ChromeSlot, CHROME_SLOT_INFO_BYTES};
use crate::sandbox::data_textures::{
    check_data_texture_request, decode_data_texture, PendingDataTextures,
};
use crate::sandbox::events::WorldEvent;
use crate::sandbox::mesh3d_buffers::{
    decode_mesh3d, Mesh3dBytes, Mesh3dCounts, SANDBOX_MESH3D_DESCRIPTOR_BYTES,
    SANDBOX_MESH3D_INDEX_BYTES, SANDBOX_MESH3D_LIGHT_BYTES, SANDBOX_MESH3D_VERTEX_BYTES,
};
use crate::sandbox::synth::{StepVoices, SynthAnswer, SynthRequest};
use crate::sandbox::text_decor::{
    build_background_glyph_run_node, clamp_font_px, measure_background_text, shape_background_text,
    unpack_rgba_u32, validate_decorative_text, MAX_SANDBOX_BG_TEXT_CHARS_PER_FRAME,
    MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME, MAX_SANDBOX_TEXT_LINE_BYTES, MAX_TEXT_MEASURE_BYTES,
};
use crate::sandbox::vector_paths::{
    check_vector_budget, decode_vector_path, VectorPathStyle, HOST_FUEL_VECTOR_COMMAND,
    SANDBOX_VECTOR_COMMAND_BYTES,
};
use crate::sandbox::world_vm::WorldWakeState;
use crate::vector::{MAX_VECTOR_SCALE, MIN_VECTOR_SCALE};
use crate::wgsl::ShaderCostReport;

/// The only WebAssembly import module namespace exposed to theme modules.
pub const HOST_MODULE_NAME: &str = "seeddesk_theme_v1";

/// Frozen public version of the `"seeddesk_theme_v1"` WebAssembly ABI.
pub const THEME_WASM_ABI_VERSION: u32 = 1;

const _: () = {
    const EXPECTED_MODULE: &[u8] = b"seeddesk_theme_v1";
    let actual = HOST_MODULE_NAME.as_bytes();
    assert!(THEME_WASM_ABI_VERSION == 1);
    assert!(seeddesk_appearance::appearance::theme::bundle::BUNDLE_SCHEMA == 2);
    assert!(actual.len() == EXPECTED_MODULE.len());
    let mut index = 0;
    while index < EXPECTED_MODULE.len() {
        assert!(actual[index] == EXPECTED_MODULE[index]);
        index += 1;
    }
};

pub const DEFAULT_FRAME_FUEL: u64 =
    seeddesk_appearance::appearance::theme::bundle::DEFAULT_WASM_FUEL_PER_FRAME;

pub const MAX_FRAME_FUEL: u64 =
    seeddesk_appearance::appearance::theme::bundle::MAX_WASM_FUEL_PER_FRAME;

/// Maximum number of decoration nodes a theme module may emit in a single frame.
pub const MAX_SANDBOX_NODES: usize = 1024;

/// The most material passes a theme module may draw in one frame.
pub const MAX_SANDBOX_MATERIAL_PASSES: usize = 8;

/// Per-frame overdraw cap in output-pixel multiples: summed on-screen area
/// (each material pass weighted by [`SandboxMaterial::fill_weight`]) cannot exceed this many
/// outputs.
pub const SANDBOX_FRAME_FILL_OUTPUTS: u64 = 6;

/// Dedicated high [`NodeId`] range reserved exclusively for sandbox decorations,
/// strictly disjoint from host and application client node IDs.
pub const SANDBOX_NODE_ID_BASE: u64 = 0x7000_0000_0000_0000;

/// Maximum anonymized open windows exposed to a world module at once.
pub const MAX_SANDBOX_WINDOWS: usize = 64;

/// Maximum UTF-8 bytes copied per single `host_read_text_asset` call.
pub const MAX_TEXT_ASSET_READ_BYTES: usize = 4096;

/// Base WASM fuel charged per host call that reads linear memory or performs
/// text validation/shaping, preventing host-side work from escaping frame fuel.
const HOST_FUEL_CALL_BASE: u64 = 16;
const HOST_FUEL_WINDOW_RECT: u64 = 4;

/// Wire size in bytes of one [`AnonymizedWindowRect`] written by `host_window_rect`:
/// `[0..8] id: u64`, `[8..24] rect: [f32; 4]`, `[24..28] focused: u32 (0 | 1)`.
pub const SANDBOX_WINDOW_RECT_BYTES: usize = 28;

/// Error code returned when policy, lock state, or layer rules forbid a host call.
pub const HOST_ERR_FORBIDDEN: i32 = -1;
/// Error code returned when a world host call runs outside its permitted export phase.
pub const HOST_ERR_WRONG_PHASE: i32 = -2;
/// Error code returned when an index or byte offset is out of range.
pub const HOST_ERR_OUT_OF_RANGE: i32 = -3;
/// Error code returned when linear memory is missing or a pointer/length is out of bounds.
pub const HOST_ERR_BAD_MEMORY: i32 = -4;
/// Error code returned when a float, UTF-8 slice, or character is invalid or disallowed.
pub const HOST_ERR_INVALID_INPUT: i32 = -5;
/// Error code returned when a per-frame node or character budget is exceeded.
pub const HOST_ERR_BUDGET_EXCEEDED: i32 = -6;

/// One open window's anonymized geometry snapshot exposed to a world module
/// when `WorldPolicy::allow_window_geometry` permits it. Deliberately carries
/// no title, application ID, PID, or pixel content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnonymizedWindowRect {
    pub id: u64,
    /// `[x, y, width, height]` in session logical coordinates.
    pub rect: [f32; 4],
    pub focused: bool,
}

impl AnonymizedWindowRect {
    /// Returns `true` when all coordinates are finite and width/height are non-negative.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        all_finite(&self.rect) && self.rect[2] >= 0.0 && self.rect[3] >= 0.0
    }

    /// Encodes this record in little-endian wire layout for `host_window_rect`.
    #[must_use]
    pub fn to_wire_bytes(self) -> [u8; SANDBOX_WINDOW_RECT_BYTES] {
        let mut out = [0u8; SANDBOX_WINDOW_RECT_BYTES];
        out[0..8].copy_from_slice(&self.id.to_le_bytes());
        out[8..12].copy_from_slice(&self.rect[0].to_le_bytes());
        out[12..16].copy_from_slice(&self.rect[1].to_le_bytes());
        out[16..20].copy_from_slice(&self.rect[2].to_le_bytes());
        out[20..24].copy_from_slice(&self.rect[3].to_le_bytes());
        out[24..28].copy_from_slice(&u32::from(self.focused).to_le_bytes());
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecorationLayer {
    /// Drawn strictly behind host and application surfaces.
    Background = 0,
    WindowChromeDecoration = 1,
    AmbientForeground = 2,
}

impl DecorationLayer {
    /// Every decoration layer in ascending paint order.
    pub const ALL: [Self; 3] = [
        Self::Background,
        Self::WindowChromeDecoration,
        Self::AmbientForeground,
    ];

    pub fn from_i32(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::Background),
            1 => Some(Self::WindowChromeDecoration),
            2 => Some(Self::AmbientForeground),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SandboxFrameInput {
    pub time_ms: f64,
    pub dt_ms: f32,
    pub frame_seq: u64,
    pub pointer_pos: [f32; 2],
    pub pointer_vel: [f32; 2],
    pub viewport_size: [f32; 2],
    pub scale_factor: f32,
    pub accessibility: crate::AccessibilityOverrides,
    pub plane_policy: SandboxPlanePolicy,
}

impl Default for SandboxFrameInput {
    fn default() -> Self {
        Self {
            time_ms: 0.0,
            dt_ms: 0.0,
            frame_seq: 0,
            pointer_pos: [0.0, 0.0],
            pointer_vel: [0.0, 0.0],
            viewport_size: [1920.0, 1080.0],
            scale_factor: 1.0,
            accessibility: crate::AccessibilityOverrides::default(),
            plane_policy: SandboxPlanePolicy::Normal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SandboxMaterial {
    pub shader_id: ShaderId,
    /// Where the bundle's manifest declares the material among its materials, which is where
    /// `host_material_id` finds it, whatever was withheld before it.
    pub declared_index: usize,
    /// The one simulation this material may step; a pass naming any other
    /// is refused.
    pub ping_pong_id: Option<u64>,
    /// The simulation of the same bundle a pass of this material that steps none reads as
    /// `input0`, without writing it.
    pub read_ping_pong_id: Option<u64>,
    /// The bundle's sixteen uniforms for this material. A pass starts from them, and the module
    /// gives only the first four (`mp.params[0]`) each frame.
    pub default_uniforms: [f32; 16],
    /// Whether the bundle draws this material as the desktop's background
    /// ([`seeddesk_appearance::appearance::theme::BundleMaterialRole::LivingBackground`]).
    pub living_background: bool,
    /// Whether the bundle keeps the material under Reduce motion, drawn still.
    pub kept_under_reduce_motion: bool,
    /// The share of the display its simulation's targets cover each way; 1 for a material
    /// stepping none.
    pub ping_pong_scale: f32,
    /// How its simulation holds its state: only `Rgba8` state is also shown on the screen.
    pub ping_pong_format: crate::pass3d::PingPongFormat,
    /// What the bundle declares the material costs per pixel. The bundle's
    /// author writes it, so it only ever raises [`Self::fill_weight`].
    pub quality_cost: u16,
    pub measured_cost: ShaderCostReport,
}

impl SandboxMaterial {
    /// Plain-fill weight per pixel counted against [`SANDBOX_FRAME_FILL_OUTPUTS`] (at least 1).
    pub fn fill_weight(&self) -> u16 {
        self.quality_cost
            .max(measured_quality_cost(&self.measured_cost))
            .max(1)
    }
}

/// What the sanitizer needs to know of a decoration that is a material pass, beyond the node
/// itself. Every other decoration carries the default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialPassTraits {
    /// Its material is kept under Reduce motion, so the pass is drawn still rather than dropped.
    pub kept_under_reduce_motion: bool,
    /// It draws the bundle's background material without stepping a simulation, as the desktop
    /// draws it for a theme without a module.
    pub background: bool,
    /// The share of the pixels its bounds cover that the pass runs on: for a pass stepping a
    /// simulation, the share its smaller targets hold (`ping_pong_scale` squared); else 1.
    pub pixel_share: f32,
    /// Whether what it draws is also shown over its whole bounds, which costs at least a plain
    /// fill there however few pixels it runs on. Only a step of a simulation held in floats is
    /// never shown.
    pub shown: bool,
}

impl Default for MaterialPassTraits {
    fn default() -> Self {
        Self {
            kept_under_reduce_motion: false,
            background: false,
            pixel_share: 1.0,
            shown: true,
        }
    }
}

/// Static [`ShaderCostReport::cost_score`] points per plain fill; equals the max score
/// of a [`crate::wgsl::ShaderQualityClass::Low`] shader (solid fill or simple gradient).
pub const COST_SCORE_PER_FILL: u32 = 128;

/// Measured per-pixel fill weight (`cost_score` / [`COST_SCORE_PER_FILL`] rounded up, min 1).
/// `ShaderPolicy::theme_material` caps `cost_score` at 2,864 (2,048 ALU, 32 texture samples,
/// depth-3 loops) = 23 fills, and `ShaderPolicy::window_effect_material` at 9,008 = 71.
pub fn measured_quality_cost(cost: &ShaderCostReport) -> u16 {
    let fills = cost.cost_score.div_ceil(COST_SCORE_PER_FILL).max(1);
    u16::try_from(fills).unwrap_or(u16::MAX)
}

#[derive(Clone, Debug)]
pub struct EmittedDecoration {
    pub layer: DecorationLayer,
    pub parent_id: Option<NodeId>,
    pub node: SceneNode,
    /// What the sanitizer weighs a material pass by; the default for every other decoration.
    pub material: MaterialPassTraits,
    /// The host's chrome slot this decoration is drawn in
    /// ([`crate::sandbox::ChromeSlot`]): a group `host_emit_chrome_slot_group`
    /// made and everything put in it. Such a decoration is drawn at the
    /// chrome's own depth, clipped to where the slot shows.
    pub chrome_slot: Option<u64>,
}

/// One `world_step` call: the events it reads and what it asked for.
#[derive(Debug, Default)]
pub(crate) struct WorldStepCall {
    pub(crate) events: Vec<WorldEvent>,
    pub(crate) voices: StepVoices,
    /// Idle unless the step asks to be woken.
    pub(crate) next_wake: WorldWakeState,
}

/// Which world export runs now, and so which of the world's host calls
/// answer. Outside a world module neither ever does.
#[derive(Debug, Default)]
enum WorldCall {
    #[default]
    None,
    Step(WorldStepCall),
    /// Drawing the output whose top left corner lies here in the session.
    Render {
        origin: [f32; 2],
    },
    /// Bending one window with `eval_window_lattice`: no events, no sound,
    /// no windows, nothing drawn and nothing written.
    Lattice {
        /// Where the window's transition leads, from its middle.
        target: Option<[f32; 2]>,
    },
}

pub(crate) struct SandboxHostState {
    limits: wasmi::StoreLimits,
    allowed_layers: Vec<DecorationLayer>,
    allowed_materials: Vec<SandboxMaterial>,
    allowed_resource_ids: Vec<ResourceId>,
    input: SandboxFrameInput,
    emitted: Vec<EmittedDecoration>,
    next_node_seq: u64,
    in_frame: bool,
    world: WorldCall,
    window_rects: Arc<[AnonymizedWindowRect]>,
    window_geometry_allowed: bool,
    /// The output's chrome slots, while its picture is drawn.
    chrome_slots: Vec<ChromeSlot>,
    text_assets: Arc<[Arc<str>]>,
    bg_text_nodes_emitted: usize,
    bg_text_chars_emitted: usize,
    vector_paths_emitted: usize,
    vector_commands_emitted: usize,
    /// Vertices and indices of the frame's `emit_mesh3d_buffers` meshes.
    mesh_vertices_emitted: usize,
    mesh_indices_emitted: usize,
    /// What `write_data_texture` wrote during the running world call.
    data_textures: PendingDataTextures,
}

impl SandboxHostState {
    pub(crate) fn new(
        limits: wasmi::StoreLimits,
        allowed_layers: Vec<DecorationLayer>,
        allowed_materials: Vec<SandboxMaterial>,
        allowed_resource_ids: Vec<ResourceId>,
    ) -> Self {
        Self {
            limits,
            allowed_layers,
            allowed_materials,
            allowed_resource_ids,
            input: SandboxFrameInput::default(),
            emitted: Vec::new(),
            next_node_seq: 0,
            in_frame: false,
            world: WorldCall::None,
            window_rects: Arc::from([]),
            window_geometry_allowed: false,
            chrome_slots: Vec::new(),
            text_assets: Arc::from([]),
            bg_text_nodes_emitted: 0,
            bg_text_chars_emitted: 0,
            vector_paths_emitted: 0,
            vector_commands_emitted: 0,
            mesh_vertices_emitted: 0,
            mesh_indices_emitted: 0,
            data_textures: PendingDataTextures::default(),
        }
    }

    pub(crate) fn limits_mut(&mut self) -> &mut wasmi::StoreLimits {
        &mut self.limits
    }

    pub(crate) fn begin_frame(&mut self, input: SandboxFrameInput) {
        self.input = input;
        self.emitted.clear();
        self.next_node_seq = 0;
        self.bg_text_nodes_emitted = 0;
        self.bg_text_chars_emitted = 0;
        self.vector_paths_emitted = 0;
        self.vector_commands_emitted = 0;
        self.mesh_vertices_emitted = 0;
        self.mesh_indices_emitted = 0;
        self.in_frame = true;
    }

    pub(crate) fn finish_frame(&mut self) -> Vec<EmittedDecoration> {
        self.in_frame = false;
        std::mem::take(&mut self.emitted)
    }

    /// Starts a `world_step`. No frame begins, so every emitter refuses.
    pub(crate) fn begin_world_step(
        &mut self,
        input: SandboxFrameInput,
        call: WorldStepCall,
        window_rects: Arc<[AnonymizedWindowRect]>,
        window_geometry_allowed: bool,
        text_assets: Arc<[Arc<str>]>,
    ) {
        let allowed =
            window_geometry_allowed && input.plane_policy != SandboxPlanePolicy::ExclusiveLock;
        self.input = input;
        self.window_geometry_allowed = allowed;
        self.window_rects = if allowed { window_rects } else { Arc::from([]) };
        self.text_assets = text_assets;
        self.data_textures = PendingDataTextures::default();
        self.world = WorldCall::Step(call);
    }

    pub(crate) fn finish_world_step(&mut self) -> WorldStepCall {
        self.window_geometry_allowed = false;
        self.window_rects = Arc::from([]);
        match std::mem::take(&mut self.world) {
            WorldCall::Step(call) => call,
            WorldCall::None | WorldCall::Render { .. } | WorldCall::Lattice { .. } => {
                WorldStepCall::default()
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_world_render(
        &mut self,
        input: SandboxFrameInput,
        origin: [f32; 2],
        window_rects: Arc<[AnonymizedWindowRect]>,
        window_geometry_allowed: bool,
        text_assets: Arc<[Arc<str>]>,
        chrome_slots: Vec<ChromeSlot>,
    ) {
        let allowed =
            window_geometry_allowed && input.plane_policy != SandboxPlanePolicy::ExclusiveLock;
        self.chrome_slots = if input.plane_policy == SandboxPlanePolicy::ExclusiveLock {
            Vec::new()
        } else {
            chrome_slots
        };
        self.window_geometry_allowed = allowed;
        self.window_rects = if allowed { window_rects } else { Arc::from([]) };
        self.text_assets = text_assets;
        self.data_textures = PendingDataTextures::default();
        self.world = WorldCall::Render { origin };
        self.begin_frame(input);
    }

    pub(crate) fn finish_world_render(&mut self) -> Vec<EmittedDecoration> {
        self.world = WorldCall::None;
        self.chrome_slots.clear();
        self.window_geometry_allowed = false;
        self.window_rects = Arc::from([]);
        self.finish_frame()
    }

    /// Starts an `eval_window_lattice` call. No frame begins and no window
    /// is exposed, so every emitter and writer refuses.
    pub(crate) fn begin_window_lattice(
        &mut self,
        input: SandboxFrameInput,
        text_assets: Arc<[Arc<str>]>,
        target: Option<[f32; 2]>,
    ) {
        self.input = input;
        self.window_geometry_allowed = false;
        self.window_rects = Arc::from([]);
        self.text_assets = text_assets;
        self.data_textures = PendingDataTextures::default();
        self.in_frame = false;
        self.world = WorldCall::Lattice { target };
    }

    pub(crate) fn finish_window_lattice(&mut self) {
        self.world = WorldCall::None;
        self.data_textures = PendingDataTextures::default();
    }

    /// The data textures the world call just finished wrote.
    pub(crate) fn take_data_textures(&mut self) -> PendingDataTextures {
        std::mem::take(&mut self.data_textures)
    }

    fn may_write_data_texture(&self) -> bool {
        match self.world {
            WorldCall::Step(_) => true,
            WorldCall::Render { .. } => self.in_frame,
            WorldCall::None | WorldCall::Lattice { .. } => false,
        }
    }

    fn is_world_rendering(&self) -> bool {
        self.in_frame && matches!(self.world, WorldCall::Render { .. })
    }

    fn is_window_geometry_exposed(&self) -> bool {
        self.window_geometry_allowed
            && self.input.plane_policy != SandboxPlanePolicy::ExclusiveLock
            && !matches!(self.world, WorldCall::None | WorldCall::Lattice { .. })
    }

    fn exposed_window_rects(&self) -> &[AnonymizedWindowRect] {
        if self.is_window_geometry_exposed() {
            &self.window_rects
        } else {
            &[]
        }
    }

    fn world_events(&self) -> &[WorldEvent] {
        match &self.world {
            WorldCall::Step(call) => &call.events,
            WorldCall::None | WorldCall::Render { .. } | WorldCall::Lattice { .. } => &[],
        }
    }

    fn world_event(&self, index: i32) -> Option<&WorldEvent> {
        self.world_events().get(usize::try_from(index).ok()?)
    }

    fn viewport_origin(&self) -> [f32; 2] {
        match self.world {
            WorldCall::Render { origin } => origin,
            WorldCall::None | WorldCall::Step(_) | WorldCall::Lattice { .. } => [0.0; 2],
        }
    }

    fn play_synth(&mut self, request: &SynthRequest) -> SynthAnswer {
        let time_ms = self.input.time_ms;
        match &mut self.world {
            WorldCall::Step(call) => call.voices.play(request, time_ms),
            WorldCall::None | WorldCall::Render { .. } | WorldCall::Lattice { .. } => {
                SynthAnswer::NotStepping
            }
        }
    }

    fn parse_allowed_layer(&self, raw: i32) -> Option<DecorationLayer> {
        let layer = DecorationLayer::from_i32(raw)?;
        if self.allowed_layers.contains(&layer) {
            Some(layer)
        } else {
            None
        }
    }

    /// The layer `raw` names for a node under `parent_id`: one the bundle
    /// allows, or the chrome layer inside a chrome slot's group, which the
    /// slot itself allows.
    fn parse_layer(&self, raw: i32, parent_id: i64) -> Option<DecorationLayer> {
        self.parse_allowed_layer(raw).or_else(|| {
            let layer = DecorationLayer::from_i32(raw)?;
            (layer == DecorationLayer::WindowChromeDecoration
                && self.slot_of_parent(parent_id).is_some())
            .then_some(layer)
        })
    }

    /// The chrome slot of the emitted group `parent_id`, if it is in one.
    fn slot_of_parent(&self, parent_id: i64) -> Option<u64> {
        let target = NodeId(u64::try_from(parent_id).ok()?);
        self.emitted
            .iter()
            .find(|dec| dec.node.id == target)
            .and_then(|dec| dec.chrome_slot)
    }

    /// The output's chrome slots while its picture is drawn, else none.
    fn exposed_chrome_slots(&self) -> &[ChromeSlot] {
        if self.is_world_rendering() {
            &self.chrome_slots
        } else {
            &[]
        }
    }

    /// Opens a group in the chrome slot `slot_id`, at the slot's own place.
    fn emit_chrome_slot_group(&mut self, slot_id: i64, opacity: f32) -> i64 {
        if !self.is_world_rendering() {
            return i64::from(HOST_ERR_WRONG_PHASE);
        }
        if !opacity.is_finite() {
            return i64::from(HOST_ERR_INVALID_INPUT);
        }
        let Ok(slot_id) = u64::try_from(slot_id) else {
            return i64::from(HOST_ERR_FORBIDDEN);
        };
        if !self.chrome_slots.iter().any(|slot| slot.slot_id == slot_id) {
            return i64::from(HOST_ERR_FORBIDDEN);
        }
        let Some(id) = self.alloc_id() else {
            return i64::from(HOST_ERR_BUDGET_EXCEEDED);
        };
        let node = SceneNode::new(
            id,
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: opacity.clamp(0.0, 1.0),
                tile_cache: TileCacheHint::Dynamic,
                children: Vec::new(),
            },
        );
        self.emitted.push(EmittedDecoration {
            layer: DecorationLayer::WindowChromeDecoration,
            parent_id: None,
            node,
            material: MaterialPassTraits::default(),
            chrome_slot: Some(slot_id),
        });
        id.0 as i64
    }

    fn resolve_parent(&self, parent_id: i64, layer: DecorationLayer) -> Option<Option<NodeId>> {
        if parent_id == 0 {
            return Some(None);
        }
        if parent_id < 0 {
            return None;
        }
        let target = NodeId(parent_id as u64);
        if target.0 < SANDBOX_NODE_ID_BASE {
            return None;
        }
        let parent = self.emitted.iter().find(|dec| dec.node.id == target)?;
        if parent.layer != layer || !matches!(parent.node.kind, NodeKind::Group { .. }) {
            return None;
        }
        Some(Some(target))
    }

    fn alloc_id(&mut self) -> Option<NodeId> {
        if !self.in_frame || self.emitted.len() >= MAX_SANDBOX_NODES {
            return None;
        }
        let seq = self.next_node_seq;
        self.next_node_seq = self.next_node_seq.checked_add(1)?;
        let raw = SANDBOX_NODE_ID_BASE.checked_add(seq)?;
        if raw > i64::MAX as u64 {
            return None;
        }
        Some(NodeId(raw))
    }

    fn push_decoration(
        &mut self,
        layer: DecorationLayer,
        parent_id: Option<NodeId>,
        node: SceneNode,
    ) -> i64 {
        self.push_traited_decoration(layer, parent_id, node, MaterialPassTraits::default())
    }

    fn push_traited_decoration(
        &mut self,
        layer: DecorationLayer,
        parent_id: Option<NodeId>,
        node: SceneNode,
        material: MaterialPassTraits,
    ) -> i64 {
        let id = node.id;
        let mut chrome_slot = None;
        if let Some(pid) = parent_id {
            if let Some(parent) = self.emitted.iter_mut().find(|dec| dec.node.id == pid) {
                if let NodeKind::Group { children, .. } = &mut parent.node.kind {
                    children.push(id);
                }
                chrome_slot = parent.chrome_slot;
            }
        }
        self.emitted.push(EmittedDecoration {
            layer,
            parent_id,
            node,
            material,
            chrome_slot,
        });
        id.0 as i64
    }

    /// How much the renderer will enlarge what is drawn now. It draws a world
    /// in logical pixels, and what `tick` drew as it stands.
    fn picture_scale(&self) -> f32 {
        let scale = self.input.scale_factor;
        if self.is_world_rendering() && scale.is_finite() && scale > 0.0 {
            scale.clamp(MIN_VECTOR_SCALE, MAX_VECTOR_SCALE)
        } else {
            1.0
        }
    }

    /// Adds every node of one mesh, or none when they do not all fit, and
    /// answers the first; 0 when there is nothing to see.
    fn push_mesh3d(
        &mut self,
        layer: DecorationLayer,
        parent: Option<NodeId>,
        counts: Mesh3dCounts,
        draws: Vec<NodeKind>,
    ) -> i64 {
        if self.emitted.len() + draws.len() > MAX_SANDBOX_NODES {
            return i64::from(HOST_ERR_BUDGET_EXCEEDED);
        }
        self.mesh_vertices_emitted += counts.vertices;
        self.mesh_indices_emitted += counts.indices;
        let mut first = 0;
        for kind in draws {
            let Some(id) = self.alloc_id() else {
                return i64::from(HOST_ERR_BUDGET_EXCEEDED);
            };
            let node = self.push_decoration(layer, parent, SceneNode::new(id, kind));
            if first == 0 {
                first = node;
            }
        }
        first
    }

    fn emit_group(&mut self, tx: f32, ty: f32, tz: f32, opacity: f32, layer_raw: i32) -> i64 {
        if !all_finite(&[tx, ty, tz, opacity]) {
            return 0;
        }
        let Some(layer) = self.parse_allowed_layer(layer_raw) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };
        let node = SceneNode::new(
            id,
            NodeKind::Group {
                transform: Transform3D::translation(tx, ty, tz),
                clip: None,
                opacity: opacity.clamp(0.0, 1.0),
                tile_cache: TileCacheHint::Dynamic,
                children: Vec::new(),
            },
        );
        self.push_decoration(layer, None, node)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_sdf_box(
        &mut self,
        parent_id: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer_raw: i32,
    ) -> i64 {
        if !all_finite(&[x, y, w, h, radius, r, g, b, a]) || w < 0.0 || h < 0.0 || radius < 0.0 {
            return 0;
        }
        let Some(layer) = self.parse_layer(layer_raw, parent_id) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };
        let corner = if radius == 0.0 {
            CornerSpec::Square
        } else {
            CornerSpec::Radius(radius)
        };
        let node = SceneNode::new(
            id,
            NodeKind::SdfBox {
                bounds: RectF::new(x, y, w, h),
                corners: [corner; 4],
                fill: BoxFill::Solid(clamped_color(r, g, b, a)),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        );
        self.push_decoration(layer, parent, node)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_image_asset(
        &mut self,
        parent_id: i64,
        resource_id: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer_raw: i32,
    ) -> i64 {
        if resource_id < 0 || !all_finite(&[x, y, w, h, r, g, b, a]) || w < 0.0 || h < 0.0 {
            return 0;
        }
        // Only the bundle's own pictures: a bundle with none may name none.
        let res_id = ResourceId(resource_id as u64);
        if !self.allowed_resource_ids.contains(&res_id) {
            return 0;
        }
        let Some(layer) = self.parse_layer(layer_raw, parent_id) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };
        let node = SceneNode::new(
            id,
            NodeKind::Image {
                bounds: RectF::new(x, y, w, h),
                // Empty source_rect selects the full image region on every tier.
                source_rect: RectF::EMPTY,
                resource_id: res_id,
                tint: clamped_color(r, g, b, a),
                sampling: ImageSampling::default(),
            },
        );
        self.push_decoration(layer, parent, node)
    }

    /// What `host_asset_id` answers: the resource id of the asset the bundle declares at `index`
    /// in its own order, or 0 where there is none.
    fn asset_id(&self, index: i32) -> i64 {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.allowed_resource_ids.get(index))
            .and_then(|id| i64::try_from(id.0).ok())
            .unwrap_or(0)
    }

    /// What `host_material_id` answers: the shader id of the material the bundle declares at
    /// `index` in its own order, or 0 where there is none or it was withheld.
    fn material_id(&self, index: i32) -> i64 {
        usize::try_from(index)
            .ok()
            .and_then(|index| {
                self.allowed_materials
                    .iter()
                    .find(|material| material.declared_index == index)
            })
            .and_then(|material| i64::try_from(material.shader_id.0).ok())
            .unwrap_or(0)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_material_pass(
        &mut self,
        parent_id: i64,
        shader_id: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        u0: f32,
        u1: f32,
        u2: f32,
        u3: f32,
        ping_pong_id: i64,
        layer_raw: i32,
    ) -> i64 {
        if shader_id < 0 || !all_finite(&[x, y, w, h, u0, u1, u2, u3]) || w < 0.0 || h < 0.0 {
            return 0;
        }
        // Only the bundle's own materials, each stepping only its own
        // simulation: a bundle with none may draw none.
        let sid = ShaderId(shader_id as u64);
        let Some(material) = self
            .allowed_materials
            .iter()
            .find(|material| material.shader_id == sid)
            .copied()
        else {
            return 0;
        };
        let ping_pong = match ping_pong_id {
            0 => None,
            id if id > 0 && material.ping_pong_id == Some(id as u64) => Some(id as u64),
            _ => return 0,
        };
        let Some(layer) = self.parse_layer(layer_raw, parent_id) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };
        // A pass stepping a simulation reads its own state; one stepping none reads the
        // simulation its material declares, if any, and writes nothing of it.
        let inputs = ping_pong
            .or(material.read_ping_pong_id)
            .map_or_else(Vec::new, |pid| vec![MaterialInput::PingPong(pid)]);
        let mut uniforms = material.default_uniforms;
        uniforms[0] = u0;
        uniforms[1] = u1;
        uniforms[2] = u2;
        uniforms[3] = u3;
        let node = SceneNode::new(
            id,
            NodeKind::MaterialPass {
                bounds: RectF::new(x, y, w, h),
                shader_id: sid,
                uniforms,
                inputs,
                ping_pong_id: ping_pong,
                quality_cost: material.fill_weight(),
            },
        );
        let scale = crate::pass3d::clamp_ping_pong_scale(material.ping_pong_scale);
        let traits = MaterialPassTraits {
            kept_under_reduce_motion: material.kept_under_reduce_motion,
            background: material.living_background
                && ping_pong.is_none()
                && layer == DecorationLayer::Background,
            pixel_share: if ping_pong.is_some() {
                scale * scale
            } else {
                1.0
            },
            shown: ping_pong.is_none()
                || material.ping_pong_format == crate::pass3d::PingPongFormat::Rgba8,
        };
        self.push_traited_decoration(layer, parent, node, traits)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_mesh3d_quad(
        &mut self,
        parent_id: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        z: f32,
        tilt_x: f32,
        tilt_y: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer_raw: i32,
    ) -> i64 {
        if !all_finite(&[x, y, w, h, z, tilt_x, tilt_y, r, g, b, a]) || w < 0.0 || h < 0.0 {
            return 0;
        }
        let Some(layer) = self.parse_layer(layer_raw, parent_id) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };

        let hw = w * 0.5;
        let hh = h * 0.5;
        let cx = x + hw;
        let cy = y + hh;
        let rot = Transform3D::rotation_y(tilt_y).then(Transform3D::rotation_x(tilt_x));
        let raw_normal = rot.transform_point(0.0, 0.0, 1.0);
        let n_len = (raw_normal[0] * raw_normal[0]
            + raw_normal[1] * raw_normal[1]
            + raw_normal[2] * raw_normal[2])
            .sqrt();
        let normal = if n_len.is_finite() && n_len > 1e-6 {
            [
                raw_normal[0] / n_len,
                raw_normal[1] / n_len,
                raw_normal[2] / n_len,
            ]
        } else {
            [0.0, 0.0, 1.0]
        };

        let local_corners = [
            ([-hw, -hh, 0.0], [0.0, 0.0]),
            ([hw, -hh, 0.0], [1.0, 0.0]),
            ([hw, hh, 0.0], [1.0, 1.0]),
            ([-hw, hh, 0.0], [0.0, 1.0]),
        ];

        let mut vertices = Vec::with_capacity(4);
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for (offset, uv) in local_corners {
            let rotated = rot.transform_point(offset[0], offset[1], offset[2]);
            let pos = [cx + rotated[0], cy + rotated[1], z + rotated[2]];
            if !all_finite(&pos) {
                return 0;
            }
            min_x = min_x.min(pos[0]);
            max_x = max_x.max(pos[0]);
            min_y = min_y.min(pos[1]);
            max_y = max_y.max(pos[1]);
            vertices.push(Vertex3D { pos, normal, uv });
        }

        let bounds = RectF::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        );
        if !bounds.is_valid() {
            return 0;
        }

        let node = SceneNode::new(
            id,
            NodeKind::Mesh3D {
                bounds,
                vertices,
                indices: vec![0, 1, 2, 0, 2, 3],
                material: MaterialRef::solid(clamped_color(r, g, b, a)),
                lights: Vec::new(),
            },
        );
        self.push_decoration(layer, parent, node)
    }
}

/// Registers every zero-I/O host import in [`HOST_MODULE_NAME`] on `linker`.
pub(crate) fn register_host_functions(
    linker: &mut wasmi::Linker<SandboxHostState>,
) -> anyhow::Result<()> {
    register_host_functions_into(linker)
}

pub(crate) trait HostLinker {
    fn func_wrap<Params, Results>(
        &mut self,
        module: &str,
        name: &str,
        func: impl wasmi::IntoFunc<SandboxHostState, Params, Results> + Copy,
    ) -> Result<&mut Self, wasmi::Error>;
}

impl HostLinker for wasmi::Linker<SandboxHostState> {
    fn func_wrap<Params, Results>(
        &mut self,
        module: &str,
        name: &str,
        func: impl wasmi::IntoFunc<SandboxHostState, Params, Results> + Copy,
    ) -> Result<&mut Self, wasmi::Error> {
        Ok(wasmi::Linker::func_wrap(self, module, name, func)?)
    }
}

#[cfg(test)]
pub(crate) struct RecordingLinker<'a> {
    pub(crate) linker: &'a mut wasmi::Linker<SandboxHostState>,
    pub(crate) store: &'a mut wasmi::Store<SandboxHostState>,
    pub(crate) recorded: Vec<(String, String, Vec<wasmi::ValType>, Vec<wasmi::ValType>)>,
}

#[cfg(test)]
impl HostLinker for RecordingLinker<'_> {
    fn func_wrap<Params, Results>(
        &mut self,
        module: &str,
        name: &str,
        func: impl wasmi::IntoFunc<SandboxHostState, Params, Results> + Copy,
    ) -> Result<&mut Self, wasmi::Error> {
        let probe = wasmi::Func::wrap(&mut *self.store, func);
        let ty = probe.ty(&*self.store);
        self.linker.func_wrap(module, name, func)?;
        self.recorded.push((
            module.to_owned(),
            name.to_owned(),
            ty.params().to_vec(),
            ty.results().to_vec(),
        ));
        Ok(self)
    }
}

pub(crate) fn register_host_functions_into<L: HostLinker>(linker: &mut L) -> anyhow::Result<()> {
    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_time_ms",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f64 {
                let t = caller.data().input.time_ms;
                if t.is_finite() {
                    t
                } else {
                    0.0
                }
            },
        )
        .context("failed to register host_time_ms")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_dt_ms",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                let input = &caller.data().input;
                if input.accessibility.reduce_motion {
                    return 0.0;
                }
                if input.dt_ms.is_finite() && input.dt_ms >= 0.0 {
                    input.dt_ms
                } else {
                    0.0
                }
            },
        )
        .context("failed to register host_dt_ms")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_frame_seq",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> i64 {
                caller.data().input.frame_seq as i64
            },
        )
        .context("failed to register host_frame_seq")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_pointer_x",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_or_zero(caller.data().input.pointer_pos[0])
            },
        )
        .context("failed to register host_pointer_x")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_pointer_y",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_or_zero(caller.data().input.pointer_pos[1])
            },
        )
        .context("failed to register host_pointer_y")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_pointer_vx",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_or_zero(caller.data().input.pointer_vel[0])
            },
        )
        .context("failed to register host_pointer_vx")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_pointer_vy",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_or_zero(caller.data().input.pointer_vel[1])
            },
        )
        .context("failed to register host_pointer_vy")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_viewport_w",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_non_neg_or_zero(caller.data().input.viewport_size[0])
            },
        )
        .context("failed to register host_viewport_w")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_viewport_h",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_non_neg_or_zero(caller.data().input.viewport_size[1])
            },
        )
        .context("failed to register host_viewport_h")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_scale_factor",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                let s = caller.data().input.scale_factor;
                if s.is_finite() && s > 0.0 {
                    s
                } else {
                    1.0
                }
            },
        )
        .context("failed to register host_scale_factor")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_reduce_motion",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> i32 {
                i32::from(caller.data().input.accessibility.reduce_motion)
            },
        )
        .context("failed to register host_reduce_motion")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_high_contrast",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> i32 {
                i32::from(caller.data().input.accessibility.high_contrast)
            },
        )
        .context("failed to register host_high_contrast")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_screen_effects_off",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> i32 {
                i32::from(caller.data().input.accessibility.screen_effects_off)
            },
        )
        .context("failed to register host_screen_effects_off")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_group",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             tx: f32,
             ty: f32,
             tz: f32,
             opacity: f32,
             layer: i32|
             -> i64 { caller.data_mut().emit_group(tx, ty, tz, opacity, layer) },
        )
        .context("failed to register emit_group")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_sdf_box",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             x: f32,
             y: f32,
             w: f32,
             h: f32,
             radius: f32,
             r: f32,
             g: f32,
             b: f32,
             a: f32,
             layer: i32|
             -> i64 {
                caller
                    .data_mut()
                    .emit_sdf_box(parent_id, x, y, w, h, radius, r, g, b, a, layer)
            },
        )
        .context("failed to register emit_sdf_box")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_image_asset",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             resource_id: i64,
             x: f32,
             y: f32,
             w: f32,
             h: f32,
             r: f32,
             g: f32,
             b: f32,
             a: f32,
             layer: i32|
             -> i64 {
                caller.data_mut().emit_image_asset(
                    parent_id,
                    resource_id,
                    x,
                    y,
                    w,
                    h,
                    r,
                    g,
                    b,
                    a,
                    layer,
                )
            },
        )
        .context("failed to register emit_image_asset")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_material_pass",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             shader_id: i64,
             x: f32,
             y: f32,
             w: f32,
             h: f32,
             u0: f32,
             u1: f32,
             u2: f32,
             u3: f32,
             ping_pong_id: i64,
             layer: i32|
             -> i64 {
                caller.data_mut().emit_material_pass(
                    parent_id,
                    shader_id,
                    x,
                    y,
                    w,
                    h,
                    u0,
                    u1,
                    u2,
                    u3,
                    ping_pong_id,
                    layer,
                )
            },
        )
        .context("failed to register emit_material_pass")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_mesh3d_quad",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             x: f32,
             y: f32,
             w: f32,
             h: f32,
             z: f32,
             tilt_x: f32,
             tilt_y: f32,
             r: f32,
             g: f32,
             b: f32,
             a: f32,
             layer: i32|
             -> i64 {
                caller
                    .data_mut()
                    .emit_mesh3d_quad(parent_id, x, y, w, h, z, tilt_x, tilt_y, r, g, b, a, layer)
            },
        )
        .context("failed to register emit_mesh3d_quad")?;

    // Answers the mesh's first node, 0 when nothing of it can be seen, or a
    // negative host error.
    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_mesh3d_buffers",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             layer: i32,
             descriptor_ptr: u32,
             vertices_ptr: u32,
             vertex_count: u32,
             indices_ptr: u32,
             index_count: u32,
             lights_ptr: u32,
             light_count: u32|
             -> Result<i64, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_CALL_BASE)?;
                let state = caller.data();
                if !state.in_frame {
                    return Ok(i64::from(HOST_ERR_WRONG_PHASE));
                }
                let Some(layer) = state.parse_layer(layer, parent_id) else {
                    return Ok(i64::from(HOST_ERR_FORBIDDEN));
                };
                let Some(parent) = state.resolve_parent(parent_id, layer) else {
                    return Ok(i64::from(HOST_ERR_INVALID_INPUT));
                };
                let scale = state.picture_scale();
                let counts = match Mesh3dCounts::check(
                    vertex_count,
                    index_count,
                    light_count,
                    state.mesh_vertices_emitted,
                    state.mesh_indices_emitted,
                ) {
                    Ok(counts) => counts,
                    Err(code) => return Ok(i64::from(code)),
                };
                charge_host_fuel(&mut caller, counts.fuel())?;
                let Some(memory) = guest_memory(&mut caller) else {
                    return Ok(i64::from(HOST_ERR_BAD_MEMORY));
                };
                let draws = {
                    let data = memory.data(&caller);
                    let run =
                        |ptr: u32, count: usize, size: usize| guest_records(data, ptr, count, size);
                    let (Some(descriptor), Some(vertices), Some(indices), Some(lights)) = (
                        run(descriptor_ptr, 1, SANDBOX_MESH3D_DESCRIPTOR_BYTES),
                        run(vertices_ptr, counts.vertices, SANDBOX_MESH3D_VERTEX_BYTES),
                        run(indices_ptr, counts.indices, SANDBOX_MESH3D_INDEX_BYTES),
                        run(lights_ptr, counts.lights, SANDBOX_MESH3D_LIGHT_BYTES),
                    ) else {
                        return Ok(i64::from(HOST_ERR_BAD_MEMORY));
                    };
                    let bytes = Mesh3dBytes {
                        descriptor,
                        vertices,
                        indices,
                        lights,
                    };
                    match decode_mesh3d(bytes, scale) {
                        Ok(draws) => draws,
                        Err(code) => return Ok(i64::from(code)),
                    }
                };
                Ok(caller.data_mut().push_mesh3d(layer, parent, counts, draws))
            },
        )
        .context("failed to register emit_mesh3d_buffers")?;

    // The shader id of the bundle's material at `index`, in the order the bundle lists them, so a
    // module finds its materials without knowing the name its theme goes by. 0 past the end.
    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_material_id",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             index: i32|
             -> Result<i64, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_CALL_BASE)?;
                Ok(caller.data().material_id(index))
            },
        )
        .context("failed to register host_material_id")?;

    // The resource id of the bundle's asset at `index`, in the order the bundle lists them, so a
    // module finds its pictures without knowing the name its theme goes by. 0 past the end.
    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_asset_id",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             index: i32|
             -> Result<i64, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_CALL_BASE)?;
                Ok(caller.data().asset_id(index))
            },
        )
        .context("failed to register host_asset_id")?;

    Ok(())
}

/// Registers what only a world module may import, beside everything
/// [`register_host_functions`] offers: the step's events, the output's place
/// in the session, `audio_play_synth`, `host_set_next_wake_ms`,
/// `emit_vector_path` and `write_data_texture`.
pub(crate) fn register_world_host_functions(
    linker: &mut wasmi::Linker<SandboxHostState>,
) -> anyhow::Result<()> {
    register_world_host_functions_into(linker)
}

pub(crate) fn register_world_host_functions_into<L: HostLinker>(
    linker: &mut L,
) -> anyhow::Result<()> {
    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_event_count",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> i32 {
                caller.data().world_events().len() as i32
            },
        )
        .context("failed to register host_event_count")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_event_kind",
            |caller: wasmi::Caller<'_, SandboxHostState>, index: i32| -> i32 {
                caller
                    .data()
                    .world_event(index)
                    .map_or(0, WorldEvent::kind_code)
            },
        )
        .context("failed to register host_event_kind")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_event_id",
            |caller: wasmi::Caller<'_, SandboxHostState>, index: i32| -> i64 {
                caller.data().world_event(index).map_or(0, WorldEvent::id) as i64
            },
        )
        .context("failed to register host_event_id")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_event_value",
            |caller: wasmi::Caller<'_, SandboxHostState>, index: i32, field: i32| -> f32 {
                let Some(event) = caller.data().world_event(index) else {
                    return 0.0;
                };
                usize::try_from(field)
                    .ok()
                    .and_then(|field| event.values().get(field).copied())
                    .unwrap_or(0.0)
            },
        )
        .context("failed to register host_event_value")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_event_time_ms",
            |caller: wasmi::Caller<'_, SandboxHostState>, index: i32| -> f64 {
                caller
                    .data()
                    .world_event(index)
                    .map_or(0.0, WorldEvent::timestamp_ms)
            },
        )
        .context("failed to register host_event_time_ms")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_viewport_x",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                caller.data().viewport_origin()[0]
            },
        )
        .context("failed to register host_viewport_x")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_viewport_y",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                caller.data().viewport_origin()[1]
            },
        )
        .context("failed to register host_viewport_y")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_set_next_wake_ms",
            |mut caller: wasmi::Caller<'_, SandboxHostState>, delay_ms: i32| {
                if let WorldCall::Step(call) = &mut caller.data_mut().world {
                    call.next_wake = WorldWakeState::from_delay_ms(delay_ms as u32);
                }
            },
        )
        .context("failed to register host_set_next_wake_ms")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "audio_play_synth",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             waveform: i32,
             frequency_hz: f32,
             duration_ms: f32,
             gain: f32,
             attack_ms: f32,
             decay_ms: f32,
             brightness: f32,
             pan: f32|
             -> i32 {
                caller.data_mut().play_synth(&SynthRequest {
                    waveform,
                    frequency_hz,
                    duration_ms,
                    gain,
                    attack_ms,
                    decay_ms,
                    brightness,
                    pan,
                }) as i32
            },
        )
        .context("failed to register audio_play_synth")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_window_count",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> u32 {
                caller.data().exposed_window_rects().len() as u32
            },
        )
        .context("failed to register host_window_count")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_window_rect",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             index: u32,
             out_ptr: u32|
             -> Result<i32, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_WINDOW_RECT)?;
                if !caller.data().is_window_geometry_exposed() {
                    return Ok(HOST_ERR_FORBIDDEN);
                }
                let Some(&rect) = caller.data().exposed_window_rects().get(index as usize) else {
                    return Ok(HOST_ERR_OUT_OF_RANGE);
                };
                let bytes = rect.to_wire_bytes();
                Ok(write_guest_memory(&mut caller, out_ptr, &bytes))
            },
        )
        .context("failed to register host_window_rect")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_lattice_target",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             out_ptr: u32|
             -> Result<i32, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_WINDOW_RECT)?;
                let WorldCall::Lattice { target } = caller.data().world else {
                    return Ok(HOST_ERR_WRONG_PHASE);
                };
                let Some([dx, dy]) = target else {
                    return Ok(0);
                };
                let mut bytes = [0; 8];
                bytes[..4].copy_from_slice(&dx.to_le_bytes());
                bytes[4..].copy_from_slice(&dy.to_le_bytes());
                let written = write_guest_memory(&mut caller, out_ptr, &bytes);
                Ok(if written < 0 { written } else { 1 })
            },
        )
        .context("failed to register host_lattice_target")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_text_asset_len",
            |caller: wasmi::Caller<'_, SandboxHostState>, asset_index: u32| -> i32 {
                let Some(asset) = caller.data().text_assets.get(asset_index as usize) else {
                    return HOST_ERR_OUT_OF_RANGE;
                };
                i32::try_from(asset.len()).unwrap_or(HOST_ERR_OUT_OF_RANGE)
            },
        )
        .context("failed to register host_text_asset_len")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_read_text_asset",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             asset_index: u32,
             offset: u32,
             out_ptr: u32,
             out_len: u32|
             -> Result<i32, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_CALL_BASE)?;
                let Some(asset) = caller.data().text_assets.get(asset_index as usize).cloned()
                else {
                    return Ok(HOST_ERR_OUT_OF_RANGE);
                };
                let bytes = asset.as_bytes();
                let start = offset as usize;
                if start > bytes.len() {
                    return Ok(HOST_ERR_OUT_OF_RANGE);
                }
                let Some(memory) = guest_memory(&mut caller) else {
                    return Ok(HOST_ERR_BAD_MEMORY);
                };
                let ptr = out_ptr as usize;
                let capped_requested = (out_len as usize).min(MAX_TEXT_ASSET_READ_BYTES);
                let Some(req_end) = ptr.checked_add(capped_requested) else {
                    return Ok(HOST_ERR_BAD_MEMORY);
                };
                if req_end > memory.data(&caller).len() {
                    return Ok(HOST_ERR_BAD_MEMORY);
                }
                let to_copy = (bytes.len() - start).min(capped_requested);
                charge_host_fuel(&mut caller, (to_copy as u64).div_ceil(4))?;
                let data = memory.data_mut(&mut caller);
                data[ptr..ptr + to_copy].copy_from_slice(&bytes[start..start + to_copy]);
                Ok(i32::try_from(to_copy).unwrap_or(HOST_ERR_OUT_OF_RANGE))
            },
        )
        .context("failed to register host_read_text_asset")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_measure_background_text",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             text_ptr: u32,
             text_len: u32,
             font_px: f32,
             out_ptr: u32|
             -> Result<i32, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_CALL_BASE)?;
                if text_len as usize > MAX_TEXT_MEASURE_BYTES || clamp_font_px(font_px).is_err() {
                    return Ok(HOST_ERR_INVALID_INPUT);
                }
                let Some(memory) = guest_memory(&mut caller) else {
                    return Ok(HOST_ERR_BAD_MEMORY);
                };
                let (t_ptr, t_len) = (text_ptr as usize, text_len as usize);
                let Some(t_end) = t_ptr.checked_add(t_len) else {
                    return Ok(HOST_ERR_BAD_MEMORY);
                };
                let o_ptr = out_ptr as usize;
                let Some(o_end) = o_ptr.checked_add(8) else {
                    return Ok(HOST_ERR_BAD_MEMORY);
                };
                let mem_len = memory.data(&caller).len();
                if t_end > mem_len || o_end > mem_len {
                    return Ok(HOST_ERR_BAD_MEMORY);
                }
                charge_host_fuel(&mut caller, (t_len as u64).saturating_mul(2))?;
                let measured = {
                    let data = memory.data(&caller);
                    let Ok(text) =
                        validate_decorative_text(&data[t_ptr..t_end], MAX_TEXT_MEASURE_BYTES, true)
                    else {
                        return Ok(HOST_ERR_INVALID_INPUT);
                    };
                    match measure_background_text(text, font_px) {
                        Ok(measured) => measured,
                        Err(_) => return Ok(HOST_ERR_INVALID_INPUT),
                    }
                };
                let mut out = [0u8; 8];
                out[0..4].copy_from_slice(&measured.width.to_le_bytes());
                out[4..8].copy_from_slice(&measured.height.to_le_bytes());
                memory.data_mut(&mut caller)[o_ptr..o_end].copy_from_slice(&out);
                Ok(0)
            },
        )
        .context("failed to register host_measure_background_text")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_emit_background_text",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             layer: i32,
             x: f32,
             y: f32,
             font_px: f32,
             rgba_u32: u32,
             text_ptr: u32,
             text_len: u32|
             -> Result<i32, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_CALL_BASE)?;
                if !caller.data().is_world_rendering() {
                    return Ok(HOST_ERR_WRONG_PHASE);
                }
                if layer != DecorationLayer::Background as i32
                    || !caller
                        .data()
                        .allowed_layers
                        .contains(&DecorationLayer::Background)
                {
                    return Ok(HOST_ERR_FORBIDDEN);
                }
                if !all_finite(&[x, y])
                    || clamp_font_px(font_px).is_err()
                    || text_len == 0
                    || text_len as usize > MAX_SANDBOX_TEXT_LINE_BYTES
                {
                    return Ok(HOST_ERR_INVALID_INPUT);
                }
                // Enforce hard node/char ceilings BEFORE touching memory or shaping.
                {
                    let state = caller.data();
                    if state.bg_text_nodes_emitted >= MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME
                        || state.bg_text_chars_emitted >= MAX_SANDBOX_BG_TEXT_CHARS_PER_FRAME
                        || state.emitted.len() >= MAX_SANDBOX_NODES
                    {
                        return Ok(HOST_ERR_BUDGET_EXCEEDED);
                    }
                }
                let Some(memory) = guest_memory(&mut caller) else {
                    return Ok(HOST_ERR_BAD_MEMORY);
                };
                let (t_ptr, t_len) = (text_ptr as usize, text_len as usize);
                let Some(t_end) = t_ptr.checked_add(t_len) else {
                    return Ok(HOST_ERR_BAD_MEMORY);
                };
                if t_end > memory.data(&caller).len() {
                    return Ok(HOST_ERR_BAD_MEMORY);
                }
                charge_host_fuel(&mut caller, (t_len as u64).saturating_mul(4))?;
                let (shaped, char_count) = {
                    let existing_chars = caller.data().bg_text_chars_emitted;
                    let data = memory.data(&caller);
                    let Ok(text) = validate_decorative_text(
                        &data[t_ptr..t_end],
                        MAX_SANDBOX_TEXT_LINE_BYTES,
                        false,
                    ) else {
                        return Ok(HOST_ERR_INVALID_INPUT);
                    };
                    let count = text.chars().count();
                    // Check exact character budget BEFORE shaping.
                    if existing_chars.saturating_add(count) > MAX_SANDBOX_BG_TEXT_CHARS_PER_FRAME {
                        return Ok(HOST_ERR_BUDGET_EXCEEDED);
                    }
                    let Ok(shaped) = shape_background_text(text, font_px) else {
                        return Ok(HOST_ERR_INVALID_INPUT);
                    };
                    (shaped, count)
                };
                if !all_finite(&[
                    x + shaped.metrics.width,
                    y + shaped.metrics.height,
                    y + shaped.metrics.ascent,
                ]) {
                    return Ok(HOST_ERR_INVALID_INPUT);
                }
                let state = caller.data_mut();
                let Some(id) = state.alloc_id() else {
                    return Ok(HOST_ERR_BUDGET_EXCEEDED);
                };
                let color = unpack_rgba_u32(rgba_u32);
                let node = build_background_glyph_run_node(id, x, y, color, shaped);
                state.bg_text_nodes_emitted += 1;
                state.bg_text_chars_emitted += char_count;
                state.push_decoration(DecorationLayer::Background, None, node);
                Ok(0)
            },
        )
        .context("failed to register host_emit_background_text")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_vector_path",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             layer: i32,
             commands_ptr: u32,
             command_count: u32,
             flags: u32,
             fill_rgba: u32,
             stroke_rgba: u32,
             stroke_width: f32,
             miter_limit: f32,
             opacity: f32|
             -> Result<i32, wasmi::Error> {
                let style = VectorPathStyle {
                    flags,
                    fill_rgba,
                    stroke_rgba,
                    stroke_width,
                    miter_limit,
                    opacity,
                };
                emit_vector_path_under(&mut caller, 0, layer, commands_ptr, command_count, style)
            },
        )
        .context("failed to register emit_vector_path")?;

    // The same, as a child of the group `parent_id` (a chrome slot's among them), so a path is
    // placed and clipped with it.
    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_vector_path_in",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             layer: i32,
             commands_ptr: u32,
             command_count: u32,
             flags: u32,
             fill_rgba: u32,
             stroke_rgba: u32,
             stroke_width: f32,
             miter_limit: f32,
             opacity: f32|
             -> Result<i32, wasmi::Error> {
                let style = VectorPathStyle {
                    flags,
                    fill_rgba,
                    stroke_rgba,
                    stroke_width,
                    miter_limit,
                    opacity,
                };
                emit_vector_path_under(
                    &mut caller,
                    parent_id,
                    layer,
                    commands_ptr,
                    command_count,
                    style,
                )
            },
        )
        .context("failed to register emit_vector_path_in")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_chrome_slot_count",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> i32 {
                caller.data().exposed_chrome_slots().len() as i32
            },
        )
        .context("failed to register host_chrome_slot_count")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_chrome_slot_info",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             index: i32,
             out_ptr: i32|
             -> Result<i32, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_WINDOW_RECT)?;
                if !caller.data().is_world_rendering() {
                    return Ok(HOST_ERR_WRONG_PHASE);
                }
                let Some(bytes) = usize::try_from(index).ok().and_then(|index| {
                    caller
                        .data()
                        .exposed_chrome_slots()
                        .get(index)
                        .map(ChromeSlot::to_wire_bytes)
                }) else {
                    return Ok(HOST_ERR_OUT_OF_RANGE);
                };
                let Ok(out_ptr) = u32::try_from(out_ptr) else {
                    return Ok(HOST_ERR_BAD_MEMORY);
                };
                debug_assert_eq!(bytes.len(), CHROME_SLOT_INFO_BYTES);
                Ok(write_guest_memory(&mut caller, out_ptr, &bytes))
            },
        )
        .context("failed to register host_chrome_slot_info")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_chrome_slot_control",
            |caller: wasmi::Caller<'_, SandboxHostState>,
             slot_index: i32,
             control_index: i32|
             -> i64 {
                let slots = caller.data().exposed_chrome_slots();
                usize::try_from(slot_index)
                    .ok()
                    .and_then(|slot| slots.get(slot))
                    .zip(usize::try_from(control_index).ok())
                    .and_then(|(slot, control)| slot.linked_controls.get(control))
                    .and_then(|control| i64::try_from(*control).ok())
                    .unwrap_or(0)
            },
        )
        .context("failed to register host_chrome_slot_control")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_emit_chrome_slot_group",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             slot_id: i64,
             opacity: f32|
             -> Result<i64, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_CALL_BASE)?;
                Ok(caller.data_mut().emit_chrome_slot_group(slot_id, opacity))
            },
        )
        .context("failed to register host_emit_chrome_slot_group")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "write_data_texture",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             slot: u32,
             width: u32,
             height: u32,
             rgba32f_ptr: u32,
             len_bytes: u32|
             -> Result<i32, wasmi::Error> {
                charge_host_fuel(&mut caller, HOST_FUEL_CALL_BASE)?;
                if !caller.data().may_write_data_texture() {
                    return Ok(HOST_ERR_WRONG_PHASE);
                }
                let len = match check_data_texture_request(slot, width, height, len_bytes) {
                    Ok(len) => len,
                    Err(code) => return Ok(code),
                };
                // One unit for every value copied and checked.
                charge_host_fuel(&mut caller, (len as u64).div_ceil(4))?;
                let Some(memory) = guest_memory(&mut caller) else {
                    return Ok(HOST_ERR_BAD_MEMORY);
                };
                let start = rgba32f_ptr as usize;
                let Some(end) = start.checked_add(len) else {
                    return Ok(HOST_ERR_BAD_MEMORY);
                };
                let written = {
                    let Some(bytes) = memory.data(&caller).get(start..end) else {
                        return Ok(HOST_ERR_BAD_MEMORY);
                    };
                    decode_data_texture(slot, width, height, bytes)
                };
                caller.data_mut().data_textures[slot as usize] = Some(written);
                Ok(0)
            },
        )
        .context("failed to register write_data_texture")?;

    Ok(())
}

/// `emit_vector_path` and `emit_vector_path_in`: one path on `layer`, under the group `parent_id`
/// or at the top level for 0. Answers 0 or a negative host error.
fn emit_vector_path_under(
    caller: &mut wasmi::Caller<'_, SandboxHostState>,
    parent_id: i64,
    layer: i32,
    commands_ptr: u32,
    command_count: u32,
    style: VectorPathStyle,
) -> Result<i32, wasmi::Error> {
    charge_host_fuel(caller, HOST_FUEL_CALL_BASE)?;
    if !caller.data().is_world_rendering() {
        return Ok(HOST_ERR_WRONG_PHASE);
    }
    let Some(layer) = caller.data().parse_layer(layer, parent_id) else {
        return Ok(HOST_ERR_FORBIDDEN);
    };
    let Some(parent) = caller.data().resolve_parent(parent_id, layer) else {
        return Ok(HOST_ERR_INVALID_INPUT);
    };
    let count = {
        let state = caller.data();
        if state.emitted.len() >= MAX_SANDBOX_NODES {
            return Ok(HOST_ERR_BUDGET_EXCEEDED);
        }
        match check_vector_budget(
            command_count,
            state.vector_paths_emitted,
            state.vector_commands_emitted,
        ) {
            Ok(count) => count,
            Err(code) => return Ok(code),
        }
    };
    charge_host_fuel(
        caller,
        (count as u64).saturating_mul(HOST_FUEL_VECTOR_COMMAND),
    )?;
    let Some(memory) = guest_memory(caller) else {
        return Ok(HOST_ERR_BAD_MEMORY);
    };
    let start = commands_ptr as usize;
    let Some(end) = count
        .checked_mul(SANDBOX_VECTOR_COMMAND_BYTES)
        .and_then(|len| start.checked_add(len))
    else {
        return Ok(HOST_ERR_BAD_MEMORY);
    };
    let viewport = caller.data().input.viewport_size;
    let scale_factor = caller.data().input.scale_factor;
    let decoded = {
        let Some(bytes) = memory.data(&*caller).get(start..end) else {
            return Ok(HOST_ERR_BAD_MEMORY);
        };
        match decode_vector_path(bytes, style, viewport, scale_factor) {
            Ok(decoded) => decoded,
            Err(code) => return Ok(code),
        }
    };
    let state = caller.data_mut();
    let Some(id) = state.alloc_id() else {
        return Ok(HOST_ERR_BUDGET_EXCEEDED);
    };
    state.vector_paths_emitted += 1;
    state.vector_commands_emitted += decoded.commands;
    state.push_decoration(layer, parent, SceneNode::new(id, decoded.kind));
    Ok(0)
}

fn charge_host_fuel(
    caller: &mut wasmi::Caller<'_, SandboxHostState>,
    cost: u64,
) -> Result<(), wasmi::Error> {
    let remaining = caller.as_context().get_fuel().unwrap_or(0);
    if remaining < cost {
        let _ = caller.as_context_mut().set_fuel(0);
        return Err(wasmi::Error::from(wasmi::TrapCode::OutOfFuel));
    }
    let _ = caller.as_context_mut().set_fuel(remaining - cost);
    Ok(())
}

fn guest_memory(caller: &mut wasmi::Caller<'_, SandboxHostState>) -> Option<wasmi::Memory> {
    caller
        .get_export("memory")
        .and_then(wasmi::Extern::into_memory)
}

/// `count` records of `size` bytes at `ptr`, or none when they do not all lie
/// in the module's memory. No records need no pointer.
fn guest_records(data: &[u8], ptr: u32, count: usize, size: usize) -> Option<&[u8]> {
    if count == 0 {
        return Some(&[]);
    }
    let start = ptr as usize;
    let end = start.checked_add(count.checked_mul(size)?)?;
    data.get(start..end)
}

fn write_guest_memory(
    caller: &mut wasmi::Caller<'_, SandboxHostState>,
    out_ptr: u32,
    bytes: &[u8],
) -> i32 {
    let Some(memory) = guest_memory(caller) else {
        return HOST_ERR_BAD_MEMORY;
    };
    let start = out_ptr as usize;
    let Some(end) = start.checked_add(bytes.len()) else {
        return HOST_ERR_BAD_MEMORY;
    };
    let data = memory.data_mut(caller);
    if end > data.len() {
        return HOST_ERR_BAD_MEMORY;
    }
    data[start..end].copy_from_slice(bytes);
    0
}

fn all_finite(values: &[f32]) -> bool {
    values.iter().all(|v| v.is_finite())
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

fn finite_non_neg_or_zero(value: f32) -> f32 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        0.0
    }
}

fn clamped_color(r: f32, g: f32, b: f32, a: f32) -> ColorRgba {
    ColorRgba([
        r.clamp(0.0, 1.0),
        g.clamp(0.0, 1.0),
        b.clamp(0.0, 1.0),
        a.clamp(0.0, 1.0),
    ])
}

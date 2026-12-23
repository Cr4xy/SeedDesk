//! A host for a theme's own tests, on ordinary computers.
//!
//! [`MockHost`] runs a world's exports as the sandbox does and keeps its rules:
//! which export may call what, every limit, and what counts as valid. It
//! draws nothing; it answers what was asked for. It does not measure fuel, and
//! its text metrics are made up.
//!
//! ```
//! use seeddesk_theme_sdk::{mock::MockHost, set_next_wake_ms};
//!
//! let mut host = MockHost::new();
//! let step = host.step(&[], || set_next_wake_ms(250));
//! assert_eq!(step.next_wake_ms, Some(250));
//! ```

use core::cell::RefCell;
use std::string::{String, ToString};
use std::thread_local;
use std::vec::Vec;

use crate::*;

/// Node numbers start here, as the sandbox's do.
const FIRST_NODE: i64 = 0x7000_0000_0000_0000;

/// A material the bundle declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MockMaterial {
    pub shader_id: u64,
    /// The one simulation it may step.
    pub simulation: Option<u64>,
}

/// Where the test says the world is. Every field may be changed between calls.
#[derive(Clone, Debug)]
pub struct MockHost {
    pub time_ms: f64,
    pub dt_ms: f32,
    pub frame_seq: u64,
    pub pointer_pos: [f32; 2],
    pub pointer_vel: [f32; 2],
    pub viewport_size: [f32; 2],
    pub viewport_origin: [f32; 2],
    pub scale_factor: f32,
    pub accessibility: Accessibility,
    /// The open windows, or none while the person does not let themes see any.
    pub windows: Option<Vec<AnonymizedWindowRect>>,
    /// Where the transition a window is bent for leads, from its middle.
    pub lattice_target: Option<[f32; 2]>,
    pub text_assets: Vec<String>,
    /// The bundle's pictures.
    pub images: Vec<u64>,
    /// The bundle's materials, in the order it lists them.
    pub materials: Vec<MockMaterial>,
    pub allowed_layers: Vec<DecorationLayer>,
    pub sound_on: bool,
    /// The unused chrome of the output being drawn, as the host hands it to a theme granted
    /// it; told only while `world_render_output` runs.
    pub chrome_slots: Vec<MockChromeSlot>,
    call: Call,
}

/// One chrome slot the test hands the module.
#[derive(Clone, Debug, PartialEq)]
pub struct MockChromeSlot {
    pub slot_id: u64,
    pub kind: ChromeSlotKind,
    pub edge_flags: u32,
    pub bounds: Rect,
    pub anchor: Rect,
    /// The world names of its linked controls, in bar order.
    pub controls: Vec<u64>,
    pub active_control: Option<u32>,
    pub target_id: u64,
}

impl MockChromeSlot {
    fn to_wire_bytes(&self) -> [u8; CHROME_SLOT_INFO_BYTES] {
        let mut out = [0u8; CHROME_SLOT_INFO_BYTES];
        out[0..8].copy_from_slice(&self.slot_id.to_le_bytes());
        out[8..12].copy_from_slice(&(self.kind as u32).to_le_bytes());
        out[12..16].copy_from_slice(&self.edge_flags.to_le_bytes());
        let (b, a) = (self.bounds, self.anchor);
        for (i, v) in [b.x, b.y, b.width, b.height, a.x, a.y, a.width, a.height]
            .into_iter()
            .enumerate()
        {
            out[16 + 4 * i..20 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        let controls = self.controls.len().min(MAX_CHROME_SLOT_CONTROLS) as u32;
        out[48..52].copy_from_slice(&controls.to_le_bytes());
        let active = self
            .active_control
            .filter(|at| *at < controls)
            .map_or(-1, |at| at as i32);
        out[52..56].copy_from_slice(&active.to_le_bytes());
        out[56..64].copy_from_slice(&self.target_id.to_le_bytes());
        out
    }
}

impl Default for MockHost {
    fn default() -> Self {
        Self {
            time_ms: 0.0,
            dt_ms: 0.0,
            frame_seq: 0,
            pointer_pos: [0.0; 2],
            pointer_vel: [0.0; 2],
            viewport_size: [1920.0, 1080.0],
            viewport_origin: [0.0; 2],
            scale_factor: 1.0,
            accessibility: Accessibility::default(),
            windows: Some(Vec::new()),
            lattice_target: None,
            text_assets: Vec::new(),
            images: Vec::new(),
            materials: Vec::new(),
            allowed_layers: std::vec![
                DecorationLayer::Background,
                DecorationLayer::WindowChromeDecoration,
                DecorationLayer::AmbientForeground,
            ],
            sound_on: true,
            chrome_slots: Vec::new(),
            call: Call::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Step,
    Render,
    Lattice,
}

/// What the running export did so far.
#[derive(Clone, Debug, Default)]
struct Call {
    phase: Phase,
    events: Vec<WorldEvent>,
    voices: Vec<SynthVoice>,
    next_wake_ms: Option<u32>,
    drawn: Vec<Drawn>,
    data_textures: [Option<MockDataTexture>; MAX_DATA_TEXTURE_SLOTS],
    memory: Vec<u8>,
}

/// What a `world_step` asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct MockStep {
    /// The voices to play, clamped into their ranges.
    pub voices: Vec<SynthVoice>,
    /// When the world wants its next step; none means it is idle.
    pub next_wake_ms: Option<u32>,
    pub data_textures: [Option<MockDataTexture>; MAX_DATA_TEXTURE_SLOTS],
}

/// What a `world_render_output` drew.
#[derive(Clone, Debug, PartialEq)]
pub struct MockFrame {
    /// In drawing order.
    pub drawn: Vec<Drawn>,
    pub data_textures: [Option<MockDataTexture>; MAX_DATA_TEXTURE_SLOTS],
}

#[derive(Clone, Debug, PartialEq)]
pub struct MockDataTexture {
    pub width: u32,
    pub height: u32,
    pub texels: Vec<[f32; 4]>,
}

/// A lattice the host accepted.
#[derive(Clone, Debug, PartialEq)]
pub struct MockLattice {
    pub smooth: bool,
    pub offsets: Vec<[f32; 2]>,
    /// Empty, or one shade per control point.
    pub shade: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drawn {
    pub node: i64,
    /// The group it was drawn in.
    pub parent: Option<i64>,
    pub layer: DecorationLayer,
    pub what: Shape,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Group {
        translation: [f32; 3],
        opacity: f32,
    },
    /// A group the host opened in a chrome slot, on the chrome layer.
    ChromeSlotGroup {
        slot_id: u64,
        opacity: f32,
    },
    SdfBox {
        rect: Rect,
        corner_radius: f32,
        color: [f32; 4],
    },
    Image {
        resource_id: u64,
        rect: Rect,
        tint: [f32; 4],
    },
    MaterialPass {
        shader_id: u64,
        rect: Rect,
        uniforms: [f32; 4],
        simulation: Option<u64>,
    },
    Quad {
        rect: Rect,
        z: f32,
        tilt: [f32; 2],
        color: [f32; 4],
    },
    /// One mesh, whole and as it was given, however many nodes the sandbox
    /// makes of it.
    Mesh {
        desc: Mesh3dDesc,
        vertices: Vec<Mesh3dVertex>,
        indices: Vec<u16>,
        lights: Vec<Mesh3dLight>,
    },
    Text {
        text: String,
        pos: [f32; 2],
        font_px: f32,
        rgba: u32,
    },
    Path {
        commands: Vec<PathCommand>,
        flags: u32,
        fill_rgba: u32,
        stroke_rgba: u32,
        stroke_width: f32,
        miter_limit: f32,
        opacity: f32,
    },
}

/// The type of the `eval_window_lattice` export.
pub type LatticeExport = extern "C" fn(u32, u32, f32, f32, f32, u32, u32) -> i32;

thread_local! {
    /// The host whose export runs on this thread.
    static RUNNING: RefCell<Option<MockHost>> = const { RefCell::new(None) };
}

/// Answers an import from the running host, or none when no export runs.
pub(crate) fn with_running<R>(answer: impl FnOnce(&mut MockHost) -> R) -> Option<R> {
    RUNNING.with(|running| running.borrow_mut().as_mut().map(answer))
}

impl MockHost {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `world_step` with `events`.
    ///
    /// # Panics
    ///
    /// When an export of a mock host already runs on this thread.
    pub fn step(&mut self, events: &[WorldEvent], export: impl FnOnce()) -> MockStep {
        let ((), call) = self.run(
            Call {
                phase: Phase::Step,
                events: events.iter().take(MAX_QUEUED_EVENTS).copied().collect(),
                ..Call::default()
            },
            export,
        );
        MockStep {
            voices: call.voices,
            next_wake_ms: call.next_wake_ms,
            data_textures: call.data_textures,
        }
    }

    /// Runs `world_render_output`.
    ///
    /// # Panics
    ///
    /// When an export of a mock host already runs on this thread.
    pub fn render(&mut self, export: impl FnOnce()) -> MockFrame {
        let ((), call) = self.run(
            Call {
                phase: Phase::Render,
                ..Call::default()
            },
            export,
        );
        MockFrame {
            drawn: call.drawn,
            data_textures: call.data_textures,
        }
    }

    /// Runs `eval_window_lattice` and checks its answer as the sandbox does:
    /// none when the window stays flat.
    ///
    /// # Panics
    ///
    /// When an export of a mock host already runs on this thread.
    pub fn bend(
        &mut self,
        request: &WindowLatticeRequest,
        export: LatticeExport,
    ) -> Option<MockLattice> {
        let (answer, call) = self.run(
            Call {
                phase: Phase::Lattice,
                ..Call::default()
            },
            || {
                export(
                    request.window_id_hash,
                    request.mode as u32,
                    request.progress,
                    request.width,
                    request.height,
                    request.cols,
                    request.rows,
                )
            },
        );
        read_lattice(&call.memory, answer, request)
    }

    fn run<R>(&mut self, call: Call, export: impl FnOnce() -> R) -> (R, Call) {
        /// Takes the host off the thread even when the export panics.
        struct Finish;
        impl Drop for Finish {
            fn drop(&mut self) {
                RUNNING.with(|running| running.borrow_mut().take());
            }
        }
        let running = Self {
            call,
            ..self.clone()
        };
        RUNNING.with(|slot| {
            let mut slot = slot.borrow_mut();
            assert!(slot.is_none(), "an export already runs on this thread");
            *slot = Some(running);
        });
        let finish = Finish;
        let answer = export();
        let ran = RUNNING.with(|slot| slot.borrow_mut().take());
        drop(finish);
        (answer, ran.map(|host| host.call).unwrap_or_default())
    }

    fn windows(&self) -> Option<&[AnonymizedWindowRect]> {
        if self.call.phase == Phase::Lattice {
            return None;
        }
        let windows = self.windows.as_deref()?;
        Some(&windows[..windows.len().min(MAX_SANDBOX_WINDOWS)])
    }

    fn event(&self, index: i32) -> Option<&WorldEvent> {
        self.call.events.get(usize::try_from(index).ok()?)
    }

    fn layer(&self, raw: i32) -> Option<DecorationLayer> {
        DecorationLayer::from_i32(raw).filter(|layer| self.allowed_layers.contains(layer))
    }

    fn has_group(&self, node: i64, layer: DecorationLayer) -> bool {
        self.call.drawn.iter().any(|drawn| {
            drawn.node == node
                && drawn.layer == layer
                && matches!(
                    drawn.what,
                    Shape::Group { .. } | Shape::ChromeSlotGroup { .. }
                )
        })
    }

    /// Whether `node` is a group opened in a chrome slot.
    fn is_slot_group(&self, node: i64) -> bool {
        self.call
            .drawn
            .iter()
            .any(|drawn| drawn.node == node && matches!(drawn.what, Shape::ChromeSlotGroup { .. }))
    }

    /// The layer `raw` names under `parent`: one the bundle allows, or the chrome layer in a
    /// chrome slot's group, which the slot allows.
    fn layer_under(&self, raw: i32, parent: i64) -> Option<DecorationLayer> {
        self.layer(raw).or_else(|| {
            (DecorationLayer::from_i32(raw) == Some(DecorationLayer::WindowChromeDecoration)
                && self.is_slot_group(parent))
            .then_some(DecorationLayer::WindowChromeDecoration)
        })
    }

    fn slots(&self) -> &[MockChromeSlot] {
        if self.call.phase == Phase::Render {
            &self.chrome_slots[..self.chrome_slots.len().min(MAX_CHROME_SLOTS)]
        } else {
            &[]
        }
    }

    /// Draws a node whose own arguments are `valid`, answering 0 when refused.
    fn draw(&mut self, valid: bool, parent: i64, layer: i32, what: Shape) -> i64 {
        let Some(layer) = self.layer_under(layer, parent) else {
            return 0;
        };
        if !valid || (parent != 0 && !self.has_group(parent, layer)) {
            return 0;
        }
        self.push(layer, (parent != 0).then_some(parent), what)
            .unwrap_or(0)
    }

    fn push(&mut self, layer: DecorationLayer, parent: Option<i64>, what: Shape) -> Option<i64> {
        let count = self.call.drawn.len();
        if self.call.phase != Phase::Render || count >= MAX_SANDBOX_NODES {
            return None;
        }
        let node = FIRST_NODE + count as i64;
        self.call.drawn.push(Drawn {
            node,
            parent,
            layer,
            what,
        });
        Some(node)
    }

    /// Keeps a lattice's answer in the stand-in for the module's memory and
    /// answers where it lies.
    pub(crate) fn take_lattice(&mut self, words: impl Iterator<Item = u32>) -> i32 {
        let at = self.call.memory.len();
        self.call.memory.extend(words.flat_map(u32::to_le_bytes));
        at as i32
    }
}

/// The imports, as `ffi` declares them.
#[allow(clippy::too_many_arguments)]
impl MockHost {
    pub(crate) fn host_time_ms(&self) -> f64 {
        if self.time_ms.is_finite() {
            self.time_ms
        } else {
            0.0
        }
    }

    pub(crate) fn host_dt_ms(&self) -> f32 {
        if self.accessibility.reduce_motion {
            0.0
        } else {
            finite_or_zero(self.dt_ms).max(0.0)
        }
    }

    pub(crate) fn host_frame_seq(&self) -> i64 {
        self.frame_seq as i64
    }

    pub(crate) fn host_pointer_x(&self) -> f32 {
        finite_or_zero(self.pointer_pos[0])
    }

    pub(crate) fn host_pointer_y(&self) -> f32 {
        finite_or_zero(self.pointer_pos[1])
    }

    pub(crate) fn host_pointer_vx(&self) -> f32 {
        finite_or_zero(self.pointer_vel[0])
    }

    pub(crate) fn host_pointer_vy(&self) -> f32 {
        finite_or_zero(self.pointer_vel[1])
    }

    pub(crate) fn host_viewport_w(&self) -> f32 {
        finite_or_zero(self.viewport_size[0]).max(0.0)
    }

    pub(crate) fn host_viewport_h(&self) -> f32 {
        finite_or_zero(self.viewport_size[1]).max(0.0)
    }

    pub(crate) fn host_scale_factor(&self) -> f32 {
        if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        }
    }

    pub(crate) fn host_reduce_motion(&self) -> i32 {
        i32::from(self.accessibility.reduce_motion)
    }

    pub(crate) fn host_high_contrast(&self) -> i32 {
        i32::from(self.accessibility.high_contrast)
    }

    pub(crate) fn host_screen_effects_off(&self) -> i32 {
        i32::from(self.accessibility.screen_effects_off)
    }

    pub(crate) fn emit_group(&mut self, x: f32, y: f32, z: f32, opacity: f32, layer: i32) -> i64 {
        let what = Shape::Group {
            translation: [x, y, z],
            opacity: opacity.clamp(0.0, 1.0),
        };
        self.draw(all_finite(&[x, y, z, opacity]), 0, layer, what)
    }

    pub(crate) fn emit_sdf_box(
        &mut self,
        parent: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer: i32,
    ) -> i64 {
        let valid =
            all_finite(&[x, y, w, h, radius, r, g, b, a]) && w >= 0.0 && h >= 0.0 && radius >= 0.0;
        let what = Shape::SdfBox {
            rect: Rect::new(x, y, w, h),
            corner_radius: radius,
            color: unit([r, g, b, a]),
        };
        self.draw(valid, parent, layer, what)
    }

    pub(crate) fn emit_image_asset(
        &mut self,
        parent: i64,
        resource_id: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer: i32,
    ) -> i64 {
        let valid = resource_id >= 0
            && all_finite(&[x, y, w, h, r, g, b, a])
            && w >= 0.0
            && h >= 0.0
            && self.images.contains(&(resource_id as u64));
        let what = Shape::Image {
            resource_id: resource_id as u64,
            rect: Rect::new(x, y, w, h),
            tint: unit([r, g, b, a]),
        };
        self.draw(valid, parent, layer, what)
    }

    pub(crate) fn emit_material_pass(
        &mut self,
        parent: i64,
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
        layer: i32,
    ) -> i64 {
        let named = shader_id >= 0 && ping_pong_id >= 0;
        let shader_id = shader_id as u64;
        let simulation = (ping_pong_id != 0).then_some(ping_pong_id as u64);
        let declared = self.materials.iter().any(|material| {
            material.shader_id == shader_id
                && (simulation.is_none() || material.simulation == simulation)
        });
        let valid =
            named && declared && all_finite(&[x, y, w, h, u0, u1, u2, u3]) && w >= 0.0 && h >= 0.0;
        let what = Shape::MaterialPass {
            shader_id,
            rect: Rect::new(x, y, w, h),
            uniforms: [u0, u1, u2, u3],
            simulation,
        };
        self.draw(valid, parent, layer, what)
    }

    pub(crate) fn emit_mesh3d_quad(
        &mut self,
        parent: i64,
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
        layer: i32,
    ) -> i64 {
        let valid =
            all_finite(&[x, y, w, h, z, tilt_x, tilt_y, r, g, b, a]) && w >= 0.0 && h >= 0.0;
        let what = Shape::Quad {
            rect: Rect::new(x, y, w, h),
            z,
            tilt: [tilt_x, tilt_y],
            color: unit([r, g, b, a]),
        };
        self.draw(valid, parent, layer, what)
    }

    /// # Safety
    ///
    /// `desc` must be valid for one descriptor, and the others for as many
    /// records as the count after them, or null.
    pub(crate) unsafe fn emit_mesh3d_buffers(
        &mut self,
        parent: i64,
        layer: i32,
        desc: *const Mesh3dDesc,
        vertices: *const Mesh3dVertex,
        vertex_count: u32,
        indices: *const u16,
        index_count: u32,
        lights: *const Mesh3dLight,
        light_count: u32,
    ) -> i64 {
        // SAFETY: the caller's promise.
        let mesh = unsafe {
            self.read_mesh(
                parent,
                layer,
                (desc, 1),
                (vertices, vertex_count),
                (indices, index_count),
                (lights, light_count),
            )
        };
        match mesh {
            Ok((layer, what)) => self
                .push(layer, (parent != 0).then_some(parent), what)
                .unwrap_or(i64::from(HOST_ERR_BUDGET_EXCEEDED)),
            Err(code) => i64::from(code),
        }
    }

    /// Reads a mesh and checks it as the sandbox does, in the same order.
    ///
    /// # Safety
    ///
    /// Every pointer must be valid for as many records as its count, or null.
    unsafe fn read_mesh(
        &self,
        parent: i64,
        layer: i32,
        desc: (*const Mesh3dDesc, u32),
        vertices: (*const Mesh3dVertex, u32),
        indices: (*const u16, u32),
        lights: (*const Mesh3dLight, u32),
    ) -> Result<(DecorationLayer, Shape), i32> {
        if self.call.phase != Phase::Render {
            return Err(HOST_ERR_WRONG_PHASE);
        }
        let layer = self.layer(layer).ok_or(HOST_ERR_FORBIDDEN)?;
        if (parent != 0 && !self.has_group(parent, layer))
            || vertices.1 == 0
            || indices.1 == 0
            || !indices.1.is_multiple_of(3)
        {
            return Err(HOST_ERR_INVALID_INPUT);
        }
        let meshes = self
            .call
            .drawn
            .iter()
            .filter_map(|drawn| match &drawn.what {
                Shape::Mesh {
                    vertices, indices, ..
                } => Some((vertices.len(), indices.len())),
                _ => None,
            });
        let (used_vertices, used_indices) =
            meshes.fold((0, 0), |sum, mesh| (sum.0 + mesh.0, sum.1 + mesh.1));
        if vertices.1 as usize > MAX_SANDBOX_MESH3D_VERTICES_PER_NODE
            || indices.1 as usize > MAX_SANDBOX_MESH3D_INDICES_PER_NODE
            || lights.1 as usize > MAX_SANDBOX_MESH3D_LIGHTS
            || used_vertices + vertices.1 as usize > MAX_SANDBOX_MESH3D_VERTICES_PER_FRAME
            || used_indices + indices.1 as usize > MAX_SANDBOX_MESH3D_INDICES_PER_FRAME
        {
            return Err(HOST_ERR_BUDGET_EXCEEDED);
        }
        // SAFETY: the caller's promise.
        let (desc, vertices, indices, lights) = unsafe {
            (
                read_records(desc)?,
                read_records(vertices)?,
                read_records(indices)?,
                read_records(lights)?,
            )
        };
        let [desc] = desc[..] else {
            return Err(HOST_ERR_INVALID_INPUT);
        };
        if !mesh_desc_is_valid(&desc)
            || !lights.iter().all(mesh_light_is_valid)
            || !vertices.iter().all(mesh_vertex_is_valid)
        {
            return Err(HOST_ERR_INVALID_INPUT);
        }
        let mut colors: Vec<u32> = Vec::new();
        for triangle in indices.as_chunks::<3>().0 {
            let corners = triangle.map(|index| vertices.get(usize::from(index)));
            let [Some(a), Some(b), Some(c)] = corners else {
                return Err(HOST_ERR_INVALID_INPUT);
            };
            if a.color != b.color || a.color != c.color {
                return Err(HOST_ERR_INVALID_INPUT);
            }
            if !colors.contains(&a.color) {
                if colors.len() == MAX_SANDBOX_MESH3D_COLORS {
                    return Err(HOST_ERR_BUDGET_EXCEEDED);
                }
                colors.push(a.color);
            }
        }
        let what = Shape::Mesh {
            desc: Mesh3dDesc {
                roughness: desc.roughness.clamp(0.0, 1.0),
                metallic: desc.metallic.clamp(0.0, 1.0),
                opacity: desc.opacity.clamp(0.0, 1.0),
                ..desc
            },
            vertices,
            indices,
            lights,
        };
        Ok((layer, what))
    }

    pub(crate) fn host_event_count(&self) -> i32 {
        self.call.events.len() as i32
    }

    pub(crate) fn host_event_kind(&self, index: i32) -> i32 {
        self.event(index).map_or(0, WorldEvent::kind_code)
    }

    pub(crate) fn host_event_id(&self, index: i32) -> i64 {
        self.event(index).map_or(0, WorldEvent::id) as i64
    }

    pub(crate) fn host_event_value(&self, index: i32, field: i32) -> f32 {
        let value = |event: &WorldEvent| {
            let field = usize::try_from(field).ok()?;
            event.values().get(field).copied()
        };
        self.event(index).and_then(value).unwrap_or(0.0)
    }

    pub(crate) fn host_event_time_ms(&self, index: i32) -> f64 {
        self.event(index).map_or(0.0, WorldEvent::timestamp_ms)
    }

    pub(crate) fn host_viewport_x(&self) -> f32 {
        if self.call.phase == Phase::Render {
            self.viewport_origin[0]
        } else {
            0.0
        }
    }

    pub(crate) fn host_viewport_y(&self) -> f32 {
        if self.call.phase == Phase::Render {
            self.viewport_origin[1]
        } else {
            0.0
        }
    }

    pub(crate) fn host_set_next_wake_ms(&mut self, delay_ms: i32) {
        if self.call.phase == Phase::Step {
            self.call.next_wake_ms = match delay_ms as u32 {
                u32::MAX => None,
                delay_ms => Some(delay_ms.min(MAX_NEXT_WAKE_MS)),
            };
        }
    }

    pub(crate) fn audio_play_synth(
        &mut self,
        waveform: i32,
        frequency_hz: f32,
        duration_ms: f32,
        gain: f32,
        attack_ms: f32,
        decay_ms: f32,
        brightness: f32,
        pan: f32,
    ) -> i32 {
        if self.call.phase != Phase::Step {
            return SynthAnswer::NotStepping as i32;
        }
        let numbers = [
            frequency_hz,
            duration_ms,
            gain,
            attack_ms,
            decay_ms,
            brightness,
            pan,
        ];
        let (Some(waveform), true) = (SynthWaveform::from_i32(waveform), all_finite(&numbers))
        else {
            return SynthAnswer::Invalid as i32;
        };
        if !self.sound_on {
            return SynthAnswer::Muted as i32;
        }
        if self.call.voices.len() >= MAX_SYNTH_VOICES_PER_STEP {
            return SynthAnswer::StepFull as i32;
        }
        let duration_ms = duration_ms.clamp(*SYNTH_DURATION_MS.start(), *SYNTH_DURATION_MS.end());
        self.call.voices.push(SynthVoice {
            waveform,
            frequency_hz: frequency_hz
                .clamp(*SYNTH_FREQUENCY_HZ.start(), *SYNTH_FREQUENCY_HZ.end()),
            duration_ms,
            gain: gain.clamp(*SYNTH_GAIN.start(), *SYNTH_GAIN.end()),
            attack_ms: attack_ms.clamp(0.0, duration_ms),
            decay_ms: decay_ms.clamp(0.0, duration_ms),
            brightness: brightness.clamp(0.0, 1.0),
            pan: pan.clamp(-1.0, 1.0),
        });
        SynthAnswer::Playing as i32
    }

    pub(crate) fn host_window_count(&self) -> u32 {
        self.windows().map_or(0, |windows| windows.len() as u32)
    }

    /// # Safety
    ///
    /// `out` must be valid for [`SANDBOX_WINDOW_RECT_BYTES`] bytes, or null.
    pub(crate) unsafe fn host_window_rect(&self, index: u32, out: *mut u8) -> i32 {
        let Some(windows) = self.windows() else {
            return HOST_ERR_FORBIDDEN;
        };
        let Some(window) = windows.get(index as usize) else {
            return HOST_ERR_OUT_OF_RANGE;
        };
        // SAFETY: the caller's promise.
        unsafe { write_bytes(out, &window.to_wire_bytes()) }
    }

    /// # Safety
    ///
    /// `out` must be valid for two `f32`, or null.
    pub(crate) unsafe fn host_lattice_target(&self, out: *mut f32) -> i32 {
        if self.call.phase != Phase::Lattice {
            return HOST_ERR_WRONG_PHASE;
        }
        let reachable = |along: &f32| along.abs() <= MAX_WINDOW_LATTICE_TARGET;
        let Some([dx, dy]) = self.lattice_target.filter(|at| at.iter().all(reachable)) else {
            return 0;
        };
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&dx.to_ne_bytes());
        bytes[4..].copy_from_slice(&dy.to_ne_bytes());
        // SAFETY: the caller's promise.
        match unsafe { write_bytes(out.cast(), &bytes) } {
            refused if refused < 0 => refused,
            _ => 1,
        }
    }

    pub(crate) fn host_material_id(&self, index: i32) -> i64 {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.materials.get(index))
            .and_then(|material| i64::try_from(material.shader_id).ok())
            .unwrap_or(0)
    }

    pub(crate) fn host_asset_id(&self, index: i32) -> i64 {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.images.get(index))
            .and_then(|id| i64::try_from(*id).ok())
            .unwrap_or(0)
    }

    pub(crate) fn host_text_asset_len(&self, index: u32) -> i32 {
        self.text_assets
            .get(index as usize)
            .and_then(|text| i32::try_from(text.len()).ok())
            .unwrap_or(HOST_ERR_OUT_OF_RANGE)
    }

    /// # Safety
    ///
    /// `out` must be valid for `out_len` bytes, or null.
    pub(crate) unsafe fn host_read_text_asset(
        &self,
        index: u32,
        offset: u32,
        out: *mut u8,
        out_len: u32,
    ) -> i32 {
        let text = self.text_assets.get(index as usize);
        let Some(rest) = text.and_then(|text| text.as_bytes().get(offset as usize..)) else {
            return HOST_ERR_OUT_OF_RANGE;
        };
        let count = rest
            .len()
            .min(out_len as usize)
            .min(MAX_TEXT_ASSET_READ_BYTES);
        // SAFETY: the caller's promise, and `count` is at most `out_len`.
        match unsafe { write_bytes(out, &rest[..count]) } {
            0 => count as i32,
            error => error,
        }
    }

    /// Measures as if every character were half as wide as the font is high.
    ///
    /// # Safety
    ///
    /// `text` must be valid for `text_len` bytes and `out` for 8, or null.
    pub(crate) unsafe fn host_measure_background_text(
        &self,
        text: *const u8,
        text_len: u32,
        font_px: f32,
        out: *mut u8,
    ) -> i32 {
        // SAFETY: the caller's promise.
        let text = match unsafe { decorative_text(text, text_len, MAX_TEXT_MEASURE_BYTES) } {
            Ok(text) => text,
            Err(code) => return code,
        };
        let Some(font_px) = font_size(font_px) else {
            return HOST_ERR_INVALID_INPUT;
        };
        let size = [text.chars().count() as f32 * font_px * 0.5, font_px * 1.25];
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&size[0].to_le_bytes());
        bytes[4..].copy_from_slice(&size[1].to_le_bytes());
        // SAFETY: the caller's promise.
        unsafe { write_bytes(out, &bytes) }
    }

    /// # Safety
    ///
    /// `text` must be valid for `text_len` bytes, or null.
    pub(crate) unsafe fn host_emit_background_text(
        &mut self,
        layer: i32,
        x: f32,
        y: f32,
        font_px: f32,
        rgba: u32,
        text: *const u8,
        text_len: u32,
    ) -> i32 {
        if self.call.phase != Phase::Render {
            return HOST_ERR_WRONG_PHASE;
        }
        if self.layer(layer) != Some(DecorationLayer::Background) {
            return HOST_ERR_FORBIDDEN;
        }
        let Some(font_px) = font_size(font_px).filter(|_| all_finite(&[x, y]) && text_len > 0)
        else {
            return HOST_ERR_INVALID_INPUT;
        };
        // SAFETY: the caller's promise.
        let text = match unsafe { decorative_text(text, text_len, MAX_SANDBOX_TEXT_LINE_BYTES) } {
            Ok(text) => text,
            Err(code) => return code,
        };
        let lines = self
            .call
            .drawn
            .iter()
            .filter_map(|drawn| match &drawn.what {
                Shape::Text { text, .. } => Some(text.chars().count()),
                _ => None,
            });
        let (count, characters) = lines.fold((0, 0), |(n, sum), line| (n + 1, sum + line));
        if count >= MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME
            || characters + text.chars().count() > MAX_SANDBOX_BG_TEXT_CHARS_PER_FRAME
        {
            return HOST_ERR_BUDGET_EXCEEDED;
        }
        let what = Shape::Text {
            text: text.to_string(),
            pos: [x, y],
            font_px,
            rgba,
        };
        self.push(DecorationLayer::Background, None, what)
            .map_or(HOST_ERR_BUDGET_EXCEEDED, |_| 0)
    }

    pub(crate) fn host_chrome_slot_count(&self) -> i32 {
        self.slots().len() as i32
    }

    /// # Safety
    ///
    /// `out` must be valid for [`CHROME_SLOT_INFO_BYTES`] bytes, or null.
    pub(crate) unsafe fn host_chrome_slot_info(&self, index: i32, out: *mut u8) -> i32 {
        if self.call.phase != Phase::Render {
            return HOST_ERR_WRONG_PHASE;
        }
        let Some(slot) = usize::try_from(index)
            .ok()
            .and_then(|i| self.slots().get(i))
        else {
            return HOST_ERR_OUT_OF_RANGE;
        };
        // SAFETY: the caller's promise.
        unsafe { write_bytes(out, &slot.to_wire_bytes()) }
    }

    pub(crate) fn host_chrome_slot_control(&self, slot: i32, control: i32) -> i64 {
        usize::try_from(slot)
            .ok()
            .and_then(|slot| self.slots().get(slot))
            .zip(usize::try_from(control).ok())
            .and_then(|(slot, control)| {
                slot.controls[..slot.controls.len().min(MAX_CHROME_SLOT_CONTROLS)]
                    .get(control)
                    .copied()
            })
            .and_then(|name| i64::try_from(name).ok())
            .unwrap_or(0)
    }

    pub(crate) fn host_emit_chrome_slot_group(&mut self, slot_id: i64, opacity: f32) -> i64 {
        if self.call.phase != Phase::Render {
            return i64::from(HOST_ERR_WRONG_PHASE);
        }
        if !opacity.is_finite() {
            return i64::from(HOST_ERR_INVALID_INPUT);
        }
        let Some(slot_id) = u64::try_from(slot_id)
            .ok()
            .filter(|id| self.slots().iter().any(|slot| slot.slot_id == *id))
        else {
            return i64::from(HOST_ERR_FORBIDDEN);
        };
        let what = Shape::ChromeSlotGroup {
            slot_id,
            opacity: opacity.clamp(0.0, 1.0),
        };
        self.push(DecorationLayer::WindowChromeDecoration, None, what)
            .unwrap_or(i64::from(HOST_ERR_BUDGET_EXCEEDED))
    }

    /// # Safety
    ///
    /// `commands` must be valid for `count` commands, or null.
    pub(crate) unsafe fn emit_vector_path_in(
        &mut self,
        parent: i64,
        layer: i32,
        commands: *const u8,
        count: u32,
        flags: u32,
        fill_rgba: u32,
        stroke_rgba: u32,
        stroke_width: f32,
        miter_limit: f32,
        opacity: f32,
    ) -> i32 {
        if self.call.phase != Phase::Render {
            return HOST_ERR_WRONG_PHASE;
        }
        let Some(layer) = self.layer_under(layer, parent) else {
            return HOST_ERR_FORBIDDEN;
        };
        if parent != 0 && !self.has_group(parent, layer) {
            return HOST_ERR_INVALID_INPUT;
        }
        // SAFETY: the caller's promise, passed on.
        unsafe {
            self.vector_path(
                layer,
                (parent != 0).then_some(parent),
                commands,
                count,
                [flags, fill_rgba, stroke_rgba],
                [stroke_width, miter_limit, opacity],
            )
        }
    }

    /// # Safety
    ///
    /// `commands` must be valid for `count` commands, or null.
    pub(crate) unsafe fn emit_vector_path(
        &mut self,
        layer: i32,
        commands: *const u8,
        count: u32,
        flags: u32,
        fill_rgba: u32,
        stroke_rgba: u32,
        stroke_width: f32,
        miter_limit: f32,
        opacity: f32,
    ) -> i32 {
        if self.call.phase != Phase::Render {
            return HOST_ERR_WRONG_PHASE;
        }
        let Some(layer) = self.layer(layer) else {
            return HOST_ERR_FORBIDDEN;
        };
        // SAFETY: the caller's promise, passed on.
        unsafe {
            self.vector_path(
                layer,
                None,
                commands,
                count,
                [flags, fill_rgba, stroke_rgba],
                [stroke_width, miter_limit, opacity],
            )
        }
    }

    /// # Safety
    ///
    /// `commands` must be valid for `count` commands, or null.
    unsafe fn vector_path(
        &mut self,
        layer: DecorationLayer,
        parent: Option<i64>,
        commands: *const u8,
        count: u32,
        [flags, fill_rgba, stroke_rgba]: [u32; 3],
        [stroke_width, miter_limit, opacity]: [f32; 3],
    ) -> i32 {
        let count = count as usize;
        if count == 0 {
            return HOST_ERR_INVALID_INPUT;
        }
        let paths = self
            .call
            .drawn
            .iter()
            .filter_map(|drawn| match &drawn.what {
                Shape::Path { commands, .. } => Some(commands.len()),
                _ => None,
            });
        let (drawn, used) = paths.fold((0, 0), |(n, sum), commands| (n + 1, sum + commands));
        if count > MAX_SANDBOX_VECTOR_PATH_COMMANDS
            || drawn >= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME
            || used + count > MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME
        {
            return HOST_ERR_BUDGET_EXCEEDED;
        }
        if commands.is_null() {
            return HOST_ERR_BAD_MEMORY;
        }
        // SAFETY: not null, and the caller's promise.
        let bytes =
            unsafe { core::slice::from_raw_parts(commands, count * SANDBOX_VECTOR_COMMAND_BYTES) };
        let records = bytes.as_chunks::<SANDBOX_VECTOR_COMMAND_BYTES>().0;
        let decoded: Option<Vec<PathCommand>> = records
            .iter()
            .map(|record| PathCommand::from_wire_bytes(record).filter(PathCommand::is_finite))
            .collect();
        let decoded =
            decoded.filter(|commands| matches!(commands.first(), Some(PathCommand::MoveTo(_))));
        let style_is_valid = path_style_is_valid(flags, stroke_width, miter_limit, opacity);
        let (Some(commands), true) = (decoded, style_is_valid) else {
            return HOST_ERR_INVALID_INPUT;
        };
        let what = Shape::Path {
            commands,
            flags,
            fill_rgba,
            stroke_rgba,
            stroke_width,
            miter_limit: miter_limit.clamp(1.0, MAX_SANDBOX_MITER_LIMIT),
            opacity: opacity.clamp(0.0, 1.0),
        };
        self.push(layer, parent, what)
            .map_or(HOST_ERR_BUDGET_EXCEEDED, |_| 0)
    }

    /// # Safety
    ///
    /// `values` must be valid for `len_bytes` bytes, or null.
    pub(crate) unsafe fn write_data_texture(
        &mut self,
        slot: u32,
        width: u32,
        height: u32,
        values: *const f32,
        len_bytes: u32,
    ) -> i32 {
        if self.call.phase == Phase::Lattice {
            return HOST_ERR_WRONG_PHASE;
        }
        let Some(place) = self.call.data_textures.get_mut(slot as usize) else {
            return HOST_ERR_OUT_OF_RANGE;
        };
        if width == 0 || height == 0 {
            return HOST_ERR_INVALID_INPUT;
        }
        let texels = u64::from(width) * u64::from(height);
        if len_bytes as usize > MAX_DATA_TEXTURE_BYTES || texels > MAX_DATA_TEXTURE_TEXELS as u64 {
            return HOST_ERR_BUDGET_EXCEEDED;
        }
        if texels * DATA_TEXTURE_TEXEL_BYTES as u64 != u64::from(len_bytes) {
            return HOST_ERR_INVALID_INPUT;
        }
        if values.is_null() {
            return HOST_ERR_BAD_MEMORY;
        }
        // SAFETY: not null, and the caller's promise.
        let values = unsafe { core::slice::from_raw_parts(values, texels as usize * 4) };
        let texels = values.as_chunks::<4>().0.iter();
        *place = Some(MockDataTexture {
            width,
            height,
            texels: texels.map(|texel| texel.map(finite_or_zero)).collect(),
        });
        0
    }
}

fn path_style_is_valid(flags: u32, stroke_width: f32, miter_limit: f32, opacity: f32) -> bool {
    let known = VECTOR_PATH_FILL
        | VECTOR_PATH_STROKE
        | VECTOR_PATH_EVEN_ODD
        | 0b11 << VECTOR_PATH_CAP_SHIFT
        | 0b11 << VECTOR_PATH_JOIN_SHIFT;
    let stroke_is_valid = flags & VECTOR_PATH_STROKE == 0
        || (stroke_width > 0.0
            && stroke_width <= MAX_SANDBOX_STROKE_WIDTH
            && miter_limit.is_finite());
    flags & !known == 0
        && flags & (VECTOR_PATH_FILL | VECTOR_PATH_STROKE) != 0
        && (flags >> VECTOR_PATH_CAP_SHIFT) & 0b11 != 0b11
        && (flags >> VECTOR_PATH_JOIN_SHIFT) & 0b11 != 0b11
        && opacity.is_finite()
        && stroke_is_valid
}

fn mesh_desc_is_valid(desc: &Mesh3dDesc) -> bool {
    let Rect {
        x,
        y,
        width,
        height,
    } = desc.bounds;
    are_coordinates(&[x, y, width, height])
        && width > 0.0
        && height > 0.0
        && are_coordinates(&desc.pose.center)
        && all_finite(&desc.pose.rotation)
        && all_finite(&[desc.roughness, desc.metallic, desc.opacity])
        && desc.flags & !MESH3D_CULL_BACK_FACES == 0
}

fn mesh_vertex_is_valid(vertex: &Mesh3dVertex) -> bool {
    are_coordinates(&vertex.pos) && is_direction(&vertex.normal) && are_coordinates(&vertex.uv)
}

fn mesh_light_is_valid(light: &Mesh3dLight) -> bool {
    let vector_is_valid = match light.kind {
        MESH3D_LIGHT_DIRECTIONAL => is_direction(&light.vector),
        MESH3D_LIGHT_POINT => are_coordinates(&light.vector),
        _ => false,
    };
    vector_is_valid
        && (0.0..=MAX_SANDBOX_MESH3D_LIGHT_INTENSITY).contains(&light.intensity)
        && (0.0..=MAX_SANDBOX_MESH3D_COORDINATE).contains(&light.radius)
}

fn are_coordinates(values: &[f32]) -> bool {
    values
        .iter()
        .all(|value| value.abs() <= MAX_SANDBOX_MESH3D_COORDINATE)
}

fn is_direction(vector: &[f32; 3]) -> bool {
    let length: f32 = vector.iter().map(|along| along * along).sum();
    are_coordinates(vector) && length.sqrt() >= 1.0e-6
}

/// # Safety
///
/// `at` must be valid for `count` records, or null.
unsafe fn read_records<T: Copy>((at, count): (*const T, u32)) -> Result<Vec<T>, i32> {
    if count == 0 {
        return Ok(Vec::new());
    }
    if at.is_null() {
        return Err(HOST_ERR_BAD_MEMORY);
    }
    // SAFETY: not null, and the caller's promise.
    Ok(unsafe { core::slice::from_raw_parts(at, count as usize) }.to_vec())
}

fn read_lattice(memory: &[u8], answer: i32, request: &WindowLatticeRequest) -> Option<MockLattice> {
    let sides = MIN_WINDOW_LATTICE_SIDE..=MAX_WINDOW_LATTICE_SIDE;
    if !sides.contains(&request.cols) || !sides.contains(&request.rows) {
        return None;
    }
    let answer = memory.get(usize::try_from(answer).ok()?..)?;
    let (words, _) = answer.as_chunks::<4>();
    let (flags, words) = words.split_first()?;
    let flags = u32::from_le_bytes(*flags);
    if flags & !(WINDOW_LATTICE_SHADE | WINDOW_LATTICE_SMOOTH) != 0 {
        return None;
    }
    let points = (request.cols as usize).checked_mul(request.rows as usize)?;
    let number = |word: &[u8; 4]| f32::from_le_bytes(*word);
    let offsets: Vec<[f32; 2]> = words
        .get(..points * 2)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[dx, dy]| [number(dx), number(dy)])
        .collect();
    let within = |along: &f32| along.abs() <= MAX_WINDOW_LATTICE_DISPLACEMENT;
    if !offsets.as_flattened().iter().all(within) {
        return None;
    }
    let shade: Vec<f32> = if flags & WINDOW_LATTICE_SHADE != 0 {
        words
            .get(points * 2..points * 3)?
            .iter()
            .map(number)
            .collect()
    } else {
        Vec::new()
    };
    all_finite(&shade).then(|| MockLattice {
        smooth: flags & WINDOW_LATTICE_SMOOTH != 0,
        offsets,
        shade: shade.iter().map(|shade| shade.clamp(-1.0, 1.0)).collect(),
    })
}

/// # Safety
///
/// `out` must be valid for `bytes.len()` bytes, or null.
unsafe fn write_bytes(out: *mut u8, bytes: &[u8]) -> i32 {
    if out.is_null() {
        return HOST_ERR_BAD_MEMORY;
    }
    // SAFETY: not null, and the caller's promise.
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
    0
}

/// # Safety
///
/// `text` must be valid for `len` bytes, or null.
unsafe fn decorative_text<'a>(text: *const u8, len: u32, most: usize) -> Result<&'a str, i32> {
    if len as usize > most {
        return Err(HOST_ERR_INVALID_INPUT);
    }
    if text.is_null() {
        return Err(HOST_ERR_BAD_MEMORY);
    }
    // SAFETY: not null, and the caller's promise.
    let bytes = unsafe { core::slice::from_raw_parts(text, len as usize) };
    match core::str::from_utf8(bytes) {
        Ok(text) if !text.chars().any(is_disallowed) => Ok(text),
        _ => Err(HOST_ERR_INVALID_INPUT),
    }
}

/// The control, direction, filler and invisible characters the sandbox keeps
/// out of decorative text.
fn is_disallowed(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

fn font_size(font_px: f32) -> Option<f32> {
    (font_px.is_finite() && font_px > 0.0)
        .then(|| font_px.clamp(MIN_SANDBOX_TEXT_FONT_PX, MAX_SANDBOX_TEXT_FONT_PX))
}

fn all_finite(values: &[f32]) -> bool {
    values.iter().all(|value| value.is_finite())
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

fn unit(color: [f32; 4]) -> [f32; 4] {
    color.map(|channel| channel.clamp(0.0, 1.0))
}

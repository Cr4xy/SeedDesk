//! Compiled `#![no_std]` WebAssembly world module for the Vitrail cathedral theme.
//!
//! Draws four hanging corner clusters of backlit rose-window medallions, metallic
//! armillary astrolabes, faceted stained-glass crystals, and top-clerestory Gothic
//! crown rosettes on `AmbientForeground` using only `seeddesk-theme-sdk` and
//! `seeddesk-theme-kit::mesh3d` (`emit_mesh3d_buffers`).
//!
//! Each ornament is emitted as an independent top-level node in logical output
//! coordinates so the sandbox's anti-spoofing sanitizer strips only whichever
//! single corner a window or control covers, leaving open cathedral margins alive
//! and silencing cleanly under Reduce Motion, High Contrast, `screen_effects_off`,
//! ExclusiveLock, or private input.

#![no_std]

use seeddesk_theme_kit::deform_curves::{
    pointed_arch, ribbed_dome, tapered_funnel, PointedArch, RibbedDome, TaperedFunnel,
};
use seeddesk_theme_kit::hand::Swings;
use seeddesk_theme_kit::lattice_curves::bend;
use seeddesk_theme_kit::math::{clamp, clamp01, exp, lerp, lerp2, sin, sin_cos, TAU};
use seeddesk_theme_kit::mesh3d::{MeshBuilder, MeshError};
use seeddesk_theme_kit::motion::SpringTuning;
use seeddesk_theme_kit::wobble::WobbleTuning;
use seeddesk_theme_sdk::{
    accessibility, asset_id, dt_ms, emit_image, emit_mesh3d_buffers, events, lattice_target,
    pack_rgba_u32, pointer_pos, set_idle, set_next_wake_ms, time_ms, viewport_origin,
    viewport_size, DecorationLayer, LatticeAnswer, LatticeSlot, Mesh3dDesc, Mesh3dLight,
    Mesh3dVertex, MeshPose, Rect, WindowLatticeMode, WindowLatticeRequest, WorldCell, WorldEvent,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Emblem geometry constants matching `seeddesk_appearance::appearance::theme::bundle`.
const EMBLEM_SHARE: f32 = 0.09;
const EMBLEM_MIN_SIDE: f32 = 64.0;
const EMBLEM_MAX_SIDE: f32 = 128.0;
const EMBLEM_INSET_SHARE: f32 = 0.5;
const EMBLEM_LEAST_INSET: f32 = 40.0;
const EMBLEM_PLINTH_SHARE: f32 = 0.18;

/// Base radius of the pre-built unit 3D templates, well above `mesh3d`'s minimum size.
const TEMPLATE_RADIUS: f32 = 10.0; // theme-ratchet: content; 3D mesh template scale, not a corner radius.
const ASTROLABE_BAND_RATIO: f32 = 0.11;
const ROSETTE_THICKNESS_RATIO: f32 = 0.26;
/// Smoothing time constant (ms) for pointer parallax and pointer withhold/restore glides.
const POINTER_SMOOTH_TAU_MS: f32 = 140.0;

const CRYSTAL_VERTS: usize = 24;
const CRYSTAL_INDICES: usize = 24;
const ASTROLABE_VERTS: usize = 432;
const ASTROLABE_INDICES: usize = 624;
const ROSETTE_VERTS: usize = 464;
const ROSETTE_INDICES: usize = 528;
const SCRATCH_VERTS: usize = ROSETTE_VERTS;

/// Cubic-bezier `[0.16, 1.0, 0.3, 1.0]` used by `window_open` and `window_unminimise`.
const EASE_OPEN: [f32; 4] = [0.16, 1.0, 0.3, 1.0];
/// Cubic-bezier `[0.0, 0.2, 1.0, 0.5]` used by `window_close`.
const EASE_CLOSE: [f32; 4] = [0.0, 0.2, 1.0, 0.5];
/// Cubic-bezier `[0.65, 0.0, 0.35, 1.0]` used by `window_minimise`.
const EASE_MINIMISE: [f32; 4] = [0.65, 0.0, 0.35, 1.0];

/// Spring wobble parameters matching `window_drag` (`stiffness: 0.56, damping: 0.32, reach: 26.0`).
const DRAG_WOBBLE: WobbleTuning = WobbleTuning {
    spring: SpringTuning {
        frequency_hz: 1.2 + 3.3 * 0.56,
        damping_ratio: 0.06 + 0.6 * 0.32,
    },
    reach: 26.0,
};

/// The most windows that swing at once.
const MAX_WOBBLES: usize = 8;
const WOBBLE_STILL: f32 = 0.3;

/// Pre-built local-space mesh template stored once in static memory so steady-state
/// frames only scale and colour the vertices before handing them to `emit_mesh3d_buffers`.
struct MeshTemplate<const V: usize, const I: usize> {
    vertices: [Mesh3dVertex; V],
    indices: [u16; I],
    vertex_len: usize,
    index_len: usize,
}

const ZERO_VERTEX: Mesh3dVertex = Mesh3dVertex {
    pos: [0.0; 3],
    normal: [0.0; 3],
    uv: [0.0; 2],
    color: 0,
};

impl<const V: usize, const I: usize> MeshTemplate<V, I> {
    const fn empty() -> Self {
        Self {
            vertices: [ZERO_VERTEX; V],
            indices: [0; I],
            vertex_len: 0,
            index_len: 0,
        }
    }

    fn build(&mut self, fill: impl FnOnce(&mut MeshBuilder<'_, u16>) -> Result<(), MeshError>) {
        let mut mesh = MeshBuilder::new(&mut self.vertices, &mut self.indices);
        if fill(&mut mesh).is_ok() {
            self.vertex_len = mesh.vertices().len();
            self.index_len = mesh.indices().len();
        } else {
            self.vertex_len = 0;
            self.index_len = 0;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_scaled(
        &self,
        scratch: &mut [Mesh3dVertex; SCRATCH_VERTS],
        scale: [f32; 3],
        normal_scale: [f32; 3],
        color: u32,
        desc: &Mesh3dDesc,
        lights: &[Mesh3dLight],
    ) {
        let count = self.vertex_len;
        if count == 0 || self.index_len == 0 || count > scratch.len() {
            return;
        }
        let dst = &mut scratch[..count];
        for (out, src) in dst.iter_mut().zip(&self.vertices[..count]) {
            *out = Mesh3dVertex {
                pos: [
                    src.pos[0] * scale[0],
                    src.pos[1] * scale[1],
                    src.pos[2] * scale[2],
                ],
                normal: [
                    src.normal[0] * normal_scale[0],
                    src.normal[1] * normal_scale[1],
                    src.normal[2] * normal_scale[2],
                ],
                uv: src.uv,
                color,
            };
        }
        let _ = emit_mesh3d_buffers(
            DecorationLayer::AmbientForeground,
            desc,
            dst,
            &self.indices[..self.index_len],
            lights,
        );
    }
}

struct VitrailWorld {
    ready: bool,
    pointer_initialized: bool,
    explicit_origin: bool,
    smooth_ptr: [f32; 2],
    pointer_weight: f32,
    crystal: MeshTemplate<CRYSTAL_VERTS, CRYSTAL_INDICES>,
    astrolabe: MeshTemplate<ASTROLABE_VERTS, ASTROLABE_INDICES>,
    rosette: MeshTemplate<ROSETTE_VERTS, ROSETTE_INDICES>,
    scratch: [Mesh3dVertex; SCRATCH_VERTS],
    /// The windows the person dragged, each swinging until it rests.
    wobbles: Swings<MAX_WOBBLES>,
}

impl VitrailWorld {
    const fn new() -> Self {
        Self {
            ready: false,
            pointer_initialized: false,
            explicit_origin: false,
            smooth_ptr: [0.0; 2],
            pointer_weight: 0.0,
            crystal: MeshTemplate::empty(),
            astrolabe: MeshTemplate::empty(),
            rosette: MeshTemplate::empty(),
            scratch: [ZERO_VERTEX; SCRATCH_VERTS],
            wobbles: Swings::new(),
        }
    }

    fn ensure_templates(&mut self) {
        if self.ready {
            return;
        }
        self.crystal.build(build_crystal_template);
        self.astrolabe.build(build_astrolabe_template);
        self.rosette.build(build_rosette_template);
        self.ready = true;
    }

    fn step_pointer_and_wobbles(&mut self, effects_off: bool) {
        let dt = dt_ms();
        // The hand follows every step, so a drag that begins while screen
        // effects are off is known once they come back.
        self.wobbles.step(DRAG_WOBBLE, WOBBLE_STILL);
        if effects_off {
            self.wobbles.clear();
        }

        let saw_move = events().any(|event| matches!(event, WorldEvent::PointerMoved { .. }));

        let raw = pointer_pos();
        let non_zero = raw[0] != 0.0 || raw[1] != 0.0;
        if saw_move {
            self.explicit_origin = !non_zero;
        } else if non_zero {
            self.explicit_origin = false;
        }
        let active_now = saw_move || non_zero || self.explicit_origin;

        let target_weight = if active_now { 1.0 } else { 0.0 };
        if !self.pointer_initialized {
            self.pointer_initialized = true;
            self.smooth_ptr = raw;
            self.pointer_weight = target_weight;
            return;
        }

        if dt <= 0.0 {
            return;
        }

        let alpha = 1.0 - exp(-dt / POINTER_SMOOTH_TAU_MS);
        if active_now {
            if self.pointer_weight < 0.01 {
                self.smooth_ptr = raw;
            } else {
                self.smooth_ptr = lerp2(self.smooth_ptr, raw, alpha);
            }
        }
        self.pointer_weight = lerp(self.pointer_weight, target_weight, alpha);
    }
}

static WORLD: WorldCell<VitrailWorld> = WorldCell::new(VitrailWorld::new());
static LATTICE: LatticeSlot = LatticeSlot::new();

/// Where an ornament hangs from in the output's logical coordinates.
#[derive(Clone, Copy)]
enum Anchor {
    UpperLeft,
    UpperRight,
    LowerLeft,
    /// Middle of the top edge of the lower-right theme emblem (plinth included).
    AboveEmblem,
}

impl Anchor {
    fn resolve(
        self,
        vw: f32,
        vh: f32,
        emblem_x: f32,
        emblem_y: f32,
        x_offset: f32,
        y_offset: f32,
    ) -> [f32; 2] {
        match self {
            Self::UpperLeft => [x_offset, y_offset],
            Self::UpperRight => [vw - x_offset, y_offset],
            Self::LowerLeft => [x_offset, vh - y_offset],
            Self::AboveEmblem => [vw - x_offset - emblem_x, vh - y_offset - emblem_y],
        }
    }
}

struct SealSpec {
    anchor: Anchor,
    x_offset: f32,
    y_offset: f32,
    size: f32,
    bob_freq: f32,
    bob_phase: f32,
    bob_amp: f32,
    rgba: [f32; 4],
}

struct AstrolabeSpec {
    anchor: Anchor,
    x_offset: f32,
    y_offset: f32,
    outer_r: f32,
    band: f32,
    z: f32,
    bob_freq: f32,
    bob_phase: f32,
    bob_amp: f32,
    rot_x_base: f32,
    rot_x_ptr: f32,
    rot_y_speed: f32,
    rot_y_phase: f32,
    rot_y_ptr: f32,
    rot_z_speed: f32,
    rot_z_phase: f32,
    rgba: [f32; 4],
}

struct CrystalSpec {
    anchor: Anchor,
    x_offset: f32,
    y_offset: f32,
    rx: f32,
    ry: f32,
    z: f32,
    bob_freq: f32,
    bob_phase: f32,
    bob_amp: f32,
    rot_x_base: f32,
    rot_x_ptr: f32,
    rot_y_speed: f32,
    rot_y_phase: f32,
    rot_y_ptr: f32,
    rot_z_amp: f32,
    rgba: [f32; 4],
}

struct RosetteSpec {
    x_from_center: f32,
    y_offset: f32,
    outer_r: f32,
    thickness: f32,
    z: f32,
    bob_freq: f32,
    bob_phase: f32,
    bob_amp: f32,
    rot_x_base: f32,
    rot_x_ptr: f32,
    rot_y_ptr: f32,
    rot_z_speed: f32,
    rot_z_phase: f32,
    rgba: [f32; 4],
}

const SEALS: [SealSpec; 3] = [
    // Upper-right Chartres sapphire-gold rose seal.
    SealSpec {
        anchor: Anchor::UpperRight,
        x_offset: 78.0,
        y_offset: 80.0,
        size: 64.0,
        bob_freq: 0.95,
        bob_phase: 0.0,
        bob_amp: 4.0,
        rgba: [0.68, 0.86, 1.0, 0.72],
    },
    // Upper-left warm ruby-gold rose seal.
    SealSpec {
        anchor: Anchor::UpperLeft,
        x_offset: 78.0,
        y_offset: 80.0,
        size: 56.0,
        bob_freq: 0.88,
        bob_phase: 1.7,
        bob_amp: 4.0,
        rgba: [1.0, 0.80, 0.46, 0.68],
    },
    // Lower-left cathedral emerald-gold rose seal framing the emerald crystal.
    SealSpec {
        anchor: Anchor::LowerLeft,
        x_offset: 74.0,
        y_offset: 122.0,
        size: 54.0,
        bob_freq: 0.92,
        bob_phase: 3.4,
        bob_amp: 4.0,
        rgba: [0.42, 0.94, 0.78, 0.66],
    },
];

const ASTROLABES: [AstrolabeSpec; 4] = [
    // Upper-right gilded gold armillary astrolabe orbiting the Chartres sapphire crystal.
    AstrolabeSpec {
        anchor: Anchor::UpperRight,
        x_offset: 78.0,
        y_offset: 80.0,
        outer_r: 42.0,
        band: 4.6,
        z: 24.0,
        bob_freq: 1.05,
        bob_phase: 0.2,
        bob_amp: 5.5,
        rot_x_base: 0.56,
        rot_x_ptr: -0.45,
        rot_y_speed: -0.46,
        rot_y_phase: 0.35,
        rot_y_ptr: -0.50,
        rot_z_speed: 0.28,
        rot_z_phase: 0.15,
        rgba: [1.0, 0.84, 0.38, 0.95],
    },
    // Upper-left rose-gold armillary astrolabe orbiting the Venetian ruby crystal.
    AstrolabeSpec {
        anchor: Anchor::UpperLeft,
        x_offset: 78.0,
        y_offset: 80.0,
        outer_r: 40.0,
        band: 4.4,
        z: 24.0,
        bob_freq: 1.00,
        bob_phase: 2.1,
        bob_amp: 5.5,
        rot_x_base: -0.52,
        rot_x_ptr: 0.44,
        rot_y_speed: 0.44,
        rot_y_phase: 1.65,
        rot_y_ptr: 0.48,
        rot_z_speed: -0.26,
        rot_z_phase: 1.1,
        rgba: [1.0, 0.78, 0.44, 0.95],
    },
    // Lower-left antique celestial-gold armillary astrolabe orbiting the emerald crystal.
    AstrolabeSpec {
        anchor: Anchor::LowerLeft,
        x_offset: 74.0,
        y_offset: 122.0,
        outer_r: 36.0,
        band: 4.0,
        z: 22.0,
        bob_freq: 1.04,
        bob_phase: 5.0,
        bob_amp: 5.0,
        rot_x_base: 0.48,
        rot_x_ptr: -0.40,
        rot_y_speed: -0.42,
        rot_y_phase: 2.8,
        rot_y_ptr: 0.46,
        rot_z_speed: 0.24,
        rot_z_phase: 2.2,
        rgba: [0.96, 0.86, 0.44, 0.94],
    },
    // Lower-right champagne-gold armillary astrolabe orbiting the royal amethyst crystal.
    AstrolabeSpec {
        anchor: Anchor::AboveEmblem,
        x_offset: 2.0,
        y_offset: 53.0,
        outer_r: 40.0,
        band: 4.4,
        z: 22.0,
        bob_freq: 0.98,
        bob_phase: 3.1,
        bob_amp: 5.0,
        rot_x_base: -0.50,
        rot_x_ptr: 0.42,
        rot_y_speed: 0.45,
        rot_y_phase: 0.95,
        rot_y_ptr: -0.48,
        rot_z_speed: -0.25,
        rot_z_phase: 3.4,
        rgba: [1.0, 0.87, 0.50, 0.95],
    },
];

const CRYSTALS: [CrystalSpec; 11] = [
    // Upper-right main Chartres sapphire cathedral crystal.
    CrystalSpec {
        anchor: Anchor::UpperRight,
        x_offset: 78.0,
        y_offset: 80.0,
        rx: 22.0,
        ry: 36.0,
        z: 42.0,
        bob_freq: 1.05,
        bob_phase: 0.2,
        bob_amp: 5.5,
        rot_x_base: 0.22,
        rot_x_ptr: 0.42,
        rot_y_speed: 0.65,
        rot_y_phase: 0.4,
        rot_y_ptr: 0.55,
        rot_z_amp: 0.14,
        rgba: [0.32, 0.62, 1.0, 0.92],
    },
    // Upper-right gilded gold satellite crystal.
    CrystalSpec {
        anchor: Anchor::UpperRight,
        x_offset: 112.0,
        y_offset: 122.0,
        rx: 11.0,
        ry: 18.0,
        z: 56.0,
        bob_freq: 1.35,
        bob_phase: 1.4,
        bob_amp: 4.5,
        rot_x_base: -0.18,
        rot_x_ptr: 0.48,
        rot_y_speed: -1.12,
        rot_y_phase: 1.1,
        rot_y_ptr: -0.60,
        rot_z_amp: 0.18,
        rgba: [1.0, 0.82, 0.34, 0.94],
    },
    // Upper-right Venetian ruby satellite crystal.
    CrystalSpec {
        anchor: Anchor::UpperRight,
        x_offset: 120.0,
        y_offset: 50.0,
        rx: 9.0,
        ry: 15.0,
        z: 50.0,
        bob_freq: 1.22,
        bob_phase: 2.8,
        bob_amp: 4.0,
        rot_x_base: 0.28,
        rot_x_ptr: -0.40,
        rot_y_speed: 0.96,
        rot_y_phase: 2.2,
        rot_y_ptr: 0.48,
        rot_z_amp: 0.16,
        rgba: [0.92, 0.26, 0.48, 0.92],
    },
    // Lower-right royal amethyst crystal (crowning the bottom-right lancet emblem).
    CrystalSpec {
        anchor: Anchor::AboveEmblem,
        x_offset: 2.0,
        y_offset: 53.0,
        rx: 20.0,
        ry: 34.0,
        z: 36.0,
        bob_freq: 0.98,
        bob_phase: 3.1,
        bob_amp: 5.0,
        rot_x_base: -0.20,
        rot_x_ptr: 0.38,
        rot_y_speed: -0.58,
        rot_y_phase: 0.9,
        rot_y_ptr: 0.50,
        rot_z_amp: 0.12,
        rgba: [0.72, 0.42, 1.0, 0.95],
    },
    // Lower-right emerald-teal satellite crystal.
    CrystalSpec {
        anchor: Anchor::AboveEmblem,
        x_offset: 38.0,
        y_offset: 87.0,
        rx: 11.0,
        ry: 18.0,
        z: 48.0,
        bob_freq: 1.28,
        bob_phase: 4.4,
        bob_amp: 4.0,
        rot_x_base: 0.16,
        rot_x_ptr: -0.45,
        rot_y_speed: 1.05,
        rot_y_phase: 2.7,
        rot_y_ptr: -0.52,
        rot_z_amp: 0.17,
        rgba: [0.22, 0.90, 0.72, 0.95],
    },
    // Upper-left Venetian ruby main crystal.
    CrystalSpec {
        anchor: Anchor::UpperLeft,
        x_offset: 78.0,
        y_offset: 80.0,
        rx: 20.0,
        ry: 34.0,
        z: 40.0,
        bob_freq: 1.00,
        bob_phase: 2.1,
        bob_amp: 5.5,
        rot_x_base: 0.20,
        rot_x_ptr: 0.40,
        rot_y_speed: -0.60,
        rot_y_phase: 1.8,
        rot_y_ptr: 0.55,
        rot_z_amp: 0.14,
        rgba: [0.94, 0.28, 0.50, 0.92],
    },
    // Upper-left Chartres sapphire satellite crystal.
    CrystalSpec {
        anchor: Anchor::UpperLeft,
        x_offset: 112.0,
        y_offset: 120.0,
        rx: 10.0,
        ry: 17.0,
        z: 52.0,
        bob_freq: 1.30,
        bob_phase: 3.7,
        bob_amp: 4.2,
        rot_x_base: -0.16,
        rot_x_ptr: 0.46,
        rot_y_speed: 1.10,
        rot_y_phase: 0.6,
        rot_y_ptr: -0.50,
        rot_z_amp: 0.18,
        rgba: [0.38, 0.72, 1.0, 0.94],
    },
    // Lower-left cathedral emerald crystal (clear of bottom bar).
    CrystalSpec {
        anchor: Anchor::LowerLeft,
        x_offset: 74.0,
        y_offset: 122.0,
        rx: 18.0,
        ry: 30.0,
        z: 36.0,
        bob_freq: 1.04,
        bob_phase: 5.0,
        bob_amp: 5.0,
        rot_x_base: -0.18,
        rot_x_ptr: 0.36,
        rot_y_speed: 0.62,
        rot_y_phase: 3.3,
        rot_y_ptr: -0.48,
        rot_z_amp: 0.13,
        rgba: [0.20, 0.86, 0.68, 0.92],
    },
    // Lower-left gilded gold satellite crystal.
    CrystalSpec {
        anchor: Anchor::LowerLeft,
        x_offset: 104.0,
        y_offset: 152.0,
        rx: 9.0,
        ry: 15.0,
        z: 46.0,
        bob_freq: 1.38,
        bob_phase: 0.8,
        bob_amp: 4.0,
        rot_x_base: 0.24,
        rot_x_ptr: -0.42,
        rot_y_speed: -1.08,
        rot_y_phase: 2.0,
        rot_y_ptr: 0.54,
        rot_z_amp: 0.16,
        rgba: [1.0, 0.84, 0.36, 0.94],
    },
    // Upper-left clerestory crown royal amethyst crystal.
    CrystalSpec {
        anchor: Anchor::UpperLeft,
        x_offset: 162.0,
        y_offset: 48.0,
        rx: 10.0,
        ry: 16.0,
        z: 52.0,
        bob_freq: 1.18,
        bob_phase: 1.1,
        bob_amp: 3.6,
        rot_x_base: 0.18,
        rot_x_ptr: 0.44,
        rot_y_speed: 0.92,
        rot_y_phase: 0.5,
        rot_y_ptr: -0.46,
        rot_z_amp: 0.15,
        rgba: [0.78, 0.50, 1.0, 0.94],
    },
    // Upper-right clerestory crown cathedral emerald crystal.
    CrystalSpec {
        anchor: Anchor::UpperRight,
        x_offset: 166.0,
        y_offset: 48.0,
        rx: 10.0,
        ry: 16.0,
        z: 54.0,
        bob_freq: 1.14,
        bob_phase: 4.1,
        bob_amp: 3.6,
        rot_x_base: -0.22,
        rot_x_ptr: -0.44,
        rot_y_speed: -0.88,
        rot_y_phase: 2.6,
        rot_y_ptr: 0.48,
        rot_z_amp: 0.15,
        rgba: [0.24, 0.92, 0.72, 0.94],
    },
];

const ROSETTES: [RosetteSpec; 3] = [
    // Top-center sovereign gilded cathedral crown rosette.
    RosetteSpec {
        x_from_center: 0.0,
        y_offset: 56.0,
        outer_r: 34.0,
        thickness: 8.5,
        z: 34.0,
        bob_freq: 0.86,
        bob_phase: 0.5,
        bob_amp: 3.8,
        rot_x_base: 0.24,
        rot_x_ptr: 0.36,
        rot_y_ptr: 0.44,
        rot_z_speed: 0.22,
        rot_z_phase: 0.0,
        rgba: [1.0, 0.86, 0.42, 0.95],
    },
    // Top-center-left Chartres sapphire clerestory crown rosette.
    RosetteSpec {
        x_from_center: -88.0,
        y_offset: 44.0,
        outer_r: 18.0,
        thickness: 5.0,
        z: 42.0,
        bob_freq: 1.08,
        bob_phase: 2.0,
        bob_amp: 3.2,
        rot_x_base: 0.20,
        rot_x_ptr: 0.40,
        rot_y_ptr: -0.42,
        rot_z_speed: -0.34,
        rot_z_phase: 0.7,
        rgba: [0.38, 0.72, 1.0, 0.94],
    },
    // Top-center-right royal amethyst-rose clerestory crown rosette.
    RosetteSpec {
        x_from_center: 88.0,
        y_offset: 44.0,
        outer_r: 18.0,
        thickness: 5.0,
        z: 42.0,
        bob_freq: 1.04,
        bob_phase: 3.9,
        bob_amp: 3.2,
        rot_x_base: 0.20,
        rot_x_ptr: 0.40,
        rot_y_ptr: 0.42,
        rot_z_speed: 0.34,
        rot_z_phase: 1.4,
        rgba: [0.84, 0.42, 1.0, 0.94],
    },
];

/// Adds a closed bevelled diamond-cross-section ring around z with `segments` sides.
fn add_bevelled_ring(
    mesh: &mut MeshBuilder<'_, u16>,
    segments: usize,
    r_out: f32,
    r_in: f32,
    half_z: f32,
) -> Result<(), MeshError> {
    let r_mid = (r_out + r_in) * 0.5;
    let ring_profile = |idx: usize| -> [[f32; 3]; 4] {
        let theta = (idx % segments) as f32 * TAU / segments as f32;
        let (st, ct) = sin_cos(theta);
        [
            [r_out * ct, r_out * st, 0.0],
            [r_mid * ct, r_mid * st, half_z],
            [r_in * ct, r_in * st, 0.0],
            [r_mid * ct, r_mid * st, -half_z],
        ]
    };
    let mut current = ring_profile(0);
    for i in 0..segments {
        let next = ring_profile(i + 1);
        for s in 0..4 {
            let sn = (s + 1) % 4;
            mesh.face(&[current[s], next[s], next[sn], current[sn]])?;
        }
        current = next;
    }
    Ok(())
}

/// Faceted 8-face cathedral crystal octahedron template at `TEMPLATE_RADIUS`.
fn build_crystal_template(mesh: &mut MeshBuilder<'_, u16>) -> Result<(), MeshError> {
    mesh.octahedron([TEMPLATE_RADIUS, TEMPLATE_RADIUS, TEMPLATE_RADIUS])
}

/// Interlocking Gothic armillary astrolabe template: 12-segment bevelled ecliptic ring,
/// 58-degree tilted inner meridian ring, and four cardinal finial diamonds.
fn build_astrolabe_template(mesh: &mut MeshBuilder<'_, u16>) -> Result<(), MeshError> {
    let r_out = TEMPLATE_RADIUS;
    let band = r_out * ASTROLABE_BAND_RATIO;
    let r_in = r_out - band;
    let half_z = band * 0.62;

    // 1. Primary ecliptic ring.
    add_bevelled_ring(mesh, 12, r_out, r_in, half_z)?;

    // 2. Interlocking inner meridian ring tilted 58 deg across the ecliptic.
    let meridian_mark = mesh.mark();
    let mer_out = r_out * 0.84;
    let mer_band = band * 0.76;
    add_bevelled_ring(mesh, 12, mer_out, mer_out - mer_band, mer_band * 0.62)?;
    mesh.place(meridian_mark, [1.012, 0.0, 0.0], [0.0; 3])?;

    // 3. Four Gothic cardinal finial diamonds on the outer ecliptic rim.
    let tip_r = r_out + band * 1.48;
    let base_r = r_out - band * 0.20;
    let crest_r = base_r + band * 0.45;
    let half_w = band * 0.72;
    let finial_hz = band * 0.65;
    for k in 0..4 {
        let theta = k as f32 * (TAU * 0.25);
        let (st, ct) = sin_cos(theta);
        let (tx, ty) = (-st, ct);
        let tip = [tip_r * ct, tip_r * st, 0.0];
        let plus_t = [base_r * ct + half_w * tx, base_r * st + half_w * ty, 0.0];
        let minus_t = [base_r * ct - half_w * tx, base_r * st - half_w * ty, 0.0];
        let front = [crest_r * ct, crest_r * st, finial_hz];
        let back = [crest_r * ct, crest_r * st, -finial_hz];
        mesh.face(&[tip, plus_t, front])?;
        mesh.face(&[tip, front, minus_t])?;
        mesh.face(&[tip, minus_t, back])?;
        mesh.face(&[tip, back, plus_t])?;
    }
    Ok(())
}

/// Pierced open-tracery 8-spoke Gothic cathedral rose-window medallion template:
/// bevelled octagonal outer ring, raised 8-faceted central oculus boss, eight
/// bevelled mullion spokes, and eight outward Gothic crown finials.
fn build_rosette_template(mesh: &mut MeshBuilder<'_, u16>) -> Result<(), MeshError> {
    const SPOKES: usize = 8;
    let r_out = TEMPLATE_RADIUS;
    let thickness = r_out * ROSETTE_THICKNESS_RATIO;
    let band = r_out * 0.16;
    let r_in = r_out - band;
    let r_boss = r_out * 0.30;
    let half_z = thickness * 0.55;
    let boss_z = thickness * 1.15;
    let spoke_w = r_out * 0.065;

    // 1. Bevelled 8-segment outer Gothic rose-window ring (pierced center).
    add_bevelled_ring(mesh, SPOKES, r_out, r_in, half_z)?;

    // 2. Raised central 8-faceted diamond oculus boss (front and back).
    let boss_f = [0.0, 0.0, boss_z];
    let boss_b = [0.0, 0.0, -boss_z];
    let boss_pt = |idx: usize| -> [f32; 3] {
        let theta = (idx % SPOKES) as f32 * TAU / SPOKES as f32;
        let (st, ct) = sin_cos(theta);
        [r_boss * ct, r_boss * st, 0.0]
    };
    let mut b_cur = boss_pt(0);
    for i in 0..SPOKES {
        let b_next = boss_pt(i + 1);
        mesh.face(&[boss_f, b_cur, b_next])?;
        mesh.face(&[boss_b, b_next, b_cur])?;
        b_cur = b_next;
    }

    // 3. Eight open-tracery bevelled mullion spokes + outward Gothic crown finials.
    let spoke_r0 = r_boss * 0.85;
    let spoke_r1 = r_in + band * 0.25;
    let spoke_rm = (spoke_r0 + spoke_r1) * 0.5;
    let finial_tip = r_out + band * 1.25;
    let finial_base = r_out - band * 0.15;
    let finial_crest = finial_base + band * 0.35;
    let finial_w = band * 0.65;
    for i in 0..SPOKES {
        let theta = i as f32 * TAU / SPOKES as f32;
        let (st, ct) = sin_cos(theta);
        let (tx, ty) = (-st, ct);

        let s0 = [spoke_r0 * ct, spoke_r0 * st, 0.0];
        let s1 = [spoke_r1 * ct, spoke_r1 * st, 0.0];
        let sl = [
            spoke_rm * ct + spoke_w * tx,
            spoke_rm * st + spoke_w * ty,
            0.0,
        ];
        let sr = [
            spoke_rm * ct - spoke_w * tx,
            spoke_rm * st - spoke_w * ty,
            0.0,
        ];
        let sf = [spoke_rm * ct, spoke_rm * st, half_z * 0.85];
        let sb = [spoke_rm * ct, spoke_rm * st, -half_z * 0.85];
        mesh.face(&[sf, s1, sl])?;
        mesh.face(&[sf, sl, s0])?;
        mesh.face(&[sf, s0, sr])?;
        mesh.face(&[sf, sr, s1])?;
        mesh.face(&[sb, sl, s1])?;
        mesh.face(&[sb, s0, sl])?;
        mesh.face(&[sb, sr, s0])?;
        mesh.face(&[sb, s1, sr])?;

        let ftip = [finial_tip * ct, finial_tip * st, 0.0];
        let fl = [
            finial_base * ct + finial_w * tx,
            finial_base * st + finial_w * ty,
            0.0,
        ];
        let fr = [
            finial_base * ct - finial_w * tx,
            finial_base * st - finial_w * ty,
            0.0,
        ];
        let ff = [finial_crest * ct, finial_crest * st, half_z];
        let fb = [finial_crest * ct, finial_crest * st, -half_z];
        mesh.face(&[ftip, fl, ff])?;
        mesh.face(&[ftip, ff, fr])?;
        mesh.face(&[ftip, fr, fb])?;
        mesh.face(&[ftip, fb, fl])?;
    }
    Ok(())
}

fn cubic_bezier([x1, y1, x2, y2]: [f32; 4], t: f32) -> f32 {
    let t = clamp01(t);
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let at = |s: f32, p1: f32, p2: f32| {
        let r = 1.0 - s;
        3.0 * r * r * s * p1 + 3.0 * r * s * s * p2 + s * s * s
    };
    let slope = |s: f32, p1: f32, p2: f32| {
        let r = 1.0 - s;
        3.0 * r * r * p1 + 6.0 * r * s * (p2 - p1) + 3.0 * s * s * (1.0 - p2)
    };
    let mut s = t;
    for _ in 0..8 {
        let err = at(s, x1, x2) - t;
        if err.abs() < 1e-5 {
            return at(s, y1, y2);
        }
        let rate = slope(s, x1, x2);
        if rate.abs() < 1e-5 {
            break;
        }
        s = clamp01(s - err / rate);
    }
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    s = t;
    for _ in 0..24 {
        let x = at(s, x1, x2);
        if (x - t).abs() < 1e-5 {
            break;
        }
        if x < t {
            lo = s;
        } else {
            hi = s;
        }
        s = (lo + hi) * 0.5;
    }
    at(s, y1, y2)
}

fn step() {
    let a11y = accessibility();
    WORLD.with(|world| {
        world.ensure_templates();
        world.step_pointer_and_wobbles(a11y.screen_effects_off);
    });
    if a11y.screen_effects_off {
        // Burn no idle wakeups while Screen Effects are off; the host wakes one step
        // when screen_effects_off clears so animation resumes cleanly.
        set_idle();
    } else {
        // Pace smoothly to each active display's refresh rate rather than assuming 60 Hz.
        // Under Reduce Motion or High Contrast the host already holds wake_state Idle while
        // preserving this wake preference so clearing the override resumes immediately.
        set_next_wake_ms(0);
    }
}

fn render(_output_id: u32) {
    let a11y = accessibility();
    if a11y.reduce_motion || a11y.high_contrast || a11y.screen_effects_off {
        return;
    }
    let [vw, vh] = viewport_size();
    // Skip tiny canvases where corner ornaments would overlap.
    if vw < 240.0 || vh < 180.0 {
        return;
    }

    let t = (time_ms() * 0.001) as f32;
    let [ox, oy] = viewport_origin();

    let side = clamp(vw.min(vh) * EMBLEM_SHARE, EMBLEM_MIN_SIDE, EMBLEM_MAX_SIDE);
    let inset = (side * EMBLEM_INSET_SHARE).max(EMBLEM_LEAST_INSET);
    let emblem_x = inset + side * 0.5;
    let emblem_y = inset + side * (1.0 + EMBLEM_PLINTH_SHARE);

    WORLD.with(|world| {
        world.ensure_templates();
        let px_raw = world.smooth_ptr[0] - ox;
        let py_raw = world.smooth_ptr[1] - oy;
        let w = world.pointer_weight;
        let nx = clamp((px_raw / vw - 0.5) * 2.0, -1.0, 1.0) * w;
        let ny = clamp((py_raw / vh - 0.5) * 2.0, -1.0, 1.0) * w;
        let px = lerp(vw * 0.5, px_raw, w);
        let py = lerp(vh * 0.5, py_raw, w);

        // 1. Emit backlit rose-window SVG seals behind the corner crystal clusters.
        if let Some(rosette_id) = asset_id(0) {
            for seal in &SEALS {
                let [ax, ay] =
                    seal.anchor
                        .resolve(vw, vh, emblem_x, emblem_y, seal.x_offset, seal.y_offset);
                let half = seal.size * 0.5;
                let bob = sin(t * seal.bob_freq + seal.bob_phase) * seal.bob_amp;
                let x = ax - half - nx * 4.0;
                let y = ay - half + bob - ny * 4.0;
                let _ = emit_image(
                    DecorationLayer::AmbientForeground,
                    rosette_id,
                    Rect::new(x, y, seal.size, seal.size),
                    seal.rgba,
                );
            }
        }

        let inv_template = 1.0 / TEMPLATE_RADIUS;

        // 2. Emit the 4 counter-rotating 3D metallic-gold armillary astrolabes.
        let astrolabe_lights = [
            Mesh3dLight::directional(
                [0.34, 0.48, -0.81],
                pack_rgba_u32([1.0, 0.94, 0.78, 1.0]),
                1.35,
            ),
            Mesh3dLight::point(
                [px, py, 220.0],
                pack_rgba_u32([1.0, 0.95, 0.84, 1.0]),
                1.75,
                680.0, // theme-ratchet: content; 3D point-light reach, not a corner radius.
            ),
        ];
        for astro in &ASTROLABES {
            let [ax, ay] =
                astro
                    .anchor
                    .resolve(vw, vh, emblem_x, emblem_y, astro.x_offset, astro.y_offset);
            let bob = sin(t * astro.bob_freq + astro.bob_phase) * astro.bob_amp;
            let cx = ax + nx * 6.0;
            let cy = ay + bob + ny * 6.0;
            let rot = [
                astro.rot_x_base + ny * astro.rot_x_ptr,
                t * astro.rot_y_speed + astro.rot_y_phase + nx * astro.rot_y_ptr,
                t * astro.rot_z_speed + astro.rot_z_phase,
            ];
            let reach = astro.outer_r + astro.band * 1.65;
            let desc = Mesh3dDesc::new(
                Rect::new(cx - reach, cy - reach, reach * 2.0, reach * 2.0),
                MeshPose {
                    center: [cx, cy, astro.z],
                    rotation: rot,
                },
            )
            .with_material(0.14, 0.86);
            let s = astro.outer_r * inv_template;
            world.astrolabe.emit_scaled(
                &mut world.scratch,
                [s, s, s],
                [1.0, 1.0, 1.0],
                pack_rgba_u32(astro.rgba),
                &desc,
                &astrolabe_lights,
            );
        }

        // 3. Emit the 11 floating 3D faceted stained-glass cathedral crystals.
        let crystal_lights = [
            Mesh3dLight::directional(
                [0.32, 0.52, -0.79],
                pack_rgba_u32([1.0, 0.94, 0.80, 1.0]),
                1.15,
            ),
            Mesh3dLight::point(
                [px, py, 220.0],
                pack_rgba_u32([0.92, 0.97, 1.0, 1.0]),
                1.55,
                680.0, // theme-ratchet: content; 3D point-light reach, not a corner radius.
            ),
        ];
        for c in &CRYSTALS {
            let [ax, ay] = c
                .anchor
                .resolve(vw, vh, emblem_x, emblem_y, c.x_offset, c.y_offset);
            let bob = sin(t * c.bob_freq + c.bob_phase) * c.bob_amp;
            let cx = ax + nx * 6.0;
            let cy = ay + bob + ny * 6.0;
            let rz = c.rx.min(c.ry) * 0.78;
            let rot = [
                c.rot_x_base + ny * c.rot_x_ptr,
                t * c.rot_y_speed + c.rot_y_phase + nx * c.rot_y_ptr,
                sin(t * 0.85 + c.bob_phase) * c.rot_z_amp,
            ];
            let reach = c.rx.max(c.ry) + 1.0;
            let desc = Mesh3dDesc::new(
                Rect::new(cx - reach, cy - reach, reach * 2.0, reach * 2.0),
                MeshPose {
                    center: [cx, cy, c.z],
                    rotation: rot,
                },
            )
            .with_material(0.16, 0.36);
            let scale = [c.rx * inv_template, c.ry * inv_template, rz * inv_template];
            let normal_scale = [1.0 / scale[0], 1.0 / scale[1], 1.0 / scale[2]];
            world.crystal.emit_scaled(
                &mut world.scratch,
                scale,
                normal_scale,
                pack_rgba_u32(c.rgba),
                &desc,
                &crystal_lights,
            );
        }

        // 4. Emit the 3 sculpted 3D cathedral crown rosettes along the top clerestory.
        let rosette_lights = [
            Mesh3dLight::directional(
                [0.28, 0.54, -0.79],
                pack_rgba_u32([1.0, 0.95, 0.80, 1.0]),
                1.30,
            ),
            Mesh3dLight::point(
                [px, py, 220.0],
                pack_rgba_u32([0.96, 0.98, 1.0, 1.0]),
                1.70,
                680.0, // theme-ratchet: content; 3D point-light reach, not a corner radius.
            ),
        ];
        let inv_template_z = 1.0 / (TEMPLATE_RADIUS * ROSETTE_THICKNESS_RATIO);
        for ros in &ROSETTES {
            let bob = sin(t * ros.bob_freq + ros.bob_phase) * ros.bob_amp;
            let cx = vw * 0.5 + ros.x_from_center + nx * 5.0;
            let cy = ros.y_offset + bob + ny * 4.5;
            let rot = [
                ros.rot_x_base + ny * ros.rot_x_ptr,
                nx * ros.rot_y_ptr + sin(t * 0.65 + ros.bob_phase) * 0.14,
                t * ros.rot_z_speed + ros.rot_z_phase,
            ];
            let reach = (ros.outer_r * 1.25).max(ros.thickness * 1.2) + 1.0;
            let desc = Mesh3dDesc::new(
                Rect::new(cx - reach, cy - reach, reach * 2.0, reach * 2.0),
                MeshPose {
                    center: [cx, cy, ros.z],
                    rotation: rot,
                },
            )
            .with_material(0.15, 0.64);
            let sxy = ros.outer_r * inv_template;
            let sz = ros.thickness * inv_template_z;
            let normal_scale = [1.0 / sxy, 1.0 / sxy, 1.0 / sz];
            world.rosette.emit_scaled(
                &mut world.scratch,
                [sxy, sxy, sz],
                normal_scale,
                pack_rgba_u32(ros.rgba),
                &desc,
                &rosette_lights,
            );
        }
    });
}

fn bend_window(request: &WindowLatticeRequest) -> LatticeAnswer {
    let size = [request.width, request.height];
    let p = clamp01(request.progress);
    match request.mode {
        WindowLatticeMode::Open => {
            let away = 1.0 - cubic_bezier(EASE_OPEN, p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    pointed_arch(
                        size,
                        away,
                        PointedArch {
                            crown: 0.24,
                            taper: 0.36,
                            vault: 0.26,
                            depth: 2.4,
                            shade: 0.42,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Close => {
            let away = cubic_bezier(EASE_CLOSE, p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    ribbed_dome(
                        size,
                        away,
                        RibbedDome {
                            dome: 0.26,
                            pinch: 0.34,
                            ribs: 0.16,
                            depth: 2.5,
                            shade: 0.42,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Minimise => {
            let away = cubic_bezier(EASE_MINIMISE, p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            let toward = lattice_target().unwrap_or([0.0, size[1]]);
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    tapered_funnel(
                        size,
                        toward,
                        away,
                        TaperedFunnel {
                            lag: 0.78,
                            pinch: 0.08,
                            point: 0.28,
                            depth: 2.5,
                            shade: 0.36,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Unminimise => {
            let away = 1.0 - cubic_bezier(EASE_OPEN, p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            let toward = lattice_target().unwrap_or([0.0, size[1]]);
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    tapered_funnel(
                        size,
                        toward,
                        away,
                        TaperedFunnel {
                            lag: 0.78,
                            pinch: 0.08,
                            point: 0.28,
                            depth: 2.5,
                            shade: 0.36,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Drag => WORLD
            .with(|world| match world.wobbles.wobble(request.window_id()) {
                Some(wobble) => LATTICE.answer(request, |lattice| {
                    bend(lattice, wobble.warp());
                }),
                None => LatticeAnswer::FLAT,
            })
            .unwrap_or(LatticeAnswer::FLAT),
        WindowLatticeMode::Maximise | WindowLatticeMode::Unmaximise | WindowLatticeMode::Resize => {
            LatticeAnswer::FLAT
        }
    }
}

seeddesk_theme_sdk::export_world!(step: step, render: render, bend: bend_window);

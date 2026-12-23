//! Conversions and helpers bridging `seeddesk-core`'s wire protocol (from minor 17)
//! (`WorldStepInput`, `WireWorldEvent`, `WireWindowRect`, `WireWindowLatticeRequest`,
//! `WireSynthVoice`) with `seeddesk-render`'s session-wide [`WorldVmRunner`].

use seeddesk_core::renderer_protocol::{
    SurfaceDeform, SurfaceDeformLattice, WireChromeSlot, WireChromeSlotKind, WireSynthVoice,
    WireWindowLatticeMode, WireWindowLatticeRequest, WireWindowRect, WireWorldEvent,
    MAX_WORLD_WAKE_AFTER_MS,
};
use seeddesk_render::sandbox::{
    world_data_texture_resource_id, AnonymizedWindowRect, ChromeSlot, ChromeSlotKind,
    DataTextureSlots, EmittedDecoration, EmittedSynthVoice, EvaluatedWindowLattice,
    HostProtectedZones, WindowLatticeMode, WindowLatticeRequest, WorldEvent, WorldWakeState,
};
use seeddesk_render::AccessibilityOverrides;
use seeddesk_scene::{MaterialInput, NodeKind, RectF};

/// Per-output lockdown facts observed on an output's latest `SubmitFrame`, aggregated across all
/// active outputs to produce one strictest session-wide `WorldPolicy` for the shared
/// `WorldVmRunner`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OutputWorldLockdown {
    /// Session-wide accessibility toggles reported by the broker on this output's frame (never
    /// polluted by synthetic per-output `screen_effects_off` applied to a protected output).
    pub session_accessibility: AccessibilityOverrides,
    /// True when this output's latest frame was `Exclusive` or showed an admin auth surface.
    pub exclusive_or_auth_output: bool,
    /// True when this output's latest frame observed `exclusive_or_auth` anywhere in the scene.
    pub exclusive_or_auth: bool,
    /// Raw fact: this output showed a protected surface (dialog, OSK, private field, or host card).
    /// Evaluated against the current bundle's repository-trust status on every policy computation.
    pub shows_protected_surface: bool,
    /// Raw fact: this output observed private input (`host_card_shown` or private-input zone).
    pub shows_private_input: bool,
    /// True when this output's latest frame carried `host_card_shown = true`.
    pub host_card_shown: bool,
}

impl OutputWorldLockdown {
    #[must_use]
    pub(crate) const fn is_protected(self, repository_theme: bool) -> bool {
        self.exclusive_or_auth_output || (repository_theme && self.shows_protected_surface)
    }
}

/// Exact geometry and mode key required before reusing a cached `eval_window_lattice` lattice when
/// `WorldVmRunner::eval_window_lattice` returns `WindowLatticeOutcome::Busy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CachedWorldLatticeKey {
    pub mode: WireWindowLatticeMode,
    pub width_bits: u32,
    pub height_bits: u32,
    pub cols: u8,
    pub rows: u8,
    pub toward_bits: Option<[u32; 2]>,
}

impl CachedWorldLatticeKey {
    #[must_use]
    pub(crate) fn from_request(req: &WireWindowLatticeRequest, bounds: [f32; 4]) -> Self {
        Self {
            mode: req.mode,
            width_bits: bounds[2].to_bits(),
            height_bits: bounds[3].to_bits(),
            cols: req.lattice[0],
            rows: req.lattice[1],
            toward_bits: req.toward.map(|toward| toward.map(f32::to_bits)),
        }
    }
}

/// Broker-supplied policy toggles received on [`RendererMessage::WorldStepInput`].
///
/// Defaults fail closed (`pointer_withheld: true`, geometry/deform/audio disabled) until a
/// minor-17 broker explicitly enables them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WorldStepPolicyInput {
    pub audio_enabled: bool,
    pub allow_window_geometry: bool,
    pub allow_window_deform: bool,
    pub pointer_withheld: bool,
    pub host_card_shown: bool,
    /// The theme's access names `LinkControls` (minor 21).
    pub allow_link_controls: bool,
    /// The theme's access names `ReactToWindows` (minor 21).
    pub allow_window_title_slots: bool,
}

impl Default for WorldStepPolicyInput {
    fn default() -> Self {
        Self {
            audio_enabled: false,
            allow_window_geometry: false,
            allow_window_deform: false,
            pointer_withheld: true,
            host_card_shown: false,
            allow_link_controls: false,
            allow_window_title_slots: false,
        }
    }
}

/// Which chrome slots the active world may decorate now: its theme is granted and declares
/// them, the broker allows them and nothing private shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChromeSlotGrants {
    pub panel_bar: bool,
    pub title_bars: bool,
}

impl ChromeSlotGrants {
    #[must_use]
    pub(crate) const fn allows(self, kind: WireChromeSlotKind) -> bool {
        match kind {
            WireChromeSlotKind::PanelBarSpare => self.panel_bar,
            WireChromeSlotKind::WindowTitleSpare => self.title_bars,
        }
    }
}

/// The slot as the module sees it: everything but the group it is drawn in, which only the
/// host knows.
#[must_use]
pub(crate) fn wire_to_chrome_slot(slot: &WireChromeSlot) -> ChromeSlot {
    let rect = |r: [f32; 4]| RectF::new(r[0], r[1], r[2], r[3]);
    ChromeSlot {
        slot_id: slot.slot_id,
        kind: match slot.kind {
            WireChromeSlotKind::PanelBarSpare => ChromeSlotKind::PanelBarSpare,
            WireChromeSlotKind::WindowTitleSpare => ChromeSlotKind::WindowTitleSpare,
        },
        edge_flags: slot.edge_flags,
        bounds: rect(slot.bounds),
        anchor: slot.anchor,
        visible_clips: slot.visible_clips.iter().copied().map(rect).collect(),
        linked_controls: slot.linked_controls.clone(),
        active_control_index: slot.active_control_index,
        anonymized_target_id: slot.anonymized_target_id,
    }
}

/// Lossless 1:1 conversion from wire event to [`WorldEvent`].
#[must_use]
pub(crate) fn wire_to_world_event(event: WireWorldEvent) -> WorldEvent {
    match event {
        WireWorldEvent::WindowMoved {
            window_id,
            rect,
            velocity,
            timestamp_ms,
        } => WorldEvent::WindowMoved {
            window_id,
            rect,
            velocity,
            timestamp_ms,
        },
        WireWorldEvent::WindowOpened {
            window_id,
            rect,
            timestamp_ms,
        } => WorldEvent::WindowOpened {
            window_id,
            rect,
            timestamp_ms,
        },
        WireWorldEvent::WindowClosed {
            window_id,
            timestamp_ms,
        } => WorldEvent::WindowClosed {
            window_id,
            timestamp_ms,
        },
        WireWorldEvent::PointerMoved {
            pos,
            vel,
            timestamp_ms,
        } => WorldEvent::PointerMoved {
            pos,
            vel,
            timestamp_ms,
        },
        WireWorldEvent::PointerButton {
            button,
            pressed,
            pos,
            timestamp_ms,
        } => WorldEvent::PointerButton {
            button,
            pressed,
            pos,
            timestamp_ms,
        },
        WireWorldEvent::ControlStateChanged { control_id, value } => {
            WorldEvent::ControlStateChanged { control_id, value }
        }
        WireWorldEvent::DisplayLayoutChanged {
            output_id,
            bounds,
            scale,
        } => WorldEvent::DisplayLayoutChanged {
            output_id,
            bounds,
            scale,
        },
        WireWorldEvent::OverflowResync { dropped_count } => {
            WorldEvent::OverflowResync { dropped_count }
        }
    }
}

/// Converts wire window rects into visible (`!minimized`) anonymized geometry snapshots for
/// [`seeddesk_render::sandbox::WorldVmRunner::set_window_rects`].
#[must_use]
pub(crate) fn wire_to_window_rects(windows: &[WireWindowRect]) -> Vec<AnonymizedWindowRect> {
    windows
        .iter()
        .filter(|window| !window.minimized)
        .map(|window| AnonymizedWindowRect {
            id: window.id,
            rect: window.rect,
            focused: window.focused,
        })
        .collect()
}

#[must_use]
pub(crate) const fn wire_to_lattice_mode(mode: WireWindowLatticeMode) -> WindowLatticeMode {
    match mode {
        WireWindowLatticeMode::Open => WindowLatticeMode::Open,
        WireWindowLatticeMode::Close => WindowLatticeMode::Close,
        WireWindowLatticeMode::Minimise => WindowLatticeMode::Minimise,
        WireWindowLatticeMode::Unminimise => WindowLatticeMode::Unminimise,
        WireWindowLatticeMode::Maximise => WindowLatticeMode::Maximise,
        WireWindowLatticeMode::Unmaximise => WindowLatticeMode::Unmaximise,
        WireWindowLatticeMode::Drag => WindowLatticeMode::Drag,
        WireWindowLatticeMode::Resize => WindowLatticeMode::Resize,
    }
}

#[must_use]
pub(crate) fn build_lattice_request(
    req: &WireWindowLatticeRequest,
    bounds: [f32; 4],
) -> WindowLatticeRequest {
    WindowLatticeRequest {
        window_id_hash: req.window_id_hash,
        mode: wire_to_lattice_mode(req.mode),
        progress: req.progress,
        width: bounds[2],
        height: bounds[3],
        cols: u32::from(req.lattice[0]),
        rows: u32::from(req.lattice[1]),
        toward: req.toward,
    }
}

/// Converts an evaluated world-module control lattice into the daemon's native
/// `(SurfaceDeformLattice, SurfaceDeform)` pair so it renders through the exact same
/// `GenericDeformLattice` mesh path across Tier 0, Tier 1, and Tier 2.
#[must_use]
pub(crate) fn evaluated_lattice_to_surface_deform(
    evaluated: EvaluatedWindowLattice,
    bounds: [f32; 4],
    lattice_index: u16,
) -> (SurfaceDeformLattice, SurfaceDeform) {
    let lattice = SurfaceDeformLattice {
        lattice: [evaluated.cols as u8, evaluated.rows as u8],
        frame: bounds,
        smooth: evaluated.smooth,
        offsets: evaluated.offsets,
        shade: evaluated.shade,
    };
    let deform = SurfaceDeform {
        lattice_index,
        unbent_bounds: bounds,
        scale: [1.0, 1.0],
        pivot: [bounds[0], bounds[1]],
        translation: [0.0, 0.0],
    };
    (lattice, deform)
}

#[must_use]
pub(crate) fn synth_voice_to_wire(voice: EmittedSynthVoice) -> WireSynthVoice {
    WireSynthVoice {
        waveform: voice.waveform as u8,
        frequency_hz: voice.frequency_hz,
        duration_ms: voice.duration_ms,
        gain: voice.gain,
        attack_ms: voice.attack_ms,
        decay_ms: voice.decay_ms,
        brightness: voice.brightness,
        pan: voice.pan,
        time_ms: voice.time_ms,
    }
}

#[must_use]
pub(crate) fn wake_state_to_wire(state: WorldWakeState) -> Option<u32> {
    match state {
        WorldWakeState::Immediate => Some(0),
        WorldWakeState::AfterMs(ms) => Some(ms.min(MAX_WORLD_WAKE_AFTER_MS)),
        WorldWakeState::Idle => None,
    }
}

/// Maps output-pixel protected zones back into output-local logical coordinates (`0..logical_w`,
/// `0..logical_h`) when the output viewport carries an explicit scale factor != 100%.
#[must_use]
pub(crate) fn protected_zones_in_logical_output(
    zones: &HostProtectedZones,
    scale_factor: f32,
) -> HostProtectedZones {
    if !scale_factor.is_finite() || (scale_factor - 1.0).abs() < 1e-6 || scale_factor <= 0.0 {
        return zones.clone();
    }
    let inv = 1.0 / scale_factor;
    let mut out = HostProtectedZones::default();
    for zone in &zones.zones {
        out.push(
            zone.kind,
            RectF::new(
                zone.bounds.x * inv,
                zone.bounds.y * inv,
                zone.bounds.width * inv,
                zone.bounds.height * inv,
            ),
        );
    }
    // Chrome slots are told in logical pixels already.
    out.chrome_slots = zones.chrome_slots.clone();
    out
}

/// Attaches world-module dynamic data texture slots to `MaterialPass` decorations emitted by
/// `WorldVmRunner` using a **fixed positional slot mapping** so shaders never experience silent
/// input-index shifts as slots populate or clear:
///
/// - Any `MaterialPass` whose `inputs` already contains a `MaterialInput::Resource(_)` is left
///   untouched, preserving explicit bindings to any slot `0..=3` via
///   [`world_data_texture_resource_id`].
/// - When `inputs` is empty and slot 0 or slot 1 is populated:
///   - `input0` (`inputs[0]`) is ALWAYS bound to slot 0 (`world_data_texture_resource_id(0)`),
///     which reads transparent black `(0, 0, 0, 0)` on all tiers if slot 0 is currently empty.
///   - `input1` (`inputs[1]`) is bound to slot 1 (`world_data_texture_resource_id(1)`) whenever
///     slot 1 is populated.
/// - When `inputs` already holds 1 non-`Resource` input (such as a `MaterialInput::PingPong` in
///   `input0`) and slot 0 is populated, `input1` (`inputs[1]`) is bound to slot 0.
/// - Slots 2 and 3 remain uploaded in `ResourceTextureStore` under
///   `world_data_texture_resource_id(2)` and `world_data_texture_resource_id(3)` for explicit
///   `MaterialInput::Resource` bindings.
pub(crate) fn bind_world_data_textures_on_decorations(
    decorations: &mut [EmittedDecoration],
    slots: &DataTextureSlots,
) {
    let has_slot0 = slots.first().is_some_and(Option::is_some);
    let has_slot1 = slots.get(1).is_some_and(Option::is_some);
    if !has_slot0 && !has_slot1 {
        return;
    }
    let Some(slot0_id) = world_data_texture_resource_id(0) else {
        return;
    };
    let slot1_id = world_data_texture_resource_id(1);
    for dec in decorations {
        let NodeKind::MaterialPass { inputs, .. } = &mut dec.node.kind else {
            continue;
        };
        if inputs
            .iter()
            .any(|input| matches!(input, MaterialInput::Resource(_)))
        {
            continue;
        }
        match inputs.len() {
            0 => {
                inputs.push(MaterialInput::Resource(slot0_id));
                if has_slot1 {
                    if let Some(id1) = slot1_id {
                        inputs.push(MaterialInput::Resource(id1));
                    }
                }
            }
            1 if has_slot0 => {
                inputs.push(MaterialInput::Resource(slot0_id));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use seeddesk_render::sandbox::{DecorationLayer, DynamicTextureData};
    use seeddesk_scene::{NodeId, SceneNode, ShaderId};

    use super::*;

    fn sample_tex(slot: u32, revision: u64) -> Arc<DynamicTextureData> {
        Arc::new(DynamicTextureData {
            slot,
            width: 1,
            height: 1,
            texels: vec![[1.0, 0.0, 0.0, 1.0]],
            revision,
            sanitized_values: 0,
        })
    }

    fn material_dec(inputs: Vec<MaterialInput>) -> EmittedDecoration {
        EmittedDecoration {
            chrome_slot: None,
            material: seeddesk_render::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                NodeId(1),
                NodeKind::MaterialPass {
                    bounds: RectF::new(0.0, 0.0, 16.0, 16.0),
                    shader_id: ShaderId(1),
                    uniforms: [0.0; 16],
                    inputs,
                    ping_pong_id: None,
                    quality_cost: 1,
                },
            ),
        }
    }

    #[test]
    fn data_texture_slot_mapping_keeps_fixed_positions_and_preserves_explicit_bindings() {
        let id0 = world_data_texture_resource_id(0).unwrap();
        let id1 = world_data_texture_resource_id(1).unwrap();
        let id2 = world_data_texture_resource_id(2).unwrap();

        // Only slot 1 populated: slot 1 MUST bind at input1 (index 1), never shift to input0.
        let mut only_slot1 = DataTextureSlots::default();
        only_slot1[1] = Some(sample_tex(1, 1));
        let mut decs = vec![material_dec(Vec::new())];
        bind_world_data_textures_on_decorations(&mut decs, &only_slot1);
        let NodeKind::MaterialPass { inputs, .. } = &decs[0].node.kind else {
            unreachable!();
        };
        assert_eq!(
            inputs,
            &[MaterialInput::Resource(id0), MaterialInput::Resource(id1)]
        );

        // Once slot 0 populates too, indices stay identical (slot 0 -> input0, slot 1 -> input1).
        let mut both = only_slot1;
        both[0] = Some(sample_tex(0, 2));
        let mut decs_both = vec![material_dec(Vec::new())];
        bind_world_data_textures_on_decorations(&mut decs_both, &both);
        let NodeKind::MaterialPass { inputs, .. } = &decs_both[0].node.kind else {
            unreachable!();
        };
        assert_eq!(
            inputs,
            &[MaterialInput::Resource(id0), MaterialInput::Resource(id1)]
        );

        // Explicit Resource binding (e.g. slot 2) is preserved untouched.
        let mut decs_explicit = vec![material_dec(vec![MaterialInput::Resource(id2)])];
        bind_world_data_textures_on_decorations(&mut decs_explicit, &both);
        let NodeKind::MaterialPass { inputs, .. } = &decs_explicit[0].node.kind else {
            unreachable!();
        };
        assert_eq!(inputs, &[MaterialInput::Resource(id2)]);

        // Existing PingPong in input0 gets slot 0 in input1.
        let mut decs_pp = vec![material_dec(vec![MaterialInput::PingPong(7)])];
        bind_world_data_textures_on_decorations(&mut decs_pp, &both);
        let NodeKind::MaterialPass { inputs, .. } = &decs_pp[0].node.kind else {
            unreachable!();
        };
        assert_eq!(
            inputs,
            &[MaterialInput::PingPong(7), MaterialInput::Resource(id0)]
        );
    }
}

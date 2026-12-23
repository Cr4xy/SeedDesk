//! Escapement's pure-WASM world module: panel-bar clockwork gear train in
//! `PanelBarSpare` chrome slots, `ControlStateChanged` impulse physics and
//! synth clicks, all four bar edges, HiDPI/multi-clip budgets, multi-display
//! isolation, accessibility fail-closed rules, and CPU/GLES3/Vulkan parity.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{
    named, particles, sounds::render_synth_voice, sounds::SynthVoice, AssetDecodeBudgets,
    BundleChromeSlotKind, RequiredBuiltInPermissions, RequiredBundlePermissions,
    RequiredDesktopOperations,
};
use seeddesk_scene::{
    ClipShape, ColorRgba, FillRule, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode,
    SceneTree, StrokeJoin, TileCacheHint, Transform3D, VectorPathCommand,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    ChromeSlot, ChromeSlotKind, DecorationLayer, EmittedSynthVoice, HostProtectedZones,
    OutputSnapshot, ProtectedZoneKind, SandboxPlanePolicy, SynthWaveform, WorldEvent, WorldPolicy,
    WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState, MAX_SANDBOX_NODES,
    MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
    SANDBOX_FRAME_FILL_OUTPUTS,
};
use crate::vector::{vector_tile_layout, VectorRasterRequest, MAX_VECTOR_TILE_DIMENSION};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::RenderTier;

const DISPLAY: [f32; 4] = [0.0, 0.0, 1_920.0, 1_080.0];
const FRAME_MS: f64 = 1_000.0 / 60.0;
const SLOT_BASE: u64 = 0x2_0000_0001;
const RESONANCE_HZ: f32 = 548.0;
const PAWL_HZ: f32 = 548.0 * 1.63;

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig::default()).unwrap()
}

fn cpu() -> SceneRenderer {
    let config = SceneRendererConfig {
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    };
    SceneRenderer::with_tier(RenderTier::Cpu, config).unwrap()
}

fn built_in() -> WorldVmFactory {
    let prepared = prepare_shipped_bundle("escapement", &worker(), &mut cpu()).unwrap();
    assert!(prepared.module.is_none());
    prepared
        .world_module
        .expect("Escapement's module is a world")
}

/// Prepares the same files under an arbitrary name and trust context.
fn prepared_as(name: &str, external: bool, sighted: bool) -> WorldVmFactory {
    let compiled = shipped_theme_wasm("escapement").unwrap();
    let mut theme = named("escapement").unwrap();
    theme.name = name.to_owned();
    let trust = if external {
        let wasm = theme
            .bundle
            .as_mut()
            .and_then(|bundle| bundle.wasm.as_mut())
            .unwrap();
        wasm.sha256 = compiled.sha256.to_owned();
        wasm.origin = WasmOriginPolicy::HermeticSourceBuild {
            source_manifest: "wasm-src/lib.rs".to_owned(),
            toolchain_pin: "rust-pinned".to_owned(),
            source_sha256: "0".repeat(64),
        };
        WasmTrustContext::ExternalRepository {
            approved_module: ModuleDigest::parse(compiled.sha256),
            sighted,
        }
    } else {
        WasmTrustContext::BuiltInTheme
    };
    let source = shipped_bundle_source("escapement").unwrap();
    let prepared =
        ThemeBundleLoader::prepare(theme, trust, &source, &worker(), &mut cpu()).unwrap();
    assert_eq!(prepared.trust, trust);
    prepared
        .world_module
        .expect("Escapement's module is a world")
}

fn declared_fuel() -> u64 {
    named("escapement")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame
}

fn normal_policy() -> WorldPolicy {
    WorldPolicy {
        accessibility: AccessibilityOverrides::default(),
        plane_policy: SandboxPlanePolicy::Normal,
        pointer_withheld: true,
        allow_link_controls: true,
        audio_enabled: true,
        ..WorldPolicy::default()
    }
}

/// Builds a realistic `PanelBarSpare` chrome slot matching `bar::spare_slot`
/// for any edge (`0` bottom, `1` top, `2` left, `3` right), bar depth, rail
/// length, and linked controls.
fn panel_bar_slot(
    slot_id: u64,
    edge: u32,
    viewport_size: [f32; 2],
    bar_depth: f32,
    rail_len: f32,
    controls: &[u64],
    active: Option<u32>,
) -> ChromeSlot {
    let [w, h] = viewport_size;
    let inset_depth = (bar_depth - 2.0).max(16.0);
    let rail_depth = 3.0f32.min(inset_depth * 0.25);
    let side = edge >= 2;
    let span = if side { h } else { w };
    let start = (rail_len + 80.0).min(span * 0.65).max(rail_len);
    let available = (span - start - 16.0).max(128.0).min(span - start);
    let from = (start - rail_len).max(4.0);
    let actual_rail_len = if rail_len > 0.0 {
        (start - from).max(0.0)
    } else {
        0.0
    };

    let (bounds, anchor) = match edge & 3 {
        // Bottom: inner edge is top of bar.
        0 => {
            let top = h - bar_depth + 1.0;
            (
                RectF::new(start, top, available, inset_depth),
                [
                    from,
                    top,
                    actual_rail_len,
                    if actual_rail_len > 0.0 {
                        rail_depth
                    } else {
                        0.0
                    },
                ],
            )
        }
        // Top: inner edge is bottom of bar.
        1 => {
            let top = 1.0;
            let rail_top = top + inset_depth - rail_depth;
            (
                RectF::new(start, top, available, inset_depth),
                [
                    from,
                    rail_top,
                    actual_rail_len,
                    if actual_rail_len > 0.0 {
                        rail_depth
                    } else {
                        0.0
                    },
                ],
            )
        }
        // Left: inner edge is right of bar.
        2 => {
            let left = 1.0;
            let rail_left = left + inset_depth - rail_depth;
            (
                RectF::new(left, start, inset_depth, available),
                [
                    rail_left,
                    from,
                    if actual_rail_len > 0.0 {
                        rail_depth
                    } else {
                        0.0
                    },
                    actual_rail_len,
                ],
            )
        }
        // Right: inner edge is left of bar.
        _ => {
            let left = w - bar_depth + 1.0;
            (
                RectF::new(left, start, inset_depth, available),
                [
                    left,
                    from,
                    if actual_rail_len > 0.0 {
                        rail_depth
                    } else {
                        0.0
                    },
                    actual_rail_len,
                ],
            )
        }
    };

    let mut visible_clips = vec![bounds];
    if anchor[2] > 0.0 && anchor[3] > 0.0 {
        visible_clips.push(RectF::new(anchor[0], anchor[1], anchor[2], anchor[3]));
    }
    ChromeSlot {
        slot_id,
        kind: ChromeSlotKind::PanelBarSpare,
        edge_flags: edge & 3,
        bounds,
        anchor,
        visible_clips,
        linked_controls: controls.to_vec(),
        active_control_index: active,
        anonymized_target_id: 0,
    }
}

struct Desk {
    runner: WorldVmRunner,
    now: f64,
    most_step: u64,
}

impl Desk {
    fn new(factory: WorldVmFactory, displays: &[([f32; 4], f32)]) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(normal_policy());
        runner.install(Some(factory));
        let mut desk = Self {
            runner,
            now: 1_000.0,
            most_step: 0,
        };
        for (output_id, &(bounds, scale)) in (1..).zip(displays) {
            desk.place(output_id, bounds, scale);
        }
        desk.tick(0.0);
        desk
    }

    fn place(&self, output_id: u32, bounds: [f32; 4], scale: f32) {
        assert!(self.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id,
            bounds,
            scale,
        }));
    }

    fn drive(&mut self, control_id: u64, value: f32) {
        assert!(self
            .runner
            .push_event(WorldEvent::ControlStateChanged { control_id, value }));
    }

    fn tick(&mut self, ms: f64) -> Vec<EmittedSynthVoice> {
        self.now += ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        self.most_step = self.most_step.max(self.runner.step_fuel_used());
        self.runner.drain_audio_commands()
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    fn settle(&mut self, frame_ms: f64) -> (f64, Vec<EmittedSynthVoice>) {
        let began = self.now;
        let mut voices = Vec::new();
        while self.wake() != WorldWakeState::Idle {
            assert_eq!(self.wake(), WorldWakeState::Immediate);
            voices.extend(self.tick(frame_ms));
            assert!(
                self.now - began < 5_000.0,
                "gear train did not settle cleanly to Idle"
            );
        }
        (self.now - began, voices)
    }

    fn request(&self, output_id: u32, display: [f32; 4], scale: f32, slots: Vec<ChromeSlot>) {
        let [x, y, width, height] = display;
        let mut protected = HostProtectedZones::default();
        // Cover the entire panel bar with a host text zone to prove chrome slots
        // render cleanly beneath host chrome without being stripped as spoofing.
        protected.push(
            ProtectedZoneKind::HostText,
            RectF::new(0.0, 0.0, width, height),
        );
        protected.set_chrome_slots(slots);
        self.runner.request_output_render(
            output_id,
            WorldRenderRequest {
                viewport: RectF::new(x, y, width, height),
                scale_factor: scale,
                protected,
            },
        );
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    fn picture_on(
        &self,
        output_id: u32,
        display: [f32; 4],
        scale: f32,
        slots: Vec<ChromeSlot>,
    ) -> Arc<OutputSnapshot> {
        self.request(output_id, display, scale, slots);
        let picture = self.runner.latest_snapshot(output_id).unwrap();
        let stats = picture.stats;
        assert_eq!(stats.stripped_over_budget, 0, "{display:?} at {scale}");
        assert_eq!(stats.stripped_forbidden_kind, 0, "{display:?} at {scale}");
        assert_eq!(stats.stripped_disallowed_layer, 0, "{display:?} at {scale}");
        assert_eq!(stats.stripped_offscreen, 0, "{display:?} at {scale}");
        assert_eq!(stats.stripped_spoof_overlap, 0, "{display:?} at {scale}");
        picture
    }
}

fn drawn(picture: &OutputSnapshot) -> Vec<(DecorationLayer, Option<u64>, NodeKind)> {
    picture
        .decorations
        .iter()
        .map(|dec| (dec.layer, dec.chrome_slot, dec.node.kind.clone()))
        .collect()
}

fn covered(picture: &OutputSnapshot) -> f32 {
    let view = picture.request.viewport;
    let display = RectF::new(0.0, 0.0, view.width, view.height);
    let area: f32 = picture
        .decorations
        .iter()
        .filter_map(|dec| {
            let bounds = dec.node.kind.local_bounds()?.intersect(display)?;
            Some(bounds.width * bounds.height)
        })
        .sum();
    area / (view.width * view.height)
}

/// Twice the signed area of a closed polygon in screen coordinates (+y down);
/// strictly positive for clockwise winding.
fn turning(outline: &[[f32; 2]]) -> f32 {
    let next = outline.iter().cycle().skip(1);
    outline
        .iter()
        .zip(next)
        .map(|(a, b)| a[0] * b[1] - b[0] * a[1])
        .sum()
}

fn closed_outlines(commands: &[VectorPathCommand]) -> Vec<Vec<[f32; 2]>> {
    let mut outlines = Vec::new();
    let mut current: Vec<[f32; 2]> = Vec::new();
    for command in commands {
        match *command {
            VectorPathCommand::MoveTo { x, y } => current = vec![[x, y]],
            VectorPathCommand::LineTo { x, y } => current.push([x, y]),
            VectorPathCommand::Close => outlines.push(std::mem::take(&mut current)),
            _ => {}
        }
    }
    outlines
}

fn verify_geometry_and_budgets(picture: &OutputSnapshot, scale: f32, clips: usize) {
    let nodes = picture.decorations.len();
    let paths = picture.vector_paths();
    let path_count = paths.len();
    let cmd_count: usize = paths.iter().map(|p| p.commands.len()).sum();

    // Multi-clip splicing multiplies the slot's nodes, paths, and commands by `clips`.
    let spliced_nodes = nodes * clips + clips;
    let spliced_paths = path_count * clips;
    let spliced_cmds = cmd_count * clips;
    assert!(
        spliced_nodes <= MAX_SANDBOX_NODES,
        "spliced nodes {spliced_nodes} ({nodes} x {clips}) exceed {MAX_SANDBOX_NODES}"
    );
    assert!(
        spliced_paths <= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
        "spliced paths {spliced_paths} exceed {MAX_SANDBOX_VECTOR_PATHS_PER_FRAME}"
    );
    assert!(
        spliced_cmds <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME,
        "spliced commands {spliced_cmds} exceed {MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME}"
    );
    assert!(
        covered(picture) < SANDBOX_FRAME_FILL_OUTPUTS as f32 * 0.5,
        "fill area {} outputs",
        covered(picture)
    );

    for dec in &picture.decorations {
        assert_eq!(dec.layer, DecorationLayer::WindowChromeDecoration);
        assert!(dec.chrome_slot.is_some());
        if let Some(bounds) = dec.node.kind.local_bounds() {
            assert!(
                bounds.is_valid() && !bounds.is_empty(),
                "non-finite or degenerate decoration bounds: {bounds:?}"
            );
        }
    }

    for path in paths {
        if let Some(stroke) = path.stroke {
            assert_eq!(
                stroke.join,
                StrokeJoin::Bevel,
                "every stroked path must use StrokeJoin::Bevel"
            );
            assert!(stroke.width.is_finite() && stroke.width > 0.0);
        }
        if path.fill.is_some() {
            assert_eq!(path.fill_rule, FillRule::NonZero);
            let outlines = closed_outlines(path.commands);
            assert!(!outlines.is_empty());
            for outline in outlines {
                assert!(
                    outline.len() >= 3,
                    "degenerate sliver polygon with {} vertices",
                    outline.len()
                );
                let area = turning(&outline);
                assert!(
                    area.is_finite() && area > 1.0,
                    "filled gear polygon must have strictly CW NonZero winding (2*area = {area})"
                );
            }
        }
        let req = VectorRasterRequest {
            commands: path.commands,
            fill: path.fill,
            stroke: path.stroke,
            fill_rule: path.fill_rule,
            scale,
        };
        let tile = vector_tile_layout(&req).expect("valid vector tile layout");
        let side = tile.width.max(tile.height);
        assert!(
            side <= MAX_VECTOR_TILE_DIMENSION,
            "vector tile side {side} exceeded {MAX_VECTOR_TILE_DIMENSION} at scale {scale}"
        );
        assert_eq!(
            tile.scale, scale,
            "vector tile downscaled ({} vs {scale}) for side {side}",
            tile.scale
        );
    }
}

#[test]
fn built_in_external_and_renamed_bundles_match_within_strict_untrusted_caps() {
    let compiled = shipped_theme_wasm("escapement").unwrap();
    let interface = read_interface(compiled.bytes).unwrap();
    assert!(interface
        .imports
        .iter()
        .all(|(module, _)| module == HOST_MODULE));
    assert!(
        compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes,
        "{} bytes",
        compiled.bytes.len()
    );
    assert!(compiled.bytes.len() < 64 * 1024, "{}", compiled.bytes.len());

    let theme = named("escapement").unwrap();
    assert!(
        !theme
            .particles
            .at(particles::Event::Notification)
            .is_empty(),
        "notification particles remain intact"
    );
    assert_eq!(
        theme.required_built_in_permissions(),
        RequiredBuiltInPermissions {
            desktop: RequiredDesktopOperations {
                link_controls: true,
                ..RequiredDesktopOperations::default()
            },
            bundle: RequiredBundlePermissions {
                run_module: true,
                link_controls: true,
                ..RequiredBundlePermissions::default()
            },
        }
    );

    let bundle = theme.bundle.unwrap();
    assert!(bundle.assets.is_empty() && bundle.materials.is_empty());
    let wasm = bundle.wasm.unwrap();
    assert_eq!(wasm.origin, WasmOriginPolicy::BuiltIn);
    assert_eq!(wasm.chrome_slots, [BundleChromeSlotKind::PanelBarSpare]);
    assert!(wasm.links_controls);
    assert!(wasm.allowed_layers.is_empty());
    assert!(!wasm.uses_pointer && !wasm.deforms_windows);
    assert_eq!(
        interface.memory_pages * 65_536,
        wasm.max_memory_bytes as usize,
        "declared max_memory_bytes should match compiled WASM memory pages"
    );

    let controls = [101u64, 102, 103, 104, 105, 106];
    let slot = panel_bar_slot(
        SLOT_BASE,
        0,
        [1_920.0, 1_080.0],
        40.0,
        260.0,
        &controls,
        Some(0),
    );

    let factories = [
        built_in(),
        prepared_as("escapement", true, false),
        prepared_as("brass-probe-7f3a", false, false),
        prepared_as("horology-ext-9c2d", true, true),
    ];
    let mut desks = factories.map(|f| Desk::new(f, &[(DISPLAY, 1.0)]));

    let runs = desks.each_mut().map(|desk| {
        let initial = desk.picture_on(1, DISPLAY, 1.0, vec![slot.clone()]);
        let mut voices = Vec::new();
        let mut snapshots = vec![initial];
        for (cid, val, active) in [
            (103, 0.5f32, 2u32),
            (103, -1.0, 2),
            (103, 1.0, 2),
            (101, 0.5, 0),
        ] {
            let mut active_slot = slot.clone();
            active_slot.active_control_index = Some(active);
            desk.drive(cid, val);
            voices.extend(desk.tick(FRAME_MS));
            for _ in 0..4 {
                voices.extend(desk.tick(FRAME_MS));
            }
            snapshots.push(desk.picture_on(1, DISPLAY, 1.0, vec![active_slot]));
        }
        let (_, tail_voices) = desk.settle(FRAME_MS);
        voices.extend(tail_voices);
        snapshots.push(desk.picture_on(1, DISPLAY, 1.0, vec![slot.clone()]));
        (snapshots, voices, desk.most_step, desk.wake())
    });

    let (ref_snaps, ref_voices, ref_step, ref_wake) = &runs[0];
    assert_eq!(*ref_wake, WorldWakeState::Idle);
    assert!(!ref_voices.is_empty());
    for (variant, (snaps, voices, step, wake)) in runs.iter().enumerate().skip(1) {
        assert_eq!(voices, ref_voices, "variant {variant} voices diverged");
        assert_eq!(step, ref_step, "variant {variant} step fuel diverged");
        assert_eq!(wake, ref_wake, "variant {variant} wake diverged");
        for (frame, (a, b)) in snaps.iter().zip(ref_snaps).enumerate() {
            assert_eq!(drawn(a), drawn(b), "variant {variant} frame {frame}");
            assert_eq!(a.fuel_used, b.fuel_used, "variant {variant} frame {frame}");
        }
    }
    println!(
        "escapement.wasm: {} bytes, {} pages, peak step fuel {ref_step}",
        compiled.bytes.len(),
        interface.memory_pages
    );
}

#[test]
fn control_impulses_drive_rotation_emit_synth_chimes_and_settle_to_idle() {
    let controls = [11u64, 22, 33, 44];
    let slot_at = |active| {
        panel_bar_slot(
            SLOT_BASE,
            0,
            [1_920.0, 1_080.0],
            40.0,
            240.0,
            &controls,
            Some(active),
        )
    };

    let mut desk = Desk::new(built_in(), &[(DISPLAY, 1.0)]);
    let rest = desk.picture_on(1, DISPLAY, 1.0, vec![slot_at(0)]);
    assert!(!rest.decorations.is_empty());
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // Clicking after a long 5-minute idle gap must still drive smoothly from t=0
    // and sound its full strike sequence (never swallowed by stale dt_ms).
    desk.now += 300_000.0;
    desk.drive(33, 0.5); // Switch forward (index 2 > 0)
    let _ = desk.tick(0.0);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    let mut voices = Vec::new();
    for _ in 0..3 {
        voices.extend(desk.tick(FRAME_MS));
    }
    let spinning_fwd = desk.picture_on(1, DISPLAY, 1.0, vec![slot_at(2)]);
    assert_ne!(
        drawn(&spinning_fwd),
        drawn(&rest),
        "Switch forward must rotate gears"
    );

    let (took_fwd, tail) = desk.settle(FRAME_MS);
    voices.extend(tail);
    assert!(took_fwd > 200.0 && took_fwd <= 2_200.0, "{took_fwd}");
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // Must hear both tooth-flank resonance (548 Hz) and pawl catches (~893 Hz),
    // paired with filtered-noise click transients, and render finite audible PCM.
    let has_flank = voices.iter().any(|v| {
        v.waveform == SynthWaveform::DampedHarmonic && (v.frequency_hz - RESONANCE_HZ).abs() < 1.0
    });
    let has_pawl = voices.iter().any(|v| {
        v.waveform == SynthWaveform::DampedHarmonic && (v.frequency_hz - PAWL_HZ).abs() < 2.0
    });
    let has_click = voices
        .iter()
        .any(|v| v.waveform == SynthWaveform::FilteredNoiseBurst);
    assert!(has_flank, "expected flank strike in {voices:?}");
    assert!(has_pawl, "expected pawl strike in {voices:?}");
    assert!(has_click, "expected transient click in {voices:?}");
    for voice in &voices {
        let pcm = render_synth_voice(SynthVoice::from(*voice), 1);
        assert!(!pcm.is_empty());
        let peak = pcm.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(peak.is_finite() && peak > 0.002 && peak <= 1.0, "{peak}");
    }

    // Idle incurs zero steps across 60 seconds.
    let calls_at_rest = desk.runner.call_counts();
    assert!(desk.tick(60_000.0).is_empty());
    assert_eq!(desk.runner.call_counts(), calls_at_rest);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // Hide (-1.0) unwinds in reverse; Show (1.0) winds forward; Switch backward (index 0 < 2)
    // reverses direction compared to forward Show.
    for (cid, val, active) in [(33, -1.0f32, 2), (33, 1.0, 2), (11, 0.5, 0)] {
        let before = desk.picture_on(1, DISPLAY, 1.0, vec![slot_at(active)]);
        desk.drive(cid, val);
        let _ = desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        let mut step_voices = desk.tick(FRAME_MS);
        step_voices.extend(desk.tick(FRAME_MS));
        let mid = desk.picture_on(1, DISPLAY, 1.0, vec![slot_at(active)]);
        assert_ne!(drawn(&mid), drawn(&before), "impulse {val} must move gears");
        let (_, settle_voices) = desk.settle(FRAME_MS);
        step_voices.extend(settle_voices);
        assert!(!step_voices.is_empty(), "impulse {val} must emit strikes");
        assert_eq!(desk.wake(), WorldWakeState::Idle);
    }

    // Refresh-rate invariance across 48 / 60 / 144 / 240 Hz.
    let mut by_rate = Vec::new();
    for hz in [48.0, 60.0, 144.0, 240.0] {
        let dt = 1_000.0 / hz;
        let mut d = Desk::new(built_in(), &[(DISPLAY, 1.0)]);
        let _ = d.picture_on(1, DISPLAY, 1.0, vec![slot_at(0)]);
        d.drive(22, 1.0);
        let _ = d.tick(dt);
        let (_, heard) = d.settle(dt);
        let settled = d.picture_on(1, DISPLAY, 1.0, vec![slot_at(1)]);
        by_rate.push((drawn(&settled), heard.len()));
    }
    for pair in by_rate.windows(2) {
        assert_eq!(pair[0].0, pair[1].0, "settled pose must match across Hz");
        assert_eq!(pair[0].1, pair[1].1, "strike count must match across Hz");
    }

    // Muted audio still rotates gears cleanly and never queues stale strikes.
    desk.runner.set_policy(WorldPolicy {
        allow_link_controls: true,
        audio_enabled: false,
        ..WorldPolicy::default()
    });
    let muted_before = desk.picture_on(1, DISPLAY, 1.0, vec![slot_at(0)]);
    desk.drive(22, 1.0);
    assert!(desk.tick(FRAME_MS).is_empty());
    assert!(desk.tick(30.0).is_empty());
    assert_ne!(
        drawn(&desk.picture_on(1, DISPLAY, 1.0, vec![slot_at(1)])),
        drawn(&muted_before)
    );
    let (_, muted_voices) = desk.settle(FRAME_MS);
    assert!(muted_voices.is_empty());
    desk.runner.set_policy(normal_policy());
    assert!(desk.runner.drain_audio_commands().is_empty());

    // A control outside the first 6 linked shafts must not drive the train.
    let full_controls = [1u64, 2, 3, 4, 5, 6, 7, 8];
    let full_slot = panel_bar_slot(
        SLOT_BASE,
        0,
        [1_920.0, 1_080.0],
        40.0,
        240.0,
        &full_controls,
        Some(0),
    );
    let _ = desk.picture_on(1, DISPLAY, 1.0, vec![full_slot]);
    desk.drive(7, 0.5);
    assert!(desk.tick(FRAME_MS).is_empty());
    assert_eq!(desk.wake(), WorldWakeState::Idle);
}

#[test]
fn all_four_bar_edges_and_anchor_rail_render_cleanly_with_cw_bevel_geometry() {
    let controls = [10u64, 20, 30, 40, 50, 60];
    for edge in 0u32..4 {
        let mut desk = Desk::new(built_in(), &[(DISPLAY, 1.0)]);
        let with_rail = panel_bar_slot(
            SLOT_BASE + u64::from(edge),
            edge,
            [1_920.0, 1_080.0],
            40.0,
            260.0,
            &controls,
            Some(2),
        );
        let anchor_rect = RectF::new(
            with_rail.anchor[0],
            with_rail.anchor[1],
            with_rail.anchor[2],
            with_rail.anchor[3],
        );
        let pic_with = desk.picture_on(1, DISPLAY, 1.0, vec![with_rail.clone()]);
        assert!(!pic_with.decorations.is_empty(), "edge {edge}");
        verify_geometry_and_budgets(&pic_with, 1.0, 2);

        // Rail decorations must appear inside `slot.anchor` when anchor has positive extent.
        let in_anchor = pic_with
            .decorations
            .iter()
            .filter(|dec| {
                dec.node
                    .kind
                    .local_bounds()
                    .and_then(|b| b.intersect(anchor_rect))
                    .is_some()
            })
            .count();
        assert!(
            in_anchor >= 2,
            "edge {edge}: expected hairline and terminal inside anchor, found {in_anchor}"
        );

        // Drive an impulse and verify mid-spin geometry stays CW/Bevel and clean.
        desk.drive(30, 1.0);
        let _ = desk.tick(FRAME_MS);
        let _ = desk.tick(32.0);
        let spinning = desk.picture_on(1, DISPLAY, 1.0, vec![with_rail.clone()]);
        assert_ne!(drawn(&spinning), drawn(&pic_with), "edge {edge} must spin");
        verify_geometry_and_budgets(&spinning, 1.0, 2);

        // Zero-extent anchor must draw gears inside `bounds` and nothing in `anchor`.
        let without_rail = panel_bar_slot(
            SLOT_BASE + 10 + u64::from(edge),
            edge,
            [1_920.0, 1_080.0],
            40.0,
            0.0,
            &controls,
            Some(2),
        );
        assert_eq!(without_rail.visible_clips.len(), 1);
        let pic_without = desk.picture_on(1, DISPLAY, 1.0, vec![without_rail.clone()]);
        assert!(!pic_without.decorations.is_empty(), "edge {edge} no-rail");
        assert!(
            pic_without.decorations.len() < pic_with.decorations.len(),
            "edge {edge}: omitting rail must emit fewer decorations"
        );
        verify_geometry_and_budgets(&pic_without, 1.0, 1);

        // Narrow bar with too little room or zero linked controls draws nothing safely.
        let mut narrow = without_rail.clone();
        if edge >= 2 {
            narrow.bounds.height = 40.0;
        } else {
            narrow.bounds.width = 40.0;
        }
        narrow.visible_clips = vec![narrow.bounds];
        assert!(
            desk.picture_on(1, DISPLAY, 1.0, vec![narrow])
                .decorations
                .is_empty(),
            "narrow bar on edge {edge} must stay empty"
        );

        let empty_controls = panel_bar_slot(
            SLOT_BASE + 20 + u64::from(edge),
            edge,
            [1_920.0, 1_080.0],
            40.0,
            0.0,
            &[],
            None,
        );
        assert!(
            desk.picture_on(1, DISPLAY, 1.0, vec![empty_controls])
                .decorations
                .is_empty(),
            "empty controls on edge {edge} must stay empty"
        );
    }
}

#[test]
fn hidpi_resolutions_up_to_7680x2160_stay_within_tile_node_and_fuel_budgets() {
    let allowed_fuel = declared_fuel() * 3 / 4;
    let controls = [1u64, 2, 3, 4, 5, 6];
    let shapes = [
        [1_920.0f32, 1_080.0],
        [2_560.0, 1_440.0],
        [5_120.0, 1_440.0],
        [7_680.0, 2_160.0],
        [1_080.0, 1_920.0],
    ];
    let mut peak_render_fuel = 0u64;
    let mut peak_step_fuel = 0u64;
    let mut peak_nodes = 0usize;
    let mut peak_paths = 0usize;
    let mut peak_cmds = 0usize;

    for [w, h] in shapes {
        let display = [0.0, 0.0, w, h];
        for scale in [1.0f32, 1.5, 2.0, 3.0] {
            let mut desk = Desk::new(built_in(), &[(display, scale)]);
            // Include long 2048 px rails on wide displays and tall 64 px bars.
            let rail_len: f32 = if w >= 5_120.0 { 2_048.0 } else { 420.0 };
            for (edge, bar_depth) in [(0u32, 40.0f32), (1, 64.0), (2, 24.0), (3, 48.0)] {
                let slot = panel_bar_slot(
                    SLOT_BASE + u64::from(edge),
                    edge,
                    [w, h],
                    bar_depth,
                    rail_len.min((if edge >= 2 { h } else { w }) * 0.5),
                    &controls,
                    Some(3),
                );
                let pic0 = desk.picture_on(1, display, scale, vec![slot.clone()]);
                verify_geometry_and_budgets(&pic0, scale, slot.visible_clips.len());
                desk.drive(4, 1.0);
                let _ = desk.tick(FRAME_MS);
                let _ = desk.tick(40.0);
                let pic1 = desk.picture_on(1, display, scale, vec![slot.clone()]);
                verify_geometry_and_budgets(&pic1, scale, slot.visible_clips.len());

                peak_render_fuel = peak_render_fuel.max(pic0.fuel_used).max(pic1.fuel_used);
                peak_step_fuel = peak_step_fuel.max(desk.most_step);
                peak_nodes = peak_nodes.max(pic1.decorations.len());
                let vp = pic1.vector_paths();
                peak_paths = peak_paths.max(vp.len());
                peak_cmds = peak_cmds.max(vp.iter().map(|p| p.commands.len()).sum());
            }
        }
    }

    println!(
        "escapement HiDPI worst-case: {peak_nodes} nodes, {peak_paths} paths, \
         {peak_cmds} cmds, step fuel {peak_step_fuel}, render fuel {peak_render_fuel} \
         (budget {}, 75% cap {allowed_fuel})",
        declared_fuel()
    );
    assert!(
        peak_step_fuel <= allowed_fuel,
        "peak step fuel {peak_step_fuel} > 75% cap {allowed_fuel}"
    );
    assert!(
        peak_render_fuel <= allowed_fuel,
        "peak render fuel {peak_render_fuel} > 75% cap {allowed_fuel}"
    );
}

#[test]
fn multi_display_non_evicting_mirror_fractional_scale_and_pause_dt_clamp() {
    let allowed_fuel = declared_fuel() * 3 / 4;

    // 1. Eleven displays: first 8 get independent cabinets, 9..11 stay empty
    //    without evicting or disturbing 1..8.
    let displays_11: Vec<([f32; 4], f32)> = (0..11)
        .map(|i| ([i as f32 * 1_920.0, 0.0, 1_920.0, 1_080.0], 1.0))
        .collect();
    let slot_for = |i: usize| {
        let base = (i as u64 + 1) * 100;
        panel_bar_slot(
            SLOT_BASE + i as u64,
            0,
            [1_920.0, 1_080.0],
            40.0,
            200.0,
            &[base + 1, base + 2, base + 3],
            Some(0),
        )
    };

    let mut desk = Desk::new(built_in(), &displays_11);
    let initial: Vec<_> = (0..11)
        .map(|i| {
            let (bounds, scale) = displays_11[i];
            drawn(&desk.picture_on(i as u32 + 1, bounds, scale, vec![slot_for(i)]))
        })
        .collect();
    assert!(initial[..8].iter().all(|d| !d.is_empty()));
    assert!(
        initial[8..].iter().all(Vec::is_empty),
        "displays 9..11 must stay bare without evicting 1..8"
    );

    // Re-announcing all 11 displays in reverse order must not evict or reset 1..8.
    for i in (0..11).rev() {
        let (bounds, scale) = displays_11[i];
        desk.place(i as u32 + 1, bounds, scale);
    }
    let _ = desk.tick(FRAME_MS);
    for i in 0..11 {
        let (bounds, scale) = displays_11[i];
        let now = drawn(&desk.picture_on(i as u32 + 1, bounds, scale, vec![slot_for(i)]));
        assert_eq!(now, initial[i], "display {i} must not be disturbed");
    }

    // Driving a control on display 3 moves ONLY display 3 (zero cross-display clobber).
    desk.drive(402, 1.0); // display index 3 -> base 400 -> control 402
    let _ = desk.tick(FRAME_MS);
    let _ = desk.tick(35.0);
    for i in 0..8 {
        let (bounds, scale) = displays_11[i];
        let now = drawn(&desk.picture_on(i as u32 + 1, bounds, scale, vec![slot_for(i)]));
        if i == 3 {
            assert_ne!(now, initial[i], "driven display 3 must rotate");
        } else {
            assert_eq!(now, initial[i], "undriven display {i} must not clobber");
        }
    }

    // Drive all 8 displays simultaneously with a burst of control impulses to check worst-case fuel.
    for burst in 0..4 {
        for i in 0..8 {
            desk.drive((i as u64 + 1) * 100 + 1 + (burst % 3), 0.5);
        }
        let _ = desk.tick(FRAME_MS);
    }
    assert!(
        desk.most_step <= allowed_fuel,
        "8-display burst step fuel {} > {allowed_fuel}",
        desk.most_step
    );
    let _ = desk.settle(FRAME_MS);

    // 2. Hot-plug churn (40 replacements over display 1) never leaks cabinet slots.
    let mut churn = Desk::new(built_in(), &[(DISPLAY, 1.0)]);
    let alt = [0.0, 0.0, 2_560.0, 1_440.0];
    for round in 0..40u32 {
        let (now, gone) = if round % 2 == 0 {
            (alt, DISPLAY)
        } else {
            (DISPLAY, alt)
        };
        churn.place(10 + round, now, 1.0);
        let _ = churn.tick(FRAME_MS);
        let slot_now = panel_bar_slot(
            SLOT_BASE,
            0,
            [now[2], now[3]],
            40.0,
            200.0,
            &[1, 2],
            Some(0),
        );
        let slot_gone = panel_bar_slot(
            SLOT_BASE,
            0,
            [gone[2], gone[3]],
            40.0,
            200.0,
            &[1, 2],
            Some(0),
        );
        assert!(
            !churn
                .picture_on(10 + round, now, 1.0, vec![slot_now])
                .decorations
                .is_empty(),
            "round {round}"
        );
        assert!(
            churn
                .picture_on(1, gone, 1.0, vec![slot_gone])
                .decorations
                .is_empty(),
            "round {round} old bounds must be freed"
        );
    }

    // 3. Mirror -> unmirror -> re-mirror.
    let beside = [1_920.0, 0.0, 1_920.0, 1_080.0];
    let mut mirrored = Desk::new(built_in(), &[(DISPLAY, 1.0), (DISPLAY, 1.0)]);
    let shared_slot = panel_bar_slot(
        SLOT_BASE,
        0,
        [1_920.0, 1_080.0],
        40.0,
        200.0,
        &[50, 51],
        Some(0),
    );
    let m1 = mirrored.picture_on(1, DISPLAY, 1.0, vec![shared_slot.clone()]);
    let m2 = mirrored.picture_on(2, DISPLAY, 1.0, vec![shared_slot.clone()]);
    assert_eq!(drawn(&m1), drawn(&m2));
    // Driving mirrored outputs produces ONE strike pair (not doubled).
    mirrored.drive(51, 1.0);
    let _ = mirrored.tick(FRAME_MS);
    let mut mirror_voices = Vec::new();
    for _ in 0..3 {
        mirror_voices.extend(mirrored.tick(FRAME_MS));
    }
    assert!(
        mirror_voices.len() <= 2,
        "mirrored pair must share one cabinet and emit one strike (got {})",
        mirror_voices.len()
    );
    let spin1 = mirrored.picture_on(1, DISPLAY, 1.0, vec![shared_slot.clone()]);
    let spin2 = mirrored.picture_on(2, DISPLAY, 1.0, vec![shared_slot.clone()]);
    assert_eq!(drawn(&spin1), drawn(&spin2));

    // Unmirror display 2: display 1 keeps its spinning cabinet, display 2 gets an idle cabinet.
    mirrored.place(2, beside, 1.0);
    let _ = mirrored.tick(FRAME_MS);
    let slot_two = panel_bar_slot(
        SLOT_BASE + 1,
        0,
        [1_920.0, 1_080.0],
        40.0,
        200.0,
        &[60, 61],
        Some(0),
    );
    let unmirrored_1 = mirrored.picture_on(1, DISPLAY, 1.0, vec![shared_slot.clone()]);
    let unmirrored_2 = mirrored.picture_on(2, beside, 1.0, vec![slot_two.clone()]);
    assert!(!unmirrored_1.decorations.is_empty());
    assert!(!unmirrored_2.decorations.is_empty());
    assert_ne!(drawn(&unmirrored_1), drawn(&unmirrored_2));

    // 4. 150% fractional scale: integer layout bounds vs exact fractional viewport.
    let announced = [0.0, 0.0, 1_707.0, 960.0];
    let exact = [0.0, 0.0, 2_560.0 / 1.5, 960.0];
    let mut frac = Desk::new(built_in(), &[(announced, 1.5)]);
    let frac_slot = panel_bar_slot(
        SLOT_BASE,
        0,
        [exact[2], exact[3]],
        40.0,
        240.0,
        &[70, 71, 72],
        Some(0),
    );
    let frac_still = frac.picture_on(1, exact, 1.5, vec![frac_slot.clone()]);
    assert!(!frac_still.decorations.is_empty());
    verify_geometry_and_budgets(&frac_still, 1.5, 2);
    frac.drive(71, 1.0);
    let _ = frac.tick(FRAME_MS);
    let _ = frac.tick(35.0);
    let frac_moving = frac.picture_on(1, exact, 1.5, vec![frac_slot]);
    assert_ne!(drawn(&frac_moving), drawn(&frac_still));
    verify_geometry_and_budgets(&frac_moving, 1.5, 2);

    // 5. Pause/resume dt clamp (`dt_ms <= 100.0`): a 10-minute stall mid-spin
    //    advances at most 100 ms (still moving, suppresses stale audio burst),
    //    then settles cleanly.
    let mut paused = Desk::new(built_in(), &[(DISPLAY, 1.0)]);
    let pslot = panel_bar_slot(
        SLOT_BASE,
        0,
        [1_920.0, 1_080.0],
        40.0,
        220.0,
        &[80, 81],
        Some(0),
    );
    let _ = paused.picture_on(1, DISPLAY, 1.0, vec![pslot]);
    paused.drive(81, 1.0);
    let _ = paused.tick(FRAME_MS);
    let _ = paused.tick(FRAME_MS);
    assert_eq!(paused.wake(), WorldWakeState::Immediate);
    let jump_voices = paused.tick(600_000.0);
    assert!(
        jump_voices.is_empty(),
        "stale pause jump must suppress burst audio"
    );
    assert_eq!(
        paused.wake(),
        WorldWakeState::Immediate,
        "clamped 100 ms advance must leave a freshly driven train still moving"
    );
    let (remaining_ms, _) = paused.settle(FRAME_MS);
    assert!(
        remaining_ms > 200.0,
        "train must finish spinning smoothly after clamped resume ({remaining_ms} ms)"
    );
    assert_eq!(paused.wake(), WorldWakeState::Idle);
}

#[test]
fn accessibility_overrides_and_revoked_control_links_fail_closed() {
    let controls = [90u64, 91, 92];
    let slot = panel_bar_slot(
        SLOT_BASE,
        0,
        [1_920.0, 1_080.0],
        40.0,
        220.0,
        &controls,
        Some(0),
    );

    // 1. `allow_link_controls: false` and `host_card_shown: true` fail closed:
    //    0 control events delivered, 0 synth voices, 0 wakeups, 0 slots rendered.
    for blocked in [
        WorldPolicy {
            allow_link_controls: false,
            audio_enabled: true,
            ..WorldPolicy::default()
        },
        WorldPolicy {
            allow_link_controls: true,
            host_card_shown: true,
            audio_enabled: true,
            ..WorldPolicy::default()
        },
    ] {
        let mut desk = Desk::new(built_in(), &[(DISPLAY, 1.0)]);
        let rest = desk.picture_on(1, DISPLAY, 1.0, vec![slot.clone()]);
        desk.runner.set_policy(blocked);
        // Without slots handed by daemon when revoked, output renders empty.
        let empty = desk.picture_on(1, DISPLAY, 1.0, Vec::new());
        assert!(empty.decorations.is_empty(), "{blocked:?}");
        // Control impulses are withheld at sandbox ingress.
        assert!(
            !desk.runner.push_event(WorldEvent::ControlStateChanged {
                control_id: 91,
                value: 1.0,
            }),
            "{blocked:?} must refuse control events at ingress"
        );
        assert!(desk.tick(FRAME_MS).is_empty(), "{blocked:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{blocked:?}");
        // Restoring policy does not replay withheld impulse; gears remain at rest.
        desk.runner.set_policy(normal_policy());
        assert!(desk.tick(FRAME_MS).is_empty(), "{blocked:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{blocked:?}");
        let restored = desk.picture_on(1, DISPLAY, 1.0, vec![slot.clone()]);
        assert_eq!(drawn(&restored), drawn(&rest), "{blocked:?}");
    }

    // 2. Reduce motion, High contrast, screen_effects_off, and ExclusiveLock:
    //    0 decorations, 0 audio, Idle while active, clean resume afterwards.
    let overrides = [
        WorldPolicy {
            accessibility: AccessibilityOverrides {
                reduce_motion: true,
                ..AccessibilityOverrides::default()
            },
            allow_link_controls: true,
            audio_enabled: true,
            ..WorldPolicy::default()
        },
        WorldPolicy {
            accessibility: AccessibilityOverrides {
                high_contrast: true,
                ..AccessibilityOverrides::default()
            },
            allow_link_controls: true,
            audio_enabled: true,
            ..WorldPolicy::default()
        },
        WorldPolicy {
            accessibility: AccessibilityOverrides {
                screen_effects_off: true,
                ..AccessibilityOverrides::default()
            },
            allow_link_controls: true,
            audio_enabled: true,
            ..WorldPolicy::default()
        },
        WorldPolicy {
            plane_policy: SandboxPlanePolicy::ExclusiveLock,
            allow_link_controls: true,
            audio_enabled: true,
            ..WorldPolicy::default()
        },
    ];

    for silent in overrides {
        let mut desk = Desk::new(built_in(), &[(DISPLAY, 1.0)]);
        let _ = desk.picture_on(1, DISPLAY, 1.0, vec![slot.clone()]);

        // Spin halfway, then enable override.
        desk.drive(92, 1.0);
        let _ = desk.tick(FRAME_MS);
        let _ = desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        let mid = desk.picture_on(1, DISPLAY, 1.0, vec![slot.clone()]);

        desk.runner.set_policy(silent);
        desk.request(1, DISPLAY, 1.0, vec![slot.clone()]);
        let snap = desk.runner.latest_snapshot(1);
        assert_eq!(
            snap.map_or(0, |s| s.decorations.len()),
            0,
            "{silent:?} must emit 0 decorations"
        );
        assert!(desk.tick(FRAME_MS).is_empty(), "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");

        // Controls sent while suppressed must not sound or wake (ExclusiveLock
        // refuses at ingress; Reduce motion / screen_effects_off suppress in-module).
        let accepted = desk.runner.push_event(WorldEvent::ControlStateChanged {
            control_id: 90,
            value: -1.0,
        });
        if silent.plane_policy == SandboxPlanePolicy::ExclusiveLock {
            assert!(!accepted, "ExclusiveLock must refuse control events");
        }
        assert!(desk.tick(10_000.0).is_empty(), "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");

        // Resuming normal policy restores rendering and settles cleanly to Idle.
        desk.runner.set_policy(normal_policy());
        let resumed = desk.picture_on(1, DISPLAY, 1.0, vec![slot.clone()]);
        assert!(!resumed.decorations.is_empty(), "{silent:?}");
        let _ = desk.settle(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        // Verify we observed real mid-spin geometry before suppression.
        assert!(!mid.decorations.is_empty());
    }
}

fn mean_rgb(pixels: &[u8], width: usize, x: usize, y: usize, half: usize) -> [f32; 3] {
    let side = half * 2 + 1;
    let mut sum = [0.0f32; 3];
    for dy in 0..side {
        for dx in 0..side {
            let at = ((y + dy - half) * width + (x + dx - half)) * 4;
            for (acc, &ch) in sum.iter_mut().zip(&pixels[at..at + 3]) {
                *acc += f32::from(ch) / (side * side) as f32;
            }
        }
    }
    sum
}

#[test]
fn clockwork_chrome_slot_renders_alike_on_cpu_gles3_and_vulkan() {
    let view = [0.0, 0.0, 640.0, 240.0];
    let controls = [1u64, 2, 3, 4];
    let slot = panel_bar_slot(
        SLOT_BASE,
        0,
        [640.0, 240.0],
        40.0,
        140.0,
        &controls,
        Some(1),
    );
    let mut desk = Desk::new(built_in(), &[(view, 1.0)]);
    let _ = desk.picture_on(1, view, 1.0, vec![slot.clone()]);
    desk.drive(2, 1.0);
    let _ = desk.tick(FRAME_MS);
    let _ = desk.tick(45.0);
    let picture = desk.picture_on(1, view, 1.0, vec![slot.clone()]);
    assert!(!picture.decorations.is_empty());
    verify_geometry_and_budgets(&picture, 1.0, slot.visible_clips.len());

    // Build a scene tree matching the renderer's chrome-slot splicing (bar
    // backdrop + slot group clipped to `bounds` and `anchor`).
    let mut tree = SceneTree::new(SceneId(19));
    let root = NodeId(1);
    let backdrop = NodeId(2);
    tree.upsert_node(SceneNode::new(
        backdrop,
        NodeKind::SdfBox {
            bounds: RectF::new(0.0, 0.0, 640.0, 240.0),
            corners: [seeddesk_scene::CornerSpec::Square; 4],
            fill: seeddesk_scene::BoxFill::Solid(ColorRgba([0.04, 0.08, 0.10, 1.0])),
            border_width: 0.0,
            border_color: ColorRgba::TRANSPARENT,
            shadow: None,
        },
    ))
    .unwrap();

    let slot_root = picture
        .decorations
        .iter()
        .find(|d| d.parent_id.is_none())
        .expect("slot root group")
        .node
        .id;
    let mut root_children = vec![backdrop];
    for (copy, &clip) in slot.visible_clips.iter().enumerate() {
        let offset = (copy as u64) * 10_000;
        for dec in picture.decorations.iter().rev() {
            let mut node = dec.node.clone();
            node.id = NodeId(node.id.0 + offset);
            if let NodeKind::Group { children, .. } = &mut node.kind {
                for child in children.iter_mut() {
                    *child = NodeId(child.0 + offset);
                }
            }
            tree.upsert_node(node).unwrap();
        }
        let wrapper = NodeId(100 + copy as u64);
        tree.upsert_node(SceneNode::new(
            wrapper,
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: Some(ClipShape::Rect(clip)),
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children: vec![NodeId(slot_root.0 + offset)],
            },
        ))
        .unwrap();
        root_children.push(wrapper);
    }
    tree.upsert_node(SceneNode::new(
        root,
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Auto,
            children: root_children,
        },
    ))
    .unwrap();
    tree.set_root(Some(root)).unwrap();

    let mut frames = Vec::new();
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let config = SceneRendererConfig {
            allow_software_vulkan: true,
            pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
            ..SceneRendererConfig::default()
        };
        let mut renderer = SceneRenderer::with_tier(tier, config).unwrap();
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [640, 240])
            .unwrap();

        // Count bright metallic/enamel gear pixels inside the case bounds and
        // trace pixels along the rail anchor.
        let count_lit = |rect: RectF| -> usize {
            let x0 = (rect.x.floor() as usize).min(639);
            let x1 = (rect.x + rect.width).ceil().min(640.0) as usize;
            let y0 = (rect.y.floor() as usize).min(239);
            let y1 = (rect.y + rect.height).ceil().min(240.0) as usize;
            let mut lit = 0usize;
            for y in y0..y1 {
                for x in x0..x1 {
                    let at = (y * 640 + x) * 4;
                    let r = frame.pixels[at];
                    let g = frame.pixels[at + 1];
                    let b = frame.pixels[at + 2];
                    if u16::from(r) + u16::from(g) + u16::from(b) > 220 {
                        lit += 1;
                    }
                }
            }
            lit
        };
        let case_lit = count_lit(slot.bounds);
        let rail_rect = RectF::new(
            slot.anchor[0],
            slot.anchor[1],
            slot.anchor[2],
            slot.anchor[3],
        );
        let rail_lit = count_lit(rail_rect);
        assert!(
            case_lit > 200,
            "{tier:?}: expected bright gear pixels in case, found {case_lit}"
        );
        assert!(
            rail_lit > 40,
            "{tier:?}: expected bright trace pixels in rail anchor, found {rail_lit}"
        );

        // Backdrop above the bar stays dark teal-slate.
        let top_bg = mean_rgb(&frame.pixels, 640, 320, 40, 2);
        assert!(top_bg[0] < 30.0 && top_bg[1] < 40.0, "{tier:?}: {top_bg:?}");

        frames.push((tier, frame.pixels));
    }

    let (_, reference) = &frames[0];
    for (tier, pixels) in &frames[1..] {
        let diff: u64 = reference
            .iter()
            .zip(pixels)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        let mean = diff as f64 / reference.len() as f64;
        assert!(
            mean < 2.0,
            "{tier:?} differs from CPU reference by {mean} per channel"
        );
    }
}

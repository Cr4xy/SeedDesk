//! Integration tests for the six transition-deformer + drag-wobble world modules
//! (`conversation-pit`, `kintsugi`, `kohaku`, `paper`, `sci-fi`, `vitrail`).
//!
//! Covers BuiltInTheme & ExternalRepository `STRICT_UNTRUSTED` parity, every
//! declared `WindowLatticeMode`, `lattice_target()` button aiming, spring
//! drag wobble & settle-to-Flat+Idle, 64-window + 4-display + `5120x1440`
//! ultrawide fuel headroom, and preservation of Vitrail's 21 3D ornaments.

use seeddesk_appearance::appearance::theme::bundle::WASM_PAGE_BYTES;
use seeddesk_appearance::appearance::theme::{
    named, AssetDecodeBudgets, WasmOriginPolicy, WasmTrustContext,
};
use seeddesk_scene::RectF;
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    AnonymizedWindowRect, DecorationLayer, EvaluatedWindowLattice, EventModes, HostProtectedZones,
    SandboxPlanePolicy, ThemeSandboxConfig, ThemeSandboxFactory, WindowLatticeMode,
    WindowLatticeOutcome, WindowLatticeRequest, WorldEvent, WorldPolicy, WorldRenderRequest,
    WorldVmFactory, WorldVmRunner, WorldWakeState, MAX_WINDOW_LATTICE_FUEL,
};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::RenderTier;

const ALL_SIX: [&str; 6] = [
    "conversation-pit",
    "kintsugi",
    "kohaku",
    "paper",
    "sci-fi",
    "vitrail",
];

const WOBBLE_THEMES: [(&str, f32); 5] = [
    ("conversation-pit", 44.0),
    ("kintsugi", 24.0),
    ("kohaku", 12.0),
    ("paper", 18.0),
    ("vitrail", 26.0),
];

const NORMAL_A11Y: AccessibilityOverrides = AccessibilityOverrides {
    high_contrast: false,
    reduce_motion: false,
    screen_effects_off: false,
};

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

fn active_policy() -> WorldPolicy {
    WorldPolicy {
        accessibility: NORMAL_A11Y,
        plane_policy: SandboxPlanePolicy::Normal,
        allow_window_geometry: true,
        allow_window_deform: true,
        pointer_withheld: false,
        host_card_shown: false,
        ..WorldPolicy::default()
    }
}

fn built_in_factory(name: &str) -> WorldVmFactory {
    let prepared = prepare_shipped_bundle(name, &worker(), &mut cpu())
        .unwrap_or_else(|err| panic!("{name} built-in prepare failed: {err:#}"));
    assert!(
        prepared.module.is_none(),
        "{name} must run as a session-wide world module"
    );
    let factory = prepared
        .world_module
        .unwrap_or_else(|| panic!("{name} must carry a world module"));
    assert!(
        factory.bends_windows(),
        "{name} must export eval_window_lattice"
    );
    factory
}

fn external_strict_factory(name: &str) -> WorldVmFactory {
    let compiled =
        shipped_theme_wasm(name).unwrap_or_else(|| panic!("{name} must ship compiled Rust WASM"));
    let mut theme = named(name).unwrap();
    let wasm = theme
        .bundle
        .as_mut()
        .and_then(|bundle| bundle.wasm.as_mut())
        .unwrap_or_else(|| panic!("{name} must declare bundle.wasm"));
    wasm.sha256 = compiled.sha256.to_owned();
    wasm.origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "wasm-src/lib.rs".to_owned(),
        toolchain_pin: "rust-pinned".to_owned(),
        source_sha256: "0".repeat(64),
    };
    let trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(compiled.sha256),
        sighted: true,
    };
    let source = shipped_bundle_source(name).unwrap();
    let prepared = ThemeBundleLoader::prepare(theme, trust, &source, &worker(), &mut cpu())
        .unwrap_or_else(|err| panic!("{name} external STRICT_UNTRUSTED prepare failed: {err:#}"));
    assert_eq!(prepared.trust, trust);
    let factory = prepared
        .world_module
        .unwrap_or_else(|| panic!("{name} external world module missing"));
    assert!(
        factory.bends_windows(),
        "{name} external module must export eval_window_lattice"
    );
    factory
}

fn fast_world_factory(name: &str) -> WorldVmFactory {
    let compiled =
        shipped_theme_wasm(name).unwrap_or_else(|| panic!("{name} must ship compiled Rust WASM"));
    let theme = named(name).unwrap();
    let bundle = theme.bundle.as_ref().expect("bundle declared");
    let wasm = bundle.wasm.as_ref().expect("bundle.wasm declared");
    let allowed_layers = wasm
        .allowed_layers
        .iter()
        .map(|layer| match layer {
            WasmDecorationLayer::Background => DecorationLayer::Background,
            WasmDecorationLayer::WindowChromeDecoration => DecorationLayer::WindowChromeDecoration,
            WasmDecorationLayer::AmbientForeground => DecorationLayer::AmbientForeground,
        })
        .collect();
    let allowed_resource_ids = bundle
        .assets
        .iter()
        .map(|asset| derive_bundle_resource_id(name, &asset.id))
        .collect();
    let config = ThemeSandboxConfig {
        max_fuel_per_frame: wasm.max_fuel_per_frame,
        max_memory_bytes: wasm.max_memory_bytes as usize,
        allowed_layers,
        allowed_resource_ids,
        ..ThemeSandboxConfig::default()
    };
    let sandbox = ThemeSandboxFactory::new(compiled.bytes, config)
        .unwrap_or_else(|err| panic!("{name} sandbox factory failed: {err:#}"));
    let factory = WorldVmFactory::new(&sandbox, EventModes::default())
        .unwrap()
        .unwrap_or_else(|| panic!("{name} must export world_step and world_render_output"));
    assert!(
        factory.bends_windows(),
        "{name} must export eval_window_lattice"
    );
    factory
}

fn spawn_world(factory: WorldVmFactory) -> WorldVmRunner {
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(active_policy());
    runner.install(Some(factory));
    runner.advance(1_000.0);
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    runner
}

fn lattice_req(
    window_id_hash: u32,
    mode: WindowLatticeMode,
    progress: f32,
    toward: Option<[f32; 2]>,
) -> WindowLatticeRequest {
    WindowLatticeRequest {
        window_id_hash,
        mode,
        progress,
        width: 800.0,
        height: 600.0,
        cols: 9,
        rows: 9,
        toward,
    }
}

fn max_displacement(lattice: &EvaluatedWindowLattice) -> f32 {
    lattice
        .offsets
        .iter()
        .map(|[dx, dy]| dx.hypot(*dy))
        .fold(0.0_f32, f32::max)
}

fn mean_dx(lattice: &EvaluatedWindowLattice) -> f32 {
    let sum: f32 = lattice.offsets.iter().map(|[dx, _]| *dx).sum();
    sum / lattice.offsets.len().max(1) as f32
}

fn point_offset(lattice: &EvaluatedWindowLattice, col: u32, row: u32) -> [f32; 2] {
    lattice.offsets[(row * lattice.cols + col) as usize]
}

#[test]
fn all_six_deform_themes_compile_and_load_under_builtin_and_external_strict_untrusted() {
    let probe_modes: [(&str, WindowLatticeMode, f32); 6] = [
        ("conversation-pit", WindowLatticeMode::Open, 0.5),
        ("kintsugi", WindowLatticeMode::Close, 0.5),
        ("kohaku", WindowLatticeMode::Open, 0.5),
        ("paper", WindowLatticeMode::Minimise, 0.75),
        ("sci-fi", WindowLatticeMode::Open, 0.35),
        ("vitrail", WindowLatticeMode::Open, 0.15),
    ];

    for (name, mode, progress) in probe_modes {
        let compiled =
            shipped_theme_wasm(name).unwrap_or_else(|| panic!("{name} must ship compiled WASM"));
        let interface =
            read_interface(compiled.bytes).unwrap_or_else(|| panic!("{name}: invalid WASM"));

        assert!(
            interface
                .imports
                .iter()
                .all(|(module, _)| module == HOST_MODULE),
            "{name}: unexpected imports {:?}",
            interface.imports
        );
        for required_export in ["world_step", "world_render_output", "eval_window_lattice"] {
            assert!(
                interface.exports.iter().any(|e| e == required_export),
                "{name}: missing export {required_export:?} in {:?}",
                interface.exports
            );
        }

        let declared = named(name)
            .unwrap()
            .bundle
            .unwrap()
            .wasm
            .expect("bundle.wasm declared");
        let strict_wasm_cap = AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes;
        assert!(
            (compiled.bytes.len() as u64) <= strict_wasm_cap && compiled.bytes.len() <= 128 * 1024,
            "{name}.wasm is {} bytes (exceeds compact budget / STRICT_UNTRUSTED {strict_wasm_cap})",
            compiled.bytes.len()
        );
        let initial_memory_bytes = interface.memory_pages * WASM_PAGE_BYTES as usize;
        assert!(
            initial_memory_bytes <= declared.max_memory_bytes as usize,
            "{name}: initial memory {initial_memory_bytes} exceeds declared {}",
            declared.max_memory_bytes
        );
        println!(
            "{name}.wasm: {} bytes, {} pages ({initial_memory_bytes} B / {} B declared)",
            compiled.bytes.len(),
            interface.memory_pages,
            declared.max_memory_bytes
        );
        if name == "vitrail" {
            assert!(
                interface.memory_pages <= 4,
                "vitrail memory_pages ({}) must stay <= 4",
                interface.memory_pages
            );
        }

        let bi_runner = spawn_world(built_in_factory(name));
        let ext_runner = spawn_world(external_strict_factory(name));
        let req = lattice_req(11, mode, progress, Some([240.0, 480.0]));

        let bi = match bi_runner.eval_window_lattice(req) {
            WindowLatticeOutcome::Evaluated(eval) => eval,
            other => panic!("{name} built-in expected Evaluated, got {other:?}"),
        };
        let ext = match ext_runner.eval_window_lattice(req) {
            WindowLatticeOutcome::Evaluated(eval) => eval,
            other => panic!("{name} external expected Evaluated, got {other:?}"),
        };
        assert_eq!(bi_runner.quarantine_reason(), None);
        assert_eq!(ext_runner.quarantine_reason(), None);
        assert_eq!(
            bi.offsets, ext.offsets,
            "{name}: built-in/external offsets must match"
        );
        assert_eq!(
            bi.shade, ext.shade,
            "{name}: built-in/external shades must match"
        );
        assert_eq!(
            bi.smooth, ext.smooth,
            "{name}: built-in/external smooth flag must match"
        );
        assert!(
            max_displacement(&bi) > 1.0,
            "{name}: expected visible mid-transition bend"
        );
        assert!(
            bi.fuel_used <= MAX_WINDOW_LATTICE_FUEL && bi.fuel_used <= declared.max_fuel_per_frame,
            "{name}: lattice fuel {} exceeded bounds",
            bi.fuel_used
        );
    }
}

#[test]
fn every_declared_transition_mode_bends_mid_progress_and_stands_flat_at_rest_and_endpoints() {
    struct ModeExpectation {
        mode: WindowLatticeMode,
        smooth: bool,
        shaded: bool,
        negative_shade: bool,
        mid_progress: f32,
        flat_endpoints: &'static [f32],
    }

    let cases: [(&str, &[ModeExpectation], &[WindowLatticeMode]); 6] = [
        (
            "conversation-pit",
            &[
                ModeExpectation {
                    mode: WindowLatticeMode::Open,
                    smooth: true,
                    shaded: false,
                    negative_shade: false,
                    mid_progress: 0.25,
                    flat_endpoints: &[1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Close,
                    smooth: true,
                    shaded: false,
                    negative_shade: false,
                    mid_progress: 0.5,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Minimise,
                    smooth: true,
                    shaded: false,
                    negative_shade: false,
                    mid_progress: 0.65,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Unminimise,
                    smooth: true,
                    shaded: false,
                    negative_shade: false,
                    mid_progress: 0.25,
                    flat_endpoints: &[1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Maximise,
                    smooth: true,
                    shaded: false,
                    negative_shade: false,
                    mid_progress: 0.22,
                    flat_endpoints: &[0.0, 1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Unmaximise,
                    smooth: true,
                    shaded: false,
                    negative_shade: false,
                    mid_progress: 0.21,
                    flat_endpoints: &[0.0, 1.0],
                },
            ],
            &[WindowLatticeMode::Drag, WindowLatticeMode::Resize],
        ),
        (
            "kintsugi",
            &[
                ModeExpectation {
                    mode: WindowLatticeMode::Close,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.15,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Minimise,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.5,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Unminimise,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.5,
                    flat_endpoints: &[1.0],
                },
            ],
            &[
                WindowLatticeMode::Open,
                WindowLatticeMode::Maximise,
                WindowLatticeMode::Unmaximise,
                WindowLatticeMode::Drag,
                WindowLatticeMode::Resize,
            ],
        ),
        (
            "kohaku",
            &[
                ModeExpectation {
                    mode: WindowLatticeMode::Open,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.4,
                    flat_endpoints: &[1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Close,
                    smooth: true,
                    shaded: false,
                    negative_shade: false,
                    mid_progress: 0.5,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Minimise,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.5,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Unminimise,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.5,
                    flat_endpoints: &[1.0],
                },
            ],
            &[
                WindowLatticeMode::Maximise,
                WindowLatticeMode::Unmaximise,
                WindowLatticeMode::Drag,
                WindowLatticeMode::Resize,
            ],
        ),
        (
            "paper",
            &[
                ModeExpectation {
                    mode: WindowLatticeMode::Open,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.4,
                    flat_endpoints: &[1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Minimise,
                    smooth: false,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.5,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Unminimise,
                    smooth: false,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.4,
                    flat_endpoints: &[1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Maximise,
                    smooth: false,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.25,
                    flat_endpoints: &[0.0, 1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Unmaximise,
                    smooth: false,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.25,
                    flat_endpoints: &[0.0, 1.0],
                },
            ],
            &[
                WindowLatticeMode::Close,
                WindowLatticeMode::Drag,
                WindowLatticeMode::Resize,
            ],
        ),
        (
            "sci-fi",
            &[
                ModeExpectation {
                    mode: WindowLatticeMode::Open,
                    smooth: true,
                    shaded: true,
                    negative_shade: true,
                    mid_progress: 0.35,
                    flat_endpoints: &[1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Close,
                    smooth: true,
                    shaded: true,
                    negative_shade: true,
                    mid_progress: 0.5,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Minimise,
                    smooth: true,
                    shaded: false,
                    negative_shade: false,
                    mid_progress: 0.65,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Unminimise,
                    smooth: true,
                    shaded: false,
                    negative_shade: false,
                    mid_progress: 0.35,
                    flat_endpoints: &[1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Maximise,
                    smooth: true,
                    shaded: true,
                    negative_shade: true,
                    mid_progress: 0.32,
                    flat_endpoints: &[0.0, 1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Unmaximise,
                    smooth: true,
                    shaded: true,
                    negative_shade: true,
                    mid_progress: 0.30,
                    flat_endpoints: &[0.0, 1.0],
                },
            ],
            &[WindowLatticeMode::Drag, WindowLatticeMode::Resize],
        ),
        (
            "vitrail",
            &[
                ModeExpectation {
                    mode: WindowLatticeMode::Open,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.15,
                    flat_endpoints: &[1.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Close,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.5,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Minimise,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.5,
                    flat_endpoints: &[0.0],
                },
                ModeExpectation {
                    mode: WindowLatticeMode::Unminimise,
                    smooth: true,
                    shaded: true,
                    negative_shade: false,
                    mid_progress: 0.15,
                    flat_endpoints: &[1.0],
                },
            ],
            &[
                WindowLatticeMode::Maximise,
                WindowLatticeMode::Unmaximise,
                WindowLatticeMode::Drag,
                WindowLatticeMode::Resize,
            ],
        ),
    ];

    for (name, active_modes, flat_modes) in cases {
        let runner = spawn_world(fast_world_factory(name));
        let declared_fuel = named(name)
            .unwrap()
            .bundle
            .unwrap()
            .wasm
            .unwrap()
            .max_fuel_per_frame;

        for spec in active_modes {
            let outcome =
                runner.eval_window_lattice(lattice_req(7, spec.mode, spec.mid_progress, None));
            let eval = match outcome {
                WindowLatticeOutcome::Evaluated(eval) => eval,
                other => panic!(
                    "{name} {:?} at progress {} expected Evaluated, got {other:?}",
                    spec.mode, spec.mid_progress
                ),
            };
            assert_eq!(eval.smooth, spec.smooth, "{name} {:?} smooth", spec.mode);
            assert!(
                max_displacement(&eval) > 1.0,
                "{name} {:?} at {} should visibly bend (max={})",
                spec.mode,
                spec.mid_progress,
                max_displacement(&eval)
            );
            assert!(
                eval.fuel_used > 0
                    && eval.fuel_used <= MAX_WINDOW_LATTICE_FUEL
                    && eval.fuel_used <= declared_fuel * 3 / 4,
                "{name} {:?} lattice fuel {} exceeds headroom (cap={}, 75% frame={})",
                spec.mode,
                eval.fuel_used,
                MAX_WINDOW_LATTICE_FUEL,
                declared_fuel * 3 / 4
            );
            if spec.shaded {
                assert_eq!(
                    eval.shade.len(),
                    81,
                    "{name} {:?} expected shaded lattice",
                    spec.mode
                );
                if spec.negative_shade {
                    assert!(
                        eval.shade.iter().any(|&s| s < -0.005),
                        "{name} {:?} expected negative (white-glow) shade, got {:?}",
                        spec.mode,
                        &eval.shade[..5]
                    );
                } else {
                    assert!(
                        eval.shade.iter().any(|&s| s > 0.005),
                        "{name} {:?} expected positive (darkening) shade",
                        spec.mode
                    );
                }
            } else {
                assert!(
                    eval.shade.is_empty(),
                    "{name} {:?} expected unshaded lattice",
                    spec.mode
                );
            }

            for &endpoint in spec.flat_endpoints {
                let at_end = runner.eval_window_lattice(lattice_req(7, spec.mode, endpoint, None));
                match at_end {
                    WindowLatticeOutcome::Declined { .. } => {}
                    WindowLatticeOutcome::Evaluated(eval) => assert!(
                        max_displacement(&eval) < 1e-4 && eval.shade.iter().all(|s| s.abs() < 1e-4),
                        "{name} {:?} at endpoint {endpoint} must be flat (max={})",
                        spec.mode,
                        max_displacement(&eval)
                    ),
                    WindowLatticeOutcome::Busy => panic!("{name} unexpected Busy"),
                }
            }
        }

        for &flat_mode in flat_modes {
            let outcome = runner.eval_window_lattice(lattice_req(7, flat_mode, 0.5, None));
            assert!(
                outcome.is_declined(),
                "{name} {:?} at rest must decline/flat, got {outcome:?}",
                flat_mode
            );
        }
        assert_eq!(runner.quarantine_reason(), None, "{name}");
    }
}

#[test]
fn lattice_target_shifts_genie_paper_plane_and_lancet_funnel_toward_button() {
    // 1. Genie (kintsugi) & LancetFunnel (vitrail): horizontal button shifts mean dx toward target.
    for (name, min_p, unmin_p) in [("kintsugi", 0.55, 0.45), ("vitrail", 0.55, 0.15)] {
        let runner = spawn_world(fast_world_factory(name));
        for (mode, p) in [
            (WindowLatticeMode::Minimise, min_p),
            (WindowLatticeMode::Unminimise, unmin_p),
        ] {
            let left = runner
                .eval_window_lattice(lattice_req(19, mode, p, Some([-420.0, 520.0])))
                .into_evaluated()
                .unwrap_or_else(|| panic!("{name} {mode:?} left target"));
            let right = runner
                .eval_window_lattice(lattice_req(19, mode, p, Some([420.0, 520.0])))
                .into_evaluated()
                .unwrap_or_else(|| panic!("{name} {mode:?} right target"));
            let fallback = runner
                .eval_window_lattice(lattice_req(19, mode, p, None))
                .into_evaluated()
                .unwrap_or_else(|| panic!("{name} {mode:?} fallback target"));

            let dx_left = mean_dx(&left);
            let dx_right = mean_dx(&right);
            let dx_none = mean_dx(&fallback);
            assert!(
                dx_left < -20.0 && dx_right > 20.0 && dx_none.abs() < 1.0,
                "{name} {mode:?}: expected target-directed shift (left={dx_left:.2}, none={dx_none:.2}, right={dx_right:.2})"
            );
        }
    }

    // 2. PaperPlane (paper): during the flight half (away > 0.45), toward aims the dart's heading.
    let paper = spawn_world(fast_world_factory("paper"));
    for (mode, p) in [
        (WindowLatticeMode::Minimise, 0.85),
        (WindowLatticeMode::Unminimise, 0.15),
    ] {
        let left = paper
            .eval_window_lattice(lattice_req(23, mode, p, Some([-420.0, 520.0])))
            .into_evaluated()
            .expect("paper plane left");
        let right = paper
            .eval_window_lattice(lattice_req(23, mode, p, Some([420.0, 520.0])))
            .into_evaluated()
            .expect("paper plane right");
        let fallback = paper
            .eval_window_lattice(lattice_req(23, mode, p, None))
            .into_evaluated()
            .expect("paper plane fallback");

        // Top-middle nose (col 4, row 0) rotates in opposite horizontal directions for left vs right.
        let nose_left = point_offset(&left, 4, 0)[0];
        let nose_right = point_offset(&right, 4, 0)[0];
        assert!(
            nose_left * nose_right < 0.0 && (nose_left - nose_right).abs() > 30.0,
            "paper {mode:?}: nose must aim opposite sides for left vs right target ({nose_left:.2} vs {nose_right:.2})"
        );
        assert_ne!(
            left.offsets, fallback.offsets,
            "paper {mode:?}: explicit target must differ from fallback"
        );
    }
}

#[test]
fn drag_wobble_trails_behind_grip_and_settles_cleanly_to_flat_and_idle() {
    let win_id: u64 = 42;
    let win_hash: u32 = 42;
    let base_rect = [100.0, 100.0, 800.0, 600.0];

    for (name, reach) in WOBBLE_THEMES {
        let runner = spawn_world(fast_world_factory(name));
        let mut now = 1_000.0;

        // Seed initial window at rest.
        runner.set_window_rects(&[AnonymizedWindowRect {
            id: win_id,
            rect: base_rect,
            focused: true,
        }]);
        now += 16.0;
        runner.advance(now);
        runner.wait_idle();

        if name != "vitrail" {
            assert_eq!(
                runner.wake_state(now),
                WorldWakeState::Idle,
                "{name} must rest idle before any drag"
            );
        }
        assert!(
            runner
                .eval_window_lattice(lattice_req(win_hash, WindowLatticeMode::Drag, 0.0, None))
                .is_declined(),
            "{name} must be flat before any drag"
        );

        // Moved with no button held, as from the keyboard, it neither bends nor wakes the
        // world, there and back.
        for rect in [[140.0, 100.0, 800.0, 600.0], base_rect] {
            now += 16.0;
            runner.push_event(WorldEvent::WindowMoved {
                window_id: win_id,
                rect,
                velocity: [2400.0, 0.0],
                timestamp_ms: now,
            });
            runner.set_window_rects(&[AnonymizedWindowRect {
                id: win_id,
                rect,
                focused: true,
            }]);
            runner.advance(now);
            runner.wait_idle();
            assert!(
                runner
                    .eval_window_lattice(lattice_req(win_hash, WindowLatticeMode::Drag, 0.5, None))
                    .is_declined(),
                "{name} must not wobble a window no hand drags"
            );
            if name != "vitrail" {
                assert_eq!(
                    runner.wake_state(now),
                    WorldWakeState::Idle,
                    "{name} must not wake for a window no hand drags"
                );
            }
        }

        // Grab near top-left corner and send two coalesced same-timestamp WindowMoved events.
        now += 16.0;
        runner.push_event(WorldEvent::PointerMoved {
            pos: [120.0, 115.0],
            vel: [0.0, 0.0],
            timestamp_ms: now,
        });
        runner.push_event(WorldEvent::PointerButton {
            button: 1,
            pressed: true,
            pos: [120.0, 115.0],
            timestamp_ms: now,
        });
        let mid_rect = [125.0, 105.0, 800.0, 600.0];
        let dragged_rect = [150.0, 110.0, 800.0, 600.0];
        runner.push_event(WorldEvent::WindowMoved {
            window_id: win_id,
            rect: mid_rect,
            velocity: [1500.0, 300.0],
            timestamp_ms: now,
        });
        runner.push_event(WorldEvent::WindowMoved {
            window_id: win_id,
            rect: dragged_rect,
            velocity: [1500.0, 300.0],
            timestamp_ms: now,
        });
        runner.set_window_rects(&[AnonymizedWindowRect {
            id: win_id,
            rect: dragged_rect,
            focused: true,
        }]);
        runner.advance(now);
        runner.wait_idle();

        assert_eq!(
            runner.wake_state(now),
            WorldWakeState::Immediate,
            "{name} must wake immediately while wobbling"
        );

        let dragging = runner
            .eval_window_lattice(lattice_req(win_hash, WindowLatticeMode::Drag, 0.6, None))
            .into_evaluated()
            .unwrap_or_else(|| panic!("{name} must bend during drag"));
        assert!(dragging.smooth, "{name} drag wobble must be smooth");
        assert!(dragging.shade.is_empty(), "{name} drag wobble is unshaded");
        assert!(
            dragging.fuel_used <= MAX_WINDOW_LATTICE_FUEL,
            "{name} drag lattice fuel {}",
            dragging.fuel_used
        );

        // Held top-left lags strictly less than far bottom-right, and all points respect reach.
        let near_corner = point_offset(&dragging, 0, 0);
        let far_corner = point_offset(&dragging, 8, 8);
        let near_mag = near_corner[0].hypot(near_corner[1]);
        let far_mag = far_corner[0].hypot(far_corner[1]);
        assert!(
            far_mag > 3.0 && near_mag < far_mag * 0.25,
            "{name}: far corner ({far_mag:.2}) must trail much more than held grip ({near_mag:.2})"
        );
        assert!(
            dragging
                .offsets
                .iter()
                .all(|[dx, dy]| dx.abs() <= reach + 0.01 && dy.abs() <= reach + 0.01),
            "{name}: wobble offset exceeded reach {reach}"
        );

        // Zero/unchanged dt step must remain stable without NaN or quarantine.
        runner.advance(now);
        runner.wait_idle();
        assert_eq!(runner.quarantine_reason(), None, "{name} dt == 0 safety");

        // Release pointer and step the post-release settle tail (progress == 0.0) at 144 Hz.
        now += 7.0;
        runner.push_event(WorldEvent::PointerButton {
            button: 1,
            pressed: false,
            pos: [170.0, 125.0],
            timestamp_ms: now,
        });
        runner.advance(now);
        runner.wait_idle();

        let early_tail = runner
            .eval_window_lattice(lattice_req(win_hash, WindowLatticeMode::Drag, 0.0, None))
            .into_evaluated()
            .unwrap_or_else(|| panic!("{name} must still bend right after release"));
        assert!(max_displacement(&early_tail) > 0.5, "{name} settle tail");

        // Advance at 144 Hz until settled (must settle well inside host's 2500 ms window).
        let release_ms = now;
        let frame_ms = 1_000.0 / 144.0;
        let mut settled_flat = false;
        while now - release_ms < 2_500.0 {
            now += frame_ms;
            runner.advance(now);
            runner.wait_idle();
            if runner
                .eval_window_lattice(lattice_req(win_hash, WindowLatticeMode::Drag, 0.0, None))
                .is_declined()
            {
                settled_flat = true;
                break;
            }
        }
        assert!(
            settled_flat,
            "{name} drag wobble did not settle to Flat within 2500 ms"
        );
        if name == "vitrail" {
            // Vitrail preserves its continuous ambient ornament cadence after drag settles.
            assert_eq!(
                runner.wake_state(now),
                WorldWakeState::Immediate,
                "vitrail must retain its ambient ornament wake cadence"
            );
            runner.request_output_render(
                1,
                WorldRenderRequest {
                    viewport: RectF::new(0.0, 0.0, 1920.0, 1080.0),
                    scale_factor: 1.0,
                    protected: HostProtectedZones::default(),
                },
            );
            runner.wait_idle();
            let snap = runner.latest_snapshot(1).expect("vitrail snapshot");
            assert_eq!(
                snap.decorations.len(),
                21,
                "vitrail must preserve all 21 3D ornaments alongside eval_window_lattice"
            );
        } else {
            assert_eq!(
                runner.wake_state(now),
                WorldWakeState::Idle,
                "{name} must settle cleanly to Idle once wobble finishes"
            );
        }

        // Resize must clear wobble rather than treating resize as a drag pull.
        now += 16.0;
        runner.push_event(WorldEvent::PointerButton {
            button: 1,
            pressed: true,
            pos: [400.0, 120.0],
            timestamp_ms: now,
        });
        let moved_again = [190.0, 110.0, 800.0, 600.0];
        runner.push_event(WorldEvent::WindowMoved {
            window_id: win_id,
            rect: moved_again,
            velocity: [2400.0, 0.0],
            timestamp_ms: now,
        });
        runner.set_window_rects(&[AnonymizedWindowRect {
            id: win_id,
            rect: moved_again,
            focused: true,
        }]);
        runner.advance(now);
        runner.wait_idle();
        assert!(runner
            .eval_window_lattice(lattice_req(win_hash, WindowLatticeMode::Drag, 0.5, None))
            .into_evaluated()
            .is_some());

        now += 16.0;
        let resized = [190.0, 110.0, 960.0, 720.0];
        runner.push_event(WorldEvent::WindowMoved {
            window_id: win_id,
            rect: resized,
            velocity: [0.0, 0.0],
            timestamp_ms: now,
        });
        runner.set_window_rects(&[AnonymizedWindowRect {
            id: win_id,
            rect: resized,
            focused: true,
        }]);
        runner.advance(now);
        runner.wait_idle();
        assert!(
            runner
                .eval_window_lattice(lattice_req(win_hash, WindowLatticeMode::Drag, 0.5, None))
                .is_declined(),
            "{name}: resizing window must clear active drag wobble"
        );

        // Pointer withheld: host blocks live Drag bends and module stays unquarantined.
        let mut withheld_policy = active_policy();
        withheld_policy.pointer_withheld = true;
        runner.set_policy(withheld_policy);
        now += 16.0;
        runner.push_event(WorldEvent::WindowMoved {
            window_id: win_id,
            rect: [240.0, 110.0, 960.0, 720.0],
            velocity: [2400.0, 0.0],
            timestamp_ms: now,
        });
        runner.advance(now);
        runner.wait_idle();
        assert!(
            runner
                .eval_window_lattice(lattice_req(win_hash, WindowLatticeMode::Drag, 0.5, None))
                .is_declined(),
            "{name}: withheld pointer must block live drag bend"
        );
        assert_eq!(runner.quarantine_reason(), None, "{name}");

        // Reduce motion: module must not poison wake preference solely for reduce_motion.
        let mut rm_policy = active_policy();
        rm_policy.accessibility.reduce_motion = true;
        runner.set_policy(rm_policy);
        now += 16.0;
        runner.advance(now);
        runner.wait_idle();
        assert!(
            runner
                .eval_window_lattice(lattice_req(win_hash, WindowLatticeMode::Open, 0.5, None))
                .is_declined(),
            "{name}: reduce_motion must disable window bending"
        );
        assert_eq!(runner.wake_state(now), WorldWakeState::Idle, "{name}");
        runner.set_policy(active_policy());
        if name == "vitrail" {
            assert_eq!(
                runner.wake_state(now + 16.0),
                WorldWakeState::Immediate,
                "vitrail must resume Immediate wake immediately when reduce_motion clears"
            );
        }
    }

    // Sci-Fi swings no dragged window: moving a window leaves it Idle and Flat.
    let scifi = spawn_world(fast_world_factory("sci-fi"));
    scifi.push_event(WorldEvent::WindowMoved {
        window_id: win_id,
        rect: [200.0, 140.0, 800.0, 600.0],
        velocity: [2400.0, 0.0],
        timestamp_ms: 1_016.0,
    });
    scifi.advance(1_016.0);
    scifi.wait_idle();
    assert_eq!(scifi.wake_state(1_016.0), WorldWakeState::Idle);
    assert!(scifi
        .eval_window_lattice(lattice_req(win_hash, WindowLatticeMode::Drag, 0.8, None))
        .is_declined());
}

#[test]
fn stress_64_maximized_windows_four_displays_and_ultrawide_within_fuel_headroom() {
    let displays: [(u32, RectF, f32); 4] = [
        (1, RectF::new(0.0, 0.0, 5120.0, 1440.0), 1.0),
        (2, RectF::new(5120.0, 0.0, 2560.0, 1440.0), 2.0),
        (3, RectF::new(7680.0, 0.0, 1920.0, 1080.0), 3.0),
        (4, RectF::new(0.0, 1440.0, 640.0, 360.0), 1.0),
    ];

    let max_windows: Vec<AnonymizedWindowRect> = (1..=64u64)
        .map(|id| AnonymizedWindowRect {
            id,
            rect: [0.0, 0.0, 5120.0, 1440.0],
            focused: id == 64,
        })
        .collect();

    for name in ALL_SIX {
        let declared = named(name)
            .unwrap()
            .bundle
            .unwrap()
            .wasm
            .expect("bundle.wasm");
        assert!(
            declared.max_fuel_per_frame <= 2_000_000,
            "{name}: max_fuel_per_frame exceeds 2M cap"
        );
        let fuel_ceiling = declared.max_fuel_per_frame * 3 / 4;

        let runner = spawn_world(fast_world_factory(name));
        let mut now = 1_000.0;

        // Exercise 9+ display layout events (exceeding MAX_CABINETS = 8) without thrashing.
        for output_id in 1..=10u32 {
            let bounds = if (output_id as usize) <= displays.len() {
                let r = displays[output_id as usize - 1].1;
                [r.x, r.y, r.width, r.height]
            } else {
                [output_id as f32 * 1920.0, 0.0, 1920.0, 1080.0]
            };
            runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id,
                bounds,
                scale: 1.0,
            });
        }
        runner.set_window_rects(&max_windows);
        now += 16.0;
        runner.advance(now);
        runner.wait_idle();

        // Simultaneous WindowMoved burst across 12 windows at the same timestamp, the topmost of
        // them dragged by the hand.
        runner.push_event(WorldEvent::PointerButton {
            button: 1,
            pressed: true,
            pos: [2560.0, 12.0],
            timestamp_ms: now,
        });
        now += 16.0;
        let mut moved = max_windows.clone();
        for window in moved.iter_mut().rev().take(12) {
            window.rect = [24.0, 12.0, 5120.0, 1440.0];
            runner.push_event(WorldEvent::WindowMoved {
                window_id: window.id,
                rect: window.rect,
                velocity: [1500.0, 750.0],
                timestamp_ms: now,
            });
        }
        runner.set_window_rects(&moved);
        runner.advance(now);
        runner.wait_idle();
        let burst_step_fuel = runner.step_fuel_used();
        assert!(
            burst_step_fuel <= fuel_ceiling,
            "{name}: burst 64-window world_step fuel {burst_step_fuel} exceeded 75% ceiling {fuel_ceiling}"
        );

        // Next frame steps all active wobbles under 64 maximized windows.
        now += 16.0;
        runner.advance(now);
        runner.wait_idle();
        let active_step_fuel = runner.step_fuel_used();
        assert!(
            active_step_fuel <= fuel_ceiling,
            "{name}: active wobble 64-window world_step fuel {active_step_fuel} exceeded 75% ceiling {fuel_ceiling}"
        );

        // Render all 4 displays (including 5120x1440 ultrawide, 2x/3x HiDPI, and 640x360).
        for &(output_id, viewport, scale_factor) in &displays {
            runner.request_output_render(
                output_id,
                WorldRenderRequest {
                    viewport,
                    scale_factor,
                    protected: HostProtectedZones::default(),
                },
            );
            runner.wait_idle();
            assert_eq!(
                runner.quarantine_reason(),
                None,
                "{name} output {output_id}"
            );
            let snap = runner
                .latest_snapshot(output_id)
                .unwrap_or_else(|| panic!("{name} output {output_id} snapshot missing"));
            assert!(
                snap.fuel_used <= fuel_ceiling,
                "{name} output {output_id}: render fuel {} exceeded 75% ceiling {fuel_ceiling}",
                snap.fuel_used
            );
            assert_eq!(
                snap.stats.stripped_over_budget, 0,
                "{name} output {output_id} stripped_over_budget"
            );
            assert_eq!(
                snap.stats.stripped_disallowed_layer, 0,
                "{name} output {output_id} stripped_disallowed_layer"
            );
            if name == "vitrail" {
                assert_eq!(
                    snap.decorations.len(),
                    21,
                    "vitrail must emit all 21 ornaments on output {output_id} ({viewport:?})"
                );
            } else {
                assert!(
                    snap.decorations.is_empty(),
                    "{name} lattice-only module should emit zero decorations"
                );
            }
        }

        // Evaluate ultrawide 5120x1440 lattice bend within MAX_WINDOW_LATTICE_FUEL.
        let wide_req = WindowLatticeRequest {
            window_id_hash: 1,
            mode: if name == "kintsugi" {
                WindowLatticeMode::Close
            } else {
                WindowLatticeMode::Open
            },
            progress: 0.15,
            width: 5120.0,
            height: 1440.0,
            cols: 9,
            rows: 9,
            toward: None,
        };
        let eval = runner
            .eval_window_lattice(wide_req)
            .into_evaluated()
            .unwrap_or_else(|| panic!("{name} ultrawide lattice failed"));
        println!(
            "{name} stress (64 max wins + 4 displays + 5120x1440): burst_step={burst_step_fuel}, active_step={active_step_fuel}, wide_lattice={}, ceiling={fuel_ceiling}/{}",
            eval.fuel_used,
            declared.max_fuel_per_frame
        );
        assert!(
            eval.fuel_used <= MAX_WINDOW_LATTICE_FUEL && eval.fuel_used <= fuel_ceiling,
            "{name} ultrawide lattice fuel {} exceeds headroom",
            eval.fuel_used
        );
        assert_eq!(runner.quarantine_reason(), None, "{name}");
    }
}

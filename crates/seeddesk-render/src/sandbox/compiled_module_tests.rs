//! A theme's module compiled from Rust, against the SDK and the kit, run as the
//! render daemon runs it. The source is `seeddesk-theme-wasm`'s showcase
//! fixture, compiled by the very code that compiles built-in themes' modules.

use std::path::{Path, PathBuf};

use seeddesk_appearance::appearance::theme::bundle::{budgets_for_trust, WASM_PAGE_BYTES};
use seeddesk_appearance::appearance::theme::WasmTrustContext;
use seeddesk_scene::{
    FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree, TileCacheHint,
    Transform3D, VectorFill,
};
use seeddesk_theme_wasm::{CompiledThemeWasm, ThemeWasmCompiler};

use super::*;
use crate::test_support::{cpu, frame_px};
use crate::vector::budgets::validate_wasm_header;
use crate::RenderedFrame;

const OUTPUT: u32 = 1;
const OUTPUT_SIZE: f32 = 128.0;
const REMEMBERED: u32 = 1;

fn crates() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// The module `source` holds, compiled by the pinned compiler the test runner
/// selected.
fn compiled(name: &str, source: &Path) -> CompiledThemeWasm {
    let rustc = seeddesk_test_seal::rust_toolchain()
        .directory
        .join("bin/rustc");
    let out = std::env::temp_dir().join(name);
    ThemeWasmCompiler::new(rustc)
        .compile(
            source,
            &crates().join("seeddesk-theme-sdk"),
            &crates().join("seeddesk-theme-kit"),
            &out.join(format!("{name}.wasm")),
        )
        .unwrap_or_else(|error| panic!("{error}"))
}

fn showcase() -> CompiledThemeWasm {
    compiled(
        "showcase",
        &crates().join("seeddesk-theme-wasm/showcase/lib.rs"),
    )
}

/// `module`'s world, stepped once at 0 ms.
fn world_of(module: &CompiledThemeWasm) -> WorldVmRunner {
    let sandbox = ThemeSandboxFactory::new(&module.bytes, ThemeSandboxConfig::default()).unwrap();
    let factory = WorldVmFactory::new(&sandbox, EventModes::default())
        .unwrap()
        .expect("a world module");
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(open_policy());
    runner.install(Some(factory));
    runner.advance(0.0);
    runner.wait_idle();
    runner
}

/// A world of nothing but the kit's warps for windows on their way. The
/// window's name says which one bends it.
const WARPS: &str = r#"
#![no_std]
use seeddesk_theme_kit::accordion::{contact_accordion, Accordion, Press};
use seeddesk_theme_kit::cloth::{Cloth, Weave};
use seeddesk_theme_kit::deform_curves::*;
use seeddesk_theme_kit::lattice_curves::{bend, Axis, Bend};
use seeddesk_theme_kit::wobble::{Wobble, WobbleTuning};
use seeddesk_theme_sdk::*;

trap_on_panic!();

static LATTICE: LatticeSlot = LatticeSlot::new();
struct Sheets {
    wobble: Option<Wobble>,
    cloth: Cloth,
}
static SHEETS: WorldCell<Sheets> = WorldCell::new(Sheets {
    wobble: None,
    cloth: Cloth::new([800.0, 600.0]),
});

/// Every event of a moved window pulls both sheets.
fn step() {
    SHEETS.with(|sheets| {
        let wobble = sheets
            .wobble
            .get_or_insert_with(|| Wobble::held_at([800.0, 600.0], [0.5, 0.0]));
        for event in events() {
            if let WorldEvent::WindowMoved { velocity, .. } = event {
                sheets.cloth.hold([0.5, 0.0]);
                wobble.pull(velocity, WobbleTuning::default());
                sheets.cloth.pull(velocity, Weave::default());
            }
        }
        wobble.step(WobbleTuning::default(), dt_ms());
        sheets.cloth.step(Weave::default(), dt_ms());
        if !wobble.settle(0.3) | !sheets.cloth.settle() {
            set_next_wake_ms(0);
        }
    });
}
fn render(_: u32) {}

fn write(request: &WindowLatticeRequest, smooth: bool, warp: impl Fn(f32, f32) -> Bend) -> LatticeAnswer {
    LATTICE.answer(request, |lattice| {
        lattice.set_smooth(smooth);
        bend(lattice, warp);
    })
}

fn bend_window(request: &WindowLatticeRequest) -> LatticeAnswer {
    let size = [request.width, request.height];
    let away = request.progress;
    let toward = lattice_target().unwrap_or([0.0, size[1]]);
    let grid = [request.cols, request.rows];
    match request.window_id_hash {
        0 => write(request, true, funnel(size, toward, away, Funnel::default())),
        1 => write(request, false, panel_fold(size, away, PanelFold { panels: 3, ..PanelFold::default() })),
        2 => {
            let toward = lattice_target().unwrap_or([size[0] * 0.8, -size[1] * 1.2]);
            write(request, false, folded_plane(size, toward, away, FoldedPlane::default()))
        }
        3 => write(request, false, crease_crumple(size, grid, away, Crumple::default())),
        4 => write(request, true, peel(size, away, Peel::default())),
        5 => write(request, true, flip(size, Axis::Across, away, Turn::default())),
        6 => write(request, true, edge_swing(size, Edge::Bottom, away, Turn { angle: 1.2217305, ..Turn::default() })),
        7 => write(request, true, squash_jelly(size, away, Squash::default())),
        8 => write(request, true, radial_ripple(size, away, Waves { waves: 3.0, amplitude: 14.0, shade: 0.4 })),
        9 => write(request, true, swirl_twist(size, away, Swirl::default())),
        10 => write(request, true, pole_flag(size, Edge::Left, away, Waves { waves: 1.5, amplitude: 24.0, shade: 0.4 })),
        11 => write(request, true, pointed_arch(size, away, PointedArch::default())),
        12 => write(request, true, ribbed_dome(size, away, RibbedDome::default())),
        13 => write(request, true, tapered_funnel(size, toward, away, TaperedFunnel::default())),
        14 => {
            let press = Press { edge: Edge::Left, penetration: 80.0 * away, grip: 0.9, contact: 1.0 };
            match contact_accordion(size, press, Accordion::default()) {
                Some(folds) => write(request, false, folds),
                None => LatticeAnswer::FLAT,
            }
        }
        15 => SHEETS
            .with(|sheets| match &sheets.wobble {
                Some(wobble) => write(request, true, wobble.warp()),
                None => LatticeAnswer::FLAT,
            })
            .unwrap_or(LatticeAnswer::FLAT),
        16 => SHEETS
            .with(|sheets| write(request, false, sheets.cloth.warp(Weave::default())))
            .unwrap_or(LatticeAnswer::FLAT),
        _ => LatticeAnswer::FLAT,
    }
}

export_world!(step: step, render: render, bend: bend_window);
"#;

fn open_policy() -> WorldPolicy {
    WorldPolicy {
        pointer_withheld: false,
        allow_window_geometry: true,
        audio_enabled: true,
        allow_window_deform: true,
        ..WorldPolicy::default()
    }
}

/// Steps the world to `now_ms`, unless nothing asks it to, and draws it.
fn draw(runner: &WorldVmRunner, now_ms: f64) -> std::sync::Arc<OutputSnapshot> {
    runner.advance(now_ms);
    runner.request_output_render(
        OUTPUT,
        WorldRenderRequest {
            viewport: RectF::new(0.0, 0.0, OUTPUT_SIZE, OUTPUT_SIZE),
            scale_factor: 1.0,
            protected: HostProtectedZones::default(),
        },
    );
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    runner.latest_snapshot(OUTPUT).expect("a finished picture")
}

fn press(at_ms: f64) -> WorldEvent {
    WorldEvent::PointerButton {
        button: 1,
        pressed: true,
        pos: [96.0, 40.0],
        timestamp_ms: at_ms,
    }
}

/// What the module keeps in its data texture: presses, steps, then the newest
/// window's speed, the star's swell and its turn.
fn remembered(runner: &WorldVmRunner) -> [f32; 5] {
    let texture = runner.data_texture(REMEMBERED).expect("a written texture");
    assert_eq!([texture.width, texture.height], [2, 1]);
    assert_eq!(texture.sanitized_values, 0);
    let [[presses, steps, ..], [speed, swell, turn, _]] = texture.texels[..] else {
        panic!("two texels");
    };
    [presses, steps, speed, swell, turn]
}

fn pictured(snapshot: &OutputSnapshot) -> RenderedFrame {
    let mut tree = SceneTree::new(SceneId(1));
    for decoration in &snapshot.decorations {
        tree.upsert_node(decoration.node.clone()).unwrap();
    }
    let root = NodeId(1);
    tree.upsert_node(SceneNode::new(
        root,
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children: snapshot.decorations.iter().map(|d| d.node.id).collect(),
        },
    ))
    .unwrap();
    tree.set_root(Some(root)).unwrap();
    let side = OUTPUT_SIZE as u32;
    cpu()
        .render_scene(&tree, &FrameEvalContext::default(), [side, side])
        .unwrap()
}

#[test]
fn a_module_compiled_from_rust_runs_draws_chimes_and_bends_in_the_sandbox() {
    seeddesk_test_seal::seal_test!(rust_toolchain);
    let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
        "a compiled theme module",
        std::time::Duration::from_secs(120),
    );
    let module = showcase();
    let budgets = budgets_for_trust(WasmTrustContext::ExternalRepository {
        approved_module: None,
        sighted: false,
    });
    validate_wasm_header(&module.bytes, &budgets).unwrap();

    // It runs in no more memory than it starts with.
    let pages = module.interface.memory_pages;
    assert!(pages <= 4, "{pages}");
    let config = ThemeSandboxConfig {
        max_memory_bytes: pages * WASM_PAGE_BYTES as usize,
        ..ThemeSandboxConfig::default()
    };
    let sandbox = ThemeSandboxFactory::new(&module.bytes, config).unwrap();
    let factory = WorldVmFactory::new(&sandbox, EventModes::default())
        .unwrap()
        .expect("a world module");
    assert!(factory.bends_windows());
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(open_policy());
    runner.install(Some(factory));

    // At rest: one step, a star and a crystal, no sound and no timer.
    let resting = draw(&runner, 0.0);
    let first_step_fuel = runner.step_fuel_used();
    assert_eq!(runner.wake_state(0.0), WorldWakeState::Idle);
    assert!(runner.drain_audio_commands().is_empty());
    assert_eq!(remembered(&runner), [0.0, 1.0, 0.0, 0.0, 0.0]);

    let [star] = resting.vector_paths()[..] else {
        panic!("one path");
    };
    assert_eq!(star.commands.len(), 11);
    assert!(matches!(star.fill, Some(VectorFill::Solid(_))));
    let meshes: Vec<_> = resting
        .decorations
        .iter()
        .filter_map(|decoration| match &decoration.node.kind {
            NodeKind::Mesh3D {
                vertices, indices, ..
            } => Some((vertices.len(), indices.len())),
            _ => None,
        })
        .collect();
    assert!(
        matches!(meshes[..], [(vertices, indices)] if vertices > 0 && indices > 0),
        "{meshes:?}"
    );
    let frame = pictured(&resting);
    let [r, g, b, _] = frame_px(&frame, 64, 32);
    assert!(
        r > 200 && g > 150 && b < 100,
        "the star's gold: {r} {g} {b}"
    );
    let [r, g, b, _] = frame_px(&frame, 64, 88);
    assert!(b > r && b > 40, "the crystal's lit blue: {r} {g} {b}");
    assert_eq!(frame_px(&frame, 4, 4)[..3], [0, 0, 0]);

    // Each kind of event reaches its own arm, and one it ignores none.
    runner.push_event(press(16.0));
    runner.push_event(press(17.0));
    runner.push_event(WorldEvent::WindowMoved {
        window_id: 7,
        rect: [0.0, 0.0, 40.0, 40.0],
        velocity: [30.0, -40.0],
        timestamp_ms: 18.0,
    });
    runner.push_event(WorldEvent::WindowClosed {
        window_id: 7,
        timestamp_ms: 19.0,
    });
    let pressed = draw(&runner, 20.0);
    let voices = runner.drain_audio_commands();
    assert_eq!(voices.len(), 2);
    assert_eq!(voices[0].waveform, SynthWaveform::DampedHarmonic);
    assert_eq!(
        [voices[0].frequency_hz, voices[1].frequency_hz],
        [550.0, 660.0]
    );
    assert_eq!(voices[0].pan, 0.5);
    let [presses, steps, speed, swell, turn] = remembered(&runner);
    assert_eq!([presses, steps, speed], [2.0, 2.0, 50.0]);
    assert!(swell > 0.1 && turn > 0.0, "{swell} {turn}");
    assert_eq!(runner.wake_state(20.0), WorldWakeState::Immediate);

    // What a step left is what the next goes on from, until the world rests.
    let swollen = pictured(&pressed);
    assert_ne!(swollen.pixels, frame.pixels);
    let mut now_ms = 36.0;
    let moving = draw(&runner, now_ms);
    let moving_step_fuel = runner.step_fuel_used();
    while runner.wake_state(now_ms) == WorldWakeState::Immediate {
        now_ms += 16.0;
        assert!(now_ms < 10_000.0, "the spring comes to rest");
        draw(&runner, now_ms);
    }
    let [presses, steps, speed, swell, turned] = remembered(&runner);
    assert_eq!([presses, speed, swell], [2.0, 50.0, 0.0]);
    assert!(steps > 10.0 && turned != turn, "{steps} {turned}");
    assert_eq!(runner.wake_state(now_ms), WorldWakeState::Idle);

    // Asked twice: an export's first call pays for nothing a later one does not.
    let request = WindowLatticeRequest {
        window_id_hash: 7,
        mode: WindowLatticeMode::Open,
        progress: 0.5,
        width: 800.0,
        height: 600.0,
        cols: 9,
        rows: 5,
        toward: None,
    };
    let [first_bent, bent] = [(); 2].map(|()| {
        let answer = runner.eval_window_lattice(request);
        answer.into_evaluated().expect("a bent window")
    });
    assert_eq!((bent.offsets.len(), bent.shade.len()), (45, 0));
    assert!(bent.smooth);
    // A quarter of the way along one swing of 600 * 0.05 * 0.5 pixels.
    let [dx, dy] = bent.offsets[2];
    assert!(dx == 0.0 && (dy - 15.0).abs() < 1.0e-3, "{dx} {dy}");

    let fuel = [
        ("world_step", first_step_fuel, moving_step_fuel, 20_000),
        (
            "world_render_output",
            resting.fuel_used,
            moving.fuel_used,
            100_000,
        ),
        (
            "eval_window_lattice",
            first_bent.fuel_used,
            bent.fuel_used,
            20_000,
        ),
    ];
    println!(
        "compiled module: {} bytes, {pages} pages",
        module.bytes.len()
    );
    for (export, first, again, most) in fuel {
        println!("{export}: {first} fuel at first, then {again}");
        assert!(again > 0 && first < most, "{export}");
    }
}

/// The kit's warps bend a window within the sandbox's fuel, at every pose and toward wherever
/// they are asked, and answer the same twice.
#[test]
fn the_kits_warps_bend_within_their_fuel() {
    seeddesk_test_seal::seal_test!(rust_toolchain);
    let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
        "the kit's warps in the sandbox",
        std::time::Duration::from_secs(120),
    );
    let folder = std::env::temp_dir().join("warps-src");
    std::fs::create_dir_all(&folder).unwrap();
    let source = folder.join("lib.rs");
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt nothing reads it before the compiler started below
    std::fs::write(&source, WARPS).unwrap();
    let module = compiled("warps", &source);
    println!("the kit's warps: {} bytes", module.bytes.len());
    let runner = world_of(&module);

    let quarter = MAX_WINDOW_LATTICE_FUEL / 4;
    let size = [812.0_f32, 604.0];
    let request = |which: usize, away: f32, [cols, rows]: [u32; 2], toward| WindowLatticeRequest {
        window_id_hash: which as u32,
        mode: WindowLatticeMode::Minimise,
        progress: away,
        width: size[0],
        height: size[1],
        cols,
        rows,
        toward,
    };
    let asked = |request: WindowLatticeRequest| {
        let answer = runner.eval_window_lattice(request);
        assert_eq!(runner.quarantine_reason(), None, "{request:?}");
        answer
            .into_evaluated()
            .unwrap_or_else(|| panic!("{request:?} is refused"))
    };
    // The warps a window's transition asks for, by the number `bend_window` answers each to.
    const WARPS_ASKED: usize = 14;
    for which in 0..WARPS_ASKED {
        let first = asked(request(which, 0.5, [9, 9], None)).fuel_used;
        for toward in [None, Some([130.0, 520.0]), Some([-700.0, -90.0])] {
            for away in [0.0, 0.2, 0.45, 0.7, 1.0] {
                let bent = asked(request(which, away, [9, 9], toward));
                assert!(bent.fuel_used < quarter, "{which}: {}", bent.fuel_used);
            }
        }
        let again = asked(request(which, 0.5, [9, 9], None)).fuel_used;
        println!("{which}: {first} fuel at first, then {again}");
        assert_eq!(first, again, "{which}");
    }

    // The sheets a drag pulls are moved on in steps and only read here.
    let mut now_ms = 0.0;
    let mut most_step = 0;
    for _ in 0..6 {
        now_ms += 16.0;
        runner.push_event(WorldEvent::WindowMoved {
            window_id: 15,
            rect: [0.0, 0.0, size[0], size[1]],
            velocity: [22.0, 9.0],
            timestamp_ms: now_ms,
        });
        runner.advance(now_ms);
        runner.wait_idle();
        println!("a step of both sheets: {} fuel", runner.step_fuel_used());
        assert_eq!(runner.quarantine_reason(), None);
        most_step = most_step.max(runner.step_fuel_used());
    }
    for (which, name) in [(14, "accordion"), (15, "wobble"), (16, "cloth")] {
        let first = asked(request(which, 0.7, [9, 9], None)).fuel_used;
        let bent = asked(request(which, 0.7, [9, 9], None));
        println!("{name}: {first} fuel at first, then {}", bent.fuel_used);
        assert!(bent.fuel_used < quarter, "{name}: {}", bent.fuel_used);
        assert!(
            bent.offsets.iter().any(|offset| offset[0].abs() > 5.0),
            "{name}"
        );
    }
    // A display that stalls has the sheets catch up at most this far at once.
    runner.advance(now_ms + 400.0);
    runner.wait_idle();
    // One that ran out of fuel would not say what it took.
    assert_eq!(runner.quarantine_reason(), None);
    most_step = most_step.max(runner.step_fuel_used());
    println!("a step of both sheets: at most {most_step} fuel");
    assert!(most_step < DEFAULT_FRAME_FUEL / 2, "{most_step}");
    now_ms += 400.0;
    while runner.wake_state(now_ms) == WorldWakeState::Immediate {
        now_ms += 16.0;
        assert!(now_ms < 3_000.0, "both sheets come to rest");
        runner.advance(now_ms);
        runner.wait_idle();
    }
    assert_eq!(runner.quarantine_reason(), None);
}

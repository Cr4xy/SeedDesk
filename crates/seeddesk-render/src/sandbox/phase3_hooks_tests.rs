//! Deterministic tests for the hooks a world module bends windows with
//! (`eval_window_lattice`), draws vector paths with (`emit_vector_path`) and
//! hands its materials float data with (`write_data_texture`).
//!
//! Each module here is assembled by hand. Its exports make a fixed list of
//! host calls and, when asked, write every answer the host gave as a float
//! into one data texture slot, so a test reads the host's answers the way a
//! renderer reads the world's data.

use std::sync::{mpsc, Arc, Mutex};

use seeddesk_scene::{
    FillRule, NodeId, NodeKind, RectF, SceneNode, StrokeCap, StrokeJoin, VectorFill,
    VectorPathCommand,
};

use super::data_textures::{
    check_data_texture_request, decode_data_texture, MAX_DATA_TEXTURE_BYTES,
};
use super::letterpress_pilot_tests::{
    call, f32_const, i32_const, local_get, PilotWasmBuilder, Wt, DROP, F32_STORE,
};
use super::*;
use crate::effects::deform::GenericDeformLattice;
use crate::AccessibilityOverrides;

macro_rules! hooks_hang_guard {
    ($label:literal) => {
        seeddesk_test_seal::seal_test!();
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            $label,
            std::time::Duration::from_secs(60),
        );
    };
}

const PAGES: u32 = 3;
const MEMORY_END: i32 = (PAGES * 65_536) as i32;
const TEXELS_AT: i32 = 0;
const PATHS_AT: i32 = 0x1_1000;
const LATTICE_AT: i32 = 0x1_8000;
const STEP_ANSWERS_AT: i32 = 0x2_E000;
const RENDER_ANSWERS_AT: i32 = 0x2_F000;

const F32_CONVERT_I32_S: u8 = 0xB2;
const UNREACHABLE: u8 = 0x00;

const OUTPUT: u32 = 1;
const OUTPUT_W: f32 = 1920.0;
const OUTPUT_H: f32 = 1080.0;

const MOVE: u32 = 0;
const LINE: u32 = 1;
const QUAD: u32 = 2;
const CUBIC: u32 = 3;
const CLOSE: u32 = 4;

/// The arguments of one `emit_vector_path` call.
#[derive(Clone, Copy, Debug)]
struct PathCall {
    layer: i32,
    at: i32,
    count: u32,
    flags: u32,
    fill: u32,
    stroke: u32,
    width: f32,
    miter: f32,
    opacity: f32,
}

/// The arguments of one `write_data_texture` call.
#[derive(Clone, Copy, Debug)]
struct TextureCall {
    slot: u32,
    width: u32,
    height: u32,
    at: i32,
    len: u32,
}

#[derive(Clone, Copy, Debug)]
enum HostCall {
    Path(PathCall),
    Texture(TextureCall),
}

/// A filled background path of `count` commands at `at`.
fn fill_style(at: i32, count: u32) -> PathCall {
    PathCall {
        layer: DecorationLayer::Background as i32,
        at,
        count,
        flags: VECTOR_PATH_FILL,
        fill: 0x3366_99FF,
        stroke: 0,
        width: 0.0,
        miter: 4.0,
        opacity: 1.0,
    }
}

fn fill_path(at: i32, count: u32) -> HostCall {
    HostCall::Path(fill_style(at, count))
}

/// A whole `width` × `height` texture at `at` into `slot`.
fn texture_call(slot: u32, width: u32, height: u32, at: i32) -> TextureCall {
    TextureCall {
        slot,
        width,
        height,
        at,
        len: width * height * DATA_TEXTURE_TEXEL_BYTES as u32,
    }
}

fn texture(slot: u32, width: u32, height: u32, at: i32) -> HostCall {
    HostCall::Texture(texture_call(slot, width, height, at))
}

#[derive(Clone, Copy, Debug)]
enum LatticeBody {
    /// Answers the record at this address.
    Answer(i32),
    /// Writes its seven arguments, as floats, over the offsets of the record
    /// at this address, and answers it.
    EchoArguments(i32),
    /// Tries to write a data texture and draw a path, writes both answers
    /// over the first offset of the record at this address, and answers it.
    CallHosts(i32),
    /// Asks where the transition leads, has that written to the second address,
    /// writes the answer over the first number of the record at the first
    /// address, and answers it.
    AskTarget(i32, i32),
    Decline,
    Trap,
    Spin,
}

#[derive(Default)]
struct Hooks {
    step: Vec<HostCall>,
    render: Vec<HostCall>,
    /// The slot each export writes its calls' answers to, when it made any.
    report_slot: Option<u32>,
    lattice: Option<LatticeBody>,
    data: Vec<(i32, Vec<u8>)>,
}

struct Imports {
    path: u32,
    texture: u32,
    target: u32,
}

fn calls_body(
    calls: &[HostCall],
    answers_at: i32,
    report: Option<u32>,
    imports: &Imports,
) -> Vec<u8> {
    let mut body = Vec::new();
    for (index, host_call) in calls.iter().enumerate() {
        i32_const(answers_at + 4 * index as i32, &mut body);
        match *host_call {
            HostCall::Path(PathCall {
                layer,
                at,
                count,
                flags,
                fill,
                stroke,
                width,
                miter,
                opacity,
            }) => {
                for value in [
                    layer,
                    at,
                    count as i32,
                    flags as i32,
                    fill as i32,
                    stroke as i32,
                ] {
                    i32_const(value, &mut body);
                }
                for value in [width, miter, opacity] {
                    f32_const(value, &mut body);
                }
                call(imports.path, &mut body);
            }
            HostCall::Texture(TextureCall {
                slot,
                width,
                height,
                at,
                len,
            }) => {
                for value in [slot as i32, width as i32, height as i32, at, len as i32] {
                    i32_const(value, &mut body);
                }
                call(imports.texture, &mut body);
            }
        }
        body.push(F32_CONVERT_I32_S);
        body.extend(F32_STORE);
    }
    if let (Some(slot), false) = (report, calls.is_empty()) {
        let texels = calls.len().div_ceil(4) as i32;
        for value in [slot as i32, texels, 1, answers_at, texels * 16] {
            i32_const(value, &mut body);
        }
        call(imports.texture, &mut body);
        body.push(DROP);
    }
    body
}

fn lattice_body(lattice: LatticeBody, imports: &Imports) -> Vec<u8> {
    let mut body = Vec::new();
    match lattice {
        LatticeBody::Answer(at) => i32_const(at, &mut body),
        LatticeBody::EchoArguments(at) => {
            let is_int = [true, true, false, false, false, true, true];
            for (argument, is_int) in is_int.into_iter().enumerate() {
                i32_const(at + 4 + 4 * argument as i32, &mut body);
                local_get(argument as u32, &mut body);
                if is_int {
                    body.push(F32_CONVERT_I32_S);
                }
                body.extend(F32_STORE);
            }
            i32_const(at, &mut body);
        }
        LatticeBody::CallHosts(at) => {
            i32_const(at + 4, &mut body);
            for value in [0, 1, 1, TEXELS_AT, 16] {
                i32_const(value, &mut body);
            }
            call(imports.texture, &mut body);
            body.push(F32_CONVERT_I32_S);
            body.extend(F32_STORE);
            i32_const(at + 8, &mut body);
            let path = fill_style(PATHS_AT, 1);
            for value in [
                path.layer,
                path.at,
                1,
                path.flags as i32,
                path.fill as i32,
                0,
            ] {
                i32_const(value, &mut body);
            }
            for value in [path.width, path.miter, path.opacity] {
                f32_const(value, &mut body);
            }
            call(imports.path, &mut body);
            body.push(F32_CONVERT_I32_S);
            body.extend(F32_STORE);
            i32_const(at, &mut body);
        }
        LatticeBody::AskTarget(at, out) => {
            i32_const(at + 4, &mut body);
            i32_const(out, &mut body);
            call(imports.target, &mut body);
            body.push(F32_CONVERT_I32_S);
            body.extend(F32_STORE);
            i32_const(at, &mut body);
        }
        LatticeBody::Decline => i32_const(-1, &mut body),
        LatticeBody::Trap => body.push(UNREACHABLE),
        // loop { br 0 } unreachable
        LatticeBody::Spin => body.extend([0x03, 0x40, 0x0C, 0x00, 0x0B, UNREACHABLE]),
    }
    body
}

fn module(hooks: &Hooks) -> Vec<u8> {
    use Wt::{F32, I32};
    let mut b = PilotWasmBuilder::default();
    let imports = Imports {
        path: b.import_func(
            "emit_vector_path",
            &[I32, I32, I32, I32, I32, I32, F32, F32, F32],
            &[I32],
        ),
        texture: b.import_func("write_data_texture", &[I32, I32, I32, I32, I32], &[I32]),
        target: b.import_func("host_lattice_target", &[I32], &[I32]),
    };
    b.add_memory(PAGES, Some(PAGES), true);
    for (at, bytes) in &hooks.data {
        b.add_data(*at as u32, bytes);
    }
    let step = calls_body(&hooks.step, STEP_ANSWERS_AT, hooks.report_slot, &imports);
    b.add_func(&[], &[], &[], step, Some("world_step"));
    let render = calls_body(
        &hooks.render,
        RENDER_ANSWERS_AT,
        hooks.report_slot,
        &imports,
    );
    b.add_func(&[I32], &[], &[], render, Some("world_render_output"));
    if let Some(lattice) = hooks.lattice {
        b.add_func(
            &[I32, I32, F32, F32, F32, I32, I32],
            &[I32],
            &[],
            lattice_body(lattice, &imports),
            Some(WINDOW_LATTICE_EXPORT),
        );
    }
    b.finish()
}

fn factory(hooks: &Hooks, allowed_layers: Vec<DecorationLayer>) -> WorldVmFactory {
    let config = ThemeSandboxConfig {
        allowed_layers,
        ..ThemeSandboxConfig::default()
    };
    let sandbox = ThemeSandboxFactory::new(&module(hooks), config).unwrap();
    WorldVmFactory::new(&sandbox, EventModes::default())
        .unwrap()
        .unwrap()
}

/// Bending allowed, and the pointer too, so live modes bend as well.
fn bending() -> WorldPolicy {
    WorldPolicy {
        allow_window_deform: true,
        pointer_withheld: false,
        ..WorldPolicy::default()
    }
}

/// A runner whose world took its first step under `policy`.
fn started(hooks: &Hooks, policy: WorldPolicy) -> WorldVmRunner {
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(policy);
    runner.install(Some(factory(hooks, DecorationLayer::ALL.to_vec())));
    runner.advance(16.0);
    runner.wait_idle();
    runner
}

fn output_request(protected: HostProtectedZones) -> WorldRenderRequest {
    WorldRenderRequest {
        viewport: RectF::new(0.0, 0.0, OUTPUT_W, OUTPUT_H),
        scale_factor: 1.0,
        protected,
    }
}

fn draw(runner: &WorldVmRunner, protected: HostProtectedZones) -> Option<Arc<OutputSnapshot>> {
    runner.request_output_render(OUTPUT, output_request(protected));
    runner.wait_idle();
    runner.latest_snapshot(OUTPUT)
}

/// The first `count` answers an export reported into `slot`.
fn answers(runner: &WorldVmRunner, slot: u32, count: usize) -> Vec<i32> {
    let reported = runner
        .data_texture(slot)
        .expect("the export reported its answers");
    reported
        .texels
        .iter()
        .flatten()
        .take(count)
        .map(|value| *value as i32)
        .collect()
}

fn floats(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn lattice_record(flags: u32, offsets: &[[f32; 2]], shade: &[f32]) -> Vec<u8> {
    let mut bytes = flags.to_le_bytes().to_vec();
    bytes.extend(floats(&offsets.concat()));
    bytes.extend(floats(shade));
    bytes
}

fn path_bytes(commands: &[(u32, [f32; 6])]) -> Vec<u8> {
    commands
        .iter()
        .flat_map(|(verb, values)| {
            let mut record = verb.to_le_bytes().to_vec();
            record.extend(floats(values));
            record
        })
        .collect()
}

fn lattice_request(mode: WindowLatticeMode, cols: u32, rows: u32) -> WindowLatticeRequest {
    WindowLatticeRequest {
        window_id_hash: 77,
        mode,
        progress: 0.75,
        width: 640.0,
        height: 480.0,
        cols,
        rows,
        toward: None,
    }
}

// ---------------------------------------------------------------------------
// eval_window_lattice
// ---------------------------------------------------------------------------

#[test]
fn a_bent_window_reaches_the_host_checked_and_leaves_the_world_as_it_was() {
    hooks_hang_guard!("a bent window reaches the host checked");
    let edge = MAX_WINDOW_LATTICE_DISPLACEMENT;
    let offsets = [
        [0.0, 0.0],
        [12.5, -4.0],
        [-edge, edge],
        [3.0, 9.0],
        [0.0, -1.0],
        [edge, -edge],
    ];
    let shade = [0.0, 0.5, -0.25, 2.0, -7.0, 1.0];
    let hooks = Hooks {
        lattice: Some(LatticeBody::Answer(LATTICE_AT)),
        data: vec![(
            LATTICE_AT,
            lattice_record(
                WINDOW_LATTICE_SHADE | WINDOW_LATTICE_SMOOTH,
                &offsets,
                &shade,
            ),
        )],
        ..Hooks::default()
    };
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(bending());
    runner.install(Some(factory(&hooks, DecorationLayer::ALL.to_vec())));
    let request = lattice_request(WindowLatticeMode::Open, 3, 2);
    // Before its first step the world has no instance yet, returning Busy.
    assert!(runner.eval_window_lattice(request).is_busy());
    runner.advance(16.0);
    runner.wait_idle();
    let picture = draw(&runner, HostProtectedZones::default()).unwrap();
    let calls = runner.call_counts();
    let wake = runner.wake_state(16.0);

    let bent = runner
        .eval_window_lattice(request)
        .into_evaluated()
        .expect("the module bends the window");
    assert_eq!(bent.window_id_hash, 77);
    assert_eq!(bent.mode, WindowLatticeMode::Open);
    assert_eq!((bent.cols, bent.rows), (3, 2));
    assert!(bent.smooth);
    assert_eq!(bent.offsets, offsets);
    assert_eq!(bent.shade, [0.0, 0.5, -0.25, 1.0, -1.0, 1.0]);
    assert!(bent.fuel_used <= MAX_WINDOW_LATTICE_FUEL);

    // Even displacements at the limit, interpolated smoothly, stay inside
    // what the renderer accepts around the window.
    let frame = RectF::new(100.0, 100.0, 640.0, 480.0);
    let (sampled, flat) = GenericDeformLattice::from_control_lattice(
        bent.as_control_lattice(),
        frame,
        frame,
        [1.0, 1.0],
        [0.0, 0.0],
        [0.0, 0.0],
    )
    .expect("the renderer accepts the lattice");
    assert_eq!(flat, frame);
    sampled.validate(frame).unwrap();

    // Nothing the world shows or does changed.
    assert_eq!(runner.call_counts(), calls);
    assert_eq!(runner.wake_state(16.0), wake);
    assert!(Arc::ptr_eq(
        &runner.latest_snapshot(OUTPUT).unwrap(),
        &picture
    ));
    assert!(!runner.is_quarantined());
}

#[test]
fn every_transition_and_live_mode_reaches_the_module_with_its_arguments() {
    hooks_hang_guard!("every mode reaches the module");
    let hooks = Hooks {
        lattice: Some(LatticeBody::EchoArguments(LATTICE_AT)),
        data: vec![(LATTICE_AT, lattice_record(0, &[[0.0; 2]; 4], &[]))],
        ..Hooks::default()
    };
    let runner = started(&hooks, bending());
    for mode in WindowLatticeMode::ALL {
        let request = WindowLatticeRequest {
            progress: 3.0,
            ..lattice_request(mode, 2, 2)
        };
        let bent = runner
            .eval_window_lattice(request)
            .into_evaluated()
            .unwrap();
        assert_eq!(WindowLatticeMode::from_u32(mode as u32), Some(mode));
        assert_eq!(
            bent.offsets,
            [
                [77.0, mode as u32 as f32],
                // Progress is clamped into 0..=1 before the module sees it.
                [1.0, 640.0],
                [480.0, 2.0],
                [2.0, 0.0],
            ],
            "{mode:?}"
        );
        assert!(!bent.smooth && bent.shade.is_empty());
    }
    assert!(WindowLatticeMode::Drag.is_live() && WindowLatticeMode::Resize.is_live());
    assert!(!WindowLatticeMode::Close.is_live());
}

#[test]
fn a_module_learns_where_a_transition_leads_and_only_what_the_host_checked() {
    hooks_hang_guard!("a module learns its target");
    let asking = |out: i32| {
        let hooks = Hooks {
            lattice: Some(LatticeBody::AskTarget(LATTICE_AT, out)),
            data: vec![(LATTICE_AT, lattice_record(0, &[[0.0; 2]; 4], &[]))],
            ..Hooks::default()
        };
        started(&hooks, bending())
    };
    let request = |toward| WindowLatticeRequest {
        toward,
        ..lattice_request(WindowLatticeMode::Minimise, 2, 2)
    };
    // It is written over the record's second offset.
    let runner = asking(LATTICE_AT + 12);
    let offsets = |toward| {
        let answer = runner.eval_window_lattice(request(toward));
        answer.into_evaluated().map(|bent| bent.offsets)
    };
    assert_eq!(
        offsets(None).unwrap()[..2],
        [[0.0, 0.0], [0.0, 0.0]],
        "nothing is written where it leads nowhere"
    );
    assert_eq!(
        offsets(Some([-480.5, 700.0])).unwrap()[..2],
        [[1.0, 0.0], [-480.5, 700.0]]
    );
    for beyond in [f32::NAN, f32::INFINITY, -MAX_WINDOW_LATTICE_TARGET * 1.01] {
        assert_eq!(offsets(Some([0.0, beyond])), None, "{beyond}");
    }
    assert!(!runner.is_quarantined());

    let runner = asking(MEMORY_END - 4);
    let outside = runner.eval_window_lattice(request(Some([1.0, 2.0])));
    assert_eq!(
        outside.into_evaluated().unwrap().offsets[0],
        [HOST_ERR_BAD_MEMORY as f32, 0.0]
    );
}

#[test]
fn windows_stay_flat_and_the_module_never_runs_where_the_policy_forbids_bending() {
    hooks_hang_guard!("windows stay flat under the policy");
    // The export traps: any call at all would end the world.
    let hooks = Hooks {
        lattice: Some(LatticeBody::Trap),
        ..Hooks::default()
    };
    let runner = started(&hooks, bending());
    let accessibility = |change: fn(&mut AccessibilityOverrides)| {
        let mut accessibility = AccessibilityOverrides::default();
        change(&mut accessibility);
        WorldPolicy {
            accessibility,
            ..bending()
        }
    };
    let forbidding = [
        WorldPolicy::default(),
        accessibility(|a| a.reduce_motion = true),
        accessibility(|a| a.high_contrast = true),
        accessibility(|a| a.screen_effects_off = true),
        WorldPolicy {
            plane_policy: SandboxPlanePolicy::ExclusiveLock,
            ..bending()
        },
        WorldPolicy {
            activation: WorldActivationPolicy {
                pause_when_reduce_motion: true,
                ..WorldActivationPolicy::default()
            },
            ..accessibility(|a| a.reduce_motion = true)
        },
        // A host card asking the person something is never bent, whichever
        // window the caller names.
        WorldPolicy {
            host_card_shown: true,
            ..bending()
        },
    ];
    let request = lattice_request(WindowLatticeMode::Minimise, 4, 4);
    for policy in forbidding {
        runner.set_policy(policy);
        assert!(
            runner.eval_window_lattice(request).is_declined(),
            "{policy:?}"
        );
        assert!(!runner.is_quarantined(), "{policy:?}");
    }
    // A dragged or resized window would tell a withheld pointer's moves.
    runner.set_policy(WorldPolicy {
        pointer_withheld: true,
        ..bending()
    });
    for mode in [WindowLatticeMode::Drag, WindowLatticeMode::Resize] {
        assert!(runner
            .eval_window_lattice(lattice_request(mode, 2, 2))
            .is_declined());
    }
    assert!(!runner.is_quarantined());
    // A grid outside the renderer's limits is refused before the module runs.
    runner.set_policy(bending());
    for (cols, rows) in [(1, 4), (4, 1), (18, 4), (4, 18), (0, 0)] {
        assert!(runner
            .eval_window_lattice(lattice_request(WindowLatticeMode::Open, cols, rows))
            .is_declined());
    }
    assert!(!runner.is_quarantined());

    // Where bending is allowed the module does run, and its trap ends the world.
    assert!(runner.eval_window_lattice(request).is_declined());
    let reason = runner.quarantine_reason().unwrap();
    assert!(reason.contains("trapped"), "{reason}");
    // A quarantined world bends nothing more.
    assert!(runner.eval_window_lattice(request).is_declined());
}

#[test]
fn a_world_without_the_export_leaves_every_window_flat() {
    hooks_hang_guard!("no export leaves windows flat");
    let hooks = Hooks::default();
    assert!(!factory(&hooks, DecorationLayer::ALL.to_vec()).bends_windows());
    let runner = started(&hooks, bending());
    assert!(runner
        .eval_window_lattice(lattice_request(WindowLatticeMode::Drag, 2, 2))
        .is_declined());
    assert!(!runner.is_quarantined());
    assert_eq!(runner.call_counts().steps, 1);
}

#[test]
fn a_lattice_export_of_another_shape_is_refused() {
    use Wt::I32;
    let mut b = PilotWasmBuilder::default();
    b.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    b.add_func(&[I32], &[], &[], Vec::new(), Some("world_render_output"));
    let mut body = Vec::new();
    i32_const(0, &mut body);
    b.add_func(&[I32], &[I32], &[], body, Some(WINDOW_LATTICE_EXPORT));
    let sandbox = ThemeSandboxFactory::new(&b.finish(), ThemeSandboxConfig::default()).unwrap();
    let error = WorldVmFactory::new(&sandbox, EventModes::default()).unwrap_err();
    assert!(error.to_string().contains(WINDOW_LATTICE_EXPORT), "{error}");
}

#[test]
fn unusable_answers_leave_the_window_flat_without_ending_the_world() {
    hooks_hang_guard!("unusable answers leave windows flat");
    let good = [[1.0, 2.0]; 4];
    let with = |index: usize, value: [f32; 2]| {
        let mut offsets = good;
        offsets[index] = value;
        lattice_record(0, &offsets, &[])
    };
    let past = MAX_WINDOW_LATTICE_DISPLACEMENT + 1.0;
    let unusable: Vec<(&str, LatticeBody, Vec<u8>)> = vec![
        (
            "not a number",
            LatticeBody::Answer(LATTICE_AT),
            with(1, [f32::NAN, 0.0]),
        ),
        (
            "infinite",
            LatticeBody::Answer(LATTICE_AT),
            with(2, [0.0, f32::INFINITY]),
        ),
        (
            "too far right",
            LatticeBody::Answer(LATTICE_AT),
            with(3, [past, 0.0]),
        ),
        (
            "too far up",
            LatticeBody::Answer(LATTICE_AT),
            with(0, [0.0, -past]),
        ),
        (
            "a shade not a number",
            LatticeBody::Answer(LATTICE_AT),
            lattice_record(WINDOW_LATTICE_SHADE, &good, &[0.0, f32::NAN, 0.0, 0.0]),
        ),
        (
            "an unknown flag",
            LatticeBody::Answer(LATTICE_AT),
            lattice_record(1 << 7, &good, &[]),
        ),
        (
            "past the end of memory",
            LatticeBody::Answer(MEMORY_END - 12),
            Vec::new(),
        ),
        ("declined", LatticeBody::Decline, Vec::new()),
    ];
    for (what, body, record) in unusable {
        let hooks = Hooks {
            lattice: Some(body),
            data: vec![(LATTICE_AT, record)],
            ..Hooks::default()
        };
        let runner = started(&hooks, bending());
        assert!(
            runner
                .eval_window_lattice(lattice_request(WindowLatticeMode::Close, 2, 2))
                .is_declined(),
            "{what}"
        );
        assert!(!runner.is_quarantined(), "{what}");
    }
}

/// A module is translated when it is prepared, off the drawing thread. The
/// first window bent by a theme so costs its fuel and no more, however much
/// code the module has.
#[test]
fn the_first_window_bent_costs_what_the_next_does() {
    hooks_hang_guard!("the first window bent costs what the next does");
    let offsets = [[1.0, 2.0]; 4];
    let hooks = Hooks {
        lattice: Some(LatticeBody::Answer(LATTICE_AT)),
        data: vec![(LATTICE_AT, lattice_record(0, &offsets, &[]))],
        ..Hooks::default()
    };
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(bending());
    runner.install(Some(factory(&hooks, DecorationLayer::ALL.to_vec())));
    runner.advance(16.0);
    runner.wait_idle();
    let first_step = runner.step_fuel_used();
    let request = lattice_request(WindowLatticeMode::Open, 2, 2);
    let [first, second] = [(); 2].map(|()| {
        let answer = runner.eval_window_lattice(request);
        answer.into_evaluated().expect("a bent window").fuel_used
    });
    assert_eq!(first, second);
    runner.advance(32.0);
    runner.wait_idle();
    assert_eq!(runner.step_fuel_used(), first_step);
}

#[test]
fn a_lattice_that_runs_out_of_its_own_fuel_ends_the_world() {
    hooks_hang_guard!("a spinning lattice ends the world");
    let hooks = Hooks {
        lattice: Some(LatticeBody::Spin),
        step: vec![texture(0, 1, 1, TEXELS_AT)],
        ..Hooks::default()
    };
    let config = ThemeSandboxConfig {
        max_fuel_per_frame: MAX_FRAME_FUEL,
        ..ThemeSandboxConfig::default()
    };
    let sandbox = ThemeSandboxFactory::new(&module(&hooks), config).unwrap();
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(bending());
    runner.install(WorldVmFactory::new(&sandbox, EventModes::default()).unwrap());
    runner.advance(16.0);
    runner.wait_idle();
    assert!(runner.data_texture(0).is_some());
    assert!(runner
        .eval_window_lattice(lattice_request(WindowLatticeMode::Unmaximise, 2, 2))
        .is_declined());
    // However much fuel a frame may burn, a lattice gets only its own share.
    let reason = runner.quarantine_reason().unwrap();
    assert!(
        reason.contains(&MAX_WINDOW_LATTICE_FUEL.to_string()),
        "{reason}"
    );
    // The world's data goes with it.
    assert!(runner.data_textures().iter().all(Option::is_none));
    assert!(runner.data_texture(0).is_none());
}

#[test]
fn lattice_requests_are_checked_and_clamped() {
    let request = lattice_request(WindowLatticeMode::Maximise, 2, 17);
    assert_eq!(request.validated(), Some(request));
    let clamped = |progress: f32| {
        WindowLatticeRequest {
            progress,
            ..request
        }
        .validated()
        .map(|checked| checked.progress)
    };
    assert_eq!(clamped(-2.0), Some(0.0));
    assert_eq!(clamped(9.0), Some(1.0));
    assert_eq!(clamped(f32::NAN), None);
    for (width, height) in [
        (0.0, 10.0),
        (10.0, -1.0),
        (f32::INFINITY, 10.0),
        (10.0, MAX_WINDOW_LATTICE_EXTENT * 2.0),
    ] {
        let sized = WindowLatticeRequest {
            width,
            height,
            ..request
        };
        assert_eq!(sized.validated(), None, "{width}x{height}");
    }
    assert_eq!(MAX_WINDOW_LATTICE_SIDE, 17);
    assert_eq!(MIN_WINDOW_LATTICE_SIDE, 2);
}

// ---------------------------------------------------------------------------
// emit_vector_path
// ---------------------------------------------------------------------------

#[test]
fn vector_paths_carry_every_command_with_fill_and_stroke() {
    hooks_hang_guard!("vector paths carry every command");
    let commands = [
        (MOVE, [100.0, 100.0, 0.0, 0.0, 0.0, 0.0]),
        (LINE, [200.0, 100.0, 0.0, 0.0, 0.0, 0.0]),
        (QUAD, [250.0, 150.0, 200.0, 200.0, 0.0, 0.0]),
        (CUBIC, [180.0, 220.0, 120.0, 220.0, 100.0, 200.0]),
        (CLOSE, [0.0; 6]),
        // A coordinate far off the output is held at the margin.
        (MOVE, [1.0e9, -1.0e9, 0.0, 0.0, 0.0, 0.0]),
    ];
    let flags = VECTOR_PATH_FILL
        | VECTOR_PATH_STROKE
        | VECTOR_PATH_EVEN_ODD
        | (1 << VECTOR_PATH_CAP_SHIFT)
        | (2 << VECTOR_PATH_JOIN_SHIFT);
    let hooks = Hooks {
        render: vec![HostCall::Path(PathCall {
            layer: DecorationLayer::Background as i32,
            at: PATHS_AT,
            count: commands.len() as u32,
            flags,
            fill: 0xFF00_0080,
            stroke: 0x00FF_00FF,
            width: 4.0,
            miter: 100.0,
            opacity: 0.5,
        })],
        report_slot: Some(0),
        data: vec![(PATHS_AT, path_bytes(&commands))],
        ..Hooks::default()
    };
    let runner = started(&hooks, WorldPolicy::default());
    let picture = draw(&runner, HostProtectedZones::default()).unwrap();
    assert_eq!(answers(&runner, 0, 1), [0]);
    let paths = picture.vector_paths();
    assert_eq!(paths.len(), 1);
    let path = paths[0];
    assert_eq!(path.layer, DecorationLayer::Background);
    let margin = SANDBOX_VECTOR_SURFACE_MARGIN;
    assert_eq!(
        path.commands,
        [
            VectorPathCommand::MoveTo { x: 100.0, y: 100.0 },
            VectorPathCommand::LineTo { x: 200.0, y: 100.0 },
            VectorPathCommand::QuadTo {
                x1: 250.0,
                y1: 150.0,
                x: 200.0,
                y: 200.0
            },
            VectorPathCommand::CubicTo {
                x1: 180.0,
                y1: 220.0,
                x2: 120.0,
                y2: 220.0,
                x: 100.0,
                y: 200.0
            },
            VectorPathCommand::Close,
            VectorPathCommand::MoveTo {
                x: OUTPUT_W + margin,
                y: -margin
            },
        ]
    );
    let Some(VectorFill::Solid(fill)) = path.fill else {
        panic!("a solid fill");
    };
    assert_eq!(fill.0[..3], [1.0, 0.0, 0.0]);
    assert!((fill.0[3] - 0.5 * 128.0 / 255.0).abs() < 1e-6);
    let stroke = path.stroke.unwrap();
    assert_eq!(stroke.color.0, [0.0, 1.0, 0.0, 0.5]);
    assert_eq!(stroke.width, 4.0);
    assert_eq!(stroke.cap, StrokeCap::Round);
    assert_eq!(stroke.join, StrokeJoin::Bevel);
    assert_eq!(stroke.miter_limit, MAX_SANDBOX_MITER_LIMIT);
    assert_eq!(path.fill_rule, FillRule::EvenOdd);
    // The bounds hold every point and the stroke around it.
    assert!(path.bounds.x < 100.0 - 2.0 && path.bounds.y < -margin);
    assert!(path.bounds.right() > OUTPUT_W + margin);
    assert_eq!(picture.stats.kept, 1);
}

#[test]
fn vector_paths_follow_the_bundles_layers_and_never_cover_protected_surfaces() {
    hooks_hang_guard!("vector paths follow layers and protected surfaces");
    let square = path_bytes(&[
        (MOVE, [300.0, 300.0, 0.0, 0.0, 0.0, 0.0]),
        (LINE, [400.0, 300.0, 0.0, 0.0, 0.0, 0.0]),
        (LINE, [400.0, 400.0, 0.0, 0.0, 0.0, 0.0]),
        (CLOSE, [0.0; 6]),
    ]);
    let on = |layer: DecorationLayer| {
        HostCall::Path(PathCall {
            layer: layer as i32,
            ..fill_style(PATHS_AT, 4)
        })
    };
    let hooks = Hooks {
        render: vec![
            on(DecorationLayer::Background),
            on(DecorationLayer::AmbientForeground),
            on(DecorationLayer::WindowChromeDecoration),
            HostCall::Path(PathCall {
                layer: 9,
                ..fill_style(PATHS_AT, 4)
            }),
        ],
        report_slot: Some(0),
        data: vec![(PATHS_AT, square)],
        ..Hooks::default()
    };

    // A bundle allowed only the background draws nothing over it.
    let runner = WorldVmRunner::spawn().unwrap();
    runner.install(Some(factory(&hooks, vec![DecorationLayer::Background])));
    runner.advance(16.0);
    runner.wait_idle();
    let picture = draw(&runner, HostProtectedZones::default()).unwrap();
    assert_eq!(
        answers(&runner, 0, 4),
        [
            0,
            HOST_ERR_FORBIDDEN,
            HOST_ERR_FORBIDDEN,
            HOST_ERR_FORBIDDEN
        ]
    );
    assert_eq!(picture.vector_paths().len(), 1);

    // With every layer allowed, a protected window under the path strips
    // the foreground and chrome paths; the background one stays behind it.
    let runner = started(&hooks, WorldPolicy::default());
    let mut protected = HostProtectedZones::default();
    protected.push(
        ProtectedZoneKind::ClientWindow,
        RectF::new(350.0, 350.0, 200.0, 200.0),
    );
    let picture = draw(&runner, protected).unwrap();
    assert_eq!(answers(&runner, 0, 4), [0, 0, 0, HOST_ERR_FORBIDDEN]);
    let layers: Vec<_> = picture
        .vector_paths()
        .iter()
        .map(|path| path.layer)
        .collect();
    assert_eq!(layers, [DecorationLayer::Background]);
    assert_eq!(picture.stats.stripped_spoof_overlap, 2);

    // Reduce motion keeps the foreground out too, and High contrast stops
    // the world drawing at all.
    runner.set_policy(WorldPolicy {
        accessibility: AccessibilityOverrides {
            reduce_motion: true,
            ..AccessibilityOverrides::default()
        },
        ..WorldPolicy::default()
    });
    let picture = draw(&runner, HostProtectedZones::default()).unwrap();
    let layers: Vec<_> = picture
        .vector_paths()
        .iter()
        .map(|path| path.layer)
        .collect();
    assert_eq!(
        layers,
        [
            DecorationLayer::Background,
            DecorationLayer::WindowChromeDecoration
        ]
    );
    assert_eq!(picture.stats.suppressed_by_accessibility, 1);
    runner.set_policy(WorldPolicy {
        accessibility: AccessibilityOverrides {
            high_contrast: true,
            ..AccessibilityOverrides::default()
        },
        ..WorldPolicy::default()
    });
    assert!(draw(&runner, HostProtectedZones::default()).is_none());
}

#[test]
fn malformed_vector_paths_are_refused_with_their_reason() {
    hooks_hang_guard!("malformed vector paths are refused");
    let good = (LINE, [10.0, 10.0, 0.0, 0.0, 0.0, 0.0]);
    let start = (MOVE, [1.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
    let at = |index: i32| PATHS_AT + index * 0x200;
    let data = vec![
        (at(0), path_bytes(&[start, good])),
        (
            at(1),
            path_bytes(&[start, (LINE, [f32::NAN, 0.0, 0.0, 0.0, 0.0, 0.0])]),
        ),
        (at(2), path_bytes(&[good, good])),
        (at(3), path_bytes(&[start, (9, [0.0; 6])])),
        (
            at(4),
            path_bytes(&[start, (QUAD, [1.0, 2.0, f32::INFINITY, 0.0, 0.0, 0.0])]),
        ),
    ];
    let path = fill_path;
    let styled = |flags: u32, width: f32| {
        HostCall::Path(PathCall {
            flags,
            width,
            ..fill_style(at(0), 2)
        })
    };
    let calls = vec![
        path(at(0), 2),
        path(at(1), 2),
        path(at(2), 2),
        path(at(3), 2),
        path(at(4), 2),
        path(at(0), 0),
        path(at(0), MAX_SANDBOX_VECTOR_PATH_COMMANDS as u32 + 1),
        styled(0, 0.0),
        styled(VECTOR_PATH_FILL | 1 << 8, 0.0),
        styled(VECTOR_PATH_FILL | 3 << VECTOR_PATH_CAP_SHIFT, 0.0),
        styled(VECTOR_PATH_STROKE, 0.0),
        styled(VECTOR_PATH_STROKE, MAX_SANDBOX_STROKE_WIDTH * 2.0),
        styled(VECTOR_PATH_STROKE, f32::NAN),
        path(MEMORY_END - SANDBOX_VECTOR_COMMAND_BYTES as i32, 2),
        HostCall::Path(PathCall {
            opacity: f32::NAN,
            ..fill_style(at(0), 2)
        }),
        styled(VECTOR_PATH_STROKE, 2.0),
    ];
    let hooks = Hooks {
        // A path drawn while stepping is refused.
        step: vec![path(at(0), 2)],
        render: calls,
        report_slot: Some(0),
        data,
        ..Hooks::default()
    };
    let runner = started(&hooks, WorldPolicy::default());
    assert_eq!(answers(&runner, 0, 1), [HOST_ERR_WRONG_PHASE]);
    let picture = draw(&runner, HostProtectedZones::default()).unwrap();
    assert_eq!(
        answers(&runner, 0, 16),
        [
            0,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_BUDGET_EXCEEDED,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_BAD_MEMORY,
            HOST_ERR_INVALID_INPUT,
            0,
        ]
    );
    assert_eq!(picture.vector_paths().len(), 2);
    assert!(!runner.is_quarantined());
}

#[test]
fn a_frame_draws_at_most_its_paths_and_commands() {
    hooks_hang_guard!("a frame's path budget");
    let start = (MOVE, [5.0, 5.0, 0.0, 0.0, 0.0, 0.0]);
    let longest = MAX_SANDBOX_VECTOR_PATH_COMMANDS;
    let mut long = vec![start];
    long.extend(vec![(LINE, [50.0, 50.0, 0.0, 0.0, 0.0, 0.0]); longest - 1]);
    let fit = MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME / longest;
    let commands = Hooks {
        render: vec![fill_path(PATHS_AT, longest as u32); fit + 1],
        report_slot: Some(0),
        data: vec![(PATHS_AT, path_bytes(&long))],
        ..Hooks::default()
    };
    let runner = started(&commands, WorldPolicy::default());
    let picture = draw(&runner, HostProtectedZones::default()).unwrap();
    let mut expected = vec![0; fit];
    expected.push(HOST_ERR_BUDGET_EXCEEDED);
    assert_eq!(answers(&runner, 0, fit + 1), expected);
    assert_eq!(picture.vector_paths().len(), fit);

    let paths = Hooks {
        render: vec![fill_path(PATHS_AT, 1); MAX_SANDBOX_VECTOR_PATHS_PER_FRAME + 1],
        report_slot: Some(0),
        data: vec![(PATHS_AT, path_bytes(&[start]))],
        ..Hooks::default()
    };
    let runner = started(&paths, WorldPolicy::default());
    let picture = draw(&runner, HostProtectedZones::default()).unwrap();
    let reported = answers(&runner, 0, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME + 1);
    assert!(reported[..MAX_SANDBOX_VECTOR_PATHS_PER_FRAME]
        .iter()
        .all(|answer| *answer == 0));
    assert_eq!(reported.last(), Some(&HOST_ERR_BUDGET_EXCEEDED));
    assert_eq!(
        picture.vector_paths().len(),
        MAX_SANDBOX_VECTOR_PATHS_PER_FRAME
    );
}

#[test]
fn sanitizing_holds_any_decorations_to_the_path_budget() {
    let path = |id: u64, commands: usize| EmittedDecoration {
        chrome_slot: None,
        material: crate::sandbox::MaterialPassTraits::default(),
        layer: DecorationLayer::Background,
        parent_id: None,
        node: SceneNode::new(
            NodeId(SANDBOX_NODE_ID_BASE + id),
            NodeKind::VectorPath {
                bounds: RectF::new(10.0, 10.0, 20.0, 20.0),
                commands: vec![VectorPathCommand::MoveTo { x: 10.0, y: 10.0 }; commands],
                fill: Some(VectorFill::Solid(seeddesk_scene::ColorRgba::WHITE)),
                stroke: None,
                fill_rule: FillRule::NonZero,
            },
        ),
    };
    let mut emitted: Vec<_> = (0..MAX_SANDBOX_VECTOR_PATHS_PER_FRAME as u64 + 10)
        .map(|id| path(id, 1))
        .collect();
    emitted.push(path(10_000, MAX_SANDBOX_VECTOR_PATH_COMMANDS + 1));
    let (kept, stats) = sanitize_decorations(
        emitted,
        &DecorationLayer::ALL,
        &HostProtectedZones::default(),
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
        [OUTPUT_W, OUTPUT_H],
    );
    assert_eq!(kept.len(), MAX_SANDBOX_VECTOR_PATHS_PER_FRAME);
    assert_eq!(stats.stripped_over_budget, 11);
}

// ---------------------------------------------------------------------------
// write_data_texture
// ---------------------------------------------------------------------------

#[test]
fn data_textures_fill_every_slot_and_reach_every_picture() {
    hooks_hang_guard!("data textures fill every slot");
    let largest = (MAX_DATA_TEXTURE_BYTES / DATA_TEXTURE_TEXEL_BYTES) as u32;
    let hooks = Hooks {
        step: vec![
            texture(0, 2, 1, TEXELS_AT),
            texture(1, 64, 64, TEXELS_AT),
            texture(2, largest, 1, TEXELS_AT),
            // A later write in one call replaces an earlier one.
            texture(3, 4, 4, TEXELS_AT),
            texture(3, 1, 1, TEXELS_AT + 32),
        ],
        render: vec![texture(1, 1, 1, TEXELS_AT + 32)],
        data: vec![(
            TEXELS_AT,
            floats(&[
                1.0,
                2.0,
                3.0,
                4.0,
                5.0,
                6.0,
                7.0,
                8.0,
                f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                0.5,
            ]),
        )],
        ..Hooks::default()
    };
    let runner = started(&hooks, WorldPolicy::default());
    let slots = runner.data_textures();
    let sizes: Vec<_> = slots
        .iter()
        .map(|slot| slot.as_ref().map(|texture| (texture.width, texture.height)))
        .collect();
    assert_eq!(
        sizes,
        [
            Some((2, 1)),
            Some((64, 64)),
            Some((largest, 1)),
            Some((1, 1))
        ]
    );
    let first = slots[0].as_ref().unwrap();
    assert_eq!(first.texels, [[1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 7.0, 8.0]]);
    assert_eq!(first.sanitized_values, 0);
    // What is not finite is held as 0.
    let poisoned = slots[3].as_ref().unwrap();
    assert_eq!(poisoned.texels, [[0.0, 0.0, 0.0, 0.5]]);
    assert_eq!(poisoned.sanitized_values, 3);
    assert_eq!(slots[1].as_ref().unwrap().texels.len(), 64 * 64);
    assert_eq!(slots[2].as_ref().unwrap().texels.len(), largest as usize);
    let revisions: Vec<_> = slots
        .iter()
        .flatten()
        .map(|texture| texture.revision)
        .collect();
    assert_eq!(revisions, [1, 2, 3, 4]);

    // A picture carries the world's textures, with what its own call wrote.
    let picture = draw(&runner, HostProtectedZones::default()).unwrap();
    let redrawn = picture.data_textures[1].as_ref().unwrap();
    assert_eq!((redrawn.width, redrawn.height, redrawn.revision), (1, 1, 5));
    assert_eq!(redrawn.texels, [[0.0, 0.0, 0.0, 0.5]]);
    assert!(Arc::ptr_eq(
        picture.data_textures[0].as_ref().unwrap(),
        runner.data_texture(0).as_ref().unwrap()
    ));
    assert!(Arc::ptr_eq(
        redrawn,
        runner.data_texture(1).as_ref().unwrap()
    ));
    assert!(runner.data_texture(MAX_DATA_TEXTURE_SLOTS as u32).is_none());
}

#[test]
fn data_texture_writes_outside_their_bounds_are_refused() {
    hooks_hang_guard!("data texture bounds");
    let too_wide = (MAX_DATA_TEXTURE_BYTES / DATA_TEXTURE_TEXEL_BYTES) as u32 + 1;
    let hooks = Hooks {
        step: vec![
            texture(MAX_DATA_TEXTURE_SLOTS as u32, 1, 1, TEXELS_AT),
            texture(u32::MAX, 1, 1, TEXELS_AT),
            texture(0, 0, 1, TEXELS_AT),
            texture(0, 1, 0, TEXELS_AT),
            HostCall::Texture(TextureCall {
                len: 32,
                ..texture_call(0, 2, 2, TEXELS_AT)
            }),
            texture(0, too_wide, 1, TEXELS_AT),
            HostCall::Texture(TextureCall {
                len: u32::MAX,
                ..texture_call(0, 1, 1, TEXELS_AT)
            }),
            texture(0, 2, 1, MEMORY_END - 16),
            texture(0, 1, 1, -1),
            // Sides whose byte count overflows 64 bits.
            HostCall::Texture(TextureCall {
                slot: 0,
                width: 0x4000_0000,
                height: 0x4000_0000,
                at: TEXELS_AT,
                len: 0,
            }),
            HostCall::Texture(TextureCall {
                slot: 0,
                width: 0x3FFF_0002,
                height: 0x4001_0002,
                at: TEXELS_AT,
                len: 64,
            }),
        ],
        report_slot: Some(3),
        ..Hooks::default()
    };
    let runner = started(&hooks, WorldPolicy::default());
    assert_eq!(
        answers(&runner, 3, 11),
        [
            HOST_ERR_OUT_OF_RANGE,
            HOST_ERR_OUT_OF_RANGE,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_INVALID_INPUT,
            HOST_ERR_BUDGET_EXCEEDED,
            HOST_ERR_BUDGET_EXCEEDED,
            HOST_ERR_BAD_MEMORY,
            HOST_ERR_BAD_MEMORY,
            HOST_ERR_BUDGET_EXCEEDED,
            HOST_ERR_BUDGET_EXCEEDED,
        ]
    );
    assert!(runner.data_textures()[..3].iter().all(Option::is_none));
    assert!(!runner.is_quarantined());
}

#[test]
fn a_new_theme_starts_without_the_last_ones_data_textures() {
    hooks_hang_guard!("a new theme starts without data textures");
    let writer = Hooks {
        step: vec![texture(0, 1, 1, TEXELS_AT), texture(2, 1, 1, TEXELS_AT)],
        ..Hooks::default()
    };
    let runner = started(&writer, WorldPolicy::default());
    assert!(runner.data_texture(0).is_some() && runner.data_texture(2).is_some());
    runner.install(Some(factory(
        &Hooks::default(),
        DecorationLayer::ALL.to_vec(),
    )));
    assert!(runner.data_textures().iter().all(Option::is_none));
    runner.advance(32.0);
    runner.wait_idle();
    assert!(runner.data_textures().iter().all(Option::is_none));
    runner.install(None);
    assert!(runner.data_textures().iter().all(Option::is_none));
}

#[test]
fn data_texture_requests_are_checked_before_memory_is_read() {
    assert_eq!(check_data_texture_request(0, 64, 64, 65_536), Ok(65_536));
    assert_eq!(check_data_texture_request(3, 1, 1, 16), Ok(16));
    assert_eq!(
        check_data_texture_request(4, 1, 1, 16),
        Err(HOST_ERR_OUT_OF_RANGE)
    );
    assert_eq!(
        check_data_texture_request(0, 2, 2, 32),
        Err(HOST_ERR_INVALID_INPUT)
    );
    // Too many texels is refused before their bytes are counted, so sides
    // whose byte count overflows 64 bits never wrap to a small length.
    for (width, height, len) in [
        (65_536, 65_536, 0),
        (0x4000_0000, 0x4000_0000, 0),
        (0x3FFF_0002, 0x4001_0002, 64),
        (u32::MAX, u32::MAX, 16),
    ] {
        assert_eq!(
            check_data_texture_request(0, width, height, len),
            Err(HOST_ERR_BUDGET_EXCEEDED),
            "{width}x{height}"
        );
    }
    assert_eq!(
        check_data_texture_request(0, 4097, 1, 65_552),
        Err(HOST_ERR_BUDGET_EXCEEDED)
    );
    let decoded = decode_data_texture(1, 1, 1, &floats(&[f32::NAN, -0.0, 1.0e30, f32::MIN]));
    assert_eq!(decoded.texels, [[0.0, -0.0, 1.0e30, f32::MIN]]);
    assert_eq!(decoded.sanitized_values, 1);
}

// ---------------------------------------------------------------------------
// Follow-up coverage
// ---------------------------------------------------------------------------

#[test]
fn a_bending_module_may_neither_write_data_nor_draw() {
    hooks_hang_guard!("a bending module may not write or draw");
    let hooks = Hooks {
        lattice: Some(LatticeBody::CallHosts(LATTICE_AT)),
        data: vec![
            (LATTICE_AT, lattice_record(0, &[[0.0; 2]; 4], &[])),
            (
                PATHS_AT,
                path_bytes(&[(MOVE, [1.0, 1.0, 0.0, 0.0, 0.0, 0.0])]),
            ),
        ],
        ..Hooks::default()
    };
    let runner = started(&hooks, bending());
    let bent = runner
        .eval_window_lattice(lattice_request(WindowLatticeMode::Open, 2, 2))
        .into_evaluated()
        .unwrap();
    assert_eq!(
        bent.offsets[0],
        [HOST_ERR_WRONG_PHASE as f32, HOST_ERR_WRONG_PHASE as f32]
    );
    assert!(runner.data_textures().iter().all(Option::is_none));
    assert!(!runner.is_quarantined());
}

#[test]
fn a_window_stays_flat_while_the_world_thread_holds_the_instance() {
    hooks_hang_guard!("a busy world leaves windows flat");
    let hooks = Hooks {
        lattice: Some(LatticeBody::Answer(LATTICE_AT)),
        data: vec![(LATTICE_AT, lattice_record(0, &[[1.0, 1.0]; 4], &[]))],
        ..Hooks::default()
    };
    let runner = started(&hooks, bending());
    let request = lattice_request(WindowLatticeMode::Open, 2, 2);
    let (entered, entering) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let (entered, released) = (Mutex::new(entered), Mutex::new(released));
    runner.set_before_call(Some(Arc::new(move || {
        entered.lock().unwrap().send(()).unwrap();
        released.lock().unwrap().recv().unwrap();
    })));
    runner.request_output_render(OUTPUT, output_request(HostProtectedZones::default()));
    entering.recv().unwrap();
    // The thread took the instance for the picture: the host never waits, and returns Busy so the
    // daemon can preserve its last valid lattice.
    assert!(runner.eval_window_lattice(request).is_busy());
    assert!(!runner.is_quarantined());
    release.send(()).unwrap();
    runner.wait_idle();
    assert_eq!(runner.call_counts().renders, 1);
    assert!(runner.latest_snapshot(OUTPUT).is_some());
    assert!(runner
        .eval_window_lattice(request)
        .into_evaluated()
        .is_some());

    // Policy lockdowns must still return Declined even while the worker holds the instance so
    // callers immediately drop cached lattices.
    runner.request_output_render(OUTPUT + 1, output_request(HostProtectedZones::default()));
    entering.recv().unwrap();
    assert!(runner.eval_window_lattice(request).is_busy());
    runner.set_policy(WorldPolicy {
        host_card_shown: true,
        ..bending()
    });
    assert!(runner.eval_window_lattice(request).is_declined());
    release.send(()).unwrap();
    runner.wait_idle();
    runner.set_before_call(None);
}

#[test]
fn large_copies_and_paths_pay_their_fuel_before_the_host_does_the_work() {
    hooks_hang_guard!("large host calls pay their fuel first");
    let frugal = |hooks: &Hooks| {
        let config = ThemeSandboxConfig {
            max_fuel_per_frame: 1_000,
            ..ThemeSandboxConfig::default()
        };
        let sandbox = ThemeSandboxFactory::new(&module(hooks), config).unwrap();
        let runner = WorldVmRunner::spawn().unwrap();
        runner.install(WorldVmFactory::new(&sandbox, EventModes::default()).unwrap());
        runner.advance(16.0);
        runner.wait_idle();
        runner
    };
    // A 64 KiB texture costs a unit per value, far past the frame's 1,000.
    let copy = frugal(&Hooks {
        step: vec![texture(0, 64, 64, TEXELS_AT)],
        ..Hooks::default()
    });
    let reason = copy.quarantine_reason().unwrap();
    assert!(reason.contains("fuel limit (1000)"), "{reason}");

    // So does a path of the most commands, while a small one fits.
    let longest = MAX_SANDBOX_VECTOR_PATH_COMMANDS;
    let mut commands = vec![(MOVE, [5.0, 5.0, 0.0, 0.0, 0.0, 0.0])];
    commands.extend(vec![(LINE, [50.0, 50.0, 0.0, 0.0, 0.0, 0.0]); longest - 1]);
    let small = frugal(&Hooks {
        render: vec![fill_path(PATHS_AT, 2)],
        data: vec![(PATHS_AT, path_bytes(&commands))],
        ..Hooks::default()
    });
    let picture = draw(&small, HostProtectedZones::default()).unwrap();
    assert_eq!(picture.vector_paths().len(), 1);
    let long = frugal(&Hooks {
        render: vec![fill_path(PATHS_AT, longest as u32)],
        data: vec![(PATHS_AT, path_bytes(&commands))],
        ..Hooks::default()
    });
    assert!(draw(&long, HostProtectedZones::default()).is_none());
    let reason = long.quarantine_reason().unwrap();
    assert!(reason.contains("fuel limit (1000)"), "{reason}");
}

#[test]
fn sanitizing_holds_a_frame_to_its_total_path_commands() {
    let longest = MAX_SANDBOX_VECTOR_PATH_COMMANDS;
    let fit = MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME / longest;
    let emitted: Vec<_> = (0..fit as u64 + 1)
        .map(|id| EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                NodeId(SANDBOX_NODE_ID_BASE + id),
                NodeKind::VectorPath {
                    bounds: RectF::new(10.0, 10.0, 20.0, 20.0),
                    commands: vec![VectorPathCommand::MoveTo { x: 10.0, y: 10.0 }; longest],
                    fill: Some(VectorFill::Solid(seeddesk_scene::ColorRgba::WHITE)),
                    stroke: None,
                    fill_rule: FillRule::NonZero,
                },
            ),
        })
        .collect();
    let (kept, stats) = sanitize_decorations(
        emitted,
        &DecorationLayer::ALL,
        &HostProtectedZones::default(),
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
        [OUTPUT_W, OUTPUT_H],
    );
    assert_eq!(kept.len(), fit);
    assert_eq!(stats.stripped_over_budget, 1);
}

#[test]
fn a_large_path_keeps_its_shrunken_edge_pixels_off_protected_surfaces() {
    hooks_hang_guard!("large paths keep off protected surfaces");
    let rectangle = |left: f32, right: f32| {
        path_bytes(&[
            (MOVE, [left, 100.0, 0.0, 0.0, 0.0, 0.0]),
            (LINE, [right, 100.0, 0.0, 0.0, 0.0, 0.0]),
            (LINE, [right, 600.0, 0.0, 0.0, 0.0, 0.0]),
            (LINE, [left, 600.0, 0.0, 0.0, 0.0, 0.0]),
            (CLOSE, [0.0; 6]),
        ])
    };
    let small_at = PATHS_AT;
    let large_at = PATHS_AT + 0x200;
    let foreground = |at: i32| {
        HostCall::Path(PathCall {
            layer: DecorationLayer::AmbientForeground as i32,
            ..fill_style(at, 5)
        })
    };
    let hooks = Hooks {
        render: vec![foreground(small_at), foreground(large_at)],
        report_slot: Some(0),
        data: vec![
            (small_at, rectangle(300.0, 400.0)),
            // 5,000 logical pixels wide: the rasterizer shrinks it so one
            // device pixel covers about 2.4 of them.
            (large_at, rectangle(-4000.0, 1000.0)),
        ],
        ..Hooks::default()
    };
    let runner = started(&hooks, WorldPolicy::default());
    let mut protected = HostProtectedZones::default();
    // Each a pixel and a half past a path's right edge.
    protected.push(
        ProtectedZoneKind::ClientWindow,
        RectF::new(401.5, 100.0, 200.0, 200.0),
    );
    protected.push(
        ProtectedZoneKind::ClientWindow,
        RectF::new(1001.5, 100.0, 200.0, 200.0),
    );
    let picture = draw(&runner, protected).unwrap();
    assert_eq!(answers(&runner, 0, 2), [0, 0]);
    let paths = picture.vector_paths();
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].bounds.right(), 401.0);
    assert_eq!(picture.stats.stripped_spoof_overlap, 1);
}

#[test]
fn a_paths_antialiasing_reach_follows_the_device_pixel() {
    use super::vector_paths::antialias_reach;
    assert_eq!(antialias_reach(100.0, 1.0), 1.0);
    assert_eq!(antialias_reach(100.0, 2.0), 1.0);
    assert_eq!(antialias_reach(100.0, 0.5), 2.0);
    assert_eq!(antialias_reach(100.0, f32::NAN), 1.0);
    assert_eq!(antialias_reach(2046.0 * 3.0, 1.0), 3.0);
    assert_eq!(antialias_reach(2046.0 * 3.0, 4.0), 3.0);
}

//! Deterministic tests for the meshes a module draws with
//! `emit_mesh3d_buffers`, from both kinds of module and on every tier.
//!
//! Each module here is assembled by hand. It makes a fixed list of calls, and
//! a world's reports every answer as a float in a data texture, where a node's
//! number, being huge, reads as [`Answer::Node`].

use seeddesk_scene::{
    ColorRgba, FrameEvalContext, LightSource, NodeId, NodeKind, RectF, SceneId, SceneNode,
    SceneTree, TileCacheHint, Transform3D, Vertex3D,
};

use super::mesh3d_buffers::{decode_mesh3d, Mesh3dBytes};
use super::runner::{ModuleTickRequest, ThemeModuleRunner};
use super::*;
use crate::test_support::wasm::{
    import_emit_group, op_call, op_drop, op_f32_const, op_i32_const, op_i64_const, ValType,
    WasmBuilder,
};
use crate::test_support::{cpu, frame_px, gles, vulkan};
use crate::{AccessibilityOverrides, RenderedFrame, SceneRenderer};

macro_rules! mesh_hang_guard {
    ($label:literal) => {
        seeddesk_test_seal::seal_test!();
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            $label,
            std::time::Duration::from_secs(60),
        );
    };
}

const PAGES: u32 = 4;
const MEMORY_END: u32 = PAGES * 65_536;
const ANSWERS_AT: i32 = 0;
const REPORT_SLOT: u32 = 0;
const DESCRIPTOR_AT: u32 = 0x1000;
const LIGHTS_AT: u32 = 0x1100;
const INDICES_AT: u32 = 0x2000;
const VERTICES_AT: u32 = 0x1_0000;

const F32_CONVERT_I64_S: u8 = 0xB4;
const F32_STORE: [u8; 3] = [0x38, 2, 0];

const OUTPUT: u32 = 1;
const OUTPUT_SIZE: f32 = 128.0;

const BACKGROUND: i32 = DecorationLayer::Background as i32;
const FOREGROUND: i32 = DecorationLayer::AmbientForeground as i32;

/// One mesh in the terms of the interface, before it becomes bytes.
#[derive(Clone, Debug)]
struct Mesh {
    bounds: [f32; 4],
    center: [f32; 3],
    rotation: [f32; 3],
    /// Roughness, metallic and opacity.
    material: [f32; 3],
    flags: u32,
    vertices: Vec<Corner>,
    indices: Vec<u16>,
    lights: Vec<Light>,
}

#[derive(Clone, Copy, Debug)]
struct Corner {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    color: u32,
}

#[derive(Clone, Copy, Debug)]
struct Light {
    kind: u32,
    vector: [f32; 3],
    color: u32,
    intensity: f32,
    radius: f32,
}

fn floats(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

impl Mesh {
    fn descriptor(&self) -> Vec<u8> {
        let mut bytes = floats(&self.bounds);
        bytes.extend(floats(&self.center));
        bytes.extend(floats(&self.rotation));
        bytes.extend(floats(&self.material));
        bytes.extend(self.flags.to_le_bytes());
        bytes
    }

    fn data(&self) -> Vec<(u32, Vec<u8>)> {
        let vertices = self.vertices.iter().flat_map(|corner| {
            let mut bytes = floats(&corner.pos);
            bytes.extend(floats(&corner.normal));
            bytes.extend(floats(&corner.uv));
            bytes.extend(corner.color.to_le_bytes());
            bytes
        });
        let lights = self.lights.iter().flat_map(|light| {
            let mut bytes = light.kind.to_le_bytes().to_vec();
            bytes.extend(floats(&light.vector));
            bytes.extend(light.color.to_le_bytes());
            bytes.extend(floats(&[light.intensity, light.radius]));
            bytes
        });
        vec![
            (DESCRIPTOR_AT, self.descriptor()),
            (VERTICES_AT, vertices.collect()),
            (
                INDICES_AT,
                self.indices.iter().flat_map(|i| i.to_le_bytes()).collect(),
            ),
            (LIGHTS_AT, lights.collect()),
        ]
    }

    fn call(&self) -> MeshCall {
        MeshCall {
            parent: 0,
            layer: BACKGROUND,
            descriptor: DESCRIPTOR_AT,
            vertices: (VERTICES_AT, self.vertices.len() as u32),
            indices: (INDICES_AT, self.indices.len() as u32),
            lights: (LIGHTS_AT, self.lights.len() as u32),
        }
    }
}

const FACE_COLORS: [u32; 8] = [
    0xD04A_3AFF,
    0x3AA0_D0FF,
    0xE0C0_40FF,
    0x50B0_60FF,
    0x9060_C0FF,
    0xE088_30FF,
    0x40C0_B0FF,
    0xC0C0_D0FF,
];

/// A turned octahedron of flat faces, its normals pointing outwards, in the
/// middle of the output and lit from two sides.
fn octahedron(colors: [u32; 8]) -> Mesh {
    let [rx, ry, rz] = [40.0, 50.0, 40.0];
    let mut vertices = Vec::new();
    for (octant, color) in colors.into_iter().enumerate() {
        let sign = |axis: usize| if octant >> axis & 1 == 0 { 1.0 } else { -1.0 };
        let mut corners = [
            [rx * sign(0), 0.0, 0.0],
            [0.0, ry * sign(1), 0.0],
            [0.0, 0.0, rz * sign(2)],
        ];
        // Every mirrored axis turns the outline around.
        if octant.count_ones() % 2 == 1 {
            corners.swap(0, 1);
        }
        // Three times the unit length, which the host has to notice.
        let normal = [sign(0) / rx, sign(1) / ry, sign(2) / rz];
        let length = normal.iter().map(|along| along * along).sum::<f32>().sqrt() / 3.0;
        for pos in corners {
            vertices.push(Corner {
                pos,
                normal: normal.map(|along| along / length),
                uv: [0.5, 0.5],
                color,
            });
        }
    }
    Mesh {
        bounds: [0.0, 0.0, OUTPUT_SIZE, OUTPUT_SIZE],
        center: [64.0, 64.0, 10.0],
        rotation: [0.35, 0.5, 0.2],
        material: [0.35, 0.3, 1.0],
        flags: MESH3D_CULL_BACK_FACES,
        indices: (0..vertices.len() as u16).collect(),
        vertices,
        lights: vec![
            Light {
                kind: MESH3D_LIGHT_DIRECTIONAL,
                vector: [0.3, 0.5, -0.8],
                color: 0xFFF0_D0FF,
                intensity: 1.1,
                radius: 0.0,
            },
            Light {
                kind: MESH3D_LIGHT_POINT,
                vector: [20.0, 30.0, 90.0],
                color: 0xD0E0_FFFF,
                intensity: 1.2,
                radius: 260.0,
            },
        ],
    }
}

#[derive(Clone, Copy, Debug)]
struct MeshCall {
    parent: i64,
    layer: i32,
    descriptor: u32,
    /// Address and count, as are the next two.
    vertices: (u32, u32),
    indices: (u32, u32),
    lights: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    Node,
    Nothing,
    Refused(i32),
}

const INVALID: Answer = Answer::Refused(HOST_ERR_INVALID_INPUT);
const OVER_BUDGET: Answer = Answer::Refused(HOST_ERR_BUDGET_EXCEEDED);
const BAD_MEMORY: Answer = Answer::Refused(HOST_ERR_BAD_MEMORY);

fn import_mesh(b: &mut WasmBuilder) -> u32 {
    use ValType::{I32, I64};
    b.import_func(
        HOST_MODULE_NAME,
        "emit_mesh3d_buffers",
        &[I64, I32, I32, I32, I32, I32, I32, I32, I32],
        &[I64],
    )
}

fn call_mesh(import: u32, call: &MeshCall, body: &mut Vec<u8>) {
    op_i64_const(call.parent, body);
    op_i32_const(call.layer, body);
    for value in [
        call.descriptor,
        call.vertices.0,
        call.vertices.1,
        call.indices.0,
        call.indices.1,
        call.lights.0,
        call.lights.1,
    ] {
        op_i32_const(value as i32, body);
    }
    op_call(import, body);
}

fn add_data(b: &mut WasmBuilder, data: Vec<(u32, Vec<u8>)>) {
    for (at, bytes) in data {
        assert!(at as usize + bytes.len() <= MEMORY_END as usize);
        b.add_data_segment(at as i32, bytes);
    }
}

/// A world that makes `calls` while drawing, or while stepping, and reports
/// their answers.
fn world_module(data: Vec<(u32, Vec<u8>)>, calls: &[MeshCall], in_step: bool) -> Vec<u8> {
    use ValType::I32;
    let mut b = WasmBuilder::default();
    let mesh = import_mesh(&mut b);
    let report = b.import_func(
        HOST_MODULE_NAME,
        "write_data_texture",
        &[I32, I32, I32, I32, I32],
        &[I32],
    );
    b.add_exported_memory(PAGES, Some(PAGES));
    add_data(&mut b, data);
    let mut body = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        op_i32_const(ANSWERS_AT + 4 * index as i32, &mut body);
        call_mesh(mesh, call, &mut body);
        body.push(F32_CONVERT_I64_S);
        body.extend(F32_STORE);
    }
    let texels = calls.len().div_ceil(4) as i32;
    for value in [REPORT_SLOT as i32, texels, 1, ANSWERS_AT, texels * 16] {
        op_i32_const(value, &mut body);
    }
    op_call(report, &mut body);
    op_drop(&mut body);
    let (step, render) = if in_step {
        (body, Vec::new())
    } else {
        (Vec::new(), body)
    };
    b.add_func(&[], &[], &[], step, Some("world_step"));
    b.add_func(&[I32], &[], &[], render, Some("world_render_output"));
    b.finish()
}

fn tick_module(data: Vec<(u32, Vec<u8>)>, calls: &[MeshCall]) -> Vec<u8> {
    let mut b = WasmBuilder::default();
    let mesh = import_mesh(&mut b);
    b.add_exported_memory(PAGES, Some(PAGES));
    add_data(&mut b, data);
    let mut body = Vec::new();
    for call in calls {
        call_mesh(mesh, call, &mut body);
        op_drop(&mut body);
    }
    b.add_func(&[], &[], &[], body, Some("tick"));
    b.finish()
}

/// A runner whose world took its first step.
fn started(wasm: &[u8], config: ThemeSandboxConfig) -> WorldVmRunner {
    let sandbox = ThemeSandboxFactory::new(wasm, config).unwrap();
    let factory = WorldVmFactory::new(&sandbox, EventModes::default())
        .unwrap()
        .unwrap();
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(WorldPolicy::default());
    runner.install(Some(factory));
    runner.advance(16.0);
    runner.wait_idle();
    runner
}

fn output(scale_factor: f32, protected: HostProtectedZones) -> WorldRenderRequest {
    WorldRenderRequest {
        viewport: RectF::new(0.0, 0.0, OUTPUT_SIZE, OUTPUT_SIZE),
        scale_factor,
        protected,
    }
}

fn answers(runner: &WorldVmRunner, count: usize) -> Vec<Answer> {
    let reported = runner
        .data_texture(REPORT_SLOT)
        .expect("the export reported its answers");
    let texels = reported.texels.iter().flatten().take(count);
    texels
        .map(|value| match *value {
            0.0 => Answer::Nothing,
            node if node >= SANDBOX_NODE_ID_BASE as f32 => Answer::Node,
            code => Answer::Refused(code as i32),
        })
        .collect()
}

/// Draws one output of a world making `calls` over `data`: its answers and
/// the decorations that passed every check.
fn drawn_by_world(
    data: Vec<(u32, Vec<u8>)>,
    calls: &[MeshCall],
    request: WorldRenderRequest,
) -> (Vec<Answer>, Vec<EmittedDecoration>, SanitizeStats) {
    let runner = started(
        &world_module(data, calls, false),
        ThemeSandboxConfig::default(),
    );
    runner.request_output_render(OUTPUT, request);
    runner.wait_idle();
    assert!(!runner.is_quarantined(), "{:?}", runner.quarantine_reason());
    let snapshot = runner.latest_snapshot(OUTPUT).unwrap();
    (
        answers(&runner, calls.len()),
        snapshot.decorations.clone(),
        snapshot.stats,
    )
}

fn drawn(mesh: &Mesh) -> Vec<EmittedDecoration> {
    let request = output(1.0, HostProtectedZones::default());
    let (answers, decorations, _) = drawn_by_world(mesh.data(), &[mesh.call()], request);
    assert_eq!(answers, [Answer::Node]);
    decorations
}

fn answer(mesh: &Mesh) -> Answer {
    let request = output(1.0, HostProtectedZones::default());
    let (answers, decorations, _) = drawn_by_world(mesh.data(), &[mesh.call()], request);
    assert_eq!(decorations.is_empty(), answers != [Answer::Node]);
    answers[0]
}

fn vertices(decoration: &EmittedDecoration) -> &[Vertex3D] {
    let NodeKind::Mesh3D { vertices, .. } = &decoration.node.kind else {
        panic!("expected a mesh, got {:?}", decoration.node.kind);
    };
    vertices
}

/// The decorations as the renderer composes them: drawn in logical pixels and
/// enlarged in `x` and `y` only.
fn composed(decorations: &[EmittedDecoration], scale: f32) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(1));
    for decoration in decorations {
        tree.upsert_node(decoration.node.clone()).unwrap();
    }
    let root = NodeId(1);
    tree.upsert_node(SceneNode::new(
        root,
        NodeKind::Group {
            transform: Transform3D::scale(scale, scale, 1.0),
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children: decorations.iter().map(|d| d.node.id).collect(),
        },
    ))
    .unwrap();
    tree.set_root(Some(root)).unwrap();
    tree
}

fn picture(renderer: &mut SceneRenderer, tree: &SceneTree, scale: f32) -> RenderedFrame {
    let side = (OUTPUT_SIZE * scale) as u32;
    renderer
        .render_scene(tree, &FrameEvalContext::default(), [side, side])
        .unwrap()
}

fn is_drawn(pixel: [u8; 4]) -> bool {
    pixel[..3] != [0, 0, 0]
}

/// Pixels whose neighbours are all drawn in much the same shade: away from
/// edges, where rasterizers may give a pixel to either side.
fn interior(frame: &RenderedFrame) -> Vec<(u32, u32)> {
    let mut inside = Vec::new();
    for y in 1..frame.height - 1 {
        for x in 1..frame.width - 1 {
            let centre = frame_px(frame, x, y);
            let level = (y - 1..=y + 1).all(|ny| {
                (x - 1..=x + 1).all(|nx| {
                    let near = frame_px(frame, nx, ny);
                    is_drawn(near) && (0..3).all(|c| near[c].abs_diff(centre[c]) <= 24)
                })
            });
            if level {
                inside.push((x, y));
            }
        }
    }
    inside
}

#[test]
fn both_kinds_of_module_draw_the_same_lit_mesh() {
    mesh_hang_guard!("a mesh from both kinds of module");
    let mesh = octahedron(FACE_COLORS);
    let by_world = drawn(&mesh);

    let runner = ThemeModuleRunner::spawn().unwrap();
    let wasm = tick_module(mesh.data(), &[mesh.call()]);
    let sandbox = ThemeSandboxFactory::new(&wasm, ThemeSandboxConfig::default()).unwrap();
    runner.install(Some(sandbox));
    runner.request(
        OUTPUT,
        ModuleTickRequest {
            input: SandboxFrameInput {
                viewport_size: [OUTPUT_SIZE; 2],
                ..SandboxFrameInput::default()
            },
            protected: HostProtectedZones::default(),
        },
    );
    runner.wait_idle();
    let by_tick = runner.latest(OUTPUT).unwrap().result.decorations;
    let kinds = |decorations: &[EmittedDecoration]| -> Vec<NodeKind> {
        decorations.iter().map(|d| d.node.kind.clone()).collect()
    };
    assert_eq!(kinds(&by_tick), kinds(&by_world));

    // Seen from anywhere but along an axis, half of the eight faces show.
    assert_eq!(by_world.len(), 4);
    let mut seen = Vec::new();
    for decoration in &by_world {
        assert_eq!(decoration.layer, DecorationLayer::Background);
        let NodeKind::Mesh3D {
            bounds,
            vertices,
            indices,
            material,
            lights,
        } = &decoration.node.kind
        else {
            panic!("expected a mesh, got {:?}", decoration.node.kind);
        };
        assert_eq!(indices, &[0, 1, 2]);
        for vertex in vertices {
            let length = vertex.normal.iter().map(|n| n * n).sum::<f32>().sqrt();
            assert!((length - 1.0).abs() < 1.0e-5, "{length}");
            assert!(vertex.normal[2] > 0.0, "a visible face looks at the viewer");
            assert!(bounds.x <= vertex.pos[0] && vertex.pos[0] <= bounds.right() + 1.0e-4);
        }
        assert_eq!((material.roughness, material.metallic), (0.35, 0.3));
        let ColorRgba(color) = material.base_color;
        let packed = color.map(|channel| (channel * 255.0).round() as u8);
        seen.push(u32::from_be_bytes(packed));
        assert!(matches!(
            lights[..],
            [
                LightSource::Directional { intensity: 1.1, .. },
                LightSource::Point {
                    position: [20.0, 30.0, 90.0],
                    intensity: 1.2,
                    radius: 260.0,
                    ..
                },
            ]
        ));
    }
    let in_order: Vec<u32> = FACE_COLORS
        .into_iter()
        .filter(|color| seen.contains(color))
        .collect();
    assert_eq!(seen, in_order, "colours draw in the order they appear");
}

#[test]
fn one_colour_is_one_node_that_shares_its_corners() {
    mesh_hang_guard!("a mesh of one colour");
    let mut mesh = octahedron([0x8090_A0FF; 8]);
    mesh.flags = 0;
    mesh.material[2] = 0.5;
    // Two triangles over four corners, seen from behind.
    let corner = mesh.vertices[0];
    let square = [[-20.0, -20.0], [-20.0, 20.0], [20.0, 20.0], [20.0, -20.0]];
    mesh.vertices = square
        .map(|[x, y]| Corner {
            pos: [x, y, 0.0],
            ..corner
        })
        .to_vec();
    mesh.indices = vec![0, 1, 2, 0, 2, 3];
    let decorations = drawn(&mesh);
    let [decoration] = &decorations[..] else {
        panic!("{decorations:?}");
    };
    let NodeKind::Mesh3D {
        indices, material, ..
    } = &decoration.node.kind
    else {
        panic!("{decoration:?}");
    };
    assert_eq!(vertices(decoration).len(), 4);
    assert_eq!(indices, &[0, 1, 2, 0, 2, 3]);
    assert_eq!(material.base_color.0[3], 0.5);

    mesh.rotation = [0.0; 3];
    mesh.flags = MESH3D_CULL_BACK_FACES;
    assert_eq!(answer(&mesh), Answer::Nothing, "only back faces");
    mesh.flags = 0;
    mesh.center[0] = 1.0e5;
    assert_eq!(answer(&mesh), Answer::Nothing, "outside its bounds");
}

/// The renderer draws a mesh wherever its triangles lie and the checks look
/// at its bounds, so a mesh must never reach past them.
#[test]
fn a_mesh_never_reaches_past_its_bounds() {
    mesh_hang_guard!("a mesh larger than its bounds");
    let bounds = RectF::new(44.0, 50.0, 30.0, 25.0);
    let mut mesh = octahedron(FACE_COLORS);
    mesh.bounds = [bounds.x, bounds.y, bounds.width, bounds.height];

    // Protected surfaces all around, which the whole octahedron would cover.
    let mut protected = HostProtectedZones::default();
    for zone in [
        RectF::new(0.0, 0.0, OUTPUT_SIZE, bounds.y),
        RectF::new(0.0, bounds.bottom(), OUTPUT_SIZE, OUTPUT_SIZE),
        RectF::new(0.0, 0.0, bounds.x, OUTPUT_SIZE),
        RectF::new(bounds.right(), 0.0, OUTPUT_SIZE, OUTPUT_SIZE),
    ] {
        protected.push(ProtectedZoneKind::ClientWindow, zone);
    }
    let call = MeshCall {
        layer: FOREGROUND,
        ..mesh.call()
    };
    let (answers, decorations, stats) =
        drawn_by_world(mesh.data(), &[call], output(1.0, protected.clone()));
    assert_eq!(answers, [Answer::Node]);
    assert!(!decorations.is_empty());
    assert_eq!(stats.stripped_spoof_overlap, 0);
    for vertex in decorations.iter().flat_map(vertices) {
        let [x, y, _] = vertex.pos;
        assert!(x >= bounds.x && x <= bounds.right(), "{x}");
        assert!(y >= bounds.y && y <= bounds.bottom(), "{y}");
    }
    let tree = composed(&decorations, 1.0);
    for mut renderer in [cpu(), gles(), vulkan()] {
        let frame = picture(&mut renderer, &tree, 1.0);
        for y in 0..frame.height {
            for x in 0..frame.width {
                let inside = bounds.contains(x as f32 + 0.5, y as f32 + 0.5);
                let pixel = frame_px(&frame, x, y);
                assert_eq!(is_drawn(pixel), inside, "{x}, {y}: {pixel:?}");
            }
        }
    }

    // One pixel more, and what lies there is left out in front of windows.
    mesh.bounds[2] += 1.0;
    let (answers, decorations, stats) =
        drawn_by_world(mesh.data(), &[call], output(1.0, protected));
    assert_eq!(answers, [Answer::Node]);
    assert!(stats.stripped_spoof_overlap > 0);
    for decoration in &decorations {
        let reach = vertices(decoration).iter().map(|v| v.pos[0]);
        assert!(reach.fold(0.0, f32::max) <= bounds.right());
    }
}

/// `octahedron` with the triangles between `corners` instead, all of one
/// colour and flat on the output.
fn flat(bounds: [f32; 4], corners: &[[f32; 2]]) -> Mesh {
    let mut mesh = octahedron([0x8090_A0FF; 8]);
    let corner = mesh.vertices[0];
    mesh.bounds = bounds;
    mesh.center = [0.0; 3];
    mesh.rotation = [0.0; 3];
    mesh.flags = 0;
    mesh.vertices = corners
        .iter()
        .map(|&[x, y]| Corner {
            pos: [x, y, 0.0],
            ..corner
        })
        .collect();
    mesh.indices = (0..corners.len() as u16).collect();
    mesh
}

#[test]
fn a_triangle_that_only_touches_its_bounds_draws_nothing() {
    mesh_hang_guard!("a mesh beside its bounds");
    let bounds = [10.0, 10.0, 50.0, 50.0];
    let outside: [(&str, [[f32; 2]; 3]); 7] = [
        (
            "a corner on a side",
            [[10.0, 20.0], [0.0, 30.0], [0.0, 10.0]],
        ),
        (
            "a corner on a corner",
            [[60.0, 60.0], [70.0, 60.0], [60.0, 70.0]],
        ),
        (
            "a side on a side",
            [[10.0, 20.0], [10.0, 40.0], [0.0, 30.0]],
        ),
        (
            "a side along a side",
            [[60.0, 0.0], [60.0, 90.0], [80.0, 30.0]],
        ),
        (
            "a side through a corner",
            [[0.0, 20.0], [20.0, 0.0], [0.0, 0.0]],
        ),
        ("no area inside", [[20.0, 20.0], [30.0, 30.0], [40.0, 40.0]]),
        (
            "no area across a side",
            [[0.0, 20.0], [30.0, 20.0], [80.0, 20.0]],
        ),
    ];
    for (name, corners) in outside {
        for turned in [[0, 1, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let mesh = flat(bounds, &turned.map(|at| corners[at]));
            assert_eq!(answer(&mesh), Answer::Nothing, "{name} {turned:?}");
        }
    }
    // One corner on a side and one beyond it: a single whole triangle is left.
    let across = flat(bounds, &[[10.0, 20.0], [30.0, 40.0], [-10.0, 40.0]]);
    let decorations = drawn(&across);
    let NodeKind::Mesh3D {
        vertices, indices, ..
    } = &decorations[0].node.kind
    else {
        panic!("{decorations:?}");
    };
    assert_eq!((vertices.len(), indices.len()), (3, 3));
}

/// Neither rounding while a triangle is cut nor rounding of the node's size
/// may carry a mesh over a surface that begins right at its bounds.
#[test]
fn cut_meshes_stay_within_their_bounds_to_the_last_bit() {
    mesh_hang_guard!("meshes cut at their bounds");
    // A fixed run of numbers from 0 to 1.
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1u64 << 24) as f32
    };
    let mut cut = 0;
    for round in 0..40_000 {
        let mut bounds = [
            next() * 1900.0 - 100.0,
            next() * 1000.0 - 100.0,
            next() * 300.0 + 1.0,
            next() * 300.0 + 1.0,
        ];
        let hair_past = round % 4 == 0;
        if hair_past {
            // Ends close to 0, where a hair is thinnest.
            [bounds[1], bounds[3]] = [-200.0, 200.0 + next()];
        }
        let mut corners: [[f32; 2]; 3] = std::array::from_fn(|_| {
            [0, 1].map(|axis| bounds[axis] + (next() * 3.0 - 1.0) * bounds[axis + 2])
        });
        if hair_past {
            // From well inside to a corner on the right edge and just below
            // the bottom one: what is cut off there rounds to nothing.
            corners[0] = [0, 1].map(|axis| bounds[axis] + next() * 0.5 * bounds[axis + 2]);
            corners[1] = [bounds[0] + bounds[2], (bounds[1] + bounds[3]).next_up()];
        }
        let data = flat(bounds, &corners).data();
        let bytes = Mesh3dBytes {
            descriptor: &data[0].1,
            vertices: &data[1].1,
            indices: &data[2].1,
            lights: &data[3].1,
        };
        let edges = RectF::new(bounds[0], bounds[1], bounds[2], bounds[3]);
        for kind in decode_mesh3d(bytes, 1.0).unwrap() {
            let NodeKind::Mesh3D {
                bounds: node,
                vertices,
                ..
            } = kind
            else {
                panic!("{kind:?}");
            };
            cut += 1;
            for [x, y, _] in vertices.iter().map(|vertex| vertex.pos) {
                assert!(x >= edges.x && x <= edges.right(), "{x} {edges:?}");
                assert!(y >= edges.y && y <= edges.bottom(), "{y} {edges:?}");
            }
            assert!(node.x >= edges.x && node.right() <= edges.right());
            assert!(node.y >= edges.y && node.bottom() <= edges.bottom());
        }
    }
    assert!(cut > 20_000, "{cut} triangles reached into their bounds");
}

#[test]
fn every_colour_of_a_mesh_counts_against_the_frames_fill() {
    mesh_hang_guard!("the fill of a mesh");
    // Two triangles over the whole output for each of eight colours, where the
    // frame may cover it six times.
    let far = OUTPUT_SIZE;
    let square = [
        [0.0, 0.0],
        [far, 0.0],
        [far, far],
        [0.0, 0.0],
        [far, far],
        [0.0, far],
    ];
    let mut mesh = flat([0.0, 0.0, far, far], &square.repeat(FACE_COLORS.len()));
    for (index, corner) in mesh.vertices.iter_mut().enumerate() {
        corner.color = FACE_COLORS[index / square.len()];
    }
    let request = output(1.0, HostProtectedZones::default());
    let (answers, decorations, stats) = drawn_by_world(mesh.data(), &[mesh.call()], request);
    assert_eq!(answers, [Answer::Node]);
    assert_eq!(decorations.len() as u64, SANDBOX_FRAME_FILL_OUTPUTS);
    assert_eq!(
        stats.stripped_over_budget,
        FACE_COLORS.len() - decorations.len()
    );
}

#[test]
fn every_tier_shades_a_mesh_alike_at_every_scale() {
    mesh_hang_guard!("a mesh on every tier");
    let mesh = octahedron(FACE_COLORS);
    let mut unscaled: Option<RenderedFrame> = None;
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let request = output(scale, HostProtectedZones::default());
        let (answers, decorations, _) = drawn_by_world(mesh.data(), &[mesh.call()], request);
        assert_eq!(answers, [Answer::Node]);
        let tree = composed(&decorations, scale);
        let expected = picture(&mut cpu(), &tree, scale);
        let inside = interior(&expected);
        let enough = (2_000.0 * scale * scale) as usize;
        assert!(inside.len() > enough, "{} pixels", inside.len());
        for (name, mut renderer) in [("GLES3", gles()), ("Vulkan", vulkan())] {
            let frame = picture(&mut renderer, &tree, scale);
            for &(x, y) in &inside {
                let (want, got) = (frame_px(&expected, x, y), frame_px(&frame, x, y));
                let apart = (0..4).map(|c| want[c].abs_diff(got[c])).max();
                assert!(
                    apart <= Some(2),
                    "{name} at {scale}: {got:?} instead of {want:?} at {x}, {y}"
                );
            }
        }
        // A larger scale shows more pixels of the very same picture.
        let Some(small) = &unscaled else {
            unscaled = Some(expected);
            continue;
        };
        for (x, y) in interior(small) {
            let want = frame_px(small, x, y);
            // Where the small pixel's middle lies among the large one's.
            let at = [x, y].map(|along| (along as f32 + 0.5) * scale - 0.5);
            let [left, top] = at.map(|along| along as u32);
            let [right, down] = at.map(f32::fract);
            for c in 0..3 {
                let level = |dx, dy| f32::from(frame_px(&expected, left + dx, top + dy)[c]);
                let row = |dy| level(0, dy) * (1.0 - right) + level(1, dy) * right;
                let mean = row(0) * (1.0 - down) + row(1) * down;
                assert!(
                    (mean - f32::from(want[c])).abs() <= 2.0,
                    "{mean} instead of {want:?} at {x}, {y}, enlarged by {scale}"
                );
            }
        }
    }
}

#[test]
fn malformed_meshes_are_refused_with_their_reason() {
    mesh_hang_guard!("malformed meshes");
    type Change = fn(&mut Mesh);
    let cases: [(&str, Answer, Change); 33] = [
        ("two corners", INVALID, |m| m.indices.truncate(2)),
        ("four corners", INVALID, |m| m.indices.truncate(4)),
        ("no triangle", INVALID, |m| m.indices.clear()),
        ("no vertex", INVALID, |m| m.vertices.clear()),
        ("an index past the end", INVALID, |m| m.indices[23] = 24),
        ("a two-coloured triangle", INVALID, |m| {
            m.vertices[1].color ^= 0x100;
        }),
        ("a hidden two-coloured one", INVALID, |m| {
            m.center[0] = 1.0e5;
            m.vertices[1].color ^= 0x100;
        }),
        ("a NaN position", INVALID, |m| {
            m.vertices[5].pos[2] = f32::NAN
        }),
        ("an infinite position", INVALID, |m| {
            m.vertices[5].pos[0] = f32::INFINITY;
        }),
        ("a far position", INVALID, |m| m.vertices[5].pos[0] = 1.1e6),
        ("a NaN normal", INVALID, |m| {
            m.vertices[5].normal[1] = f32::NAN
        }),
        ("no normal", INVALID, |m| m.vertices[5].normal = [0.0; 3]),
        ("a huge normal", INVALID, |m| {
            m.vertices[5].normal[0] = 1.0e30
        }),
        ("an infinite uv", INVALID, |m| {
            m.vertices[5].uv[1] = f32::NEG_INFINITY;
        }),
        ("an unused broken vertex", INVALID, |m| {
            m.vertices[23].pos[0] = f32::NAN;
            m.indices.truncate(3);
        }),
        ("NaN bounds", INVALID, |m| m.bounds[0] = f32::NAN),
        ("infinite bounds", INVALID, |m| m.bounds[2] = f32::INFINITY),
        ("no width", INVALID, |m| m.bounds[2] = 0.0),
        ("a negative height", INVALID, |m| m.bounds[3] = -4.0),
        ("a NaN centre", INVALID, |m| m.center[1] = f32::NAN),
        ("an infinite turn", INVALID, |m| {
            m.rotation[2] = f32::INFINITY
        }),
        ("a NaN roughness", INVALID, |m| m.material[0] = f32::NAN),
        ("a NaN opacity", INVALID, |m| m.material[2] = f32::NAN),
        ("an unknown flag", INVALID, |m| m.flags |= 2),
        ("an unknown light", INVALID, |m| m.lights[0].kind = 2),
        ("a light that goes nowhere", INVALID, |m| {
            m.lights[0].vector = [0.0; 3];
        }),
        ("a NaN light", INVALID, |m| m.lights[1].vector[0] = f32::NAN),
        ("a dark light", INVALID, |m| m.lights[1].intensity = -0.1),
        ("a blinding light", INVALID, |m| {
            m.lights[1].intensity = 65.0
        }),
        ("a NaN radius", INVALID, |m| m.lights[1].radius = f32::NAN),
        ("a negative radius", INVALID, |m| m.lights[1].radius = -1.0),
        ("a fifth light", OVER_BUDGET, |m| {
            m.lights = vec![m.lights[0]; MAX_SANDBOX_MESH3D_LIGHTS + 1];
        }),
        ("nothing wrong", Answer::Node, |m| {
            m.material = [7.0, -7.0, 7.0]
        }),
    ];
    for (name, expected, change) in cases {
        let mut mesh = octahedron(FACE_COLORS);
        change(&mut mesh);
        assert_eq!(answer(&mesh), expected, "{name}");
    }
}

#[test]
fn records_outside_the_modules_memory_are_refused() {
    mesh_hang_guard!("meshes outside memory");
    let mesh = octahedron(FACE_COLORS);
    let good = mesh.call();
    let last = |bytes: usize| MEMORY_END - bytes as u32;
    let cases = [
        MeshCall {
            descriptor: last(SANDBOX_MESH3D_DESCRIPTOR_BYTES) + 1,
            ..good
        },
        MeshCall {
            descriptor: u32::MAX,
            ..good
        },
        MeshCall {
            vertices: (last(24 * SANDBOX_MESH3D_VERTEX_BYTES) + 1, 24),
            ..good
        },
        MeshCall {
            vertices: (u32::MAX - 3, 24),
            ..good
        },
        MeshCall {
            indices: (last(24 * SANDBOX_MESH3D_INDEX_BYTES) + 1, 24),
            ..good
        },
        MeshCall {
            lights: (last(2 * SANDBOX_MESH3D_LIGHT_BYTES) + 1, 2),
            ..good
        },
        MeshCall {
            lights: (MEMORY_END, 1),
            ..good
        },
    ];
    // Counts whose bytes would wrap around are refused before any address is
    // computed, and no lights need no address.
    let wrapping = [
        MeshCall {
            vertices: (VERTICES_AT, u32::MAX),
            ..good
        },
        MeshCall {
            vertices: (VERTICES_AT, u32::MAX / 36 + 2),
            ..good
        },
        MeshCall {
            indices: (INDICES_AT, u32::MAX),
            ..good
        },
        MeshCall {
            lights: (LIGHTS_AT, u32::MAX),
            ..good
        },
    ];
    let unlit = MeshCall {
        lights: (u32::MAX, 0),
        ..good
    };
    let calls = [&cases[..], &wrapping, &[unlit]].concat();
    let request = output(1.0, HostProtectedZones::default());
    let (answers, decorations, _) = drawn_by_world(mesh.data(), &calls, request);
    let expected = [&[BAD_MEMORY; 7][..], &[OVER_BUDGET; 4], &[Answer::Node]].concat();
    assert_eq!(answers, expected);
    assert_eq!(decorations.len(), 4);
}

#[test]
fn a_frame_holds_only_so_much_mesh() {
    mesh_hang_guard!("mesh budgets");
    let mut mesh = octahedron([0x8090_A0FF; 8]);
    mesh.vertices.resize(2049, mesh.vertices[0]);
    mesh.indices = (0..6147).map(|index| index % 24).collect();
    let sized = |vertices: u32, indices: u32| MeshCall {
        vertices: (VERTICES_AT, vertices),
        indices: (INDICES_AT, indices),
        ..mesh.call()
    };
    let answers = |calls: &[MeshCall]| {
        let request = output(1.0, HostProtectedZones::default());
        drawn_by_world(mesh.data(), calls, request).0
    };
    let vertices = answers(&[
        sized(2049, 24),
        sized(24, 6147),
        sized(2048, 24),
        sized(2024, 24),
        sized(25, 24),
        sized(24, 24),
        sized(24, 24),
    ]);
    let node = Answer::Node;
    assert_eq!(
        vertices,
        [
            OVER_BUDGET,
            OVER_BUDGET,
            node,
            node,
            OVER_BUDGET,
            node,
            OVER_BUDGET
        ]
    );
    let indices = answers(&[sized(24, 6144), sized(24, 6144), sized(24, 24)]);
    assert_eq!(indices, [node, node, OVER_BUDGET]);

    // Each colour becomes a node, whether or not it can be seen.
    let colored = |colors: u16| {
        let mut mesh = octahedron(FACE_COLORS);
        let corners = mesh.vertices[..3].to_vec();
        mesh.vertices = (0..colors)
            .flat_map(|color| {
                corners.iter().map(move |corner| Corner {
                    color: u32::from(color) << 16 | 0xFF,
                    ..*corner
                })
            })
            .collect();
        mesh.indices = (0..3 * colors).collect();
        mesh.flags = 0;
        mesh
    };
    let most = MAX_SANDBOX_MESH3D_COLORS as u16;
    assert_eq!(drawn(&colored(most)).len(), MAX_SANDBOX_MESH3D_COLORS);
    assert_eq!(answer(&colored(most + 1)), OVER_BUDGET);
}

#[test]
fn a_frame_without_room_for_every_colour_draws_none_of_the_mesh() {
    mesh_hang_guard!("a mesh on a full frame");
    let mut mesh = octahedron(FACE_COLORS);
    mesh.flags = 0;
    let mut b = WasmBuilder::default();
    let import = import_mesh(&mut b);
    let group = import_emit_group(&mut b);
    b.add_exported_memory(PAGES, Some(PAGES));
    add_data(&mut b, mesh.data());
    let mut body = Vec::new();
    // Eight colours do not fit into the seven places left, but one does.
    for _ in 0..MAX_SANDBOX_NODES - 7 {
        for value in [0.0, 0.0, 0.0, 1.0] {
            op_f32_const(value, &mut body);
        }
        op_i32_const(BACKGROUND, &mut body);
        op_call(group, &mut body);
        op_drop(&mut body);
    }
    for call in [
        mesh.call(),
        MeshCall {
            indices: (INDICES_AT, 3),
            ..mesh.call()
        },
    ] {
        call_mesh(import, &call, &mut body);
        op_drop(&mut body);
    }
    b.add_func(&[], &[], &[], body, Some("tick"));
    let mut sandbox = ThemeSandbox::new(&b.finish(), ThemeSandboxConfig::default()).unwrap();
    let result = sandbox.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    assert!(!result.quarantined);
    let meshes = result
        .decorations
        .iter()
        .filter(|d| matches!(d.node.kind, NodeKind::Mesh3D { .. }));
    assert_eq!(meshes.count(), 1);
}

#[test]
fn a_mesh_goes_whole_into_a_group_of_its_own_layer_only() {
    mesh_hang_guard!("a mesh in a group");
    let mesh = octahedron(FACE_COLORS);
    let mut b = WasmBuilder::default();
    let import = import_mesh(&mut b);
    let group = import_emit_group(&mut b);
    b.add_exported_memory(PAGES, Some(PAGES));
    add_data(&mut b, mesh.data());
    let mut body = Vec::new();
    for value in [5.0, 6.0, 0.0, 1.0] {
        op_f32_const(value, &mut body);
    }
    op_i32_const(BACKGROUND, &mut body);
    op_call(group, &mut body);
    op_drop(&mut body);
    let first = SANDBOX_NODE_ID_BASE as i64;
    // Into the group, into that mesh, into nothing, and from another layer.
    for (parent, layer) in [
        (first, BACKGROUND),
        (first + 1, BACKGROUND),
        (first + 9, BACKGROUND),
        (-1, BACKGROUND),
        (first, FOREGROUND),
    ] {
        let call = MeshCall {
            parent,
            layer,
            ..mesh.call()
        };
        call_mesh(import, &call, &mut body);
        op_drop(&mut body);
    }
    b.add_func(&[], &[], &[], body, Some("tick"));
    let mut sandbox = ThemeSandbox::new(&b.finish(), ThemeSandboxConfig::default()).unwrap();
    let result = sandbox.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    let [group, colors @ ..] = &result.decorations[..] else {
        panic!("nothing was drawn");
    };
    assert_eq!(colors.len(), 4);
    assert!(colors
        .iter()
        .all(|color| color.parent_id == Some(group.node.id)));
    let NodeKind::Group { children, .. } = &group.node.kind else {
        panic!("{group:?}");
    };
    let in_order: Vec<NodeId> = colors.iter().map(|color| color.node.id).collect();
    assert_eq!(children, &in_order);
}

#[test]
fn meshes_follow_the_layers_the_phase_and_the_persons_settings() {
    mesh_hang_guard!("meshes under policies");
    let mesh = octahedron(FACE_COLORS);
    let in_front = MeshCall {
        layer: FOREGROUND,
        ..mesh.call()
    };
    let unknown = MeshCall {
        layer: 3,
        ..mesh.call()
    };
    let calls = [mesh.call(), in_front, unknown];

    // A step draws nothing.
    let stepping = started(
        &world_module(mesh.data(), &calls, true),
        ThemeSandboxConfig::default(),
    );
    let wrong_phase = Answer::Refused(HOST_ERR_WRONG_PHASE);
    assert_eq!(answers(&stepping, 3), [wrong_phase; 3]);

    // Without the overlay permission only the background is open.
    let behind = ThemeSandboxConfig {
        allowed_layers: vec![DecorationLayer::Background],
        ..ThemeSandboxConfig::default()
    };
    let wasm = world_module(mesh.data(), &calls, false);
    let runner = started(&wasm, behind);
    let draw = |runner: &WorldVmRunner, protected: HostProtectedZones| {
        runner.request_output_render(OUTPUT, output(1.0, protected));
        runner.wait_idle();
        runner.latest_snapshot(OUTPUT)
    };
    let snapshot = draw(&runner, HostProtectedZones::default()).unwrap();
    assert_eq!(snapshot.decorations.len(), 4);
    let forbidden = Answer::Refused(HOST_ERR_FORBIDDEN);
    assert_eq!(answers(&runner, 3), [Answer::Node, forbidden, forbidden]);

    // In front, a mesh over a protected surface goes; behind, it stays.
    let runner = started(&wasm, ThemeSandboxConfig::default());
    let mut protected = HostProtectedZones::default();
    protected.push(
        ProtectedZoneKind::HostDialog,
        RectF::new(0.0, 0.0, OUTPUT_SIZE, OUTPUT_SIZE),
    );
    let snapshot = draw(&runner, protected).unwrap();
    assert_eq!(snapshot.stats.stripped_spoof_overlap, 4);
    assert!(snapshot
        .decorations
        .iter()
        .all(|d| d.layer == DecorationLayer::Background));
    assert_eq!(snapshot.decorations.len(), 4);

    for policy in [
        WorldPolicy {
            plane_policy: SandboxPlanePolicy::ExclusiveLock,
            ..WorldPolicy::default()
        },
        WorldPolicy {
            accessibility: AccessibilityOverrides {
                high_contrast: true,
                ..AccessibilityOverrides::default()
            },
            ..WorldPolicy::default()
        },
    ] {
        runner.set_policy(policy);
        assert!(draw(&runner, HostProtectedZones::default()).is_none());
    }
    let mut sandbox = ThemeSandbox::new(
        &tick_module(mesh.data(), &calls),
        ThemeSandboxConfig::default(),
    )
    .unwrap();
    let mut tick = |input: SandboxFrameInput| {
        let result = sandbox.tick(&input, &HostProtectedZones::default());
        assert!(!result.quarantined);
        result.decorations.len()
    };
    assert_eq!(tick(SandboxFrameInput::default()), 8);
    assert_eq!(
        tick(SandboxFrameInput {
            plane_policy: SandboxPlanePolicy::ExclusiveLock,
            ..SandboxFrameInput::default()
        }),
        0
    );
    assert_eq!(
        tick(SandboxFrameInput {
            accessibility: AccessibilityOverrides {
                high_contrast: true,
                ..AccessibilityOverrides::default()
            },
            ..SandboxFrameInput::default()
        }),
        0
    );
}

#[test]
fn a_large_mesh_pays_its_fuel_before_the_host_reads_it() {
    mesh_hang_guard!("a mesh out of fuel");
    let mesh = octahedron(FACE_COLORS);
    // Nothing there can be read, so only the fuel can stop this call.
    let largest = MeshCall {
        vertices: (u32::MAX, MAX_SANDBOX_MESH3D_VERTICES_PER_NODE as u32),
        indices: (u32::MAX, MAX_SANDBOX_MESH3D_INDICES_PER_NODE as u32),
        ..mesh.call()
    };
    let config = |max_fuel_per_frame| ThemeSandboxConfig {
        max_fuel_per_frame,
        ..ThemeSandboxConfig::default()
    };
    let wasm = world_module(mesh.data(), &[largest], false);
    for (fuel, stops) in [(60_000, true), (DEFAULT_FRAME_FUEL, false)] {
        let runner = started(&wasm, config(fuel));
        runner.request_output_render(OUTPUT, output(1.0, HostProtectedZones::default()));
        runner.wait_idle();
        assert_eq!(runner.is_quarantined(), stops);
        if stops {
            assert!(runner.quarantine_reason().unwrap().contains("fuel"));
            assert!(runner.latest_snapshot(OUTPUT).is_none());
        } else {
            assert_eq!(answers(&runner, 1), [BAD_MEMORY]);
        }
    }

    // A mesh drawn before the fuel ran out is not kept either.
    let wasm = tick_module(mesh.data(), &[mesh.call(), largest]);
    let mut sandbox = ThemeSandbox::new(&wasm, config(60_000)).unwrap();
    let result = sandbox.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    assert!(result.quarantined && result.decorations.is_empty());
}

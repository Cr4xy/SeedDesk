//! End-to-end headless render-daemon tests for Phase 3 Slice D0-3a:
//! - 1x session-wide `WorldVmRunner` shared across multiple outputs + wake fd notification
//! - Automatic dispatch between world modules (`world_step` + `world_render_output`) and legacy
//!   (`tick`) modules, with clean shutdown/pruning on theme switch
//! - `WorldStepInput` events, anonymized windows, and `WorldPolicy` lockdowns (`Exclusive`,
//!   `High contrast`, `host_card_shown`, `pointer_withheld`)
//! - `OutputSnapshot` decorations (`SdfBox`, Background decorative `GlyphRun`, `EmittedVectorPath`)
//!   + `DynamicTextureData` -> `ResourceTextureStore` WGSL sampling + cleanup on switch/quarantine
//! - `eval_window_lattice` deforming a live client surface on the daemon with clean plain fallback
//!   on suppression or trap/quarantine
//! - `EmittedSynthVoice` draining onto `FrameReady.synth_voices`, `world_wake_after_ms` reporting,
//!   `ReusedIdle` correctness, and minor-16 backward compatibility.

use seeddesk_core::renderer_protocol::{
    CompositedSurfaceLayer, FrameStatus, RendererMessage, ScenePlaneKind, ThemeBundleTrustMode,
    WireWindowLatticeMode, WireWindowLatticeRequest, WireWindowRect, WireWorldEvent,
    RENDERER_WORLD_VM_MINOR, SHM_ABGR8888_FOURCC,
};
use seeddesk_render::pass3d::MATERIAL_PASS_PRELUDE_WGSL;
use seeddesk_render::sandbox::{
    world_data_texture_resource_id, DecorationLayer, SynthWaveform, WindowLatticeMode,
    WindowLatticeRequest, WorldActivationPolicy, DATA_TEXTURE_TEXEL_BYTES, HOST_MODULE_NAME,
    MAX_FRAME_FUEL, MAX_FRAME_WINDOW_LATTICE_FUEL, MAX_WINDOW_LATTICE_FUEL,
    SANDBOX_VECTOR_COMMAND_BYTES, VECTOR_PATH_EVEN_ODD, VECTOR_PATH_FILL, VECTOR_PATH_STROKE,
    WINDOW_LATTICE_SHADE,
};
use seeddesk_render::theme_bundle::{
    bundle_file_sha256, derive_bundle_shader_id, BundleAsset, BundleAssetKind, BundleFonts,
    BundleMaterial, BundleMaterialRole, BundleWasmModule, InMemoryAssetSource, PreparedThemeBundle,
    Theme, ThemeBundleLoader, ThemeBundleSpec, WasmDecorationLayer, WasmOriginPolicy,
    WasmTrustContext, BUNDLE_SCHEMA,
};
use seeddesk_render::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use seeddesk_render::{RenderTier, SceneRenderer, SceneRendererConfig};
use seeddesk_scene::{NodeId, NodeKind, RectF, SceneDelta, SceneId, SceneNode};

use super::test_support::*;
use super::*;

#[derive(Clone, Copy)]
#[repr(u8)]
enum Wt {
    I32 = 0x7F,
    I64 = 0x7E,
    F32 = 0x7D,
}

struct TestWasmFunc {
    type_idx: u32,
    locals: Vec<(u32, Wt)>,
    body: Vec<u8>,
}

#[derive(Default)]
struct TestWasm {
    types: Vec<(Vec<Wt>, Vec<Wt>)>,
    imports: Vec<(String, String, u32)>,
    funcs: Vec<TestWasmFunc>,
    memories: Vec<(u32, Option<u32>)>,
    exports: Vec<(String, u8, u32)>,
    data: Vec<(i32, Vec<u8>)>,
}

impl TestWasm {
    fn add_type(&mut self, params: &[Wt], results: &[Wt]) -> u32 {
        let idx = self.types.len() as u32;
        self.types.push((params.to_vec(), results.to_vec()));
        idx
    }

    fn import_fn(&mut self, name: &str, params: &[Wt], results: &[Wt]) -> u32 {
        let ty = self.add_type(params, results);
        let idx = self.imports.len() as u32;
        self.imports
            .push((HOST_MODULE_NAME.to_owned(), name.to_owned(), ty));
        idx
    }

    fn add_exported_memory(&mut self, min_pages: u32, max_pages: Option<u32>) {
        let idx = self.memories.len() as u32;
        self.memories.push((min_pages, max_pages));
        self.exports.push(("memory".to_owned(), 0x02, idx));
    }

    fn add_data(&mut self, offset: i32, bytes: Vec<u8>) {
        self.data.push((offset, bytes));
    }

    fn add_func(
        &mut self,
        params: &[Wt],
        results: &[Wt],
        locals: &[(u32, Wt)],
        body: Vec<u8>,
        export: Option<&str>,
    ) -> u32 {
        let ty = self.add_type(params, results);
        let idx = (self.imports.len() + self.funcs.len()) as u32;
        self.funcs.push(TestWasmFunc {
            type_idx: ty,
            locals: locals.to_vec(),
            body,
        });
        if let Some(name) = export {
            self.exports.push((name.to_owned(), 0x00, idx));
        }
        idx
    }

    fn finish(&self) -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        if !self.types.is_empty() {
            let mut sec = Vec::new();
            uleb(self.types.len() as u32, &mut sec);
            for (params, results) in &self.types {
                sec.push(0x60);
                uleb(params.len() as u32, &mut sec);
                for &p in params {
                    sec.push(p as u8);
                }
                uleb(results.len() as u32, &mut sec);
                for &r in results {
                    sec.push(r as u8);
                }
            }
            push_section(1, &sec, &mut out);
        }
        if !self.imports.is_empty() {
            let mut sec = Vec::new();
            uleb(self.imports.len() as u32, &mut sec);
            for (module, name, ty) in &self.imports {
                encode_str(module, &mut sec);
                encode_str(name, &mut sec);
                sec.push(0x00);
                uleb(*ty, &mut sec);
            }
            push_section(2, &sec, &mut out);
        }
        if !self.funcs.is_empty() {
            let mut sec = Vec::new();
            uleb(self.funcs.len() as u32, &mut sec);
            for func in &self.funcs {
                uleb(func.type_idx, &mut sec);
            }
            push_section(3, &sec, &mut out);
        }
        if !self.memories.is_empty() {
            let mut sec = Vec::new();
            uleb(self.memories.len() as u32, &mut sec);
            for &(min_pages, max_pages) in &self.memories {
                match max_pages {
                    None => {
                        sec.push(0x00);
                        uleb(min_pages, &mut sec);
                    }
                    Some(max) => {
                        sec.push(0x01);
                        uleb(min_pages, &mut sec);
                        uleb(max, &mut sec);
                    }
                }
            }
            push_section(5, &sec, &mut out);
        }
        if !self.exports.is_empty() {
            let mut sec = Vec::new();
            uleb(self.exports.len() as u32, &mut sec);
            for (name, kind, idx) in &self.exports {
                encode_str(name, &mut sec);
                sec.push(*kind);
                uleb(*idx, &mut sec);
            }
            push_section(7, &sec, &mut out);
        }
        if !self.funcs.is_empty() {
            let mut sec = Vec::new();
            uleb(self.funcs.len() as u32, &mut sec);
            for func in &self.funcs {
                let mut fn_buf = Vec::new();
                uleb(func.locals.len() as u32, &mut fn_buf);
                for &(count, ty) in &func.locals {
                    uleb(count, &mut fn_buf);
                    fn_buf.push(ty as u8);
                }
                fn_buf.extend_from_slice(&func.body);
                fn_buf.push(0x0B);
                uleb(fn_buf.len() as u32, &mut sec);
                sec.extend_from_slice(&fn_buf);
            }
            push_section(10, &sec, &mut out);
        }
        if !self.data.is_empty() {
            let mut sec = Vec::new();
            uleb(self.data.len() as u32, &mut sec);
            for (offset, bytes) in &self.data {
                sec.push(0x00);
                i32_const(*offset, &mut sec);
                sec.push(0x0B);
                uleb(bytes.len() as u32, &mut sec);
                sec.extend_from_slice(bytes);
            }
            push_section(11, &sec, &mut out);
        }
        out
    }
}

fn push_section(id: u8, payload: &[u8], out: &mut Vec<u8>) {
    out.push(id);
    uleb(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

fn encode_str(s: &str, out: &mut Vec<u8>) {
    uleb(s.len() as u32, out);
    out.extend_from_slice(s.as_bytes());
}

fn uleb(mut v: u32, out: &mut Vec<u8>) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn sleb_i32(mut v: i32, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        let done = (v == 0 && (b & 0x40) == 0) || (v == -1 && (b & 0x40) != 0);
        if done {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn sleb_i64(mut v: i64, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        let done = (v == 0 && (b & 0x40) == 0) || (v == -1 && (b & 0x40) != 0);
        if done {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn i32_const(v: i32, b: &mut Vec<u8>) {
    b.push(0x41);
    sleb_i32(v, b);
}

fn i64_const(v: i64, b: &mut Vec<u8>) {
    b.push(0x42);
    sleb_i64(v, b);
}

fn f32_const(v: f32, b: &mut Vec<u8>) {
    b.push(0x43);
    b.extend_from_slice(&v.to_le_bytes());
}

fn local_get(idx: u32, b: &mut Vec<u8>) {
    b.push(0x20);
    uleb(idx, b);
}

fn local_set(idx: u32, b: &mut Vec<u8>) {
    b.push(0x21);
    uleb(idx, b);
}

fn call(idx: u32, b: &mut Vec<u8>) {
    b.push(0x10);
    uleb(idx, b);
}

const DROP: u8 = 0x1A;
const I32_LOAD: [u8; 3] = [0x28, 2, 0];
const I32_STORE: [u8; 3] = [0x36, 2, 0];
const I32_EQ: u8 = 0x46;
const I32_LT_S: u8 = 0x48;
const I32_ADD: u8 = 0x6A;
const F32_SUB: u8 = 0x93;
const IF: [u8; 2] = [0x04, 0x40];
const ELSE: u8 = 0x05;
const END: u8 = 0x0B;

fn push_vec_cmd(out: &mut Vec<u8>, verb: u32, args: [f32; 6]) {
    out.extend_from_slice(&verb.to_le_bytes());
    for a in args {
        out.extend_from_slice(&a.to_le_bytes());
    }
}

fn prepare_world_bundle(
    name: &str,
    wasm_bytes: Vec<u8>,
    materials: Vec<(String, BundleMaterialRole, String)>,
    text_assets: Vec<(String, String)>,
) -> PreparedThemeBundle {
    let (theme, source) = world_bundle_parts(name, wasm_bytes, materials, text_assets);
    prepare_parts(theme, WasmTrustContext::BuiltInTheme, &source)
}

fn prepare_parts(
    theme: Theme,
    trust: WasmTrustContext,
    source: &InMemoryAssetSource,
) -> PreparedThemeBundle {
    let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
        worker_threads: 1,
        ..ShaderCompileWorkerConfig::default()
    })
    .unwrap();
    let mut probe =
        SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
    ThemeBundleLoader::prepare(theme, trust, source, &worker, &mut probe).unwrap()
}

/// A theme whose bundle's module is `wasm_bytes`, declaring that it bends windows and links
/// controls, and the files
/// it is read from.
fn world_bundle_parts(
    name: &str,
    wasm_bytes: Vec<u8>,
    materials: Vec<(String, BundleMaterialRole, String)>,
    text_assets: Vec<(String, String)>,
) -> (Theme, InMemoryAssetSource) {
    let mut source = InMemoryAssetSource::new();
    source.insert("world.wasm", wasm_bytes.clone());

    let mut bundle_assets = Vec::new();
    for (id, text) in text_assets {
        let path = format!("{id}.txt");
        let bytes = text.into_bytes();
        let sha = bundle_file_sha256(&bytes);
        let len = bytes.len() as u64;
        source.insert(&path, bytes);
        bundle_assets.push(BundleAsset {
            id,
            kind: BundleAssetKind::Text,
            path,
            sha256: sha,
            max_bytes: len.max(16),
        });
    }

    let mut bundle_materials = Vec::new();
    for (id, role, wgsl) in materials {
        let path = format!("{id}.wgsl");
        let sha = bundle_file_sha256(wgsl.as_bytes());
        source.insert(&path, wgsl.into_bytes());
        bundle_materials.push(BundleMaterial {
            id,
            role,
            wgsl_path: path,
            sha256: sha,
            ping_pong_id: None,
            ping_pong_format: None,
            ping_pong_scale: None,
            read_ping_pong_id: None,
            quality_cost: 1,
            kept_under_reduce_motion: false,
            uniforms: [0.0; 16],
            uses_clock: false,
            uses_pointer: false,
            uses_rain: false,
            reads_screen: false,
        });
    }

    let mut theme = Theme::original();
    theme.name = name.to_owned();
    theme.label = name.to_owned();
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: bundle_assets,
        materials: bundle_materials,
        wasm: Some(BundleWasmModule {
            path: "world.wasm".to_owned(),
            sha256: bundle_file_sha256(&wasm_bytes),
            max_fuel_per_frame: MAX_FRAME_FUEL,
            max_memory_bytes: 2 * 64 * 1024,
            origin: WasmOriginPolicy::BuiltIn,
            uses_pointer: false,
            deforms_windows: true,
            chrome_slots: Vec::new(),
            // Told the bar's controls switching, where the broker allows it.
            links_controls: true,
            allowed_layers: vec![
                WasmDecorationLayer::Background,
                WasmDecorationLayer::WindowChromeDecoration,
                WasmDecorationLayer::AmbientForeground,
            ],
        }),
        accent: None,
        background_image: None,
        fonts: BundleFonts::default(),
    });
    (theme, source)
}

fn legacy_tick_wasm(rgba: [f32; 4]) -> Vec<u8> {
    let mut w = TestWasm::default();
    let emit_box = w.import_fn(
        "emit_sdf_box",
        &[
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    let mut body = Vec::new();
    i64_const(0, &mut body);
    for v in [
        0.0, 0.0, 24.0, 24.0, 0.0, rgba[0], rgba[1], rgba[2], rgba[3],
    ] {
        f32_const(v, &mut body);
    }
    i32_const(DecorationLayer::Background as i32, &mut body);
    call(emit_box, &mut body);
    body.push(DROP);
    w.add_func(&[], &[], &[], body, Some("tick"));
    w.finish()
}

fn plain_desktop_scene(seq: u64, size: [f32; 2], with_protected_text: bool) -> SceneDeltaBatch {
    let mut deltas = vec![
        SceneDelta::Reset {
            scene_id: SceneId(1),
        },
        SceneDelta::UpsertNode(solid_box(
            100,
            [0.0, 0.0, size[0], size[1]],
            [0.0, 0.0, 0.0, 0.0],
        )),
        SceneDelta::UpsertNode(group_node(3, vec![100])),
    ];
    let mut root_children = vec![3];
    if with_protected_text {
        deltas.push(SceneDelta::UpsertNode(SceneNode::new(
            NodeId(201),
            NodeKind::ControlAnchorNode {
                control_id: "host:label:0".to_owned(),
                role: "label".to_owned(),
                name: "Protected".to_owned(),
                bounds: RectF::new(16.0, 16.0, 28.0, 28.0),
                source: None,
            },
        )));
        deltas.push(SceneDelta::UpsertNode(group_node(9, vec![201])));
        root_children.push(9);
    }
    deltas.push(SceneDelta::UpsertNode(group_node(
        DESKTOP_ROOT_ID.0,
        root_children,
    )));
    deltas.push(SceneDelta::SetRoot(Some(DESKTOP_ROOT_ID)));
    scene_batch(1, seq, deltas)
}

pub(super) fn register_client_rect(
    harness: &mut RendererTestHarness,
    buffer_id: u64,
    surface_id: u64,
    size: [u32; 2],
    rgba: [u8; 4],
) {
    let memfd = solid_shm_memfd(size, rgba);
    let reply = harness.register_shm_buffer(
        buffer_id,
        surface_id,
        shm_backing(SHM_ABGR8888_FOURCC, size, size[0] * 4),
        &memfd,
    );
    assert!(
        matches!(reply, RendererMessage::ClientBufferStatus { ok: true, .. }),
        "{reply:?}"
    );
}

/// A world that bends every window by the same straight 2 by 2 lattice and does nothing else.
pub(super) fn lattice_world(name: &str, offsets: &[[f32; 2]; 4]) -> PreparedThemeBundle {
    let mut lattice = 0_u32.to_le_bytes().to_vec();
    lattice.extend(
        offsets
            .iter()
            .flatten()
            .flat_map(|along| along.to_le_bytes()),
    );
    let mut w = TestWasm::default();
    w.add_exported_memory(1, Some(1));
    w.add_data(0x0200, lattice);
    w.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    w.add_func(
        &[Wt::I32],
        &[],
        &[],
        Vec::new(),
        Some("world_render_output"),
    );
    let mut answer = Vec::new();
    i32_const(0x0200, &mut answer);
    w.add_func(
        &[
            Wt::I32,
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
            Wt::I32,
        ],
        &[Wt::I32],
        &[],
        answer,
        Some("eval_window_lattice"),
    );
    prepare_world_bundle(name, w.finish(), Vec::new(), Vec::new())
}

/// A module that answers every bend it is asked for, in a theme that declares it bends
/// windows only where `declared`, as the daemon prepares it with `permissions`.
fn bending_world(declared: bool, permissions: ThemeBundlePermissions) -> PreparedThemeBundle {
    let mut w = TestWasm::default();
    w.add_exported_memory(1, Some(1));
    let mut lattice = 0_u32.to_le_bytes().to_vec();
    lattice.extend(
        [[24.0_f32, 0.0]; 4]
            .iter()
            .flatten()
            .flat_map(|along| along.to_le_bytes()),
    );
    w.add_data(0x0200, lattice);
    w.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    w.add_func(
        &[Wt::I32],
        &[],
        &[],
        Vec::new(),
        Some("world_render_output"),
    );
    let mut answer = Vec::new();
    i32_const(0x0200, &mut answer);
    w.add_func(
        &[
            Wt::I32,
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
            Wt::I32,
        ],
        &[Wt::I32],
        &[],
        answer,
        Some("eval_window_lattice"),
    );
    let wasm = w.finish();
    let (mut theme, source) = world_bundle_parts("bender", wasm.clone(), Vec::new(), Vec::new());
    let module = theme.bundle.as_mut().unwrap().wasm.as_mut().unwrap();
    module.deforms_windows = declared;
    module.origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "wasm-src/lib.rs".to_owned(),
        toolchain_pin: "rust-pinned".to_owned(),
        source_sha256: "0".repeat(64),
    };
    super::restrict_bundle(&mut theme, permissions);
    let digest = bundle_file_sha256(&wasm);
    let trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(&digest),
        sighted: true,
    };
    prepare_parts(theme, trust, &source)
}

/// An external theme's module that exports `eval_window_lattice` is asked to bend a window only
/// where its theme declares that it bends windows and the person granted it: never on the
/// manifest's word alone, nor on the grant alone.
#[test]
fn a_repository_module_bends_windows_only_where_declared_and_granted() {
    let request = WindowLatticeRequest {
        window_id_hash: 7,
        // A transition, which needs no pointer to be bent.
        mode: WindowLatticeMode::Open,
        progress: 0.5,
        width: 400.0,
        height: 300.0,
        cols: 2,
        rows: 2,
        toward: None,
    };
    for (declared, deform_windows, bends) in [
        (true, false, false),
        (false, true, false),
        (true, true, true),
    ] {
        let permissions = ThemeBundlePermissions {
            run_module: true,
            draw_overlay: true,
            deform_windows,
            ..ThemeBundlePermissions::default()
        };
        let prepared = bending_world(declared, permissions);
        let declares = prepared
            .theme
            .bundle
            .as_ref()
            .unwrap()
            .wasm
            .as_ref()
            .unwrap();
        assert_eq!(
            declares.deforms_windows, bends,
            "{declared} {deform_windows}"
        );
        let world = prepared.world_module.expect("the module is a world");
        assert_eq!(world.bends_windows(), bends, "{declared} {deform_windows}");

        let runner = seeddesk_render::sandbox::WorldVmRunner::spawn().unwrap();
        runner.set_policy(WorldPolicy {
            allow_window_geometry: true,
            allow_window_deform: true,
            ..WorldPolicy::default()
        });
        runner.install(Some(world));
        runner.advance(1_000.0);
        runner.wait_idle();
        let outcome = runner.eval_window_lattice(request);
        assert_eq!(
            outcome.into_evaluated().is_some(),
            bends,
            "declared {declared}, granted {deform_windows}"
        );
    }
}

/// 1x session-wide `WorldVmRunner` runs a single shared WASM instance across two side-by-side
/// outputs, rings `frame_wake`, and switches cleanly to a legacy `tick`-only theme and Original.
#[test]
fn world_vm_shares_single_state_across_two_outputs_and_switches_cleanly_with_legacy() {
    let mut w = TestWasm::default();
    let emit_box = w.import_fn(
        "emit_sdf_box",
        &[
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    let viewport_x = w.import_fn("host_viewport_x", &[], &[Wt::F32]);
    w.add_exported_memory(1, Some(1));

    // world_step increments shared counter at memory[0].
    let mut step = Vec::new();
    i32_const(0, &mut step);
    i32_const(0, &mut step);
    step.extend(I32_LOAD);
    i32_const(1, &mut step);
    step.push(I32_ADD);
    step.extend(I32_STORE);
    w.add_func(&[], &[], &[], step, Some("world_step"));

    // world_render_output draws one shared bar spanning session x = [56..72), y = [8..32),
    // shifted into each output by `-host_viewport_x()`.
    let mut render = Vec::new();
    i64_const(0, &mut render);
    f32_const(56.0, &mut render);
    call(viewport_x, &mut render);
    render.push(F32_SUB);
    for v in [8.0, 16.0, 24.0, 0.0, 0.9, 0.2, 0.1, 1.0] {
        f32_const(v, &mut render);
    }
    i32_const(DecorationLayer::Background as i32, &mut render);
    call(emit_box, &mut render);
    render.push(DROP);
    w.add_func(&[Wt::I32], &[], &[], render, Some("world_render_output"));

    let world_bundle = prepare_world_bundle("shared-world", w.finish(), Vec::new(), Vec::new());
    assert!(world_bundle.world_module.is_some());
    assert!(world_bundle.module.is_none());

    let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 64, 48), (2, 64, 48)]);
    harness.viewport(1, 0.0, 100);
    harness.viewport(2, 64.0, 100);
    harness.server.stage_prepared_theme_bundle(world_bundle);

    // Frame 1 on output 1 commits the world theme, starts 1x WorldVmRunner, and schedules render.
    let s1 = harness.write_batch(&plain_desktop_scene(1, [128.0, 48.0], false));
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(s1)
            .background([0.05, 0.05, 0.1, 1.0]),
    );
    assert!(harness.server.world_vm.is_active());
    assert!(!harness.server.theme_module.is_active());

    // Frame 1 on output 2 at the same timestamp requests output 2's render without stepping twice.
    let _ = harness.submit(
        FrameRequest::new(2)
            .at(1_000_000_000)
            .background([0.05, 0.05, 0.1, 1.0]),
    );
    harness.server.wait_for_theme_module();

    // Shared WorldVmRunner must have executed exactly 1 world_step across both outputs and
    // signaled the shared frame_wake fd.
    let calls = harness.server.world_vm.call_counts();
    assert_eq!(
        calls.steps, 1,
        "1x session-wide world_step must run once for both outputs, got {calls:?}"
    );
    assert_eq!(calls.renders, 2);
    let wake_fd = harness
        .frame_wake
        .as_ref()
        .expect("minor 17 daemon hands over frame_wake fd");
    assert!(
        seeddesk_wait::ready(
            wake_fd.as_fd(),
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap(),
        "WorldVmRunner completion must signal shared frame_wake fd"
    );

    // Frame 2 on both outputs composites the freshly finished OutputSnapshots.
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_016_000_000)
            .background([0.05, 0.05, 0.1, 1.0]),
    );
    let _ = harness.submit(
        FrameRequest::new(2)
            .at(1_016_000_000)
            .background([0.05, 0.05, 0.1, 1.0]),
    );

    // Output 1 right edge (x = 60, y = 20) and Output 2 left edge (x = 4, y = 20) must both show
    // the shared red bar, while Output 1 left (x = 4) and Output 2 right (x = 60) stay dark blue.
    assert!(
        harness.pixel(1, 60, 20)[0] > 200,
        "output 1 right edge: {:?}",
        harness.pixel(1, 60, 20)
    );
    assert!(
        harness.pixel(2, 4, 20)[0] > 200,
        "output 2 left edge: {:?}",
        harness.pixel(2, 4, 20)
    );
    assert!(harness.pixel(1, 4, 20)[0] < 30);
    assert!(harness.pixel(2, 60, 20)[0] < 30);

    // Switch to a legacy `tick`-only theme: world_vm must shut down and theme_module take over.
    let legacy_bundle = prepare_world_bundle(
        "legacy-tick",
        legacy_tick_wasm([0.1, 0.85, 0.2, 1.0]),
        Vec::new(),
        Vec::new(),
    );
    assert!(legacy_bundle.module.is_some());
    assert!(legacy_bundle.world_module.is_none());
    harness.server.stage_prepared_theme_bundle(legacy_bundle);
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(2_000_000_000)
            .background([0.05, 0.05, 0.1, 1.0]),
    );
    assert!(!harness.server.world_vm.is_active());
    assert!(harness.server.theme_module.is_active());
    harness.server.wait_for_theme_module();
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(2_016_000_000)
            .background([0.05, 0.05, 0.1, 1.0]),
    );
    assert!(
        harness.pixel(1, 10, 10)[1] > 190,
        "legacy tick box must paint green: {:?}",
        harness.pixel(1, 10, 10)
    );
    assert!(
        harness.pixel(1, 60, 20)[0] < 30,
        "previous world decoration must vanish after switch"
    );

    // Switch to Original: both runners shut down cleanly.
    harness.stage_theme("original", None, ThemeBundleTrustMode::Clear);
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(3_000_000_000)
            .background([0.05, 0.05, 0.1, 1.0]),
    );
    assert!(!harness.server.world_vm.is_active());
    assert!(!harness.server.theme_module.is_active());
}

/// World module rendering `EmittedVectorPath` (even-odd + anti-spoof strip), Background
/// decorative `GlyphRun` from a bundled text asset, and `DynamicTextureData` ->
/// `ResourceTextureStore` sampled by a WGSL `MaterialPass`, verified on both CPU and Vulkan tiers
/// plus `SubmitCapture` and cleanup on theme switch / Exclusive / High contrast.
#[test]
fn world_vm_renders_vector_paths_background_text_and_dynamic_data_textures_with_cleanup() {
    let theme_name = "world-visuals";
    let shader_id = derive_bundle_shader_id(theme_name, "world-data-mat");
    let wgsl = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let d = load_input0(vec2<f32>(0.0, 0.0));
    return vec4<f32>(clamp(d.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}}
"
    );

    // Build path commands at 0x0100: even-odd hollow square outer [4..52], hole [18..38].
    let mut vec_cmds = Vec::new();
    push_vec_cmd(&mut vec_cmds, 0, [4.0, 4.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut vec_cmds, 1, [52.0, 4.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut vec_cmds, 1, [52.0, 52.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut vec_cmds, 1, [4.0, 52.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut vec_cmds, 4, [0.0; 6]);
    push_vec_cmd(&mut vec_cmds, 0, [18.0, 18.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut vec_cmds, 1, [38.0, 18.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut vec_cmds, 1, [38.0, 38.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut vec_cmds, 1, [18.0, 38.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut vec_cmds, 4, [0.0; 6]);
    let vec_count = (vec_cmds.len() / SANDBOX_VECTOR_COMMAND_BYTES) as i32;

    // Foreground spoof path at 0x0400 overlapping the protected zone [16..44].
    let mut spoof_cmds = Vec::new();
    push_vec_cmd(&mut spoof_cmds, 0, [20.0, 20.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut spoof_cmds, 1, [36.0, 20.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut spoof_cmds, 1, [36.0, 36.0, 0.0, 0.0, 0.0, 0.0]);
    push_vec_cmd(&mut spoof_cmds, 4, [0.0; 6]);
    let spoof_count = (spoof_cmds.len() / SANDBOX_VECTOR_COMMAND_BYTES) as i32;

    // Dynamic texture texels: step 1 writes green [0.1, 0.9, 0.2, 1.0] (0x0500),
    // step >= 2 writes magenta [0.9, 0.15, 0.85, 1.0] (0x0520).
    let mut tex_v1 = Vec::new();
    for v in [0.1f32, 0.9, 0.2, 1.0] {
        tex_v1.extend_from_slice(&v.to_le_bytes());
    }
    let mut tex_v2 = Vec::new();
    for v in [0.9f32, 0.15, 0.85, 1.0] {
        tex_v2.extend_from_slice(&v.to_le_bytes());
    }

    let mut w = TestWasm::default();
    let frame_seq = w.import_fn("host_frame_seq", &[], &[Wt::I64]);
    let write_tex = w.import_fn(
        "write_data_texture",
        &[Wt::I32, Wt::I32, Wt::I32, Wt::I32, Wt::I32],
        &[Wt::I32],
    );
    let read_text = w.import_fn(
        "host_read_text_asset",
        &[Wt::I32, Wt::I32, Wt::I32, Wt::I32],
        &[Wt::I32],
    );
    let emit_text = w.import_fn(
        "host_emit_background_text",
        &[
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
            Wt::I32,
            Wt::I32,
        ],
        &[Wt::I32],
    );
    let emit_vector = w.import_fn(
        "emit_vector_path",
        &[
            Wt::I32,
            Wt::I32,
            Wt::I32,
            Wt::I32,
            Wt::I32,
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
        ],
        &[Wt::I32],
    );
    let emit_mat = w.import_fn(
        "emit_material_pass",
        &[
            Wt::I64,
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I64,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    w.add_exported_memory(1, Some(1));
    w.add_data(0x0100, vec_cmds);
    w.add_data(0x0400, spoof_cmds);
    w.add_data(0x0500, tex_v1);
    w.add_data(0x0520, tex_v2);

    // world_step: read bundled text asset 0 into 0x0600, store its byte length at 0x0000,
    // and write slot 0 data texture (v1 on step 1, v2 on step >= 2).
    let mut step = Vec::new();
    i32_const(0, &mut step);
    for v in [0, 0, 0x0600, 64] {
        i32_const(v, &mut step);
    }
    call(read_text, &mut step);
    step.extend(I32_STORE);
    i32_const(0, &mut step);
    i32_const(1, &mut step);
    i32_const(1, &mut step);
    i32_const(0x0520, &mut step);
    i32_const(0x0500, &mut step);
    call(frame_seq, &mut step);
    step.extend([0x42, 0x01, 0x55, 0x1B]); // i64.const 1; i64.gt_s; select
    i32_const(DATA_TEXTURE_TEXEL_BYTES as i32, &mut step);
    call(write_tex, &mut step);
    step.push(DROP);
    w.add_func(&[], &[], &[], step, Some("world_step"));

    // world_render_output: emit even-odd vector path, foreground spoof path, background text line
    // at (60, 4), and MaterialPass at (64, 32, 48, 32) sampling slot 0 data texture.
    let mut render = Vec::new();
    for v in [
        DecorationLayer::Background as i32,
        0x0100,
        vec_count,
        (VECTOR_PATH_FILL | VECTOR_PATH_STROKE | VECTOR_PATH_EVEN_ODD) as i32,
        0xE030_20FFu32 as i32,
        0x2080_F0FFu32 as i32,
    ] {
        i32_const(v, &mut render);
    }
    for v in [2.0, 4.0, 1.0] {
        f32_const(v, &mut render);
    }
    call(emit_vector, &mut render);
    render.push(DROP);

    // Foreground spoof attempt (must be stripped by anti-spoof protected zone).
    for v in [
        DecorationLayer::AmbientForeground as i32,
        0x0400,
        spoof_count,
        VECTOR_PATH_FILL as i32,
        0xFFFF_00FFu32 as i32,
        0,
    ] {
        i32_const(v, &mut render);
    }
    for v in [0.0, 4.0, 1.0] {
        f32_const(v, &mut render);
    }
    call(emit_vector, &mut render);
    render.push(DROP);

    // Background text at (60, 4), 20 px white ink.
    i32_const(DecorationLayer::Background as i32, &mut render);
    for v in [60.0, 4.0, 20.0] {
        f32_const(v, &mut render);
    }
    i32_const(0xFFFF_FFFFu32 as i32, &mut render);
    i32_const(0x0600, &mut render);
    i32_const(0, &mut render);
    render.extend(I32_LOAD);
    call(emit_text, &mut render);
    render.push(DROP);

    // MaterialPass at (64, 32, 48, 32) on Background sampling dynamic data texture slot 0.
    i64_const(0, &mut render);
    i64_const(shader_id.0 as i64, &mut render);
    for v in [64.0, 32.0, 48.0, 32.0, 0.0, 0.0, 0.0, 0.0] {
        f32_const(v, &mut render);
    }
    i64_const(0, &mut render);
    i32_const(DecorationLayer::Background as i32, &mut render);
    call(emit_mat, &mut render);
    render.push(DROP);
    w.add_func(&[Wt::I32], &[], &[], render, Some("world_render_output"));

    let wasm_bytes = w.finish();
    let slot0_id = world_data_texture_resource_id(0).unwrap();

    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut cfg = test_server_config(tier, "world-visuals-test");
        cfg.pipeline_preparation = seeddesk_render::PipelinePreparation::OnFirstUse;
        let mut harness = RendererTestHarness::with_config(cfg, &[(1, 128, 72, 60_000)]);
        harness.server.world_vm_draws_its_own_frame = true;

        let bundle = prepare_world_bundle(
            theme_name,
            wasm_bytes.clone(),
            vec![(
                "world-data-mat".to_owned(),
                BundleMaterialRole::SurfaceMaterial,
                wgsl.clone(),
            )],
            vec![("poem".to_owned(), "WXYZ".to_owned())],
        );
        harness.server.stage_prepared_theme_bundle(bundle);

        let batch = plain_desktop_scene(1, [128.0, 72.0], true);
        let slice = harness.write_batch(&batch);
        let bg = [0.04f32, 0.05, 0.08, 1.0];
        let reply = harness.submit(
            FrameRequest::new(1)
                .at(1_000_000_000)
                .slice(slice)
                .background(bg),
        );
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));

        // 1. Even-odd outer ring at (10, 28) is filled red; hole center (28, 28) stays dark
        //    background (proving even-odd rule + foreground yellow spoof path stripped).
        let ring = harness.pixel(1, 10, 28);
        assert!(
            ring[0] > 190 && ring[1] < 90,
            "{tier:?} even-odd ring: {ring:?}"
        );
        let hole = harness.pixel(1, 28, 28);
        assert!(
            hole[0] < 25 && hole[1] < 25 && hole[2] < 35,
            "{tier:?} even-odd hole (and stripped spoof): {hole:?}"
        );

        // 2. Background decorative text "WXYZ" at (60..124, 4..28) must paint white ink on frame 1.
        let harness_ref = &harness;
        let text_ink: usize = (4..28u32)
            .flat_map(|y| (60..124u32).map(move |x| harness_ref.pixel(1, x, y)))
            .filter(|p| p[0] > 150 && p[1] > 150 && p[2] > 150)
            .count();
        assert!(
            text_ink >= 20,
            "{tier:?}: expected visible background glyph ink pixels, got {text_ink}"
        );

        // 3. Dynamic data texture slot 0 is registered in ResourceTextureStore and sampled as green.
        assert!(harness
            .renderer()
            .resource_textures()
            .get(slot0_id)
            .is_some());
        let mat_v1 = harness.pixel(1, 88, 48);
        assert!(
            mat_v1[1] > 200 && mat_v1[0] < 50,
            "{tier:?} slot 0 v1 green: {mat_v1:?}"
        );

        // 4. SubmitCapture(composite_desktop: true) includes the sanitized world decorations and
        //    omits them cleanly under high_contrast.
        let cap_stride = 128 * 4;
        let cap_size = (cap_stride * 72) as usize;
        let cap_memfd = SealedMemfd::create("world-cap", cap_size, true).unwrap();
        let cap_reply = harness.send(
            RendererMessage::SubmitCapture {
                output_id: 1,
                width: 128,
                height: 72,
                ring_slice: RingSlice::EMPTY,
                background_rgba: bg,
                output_stride: cap_stride,
                output_size_bytes: cap_size as u64,
                target_present_ns: 1_000_000_000,
                pointer_pos: [0.0, 0.0],
                reduce_motion: false,
                high_contrast: false,
                screen_effects_off: false,
                host_card_shown: false,
                composite_desktop: true,
            },
            vec![cap_memfd.try_clone_fd().unwrap()],
        );
        assert!(matches!(
            cap_reply,
            RendererMessage::CaptureReady { ok: true, .. }
        ));
        let cap_px = |x: u32, y: u32| -> [u8; 4] {
            let off = ((y * 128 + x) * 4) as usize;
            cap_memfd.as_slice()[off..off + 4].try_into().unwrap()
        };
        assert!(
            cap_px(10, 28)[0] > 190 && cap_px(88, 48)[1] > 200,
            "{tier:?} capture should contain vector ring + data-texture pass"
        );
        assert!(
            cap_px(28, 28)[0] < 25,
            "{tier:?} capture must keep spoof path stripped"
        );

        let hc_memfd = SealedMemfd::create("world-cap-hc", cap_size, true).unwrap();
        let hc_reply = harness.send(
            RendererMessage::SubmitCapture {
                output_id: 1,
                width: 128,
                height: 72,
                ring_slice: RingSlice::EMPTY,
                background_rgba: bg,
                output_stride: cap_stride,
                output_size_bytes: cap_size as u64,
                target_present_ns: 1_000_000_000,
                pointer_pos: [0.0, 0.0],
                reduce_motion: false,
                high_contrast: true,
                screen_effects_off: false,
                host_card_shown: false,
                composite_desktop: true,
            },
            vec![hc_memfd.try_clone_fd().unwrap()],
        );
        assert!(matches!(
            hc_reply,
            RendererMessage::CaptureReady { ok: true, .. }
        ));
        let hc_off = ((28 * 128 + 10) * 4) as usize;
        assert!(
            hc_memfd.as_slice()[hc_off] < 25,
            "{tier:?} high-contrast capture must omit world decorations"
        );

        // 5. Trigger step 2 via WorldStepInput -> slot 0 data texture updates to magenta.
        harness.post(RendererMessage::WorldStepInput {
            now_ms: None,
            events: vec![WireWorldEvent::ControlStateChanged {
                control_id: 1,
                value: 1.0,
            }],
            windows: Vec::new(),
            lattice_requests: Vec::new(),
            audio_enabled: false,
            allow_window_geometry: false,
            allow_window_deform: false,
            pointer_withheld: false,
            host_card_shown: false,
            chrome_slots: Vec::new(),
            allow_link_controls: true,
            allow_window_title_slots: false,
        });
        let _ = harness.submit(FrameRequest::new(1).at(1_016_000_000).background(bg));
        let mat_v2 = harness.pixel(1, 88, 48);
        assert!(
            mat_v2[0] > 200 && mat_v2[2] > 190 && mat_v2[1] < 60,
            "{tier:?} slot 0 v2 magenta: {mat_v2:?}"
        );

        // 6. Exclusive plane and High contrast prune data textures immediately from
        //    ResourceTextureStore; switching to Original prunes them permanently.
        let _ = harness.submit(
            FrameRequest::new(1)
                .plane(ScenePlaneKind::Exclusive)
                .at(2_000_000_000)
                .background(bg),
        );
        assert!(
            harness
                .renderer()
                .resource_textures()
                .get(slot0_id)
                .is_none(),
            "{tier:?}: Exclusive plane must prune world data textures"
        );

        let _ = harness.submit(FrameRequest::new(1).at(2_016_000_000).background(bg));
        assert!(harness
            .renderer()
            .resource_textures()
            .get(slot0_id)
            .is_some());

        let _ = harness.submit(
            FrameRequest::new(1)
                .at(2_032_000_000)
                .high_contrast(true)
                .background(bg),
        );
        assert!(
            harness
                .renderer()
                .resource_textures()
                .get(slot0_id)
                .is_none(),
            "{tier:?}: High contrast must prune world data textures"
        );

        let _ = harness.submit(FrameRequest::new(1).at(2_048_000_000).background(bg));
        assert!(harness
            .renderer()
            .resource_textures()
            .get(slot0_id)
            .is_some());

        harness.stage_theme("original", None, ThemeBundleTrustMode::Clear);
        let _ = harness.submit(FrameRequest::new(1).at(3_000_000_000).background(bg));
        assert!(
            harness
                .renderer()
                .resource_textures()
                .get(slot0_id)
                .is_none(),
            "{tier:?}: switching to Original must prune world data textures"
        );
    }
}

/// Tests `WorldStepInput` events, anonymized window rects (filtering minimized windows),
/// `WorldPolicy` lockdowns (`host_card_shown`, `pointer_withheld`, `High contrast`, `Exclusive`),
/// and `eval_window_lattice` deforming a live client surface on the daemon (plus plain fallback
/// on suppression and trap/quarantine).
#[test]
fn world_vm_events_windows_policy_lockdowns_and_eval_window_lattice() {
    // 5x2 pleated control lattice stored at 0x0200 in linear memory:
    // flags = WINDOW_LATTICE_SHADE (no smooth), 10 offsets (dx, dy), 10 shades.
    let mut lattice_bytes = Vec::new();
    lattice_bytes.extend_from_slice(&WINDOW_LATTICE_SHADE.to_le_bytes());
    let row_offsets: [[f32; 2]; 5] = [
        [0.0, -10.0],
        [0.0, 12.0],
        [0.0, -10.0],
        [0.0, 12.0],
        [0.0, -10.0],
    ];
    for _ in 0..2 {
        for [dx, dy] in row_offsets {
            lattice_bytes.extend_from_slice(&dx.to_le_bytes());
            lattice_bytes.extend_from_slice(&dy.to_le_bytes());
        }
    }
    let row_shade: [f32; 5] = [-0.55, 0.55, -0.55, 0.55, -0.55];
    for _ in 0..2 {
        for s in row_shade {
            lattice_bytes.extend_from_slice(&s.to_le_bytes());
        }
    }

    let mut w = TestWasm::default();
    let win_count = w.import_fn("host_window_count", &[], &[Wt::I32]);
    let event_count = w.import_fn("host_event_count", &[], &[Wt::I32]);
    let event_kind = w.import_fn("host_event_kind", &[Wt::I32], &[Wt::I32]);
    let emit_box = w.import_fn(
        "emit_sdf_box",
        &[
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    w.add_exported_memory(1, Some(1));
    w.add_data(0x0200, lattice_bytes);

    // world_step:
    // memory[0] = host_window_count()
    // memory[4] += count of PointerMoved (kind 4) events seen
    let mut step = Vec::new();
    i32_const(0, &mut step);
    call(win_count, &mut step);
    step.extend(I32_STORE);
    // loop i = 0..host_event_count()
    i32_const(0, &mut step);
    local_set(0, &mut step);
    step.extend([0x02, 0x40, 0x03, 0x40]); // block { loop {
    local_get(0, &mut step);
    call(event_count, &mut step);
    step.extend([I32_LT_S, 0x45, 0x0D, 1]); // if !(i < count) break
    local_get(0, &mut step);
    call(event_kind, &mut step);
    i32_const(4, &mut step); // PointerMoved
    step.push(I32_EQ);
    step.extend(IF);
    i32_const(4, &mut step);
    i32_const(4, &mut step);
    step.extend(I32_LOAD);
    i32_const(1, &mut step);
    step.push(I32_ADD);
    step.extend(I32_STORE);
    step.push(END);
    local_get(0, &mut step);
    i32_const(1, &mut step);
    step.push(I32_ADD);
    local_set(0, &mut step);
    step.extend([0x0C, 0, END, END]);
    w.add_func(&[], &[], &[(1, Wt::I32)], step, Some("world_step"));

    // world_render_output:
    // - If memory[0] == 1 (1 visible window exposed), draw green indicator at (2, 2, 6, 6).
    // - If memory[4] > 0 (pointer event received), draw red indicator at (2, 70, 6, 6).
    let mut render = Vec::new();
    i32_const(0, &mut render);
    render.extend(I32_LOAD);
    i32_const(1, &mut render);
    render.push(I32_EQ);
    render.extend(IF);
    i64_const(0, &mut render);
    for v in [2.0, 2.0, 6.0, 6.0, 0.0, 0.1, 0.9, 0.2, 1.0] {
        f32_const(v, &mut render);
    }
    i32_const(DecorationLayer::Background as i32, &mut render);
    call(emit_box, &mut render);
    render.push(DROP);
    render.push(END);

    i32_const(4, &mut render);
    render.extend(I32_LOAD);
    i32_const(0, &mut render);
    render.push(0x4A); // i32.gt_s
    render.extend(IF);
    i64_const(0, &mut render);
    for v in [2.0, 70.0, 6.0, 6.0, 0.0, 0.95, 0.1, 0.1, 1.0] {
        f32_const(v, &mut render);
    }
    i32_const(DecorationLayer::Background as i32, &mut render);
    call(emit_box, &mut render);
    render.push(DROP);
    render.push(END);
    w.add_func(&[Wt::I32], &[], &[], render, Some("world_render_output"));

    // eval_window_lattice(window_id_hash, mode, progress, width, height, cols, rows) -> ptr:
    // Traps when window_id_hash == 999, otherwise returns the pleated lattice at 0x0200.
    let mut lat = Vec::new();
    local_get(0, &mut lat);
    i32_const(999, &mut lat);
    lat.push(I32_EQ);
    lat.extend(IF);
    lat.push(0x00); // unreachable (trap!)
    lat.push(END);
    i32_const(0x0200, &mut lat);
    w.add_func(
        &[
            Wt::I32,
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
            Wt::I32,
        ],
        &[Wt::I32],
        &[],
        lat,
        Some("eval_window_lattice"),
    );

    let bundle = prepare_world_bundle("world-lattice", w.finish(), Vec::new(), Vec::new());
    let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 96, 80)]);
    harness.server.world_vm_draws_its_own_frame = true;
    harness.server.stage_prepared_theme_bundle(bundle);

    let client_rgba = [120u8, 128, 140, 255];
    let bg = [0.05f32, 0.08, 0.35, 1.0];
    let win_bounds = [16.0, 16.0, 64.0, 48.0];
    register_client_rect(&mut harness, 10, 500, [64, 48], client_rgba);
    harness.surfaces(
        1,
        ScenePlaneKind::Normal,
        false,
        vec![surface_placement(
            500,
            10,
            win_bounds,
            CompositedSurfaceLayer::Window,
            false,
        )],
    );

    // First step: pointer_withheld=true, allow_window_geometry=true, 1 visible + 1 minimized
    // window, Drag lattice request (must be withheld while pointer_withheld=true!).
    let slice = harness.write_batch(&plain_desktop_scene(1, [96.0, 80.0], false));
    harness.post(RendererMessage::WorldStepInput {
        now_ms: None,
        events: vec![WireWorldEvent::PointerMoved {
            pos: [40.0, 40.0],
            vel: [1.0, 0.0],
            timestamp_ms: 1000.0,
        }],
        windows: vec![
            WireWindowRect {
                id: 500,
                rect: win_bounds,
                focused: true,
                minimized: false,
                workspace_idx: 0,
            },
            WireWindowRect {
                id: 501,
                rect: [0.0, 0.0, 40.0, 40.0],
                focused: false,
                minimized: true,
                workspace_idx: 0,
            },
        ],
        lattice_requests: vec![WireWindowLatticeRequest {
            surface_id: 500,
            window_id_hash: 42,
            mode: WireWindowLatticeMode::Drag,
            progress: 0.5,
            lattice: [5, 2],
            toward: None,
        }],
        audio_enabled: false,
        allow_window_geometry: true,
        allow_window_deform: true,
        pointer_withheld: true,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(slice)
            .background(bg),
    );
    // Visible window count == 1 (minimized filtered out) -> green indicator at (4, 4).
    assert!(
        harness.pixel(1, 4, 4)[1] > 190,
        "expected visible window count == 1 indicator: {:?}",
        harness.pixel(1, 4, 4)
    );
    // Pointer was withheld -> red indicator at (4, 72) stays off, and live Drag deform stays flat!
    assert!(
        harness.pixel(1, 4, 72)[0] < 30,
        "pointer event must be withheld: {:?}",
        harness.pixel(1, 4, 72)
    );
    assert!(
        harness.pixel(1, 48, 11)[0] < 35,
        "live Drag lattice must stay flat while pointer_withheld=true: {:?}",
        harness.pixel(1, 48, 11)
    );

    // Now release pointer_withheld=false -> pointer arrives AND eval_window_lattice bends surface 500!
    harness.post(RendererMessage::WorldStepInput {
        now_ms: None,
        events: vec![WireWorldEvent::PointerMoved {
            pos: [42.0, 40.0],
            vel: [2.0, 0.0],
            timestamp_ms: 1016.0,
        }],
        windows: vec![WireWindowRect {
            id: 500,
            rect: win_bounds,
            focused: true,
            minimized: false,
            workspace_idx: 0,
        }],
        lattice_requests: vec![WireWindowLatticeRequest {
            surface_id: 500,
            window_id_hash: 42,
            mode: WireWindowLatticeMode::Drag,
            progress: 0.5,
            lattice: [5, 2],
            toward: None,
        }],
        audio_enabled: false,
        allow_window_geometry: true,
        allow_window_deform: true,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    let _ = harness.submit(FrameRequest::new(1).at(1_016_000_000).background(bg));
    assert!(
        harness.pixel(1, 4, 72)[0] > 200,
        "pointer event should reach world once unwithheld: {:?}",
        harness.pixel(1, 4, 72)
    );
    // Pleated ridge at (48, 11) rises above unbent top edge y=16; valley at (32, 18) exposes bg.
    let ridge_above = harness.pixel(1, 48, 11);
    let valley_bg = harness.pixel(1, 32, 18);
    assert!(
        ridge_above[0] > 140 && ridge_above[1] > 140,
        "eval_window_lattice must bend client surface ridge above top edge: {ridge_above:?}"
    );
    assert!(
        valley_bg[0] < 35 && valley_bg[2] > 60,
        "eval_window_lattice valley must expose backdrop: {valley_bg:?}"
    );

    // host_card_shown=true must immediately restore plain unbent window and hide window geometry.
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_032_000_000)
            .host_card_shown(true)
            .background(bg),
    );
    assert!(
        harness.pixel(1, 48, 11)[0] < 35
            && (i32::from(harness.pixel(1, 32, 18)[0]) - 120).abs() <= 2,
        "host_card_shown must restore plain unbent window: above={:?}, body={:?}",
        harness.pixel(1, 48, 11),
        harness.pixel(1, 32, 18)
    );

    // High contrast must also restore plain unbent window and suppress world decorations.
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_048_000_000)
            .high_contrast(true)
            .background(bg),
    );
    assert!(
        harness.pixel(1, 48, 11)[0] < 35 && harness.pixel(1, 4, 4)[1] < 40,
        "high_contrast must flatten window and suppress world decorations"
    );

    // Triggering a trap inside eval_window_lattice (window_id_hash=999) must quarantine the world
    // and fall back cleanly to the plain unbent client window.
    harness.post(RendererMessage::WorldStepInput {
        now_ms: None,
        events: Vec::new(),
        windows: vec![WireWindowRect {
            id: 500,
            rect: win_bounds,
            focused: true,
            minimized: false,
            workspace_idx: 0,
        }],
        lattice_requests: vec![WireWindowLatticeRequest {
            surface_id: 500,
            window_id_hash: 999,
            mode: WireWindowLatticeMode::Open,
            progress: 0.5,
            lattice: [5, 2],
            toward: None,
        }],
        audio_enabled: false,
        allow_window_geometry: true,
        allow_window_deform: true,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    let trap_reply = harness.submit(FrameRequest::new(1).at(1_064_000_000).background(bg));
    assert!(matches!(
        trap_reply,
        RendererMessage::FrameReady {
            status: FrameStatus::Rendered,
            world_wake_after_ms: None,
            ..
        }
    ));
    assert!(harness.server.world_vm.is_quarantined());
    assert!(
        harness.pixel(1, 48, 11)[0] < 35 && (i32::from(harness.pixel(1, 32, 18)[0]) - 120).abs() <= 2,
        "trapping eval_window_lattice must fall back cleanly to plain window: above={:?}, body={:?}",
        harness.pixel(1, 48, 11),
        harness.pixel(1, 32, 18)
    );
}

/// Tests `EmittedSynthVoice` draining into `FrameReady.synth_voices`, `world_wake_after_ms`
/// reporting (`Some(0)`, `Some(ms)`, `None`), suppression on `Exclusive` / `!audio_enabled`,
/// `ReusedIdle` never dropping pending voices or hiding fresh `OutputSnapshot` generations,
/// and minor-16 peer compatibility.
/// A world that answers controls 1 to 5 (sounds, wakes, and turning its box from red to blue
/// for control 4) and draws one box.
fn audio_world_wasm() -> Vec<u8> {
    let mut w = TestWasm::default();
    let event_count = w.import_fn("host_event_count", &[], &[Wt::I32]);
    let event_kind = w.import_fn("host_event_kind", &[Wt::I32], &[Wt::I32]);
    let event_id = w.import_fn("host_event_id", &[Wt::I32], &[Wt::I64]);
    let next_wake = w.import_fn("host_set_next_wake_ms", &[Wt::I32], &[]);
    let synth = w.import_fn(
        "audio_play_synth",
        &[
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
        ],
        &[Wt::I32],
    );
    let emit_box = w.import_fn(
        "emit_sdf_box",
        &[
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    w.add_exported_memory(1, Some(1));

    // world_step inspects ControlStateChanged (kind == 6) control_id:
    //   1 -> play 2 synth voices + host_set_next_wake_ms(250)
    //   2 -> host_set_next_wake_ms(0) (Immediate)
    //   3 -> stay Idle
    //   4 -> toggle memory[0] color flag (visual change!)
    //   5 -> play 1 synth voice WITHOUT changing memory[0]
    let mut step = Vec::new();
    i32_const(0, &mut step);
    local_set(0, &mut step);
    step.extend([0x02, 0x40, 0x03, 0x40]);
    local_get(0, &mut step);
    call(event_count, &mut step);
    step.extend([I32_LT_S, 0x45, 0x0D, 1]);
    local_get(0, &mut step);
    call(event_kind, &mut step);
    i32_const(6, &mut step);
    step.push(I32_EQ);
    step.extend(IF);
    local_get(0, &mut step);
    call(event_id, &mut step);
    step.push(0xA7); // i32.wrap_i64
    local_set(1, &mut step);

    // id == 1: play DampedHarmonic(3) @ 440 Hz + Sine(0) @ 880 Hz, wake after 250 ms
    local_get(1, &mut step);
    i32_const(1, &mut step);
    step.push(I32_EQ);
    step.extend(IF);
    i32_const(SynthWaveform::DampedHarmonic as i32, &mut step);
    for v in [440.0, 200.0, 0.3, 4.0, 120.0, 0.6, -0.25] {
        f32_const(v, &mut step);
    }
    call(synth, &mut step);
    step.push(DROP);
    i32_const(SynthWaveform::Sine as i32, &mut step);
    for v in [880.0, 100.0, 0.2, 2.0, 60.0, 0.4, 0.5] {
        f32_const(v, &mut step);
    }
    call(synth, &mut step);
    step.push(DROP);
    i32_const(250, &mut step);
    call(next_wake, &mut step);
    step.push(END);

    // id == 2: Immediate wake (0)
    local_get(1, &mut step);
    i32_const(2, &mut step);
    step.push(I32_EQ);
    step.extend(IF);
    i32_const(0, &mut step);
    call(next_wake, &mut step);
    step.push(END);

    // id == 4: set memory[0] = 1 (turns box blue instead of red)
    local_get(1, &mut step);
    i32_const(4, &mut step);
    step.push(I32_EQ);
    step.extend(IF);
    i32_const(0, &mut step);
    i32_const(1, &mut step);
    step.extend(I32_STORE);
    step.push(END);

    // id == 5: play 1 Triangle voice without visual change
    local_get(1, &mut step);
    i32_const(5, &mut step);
    step.push(I32_EQ);
    step.extend(IF);
    i32_const(SynthWaveform::Triangle as i32, &mut step);
    for v in [330.0, 80.0, 0.25, 2.0, 40.0, 0.5, 0.0] {
        f32_const(v, &mut step);
    }
    call(synth, &mut step);
    step.push(DROP);
    step.push(END);

    step.push(END); // end if kind == 6
    local_get(0, &mut step);
    i32_const(1, &mut step);
    step.push(I32_ADD);
    local_set(0, &mut step);
    step.extend([0x0C, 0, END, END]);
    w.add_func(&[], &[], &[(2, Wt::I32)], step, Some("world_step"));

    // world_render_output: draws red box when memory[0]==0, blue box when memory[0]!=0.
    let mut render = Vec::new();
    i32_const(0, &mut render);
    render.extend(I32_LOAD);
    render.extend(IF);
    i64_const(0, &mut render);
    for v in [4.0, 4.0, 24.0, 24.0, 0.0, 0.1, 0.2, 0.95, 1.0] {
        f32_const(v, &mut render);
    }
    i32_const(DecorationLayer::Background as i32, &mut render);
    call(emit_box, &mut render);
    render.push(DROP);
    render.push(ELSE);
    i64_const(0, &mut render);
    for v in [4.0, 4.0, 24.0, 24.0, 0.0, 0.95, 0.15, 0.1, 1.0] {
        f32_const(v, &mut render);
    }
    i32_const(DecorationLayer::Background as i32, &mut render);
    call(emit_box, &mut render);
    render.push(DROP);
    render.push(END);
    w.add_func(&[Wt::I32], &[], &[], render, Some("world_render_output"));

    w.finish()
}

#[test]
fn world_vm_drains_synth_voices_reports_wake_state_and_preserves_reused_idle_correctness() {
    let wasm_bytes = audio_world_wasm();

    // --- Minor 17 full audio + wake + ReusedIdle verification ---
    let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 48, 48)]);
    harness
        .server
        .stage_prepared_theme_bundle(prepare_world_bundle(
            "world-audio",
            wasm_bytes.clone(),
            Vec::new(),
            Vec::new(),
        ));
    let slice = harness.write_batch(&plain_desktop_scene(1, [48.0, 48.0], false));
    let bg = [0.02f32, 0.02, 0.02, 1.0];

    // Enable audio + commit world on frame 1, wait for initial step + render, then draw frame 2.
    harness.post(RendererMessage::WorldStepInput {
        now_ms: None,
        events: Vec::new(),
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: true,
        allow_window_geometry: false,
        allow_window_deform: false,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(slice)
            .background(bg),
    );
    harness.server.wait_for_theme_module();

    // Frame 2 picks up initial OutputSnapshot (step_seq = 1, red box) -> Rendered, Idle -> None.
    let f2 = harness.submit(FrameRequest::new(1).at(1_016_000_000).background(bg));
    match f2 {
        RendererMessage::FrameReady {
            status,
            has_active_animations,
            synth_voices,
            world_wake_after_ms,
            ..
        } => {
            assert_eq!(status, FrameStatus::Rendered);
            assert!(!has_active_animations);
            assert!(synth_voices.is_empty());
            assert_eq!(world_wake_after_ms, None);
        }
        other => panic!("expected FrameReady, got {other:?}"),
    }
    assert!(harness.pixel(1, 12, 12)[0] > 200);

    // Frame 3 while idle (same step_seq = 1, nothing changed) -> ReusedIdle, wake None.
    let f3 = harness.submit(FrameRequest::new(1).at(1_032_000_000).background(bg));
    assert!(matches!(
        f3,
        RendererMessage::FrameReady {
            status: FrameStatus::ReusedIdle,
            reused_idle_frame: true,
            world_wake_after_ms: None,
            ..
        }
    ));

    // Push event 5 (audio-only step, visuals stay identical) and advance via WorldStepInput
    // without waiting for a new output render: the next frame hits ReusedIdle yet MUST STILL
    // deliver the pending synth voice!
    harness.post(RendererMessage::WorldStepInput {
        now_ms: Some(1_040.0),
        events: vec![WireWorldEvent::ControlStateChanged {
            control_id: 5,
            value: 1.0,
        }],
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: true,
        allow_window_geometry: false,
        allow_window_deform: false,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    harness.server.wait_for_theme_module();
    let f4 = harness.submit(FrameRequest::new(1).at(1_048_000_000).background(bg));
    match f4 {
        RendererMessage::FrameReady {
            status,
            reused_idle_frame,
            synth_voices,
            ..
        } => {
            assert_eq!(status, FrameStatus::ReusedIdle);
            assert!(reused_idle_frame);
            assert_eq!(
                synth_voices.len(),
                1,
                "ReusedIdle must never drop pending synth_voices"
            );
            assert_eq!(synth_voices[0].waveform, SynthWaveform::Triangle as u8);
            assert!((synth_voices[0].frequency_hz - 330.0).abs() < 1e-3);
        }
        other => panic!("expected FrameReady, got {other:?}"),
    }

    // Event 1: plays 2 voices + requests wake AfterMs(250).
    harness.post(RendererMessage::WorldStepInput {
        now_ms: Some(1_060.0),
        events: vec![WireWorldEvent::ControlStateChanged {
            control_id: 1,
            value: 1.0,
        }],
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: true,
        allow_window_geometry: false,
        allow_window_deform: false,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    harness.server.wait_for_theme_module();
    let f5 = harness.submit(FrameRequest::new(1).at(1_060_000_000).background(bg));
    match f5 {
        RendererMessage::FrameReady {
            synth_voices,
            world_wake_after_ms,
            has_active_animations,
            ..
        } => {
            assert_eq!(synth_voices.len(), 2);
            assert_eq!(
                synth_voices[0].waveform,
                SynthWaveform::DampedHarmonic as u8
            );
            assert!((synth_voices[0].frequency_hz - 440.0).abs() < 1e-3);
            assert_eq!(synth_voices[1].waveform, SynthWaveform::Sine as u8);
            assert!((synth_voices[1].frequency_hz - 880.0).abs() < 1e-3);
            assert_eq!(world_wake_after_ms, Some(250));
            assert!(
                !has_active_animations,
                "AfterMs wake must not spin the broker at full refresh rate"
            );
        }
        other => panic!("expected FrameReady, got {other:?}"),
    }

    // Event 2: requests Immediate wake (Some(0)) -> has_active_animations == true.
    harness.post(RendererMessage::WorldStepInput {
        now_ms: Some(1_070.0),
        events: vec![WireWorldEvent::ControlStateChanged {
            control_id: 2,
            value: 1.0,
        }],
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: true,
        allow_window_geometry: false,
        allow_window_deform: false,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    harness.server.wait_for_theme_module();
    let f6 = harness.submit(FrameRequest::new(1).at(1_070_000_000).background(bg));
    assert!(matches!(
        f6,
        RendererMessage::FrameReady {
            world_wake_after_ms: Some(0),
            has_active_animations: true,
            ..
        }
    ));

    // Event 4 changes visual color (fresh OutputSnapshot step_seq) + returns to Idle.
    harness.server.world_vm_draws_its_own_frame = true;
    harness.post(RendererMessage::WorldStepInput {
        now_ms: None,
        events: vec![WireWorldEvent::ControlStateChanged {
            control_id: 4,
            value: 1.0,
        }],
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: true,
        allow_window_geometry: false,
        allow_window_deform: false,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    let f7 = harness.submit(FrameRequest::new(1).at(1_086_000_000).background(bg));
    assert!(matches!(
        f7,
        RendererMessage::FrameReady {
            status: FrameStatus::Rendered,
            reused_idle_frame: false,
            world_wake_after_ms: None,
            ..
        }
    ));
    assert!(
        harness.pixel(1, 12, 12)[2] > 200 && harness.pixel(1, 12, 12)[0] < 50,
        "fresh OutputSnapshot generation must redraw blue: {:?}",
        harness.pixel(1, 12, 12)
    );

    // Exclusive plane and !audio_enabled must suppress and discard synth_voices.
    harness.post(RendererMessage::WorldStepInput {
        now_ms: Some(1_100.0),
        events: vec![WireWorldEvent::ControlStateChanged {
            control_id: 1,
            value: 1.0,
        }],
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: true,
        allow_window_geometry: false,
        allow_window_deform: false,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    harness.server.wait_for_theme_module();
    let f_excl = harness.submit(
        FrameRequest::new(1)
            .plane(ScenePlaneKind::Exclusive)
            .at(1_100_000_000)
            .background(bg),
    );
    assert!(matches!(
        f_excl,
        RendererMessage::FrameReady {
            ref synth_voices,
            world_wake_after_ms: None,
            ..
        } if synth_voices.is_empty()
    ));
    // Returning to Normal must not leak the suppressed Exclusive voices.
    let f_after_excl = harness.submit(FrameRequest::new(1).at(1_116_000_000).background(bg));
    assert!(matches!(
        f_after_excl,
        RendererMessage::FrameReady {
            ref synth_voices,
            ..
        } if synth_voices.is_empty()
    ));

    // --- Minor 16 backward compatibility: ignore WorldStepInput, omit minor-17 fields, and
    //     ensure AfterMs timers still fire without stalling on ReusedIdle ---
    let mut timer_w = TestWasm::default();
    let t_next_wake = timer_w.import_fn("host_set_next_wake_ms", &[Wt::I32], &[]);
    let t_synth = timer_w.import_fn(
        "audio_play_synth",
        &[
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
        ],
        &[Wt::I32],
    );
    let t_emit_box = timer_w.import_fn(
        "emit_sdf_box",
        &[
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    timer_w.add_exported_memory(1, Some(1));
    // world_step: increments memory[0]; on step 1 requests AfterMs(100) + plays a synth voice;
    // on step >= 2 returns to Idle.
    let mut t_step = Vec::new();
    i32_const(0, &mut t_step);
    i32_const(0, &mut t_step);
    t_step.extend(I32_LOAD);
    i32_const(1, &mut t_step);
    t_step.push(I32_ADD);
    t_step.extend(I32_STORE);
    i32_const(0, &mut t_step);
    t_step.extend(I32_LOAD);
    i32_const(1, &mut t_step);
    t_step.push(I32_EQ);
    t_step.extend(IF);
    i32_const(SynthWaveform::Sine as i32, &mut t_step);
    for v in [440.0, 100.0, 0.25, 2.0, 50.0, 0.5, 0.0] {
        f32_const(v, &mut t_step);
    }
    call(t_synth, &mut t_step);
    t_step.push(DROP);
    i32_const(100, &mut t_step);
    call(t_next_wake, &mut t_step);
    t_step.push(END);
    timer_w.add_func(&[], &[], &[], t_step, Some("world_step"));
    // world_render_output: red box while memory[0] <= 1, green box once step 2 fired.
    let mut t_render = Vec::new();
    i32_const(0, &mut t_render);
    t_render.extend(I32_LOAD);
    i32_const(2, &mut t_render);
    t_render.push(I32_LT_S);
    t_render.extend(IF);
    i64_const(0, &mut t_render);
    for v in [4.0, 4.0, 24.0, 24.0, 0.0, 0.95, 0.1, 0.1, 1.0] {
        f32_const(v, &mut t_render);
    }
    i32_const(DecorationLayer::Background as i32, &mut t_render);
    call(t_emit_box, &mut t_render);
    t_render.push(DROP);
    t_render.push(ELSE);
    i64_const(0, &mut t_render);
    for v in [4.0, 4.0, 24.0, 24.0, 0.0, 0.1, 0.9, 0.2, 1.0] {
        f32_const(v, &mut t_render);
    }
    i32_const(DecorationLayer::Background as i32, &mut t_render);
    call(t_emit_box, &mut t_render);
    t_render.push(DROP);
    t_render.push(END);
    timer_w.add_func(&[Wt::I32], &[], &[], t_render, Some("world_render_output"));

    let mut legacy_harness = RendererTestHarness::with_config_minor(
        test_server_config(RenderTier::Cpu, "minor-16-compat"),
        &[(1, 48, 48, 60_000)],
        RENDERER_WORLD_VM_MINOR - 1,
    );
    legacy_harness
        .server
        .stage_prepared_theme_bundle(prepare_world_bundle(
            "world-audio-m16",
            timer_w.finish(),
            Vec::new(),
            Vec::new(),
        ));
    let slice16 = legacy_harness.write_batch(&plain_desktop_scene(1, [48.0, 48.0], false));

    // Frame 1 commits the world and schedules step 1 (which requests AfterMs(100)).
    let _ = legacy_harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(slice16)
            .background(bg),
    );
    legacy_harness.server.wait_for_theme_module();
    assert_eq!(legacy_harness.server.world_vm.call_counts().steps, 1);

    // WorldStepInput from a minor < 17 peer MUST be ignored (no event/policy/advance applied).
    legacy_harness.post(RendererMessage::WorldStepInput {
        now_ms: Some(1_500.0),
        events: vec![WireWorldEvent::ControlStateChanged {
            control_id: 1,
            value: 1.0,
        }],
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: true,
        allow_window_geometry: true,
        allow_window_deform: true,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    legacy_harness.server.wait_for_theme_module();
    assert_eq!(
        legacy_harness.server.world_vm.call_counts().steps,
        1,
        "WorldStepInput on minor < 17 peer must be ignored"
    );

    // Frame 2 (1_016 ms, before AfterMs(100) fires): must draw step 1's red box, keep
    // status=Rendered (NOT ReusedIdle) + has_active_animations=true so the minor-16 broker keeps
    // scheduling vblanks, and omit minor-17 fields on the wire.
    let f16_a = legacy_harness.submit(FrameRequest::new(1).at(1_016_000_000).background(bg));
    assert!(
        matches!(
            f16_a,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                reused_idle_frame: false,
                has_active_animations: true,
                ref synth_voices,
                world_wake_after_ms: None,
                ..
            } if synth_voices.is_empty()
        ),
        "minor <= 16 peer must stay Rendered + animating during AfterMs and omit minor-17 fields: {f16_a:?}"
    );
    let json16 = serde_json::to_string(&f16_a).unwrap();
    assert!(!json16.contains("synth_voices"));
    assert!(!json16.contains("world_wake_after_ms"));
    assert!(legacy_harness.pixel(1, 12, 12)[0] > 200);

    // Frame 3 (1_032 ms, still before 1_100 ms deadline, same step_seq=1): MUST still return
    // FrameStatus::Rendered (never ReusedIdle while AfterMs is pending on minor <= 16).
    let f16_wait = legacy_harness.submit(FrameRequest::new(1).at(1_032_000_000).background(bg));
    assert!(
        matches!(
            f16_wait,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                reused_idle_frame: false,
                has_active_animations: true,
                world_wake_after_ms: None,
                ..
            }
        ),
        "minor <= 16 peer must not stall on ReusedIdle while AfterMs is pending: {f16_wait:?}"
    );

    // Frame 4 (1_120 ms, past 100 ms deadline): timed step 2 fires and renders green + Idle;
    // Frame 5 (1_136 ms) presents the green snapshot, and Frame 6 (1_152 ms) settles into
    // ReusedIdle.
    let _ = legacy_harness.submit(FrameRequest::new(1).at(1_120_000_000).background(bg));
    legacy_harness.server.wait_for_theme_module();
    assert_eq!(
        legacy_harness.server.world_vm.call_counts().steps,
        2,
        "minor <= 16 AfterMs timer step must fire once deadline elapses"
    );
    let f16_green = legacy_harness.submit(FrameRequest::new(1).at(1_136_000_000).background(bg));
    assert!(
        matches!(
            f16_green,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                has_active_animations: false,
                world_wake_after_ms: None,
                ..
            }
        ),
        "expected green Rendered frame after timed step 2: {f16_green:?}"
    );
    assert!(
        legacy_harness.pixel(1, 12, 12)[1] > 190 && legacy_harness.pixel(1, 12, 12)[0] < 50,
        "timed step 2 must repaint green: {:?}",
        legacy_harness.pixel(1, 12, 12)
    );
    let f16_idle = legacy_harness.submit(FrameRequest::new(1).at(1_152_000_000).background(bg));
    assert!(
        matches!(
            f16_idle,
            RendererMessage::FrameReady {
                status: FrameStatus::ReusedIdle,
                reused_idle_frame: true,
                has_active_animations: false,
                ..
            }
        ),
        "minor <= 16 peer must settle into ReusedIdle once world returns to Idle: {f16_idle:?}"
    );
}

fn prepare_world_bundle_with_options(
    name: &str,
    wasm_bytes: Vec<u8>,
    trust: WasmTrustContext,
    origin: WasmOriginPolicy,
    activation: WorldActivationPolicy,
) -> PreparedThemeBundle {
    let mut source = InMemoryAssetSource::new();
    source.insert("world.wasm", wasm_bytes.clone());
    let mut theme = Theme::original();
    theme.name = name.to_owned();
    theme.label = name.to_owned();
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: Vec::new(),
        materials: Vec::new(),
        wasm: Some(BundleWasmModule {
            path: "world.wasm".to_owned(),
            sha256: bundle_file_sha256(&wasm_bytes),
            max_fuel_per_frame: MAX_FRAME_FUEL,
            max_memory_bytes: 2 * 64 * 1024,
            origin,
            uses_pointer: false,
            deforms_windows: true,
            chrome_slots: Vec::new(),
            // Told the bar's controls switching, where the broker allows it.
            links_controls: true,
            allowed_layers: vec![
                WasmDecorationLayer::Background,
                WasmDecorationLayer::WindowChromeDecoration,
                WasmDecorationLayer::AmbientForeground,
            ],
        }),
        accent: None,
        background_image: None,
        fonts: BundleFonts::default(),
    });
    let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
        worker_threads: 1,
        ..ShaderCompileWorkerConfig::default()
    })
    .unwrap();
    let mut probe =
        SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
    let mut prepared = ThemeBundleLoader::prepare(theme, trust, &source, &worker, &mut probe)
        .expect("prepare world bundle");
    if let Some(world) = prepared.world_module.take() {
        prepared.world_module = Some(world.with_activation_policy(activation));
    }
    prepared
}

fn osk_desktop_scene(seq: u64, size: [f32; 2], osk_bounds: Option<RectF>) -> SceneDeltaBatch {
    let mut deltas = vec![
        SceneDelta::Reset {
            scene_id: SceneId(1),
        },
        SceneDelta::UpsertNode(solid_box(
            100,
            [0.0, 0.0, size[0], size[1]],
            [0.0, 0.0, 0.0, 0.0],
        )),
        SceneDelta::UpsertNode(group_node(3, vec![100])),
    ];
    let mut root_children = vec![3];
    if let Some(bounds) = osk_bounds {
        deltas.push(SceneDelta::UpsertNode(SceneNode::new(
            NodeId(205),
            NodeKind::ControlAnchorNode {
                control_id: "host:osk:0".to_owned(),
                role: seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE.to_owned(),
                name: "On-Screen Keyboard".to_owned(),
                bounds,
                source: None,
            },
        )));
        deltas.push(SceneDelta::UpsertNode(group_node(9, vec![205])));
        root_children.push(9);
    }
    deltas.push(SceneDelta::UpsertNode(group_node(
        DESKTOP_ROOT_ID.0,
        root_children,
    )));
    deltas.push(SceneDelta::SetRoot(Some(DESKTOP_ROOT_ID)));
    scene_batch(1, seq, deltas)
}

/// Verifies:
/// 1. Multi-output `protected + normal` under a repository theme uses one strictest aggregate
///    `WorldPolicy`, keeps display 2's decorations and shared `WorldData` texture stable, and
///    settles `call_counts` with zero policy oscillation (MF1).
/// 2. Out-of-band `WorldStepInput { now_ms: Some(...), allow_window_geometry: true }` during a
///    Normal-plane OSK under a repository theme preserves the lockdown (`host_window_count == 0`)
///    (MF2).
/// 3. `world_render_output` writing slot 0 data texture on both outputs never alternates revisions
///    or thrashes outputs out of `ReusedIdle` (Polish c).
#[test]
fn world_vm_multi_output_protected_plus_normal_settles_and_blocks_step_input_leak() {
    let mut tex_bytes = Vec::new();
    for v in [0.2f32, 0.85, 0.3, 1.0] {
        tex_bytes.extend_from_slice(&v.to_le_bytes());
    }

    let mut w = TestWasm::default();
    let win_count = w.import_fn("host_window_count", &[], &[Wt::I32]);
    let event_count = w.import_fn("host_event_count", &[], &[Wt::I32]);
    let synth = w.import_fn(
        "audio_play_synth",
        &[
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
        ],
        &[Wt::I32],
    );
    let write_tex = w.import_fn(
        "write_data_texture",
        &[Wt::I32, Wt::I32, Wt::I32, Wt::I32, Wt::I32],
        &[Wt::I32],
    );
    let emit_box = w.import_fn(
        "emit_sdf_box",
        &[
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    w.add_exported_memory(1, Some(1));
    w.add_data(0x0500, tex_bytes);

    // world_step: store host_window_count() into memory[0], and play a 440 Hz Sine voice whenever
    // an event arrives so we can verify partial- vs all-output audio silencing.
    let mut step = Vec::new();
    i32_const(0, &mut step);
    call(win_count, &mut step);
    step.extend(I32_STORE);
    call(event_count, &mut step);
    i32_const(0, &mut step);
    step.push(0x4A); // i32.gt_s
    step.extend(IF);
    i32_const(SynthWaveform::Sine as i32, &mut step);
    for v in [440.0, 120.0, 0.25, 2.0, 60.0, 0.5, 0.0] {
        f32_const(v, &mut step);
    }
    call(synth, &mut step);
    step.push(DROP);
    step.push(END);
    w.add_func(&[], &[], &[], step, Some("world_step"));

    // world_render_output: writes slot 0 data texture (testing per-output monotonic revisions!),
    // draws a green indicator at (4, 4, 16, 16), and draws a red leak indicator at (32, 4, 16, 16)
    // if memory[0] > 0.
    let mut render = Vec::new();
    for v in [0, 1, 1, 0x0500, DATA_TEXTURE_TEXEL_BYTES as i32] {
        i32_const(v, &mut render);
    }
    call(write_tex, &mut render);
    render.push(DROP);
    i64_const(0, &mut render);
    for v in [4.0, 4.0, 16.0, 16.0, 0.0, 0.1, 0.9, 0.2, 1.0] {
        f32_const(v, &mut render);
    }
    i32_const(DecorationLayer::Background as i32, &mut render);
    call(emit_box, &mut render);
    render.push(DROP);

    i32_const(0, &mut render);
    render.extend(I32_LOAD);
    i32_const(0, &mut render);
    render.push(0x4A); // i32.gt_s
    render.extend(IF);
    i64_const(0, &mut render);
    for v in [32.0, 4.0, 16.0, 16.0, 0.0, 0.95, 0.1, 0.1, 1.0] {
        f32_const(v, &mut render);
    }
    i32_const(DecorationLayer::Background as i32, &mut render);
    call(emit_box, &mut render);
    render.push(DROP);
    render.push(END);
    w.add_func(&[Wt::I32], &[], &[], render, Some("world_render_output"));

    let repo_origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "module/Cargo.toml".to_owned(),
        toolchain_pin: "1.95.0".to_owned(),
        source_sha256: "0".repeat(64),
    };
    let bundle = prepare_world_bundle_with_options(
        "repo-world-multi",
        w.finish(),
        WasmTrustContext::for_repository_theme(true, None, false),
        repo_origin,
        WorldActivationPolicy::default(),
    );
    let slot0_id = world_data_texture_resource_id(0).unwrap();

    let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 64, 48), (2, 64, 48)]);
    harness.viewport(1, 0.0, 100);
    harness.viewport(2, 64.0, 100);
    harness.server.stage_prepared_theme_bundle(bundle);

    let bg = [0.05f32, 0.05, 0.1, 1.0];
    // OSK sits strictly on Output 1 [8..40, 8..32); Output 2 [64..128, 0..48) is normal desktop.
    let s_osk = harness.write_batch(&osk_desktop_scene(
        1,
        [128.0, 48.0],
        Some(RectF::new(8.0, 8.0, 32.0, 24.0)),
    ));
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(s_osk)
            .background(bg),
    );
    let _ = harness.submit(
        FrameRequest::new(2)
            .at(1_000_000_000)
            .slice(s_osk)
            .background(bg),
    );
    harness.server.wait_for_theme_module();

    // Out-of-band WorldStepInput trying to enable window geometry + immediate step while Output 1
    // has the OSK under a repository theme MUST NOT leak windows (host_window_count == 0), while
    // non-pointer events (`DisplayLayoutChanged`) still step and shared audio stays live because
    // Display 2 is unprotected.
    harness.post(RendererMessage::WorldStepInput {
        now_ms: Some(1_050.0),
        events: vec![WireWorldEvent::DisplayLayoutChanged {
            output_id: 2,
            bounds: [64.0, 0.0, 64.0, 48.0],
            scale: 1.0,
        }],
        windows: vec![WireWindowRect {
            id: 500,
            rect: [70.0, 10.0, 40.0, 28.0],
            focused: true,
            minimized: false,
            workspace_idx: 0,
        }],
        lattice_requests: Vec::new(),
        audio_enabled: true,
        allow_window_geometry: true,
        allow_window_deform: true,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    harness.server.wait_for_theme_module();

    // Protected Display 1 must NOT discard shared synth_voices while Display 2 is unprotected;
    // Display 2 drains and delivers the pending voice cleanly!
    let r1_audio = harness.submit(FrameRequest::new(1).at(1_066_000_000).background(bg));
    assert!(
        matches!(
            r1_audio,
            RendererMessage::FrameReady {
                ref synth_voices,
                ..
            } if synth_voices.is_empty()
        ),
        "protected display 1 should not emit synth_voices itself: {r1_audio:?}"
    );
    let r2_audio = harness.submit(FrameRequest::new(2).at(1_066_000_000).background(bg));
    assert!(
        matches!(
            r2_audio,
            RendererMessage::FrameReady {
                ref synth_voices,
                ..
            } if synth_voices.len() == 1 && synth_voices[0].waveform == SynthWaveform::Sine as u8
        ),
        "unprotected display 2 must still receive shared synth_voices when only display 1 is protected: {r2_audio:?}"
    );
    harness.server.wait_for_theme_module();
    let _ = harness.submit(FrameRequest::new(2).at(1_082_000_000).background(bg));
    harness.server.wait_for_theme_module();

    // Display 2 shows green world decoration, ZERO red window-count leak box, and keeps slot 0!
    assert!(
        harness.pixel(2, 10, 10)[1] > 190,
        "display 2 must keep its green world decoration: {:?}",
        harness.pixel(2, 10, 10)
    );
    assert!(
        harness.pixel(2, 40, 10)[0] < 30,
        "WorldStepInput must not leak window geometry during Normal-plane OSK: {:?}",
        harness.pixel(2, 40, 10)
    );
    assert!(harness
        .renderer()
        .resource_textures()
        .get(slot0_id)
        .is_some());

    // Alternate protected Display 1 and normal Display 2 repeatedly: Display 1 stays suppressed
    // without wiping slot 0, Display 2 keeps its decoration and settles into ReusedIdle, and
    // call_counts stop rising completely.
    let _ = harness.submit(FrameRequest::new(1).at(1_100_000_000).background(bg));
    let _ = harness.submit(FrameRequest::new(2).at(1_100_000_000).background(bg));
    harness.server.wait_for_theme_module();
    let settled_calls = harness.server.world_vm.call_counts();

    for i in 1..=3u64 {
        let ts = 1_100_000_000 + i * 16_000_000;
        let _ = harness.submit(FrameRequest::new(1).at(ts).background(bg));
        assert!(
            harness.pixel(1, 10, 10)[1] < 35,
            "protected display 1 must suppress world decorations"
        );
        assert!(
            harness
                .renderer()
                .resource_textures()
                .get(slot0_id)
                .is_some(),
            "protected display 1 must not wipe shared WorldData textures used by display 2"
        );
        let r2 = harness.submit(FrameRequest::new(2).at(ts).background(bg));
        harness.server.wait_for_theme_module();
        assert!(
            matches!(
                r2,
                RendererMessage::FrameReady {
                    status: FrameStatus::ReusedIdle,
                    ..
                }
            ),
            "display 2 must stay settled in ReusedIdle on cycle {i}: {r2:?}"
        );
        assert!(harness.pixel(2, 10, 10)[1] > 190);
    }
    assert_eq!(
        harness.server.world_vm.call_counts(),
        settled_calls,
        "call_counts must stay completely flat across alternating protected/normal displays"
    );

    // Protect BOTH displays simultaneously (OSK spanning [0..128, 0..48)): all_outputs_protected
    // becomes true -> shared audio is silenced and WorldData textures are pruned!
    let s_both_osk = harness.write_batch(&osk_desktop_scene(
        2,
        [128.0, 48.0],
        Some(RectF::new(0.0, 0.0, 128.0, 48.0)),
    ));
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_500_000_000)
            .slice(s_both_osk)
            .background(bg),
    );
    let _ = harness.submit(FrameRequest::new(2).at(1_500_000_000).background(bg));
    assert!(
        harness
            .renderer()
            .resource_textures()
            .get(slot0_id)
            .is_none(),
        "when ALL active outputs are protected, WorldData textures must be pruned"
    );
    harness.post(RendererMessage::WorldStepInput {
        now_ms: Some(1_520.0),
        events: vec![WireWorldEvent::DisplayLayoutChanged {
            output_id: 2,
            bounds: [64.0, 0.0, 64.0, 48.0],
            scale: 1.0,
        }],
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: true,
        allow_window_geometry: true,
        allow_window_deform: true,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    harness.server.wait_for_theme_module();
    for out in [1u32, 2] {
        let r = harness.submit(FrameRequest::new(out).at(1_532_000_000).background(bg));
        assert!(
            matches!(
                r,
                RendererMessage::FrameReady {
                    ref synth_voices,
                    ..
                } if synth_voices.is_empty()
            ),
            "audio must be silenced when ALL active outputs are protected (output {out}): {r:?}"
        );
    }

    // Clear OSK so BOTH outputs render and write slot 0 (advancing revision per render): verify
    // monotonic revision tracking lets BOTH outputs settle into ReusedIdle without thrashing!
    let s_clean = harness.write_batch(&osk_desktop_scene(3, [128.0, 48.0], None));
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(2_000_000_000)
            .slice(s_clean)
            .background(bg),
    );
    let _ = harness.submit(FrameRequest::new(2).at(2_000_000_000).background(bg));
    harness.server.wait_for_theme_module();
    let _ = harness.submit(FrameRequest::new(1).at(2_016_000_000).background(bg));
    let _ = harness.submit(FrameRequest::new(2).at(2_016_000_000).background(bg));
    harness.server.wait_for_theme_module();
    // Both outputs now hold their settled snapshots and slot 0 is at the latest global revision.
    let _ = harness.submit(FrameRequest::new(1).at(2_032_000_000).background(bg));
    let _ = harness.submit(FrameRequest::new(2).at(2_032_000_000).background(bg));
    let idle1 = harness.submit(FrameRequest::new(1).at(2_048_000_000).background(bg));
    let idle2 = harness.submit(FrameRequest::new(2).at(2_048_000_000).background(bg));
    assert!(
        matches!(
            idle1,
            RendererMessage::FrameReady {
                status: FrameStatus::ReusedIdle,
                ..
            }
        ),
        "output 1 must settle into ReusedIdle without data-texture revision thrash: {idle1:?}"
    );
    assert!(
        matches!(
            idle2,
            RendererMessage::FrameReady {
                status: FrameStatus::ReusedIdle,
                ..
            }
        ),
        "output 2 must settle into ReusedIdle without data-texture revision thrash: {idle2:?}"
    );
}

/// Verifies `WindowLatticeOutcome::Busy` preserves the last evaluated lattice for the exact same
/// `(surface_id, mode, size, cols, rows)`, while mode/size mismatches, lockdowns, and `Declined`
/// drop the cache immediately (never reusing after `Declined`), AND verifies the per-frame total
/// lattice fuel budget (`MAX_FRAME_WINDOW_LATTICE_FUEL`) caps multi-surface evaluation without
/// quarantining the world (MF3 + Polish d).
#[test]
fn world_vm_lattice_busy_cache_declined_eviction_and_frame_fuel_cap() {
    let mut lattice_bytes = Vec::new();
    lattice_bytes.extend_from_slice(&WINDOW_LATTICE_SHADE.to_le_bytes());
    let row_offsets: [[f32; 2]; 5] = [
        [0.0, -10.0],
        [0.0, 12.0],
        [0.0, -10.0],
        [0.0, 12.0],
        [0.0, -10.0],
    ];
    for _ in 0..2 {
        for [dx, dy] in row_offsets {
            lattice_bytes.extend_from_slice(&dx.to_le_bytes());
            lattice_bytes.extend_from_slice(&dy.to_le_bytes());
        }
    }
    let row_shade: [f32; 5] = [-0.55, 0.55, -0.55, 0.55, -0.55];
    for _ in 0..2 {
        for s in row_shade {
            lattice_bytes.extend_from_slice(&s.to_le_bytes());
        }
    }

    // --- Part A: Busy cache reuse vs mode change / lockdown / Declined eviction ---
    let mut w = TestWasm::default();
    w.add_exported_memory(1, Some(1));
    w.add_data(0x0200, lattice_bytes.clone());
    w.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    w.add_func(
        &[Wt::I32],
        &[],
        &[],
        Vec::new(),
        Some("world_render_output"),
    );

    // eval_window_lattice: returns -1 (Declined) when window_id_hash == 777, else 0x0200.
    let mut lat = Vec::new();
    local_get(0, &mut lat);
    i32_const(777, &mut lat);
    lat.push(I32_EQ);
    lat.extend(IF);
    i32_const(-1, &mut lat);
    lat.push(0x0F); // return
    lat.push(END);
    i32_const(0x0200, &mut lat);
    w.add_func(
        &[
            Wt::I32,
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
            Wt::I32,
        ],
        &[Wt::I32],
        &[],
        lat,
        Some("eval_window_lattice"),
    );

    let bundle = prepare_world_bundle("world-busy-cache", w.finish(), Vec::new(), Vec::new());
    let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 96, 80)]);
    harness.server.world_vm_draws_its_own_frame = true;
    harness.server.stage_prepared_theme_bundle(bundle);

    let client_rgba = [120u8, 128, 140, 255];
    let bg = [0.05f32, 0.08, 0.35, 1.0];
    let win_bounds = [16.0, 16.0, 64.0, 48.0];
    register_client_rect(&mut harness, 10, 500, [64, 48], client_rgba);
    harness.surfaces(
        1,
        ScenePlaneKind::Normal,
        false,
        vec![surface_placement(
            500,
            10,
            win_bounds,
            CompositedSurfaceLayer::Window,
            false,
        )],
    );
    let slice = harness.write_batch(&plain_desktop_scene(1, [96.0, 80.0], false));

    let post_req = |h: &mut RendererTestHarness, hash: u32, mode: WireWindowLatticeMode| {
        h.post(RendererMessage::WorldStepInput {
            now_ms: None,
            events: Vec::new(),
            windows: Vec::new(),
            lattice_requests: vec![WireWindowLatticeRequest {
                surface_id: 500,
                window_id_hash: hash,
                mode,
                progress: 0.5,
                lattice: [5, 2],
                toward: None,
            }],
            audio_enabled: false,
            allow_window_geometry: false,
            allow_window_deform: true,
            pointer_withheld: false,
            host_card_shown: false,
            chrome_slots: Vec::new(),
            allow_link_controls: true,
            allow_window_title_slots: false,
        });
    };

    // Frame 1: initializes world_vm instance.
    post_req(&mut harness, 42, WireWindowLatticeMode::Drag);
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(slice)
            .background(bg),
    );
    // Frame 2: evaluates pleated lattice and caches it.
    let _ = harness.submit(FrameRequest::new(1).at(1_016_000_000).background(bg));
    assert!(
        harness.pixel(1, 48, 11)[0] > 140 && harness.pixel(1, 32, 18)[0] < 35,
        "frame 2 must bend window"
    );

    // A background_only frame skips bending without clearing cached_world_lattices (Polish a).
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_024_000_000)
            .background_only()
            .background(bg),
    );
    assert!(
        harness.server.cached_world_lattices.contains_key(&500),
        "background_only frame must not evict cached_world_lattices"
    );

    // Frame 3: worker Busy with identical (surface_id, mode, size, cols, rows) -> STAYS BENT!
    harness.server.force_world_lattice_busy = true;
    let _ = harness.submit(FrameRequest::new(1).at(1_032_000_000).background(bg));
    assert!(
        harness.pixel(1, 48, 11)[0] > 140 && harness.pixel(1, 32, 18)[0] < 35,
        "Busy must preserve cached lattice instead of snapping flat"
    );

    // Frame 4: mode changes (Drag -> Open) while Busy -> key mismatch drops cache -> FLAT!
    post_req(&mut harness, 42, WireWindowLatticeMode::Open);
    let _ = harness.submit(FrameRequest::new(1).at(1_048_000_000).background(bg));
    assert!(
        harness.pixel(1, 48, 11)[0] < 35
            && (i32::from(harness.pixel(1, 32, 18)[0]) - 120).abs() <= 2,
        "mode change under Busy must drop stale cache and render flat"
    );

    // Re-evaluate and cache Drag bend on Frame 5.
    harness.server.force_world_lattice_busy = false;
    post_req(&mut harness, 42, WireWindowLatticeMode::Drag);
    let _ = harness.submit(FrameRequest::new(1).at(1_064_000_000).background(bg));
    assert!(harness.pixel(1, 48, 11)[0] > 140);

    // Frame 6: lockdown (host_card_shown=true) even while Busy MUST immediately drop cache -> FLAT!
    harness.server.force_world_lattice_busy = true;
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_080_000_000)
            .host_card_shown(true)
            .background(bg),
    );
    assert!(
        harness.pixel(1, 48, 11)[0] < 35
            && (i32::from(harness.pixel(1, 32, 18)[0]) - 120).abs() <= 2,
        "lockdown must immediately drop cached lattice"
    );
    // Frame 7: leaving host_card_shown while still Busy stays flat (cache was cleared!).
    let _ = harness.submit(FrameRequest::new(1).at(1_096_000_000).background(bg));
    assert!(harness.pixel(1, 48, 11)[0] < 35);

    // Frame 8: re-evaluate and cache Drag bend.
    harness.server.force_world_lattice_busy = false;
    let _ = harness.submit(FrameRequest::new(1).at(1_112_000_000).background(bg));
    assert!(harness.pixel(1, 48, 11)[0] > 140);

    // Frame 9: module returns Declined (-1) for hash 777 -> FLAT and evicts cache!
    post_req(&mut harness, 777, WireWindowLatticeMode::Drag);
    let _ = harness.submit(FrameRequest::new(1).at(1_128_000_000).background(bg));
    assert!(
        harness.pixel(1, 48, 11)[0] < 35
            && (i32::from(harness.pixel(1, 32, 18)[0]) - 120).abs() <= 2,
        "Declined must render flat"
    );
    // Frame 10: subsequent Busy MUST NOT resurrect the lattice evicted by Declined!
    harness.server.force_world_lattice_busy = true;
    post_req(&mut harness, 42, WireWindowLatticeMode::Drag);
    let _ = harness.submit(FrameRequest::new(1).at(1_144_000_000).background(bg));
    assert!(
        harness.pixel(1, 48, 11)[0] < 35,
        "Busy must never reuse a lattice after Declined evicted it"
    );

    // --- Part B: Per-frame total lattice fuel cap across many surfaces (Polish d) ---
    let mut cap_w = TestWasm::default();
    cap_w.add_exported_memory(1, Some(1));
    cap_w.add_data(0x0200, lattice_bytes);
    cap_w.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    cap_w.add_func(
        &[Wt::I32],
        &[],
        &[],
        Vec::new(),
        Some("world_render_output"),
    );

    // eval_window_lattice: burns a predictable chunk of fuel (~30k-70k, well below
    // MAX_WINDOW_LATTICE_FUEL) in a counted loop, then returns 0x0200.
    let mut cap_lat = Vec::new();
    i32_const(14_000, &mut cap_lat);
    local_set(7, &mut cap_lat);
    cap_lat.extend([0x03, 0x40]); // loop
    local_get(7, &mut cap_lat);
    i32_const(1, &mut cap_lat);
    cap_lat.push(0x6B); // i32.sub
    cap_lat.extend([0x22, 7]); // local.tee 7
    cap_lat.extend([0x0D, 0]); // br_if 0
    cap_lat.push(END);
    i32_const(0x0200, &mut cap_lat);
    cap_w.add_func(
        &[
            Wt::I32,
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
            Wt::I32,
        ],
        &[Wt::I32],
        &[(1, Wt::I32)],
        cap_lat,
        Some("eval_window_lattice"),
    );

    let cap_bundle = prepare_world_bundle("world-fuel-cap", cap_w.finish(), Vec::new(), Vec::new());
    let mut cap_harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 160, 120)]);
    cap_harness.server.world_vm_draws_its_own_frame = true;
    cap_harness.server.stage_prepared_theme_bundle(cap_bundle);
    let cap_slice = cap_harness.write_batch(&plain_desktop_scene(1, [160.0, 120.0], false));
    cap_harness.post(RendererMessage::WorldStepInput {
        now_ms: None,
        events: Vec::new(),
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: false,
        allow_window_geometry: false,
        allow_window_deform: true,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    let _ = cap_harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(cap_slice)
            .background(bg),
    );
    // Measure exact single-call fuel so the surface count adapts without hardcoding IR costs.
    let probe_outcome = cap_harness.server.world_vm.eval_window_lattice(
        seeddesk_render::sandbox::WindowLatticeRequest {
            window_id_hash: 1,
            mode: seeddesk_render::sandbox::WindowLatticeMode::Open,
            progress: 0.5,
            width: 24.0,
            height: 24.0,
            cols: 5,
            rows: 2,
            toward: None,
        },
    );
    let single_fuel = probe_outcome.fuel_used();
    assert!(
        single_fuel > 0 && single_fuel < MAX_WINDOW_LATTICE_FUEL,
        "expected single lattice fuel in (0, {MAX_WINDOW_LATTICE_FUEL}), got {single_fuel}"
    );
    let expected_evaluated = usize::try_from(MAX_FRAME_WINDOW_LATTICE_FUEL.div_ceil(single_fuel))
        .unwrap()
        .clamp(1, 30);
    let total_surfaces = expected_evaluated + 2;

    let mut placements = Vec::with_capacity(total_surfaces);
    let mut requests = Vec::with_capacity(total_surfaces);
    for i in 0..total_surfaces {
        let sid = 600 + i as u64;
        let bid = 100 + i as u64;
        register_client_rect(&mut cap_harness, bid, sid, [24, 24], client_rgba);
        let x = ((i % 6) * 24) as f32;
        let y = ((i / 6) * 24) as f32;
        placements.push(surface_placement(
            sid,
            bid,
            [x, y, 24.0, 24.0],
            CompositedSurfaceLayer::Window,
            false,
        ));
        requests.push(WireWindowLatticeRequest {
            surface_id: sid,
            window_id_hash: i as u32 + 1,
            mode: WireWindowLatticeMode::Open,
            progress: 0.5,
            lattice: [5, 2],
            toward: None,
        });
    }
    cap_harness.surfaces(1, ScenePlaneKind::Normal, false, placements);
    cap_harness.post(RendererMessage::WorldStepInput {
        now_ms: None,
        events: Vec::new(),
        windows: Vec::new(),
        lattice_requests: requests,
        audio_enabled: false,
        allow_window_geometry: false,
        allow_window_deform: true,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: true,
        allow_window_title_slots: false,
    });
    let _ = cap_harness.submit(FrameRequest::new(1).at(1_016_000_000).background(bg));
    assert!(
        !cap_harness.server.world_vm.is_quarantined(),
        "hitting MAX_FRAME_WINDOW_LATTICE_FUEL must degrade gracefully, never quarantine"
    );
    assert_eq!(
        cap_harness.server.cached_world_lattices.len(),
        expected_evaluated,
        "per-frame lattice fuel cap must stop evaluating after {expected_evaluated} surfaces (single_fuel={single_fuel})"
    );
    // Budget is spent top-to-bottom (.iter().rev()): topmost window receives fuel ahead of
    // bottommost background windows (Polish b).
    let topmost_sid = 600 + (total_surfaces - 1) as u64;
    let bottommost_sid = 600u64;
    assert!(
        cap_harness
            .server
            .cached_world_lattices
            .contains_key(&topmost_sid),
        "topmost surface {topmost_sid} must receive lattice fuel budget first"
    );
    assert!(
        !cap_harness
            .server
            .cached_world_lattices
            .contains_key(&bottommost_sid),
        "bottommost surface {bottommost_sid} should defer once per-frame fuel budget is exhausted"
    );
}

/// Verifies opt-in `WorldActivationPolicy` pause (`pause_when_reduce_motion`) immediately prunes
/// `WorldData` textures from `ResourceTextureStore` and never falls back to stale runner data
/// while paused, then re-uploads cleanly on resume (Polish f).
#[test]
fn world_vm_opt_in_activation_pause_prunes_world_data_textures() {
    let mut tex_bytes = Vec::new();
    for v in [0.1f32, 0.9, 0.4, 1.0] {
        tex_bytes.extend_from_slice(&v.to_le_bytes());
    }

    let mut w = TestWasm::default();
    let write_tex = w.import_fn(
        "write_data_texture",
        &[Wt::I32, Wt::I32, Wt::I32, Wt::I32, Wt::I32],
        &[Wt::I32],
    );
    w.add_exported_memory(1, Some(1));
    w.add_data(0x0500, tex_bytes);
    let mut step = Vec::new();
    for v in [0, 1, 1, 0x0500, DATA_TEXTURE_TEXEL_BYTES as i32] {
        i32_const(v, &mut step);
    }
    call(write_tex, &mut step);
    step.push(DROP);
    w.add_func(&[], &[], &[], step, Some("world_step"));
    w.add_func(
        &[Wt::I32],
        &[],
        &[],
        Vec::new(),
        Some("world_render_output"),
    );

    let bundle = prepare_world_bundle_with_options(
        "world-opt-in-pause",
        w.finish(),
        WasmTrustContext::BuiltInTheme,
        WasmOriginPolicy::BuiltIn,
        WorldActivationPolicy {
            pause_when_reduce_motion: true,
            ..WorldActivationPolicy::default()
        },
    );
    let slot0_id = world_data_texture_resource_id(0).unwrap();

    let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 48, 48)]);
    harness.server.world_vm_draws_its_own_frame = true;
    harness.server.stage_prepared_theme_bundle(bundle);

    let bg = [0.05f32, 0.05, 0.1, 1.0];
    let slice = harness.write_batch(&plain_desktop_scene(1, [48.0, 48.0], false));

    // Normal frame: slot 0 data texture is uploaded.
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(slice)
            .background(bg),
    );
    assert!(!harness.server.world_vm.is_suspended());
    assert!(harness
        .renderer()
        .resource_textures()
        .get(slot0_id)
        .is_some());

    // Reduce motion activates opt-in WorldActivationPolicy pause: slot 0 must be pruned immediately.
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_016_000_000)
            .a11y([false, true, false])
            .background(bg),
    );
    assert!(harness.server.world_vm.is_suspended());
    assert!(
        harness
            .renderer()
            .resource_textures()
            .get(slot0_id)
            .is_none(),
        "opt-in WorldActivationPolicy pause must prune WorldData textures"
    );

    // Leaving reduce motion resumes the world and re-syncs slot 0 cleanly.
    let _ = harness.submit(FrameRequest::new(1).at(1_032_000_000).background(bg));
    assert!(!harness.server.world_vm.is_suspended());
    assert!(harness
        .renderer()
        .resource_textures()
        .get(slot0_id)
        .is_some());
}

/// Verifies that unplugging or direct-scanout-bypassing a locked (`Exclusive`) display never
/// leaves remaining displays permanently wedged:
/// - Minor >= 17: `RendererMessage::DropOutput { output_id: 1 }` removes output 1's stale
///   lockdown and immediately restores output 2's world decorations.
/// - Minor < 17: `DropOutput` is ignored, and a `Normal` frame on output 2 automatically clears
///   stale `exclusive_or_auth` lockdown entries from other outputs so output 2 recovers cleanly.
#[test]
fn world_vm_drop_output_and_legacy_normal_clear_stale_exclusive_lockdown() {
    let mut w = TestWasm::default();
    let emit_box = w.import_fn(
        "emit_sdf_box",
        &[
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    w.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    let mut render = Vec::new();
    i64_const(0, &mut render);
    for v in [4.0, 4.0, 24.0, 24.0, 0.0, 0.1, 0.9, 0.25, 1.0] {
        f32_const(v, &mut render);
    }
    i32_const(DecorationLayer::Background as i32, &mut render);
    call(emit_box, &mut render);
    render.push(DROP);
    w.add_func(&[Wt::I32], &[], &[], render, Some("world_render_output"));
    let wasm = w.finish();
    let bg = [0.05f32, 0.05, 0.1, 1.0];

    // --- Minor 17: both outputs Exclusive -> DropOutput(1) -> output 2 Normal recovers ---
    let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 48, 48), (2, 48, 48)]);
    harness.server.world_vm_draws_its_own_frame = true;
    harness
        .server
        .stage_prepared_theme_bundle(prepare_world_bundle(
            "world-drop-m17",
            wasm.clone(),
            Vec::new(),
            Vec::new(),
        ));
    let s1 = harness.write_batch(&plain_desktop_scene(1, [48.0, 48.0], false));
    // Commit world on Normal first, then lock BOTH outputs on Exclusive.
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(s1)
            .background(bg),
    );
    let _ = harness.submit(FrameRequest::new(2).at(1_000_000_000).background(bg));
    assert!(harness.pixel(2, 12, 12)[1] > 190);

    let _ = harness.submit(
        FrameRequest::new(1)
            .plane(ScenePlaneKind::Exclusive)
            .at(2_000_000_000)
            .background(bg),
    );
    let _ = harness.submit(
        FrameRequest::new(2)
            .plane(ScenePlaneKind::Exclusive)
            .at(2_000_000_000)
            .background(bg),
    );
    assert!(harness.server.world_vm.is_suspended());

    // Output 1 is unplugged / enters direct-scanout bypass -> broker sends DropOutput(1).
    harness.post(RendererMessage::DropOutput { output_id: 1 });
    assert!(!harness.server.outputs.contains_key(&1));
    assert!(!harness.server.output_world_lockdowns.contains_key(&1));

    // Output 2 returns to Normal: world resumes and repaints green decorations cleanly!
    let _ = harness.submit(FrameRequest::new(2).at(3_000_000_000).background(bg));
    assert!(
        !harness.server.world_vm.is_suspended(),
        "DropOutput(1) must clear output 1's Exclusive lockdown so output 2 resumes"
    );
    assert!(
        harness.pixel(2, 12, 12)[1] > 190,
        "output 2 decorations must return after DropOutput(1): {:?}",
        harness.pixel(2, 12, 12)
    );

    // --- Minor 17: direct scanout clears the lockdown alone; the swapchain stays for its return ---
    let mut bypassed = RendererTestHarness::new(RenderTier::Cpu, &[(1, 48, 48), (2, 48, 48)]);
    let plain = bypassed.write_batch(&plain_desktop_scene(1, [48.0, 48.0], false));
    let first = bypassed.submit(FrameRequest::new(1).at(500_000_000).slice(plain));
    assert!(
        matches!(
            first,
            RendererMessage::FrameReady {
                world_active: false,
                ..
            }
        ),
        "a theme without a world says so: {first:?}"
    );
    bypassed
        .server
        .stage_prepared_theme_bundle(prepare_world_bundle(
            "world-bypass-m17",
            wasm.clone(),
            Vec::new(),
            Vec::new(),
        ));
    let _ = bypassed.submit(FrameRequest::new(1).at(1_000_000_000));
    for output in [1, 2] {
        let locked = bypassed.submit(
            FrameRequest::new(output)
                .plane(ScenePlaneKind::Exclusive)
                .at(2_000_000_000),
        );
        assert!(
            matches!(
                locked,
                RendererMessage::FrameReady {
                    world_active: true,
                    ..
                }
            ),
            "a suspended world still runs: {locked:?}"
        );
    }
    bypassed.post(RendererMessage::ClearOutputLockdown { output_id: 1 });
    assert!(bypassed.server.outputs.contains_key(&1));
    assert!(!bypassed.server.output_world_lockdowns.contains_key(&1));
    assert!(
        bypassed.server.world_vm.is_suspended(),
        "output 2 is locked still"
    );
    let _ = bypassed.submit(FrameRequest::new(2).at(3_000_000_000));
    assert!(!bypassed.server.world_vm.is_suspended());
    assert!(matches!(
        bypassed.submit(FrameRequest::new(1).at(4_000_000_000)),
        RendererMessage::FrameReady {
            status: FrameStatus::Rendered | FrameStatus::ReusedIdle,
            ..
        }
    ));

    // --- Minor 16: DropOutput ignored, and Normal on output 2 clears stale Exclusive from 1 ---
    let mut legacy = RendererTestHarness::with_config_minor(
        test_server_config(RenderTier::Cpu, "world-drop-m16"),
        &[(1, 48, 48, 60_000), (2, 48, 48, 60_000)],
        RENDERER_WORLD_VM_MINOR - 1,
    );
    legacy.server.world_vm_draws_its_own_frame = true;
    legacy
        .server
        .stage_prepared_theme_bundle(prepare_world_bundle(
            "world-drop-m16",
            wasm,
            Vec::new(),
            Vec::new(),
        ));
    let s2 = legacy.write_batch(&plain_desktop_scene(1, [48.0, 48.0], false));
    let _ = legacy.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(s2)
            .background(bg),
    );
    let _ = legacy.submit(FrameRequest::new(2).at(1_000_000_000).background(bg));
    let _ = legacy.submit(
        FrameRequest::new(1)
            .plane(ScenePlaneKind::Exclusive)
            .at(2_000_000_000)
            .background(bg),
    );
    let _ = legacy.submit(
        FrameRequest::new(2)
            .plane(ScenePlaneKind::Exclusive)
            .at(2_000_000_000)
            .background(bg),
    );
    assert!(legacy.server.world_vm.is_suspended());

    // DropOutput from a minor < 17 peer is ignored.
    legacy.post(RendererMessage::DropOutput { output_id: 1 });
    legacy.post(RendererMessage::ClearOutputLockdown { output_id: 1 });
    assert!(legacy.server.outputs.contains_key(&1));
    assert!(legacy.server.output_world_lockdowns.contains_key(&1));

    // Even without DropOutput, output 2 submitting Normal clears output 1's stale Exclusive so
    // an older broker never wedges permanently after unplug or direct-scanout bypass.
    let _ = legacy.submit(FrameRequest::new(2).at(3_000_000_000).background(bg));
    assert!(
        !legacy.server.world_vm.is_suspended(),
        "minor < 17 Normal frame on output 2 must clear stale Exclusive lockdown from output 1"
    );
    assert!(
        legacy.pixel(2, 12, 12)[1] > 190,
        "minor < 17 output 2 decorations must return cleanly: {:?}",
        legacy.pixel(2, 12, 12)
    );
}

/// Verifies that when the broker sends a live client surface carrying a custom `WindowEffect`
/// (`placement.effect = Some(...)`, `placement.deform = None`) AND the active World-VM bends that
/// window via `eval_window_lattice`, both compose cleanly instead of World-VM skipping or dropping
/// the `WindowEffect` — and trapping `eval_window_lattice` quarantines the world while preserving
/// the standalone unbent `WindowEffect`.
#[test]
fn world_vm_eval_window_lattice_composes_with_broker_window_effect() {
    let mut lattice_bytes = Vec::new();
    lattice_bytes.extend_from_slice(&1u32.to_le_bytes()); // WINDOW_LATTICE_SHADE
    let row_offsets: [[f32; 2]; 5] = [
        [0.0, -10.0],
        [0.0, 12.0],
        [0.0, -10.0],
        [0.0, 12.0],
        [0.0, -10.0],
    ];
    for _ in 0..2 {
        for [dx, dy] in row_offsets {
            lattice_bytes.extend_from_slice(&dx.to_le_bytes());
            lattice_bytes.extend_from_slice(&dy.to_le_bytes());
        }
    }
    let row_shade: [f32; 5] = [-0.55, 0.55, -0.55, 0.55, -0.55];
    for _ in 0..2 {
        for s in row_shade {
            lattice_bytes.extend_from_slice(&s.to_le_bytes());
        }
    }

    let mut w = TestWasm::default();
    w.add_exported_memory(1, Some(1));
    w.add_data(0x0200, lattice_bytes);
    w.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    w.add_func(
        &[Wt::I32],
        &[],
        &[],
        Vec::new(),
        Some("world_render_output"),
    );
    // eval_window_lattice: traps on window_id_hash == 999, otherwise returns 0x0200.
    let mut lat = Vec::new();
    local_get(0, &mut lat);
    i32_const(999, &mut lat);
    lat.push(I32_EQ);
    lat.extend(IF);
    lat.push(0x00); // unreachable
    lat.push(END);
    i32_const(0x0200, &mut lat);
    w.add_func(
        &[
            Wt::I32,
            Wt::I32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
            Wt::I32,
        ],
        &[Wt::I32],
        &[],
        lat,
        Some("eval_window_lattice"),
    );
    let wasm = w.finish();

    let fx_wgsl = format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
            let inner_min = mp.window_rect.xy;\n\
            let inner_max = mp.window_rect.zw;\n\
            let in_inner = v.uv.x >= inner_min.x && v.uv.x <= inner_max.x\n\
                && v.uv.y >= inner_min.y && v.uv.y <= inner_max.y;\n\
            if !in_inner {{\n\
                return vec4<f32>(0.95, 0.75, 0.10, 1.0);\n\
            }}\n\
            let span = max(inner_max - inner_min, vec2<f32>(0.0001));\n\
            let local_uv = clamp((v.uv - inner_min) / span, vec2<f32>(0.0), vec2<f32>(1.0));\n\
            let src = load_input0(local_uv * mp.input0_size.xy);\n\
            return vec4<f32>(src.b, src.g, src.r, src.a);\n\
        }}\n",
        seeddesk_render::pass3d::MATERIAL_PASS_PRELUDE_WGSL
    );

    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let bundle = prepare_world_bundle(
            "world-lattice-plus-fx",
            wasm.clone(),
            vec![(
                "window-swap".to_owned(),
                BundleMaterialRole::WindowEffect,
                fx_wgsl.clone(),
            )],
            Vec::new(),
        );
        let shader_id = bundle.materials[0].shader_id;
        let mut harness = RendererTestHarness::new(tier, &[(1, 96, 80)]);
        harness.server.world_vm_draws_its_own_frame = true;
        harness.server.stage_prepared_theme_bundle(bundle);

        // Red-dominant client surface -> WindowEffect swaps R/B to blue-dominant with amber halo.
        let client_rgba = [210u8, 60, 30, 255];
        let bg = [0.05f32, 0.08, 0.35, 1.0];
        let win_bounds = [16.0, 20.0, 64.0, 40.0];
        register_client_rect(&mut harness, 70, 570, [64, 40], client_rgba);

        let mut placement =
            surface_placement(570, 70, win_bounds, CompositedSurfaceLayer::Window, false);
        placement.effect = Some(seeddesk_core::renderer_protocol::SurfaceWindowEffect {
            shader: seeddesk_core::renderer_protocol::SurfaceWindowEffectShader::Custom(
                shader_id.0,
            ),
            uniforms: [0.0; 16],
            progress: 1.0,
            time_ms: Some(100),
            margin: [6.0, 6.0, 6.0, 6.0],
            unscaled_size: None,
            morph_reach: None,
            reads_backdrop: false,
            quality_cost: 1,
            frame: None,
        });
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![placement.clone()]);

        let slice = harness.write_batch(&plain_desktop_scene(1, [96.0, 80.0], false));
        harness.post(RendererMessage::WorldStepInput {
            now_ms: None,
            events: Vec::new(),
            windows: vec![WireWindowRect {
                id: 570,
                rect: win_bounds,
                focused: true,
                minimized: false,
                workspace_idx: 0,
            }],
            lattice_requests: vec![WireWindowLatticeRequest {
                surface_id: 570,
                window_id_hash: 42,
                mode: WireWindowLatticeMode::Drag,
                progress: 0.5,
                lattice: [5, 2],
                toward: None,
            }],
            audio_enabled: false,
            allow_window_geometry: true,
            allow_window_deform: true,
            pointer_withheld: false,
            host_card_shown: false,
            chrome_slots: Vec::new(),
            allow_link_controls: true,
            allow_window_title_slots: false,
        });
        // Frame 1 commits the staged theme bundle and initializes world_vm.
        let reply1 = harness.submit(
            FrameRequest::new(1)
                .at(1_000_000_000)
                .slice(slice)
                .background(bg),
        );
        assert!(
            matches!(
                reply1,
                RendererMessage::FrameReady {
                    status: FrameStatus::Rendered,
                    ..
                }
            ),
            "{tier:?}: {reply1:?}"
        );
        // Frame 2 evaluates the pleated lattice via eval_window_lattice and composes it with the
        // broker's WindowEffect.
        let reply = harness.submit(FrameRequest::new(1).at(1_016_000_000).background(bg));
        assert!(
            matches!(
                reply,
                RendererMessage::FrameReady {
                    status: FrameStatus::Rendered,
                    ..
                }
            ),
            "{tier:?}: {reply:?}"
        );

        // Ridge at x=48 lifts by -10px with -0.55 highlight:
        // - y=14 (above unbent window top y=20) shows highlighted R/B-swapped blue!
        // - y=7 (above unbent margin top y=14) shows shifted golden halo!
        let ridge_interior = harness.pixel(1, 48, 14);
        let ridge_halo = harness.pixel(1, 48, 7);
        assert!(
            ridge_interior[2] > 210 && ridge_interior[0] < 190,
            "{tier:?}: World-VM lattice + broker WindowEffect ridge must show highlighted R/B-swapped blue, got {ridge_interior:?}"
        );
        assert!(
            ridge_halo[0] > 210 && ridge_halo[1] > 180 && ridge_halo[2] < 175,
            "{tier:?}: World-VM lattice + broker WindowEffect halo must move with bent ridge, got {ridge_halo:?}"
        );
        // Valley at x=32 dips by +12px: y=22 exposes dark-blue background; y=44 shows darkened
        // R/B-swapped blue!
        let valley_bg = harness.pixel(1, 32, 22);
        let valley_dark = harness.pixel(1, 32, 44);
        assert!(
            valley_bg[0] < 25 && valley_bg[1] < 35 && valley_bg[2] > 70 && valley_bg[2] < 115,
            "{tier:?}: World-VM valley must expose dark-blue backdrop, got {valley_bg:?}"
        );
        assert!(
            valley_dark[2] > 60 && valley_dark[2] < 130 && valley_dark[0] < 30,
            "{tier:?}: World-VM shaded valley must darken R/B-swapped blue, got {valley_dark:?}"
        );

        // Trapping eval_window_lattice quarantines World-VM while preserving the broker's
        // standalone unbent WindowEffect (halo returns to y=17, interior R/B-swapped at y=24).
        harness.post(RendererMessage::WorldStepInput {
            now_ms: None,
            events: Vec::new(),
            windows: vec![WireWindowRect {
                id: 570,
                rect: win_bounds,
                focused: true,
                minimized: false,
                workspace_idx: 0,
            }],
            lattice_requests: vec![WireWindowLatticeRequest {
                surface_id: 570,
                window_id_hash: 999,
                mode: WireWindowLatticeMode::Open,
                progress: 0.5,
                lattice: [5, 2],
                toward: None,
            }],
            audio_enabled: false,
            allow_window_geometry: true,
            allow_window_deform: true,
            pointer_withheld: false,
            host_card_shown: false,
            chrome_slots: Vec::new(),
            allow_link_controls: true,
            allow_window_title_slots: false,
        });
        let _ = harness.submit(FrameRequest::new(1).at(1_032_000_000).background(bg));
        assert!(harness.server.world_vm.is_quarantined(), "{tier:?}");
        let unbent_above = harness.pixel(1, 48, 7);
        let unbent_halo = harness.pixel(1, 48, 17);
        let unbent_body = harness.pixel(1, 32, 24);
        assert!(
            unbent_above[0] < 25 && unbent_above[2] > 70 && unbent_above[2] < 115,
            "{tier:?}: quarantined World-VM must flatten bent halo back to backdrop at y=7, got {unbent_above:?}"
        );
        assert!(
            unbent_halo[0] > 200 && unbent_halo[1] > 160 && unbent_halo[2] < 60,
            "{tier:?}: quarantined World-VM must keep standalone broker WindowEffect halo at y=17, got {unbent_halo:?}"
        );
        assert!(
            unbent_body[2] > 190 && unbent_body[0] < 45,
            "{tier:?}: quarantined World-VM must keep standalone broker WindowEffect interior at y=24, got {unbent_body:?}"
        );

        // shows_host_card = true forces plain unbent un-effected red client surface.
        let mut hc = placement;
        hc.shows_host_card = true;
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![hc]);
        let _ = harness.submit(FrameRequest::new(1).at(1_048_000_000).background(bg));
        let hc_body = harness.pixel(1, 32, 24);
        let hc_margin = harness.pixel(1, 48, 17);
        assert!(
            hc_body[0].abs_diff(client_rgba[0]) <= 2
                && hc_body[1].abs_diff(client_rgba[1]) <= 2
                && hc_body[2].abs_diff(client_rgba[2]) <= 2,
            "{tier:?}: shows_host_card must render plain red client pixels, got {hc_body:?}"
        );
        assert!(
            hc_margin[0] < 25 && hc_margin[2] > 70 && hc_margin[2] < 115,
            "{tier:?}: shows_host_card must clear halo, got {hc_margin:?}"
        );
    }
}

/// Soundboard goes live with exactly what its manifest asks for, as the broker grants it, and a
/// string plucked by the pressed pointer is heard. Denied the pointer, the same strum is silent.
#[test]
fn a_shipped_world_hears_the_pointer_and_sounds_with_what_its_manifest_declares() {
    let manifest = shipped_manifest("soundboard").unwrap();
    let required = Theme::parse(manifest)
        .unwrap()
        .required_built_in_permissions()
        .bundle;
    let declared = ThemeBundlePermissions {
        read_pointer: required.read_pointer,
        read_screen: required.read_screen,
        run_module: required.run_module,
        draw_overlay: required.draw_overlay,
        deform_windows: required.deform_windows,
        link_controls: false,
        react_to_windows: false,
    };
    let blind = ThemeBundlePermissions {
        read_pointer: false,
        ..declared
    };
    let digest = bundle_file_sha256(manifest.as_bytes());
    let manifest_sha256 = ModuleDigest::parse(&digest).unwrap().bytes();
    let bg = [0.02f32, 0.02, 0.02, 1.0];
    for (permissions, audio_enabled, sounds) in [
        (declared, true, true),
        (declared, false, false),
        (blind, true, false),
    ] {
        let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 48, 48)]);
        harness.stage_theme(
            "soundboard",
            None,
            ThemeBundleTrustMode::BuiltInGranted {
                manifest_sha256,
                permissions,
            },
        );
        harness.server.wait_for_theme_preparation();
        let slice = harness.write_batch(&plain_desktop_scene(1, [48.0, 48.0], false));
        let _ = harness.submit(
            FrameRequest::new(1)
                .at(1_000_000_000)
                .slice(slice)
                .background(bg),
        );
        harness.server.wait_for_theme_module();
        assert_eq!(harness.server.active_theme_name(), Some("soundboard"));

        // The first string stands at 554 of a display this large.
        let [from, to] = [[540.0, 383.0], [584.0, 383.0]];
        let button = |pressed, pos, timestamp_ms| WireWorldEvent::PointerButton {
            button: 0x110,
            pressed,
            pos,
            timestamp_ms,
        };
        harness.post(RendererMessage::WorldStepInput {
            now_ms: Some(1_040.0),
            events: vec![
                WireWorldEvent::DisplayLayoutChanged {
                    output_id: 1,
                    bounds: [0.0, 0.0, 1_280.0, 720.0],
                    scale: 1.0,
                },
                button(true, from, 1_020.0),
                WireWorldEvent::PointerMoved {
                    pos: to,
                    vel: [0.0; 2],
                    timestamp_ms: 1_030.0,
                },
                button(false, to, 1_035.0),
            ],
            windows: Vec::new(),
            lattice_requests: Vec::new(),
            audio_enabled,
            allow_window_geometry: true,
            allow_window_deform: false,
            pointer_withheld: false,
            host_card_shown: false,
            chrome_slots: Vec::new(),
            allow_link_controls: true,
            allow_window_title_slots: false,
        });
        harness.server.wait_for_theme_module();
        let frame = harness.submit(FrameRequest::new(1).at(1_048_000_000).background(bg));
        let RendererMessage::FrameReady { synth_voices, .. } = frame else {
            panic!("expected FrameReady, got {frame:?}");
        };
        let heard: Vec<_> = synth_voices
            .iter()
            .map(|voice| (voice.waveform, voice.frequency_hz))
            .collect();
        let expected = [(SynthWaveform::DampedHarmonic as u8, 146.83)];
        assert_eq!(
            heard,
            expected[..usize::from(sounds)],
            "{permissions:?}, sound {audio_enabled}"
        );
    }
}

/// Adds the data texture's third texel to the state before, and shows none of it.
const STEP_FIELD: &str = "
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    return vec4<f32>(load_input0(v.position.xy).rgb + load_input1(vec2<f32>(2.0, 0.0)).rgb, 0.0);
}
";

/// Shows the state as colours eight bits could never have held, and in blue the bundle's own
/// fifth uniform times the first the module gives.
const SHOW_FIELD: &str = "
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let state = load_input0(v.position.xy);
    return vec4<f32>(-state.r / 4.0, state.g / 1000.0, mp.params[1].x * mp.params[0].x, 1.0);
}
";

/// A world that finds its two materials by where its bundle lists them, writes a float mask
/// into data texture slot 0, and in every frame steps the simulation twice over the whole output
/// and shows it on the left half. It names no shader id: the same bytes serve any theme name.
fn simulating_world_wasm() -> Vec<u8> {
    let mut mask = Vec::new();
    for v in [
        0.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -0.5, 150.0, 0.0, 0.0,
    ] {
        mask.extend_from_slice(&v.to_le_bytes());
    }
    let mut w = TestWasm::default();
    let write_tex = w.import_fn(
        "write_data_texture",
        &[Wt::I32, Wt::I32, Wt::I32, Wt::I32, Wt::I32],
        &[Wt::I32],
    );
    let material_id = w.import_fn("host_material_id", &[Wt::I32], &[Wt::I64]);
    let emit_mat = w.import_fn(
        "emit_material_pass",
        &[
            Wt::I64,
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I64,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    w.add_exported_memory(1, Some(1));
    w.add_data(0x0100, mask);

    let mut step = Vec::new();
    for v in [0, 3, 1, 0x0100, 3 * DATA_TEXTURE_TEXEL_BYTES as i32] {
        i32_const(v, &mut step);
    }
    call(write_tex, &mut step);
    step.push(DROP);
    w.add_func(&[], &[], &[], step, Some("world_step"));

    let mut render = Vec::new();
    // (material index, width, simulation): two steps, then the pass showing their state.
    for (index, width, simulation) in [(0, 128.0, 1), (0, 128.0, 1), (1, 64.0, 0)] {
        i64_const(0, &mut render);
        i32_const(index, &mut render);
        call(material_id, &mut render);
        for v in [0.0, 0.0, width, 72.0, 1.0, 0.0, 0.0, 0.0] {
            f32_const(v, &mut render);
        }
        i64_const(simulation, &mut render);
        i32_const(DecorationLayer::Background as i32, &mut render);
        call(emit_mat, &mut render);
        render.push(DROP);
    }
    w.add_func(&[Wt::I32], &[], &[], render, Some("world_render_output"));
    w.finish()
}

/// The bundle of [`simulating_world_wasm`] under `name`: a half-float simulation at a quarter
/// size, and the background showing it with a uniform of its own, kept still under Reduce
/// motion.
fn simulating_world(name: &str) -> PreparedThemeBundle {
    let (mut theme, source) = world_bundle_parts(
        name,
        simulating_world_wasm(),
        vec![
            (
                "field".to_owned(),
                BundleMaterialRole::PingPongSim,
                format!("{MATERIAL_PASS_PRELUDE_WGSL}{STEP_FIELD}"),
            ),
            (
                "shown".to_owned(),
                BundleMaterialRole::LivingBackground,
                format!("{MATERIAL_PASS_PRELUDE_WGSL}{SHOW_FIELD}"),
            ),
        ],
        Vec::new(),
    );
    let materials = &mut theme.bundle.as_mut().unwrap().materials;
    materials[0].ping_pong_id = Some(1);
    materials[0].ping_pong_format =
        Some(seeddesk_render::theme_bundle::BundlePingPongFormat::Rgba16f);
    materials[0].ping_pong_scale = Some(0.25);
    materials[1].read_ping_pong_id = Some(1);
    materials[1].kept_under_reduce_motion = true;
    materials[1].uniforms[4] = 0.8;
    prepare_parts(theme, WasmTrustContext::BuiltInTheme, &source)
}

/// The plain desktop, and beside it the passes the desktop draws of the bundle's own materials
/// for a theme without a module: a step of the simulation and the background over the whole
/// output.
fn desktop_with_static_passes(seq: u64, step: ShaderId, shown: ShaderId) -> SceneDeltaBatch {
    let slot0 = world_data_texture_resource_id(0).unwrap();
    let pass = |id: u64, shader_id, inputs, ping_pong_id| {
        SceneNode::new(
            NodeId(id),
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 128.0, 72.0),
                shader_id,
                uniforms: [0.0; 16],
                inputs,
                ping_pong_id,
                quality_cost: 1,
            },
        )
    };
    use seeddesk_scene::MaterialInput;
    let deltas = vec![
        SceneDelta::Reset {
            scene_id: SceneId(1),
        },
        SceneDelta::UpsertNode(pass(
            101,
            step,
            vec![MaterialInput::PingPong(1), MaterialInput::Resource(slot0)],
            Some(1),
        )),
        SceneDelta::UpsertNode(pass(102, shown, vec![MaterialInput::PingPong(1)], None)),
        SceneDelta::UpsertNode(group_node(3, vec![101, 102])),
        SceneDelta::UpsertNode(group_node(DESKTOP_ROOT_ID.0, vec![3])),
        SceneDelta::SetRoot(Some(DESKTOP_ROOT_ID)),
    ];
    scene_batch(1, seq, deltas)
}

/// A world module finds its simulation and the background showing it by bundle order, writes a
/// float mask, steps the simulation twice a frame in a quarter-size half-float target and shows
/// it: every tier draws the same pixels, under any theme name. The desktop's own copies of those
/// passes give way to the module's, accessibility settings take the passes away, and a switch
/// away leaves no simulation, format or scale behind.
#[test]
fn a_world_steps_its_simulation_and_shows_it_alike_on_every_tier_and_under_any_name() {
    use seeddesk_render::pass3d::PingPongFormat;
    let bg = [0.04f32, 0.05, 0.08, 1.0];
    let bg_px = [10u8, 13, 20];
    let close = |got: [u8; 4], want: [u8; 3], what: &str| {
        assert!(
            got[..3].iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3),
            "{what}: {got:?}, want {want:?}"
        );
    };
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        for name in ["tide-probe", "tide-probe-renamed"] {
            let what = |step: &str| format!("{tier:?} {name}: {step}");
            let mut cfg = test_server_config(tier, "world-simulation-test");
            cfg.pipeline_preparation = seeddesk_render::PipelinePreparation::OnFirstUse;
            let mut harness = RendererTestHarness::with_config(cfg, &[(1, 128, 72, 60_000)]);
            harness.server.world_vm_draws_its_own_frame = true;
            let bundle = simulating_world(name);
            let (step, shown) = (bundle.materials[0].shader_id, bundle.materials[1].shader_id);
            assert_eq!(
                (step, shown),
                (
                    derive_bundle_shader_id(name, "field"),
                    derive_bundle_shader_id(name, "shown")
                )
            );
            harness.server.stage_prepared_theme_bundle(bundle);

            // The desktop draws its own copies too; the module's passes replace them.
            let batch = desktop_with_static_passes(1, step, shown);
            let slice = harness.write_batch(&batch);
            let reply = harness.submit(
                FrameRequest::new(1)
                    .at(1_000_000_000)
                    .slice(slice)
                    .background(bg),
            );
            assert!(
                matches!(
                    reply,
                    RendererMessage::FrameReady {
                        status: FrameStatus::Rendered,
                        ..
                    }
                ),
                "{}: {reply:?}",
                what("first frame")
            );
            assert_eq!(harness.renderer().active_tier(), tier, "{}", what("tier"));
            assert_eq!(
                harness.renderer().ping_pong_format(1),
                PingPongFormat::Rgba16f
            );
            assert_eq!(harness.renderer().ping_pong_scale(1), 0.25);
            // Two steps, not three: -1 and 300 shown as a quarter and three tenths, and the
            // bundle's 0.8 in blue.
            assert_eq!(
                harness.renderer().ping_pong_iterations(1),
                Some(2),
                "{}",
                what("steps")
            );
            for (x, y) in [(2, 2), (40, 36), (63, 71)] {
                close(harness.pixel(1, x, y), [64, 77, 204], &what("shown"));
            }
            for (x, y) in [(64, 0), (100, 36), (127, 71)] {
                close(
                    harness.pixel(1, x, y),
                    bg_px,
                    &what("only the module's passes"),
                );
            }

            // The desktop without its copies, as it is for a theme with a module.
            let batch = plain_desktop_scene(2, [128.0, 72.0], false);
            let slice = harness.write_batch(&batch);
            let _ = harness.submit(
                FrameRequest::new(1)
                    .at(1_016_000_000)
                    .slice(slice)
                    .background(bg),
            );
            let stepped = harness.renderer().ping_pong_iterations(1).unwrap();
            assert_eq!(stepped, 4, "{}", what("two more steps"));
            close(
                harness.pixel(1, 20, 20),
                [128, 153, 204],
                &what("four steps"),
            );

            // Reduce motion steps nothing and shows the state as it stands.
            let _ = harness.submit(
                FrameRequest::new(1)
                    .at(1_032_000_000)
                    .a11y([false, true, false])
                    .background(bg),
            );
            assert_eq!(
                harness.renderer().ping_pong_iterations(1),
                Some(stepped),
                "{}",
                what("held")
            );
            close(
                harness.pixel(1, 20, 20),
                [128, 153, 204],
                &what("held still"),
            );
            close(harness.pixel(1, 100, 20), bg_px, &what("held, right"));

            // High contrast and screen effects off take every pass away.
            for (setting, at) in [([true, false, false], 1_048), ([false, false, true], 1_064)] {
                let _ = harness.submit(
                    FrameRequest::new(1)
                        .at(at * 1_000_000)
                        .a11y(setting)
                        .background(bg),
                );
                let label = format!("suppressed by {setting:?}");
                close(harness.pixel(1, 20, 20), bg_px, &what(&label));
                assert_eq!(
                    harness.renderer().ping_pong_iterations(1),
                    Some(stepped),
                    "{}",
                    what(&label)
                );
            }

            // A switch away leaves nothing of the simulation behind.
            harness.stage_theme("original", None, ThemeBundleTrustMode::Clear);
            let _ = harness.submit(FrameRequest::new(1).at(2_000_000_000).background(bg));
            let renderer = harness.renderer();
            assert_eq!(renderer.ping_pong_iterations(1), None, "{}", what("switch"));
            assert_eq!(renderer.ping_pong_format(1), PingPongFormat::Rgba8);
            assert_eq!(renderer.ping_pong_scale(1), 1.0);
            assert!(!renderer.material_shaders().contains(step));
            assert!(!renderer.material_shaders().contains(shown));
            let slot0 = world_data_texture_resource_id(0).unwrap();
            assert!(renderer.resource_textures().get(slot0).is_none());
            close(harness.pixel(1, 20, 20), bg_px, &what("after the switch"));
        }
    }
}

/// Shows the window it wraps as it is; drawn anywhere else, a solid magenta.
const SHOW_WINDOW: &str = "
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let inner_min = mp.window_rect.xy;
    let inner_max = mp.window_rect.zw;
    if inner_max.x <= inner_min.x || inner_max.y <= inner_min.y {
        return vec4<f32>(1.0, 0.0, 1.0, 1.0);
    }
    let span = max(inner_max - inner_min, vec2<f32>(0.0001, 0.0001));
    let local_uv = clamp((v.uv - inner_min) / span, vec2<f32>(0.0), vec2<f32>(1.0));
    return load_input0(local_uv * mp.input0_size.xy);
}
";

/// A world drawing its bundle's window effect as a pass of its own, in the top left corner.
fn window_effect_drawing_world_wasm() -> Vec<u8> {
    let mut w = TestWasm::default();
    let material_id = w.import_fn("host_material_id", &[Wt::I32], &[Wt::I64]);
    let emit_mat = w.import_fn(
        "emit_material_pass",
        &[
            Wt::I64,
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I64,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    w.add_exported_memory(1, Some(1));
    w.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    let mut render = Vec::new();
    i64_const(0, &mut render);
    i32_const(0, &mut render);
    call(material_id, &mut render);
    for v in [0.0, 0.0, 8.0, 8.0, 0.0, 0.0, 0.0, 0.0] {
        f32_const(v, &mut render);
    }
    i64_const(0, &mut render);
    i32_const(DecorationLayer::Background as i32, &mut render);
    call(emit_mat, &mut render);
    render.push(DROP);
    w.add_func(&[Wt::I32], &[], &[], render, Some("world_render_output"));
    w.finish()
}

/// A live window drawn through the bundle's window effect is the window itself: a module drawing
/// that effect's shader as a pass of its own takes nothing of the window away.
#[test]
fn a_module_drawing_a_window_effect_s_shader_never_takes_a_live_window_away() {
    use seeddesk_core::renderer_protocol::{SurfaceWindowEffect, SurfaceWindowEffectShader};
    let bg = [0.0f32, 0.0, 0.0, 1.0];
    let client = [40u8, 100, 220, 255];
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let mut cfg = test_server_config(tier, "world-window-effect-test");
        cfg.pipeline_preparation = seeddesk_render::PipelinePreparation::OnFirstUse;
        let mut harness = RendererTestHarness::with_config(cfg, &[(1, 80, 64, 60_000)]);
        harness.server.world_vm_draws_its_own_frame = true;
        register_client_rect(&mut harness, 20, 600, [48, 32], client);
        let bundle = prepare_world_bundle(
            "window-veil",
            window_effect_drawing_world_wasm(),
            vec![(
                "veil".to_owned(),
                BundleMaterialRole::WindowEffect,
                format!("{MATERIAL_PASS_PRELUDE_WGSL}{SHOW_WINDOW}"),
            )],
            Vec::new(),
        );
        let shader = bundle.materials[0].shader_id;
        harness.server.stage_prepared_theme_bundle(bundle);

        let mut window = surface_placement(
            600,
            20,
            [16.0, 16.0, 48.0, 32.0],
            CompositedSurfaceLayer::Window,
            false,
        );
        window.effect = Some(SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Custom(shader.0),
            uniforms: [0.0; 16],
            progress: 1.0,
            time_ms: Some(0),
            margin: [0.0; 4],
            unscaled_size: None,
            morph_reach: None,
            reads_backdrop: false,
            quality_cost: 1,
            frame: None,
        });
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![window]);
        let batch = plain_desktop_scene(1, [80.0, 64.0], false);
        let slice = harness.write_batch(&batch);
        let reply = harness.submit(
            FrameRequest::new(1)
                .at(1_000_000_000)
                .slice(slice)
                .background(bg),
        );
        assert!(
            matches!(
                reply,
                RendererMessage::FrameReady {
                    status: FrameStatus::Rendered,
                    ..
                }
            ),
            "{tier:?}: {reply:?}"
        );
        assert_eq!(harness.renderer().active_tier(), tier);
        let corner = harness.pixel(1, 3, 3);
        assert!(
            corner[0] > 200 && corner[1] < 40 && corner[2] > 200,
            "{tier:?}: the module's own pass is drawn: {corner:?}"
        );
        for (x, y) in [(20, 20), (40, 32), (60, 44)] {
            let got = harness.pixel(1, x, y);
            assert!(
                got[..3].iter().zip(client).all(|(g, c)| g.abs_diff(c) <= 3),
                "{tier:?}: the window stays at {x},{y}: {got:?}"
            );
        }
    }
}

/// A world that, in every chrome slot it is handed, opens the slot's group and fills the
/// slot's whole strip red, and draws nothing else.
fn slot_filling_wasm() -> Vec<u8> {
    let mut w = TestWasm::default();
    let slot_count = w.import_fn("host_chrome_slot_count", &[], &[Wt::I32]);
    let slot_info = w.import_fn("host_chrome_slot_info", &[Wt::I32, Wt::I32], &[Wt::I32]);
    let slot_group = w.import_fn(
        "host_emit_chrome_slot_group",
        &[Wt::I64, Wt::F32],
        &[Wt::I64],
    );
    let emit_box = w.import_fn(
        "emit_sdf_box",
        &[
            Wt::I64,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::F32,
            Wt::I32,
        ],
        &[Wt::I64],
    );
    w.add_exported_memory(1, Some(1));
    w.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    const RECORD: u32 = 64;
    let load = |op: u8, align: u8, offset: u32, b: &mut Vec<u8>| {
        i32_const(0, b);
        b.extend([op, align]);
        uleb(offset, b);
    };
    let (index, group) = (1, 2);
    let mut render = Vec::new();
    i32_const(0, &mut render);
    local_set(index, &mut render);
    render.extend([0x02, 0x40, 0x03, 0x40]);
    local_get(index, &mut render);
    call(slot_count, &mut render);
    render.extend([I32_LT_S, 0x45, 0x0D, 1]);
    local_get(index, &mut render);
    i32_const(RECORD as i32, &mut render);
    call(slot_info, &mut render);
    render.push(DROP);
    load(0x29, 3, RECORD, &mut render);
    f32_const(1.0, &mut render);
    call(slot_group, &mut render);
    local_set(group, &mut render);
    local_get(group, &mut render);
    for offset in [16, 20, 24, 28] {
        load(0x2A, 2, RECORD + offset, &mut render);
    }
    for v in [0.0, 1.0, 0.0, 0.0, 1.0] {
        f32_const(v, &mut render);
    }
    i32_const(DecorationLayer::WindowChromeDecoration as i32, &mut render);
    call(emit_box, &mut render);
    render.push(DROP);
    local_get(index, &mut render);
    i32_const(1, &mut render);
    render.push(I32_ADD);
    local_set(index, &mut render);
    render.extend([0x0C, 0, END, END]);
    w.add_func(
        &[Wt::I32],
        &[],
        &[(1, Wt::I32), (1, Wt::I64)],
        render,
        Some("world_render_output"),
    );
    w.finish()
}

/// A built-in theme whose module decorates the panel bar and title bars and names no layer.
fn slot_world() -> PreparedThemeBundle {
    use seeddesk_render::theme_bundle::BundleChromeSlotKind;
    let (mut theme, source) =
        world_bundle_parts("slot-world", slot_filling_wasm(), Vec::new(), Vec::new());
    let module = theme.bundle.as_mut().unwrap().wasm.as_mut().unwrap();
    module.deforms_windows = false;
    module.links_controls = false;
    module.allowed_layers.clear();
    module.chrome_slots = vec![
        BundleChromeSlotKind::PanelBarSpare,
        BundleChromeSlotKind::WindowTitleSpare,
    ];
    prepare_parts(theme, WasmTrustContext::BuiltInTheme, &source)
}

const SLOT_BAR: [f32; 4] = [0.3, 0.3, 0.3, 1.0];
const SLOT_TITLE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const SLOT_COVER: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

/// A 64 x 48 desktop whose shell chrome holds a window's title bar (blue, along the top) and
/// the panel bar (grey, along the bottom) in their groups, a menu (white) over the bar's left
/// end, and a label among the bar's controls at its right end.
fn chrome_desktop_scene(seq: u64) -> SceneDeltaBatch {
    use seeddesk_core::renderer_protocol::{
        panel_bar_group, window_chrome_group, WindowChromePart,
    };
    let bar = panel_bar_group(0);
    let title = window_chrome_group(7, WindowChromePart::Bar).unwrap();
    let deltas = vec![
        SceneDelta::Reset {
            scene_id: SceneId(1),
        },
        SceneDelta::UpsertNode(solid_box(101, [0.0, 32.0, 64.0, 16.0], SLOT_BAR)),
        SceneDelta::UpsertNode(SceneNode::new(
            NodeId(104),
            NodeKind::ControlAnchorNode {
                control_id: "host:label:clock".to_owned(),
                role: "label".to_owned(),
                name: "Clock".to_owned(),
                bounds: RectF::new(56.0, 34.0, 8.0, 12.0),
                source: None,
            },
        )),
        SceneDelta::UpsertNode(group_node(bar, vec![101, 104])),
        SceneDelta::UpsertNode(solid_box(102, [0.0, 0.0, 64.0, 12.0], SLOT_TITLE)),
        SceneDelta::UpsertNode(group_node(title, vec![102])),
        SceneDelta::UpsertNode(solid_box(103, [0.0, 32.0, 16.0, 16.0], SLOT_COVER)),
        SceneDelta::UpsertNode(group_node(5, vec![title, bar, 103])),
        SceneDelta::UpsertNode(group_node(DESKTOP_ROOT_ID.0, vec![5])),
        SceneDelta::SetRoot(Some(DESKTOP_ROOT_ID)),
    ];
    scene_batch(1, seq, deltas)
}

fn chrome_slots_on(output_id: u32) -> Vec<seeddesk_core::renderer_protocol::WireChromeSlot> {
    use seeddesk_core::renderer_protocol::{
        panel_bar_group, window_chrome_group, WindowChromePart, WireChromeSlot, WireChromeSlotKind,
    };
    vec![
        WireChromeSlot {
            slot_id: 11,
            kind: WireChromeSlotKind::PanelBarSpare,
            output_id,
            target_group_id: panel_bar_group(0),
            anonymized_target_id: 0,
            edge_flags: 0,
            bounds: [16.0, 34.0, 48.0, 12.0],
            anchor: [0.0; 4],
            // Short of the label at the bar's right end.
            visible_clips: vec![[16.0, 34.0, 40.0, 12.0]],
            linked_controls: vec![0xABCD],
            active_control_index: Some(0),
        },
        WireChromeSlot {
            slot_id: 12,
            kind: WireChromeSlotKind::WindowTitleSpare,
            output_id,
            target_group_id: window_chrome_group(7, WindowChromePart::Bar).unwrap(),
            anonymized_target_id: 0x55,
            edge_flags: 0,
            bounds: [0.0, 0.0, 64.0, 12.0],
            anchor: [0.0; 4],
            // Another window covers the middle of the title bar.
            visible_clips: vec![[0.0, 0.0, 20.0, 12.0], [40.0, 0.0, 24.0, 12.0]],
            linked_controls: Vec::new(),
            active_control_index: None,
        },
    ]
}

fn slot_step(links: bool, titles: bool) -> RendererMessage {
    RendererMessage::WorldStepInput {
        now_ms: None,
        events: Vec::new(),
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: false,
        allow_window_geometry: false,
        allow_window_deform: false,
        pointer_withheld: true,
        host_card_shown: false,
        chrome_slots: chrome_slots_on(1),
        allow_link_controls: links,
        allow_window_title_slots: titles,
    }
}

fn is_red(pixel: [u8; 4]) -> bool {
    pixel[0] > 200 && pixel[1] < 50 && pixel[2] < 50
}

/// Where the module's red shows: the panel bar's slot, the title bar's left and right
/// pieces, the menu over the bar, the label, and the covered middle of the title bar.
fn slot_pixels(harness: &RendererTestHarness) -> [bool; 6] {
    [(30, 40), (10, 6), (50, 6), (8, 40), (60, 40), (30, 6)]
        .map(|(x, y)| is_red(harness.pixel(1, x, y)))
}

#[test]
fn chrome_slots_draw_at_the_chrome_s_depth_clipped_to_where_they_show() {
    let bg = [0.0f32, 0.0, 0.0, 1.0];
    let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 64, 48)]);
    harness.server.stage_prepared_theme_bundle(slot_world());
    let slice = harness.write_batch(&chrome_desktop_scene(1));
    harness.post(slot_step(true, true));
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(slice)
            .background(bg),
    );
    harness.server.wait_for_theme_module();
    harness.server.world_vm_draws_its_own_frame = true;
    let mut at = 1_016_000_000;
    let mut frame = |harness: &mut RendererTestHarness,
                     request: fn(FrameRequest) -> FrameRequest| {
        at += 16_000_000;
        let reply = harness.submit(request(FrameRequest::new(1).at(at).background(bg)));
        assert!(
            matches!(reply, RendererMessage::FrameReady { status, .. } if status != FrameStatus::Rejected),
            "{reply:?}"
        );
    };
    frame(&mut harness, |r| r);
    // In both slots, over the label's zone only where the slot shows, under the menu drawn
    // after the bar, and on the title bar only where no other window covers it.
    assert_eq!(
        slot_pixels(&harness),
        [true, true, true, false, false, false]
    );
    assert_eq!(harness.pixel(1, 8, 40)[..3], [255, 255, 255]);
    let composed = &harness.server.composed_frames[&(1, ScenePlaneKind::Normal)].tree;
    let title = seeddesk_core::renderer_protocol::window_chrome_group(
        7,
        seeddesk_core::renderer_protocol::WindowChromePart::Bar,
    )
    .unwrap();
    let Some(NodeKind::Group { children, .. }) = composed.node(NodeId(title)).map(|n| &n.kind)
    else {
        panic!("the title bar's group");
    };
    // Its own box, then one placed and clipped copy of the slot's group per visible piece.
    assert_eq!(children.len(), 3, "{children:?}");
    for wrapper in &children[1..] {
        assert!(matches!(
            composed.node(*wrapper).map(|n| &n.kind),
            Some(NodeKind::Group { clip: Some(_), .. })
        ));
    }

    // Each slot only with its own permission from the broker.
    harness.post(slot_step(false, true));
    frame(&mut harness, |r| r);
    assert_eq!(
        slot_pixels(&harness),
        [false, true, true, false, false, false]
    );
    harness.post(slot_step(true, false));
    frame(&mut harness, |r| r);
    assert_eq!(
        slot_pixels(&harness),
        [true, false, false, false, false, false]
    );

    // Never where the person asked for stillness or contrast, on the lock screen, or in a
    // background drawn apart from the desktop.
    harness.post(slot_step(true, true));
    frame(&mut harness, |r| r);
    assert_eq!(
        slot_pixels(&harness),
        [true, true, true, false, false, false]
    );
    for request in [
        (|r: FrameRequest| r.a11y([false, true, false])) as fn(FrameRequest) -> FrameRequest,
        |r| r.a11y([false, false, true]),
        |r| r.a11y([true, false, false]),
        |r| r.plane(ScenePlaneKind::Exclusive),
        |r| r.background_only(),
    ] {
        frame(&mut harness, request);
        assert_eq!(slot_pixels(&harness), [false; 6]);
    }

    // Nor in a capture of the desktop.
    frame(&mut harness, |r| r);
    assert_eq!(
        slot_pixels(&harness),
        [true, true, true, false, false, false]
    );
    let capture_slice = harness.write_batch(&chrome_desktop_scene(2));
    let (reply, target) = harness.submit_capture(1, 64, 48, capture_slice, bg);
    assert!(
        matches!(reply, RendererMessage::CaptureReady { .. }),
        "{reply:?}"
    );
    assert!(!is_red(pixel_at(&target, 64 * 4, 30, 40)));
}

#[test]
fn a_module_keeps_only_the_chrome_slots_and_control_links_it_is_granted() {
    use seeddesk_render::theme_bundle::BundleChromeSlotKind::{PanelBarSpare, WindowTitleSpare};
    let base = ThemeBundlePermissions {
        run_module: true,
        ..Default::default()
    };
    for (permissions, slots, links, runs) in [
        (base, vec![], false, false),
        (
            ThemeBundlePermissions {
                link_controls: true,
                ..base
            },
            vec![PanelBarSpare],
            true,
            true,
        ),
        (
            ThemeBundlePermissions {
                react_to_windows: true,
                ..base
            },
            vec![WindowTitleSpare],
            false,
            true,
        ),
        (
            ThemeBundlePermissions {
                link_controls: true,
                react_to_windows: true,
                ..base
            },
            vec![PanelBarSpare, WindowTitleSpare],
            true,
            true,
        ),
        // Linking controls and reacting to windows run nothing without running the module.
        (
            ThemeBundlePermissions {
                link_controls: true,
                react_to_windows: true,
                ..Default::default()
            },
            vec![],
            false,
            false,
        ),
    ] {
        let (mut theme, _) =
            world_bundle_parts("slots", slot_filling_wasm(), Vec::new(), Vec::new());
        let module = theme.bundle.as_mut().unwrap().wasm.as_mut().unwrap();
        module.deforms_windows = false;
        module.links_controls = true;
        module.allowed_layers.clear();
        module.chrome_slots = vec![PanelBarSpare, WindowTitleSpare];
        super::restrict_bundle(&mut theme, permissions);
        let module = theme.bundle.as_ref().unwrap().wasm.as_ref();
        assert_eq!(module.is_some(), runs, "{permissions:?}");
        if let Some(module) = module {
            assert_eq!(module.chrome_slots, slots, "{permissions:?}");
            assert_eq!(module.links_controls, links, "{permissions:?}");
        }
    }
}

#[test]
fn control_impulses_reach_a_world_only_while_the_broker_and_daemon_allow_linking_controls() {
    // The audio world above answers control 4 by turning its box blue.
    let probe = |links: bool, module_links: bool, host_card: bool| -> bool {
        let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 48, 48)]);
        let mut bundle =
            prepare_world_bundle("world-links", audio_world_wasm(), Vec::new(), Vec::new());
        if let Some(module) = bundle
            .theme
            .bundle
            .as_mut()
            .and_then(|bundle| bundle.wasm.as_mut())
        {
            module.links_controls = module_links;
        }
        harness.server.stage_prepared_theme_bundle(bundle);
        let slice = harness.write_batch(&plain_desktop_scene(1, [48.0, 48.0], false));
        let bg = [0.02f32, 0.02, 0.02, 1.0];
        let _ = harness.submit(
            FrameRequest::new(1)
                .at(1_000_000_000)
                .slice(slice)
                .background(bg),
        );
        harness.server.wait_for_theme_module();
        harness.server.world_vm_draws_its_own_frame = true;
        harness.post(RendererMessage::WorldStepInput {
            now_ms: None,
            events: vec![WireWorldEvent::ControlStateChanged {
                control_id: 4,
                value: 1.0,
            }],
            windows: Vec::new(),
            lattice_requests: Vec::new(),
            audio_enabled: false,
            allow_window_geometry: false,
            allow_window_deform: false,
            // The pointer is never what withholds a control.
            pointer_withheld: true,
            host_card_shown: host_card,
            chrome_slots: Vec::new(),
            allow_link_controls: links,
            allow_window_title_slots: false,
        });
        let _ = harness.submit(FrameRequest::new(1).at(1_016_000_000).background(bg));
        let pixel = harness.pixel(1, 12, 12);
        pixel[2] > 200 && pixel[0] < 50
    };
    assert!(probe(true, true, false));
    assert!(!probe(false, true, false));
    assert!(!probe(true, false, false));
    assert!(!probe(true, true, true));
}

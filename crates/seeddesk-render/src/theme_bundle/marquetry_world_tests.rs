//! Marquetry's world module fits veneers and studs around the windows and hands the board to the
//! theme's own `marquetry-cabinet` material, which shades every device pixel: grain, rings,
//! sheen, brass edges, compass, rivets, nacre, and the veneer in flight turned about its pin.
//! These tests hold the board, the material, the pixels on every tier, the budgets and the
//! accessibility settings to that, and hold the module to an ordinary theme's rules.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{named, AssetDecodeBudgets};
use seeddesk_scene::{
    FrameEvalContext, MaterialInput, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree,
    ShaderId, TileCacheHint, Transform3D,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::{AccessibilityOverrides, QualityLevel};
use crate::sandbox::{
    measured_quality_cost, world_data_texture_resource_id, AnonymizedWindowRect, DecorationLayer,
    HostProtectedZones, OutputSnapshot, SandboxPlanePolicy, WorldEvent, WorldPolicy,
    WorldRenderRequest, WorldVmRunner, WorldWakeState, MAX_DATA_TEXTURE_SLOTS,
};
use crate::wgsl::{
    validate_and_compile_with_policy, ShaderCompileWorker, ShaderCompileWorkerConfig, ShaderPolicy,
};
use crate::RenderTier;

/// One data texture row per display: a texel per grid cell, then the grid and the veneer in
/// flight, for each of the module's eight cabinets.
const CELLS: usize = 192;
const ROW_TEXELS: usize = CELLS + 2;
const CABINETS: usize = 8;

const SLIDE: u32 = 1;
const PIVOT: u32 = 2;
const DROP: u32 = 3;

/// A small display whose 5 × 3 grid of 112 px cells leaves one stud.
const SMALL: RectF = RectF::new(0.0, 0.0, 640.0, 360.0);

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig {
        worker_threads: 1,
        ..ShaderCompileWorkerConfig::default()
    })
    .unwrap()
}

fn renderer_config() -> SceneRendererConfig {
    SceneRendererConfig {
        allow_software_vulkan: true,
        target_frame_budget_us: Some(6_944),
        initial_quality: QualityLevel::High,
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    }
}

fn renderer(tier: RenderTier) -> SceneRenderer {
    SceneRenderer::with_tier(tier, renderer_config())
        .unwrap_or_else(|err| panic!("tier {tier:?} must be available: {err:#}"))
}

fn cpu_renderer() -> SceneRenderer {
    renderer(RenderTier::Cpu)
}

fn world_policy(a11y: AccessibilityOverrides, plane: SandboxPlanePolicy) -> WorldPolicy {
    WorldPolicy {
        accessibility: a11y,
        plane_policy: plane,
        pointer_withheld: true,
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

fn installed_runner() -> WorldVmRunner {
    let worker = worker();
    let mut probe = cpu_renderer();
    let prepared = prepare_shipped_bundle("marquetry", &worker, &mut probe).unwrap();
    let factory = prepared.world_module.expect("marquetry world module");
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(world_policy(
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
    ));
    runner.install(Some(factory));
    runner
}

fn render_output(
    runner: &WorldVmRunner,
    output_id: u32,
    now_ms: f64,
    viewport: RectF,
    scale_factor: f32,
) -> OutputSnapshot {
    runner.advance(now_ms);
    runner.request_output_render(
        output_id,
        WorldRenderRequest {
            viewport,
            scale_factor,
            protected: HostProtectedZones::default(),
        },
    );
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    (*runner
        .latest_snapshot(output_id)
        .expect("marquetry snapshot"))
    .clone()
}

fn window(id: u64, rect: RectF) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect: [rect.x, rect.y, rect.width, rect.height],
        focused: true,
    }
}

fn decoration_signature(snap: &OutputSnapshot) -> Vec<(DecorationLayer, Option<NodeId>, NodeKind)> {
    snap.decorations
        .iter()
        .map(|d| (d.layer, d.parent_id, d.node.kind.clone()))
        .collect()
}

fn assert_clean_stats(snap: &OutputSnapshot, context: &str) {
    assert_eq!(
        snap.stats.stripped_over_budget, 0,
        "{context}: over-budget drops"
    );
    assert_eq!(
        snap.stats.stripped_forbidden_kind, 0,
        "{context}: forbidden node drops"
    );
    assert_eq!(
        snap.stats.stripped_disallowed_layer, 0,
        "{context}: disallowed layer drops"
    );
    assert_eq!(
        snap.stats.stripped_offscreen, 0,
        "{context}: offscreen drops"
    );
    assert_eq!(
        snap.stats.stripped_spoof_overlap, 0,
        "{context}: spoof overlap drops"
    );
}

/// The picture's one decoration: the cabinet material over the whole display on the background,
/// its shader and the four uniforms the module wrote.
fn cabinet_pass(snap: &OutputSnapshot) -> (ShaderId, [f32; 4]) {
    assert_eq!(
        snap.decorations.len(),
        1,
        "the material draws the whole cabinet: {:?}",
        decoration_signature(snap)
    );
    let drawn = &snap.decorations[0];
    assert_eq!(drawn.layer, DecorationLayer::Background);
    let NodeKind::MaterialPass {
        shader_id,
        uniforms,
        bounds,
        ping_pong_id,
        ..
    } = &drawn.node.kind
    else {
        panic!("expected the cabinet material, got {:?}", drawn.node.kind);
    };
    let view = snap.request.viewport;
    assert_eq!(*bounds, RectF::new(0.0, 0.0, view.width, view.height));
    assert_eq!(*ping_pong_id, None);
    (
        *shader_id,
        [uniforms[0], uniforms[1], uniforms[2], uniforms[3]],
    )
}

/// What a cell shows, as the material reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Bare,
    Stud,
    /// One end of a veneer whose other end lies to the right, left, below or above (0..4).
    Veneer(u32),
}

/// One display's board as its row of the data texture holds it.
#[derive(Clone, Debug, PartialEq)]
struct Board {
    left: f32,
    top: f32,
    pitch: f32,
    cols: usize,
    rows: usize,
    side: f32,
    cells: Vec<[f32; 4]>,
    mode: u32,
    flight_code: u32,
    pin: usize,
    /// The eased progress the module wrote for the veneer in flight.
    flight: f32,
}

impl Board {
    fn shown(&self, index: usize) -> Shown {
        match self.cells[index][0] as u32 {
            0 => Shown::Bare,
            1 => Shown::Stud,
            kind @ 2..=5 => Shown::Veneer(kind - 2),
            other => panic!("unknown cell kind {other}"),
        }
    }

    fn count(&self) -> usize {
        self.cols * self.rows
    }

    fn veneer_ends(&self) -> usize {
        (0..self.count())
            .filter(|&i| matches!(self.shown(i), Shown::Veneer(_)))
            .count()
    }

    fn studs(&self) -> usize {
        (0..self.count())
            .filter(|&i| self.shown(i) == Shown::Stud)
            .count()
    }

    fn threads(&self) -> usize {
        self.cells.iter().filter(|cell| cell[2] != 0.0).count()
    }

    fn cell_rect(&self, index: usize) -> RectF {
        RectF::new(
            self.left + (index % self.cols) as f32 * self.pitch,
            self.top + (index / self.cols) as f32 * self.pitch,
            self.pitch,
            self.pitch,
        )
    }

    fn centre(&self, index: usize) -> [f32; 2] {
        let r = self.cell_rect(index);
        [r.x + r.width * 0.5, r.y + r.height * 0.5]
    }

    /// Every veneer's two ends point at each other, and no cell beyond the grid shows anything.
    fn assert_consistent(&self, label: &str) {
        for i in 0..self.count() {
            if let Shown::Veneer(dir) = self.shown(i) {
                let other = match dir {
                    0 => i + 1,
                    1 => i - 1,
                    2 => i + self.cols,
                    _ => i - self.cols,
                };
                let back = match dir {
                    0 => 1,
                    1 => 0,
                    2 => 3,
                    _ => 2,
                };
                assert_eq!(self.shown(other), Shown::Veneer(back), "{label}: cell {i}");
                assert_eq!(self.cells[i][1], self.cells[other][1], "{label}: one wood");
                assert!((0.0..=2.0).contains(&self.cells[i][1]), "{label}");
            }
        }
        assert!(
            self.cells[self.count()..].iter().all(|c| *c == [0.0; 4]),
            "{label}"
        );
    }
}

/// The board `snap`'s material reads: the row its uniforms name.
fn board(snap: &OutputSnapshot) -> Board {
    let (_, [row, flight, width, height]) = cabinet_pass(snap);
    let view = snap.request.viewport;
    assert_eq!([width, height], [view.width, view.height]);
    assert!(row >= 1.0 && row.fract() == 0.0, "row + 1 = {row}");
    let row = row as usize - 1;
    assert!(row < CABINETS);
    let texture = snap.data_textures[0]
        .as_ref()
        .expect("the board was written");
    assert_eq!(
        (texture.width, texture.height),
        (ROW_TEXELS as u32, CABINETS as u32)
    );
    let texels = &texture.texels[row * ROW_TEXELS..(row + 1) * ROW_TEXELS];
    let [left, top, pitch, cols] = texels[CELLS];
    let [rows, side, code, pin] = texels[CELLS + 1];
    let code = code as u32;
    let board = Board {
        left,
        top,
        pitch,
        cols: cols as usize,
        rows: rows as usize,
        side,
        cells: texels[..CELLS].to_vec(),
        mode: code & 3,
        flight_code: code,
        pin: pin as usize,
        flight,
    };
    assert!(board.count() <= CELLS && board.cols <= 32 && board.rows <= 32);
    board
}

/// Renders a picture as the renderer does: the module's decorations, its material reading the
/// world's data texture, on `tier` at `scale` device pixels per logical pixel.
fn rendered(snap: &OutputSnapshot, tier: RenderTier, scale: f32) -> (Vec<u8>, [u32; 2]) {
    let mut renderer = renderer(tier);
    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(prepare_shipped_bundle("marquetry", &worker(), &mut renderer).unwrap());
    switcher
        .commit_on_vblank(&mut renderer, 1)
        .unwrap()
        .unwrap();
    let mut uploaded = [None; MAX_DATA_TEXTURE_SLOTS];
    assert!(renderer
        .sync_world_data_textures(&snap.data_textures, &mut uploaded)
        .unwrap());
    let boards = world_data_texture_resource_id(0).unwrap();
    let mut tree = SceneTree::new(SceneId(0x4d41_5251));
    let root = NodeId(1);
    for drawn in &snap.decorations {
        let mut node = drawn.node.clone();
        if let NodeKind::MaterialPass { inputs, .. } = &mut node.kind {
            inputs.push(MaterialInput::Resource(boards));
        }
        tree.upsert_node(node).unwrap();
    }
    let group = NodeKind::Group {
        transform: Transform3D::scale(scale, scale, 1.0),
        clip: None,
        opacity: 1.0,
        tile_cache: TileCacheHint::Auto,
        children: snap.decorations.iter().map(|d| d.node.id).collect(),
    };
    tree.upsert_node(SceneNode::new(root, group)).unwrap();
    tree.set_root(Some(root)).unwrap();
    let view = snap.request.viewport;
    let size = [(view.width * scale) as u32, (view.height * scale) as u32];
    let frame = renderer
        .render_scene(&tree, &FrameEvalContext::default(), size)
        .unwrap();
    (frame.pixels.to_vec(), size)
}

/// Draws the cabinet material alone over `SMALL` with these uniforms and, if given, this board
/// texture, and answers the frame.
fn material_alone(
    uniforms: [f32; 4],
    texture: Option<(u32, u32, &[[f32; 4]])>,
    tier: RenderTier,
) -> Vec<u8> {
    let mut renderer = renderer(tier);
    let prepared = prepare_shipped_bundle("marquetry", &worker(), &mut renderer).unwrap();
    let shader = prepared.materials[0].shader_id;
    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(prepared);
    switcher
        .commit_on_vblank(&mut renderer, 1)
        .unwrap()
        .unwrap();
    let mut inputs = Vec::new();
    if let Some((width, height, texels)) = texture {
        let id = world_data_texture_resource_id(1).unwrap();
        renderer
            .register_data_texture(id, width, height, texels)
            .unwrap();
        inputs.push(MaterialInput::Resource(id));
    }
    let mut all = [0.0; 16];
    all[..4].copy_from_slice(&uniforms);
    let pass = SceneNode::new(
        NodeId(2),
        NodeKind::MaterialPass {
            bounds: RectF::new(0.0, 0.0, SMALL.width, SMALL.height),
            shader_id: shader,
            uniforms: all,
            inputs,
            ping_pong_id: None,
            quality_cost: 1,
        },
    );
    let mut tree = SceneTree::new(SceneId(11));
    let root = NodeId(1);
    let group = NodeKind::Group {
        transform: Transform3D::IDENTITY,
        clip: None,
        opacity: 1.0,
        tile_cache: TileCacheHint::Auto,
        children: vec![pass.id],
    };
    tree.upsert_node(pass).unwrap();
    tree.upsert_node(SceneNode::new(root, group)).unwrap();
    tree.set_root(Some(root)).unwrap();
    renderer
        .render_scene(
            &tree,
            &FrameEvalContext::default(),
            [SMALL.width as u32, SMALL.height as u32],
        )
        .unwrap()
        .pixels
        .to_vec()
}

fn pixel(frame: &[u8], width: u32, x: f32, y: f32) -> [f32; 3] {
    let at = ((y as u32 * width + x as u32) * 4) as usize;
    [
        f32::from(frame[at]),
        f32::from(frame[at + 1]),
        f32::from(frame[at + 2]),
    ]
}

fn is_veneer([r, _, b]: [f32; 3]) -> bool {
    r > 150.0 && r > b + 60.0
}

fn is_nacre([r, g, b]: [f32; 3]) -> bool {
    g > 150.0 && b > 125.0 && r < b + 60.0
}

fn is_recess([r, g, b]: [f32; 3]) -> bool {
    r < 120.0 && g < 70.0 && b < 50.0
}

#[test]
fn marquetry_built_in_and_external_repository_prepare_and_draw_alike() {
    let compiled = shipped_theme_wasm("marquetry")
        .expect("marquetry ships a compiled Rust WASM module via seeddesk-theme-wasm");
    let interface = read_interface(compiled.bytes).expect("valid compiled marquetry WASM module");
    assert!(
        interface
            .imports
            .iter()
            .all(|(module, _)| module == HOST_MODULE),
        "only {HOST_MODULE} imports are allowed: {:?}",
        interface.imports
    );
    assert!(
        interface.exports.iter().any(|e| e == "world_step")
            && interface.exports.iter().any(|e| e == "world_render_output"),
        "expected world_step and world_render_output exports, got {:?}",
        interface.exports
    );
    let theme = named("marquetry").expect("marquetry theme parses");
    let wasm = theme
        .bundle
        .as_ref()
        .and_then(|b| b.wasm.as_ref())
        .expect("marquetry declares bundle.wasm");
    assert!(
        wasm.sha256.is_empty(),
        "built-in compiled marquetry.wasm omits sha256 in theme.json"
    );
    assert_eq!(wasm.allowed_layers, vec![WasmDecorationLayer::Background]);
    assert!(
        wasm.max_memory_bytes <= 1_048_576,
        "marquetry max_memory_bytes ({}) must be <= 1 MiB",
        wasm.max_memory_bytes
    );
    assert!(
        interface.memory_pages * 65_536 <= wasm.max_memory_bytes as usize,
        "marquetry linear memory ({} pages) must fit declared max_memory_bytes ({})",
        interface.memory_pages,
        wasm.max_memory_bytes
    );
    assert!(
        compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes,
        "marquetry.wasm ({} bytes) must fit STRICT_UNTRUSTED",
        compiled.bytes.len()
    );

    let worker = worker();
    let mut built_in_probe = cpu_renderer();
    let built_in = prepare_shipped_bundle("marquetry", &worker, &mut built_in_probe)
        .expect("prepare_shipped_bundle(marquetry) succeeds");
    assert_eq!(built_in.trust, WasmTrustContext::BuiltInTheme);
    // Measured on the cabinet material's own grounds, with High contrast off and on.
    assert!(built_in.readability_normal.reads());
    assert!(built_in.readability_high_contrast.reads());
    assert!(built_in.module.is_none());
    assert_eq!(built_in.materials.len(), 1);
    let shader = built_in.materials[0].shader_id;
    let built_in_factory = built_in
        .world_module
        .clone()
        .expect("built-in marquetry world module");

    // Prepare the exact same compiled `.wasm` as an untrusted ExternalRepository
    // theme under STRICT_UNTRUSTED budgets.
    let mut external_theme = theme.clone();
    let ext_wasm = external_theme
        .bundle
        .as_mut()
        .unwrap()
        .wasm
        .as_mut()
        .unwrap();
    ext_wasm.sha256 = compiled.sha256.to_owned();
    ext_wasm.origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "wasm-src/lib.rs".to_owned(),
        toolchain_pin: "rust-pinned".to_owned(),
        source_sha256: "0".repeat(64),
    };
    let source = shipped_bundle_source("marquetry").expect("marquetry bundle source");
    let external_trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(compiled.sha256),
        sighted: false,
    };
    let mut ext_probe = cpu_renderer();
    let external = ThemeBundleLoader::prepare(
        external_theme,
        external_trust,
        &source,
        &worker,
        &mut ext_probe,
    )
    .expect("marquetry must load identically under ExternalRepository STRICT_UNTRUSTED");
    assert_eq!(external.trust, external_trust);
    assert_eq!(external.materials[0].shader_id, shader);
    let external_factory = external
        .world_module
        .expect("external marquetry world module");

    let built_in_runner = WorldVmRunner::spawn().unwrap();
    let external_runner = WorldVmRunner::spawn().unwrap();
    let normal = world_policy(
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
    );
    built_in_runner.set_policy(normal);
    external_runner.set_policy(normal);
    built_in_runner.install(Some(built_in_factory));
    external_runner.install(Some(external_factory));

    let viewport = RectF::new(0.0, 0.0, 1920.0, 1080.0);
    let win_a = window(1, RectF::new(540.0, 260.0, 520.0, 380.0));
    let win_b = window(1, RectF::new(760.0, 320.0, 520.0, 380.0));
    for (label, now_ms, rects) in [
        ("empty-desk", 1_000.0, &[][..]),
        ("window-open-start", 2_000.0, &[win_a][..]),
        ("window-open-mid", 2_160.0, &[win_a][..]),
        ("window-open-settled", 6_000.0, &[win_a][..]),
        ("window-moved-mid", 6_160.0, &[win_b][..]),
    ] {
        built_in_runner.set_window_rects(rects);
        external_runner.set_window_rects(rects);
        let bi_snap = render_output(&built_in_runner, 1, now_ms, viewport, 1.0);
        let ext_snap = render_output(&external_runner, 1, now_ms, viewport, 1.0);
        assert_clean_stats(&bi_snap, label);
        assert_eq!(cabinet_pass(&bi_snap).0, shader, "{label}");
        assert_eq!(
            decoration_signature(&bi_snap),
            decoration_signature(&ext_snap),
            "{label}: BuiltIn and ExternalRepository must emit identical decorations"
        );
        assert_eq!(board(&bi_snap), board(&ext_snap), "{label}: one board");
        board(&bi_snap).assert_consistent(label);
        assert_eq!(bi_snap.stats, ext_snap.stats, "{label}: identical stats");
        assert_eq!(
            built_in_runner.wake_state(now_ms),
            external_runner.wake_state(now_ms),
            "{label}: identical wake_state"
        );
        assert_eq!(
            bi_snap.fuel_used, ext_snap.fuel_used,
            "{label}: identical render fuel"
        );
    }
}

#[test]
fn the_cabinet_material_keeps_the_theme_policy_and_its_manifest() {
    let theme = named("marquetry").unwrap();
    let bundle = theme.bundle.as_ref().unwrap();
    assert_eq!(bundle.materials.len(), 1);
    let material = &bundle.materials[0];
    assert_eq!(material.id, "marquetry-cabinet");
    assert_eq!(material.role, BundleMaterialRole::LivingBackground);
    assert_eq!(material.wgsl_path, "materials/marquetry-cabinet.wgsl");
    // Still where nothing moves: the board is the module's, and Reduce motion keeps the
    // cabinet as it stands.
    assert!(material.kept_under_reduce_motion);
    assert!(!material.uses_clock && !material.uses_pointer && !material.uses_rain);
    assert!(!material.reads_screen);
    assert_eq!(material.read_ping_pong_id, None);
    // The desktop's own pass names no display row and draws the bare recess.
    assert_eq!(material.uniforms, [0.0; 16]);
    let source = shipped_bundle_source("marquetry").unwrap();
    let wgsl = source
        .read_asset(&material.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
        .unwrap();
    assert_eq!(material.sha256, bundle_file_sha256(&wgsl));
    let wgsl = String::from_utf8(wgsl).unwrap();
    assert!(wgsl.starts_with(crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL));
    let policy = ShaderPolicy::theme_material();
    assert_eq!((policy.max_loop_iterations, policy.max_loop_depth), (64, 3));
    assert_eq!(
        (policy.max_texture_samples, policy.max_alu_ops),
        (32, 2_048)
    );
    assert_eq!((policy.max_statements, policy.max_cost_score), (512, 4_096));
    assert!(policy.restrict_gles_bounds && policy.theme_profile);
    let compiled = validate_and_compile_with_policy(&wgsl, &policy).unwrap();
    let cost = &compiled.cost;
    // The grid, the flight and the pixel's own cell: three texels, whatever the board holds.
    assert!(cost.estimated_texture_samples <= 3, "{cost:?}");
    assert_eq!(cost.max_loop_depth, 0, "{cost:?}");
    assert!(cost.estimated_alu_ops <= 1_536, "{cost:?}");
    // Declared honestly: neither below what it measures nor padded above it.
    assert_eq!(
        measured_quality_cost(cost),
        material.quality_cost,
        "{cost:?}"
    );
    assert_eq!(compiled.glsl_es.len(), 2);
    println!("marquetry-cabinet: {cost:?}");
}

#[test]
fn marquetry_fits_open_margins_repairs_smoothly_on_window_changes_and_settles_to_idle() {
    let runner = installed_runner();
    let viewport = RectF::new(0.0, 0.0, 1920.0, 1080.0);

    // 1. Cold start with no windows: a full 16 × 9 board of 72 veneers, immediately settled.
    let empty_snap = render_output(&runner, 1, 1_000.0, viewport, 1.0);
    assert_clean_stats(&empty_snap, "cold-empty");
    let empty = board(&empty_snap);
    empty.assert_consistent("cold-empty");
    assert_eq!(
        (empty.left, empty.top, empty.pitch, empty.cols, empty.rows),
        (64.0, 36.0, 112.0, 16, 9)
    );
    assert_eq!(empty.side, 112.0, "a veneer is a whole cell across");
    assert_eq!(empty.veneer_ends(), 144);
    assert_eq!(empty.studs(), 0);
    assert_eq!((empty.mode, empty.threads(), empty.flight), (0, 0, 0.0));
    assert_eq!(
        runner.wake_state(1_000.0),
        WorldWakeState::Idle,
        "static settled marquetry desk must burn zero idle wakeups"
    );
    let steps_when_settled = runner.call_counts().steps;
    runner.advance(2_000.0);
    runner.wait_idle();
    assert_eq!(
        runner.call_counts().steps,
        steps_when_settled,
        "advancing clock while settled must burn zero idle steps"
    );

    // 2. A window over columns 5..=8 and rows 2..=5 breaks the horizontal veneers there, and the
    //    repair seats the rest one exchange after another, each drawn in flight.
    let centre_window = RectF::new(630.0, 266.0, 430.0, 430.0);
    runner.set_window_rects(&[window(10, centre_window)]);
    let repair_start = render_output(&runner, 1, 3_000.0, viewport, 1.0);
    assert_clean_stats(&repair_start, "repair-start");
    assert_eq!(
        runner.wake_state(3_000.0),
        WorldWakeState::Immediate,
        "window cut requiring augmenting-path repair must wake smoothly"
    );
    let start = board(&repair_start);
    start.assert_consistent("repair-start");
    assert_ne!(start.mode, 0, "a veneer is in flight");
    assert!(
        start.threads() >= 2,
        "the repair's threads run from cell to cell"
    );
    let repair_mid = render_output(&runner, 1, 3_160.0, viewport, 1.0);
    assert_clean_stats(&repair_mid, "repair-mid");
    let mid = board(&repair_mid);
    mid.assert_consistent("repair-mid");
    assert_ne!(mid.mode, 0, "a veneer is still in flight");
    assert!((0.0..=1.0).contains(&mid.flight));
    assert_ne!(
        decoration_signature(&repair_start),
        decoration_signature(&repair_mid),
        "augmenting-path repair should animate smoothly across intermediate frames"
    );
    // While a seated veneer is in flight its pin shows nothing of its own and the end it frees
    // shows its stud, while a last veneer drops in between two studs; the veneer itself is the
    // material's to draw, turned.
    assert!(matches!(mid.mode, SLIDE | PIVOT | DROP));
    let pin_shows = if mid.mode == DROP {
        Shown::Stud
    } else {
        Shown::Bare
    };
    assert_eq!(mid.shown(mid.pin), pin_shows);

    // Past the repair's whole time it settles back to Idle with nothing in flight.
    let repair_settled = render_output(&runner, 1, 8_500.0, viewport, 1.0);
    assert_clean_stats(&repair_settled, "repair-settled");
    assert_eq!(
        runner.wake_state(8_500.0),
        WorldWakeState::Idle,
        "marquetry must settle back to Idle once window repair finishes"
    );
    let settled = board(&repair_settled);
    settled.assert_consistent("repair-settled");
    assert_eq!((settled.mode, settled.threads()), (0, 0));

    // No veneer or stud lies under the window, and all four margins around it hold veneers.
    let mut margins = [0usize; 4];
    for i in 0..settled.count() {
        let shown = settled.shown(i);
        let cell = settled.cell_rect(i);
        if cell
            .intersect(centre_window)
            .is_some_and(|o| o.width * o.height > 0.0)
        {
            assert_eq!(shown, Shown::Bare, "cell {i} lies under the window");
            continue;
        }
        if matches!(shown, Shown::Veneer(_)) {
            let [cx, cy] = settled.centre(i);
            margins[0] += usize::from(cx < centre_window.x);
            margins[1] += usize::from(cx > centre_window.right());
            margins[2] += usize::from(cy < centre_window.y);
            margins[3] += usize::from(cy > centre_window.bottom());
        }
    }
    assert!(
        margins.iter().all(|&m| m > 10),
        "all four margins around the window hold veneers: {margins:?}"
    );
    assert!(settled.veneer_ends() < empty.veneer_ends());
    // Pairs that still fit stay seated: every veneer of the open desk clear of the window is
    // where it was, but for the ones the repair moved.
    let kept = (0..settled.count())
        .filter(|&i| settled.shown(i) == empty.shown(i))
        .count();
    assert!(kept > settled.count() * 2 / 3, "{kept}");

    // 3. Moving the window to the upper left refills the centre and clears the corner.
    let moved_window = RectF::new(180.0, 150.0, 320.0, 320.0);
    runner.set_window_rects(&[window(10, moved_window)]);
    let _ = render_output(&runner, 1, 9_000.0, viewport, 1.0);
    let moved_snap = render_output(&runner, 1, 14_500.0, viewport, 1.0);
    assert_clean_stats(&moved_snap, "moved-settled");
    assert_eq!(runner.wake_state(14_500.0), WorldWakeState::Idle);
    let moved = board(&moved_snap);
    moved.assert_consistent("moved-settled");
    let refilled = (0..moved.count()).any(|i| {
        let [cx, cy] = moved.centre(i);
        matches!(moved.shown(i), Shown::Veneer(_))
            && cx > centre_window.x
            && cx < centre_window.right()
            && cy > centre_window.y
            && cy < centre_window.bottom()
    });
    assert!(refilled, "moving the window away re-inlays the centre");

    // 4. Closing the window repairs back to the whole board and settles.
    runner.set_window_rects(&[]);
    let _ = render_output(&runner, 1, 15_000.0, viewport, 1.0);
    let closed_snap = render_output(&runner, 1, 20_500.0, viewport, 1.0);
    assert_clean_stats(&closed_snap, "closed-settled");
    assert_eq!(runner.wake_state(20_500.0), WorldWakeState::Idle);
    let closed = board(&closed_snap);
    closed.assert_consistent("closed-settled");
    assert_eq!(closed.veneer_ends(), 144);
    assert_eq!(closed.studs(), 0);

    // 5. Each display has its own row: a window on output 12 leaves negative-origin output 11
    //    exactly as it was.
    let left_output = RectF::new(-1920.0, 0.0, 1920.0, 1080.0);
    let right_output = RectF::new(0.0, 0.0, 1920.0, 1080.0);
    let left_before = render_output(&runner, 11, 21_000.0, left_output, 1.0);
    let right_before = render_output(&runner, 12, 21_000.0, right_output, 1.0);
    assert_eq!(board(&left_before).veneer_ends(), 144);
    assert_eq!(board(&right_before).veneer_ends(), 144);
    assert_ne!(
        cabinet_pass(&left_before).1[0],
        cabinet_pass(&right_before).1[0],
        "two displays, two rows"
    );
    runner.set_window_rects(&[window(22, RectF::new(400.0, 200.0, 500.0, 400.0))]);
    let _ = render_output(&runner, 12, 22_000.0, right_output, 1.0);
    let left_after = render_output(&runner, 11, 27_500.0, left_output, 1.0);
    let right_after = render_output(&runner, 12, 27_500.0, right_output, 1.0);
    assert_eq!(
        decoration_signature(&left_before),
        decoration_signature(&left_after)
    );
    assert_eq!(
        board(&left_before),
        board(&left_after),
        "a window on output 12 must not alter output 11"
    );
    assert!(board(&right_after).veneer_ends() < 144);
    assert_eq!(runner.wake_state(27_500.0), WorldWakeState::Idle);
}

#[test]
fn marquetry_paints_grain_brass_rivets_and_nacre_per_pixel_alike_on_every_tier() {
    let runner = installed_runner();
    let snap = render_output(&runner, 1, 1_000.0, SMALL, 1.0);
    assert_clean_stats(&snap, "small");
    let small = board(&snap);
    small.assert_consistent("small");
    assert_eq!(
        (small.left, small.top, small.cols, small.rows),
        (40.0, 12.0, 5, 3)
    );
    assert_eq!((small.veneer_ends(), small.studs()), (14, 1));
    let stud = (0..small.count())
        .find(|&i| small.shown(i) == Shown::Stud)
        .unwrap();
    let veneer = (0..small.count())
        .find(|&i| small.shown(i) == Shown::Veneer(0))
        .expect("a veneer lying lengthwise");
    let [vx, vy] = small.centre(veneer);
    // The veneer's middle lies on the seam between its two cells.
    let middle = [vx + small.pitch * 0.5, vy];

    let mut frames = Vec::new();
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let (frame, [width, _]) = rendered(&snap, tier, 1.0);
        let at = |x: f32, y: f32| pixel(&frame, width, x, y);
        // A countersunk brass rivet at the veneer's middle and at both shoulders.
        for x in [
            middle[0],
            middle[0] - 0.754 * 112.0,
            middle[0] + 0.754 * 112.0,
        ] {
            let [r, g, b] = at(x, middle[1] - 1.0);
            assert!(
                r > 180.0 && g > 120.0 && r > b + 80.0,
                "{tier:?}: brass rivet at {x}: {:?}",
                [r, g, b]
            );
        }
        // The rivet's ebony rim.
        assert!(
            is_recess(at(middle[0] + 0.052 * 112.0, middle[1])),
            "{tier:?}"
        );
        // Between rivet and compass and the brass edge the wood has a grain: many shades
        // within a few pixels, never one flat fill.
        let mut shades = std::collections::BTreeSet::new();
        for dy in -12..=12 {
            for dx in 0..14 {
                let p = at(
                    middle[0] + 48.0 + dx as f32,
                    middle[1] + 0.3 * 112.0 + dy as f32 * 0.5,
                );
                // Walnut, cherry or maple: warm whichever wood it is.
                let [r, g, b] = p;
                assert!(
                    r > g && g > b && r > b + 25.0,
                    "{tier:?}: wood at {dx},{dy}: {p:?}"
                );
                shades.insert(p.map(|c| c as u8));
            }
        }
        assert!(shades.len() > 40, "{tier:?}: {} shades", shades.len());
        // The bevelled brass edge: lit along the top, in shadow along the bottom.
        let top_edge = at(middle[0] + 30.0, vy - 56.0 + 112.0 * 0.024);
        let bottom_edge = at(middle[0] + 30.0, vy + 56.0 - 112.0 * 0.024);
        assert!(
            top_edge[0] > 180.0 && top_edge[0] > bottom_edge[0] + 60.0,
            "{tier:?}: {top_edge:?} over {bottom_edge:?}"
        );
        // The stud's nacre cabochon, its highlight up and to the left.
        let [sx, sy] = small.centre(stud);
        let glint = at(sx - 0.074 * small.side, sy - 0.092 * small.side);
        assert!(is_nacre(glint), "{tier:?}: nacre {glint:?}");
        assert!(glint[1] > 230.0, "{tier:?}: highlight {glint:?}");
        // Its turned brass bezel, lit on the upper left side.
        let bezel = at(
            sx - 0.262 * small.side * std::f32::consts::FRAC_1_SQRT_2,
            sy - 0.262 * small.side * std::f32::consts::FRAC_1_SQRT_2,
        );
        assert!(
            bezel[0] > 200.0 && bezel[0] > bezel[2] + 60.0,
            "{tier:?}: bezel {bezel:?}"
        );
        // The apron outside the grid carries a brass string seven pixels out.
        let string = at(small.left - 7.0, 180.0);
        let apron = at(small.left - 1.5, 180.0);
        assert!(
            string[0] > apron[0] + 25.0 && string[1] > apron[1] + 15.0,
            "{tier:?}: string {string:?} apron {apron:?}"
        );
        frames.push(frame);
    }
    // Every tier draws the same picture, but for rounding at the engraving's thresholds.
    let cpu = &frames[0];
    for (tier, frame) in [RenderTier::Gles3, RenderTier::Vulkan]
        .iter()
        .zip(&frames[1..])
    {
        let mut sum = 0u64;
        let mut far = 0usize;
        for (a, b) in cpu.iter().zip(frame) {
            let d = u64::from(a.abs_diff(*b));
            sum += d;
            far += usize::from(d > 48);
        }
        let mean = sum as f64 / cpu.len() as f64;
        assert!(mean < 2.0, "{tier:?}: mean difference {mean}");
        assert!(
            far < cpu.len() / 200,
            "{tier:?}: {far} channels differ widely"
        );
    }
}

/// A hand-made board for `SMALL`: one veneer swinging down about cell 7 (column 2, row 1) from
/// its seat over cells 7 and 8, with its threads, the stud it frees and the one it covers.
fn swinging_board(flight_code_tone: u32) -> Vec<[f32; 4]> {
    let mut row = vec![[0.0f32; 4]; ROW_TEXELS];
    row[8] = [1.0, 0.0, 0.0, 0.0];
    // Pearl down the new seam from 7 to 12, gold along the freed joint from 7 to 8.
    row[7] = [0.0, 0.0, (2 << 4 | 1) as f32, 0.0];
    row[8][2] = (1 << 2) as f32;
    row[12] = [1.0, 0.0, (2 << 6) as f32, 0.0];
    row[CELLS] = [40.0, 12.0, 112.0, 5.0];
    // Pivot, the given wood, the gap below (2), the freed end to the right (0).
    let code = PIVOT + 4 * flight_code_tone + 16 * 2;
    row[CELLS + 1] = [3.0, 112.0, code as f32, 7.0];
    row
}

#[test]
fn the_material_turns_the_veneer_in_flight_about_its_pin_and_lays_the_threads_over_it() {
    let row = swinging_board(2);
    let pin = [320.0f32, 180.0];
    // Halfway, the veneer lies at 45 degrees down and to the right of its pin.
    let axis = [std::f32::consts::FRAC_1_SQRT_2; 2];
    let across = [-axis[0], axis[1]];
    let diagonal = [
        pin[0] + axis[0] * 140.0 + across[0] * 20.0,
        pin[1] + axis[1] * 140.0 + across[1] * 20.0,
    ];
    // Where it lay at first, in the cell it frees, close by that cell's stud.
    let seat = [425.0, 195.0];
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let frame = |t: f32| {
            material_alone(
                [1.0, t, SMALL.width, SMALL.height],
                Some((ROW_TEXELS as u32, 1, &row)),
                tier,
            )
        };
        let at = |frame: &[u8], [x, y]: [f32; 2]| pixel(frame, SMALL.width as u32, x, y);
        let start = frame(0.0);
        let half = frame(0.5);
        let end = frame(1.0);
        assert!(
            is_veneer(at(&start, seat)),
            "{tier:?}: {:?}",
            at(&start, seat)
        );
        assert!(
            is_recess(at(&start, diagonal)),
            "{tier:?}: {:?}",
            at(&start, diagonal)
        );
        assert!(
            is_veneer(at(&half, diagonal)),
            "{tier:?}: {:?}",
            at(&half, diagonal)
        );
        assert!(is_nacre(at(&half, seat)), "{tier:?}: {:?}", at(&half, seat));
        assert!(
            is_recess(at(&end, diagonal)),
            "{tier:?}: {:?}",
            at(&end, diagonal)
        );
        assert!(is_nacre(at(&end, seat)), "{tier:?}: {:?}", at(&end, seat));
        // Seated down at last, it covers the gap's stud.
        assert!(is_veneer(at(&end, [300.0, 300.0])), "{tier:?}");
        // Halfway its bevel catches more light than at either end of its swing.
        let lit = |frame: &[u8], t: f32| {
            let along = 0.5 * 112.0 + 60.0;
            let (s, c) = (t * std::f32::consts::FRAC_PI_2).sin_cos();
            let p = [pin[0] + c * along - s * 30.0, pin[1] + s * along + c * 30.0];
            at(frame, p).iter().sum::<f32>()
        };
        assert!(lit(&half, 0.5) > lit(&start, 0.0) + 20.0, "{tier:?}");
        // The pale thread runs down the new seam over everything, the gold one along the
        // joint it frees; neither strays from its line.
        let pearl = at(&half, [320.0, 262.0]);
        assert!(
            pearl[1] > 235.0 && pearl[2] > 225.0,
            "{tier:?}: pearl thread {pearl:?}"
        );
        assert!(
            at(&half, [330.0, 262.0])[1] < 230.0,
            "{tier:?}: the thread strays"
        );
        let gilt = at(&half, [392.0, 180.0]);
        assert!(
            gilt[0] > 225.0 && gilt[2] < 120.0,
            "{tier:?}: gold thread {gilt:?}"
        );
    }
}

#[test]
fn a_missing_texture_or_row_draws_the_bare_recess_rather_than_another_displays_board() {
    let row = swinging_board(1);
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let bare = |frame: &[u8]| {
            frame
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| is_recess([f32::from(px[0]), f32::from(px[1]), f32::from(px[2])]))
        };
        let shown = material_alone(
            [1.0, 0.5, 640.0, 360.0],
            Some((ROW_TEXELS as u32, 1, &row)),
            tier,
        );
        assert!(!bare(&shown), "{tier:?}");
        // The desktop's own pass (row 0), no texture at all, a row past the last one or a
        // texture too narrow for a board: the bare recess everywhere.
        let own = material_alone([0.0; 4], None, tier);
        assert!(bare(&own), "{tier:?}");
        assert!(
            bare(&material_alone([1.0, 0.5, 640.0, 360.0], None, tier)),
            "{tier:?}"
        );
        assert!(
            bare(&material_alone(
                [2.0, 0.5, 640.0, 360.0],
                Some((ROW_TEXELS as u32, 1, &row)),
                tier
            )),
            "{tier:?}"
        );
        assert!(
            bare(&material_alone(
                [1.0, 0.5, 640.0, 360.0],
                Some((CELLS as u32, 1, &row[..CELLS])),
                tier
            )),
            "{tier:?}"
        );
        // The bare recess is the cabinet's own walnut, near the desktop's colour, not flat.
        let pixels = own.as_chunks::<4>().0;
        assert!(pixels.iter().any(|px| *px != pixels[0]), "{tier:?}");
    }
}

#[test]
fn marquetry_scales_cleanly_at_2x_hidpi_and_stays_within_tight_fuel_and_memory_bounds() {
    let compiled = shipped_theme_wasm("marquetry").unwrap();
    let interface = read_interface(compiled.bytes).unwrap();
    let declared_fuel = named("marquetry")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    let runner = installed_runner();

    // 1. The board is laid in logical pixels: the same at 1x and 2x.
    let logical = RectF::new(0.0, 0.0, 1440.0, 900.0);
    let snap_1x = render_output(&runner, 1, 1_000.0, logical, 1.0);
    let snap_2x = render_output(&runner, 2, 1_000.0, logical, 2.0);
    assert_clean_stats(&snap_1x, "1x-hidpi");
    assert_clean_stats(&snap_2x, "2x-hidpi");
    let (b1, b2) = (board(&snap_1x), board(&snap_2x));
    assert_eq!(
        Board {
            flight: 0.0,
            ..b1.clone()
        },
        Board {
            flight: 0.0,
            ..b2.clone()
        }
    );
    assert_eq!(cabinet_pass(&snap_1x).1[1..], cabinet_pass(&snap_2x).1[1..]);

    // At 2x the material shades four times the device pixels of the same cabinet: each
    // logical pixel's colour is what the 2 × 2 device pixels it covers average to, closely.
    let small_1x = render_output(&runner, 3, 1_500.0, SMALL, 1.0);
    let small_2x = render_output(&runner, 4, 1_500.0, SMALL, 2.0);
    let (px_1x, size_1x) = rendered(&small_1x, RenderTier::Cpu, 1.0);
    let (px_2x, size_2x) = rendered(&small_2x, RenderTier::Cpu, 2.0);
    assert_eq!(size_2x, [size_1x[0] * 2, size_1x[1] * 2]);
    let lit = |pixels: &[u8]| {
        let pixels = pixels.as_chunks::<4>().0;
        pixels.iter().filter(|px| px[0] > 150).count()
    };
    let ratio = lit(&px_2x) as f32 / lit(&px_1x).max(1) as f32;
    assert!(
        (3.6..=4.4).contains(&ratio),
        "2x HiDPI should shade ~4x the bright wood and brass ({ratio:.2})"
    );
    let mut sum = 0.0f64;
    for y in 0..size_1x[1] {
        for x in 0..size_1x[0] {
            let one = pixel(&px_1x, size_1x[0], x as f32, y as f32);
            let mut four = [0.0f32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = pixel(&px_2x, size_2x[0], (2 * x + dx) as f32, (2 * y + dy) as f32);
                for c in 0..3 {
                    four[c] += p[c] * 0.25;
                }
            }
            sum += (0..3)
                .map(|c| f64::from((one[c] - four[c]).abs()))
                .sum::<f64>();
        }
    }
    let mean = sum / f64::from(size_1x[0] * size_1x[1] * 3);
    assert!(mean < 12.0, "1x and 2x draw one cabinet: mean {mean}");

    // 2. Stress layouts (including 4K's 192-cell worst case and 24 windows) draw one pass and
    //    stay far within fuel.
    let mut max_render_fuel = 0u64;
    let mut max_step_fuel = 0u64;
    let mut now = 2_000.0;
    for (idx, (w, h, scale)) in [
        (1920.0f32, 1080.0f32, 1.0f32),
        (3840.0, 2160.0, 1.0),
        (8192.0, 720.0, 1.0),
        (476.0, 2600.0, 1.5),
        (360.0, 240.0, 1.25),
    ]
    .into_iter()
    .enumerate()
    {
        let vp = RectF::new(0.0, 0.0, w, h);
        runner.set_window_rects(&[]);
        now += 100.0;
        let open_snap = render_output(&runner, 20 + idx as u32, now, vp, scale);
        assert_clean_stats(&open_snap, "stress-open");
        let open = board(&open_snap);
        open.assert_consistent("stress-open");
        assert!(open.side <= open.pitch && open.side <= 140.0);

        let windows: Vec<AnonymizedWindowRect> = (0..24)
            .map(|k| AnonymizedWindowRect {
                id: 100 + k as u64,
                rect: [
                    ((k * 173) % (w.max(200.0) as usize)) as f32,
                    ((k * 131) % (h.max(200.0) as usize)) as f32,
                    140.0,
                    120.0,
                ],
                focused: k == 0,
            })
            .collect();
        runner.set_window_rects(&windows);
        now += 100.0;
        let cut_snap = render_output(&runner, 20 + idx as u32, now, vp, scale);
        assert_clean_stats(&cut_snap, "stress-24-windows");
        board(&cut_snap).assert_consistent("stress-24-windows");

        for snap in [&open_snap, &cut_snap] {
            max_render_fuel = max_render_fuel.max(snap.fuel_used);
            max_step_fuel = max_step_fuel.max(runner.step_fuel_used());
        }
    }

    // 3. Four 4K displays perforated by 64 windows in a single step, then shifted together.
    let multi_runner = installed_runner();
    let four_4k = [
        (101u32, RectF::new(-7_680.0, 0.0, 3_840.0, 2_160.0)),
        (102u32, RectF::new(-3_840.0, 0.0, 3_840.0, 2_160.0)),
        (103u32, RectF::new(0.0, 0.0, 3_840.0, 2_160.0)),
        (104u32, RectF::new(3_840.0, 0.0, 3_840.0, 2_160.0)),
    ];
    for &(oid, vp) in &four_4k {
        let open = render_output(&multi_runner, oid, 1_000.0, vp, 1.0);
        assert_clean_stats(&open, "4x4k-open");
        max_render_fuel = max_render_fuel.max(open.fuel_used);
    }
    let make_64_windows = |shift_x: f32, shift_y: f32| -> Vec<AnonymizedWindowRect> {
        (0..64)
            .map(|k| {
                let ox = four_4k[k / 16].1.x;
                let local = k % 16;
                AnonymizedWindowRect {
                    id: 500 + k as u64,
                    rect: [
                        ox + 260.0 + (local % 4) as f32 * 860.0 + shift_x,
                        180.0 + (local / 4) as f32 * 480.0 + shift_y,
                        280.0,
                        220.0,
                    ],
                    focused: k == 0,
                }
            })
            .collect()
    };
    let mut multi_max_step_fuel = 0u64;
    let mut rows = std::collections::BTreeSet::new();
    for (step_label, step_ms, rects) in [
        ("4x4k-64win-open", 2_000.0, make_64_windows(0.0, 0.0)),
        ("4x4k-64win-shift", 2_160.0, make_64_windows(240.0, 160.0)),
        ("4x4k-64win-close", 2_320.0, Vec::new()),
    ] {
        multi_runner.set_window_rects(&rects);
        multi_runner.advance(step_ms);
        for &(oid, vp) in &four_4k {
            multi_runner.request_output_render(
                oid,
                WorldRenderRequest {
                    viewport: vp,
                    scale_factor: 1.0,
                    protected: HostProtectedZones::default(),
                },
            );
        }
        multi_runner.wait_idle();
        assert_eq!(
            multi_runner.quarantine_reason(),
            None,
            "{step_label}: 4x4K + 64 windows must never quarantine"
        );
        multi_max_step_fuel = multi_max_step_fuel.max(multi_runner.step_fuel_used());
        for &(oid, _) in &four_4k {
            let snap: Arc<OutputSnapshot> = multi_runner
                .latest_snapshot(oid)
                .expect("4x4k output snapshot");
            assert_clean_stats(&snap, step_label);
            let shown = board(&snap);
            shown.assert_consistent(step_label);
            assert!(shown.count() > 150, "{step_label}: {} cells", shown.count());
            rows.insert(cabinet_pass(&snap).1[0] as u32);
            max_render_fuel = max_render_fuel.max(snap.fuel_used);
        }
    }
    assert_eq!(rows.len(), 4, "every display has a row of its own");
    max_step_fuel = max_step_fuel.max(multi_max_step_fuel);

    println!(
        "marquetry.wasm: {} bytes, {} pages; max step fuel={max_step_fuel} (4x4K+64win={multi_max_step_fuel}), max render fuel={max_render_fuel} (declared budget={declared_fuel})",
        compiled.bytes.len(),
        interface.memory_pages,
    );
    assert!(
        max_step_fuel > 0 && max_step_fuel * 5 <= declared_fuel * 4,
        "marquetry step fuel {max_step_fuel} should retain >=20% headroom under {declared_fuel}"
    );
    // A picture only says where things lie; the material does the shading.
    assert!(
        max_render_fuel > 0 && max_render_fuel * 10 <= declared_fuel,
        "marquetry render fuel {max_render_fuel} should stay within a tenth of {declared_fuel}"
    );
}

#[test]
fn marquetry_keeps_its_still_cabinet_under_reduce_motion_and_silences_under_the_others() {
    let runner = installed_runner();
    let normal = AccessibilityOverrides::default();
    let viewport = RectF::new(0.0, 0.0, 1920.0, 1080.0);
    let baseline_snap = render_output(&runner, 1, 1_000.0, viewport, 1.0);
    let baseline = board(&baseline_snap);
    assert_eq!(baseline.veneer_ends(), 144);
    assert_eq!(runner.wake_state(1_000.0), WorldWakeState::Idle);
    let reduced = AccessibilityOverrides {
        reduce_motion: true,
        ..normal
    };

    // 1. Reduce motion keeps the cabinet exactly as it stands; High contrast, screen effects
    //    off and the exclusive plane draw nothing. None of them wakes the world, and lifting
    //    each restores the cabinet without any other input.
    let mut clock_ms = 2_000.0;
    for (label, a11y, plane, kept) in [
        ("reduce_motion", reduced, SandboxPlanePolicy::Normal, true),
        (
            "high_contrast",
            AccessibilityOverrides {
                high_contrast: true,
                ..normal
            },
            SandboxPlanePolicy::Normal,
            false,
        ),
        (
            "screen_effects_off",
            AccessibilityOverrides {
                screen_effects_off: true,
                ..normal
            },
            SandboxPlanePolicy::Normal,
            false,
        ),
        (
            "exclusive_lock",
            normal,
            SandboxPlanePolicy::ExclusiveLock,
            false,
        ),
    ] {
        clock_ms += 100.0;
        runner.set_policy(world_policy(a11y, plane));
        runner.advance(clock_ms);
        runner.request_output_render(
            1,
            WorldRenderRequest {
                viewport,
                scale_factor: 1.0,
                protected: HostProtectedZones::default(),
            },
        );
        runner.wait_idle();
        assert_eq!(runner.quarantine_reason(), None);
        let snap = runner.latest_snapshot(1);
        if kept {
            let snap = snap.expect("the still cabinet");
            assert_eq!(board(&snap), baseline, "{label}: the cabinet as it stands");
        } else {
            assert_eq!(
                snap.map_or(0, |s| s.decorations.len()),
                0,
                "{label}: must emit zero decorations"
            );
        }
        assert_eq!(
            runner.wake_state(clock_ms),
            WorldWakeState::Idle,
            "{label}: must hold Idle wake state"
        );
        let steps_before = runner.call_counts().steps;
        clock_ms += 200.0;
        runner.advance(clock_ms);
        runner.wait_idle();
        assert_eq!(
            runner.call_counts().steps,
            steps_before,
            "{label}: must burn zero idle steps while suppressed"
        );

        clock_ms += 100.0;
        runner.set_policy(world_policy(normal, SandboxPlanePolicy::Normal));
        let restored = render_output(&runner, 1, clock_ms, viewport, 1.0);
        assert_clean_stats(&restored, label);
        assert_eq!(
            board(&restored),
            baseline,
            "{label}: lifting it restores the cabinet"
        );
        assert_eq!(runner.wake_state(clock_ms), WorldWakeState::Idle, "{label}");
    }

    // 2. A window opened under Reduce motion cuts the board at once, but nothing flies: the
    //    still picture shows the board as it stands and the world stays Idle. Lifting Reduce
    //    motion wakes the held repair at once, which animates and settles.
    clock_ms += 200.0;
    runner.set_policy(world_policy(reduced, SandboxPlanePolicy::Normal));
    let cut = RectF::new(630.0, 266.0, 430.0, 430.0);
    runner.set_window_rects(&[window(77, cut)]);
    let held_snap = render_output(&runner, 1, clock_ms, viewport, 1.0);
    let held = board(&held_snap);
    held.assert_consistent("held");
    assert_eq!((held.mode, held.threads(), held.flight), (0, 0, 0.0));
    for i in 0..held.count() {
        if held
            .cell_rect(i)
            .intersect(cut)
            .is_some_and(|o| o.width * o.height > 0.0)
        {
            assert_eq!(
                held.shown(i),
                Shown::Bare,
                "held: cell {i} lies under the window"
            );
        }
    }
    assert_eq!(
        runner.wake_state(clock_ms),
        WorldWakeState::Idle,
        "reduce_motion holds wake_state Idle even with a pending repair"
    );

    clock_ms += 1_000.0;
    runner.set_policy(world_policy(normal, SandboxPlanePolicy::Normal));
    assert_eq!(
        runner.wake_state(clock_ms),
        WorldWakeState::Immediate,
        "clearing reduce_motion must wake pending repair immediately without an unrelated event"
    );
    let resumed_a = render_output(&runner, 1, clock_ms, viewport, 1.0);
    assert_clean_stats(&resumed_a, "rm-resume-start");
    assert_ne!(board(&resumed_a).mode, 0, "the held repair flies");
    clock_ms += 160.0;
    let resumed_b = render_output(&runner, 1, clock_ms, viewport, 1.0);
    assert_ne!(
        decoration_signature(&resumed_a),
        decoration_signature(&resumed_b),
        "pending repair must animate smoothly once reduce_motion clears"
    );
    clock_ms += 6_000.0;
    let resumed_settled = render_output(&runner, 1, clock_ms, viewport, 1.0);
    assert_clean_stats(&resumed_settled, "rm-resume-settled");
    assert_eq!(board(&resumed_settled).mode, 0);
    assert_eq!(
        runner.wake_state(clock_ms),
        WorldWakeState::Idle,
        "resumed repair settles back to Idle"
    );

    // 3. Clearing screen_effects_off while reduce_motion stays on keeps wake_state Idle
    //    until reduce_motion also clears.
    clock_ms += 200.0;
    runner.set_policy(world_policy(
        AccessibilityOverrides {
            screen_effects_off: true,
            ..normal
        },
        SandboxPlanePolicy::Normal,
    ));
    runner.set_window_rects(&[]);
    runner.advance(clock_ms);
    runner.wait_idle();
    assert_eq!(runner.wake_state(clock_ms), WorldWakeState::Idle);
    runner.set_policy(world_policy(
        AccessibilityOverrides {
            reduce_motion: true,
            screen_effects_off: true,
            ..normal
        },
        SandboxPlanePolicy::Normal,
    ));
    runner.set_policy(world_policy(reduced, SandboxPlanePolicy::Normal));
    assert_eq!(
        runner.wake_state(clock_ms + 16.0),
        WorldWakeState::Idle,
        "reduce_motion must keep wake_state Idle when only screen_effects_off clears"
    );
    clock_ms += 32.0;
    runner.set_policy(world_policy(normal, SandboxPlanePolicy::Normal));
    assert_eq!(
        runner.wake_state(clock_ms),
        WorldWakeState::Immediate,
        "clearing both overrides wakes the deferred window close repair"
    );
    let _ = render_output(&runner, 1, clock_ms, viewport, 1.0);
    clock_ms += 6_000.0;
    let final_snap = render_output(&runner, 1, clock_ms, viewport, 1.0);
    assert_eq!(board(&final_snap).veneer_ends(), 144);
    assert_eq!(runner.wake_state(clock_ms), WorldWakeState::Idle);
}

#[test]
fn marquetry_fractional_scale_150_percent_keeps_cabinet_without_resetting() {
    let runner = installed_runner();
    let announced = [0.0, 0.0, 1_707.0, 960.0];
    let rendered_view = RectF::new(0.0, 0.0, 2_560.0 / 1.5, 960.0);
    runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: announced,
        scale: 1.5,
    });
    let open = render_output(&runner, 1, 1_000.0, rendered_view, 1.5);
    assert_clean_stats(&open, "fractional-150-open");
    assert!(board(&open).veneer_ends() > 20);

    runner.set_window_rects(&[window(1, RectF::new(520.0, 260.0, 420.0, 320.0))]);
    let mid = render_output(&runner, 1, 1_050.0, rendered_view, 1.5);
    assert_clean_stats(&mid, "fractional-150-mid");
    assert_ne!(board(&mid).mode, 0);
    assert_eq!(
        runner.wake_state(1_050.0),
        WorldWakeState::Immediate,
        "150% fractional-scale render must keep the animating cabinet instead of resetting it"
    );

    runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: announced,
        scale: 1.5,
    });
    let still_mid = render_output(&runner, 1, 1_080.0, rendered_view, 1.5);
    assert_clean_stats(&still_mid, "fractional-150-reannounced");
    assert_ne!(board(&still_mid).mode, 0);
    assert_eq!(runner.wake_state(1_080.0), WorldWakeState::Immediate);
}

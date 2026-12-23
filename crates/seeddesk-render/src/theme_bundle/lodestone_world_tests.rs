//! Lodestone's world module: every window is a bar magnet whose field turns the filings of the
//! theme's own material, glows along traced flux ribbons and swings seven brass probes; and it is
//! an ordinary theme's module in every respect.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{named, AssetDecodeBudgets, WasmDecorationLayer};
use seeddesk_scene::{
    FrameEvalContext, MaterialInput, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree,
    ShaderId, TileCacheHint, Transform3D,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    measured_quality_cost, world_data_texture_resource_id, AnonymizedWindowRect, DecorationLayer,
    HostProtectedZones, OutputSnapshot, SandboxPlanePolicy, WorldEvent, WorldPolicy,
    WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState, MAX_QUEUED_EVENTS,
    MAX_SANDBOX_NODES, MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
    SANDBOX_FRAME_FILL_OUTPUTS,
};
use crate::vector::{vector_tile_layout, VectorRasterRequest, MAX_VECTOR_TILE_DIMENSION};
use crate::wgsl::{
    validate_and_compile_with_policy, ShaderCompileWorker, ShaderCompileWorkerConfig, ShaderPolicy,
};
use crate::RenderTier;

/// A display the field is drawn on at its design size.
const DISPLAY: [f32; 4] = [0.0, 0.0, 1280.0, 720.0];
const FRAME_MS: f64 = 1_000.0 / 144.0;
/// The rows of the poles' data texture, and the stride the material reads them by.
const CABINETS: u32 = 8;
const ROW_STRIDE: f32 = 16.0;

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig::default()).unwrap()
}

fn renderer(tier: RenderTier) -> SceneRenderer {
    let config = SceneRendererConfig {
        allow_software_vulkan: true,
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    };
    SceneRenderer::with_tier(tier, config).unwrap()
}

fn built_in_bundle(renderer: &mut SceneRenderer) -> PreparedThemeBundle {
    prepare_shipped_bundle("lodestone", &worker(), renderer).unwrap()
}

/// The built-in world, prepared once: every desk installs a fresh instance of it.
fn built_in() -> WorldVmFactory {
    static PREPARED: std::sync::OnceLock<WorldVmFactory> = std::sync::OnceLock::new();
    let world = PREPARED.get_or_init(|| {
        let prepared = built_in_bundle(&mut renderer(RenderTier::Cpu));
        assert!(prepared.module.is_none());
        prepared
            .world_module
            .expect("Lodestone's module is a world")
    });
    world.clone()
}

/// The same files as an external asset repository's theme called `name`, approved by its digest.
fn external_bundle(name: &str, renderer: &mut SceneRenderer) -> PreparedThemeBundle {
    let compiled = shipped_theme_wasm("lodestone").unwrap();
    let mut theme = named("lodestone").unwrap();
    theme.name = name.to_owned();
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
    let trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(compiled.sha256),
        sighted: true,
    };
    let source = shipped_bundle_source("lodestone").unwrap();
    assert_eq!(
        budgets_for_trust(trust),
        AssetDecodeBudgets::STRICT_UNTRUSTED
    );
    let prepared = ThemeBundleLoader::prepare(theme, trust, &source, &worker(), renderer).unwrap();
    assert_eq!(prepared.trust, trust);
    prepared
}

fn external(name: &str) -> (WorldVmFactory, ShaderId) {
    let prepared = external_bundle(name, &mut renderer(RenderTier::Cpu));
    let shader = prepared.materials[0].shader_id;
    let world = prepared
        .world_module
        .expect("Lodestone's module is a world");
    (world, shader)
}

const NORMAL: AccessibilityOverrides = AccessibilityOverrides {
    high_contrast: false,
    reduce_motion: false,
    screen_effects_off: false,
};

/// What a desktop that shows the theme lets its world see: the windows, but not the pointer it
/// does not follow.
fn showing() -> WorldPolicy {
    policy(NORMAL, SandboxPlanePolicy::Normal)
}

fn policy(accessibility: AccessibilityOverrides, plane_policy: SandboxPlanePolicy) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        plane_policy,
        pointer_withheld: false,
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

/// A running world, fed as the broker feeds it, on a clock of the test's own.
struct Desk {
    runner: WorldVmRunner,
    now: f64,
    windows: Vec<AnonymizedWindowRect>,
}

/// A window of `width` by `height` whose top left corner is at `x`, `y`.
fn window(id: u64, [x, y, width, height]: [f32; 4]) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect: [x, y, width, height],
        focused: id == 1,
    }
}

/// One wide window in the middle of the design display: north at 856, south at 424, both at 360.
fn centred() -> AnonymizedWindowRect {
    window(1, [440.0, 260.0, 400.0, 200.0])
}

impl Desk {
    fn new(
        factory: WorldVmFactory,
        displays: &[([f32; 4], f32)],
        windows: &[AnonymizedWindowRect],
    ) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(showing());
        runner.install(Some(factory));
        for (output_id, (bounds, scale)) in (1..).zip(displays) {
            assert!(runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id,
                bounds: *bounds,
                scale: *scale,
            }));
        }
        runner.set_window_rects(windows);
        let mut desk = Self {
            runner,
            now: 1_000.0,
            windows: windows.to_vec(),
        };
        desk.tick(0.0);
        desk
    }

    fn one(windows: &[AnonymizedWindowRect]) -> Self {
        Self::new(built_in(), &[(DISPLAY, 1.0)], windows)
    }

    fn tick(&mut self, ms: f64) {
        self.now += ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    /// Tells of every window in `moved` at one moment, as the broker does.
    fn move_together(&mut self, moved: &[AnonymizedWindowRect]) {
        self.now += FRAME_MS;
        for moved in moved {
            match self.windows.iter_mut().find(|w| w.id == moved.id) {
                Some(known) => *known = *moved,
                None => self.windows.push(*moved),
            }
            assert!(self.runner.push_event(WorldEvent::WindowMoved {
                window_id: moved.id,
                rect: moved.rect,
                velocity: [0.0; 2],
                timestamp_ms: self.now,
            }));
        }
        self.runner.set_window_rects(&self.windows);
        self.tick(0.0);
    }

    fn request(&self, output_id: u32, display: [f32; 4], scale: f32) {
        let [x, y, width, height] = display;
        self.runner.request_output_render(
            output_id,
            WorldRenderRequest {
                viewport: RectF::new(x, y, width, height),
                scale_factor: scale,
                protected: HostProtectedZones::default(),
            },
        );
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    /// The picture of `output_id`, checked to have lost nothing to the host's limits.
    fn picture_on(&self, output_id: u32, display: [f32; 4], scale: f32) -> Arc<OutputSnapshot> {
        self.request(output_id, display, scale);
        let picture = self.runner.latest_snapshot(output_id).unwrap();
        assert_eq!(
            picture.stats.stripped_over_budget, 0,
            "{display:?} at {scale}"
        );
        assert_eq!(picture.stats.stripped_disallowed_layer, 0);
        assert_eq!(picture.stats.stripped_forbidden_kind, 0);
        assert_eq!(picture.stats.stripped_offscreen, 0);
        picture
    }

    fn picture(&self) -> Arc<OutputSnapshot> {
        self.picture_on(1, DISPLAY, 1.0)
    }

    /// How many decorations `output_id` shows now, if any picture is drawn.
    fn shown(&self, output_id: u32, display: [f32; 4]) -> usize {
        self.request(output_id, display, 1.0);
        self.runner
            .latest_snapshot(output_id)
            .map_or(0, |picture| picture.decorations.len())
    }
}

/// Everything a picture draws, in its order.
fn drawn(picture: &OutputSnapshot) -> Vec<(DecorationLayer, NodeKind)> {
    let nodes = picture.decorations.iter();
    nodes
        .map(|drawn| (drawn.layer, drawn.node.kind.clone()))
        .collect()
}

/// The picture's one material pass: its shader and the four uniforms the module wrote.
fn filings(picture: &OutputSnapshot) -> (ShaderId, [f32; 4]) {
    let mut passes = picture
        .decorations
        .iter()
        .filter_map(|drawn| match &drawn.node.kind {
            NodeKind::MaterialPass {
                shader_id,
                uniforms,
                bounds,
                ..
            } => {
                let view = picture.request.viewport;
                assert_eq!(*bounds, RectF::new(0.0, 0.0, view.width, view.height));
                Some((
                    *shader_id,
                    [uniforms[0], uniforms[1], uniforms[2], uniforms[3]],
                ))
            }
            _ => None,
        });
    let first = passes.next().expect("the filings are drawn");
    assert!(passes.next().is_none(), "one material pass");
    first
}

/// The poles the material of `picture` reads: its row of the data texture, as many as it counts.
fn poles(picture: &OutputSnapshot) -> Vec<[f32; 4]> {
    let (_, [.., packed]) = filings(picture);
    let row = (packed / ROW_STRIDE).floor();
    let count = (packed - row * ROW_STRIDE).round() as usize;
    if count == 0 {
        return Vec::new();
    }
    let texture = picture.data_textures[0]
        .as_ref()
        .expect("poles were written");
    assert_eq!((texture.width, texture.height), (8, CABINETS));
    let start = row as usize * 8;
    texture.texels[start..start + count].to_vec()
}

/// What the ribbons, caps and probes ask of the host's limits.
struct Load {
    paths: usize,
    commands: usize,
    nodes: usize,
    cover: f32,
}

fn load(picture: &OutputSnapshot) -> Load {
    let view = picture.request.viewport;
    let display = RectF::new(0.0, 0.0, view.width, view.height);
    let boxes = picture.decorations.iter().filter_map(|drawn| {
        let bounds = drawn.node.kind.local_bounds()?.intersect(display)?;
        Some(bounds.width * bounds.height)
    });
    let paths = picture.vector_paths();
    Load {
        paths: paths.len(),
        commands: paths.iter().map(|path| path.commands.len()).sum(),
        nodes: picture.decorations.len(),
        cover: boxes.sum::<f32>() / (view.width * view.height),
    }
}

fn assert_within_limits(picture: &OutputSnapshot, label: &str) {
    let load = load(picture);
    assert!(
        load.nodes <= MAX_SANDBOX_NODES * 19 / 20,
        "{label}: {}",
        load.nodes
    );
    assert!(
        load.paths <= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME * 19 / 20,
        "{label}: {} paths",
        load.paths
    );
    assert!(
        load.commands <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME * 19 / 20,
        "{label}: {} commands",
        load.commands
    );
    assert!(
        load.cover < SANDBOX_FRAME_FILL_OUTPUTS as f32 - 0.25,
        "{label}: covers {}",
        load.cover
    );
    assert!(picture
        .decorations
        .iter()
        .all(|drawn| drawn.layer == DecorationLayer::Background));
}

/// The strokes of the ribbons: paths of quadratic pieces.
fn ribbon_commands(picture: &OutputSnapshot) -> usize {
    let paths = picture.vector_paths();
    let ribbons = paths.iter().filter(|path| {
        path.fill.is_none()
            && path
                .commands
                .iter()
                .any(|command| matches!(command, seeddesk_scene::VectorPathCommand::QuadTo { .. }))
    });
    ribbons.map(|path| path.commands.len()).sum()
}

#[test]
fn built_in_external_and_renamed_modules_draw_alike_within_tight_limits() {
    let compiled = shipped_theme_wasm("lodestone").unwrap();
    let interface = read_interface(compiled.bytes).unwrap();
    assert!(interface
        .imports
        .iter()
        .all(|(module, _)| module == HOST_MODULE));
    assert!(compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes);
    assert!(compiled.bytes.len() < 64 * 1024, "{}", compiled.bytes.len());

    let theme = named("lodestone").unwrap();
    let permissions = theme.required_bundle_permissions();
    assert!(!permissions.read_pointer);
    let bundle = theme.bundle.clone().unwrap();
    assert!(bundle.assets.is_empty());
    let [material] = &bundle.materials[..] else {
        panic!("one material");
    };
    assert_eq!(material.id, "lodestone-filings");
    assert_eq!(material.role, BundleMaterialRole::LivingBackground);
    assert!(material.kept_under_reduce_motion);
    assert!(!material.uses_clock && !material.uses_pointer && !material.uses_rain);
    assert!(!material.reads_screen);
    assert_eq!(
        material.uniforms[..4],
        [0.0; 4],
        "the desktop's own pass shows bare glass"
    );
    let wasm = bundle.wasm.unwrap();
    assert_eq!(wasm.origin, WasmOriginPolicy::BuiltIn);
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    assert!(!wasm.uses_pointer && !wasm.deforms_windows);
    assert!(wasm.max_fuel_per_frame <= 2_000_000);
    let pages = interface.memory_pages;
    assert!(
        (pages + 1) * 65_536 <= wasm.max_memory_bytes as usize,
        "{pages} pages and one to spare within {}",
        wasm.max_memory_bytes
    );

    let windows = [
        centred(),
        window(2, [60.0, 480.0, 220.0, 180.0]),
        window(3, [980.0, 60.0, 160.0, 300.0]),
    ];
    let built_in_shader = built_in_bundle(&mut renderer(RenderTier::Cpu)).materials[0].shader_id;
    let mut worlds = vec![(built_in(), built_in_shader)];
    for name in [
        "lodestone",
        "magnet-7f3a",
        "x",
        "a-very-long-theme-name-0123456789",
    ] {
        worlds.push(external(name));
    }
    let runs: Vec<_> = worlds
        .into_iter()
        .map(|(world, shader)| {
            let mut desk = Desk::new(world, &[(DISPLAY, 1.0)], &windows);
            let mut seen = vec![desk.picture()];
            for x in [300.0, 700.0, 120.0] {
                desk.move_together(&[window(1, [x, 200.0, 400.0, 200.0])]);
                seen.push(desk.picture());
            }
            let calls = desk.runner.call_counts();
            (seen, shader, desk.runner.step_fuel_used(), calls)
        })
        .collect();
    let (ours, our_shader, our_step, our_calls) = &runs[0];
    for (index, (theirs, their_shader, their_step, their_calls)) in runs.iter().enumerate() {
        assert_eq!(our_step, their_step);
        assert_eq!(our_calls, their_calls);
        assert_eq!(
            index == 0 || index == 1,
            their_shader == our_shader,
            "{index}"
        );
        for (ours, theirs) in ours.iter().zip(theirs) {
            // The module finds its material whatever its theme is called.
            assert_eq!(filings(theirs).0, *their_shader);
            assert_eq!(filings(ours).1, filings(theirs).1);
            let other = |picture: &OutputSnapshot| {
                let nodes = drawn(picture).into_iter();
                let plain =
                    nodes.filter(|(_, kind)| !matches!(kind, NodeKind::MaterialPass { .. }));
                plain.collect::<Vec<_>>()
            };
            assert_eq!(other(ours), other(theirs));
            assert_eq!(ours.fuel_used, theirs.fuel_used);
            assert_eq!(poles(ours), poles(theirs));
        }
    }
    for picture in ours {
        assert_within_limits(picture, "three windows");
        assert_eq!(poles(picture).len(), 3);
    }
    println!(
        "lodestone.wasm: {} bytes, {pages} pages; {} quads drawn",
        compiled.bytes.len(),
        ribbon_commands(&ours[0])
    );
}

#[test]
fn the_filings_material_keeps_the_theme_policy_and_its_manifest() {
    let theme = named("lodestone").unwrap();
    let material = &theme.bundle.as_ref().unwrap().materials[0];
    let source = shipped_bundle_source("lodestone").unwrap();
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
    // One field of eight poles per pixel, not one per filing it might lie on.
    assert!(cost.estimated_texture_samples <= 8, "{cost:?}");
    // Within the quality ladder's `High` class, so no tier steps it down.
    assert!(cost.estimated_alu_ops <= 1_536, "{cost:?}");
    assert!(cost.cost_score <= 2_048, "{cost:?}");
    assert!(cost.max_loop_depth <= 2, "{cost:?}");
    assert!(
        measured_quality_cost(cost) <= material.quality_cost,
        "measured {} > declared {}",
        measured_quality_cost(cost),
        material.quality_cost
    );
    assert_eq!(compiled.glsl_es.len(), 2);
    println!("lodestone-filings: {cost:?}");
}

/// The mean colour of the pixels around `x`, `y`, `half` to either side.
fn colour(frame: &[u8], width: usize, x: f32, y: f32, half: usize) -> [f32; 3] {
    let (x, y) = (x as usize, y as usize);
    let side = half * 2 + 1;
    let mut sum = [0.0; 3];
    for (dx, dy) in (0..side).flat_map(|dx| (0..side).map(move |dy| (dx, dy))) {
        let at = ((y + dy - half) * width + x + dx - half) * 4;
        for (sum, channel) in sum.iter_mut().zip(&frame[at..at + 3]) {
            *sum += f32::from(*channel) / (side * side) as f32;
        }
    }
    sum
}

/// Renders a picture as the renderer does: the module's decorations over nothing, its material
/// reading the world's data texture, on `tier`.
fn rendered(picture: &OutputSnapshot, tier: RenderTier) -> Vec<u8> {
    let mut renderer = renderer(tier);
    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(built_in_bundle(&mut renderer));
    switcher
        .commit_on_vblank(&mut renderer, 1)
        .unwrap()
        .unwrap();
    let mut uploaded = [None; crate::sandbox::MAX_DATA_TEXTURE_SLOTS];
    assert!(renderer
        .sync_world_data_textures(&picture.data_textures, &mut uploaded)
        .unwrap());
    let mut tree = SceneTree::new(SceneId(9));
    let root = NodeId(1);
    let children = picture.decorations.iter().map(|drawn| drawn.node.id);
    let group = NodeKind::Group {
        transform: Transform3D::IDENTITY,
        clip: None,
        opacity: 1.0,
        tile_cache: TileCacheHint::Auto,
        children: children.collect(),
    };
    let poles = world_data_texture_resource_id(0).unwrap();
    for drawn in &picture.decorations {
        let mut node = drawn.node.clone();
        if let NodeKind::MaterialPass { inputs, .. } = &mut node.kind {
            inputs.push(MaterialInput::Resource(poles));
        }
        tree.upsert_node(node).unwrap();
    }
    tree.upsert_node(SceneNode::new(root, group)).unwrap();
    tree.set_root(Some(root)).unwrap();
    let view = picture.request.viewport;
    let size = [view.width as u32, view.height as u32];
    let frame = renderer
        .render_scene(&tree, &FrameEvalContext::default(), size)
        .unwrap();
    frame.pixels.to_vec()
}

const GLASS: [f32; 3] = [10.0, 25.0, 32.0];

#[test]
fn filings_ribbons_caps_and_probes_look_alike_on_every_tier() {
    let mut desk = Desk::one(&[centred()]);
    let picture = desk.picture();
    assert_eq!(poles(&picture), [[856.0, 360.0, 424.0, 360.0]]);
    desk.move_together(&[window(1, [700.0, 380.0, 400.0, 200.0])]);
    let moved = desk.picture();
    let mut frames = Vec::new();
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let frame = rendered(&picture, tier);
        let at = |x: f32, y: f32, half| colour(&frame, 1_280, x, y, half);
        let bright = |rgb: [f32; 3]| rgb.iter().sum::<f32>();
        // Smoky glass where the field is weak, faint filings in it.
        let mut glassy = 0;
        let mut looked = 0;
        for y in (640..712).step_by(4) {
            for x in (1_150..1_276).step_by(4) {
                let rgb = at(x as f32, y as f32, 0);
                looked += 1;
                glassy += usize::from(rgb.iter().zip(GLASS).all(|(c, g)| (c - g).abs() < 40.0));
            }
        }
        assert!(glassy * 10 > looked * 6, "{tier:?}: {glassy} of {looked}");
        // The north cap is red enamel, the south cap blue, both rimmed in brass.
        let [red, green, blue] = at(856.0, 345.0, 2);
        assert!(
            red > 150.0 && red > green * 2.0 && red > blue * 2.0,
            "{tier:?}"
        );
        let [red, green, blue] = at(424.0, 345.0, 2);
        assert!(blue > 150.0 && blue > red * 1.6 && green > red, "{tier:?}");
        // Out of the north pole a ribbon glows white-hot.
        let hot = bright(at(890.0, 359.0, 0)).max(bright(at(890.0, 360.0, 0)));
        assert!(hot > 520.0, "{tier:?}: {hot}");
        // Between the windows' poles and the probes the filings stand out of the glass.
        let mut lit = 0;
        for y in (150..250).step_by(3) {
            for x in (500..780).step_by(3) {
                if bright(at(x as f32, y as f32, 0)) > bright(GLASS) + 60.0 {
                    lit += 1;
                }
            }
        }
        assert!(lit > 150, "{tier:?}: {lit}");
        // A probe's dial is dark glass inside a brass bezel.
        let probe = [1_280.0 * 0.16, 720.0 * 0.13];
        let bezel = (42..48).map(|r| bright(at(probe[0] + r as f32, probe[1], 0)));
        assert!(bezel.fold(0.0, f32::max) > 300.0, "{tier:?}");
        let capped = bright(at(856.0, 345.0, 2));

        let after = rendered(&moved, tier);
        let after_at = |x: f32, y: f32| colour(&after, 1_280, x, y, 2);
        assert!(bright(after_at(856.0, 345.0)) < capped - 150.0, "{tier:?}");
        assert!(
            after_at(1_116.0, 465.0)[0] > 150.0,
            "{tier:?}: the cap followed"
        );
        frames.push(frame);
    }
    // Every tier draws the same picture, but for antialiasing and rounding.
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

/// The displays the field has to fit, from the smallest it is shown on.
const SHAPES: [[f32; 4]; 6] = [
    [0.0, 0.0, 640.0, 360.0],
    [0.0, 0.0, 800.0, 600.0],
    [0.0, 0.0, 1_920.0, 1_080.0],
    [0.0, 0.0, 2_560.0, 1_440.0],
    [0.0, 0.0, 5_120.0, 1_440.0],
    [0.0, 0.0, 7_680.0, 2_160.0],
];

/// Windows that make the busiest field one display of `width` by `height` can have: `count`
/// windows of a few shapes spread over it.
fn spread(count: u64, [x0, y0, width, height]: [f32; 4]) -> Vec<AnonymizedWindowRect> {
    (1..=count)
        .map(|id| {
            let column = (id - 1) % 4;
            let row = (id - 1) / 4;
            let w = width * 0.14 + 30.0 * (id % 3) as f32;
            let h = height * 0.18 + 40.0 * (id % 2) as f32;
            let x = x0 + width * (0.06 + 0.23 * column as f32);
            let y = y0 + height * (0.12 + 0.45 * (row % 2) as f32) + 9.0 * row as f32;
            // Every third stands taller than it is wide, so its north faces left.
            let (w, h) = if id % 3 == 0 {
                (h * 0.8, w * 1.2)
            } else {
                (w, h)
            };
            window(id, [x, y, w, h])
        })
        .collect()
}

#[test]
fn every_display_size_and_scale_fits_its_tiles_budget_and_fuel() {
    let wasm = named("lodestone").unwrap().bundle.unwrap().wasm.unwrap();
    let mut most_fuel = 0;
    let mut most_cover = 0.0f32;
    for display in SHAPES {
        for count in [1, 3, 8] {
            for scale in [1.0, 2.0, 3.0] {
                // A fresh module's first picture costs the most: it traces every ribbon. The
                // sandbox translates the module eagerly, so no frame pays for that.
                let windows = spread(count, display);
                let desk = Desk::new(built_in(), &[(display, scale)], &windows);
                let picture = desk.picture_on(1, display, scale);
                let label = format!("{count} on {display:?} at {scale}");
                assert_within_limits(&picture, &label);
                assert_eq!(poles(&picture).len(), count as usize, "{label}");
                assert!(ribbon_commands(&picture) > 40 * count as usize, "{label}");
                most_fuel = most_fuel.max(picture.fuel_used);
                most_cover = most_cover.max(load(&picture).cover);
                for path in picture.vector_paths() {
                    let request = VectorRasterRequest {
                        commands: path.commands,
                        fill: path.fill,
                        stroke: path.stroke,
                        fill_rule: path.fill_rule,
                        scale,
                    };
                    let tile = vector_tile_layout(&request).unwrap();
                    let side = tile.width.max(tile.height);
                    assert!(side <= MAX_VECTOR_TILE_DIMENSION, "{side}: {label}");
                    assert_eq!(tile.scale, scale, "{side}: {label}");
                }
            }
        }
    }
    println!("lodestone: at most {most_fuel} fuel a first picture, covering {most_cover}");
    assert!(
        most_fuel <= wasm.max_fuel_per_frame * 3 / 4,
        "{most_fuel} of {}",
        wasm.max_fuel_per_frame
    );
}

#[test]
fn eight_displays_sixty_four_windows_and_a_flood_of_moves_leave_fuel_to_spare() {
    let wasm = named("lodestone").unwrap().bundle.unwrap().wasm.unwrap();
    let displays: Vec<_> = (0..8)
        .map(|i| {
            let (column, row) = ((i % 4) as f32, (i / 4) as f32);
            ([column * 1_920.0, row * 1_080.0, 1_920.0, 1_080.0], 1.0)
        })
        .collect();
    let windows: Vec<_> = (1..=64)
        .map(|id| {
            let [x, y, ..] = displays[id as usize % 8].0;
            let along = (id / 8) as f32;
            window(
                id,
                [
                    x + 80.0 + 200.0 * along,
                    y + 90.0 + 110.0 * along,
                    260.0,
                    170.0,
                ],
            )
        })
        .collect();
    let mut desk = Desk::new(built_in(), &displays, &windows);
    let first_step = desk.runner.step_fuel_used();
    let mut most = 0;
    for (output_id, (display, scale)) in (1..).zip(&displays) {
        let picture = desk.picture_on(output_id, *display, *scale);
        assert_within_limits(&picture, &format!("display {output_id}"));
        assert_eq!(poles(&picture).len(), 8, "the frontmost eight are magnets");
        most = most.max(picture.fuel_used);
    }
    // Every place in the queue taken by windows rushing to and fro.
    let mut step = first_step;
    for turn in 0..4 {
        for index in 0..MAX_QUEUED_EVENTS {
            desk.now += 0.05;
            let id = (index % 64) as u64 + 1;
            let mut moved = windows[id as usize - 1];
            moved.rect[0] += if (index + turn) % 2 == 0 {
                400.0
            } else {
                -40.0
            };
            *desk.windows.iter_mut().find(|w| w.id == id).unwrap() = moved;
            desk.runner.push_event(WorldEvent::WindowMoved {
                window_id: id,
                rect: moved.rect,
                velocity: [0.0; 2],
                timestamp_ms: desk.now,
            });
        }
        desk.runner.set_window_rects(&desk.windows);
        desk.tick(FRAME_MS);
        step = step.max(desk.runner.step_fuel_used());
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        for (output_id, (display, scale)) in (1..).zip(&displays) {
            let picture = desk.picture_on(output_id, *display, *scale);
            assert_within_limits(&picture, &format!("display {output_id} after a flood"));
            most = most.max(picture.fuel_used);
        }
    }
    println!("lodestone's fuel at most: {step} a step, {most} a picture");
    assert!(step <= 20_000, "a step only counts: {step}");
    assert!(most <= wasm.max_fuel_per_frame * 3 / 4, "{most}");
}

#[test]
fn a_still_desk_costs_nothing_and_only_a_moved_display_is_traced_again() {
    let side = [1_280.0, 0.0, 1_280.0, 720.0];
    let displays = [(DISPLAY, 1.0), (side, 1.0)];
    let windows = [centred(), window(2, [1_500.0, 200.0, 500.0, 300.0])];
    let mut desk = Desk::new(built_in(), &displays, &windows);
    let first = [
        desk.picture_on(1, DISPLAY, 1.0),
        desk.picture_on(2, side, 1.0),
    ];
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    // Nothing that passes, nor any picture asked for again, runs the module.
    let calls = desk.runner.call_counts();
    let revision = |desk: &Desk| desk.runner.data_textures()[0].as_ref().unwrap().revision;
    let written = revision(&desk);
    desk.tick(60_000.0);
    for _ in 0..3 {
        assert_eq!(drawn(&desk.picture_on(1, DISPLAY, 1.0)), drawn(&first[0]));
        assert_eq!(drawn(&desk.picture_on(2, side, 1.0)), drawn(&first[1]));
    }
    assert_eq!(desk.runner.call_counts(), calls);
    assert_eq!(revision(&desk), written);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // Each display reads its own poles from its own row.
    let (rows, ours) = (filings(&first[0]).1[3], filings(&first[1]).1[3]);
    assert_ne!((rows / ROW_STRIDE).floor(), (ours / ROW_STRIDE).floor());
    assert_eq!(poles(&first[1]), [[736.0, 350.0, 204.0, 350.0]]);

    // A window moved on the second display: the first draws again but traces nothing.
    desk.move_together(&[window(2, [1_700.0, 260.0, 500.0, 300.0])]);
    let redrawn = desk.picture_on(1, DISPLAY, 1.0);
    let retraced = desk.picture_on(2, side, 1.0);
    assert_eq!(drawn(&redrawn), drawn(&first[0]));
    assert_ne!(drawn(&retraced), drawn(&first[1]));
    assert!(
        redrawn.fuel_used * 2 < retraced.fuel_used,
        "{} redrawing, {} tracing",
        redrawn.fuel_used,
        retraced.fuel_used
    );
    assert_eq!(desk.wake(), WorldWakeState::Idle);
}

#[test]
fn fractional_scales_mirrors_replugs_and_a_ninth_display_keep_every_field_in_place() {
    // At 150 % the display is told of in whole pixels and drawn in exact ones.
    let announced = [0.0, 0.0, 1_707.0, 960.0];
    let rendered = [0.0, 0.0, 2_560.0 / 1.5, 960.0];
    let windows = [window(1, [500.0, 300.0, 500.0, 300.0])];
    let mut desk = Desk::new(built_in(), &[(announced, 1.5)], &windows);
    let still = desk.picture_on(1, rendered, 1.5);
    assert_eq!(poles(&still).len(), 1);
    desk.move_together(&[window(1, [520.0, 300.0, 500.0, 300.0])]);
    let moved = desk.picture_on(1, rendered, 1.5);
    assert_eq!(poles(&moved), [[1_036.0, 450.0, 504.0, 450.0]]);
    assert_eq!(
        filings(&moved).1[3],
        filings(&still).1[3],
        "the same cabinet"
    );

    // Eight displays side by side, each with a window of its own, then three more.
    let place = |i: u32| [i as f32 * 1_280.0, 0.0, 1_280.0, 720.0];
    let windows: Vec<_> = (0..11)
        .map(|i| window(u64::from(i) + 1, [place(i)[0] + 300.0, 200.0, 400.0, 250.0]))
        .collect();
    let displays: Vec<_> = (0..8).map(|i| (place(i), 1.0)).collect();
    let mut desk = Desk::new(built_in(), &displays, &windows);
    let pictures: Vec<_> = (0..8)
        .map(|i| desk.picture_on(i + 1, place(i), 1.0))
        .collect();
    let rows: Vec<_> = pictures.iter().map(|p| filings(p).1[3]).collect();
    for extra in 8..11 {
        desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id: extra + 1,
            bounds: place(extra),
            scale: 1.0,
        });
        desk.tick(FRAME_MS);
        // Drawn as the renderer draws them: every display after each step.
        for i in 0..8 {
            let again = desk.picture_on(i + 1, place(i), 1.0);
            assert_eq!(drawn(&again), drawn(&pictures[i as usize]), "display {i}");
        }
        assert_eq!(
            desk.shown(extra + 1, place(extra)),
            0,
            "display {extra} shows bare glass"
        );
    }
    assert_eq!(
        (0..8)
            .map(|i| filings(&desk.picture_on(i + 1, place(i), 1.0)).1[3])
            .collect::<Vec<_>>(),
        rows
    );

    // A mirror shows the same field; unmirrored, each display has its own again.
    let mut desk = Desk::new(built_in(), &[(DISPLAY, 1.0)], &[centred()]);
    let alone = desk.picture_on(1, DISPLAY, 1.0);
    let mirrored = desk.picture_on(2, DISPLAY, 1.0);
    assert_eq!(drawn(&alone), drawn(&mirrored));
    let beside = [1_280.0, 0.0, 1_280.0, 720.0];
    desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 2,
        bounds: beside,
        scale: 1.0,
    });
    desk.tick(FRAME_MS);
    assert_eq!(drawn(&desk.picture_on(1, DISPLAY, 1.0)), drawn(&alone));
    let apart = desk.picture_on(2, beside, 1.0);
    assert!(
        poles(&apart).is_empty(),
        "no window reaches the display beside"
    );
    assert_ne!(filings(&apart).1[3], filings(&alone).1[3]);
    // Plugged in again on another connector, the display keeps its field.
    let replugged = desk.picture_on(7, beside, 1.0);
    assert_eq!(drawn(&replugged), drawn(&apart));
    assert_eq!(drawn(&desk.picture_on(1, DISPLAY, 1.0)), drawn(&alone));
}

#[test]
fn reduce_motion_keeps_the_still_field_and_the_other_settings_silence_it_until_they_lift() {
    let windows = [centred(), window(2, [60.0, 480.0, 220.0, 180.0])];
    let mut desk = Desk::one(&windows);
    let still = drawn(&desk.picture());
    assert!(still.len() > 40);
    let reduced = AccessibilityOverrides {
        reduce_motion: true,
        ..NORMAL
    };
    desk.runner
        .set_policy(policy(reduced, SandboxPlanePolicy::Normal));
    // Under Reduce motion the field holds still exactly as it is, and follows a moved window
    // without asking for any frame of its own.
    assert_eq!(drawn(&desk.picture()), still);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    desk.move_together(&[window(1, [300.0, 200.0, 400.0, 200.0])]);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let followed = desk.picture();
    assert_ne!(drawn(&followed), still);
    assert_eq!(poles(&followed)[1], [716.0, 300.0, 284.0, 300.0]);
    desk.move_together(&[centred()]);
    assert_eq!(drawn(&desk.picture()), still);
    desk.runner.set_policy(showing());

    let silent = [
        policy(
            AccessibilityOverrides {
                high_contrast: true,
                ..NORMAL
            },
            SandboxPlanePolicy::Normal,
        ),
        policy(
            AccessibilityOverrides {
                screen_effects_off: true,
                ..NORMAL
            },
            SandboxPlanePolicy::Normal,
        ),
        policy(NORMAL, SandboxPlanePolicy::ExclusiveLock),
    ];
    for silent in silent {
        desk.runner.set_policy(silent);
        assert_eq!(desk.shown(1, DISPLAY), 0, "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        // Windows moved meanwhile are where they are once it lifts.
        desk.move_together(&[window(1, [300.0, 200.0, 400.0, 200.0])]);
        assert_eq!(desk.shown(1, DISPLAY), 0, "{silent:?}");
        desk.move_together(&[centred()]);
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        desk.runner.set_policy(showing());
        desk.tick(FRAME_MS);
        assert_eq!(drawn(&desk.picture()), still, "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
    }
}

#[test]
fn windows_too_thin_too_many_or_elsewhere_make_no_stray_poles() {
    let mut desk = Desk::one(&[]);
    let bare = desk.picture();
    assert!(poles(&bare).is_empty());
    assert_eq!(ribbon_commands(&bare), 0);
    // Slivers and windows on no display are no magnets.
    desk.move_together(&[
        window(1, [100.0, 100.0, 0.5, 300.0]),
        window(2, [100.0, 100.0, 300.0, 1.0e-30]),
        window(3, [5_000.0, 100.0, 300.0, 200.0]),
        window(4, [-900.0, 100.0, 300.0, 200.0]),
    ]);
    assert_eq!(drawn(&desk.picture()), drawn(&bare));
    // A window reaching onto the display from beside it keeps its whole aspect.
    desk.move_together(&[window(3, [-200.0, 100.0, 300.0, 200.0])]);
    assert_eq!(poles(&desk.picture()), [[116.0, 200.0, -216.0, 200.0]]);
    // Told in another order, the same windows make the same field.
    let a = [centred(), window(6, [60.0, 480.0, 220.0, 180.0])];
    let one = Desk::one(&a).picture();
    let other = Desk::one(&[a[1], a[0]]).picture();
    assert_eq!(drawn(&one), drawn(&other));
}

#[test]
fn a_desk_that_shows_no_windows_draws_bare_instruments_and_sleeps() {
    let mut desk = Desk::one(&[centred()]);
    desk.runner.set_policy(WorldPolicy::default());
    desk.tick(FRAME_MS);
    let picture = desk.picture();
    // Told of no window, the world has no magnet: the glass stays bare, no ribbon glows and no
    // needle shows, but the dials stand.
    assert!(poles(&picture).is_empty());
    assert_eq!(ribbon_commands(&picture), 0);
    assert!(picture.vector_paths().len() >= 7 * 4);
    assert_within_limits(&picture, "no windows");
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    desk.runner.set_policy(showing());
    desk.tick(FRAME_MS);
    assert_eq!(poles(&desk.picture()), [[856.0, 360.0, 424.0, 360.0]]);
}

/// Draws the filings pass of `picture` on `tier` with `uniforms[3]` and the given texture of
/// poles, if any, and answers the frame.
fn filings_alone(
    picture: &OutputSnapshot,
    packed: f32,
    texture: Option<(u32, u32, &[[f32; 4]])>,
    tier: RenderTier,
) -> Vec<u8> {
    let mut renderer = renderer(tier);
    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(built_in_bundle(&mut renderer));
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
    let pass = picture
        .decorations
        .iter()
        .find_map(|drawn| match &drawn.node.kind {
            NodeKind::MaterialPass { .. } => Some(drawn.node.clone()),
            _ => None,
        });
    let mut pass = pass.unwrap();
    let NodeKind::MaterialPass {
        uniforms,
        inputs: bound,
        ..
    } = &mut pass.kind
    else {
        unreachable!();
    };
    uniforms[3] = packed;
    *bound = inputs;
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
    let frame = renderer
        .render_scene(&tree, &FrameEvalContext::default(), [1_280, 720])
        .unwrap();
    frame.pixels.to_vec()
}

#[test]
fn a_missing_or_short_texture_leaves_bare_glass_rather_than_another_displays_poles() {
    let desk = Desk::one(&[centred()]);
    let picture = desk.picture();
    let pole = [856.0, 360.0, 424.0, 360.0];
    let mut row0 = vec![[0.0f32; 4]; 8];
    row0[0] = pole;
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let bare = |frame: &[u8]| {
            frame.as_chunks::<4>().0.iter().all(|pixel| {
                pixel[..3]
                    .iter()
                    .zip(GLASS)
                    .all(|(c, g)| (f32::from(*c) - g).abs() <= 1.5)
            })
        };
        // The poles are there: filings show.
        let shown = filings_alone(&picture, 1.0, Some((8, 1, &row0)), tier);
        assert!(!bare(&shown), "{tier:?}");
        // No texture at all, a row past its last or a negative row: bare glass. (The renderer
        // refuses uniforms that are not numbers before any shader sees them.)
        assert!(bare(&filings_alone(&picture, 1.0, None, tier)), "{tier:?}");
        let past = 1.0 + ROW_STRIDE * 3.0;
        assert!(
            bare(&filings_alone(&picture, past, Some((8, 1, &row0)), tier)),
            "{tier:?}"
        );
        assert!(
            bare(&filings_alone(&picture, -15.0, Some((8, 1, &row0)), tier)),
            "{tier:?}"
        );
        // A texture narrower than the count claims is read only as far as it goes.
        let narrow = filings_alone(&picture, 8.0, Some((1, 1, &row0[..1])), tier);
        assert_eq!(narrow, shown, "{tier:?}");
    }
}

#[test]
fn displays_plugged_in_over_and_over_beside_a_still_one_inherit_their_places() {
    let primary = DISPLAY;
    let windows = [centred(), window(2, [1_400.0, 200.0, 420.0, 260.0])];
    let mut desk = Desk::new(built_in(), &[(primary, 1.0)], &windows);
    let first = desk.picture_on(1, primary, 1.0);
    let row = filings(&first).1[3];
    for plug in 0..36u32 {
        // Each lies where the last did, but not quite: it replaced it.
        let beside = [
            1_280.0,
            -40.0 + (plug % 5) as f32 * 20.0,
            1_600.0 + (plug % 3) as f32 * 160.0,
            900.0,
        ];
        let output_id = 2 + plug;
        desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id,
            bounds: beside,
            scale: 1.0,
        });
        desk.tick(FRAME_MS);
        let there = desk.picture_on(output_id, beside, 1.0);
        assert_eq!(poles(&there).len(), 1, "plug {plug}");
        let theirs = filings(&there).1[3];
        assert_ne!((theirs / ROW_STRIDE).floor(), (row / ROW_STRIDE).floor());
        // The still display keeps its field, row and all.
        let again = desk.picture_on(1, primary, 1.0);
        assert_eq!(drawn(&again), drawn(&first), "plug {plug}");
    }
    // No cabinet leaked: seven displays beside each other still each find one.
    for extra in 0..6u32 {
        let away = [3_400.0 + extra as f32 * 1_300.0, 0.0, 1_280.0, 720.0];
        assert!(
            desk.shown(100 + extra, away) > 0,
            "display {extra} has a field"
        );
    }
}

#[test]
fn eleven_displays_drawn_in_any_order_never_take_a_quiet_displays_place() {
    let place = |i: u32| [i as f32 * 1_280.0, 0.0, 1_280.0, 720.0];
    let windows: Vec<_> = (0..11)
        .map(|i| window(u64::from(i) + 1, [place(i)[0] + 300.0, 200.0, 400.0, 250.0]))
        .collect();
    let displays: Vec<_> = (0..11).map(|i| (place(i), 1.0)).collect();
    let mut desk = Desk::new(built_in(), &displays, &windows);
    // The first eight drawn have fields; the rest show the desktop's bare glass.
    let firsts: Vec<_> = (0..8)
        .map(|i| desk.picture_on(i + 1, place(i), 1.0))
        .collect();
    for i in 8..11 {
        assert_eq!(desk.shown(i + 1, place(i)), 0);
    }
    let mut moving = window(99, [-5_000.0, 0.0, 100.0, 100.0]);
    for turn in 0..16u32 {
        // Something happened: a step, then pictures of some displays in an order of their own.
        moving.rect[0] -= 10.0;
        desk.move_together(&[moving]);
        if turn % 4 == 1 {
            // The ninth display changes its layout, and still finds no free place.
            let wider = [place(8)[0], 0.0, 1_280.0, 720.0 + 16.0 * turn as f32];
            desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id: 9,
                bounds: wider,
                scale: 1.0,
            });
            desk.tick(FRAME_MS);
            assert_eq!(desk.shown(9, wider), 0, "turn {turn}");
        }
        for k in 0..11 {
            let i = (k + turn) % 11;
            // The second display stands quiet throughout and is never drawn.
            if i == 1 || (i > 1 && i < 8 && (i + turn) % 3 == 0) {
                continue;
            }
            if i >= 8 {
                assert_eq!(desk.shown(i + 1, place(i)), 0, "turn {turn}");
                continue;
            }
            let again = desk.picture_on(i + 1, place(i), 1.0);
            assert_eq!(
                drawn(&again),
                drawn(&firsts[i as usize]),
                "display {i}, turn {turn}"
            );
        }
        // The first is drawn again and again.
        for _ in 0..3 {
            desk.picture_on(1, place(0), 1.0);
        }
    }
    // The quiet display is still there as it was.
    assert_eq!(drawn(&desk.picture_on(2, place(1), 1.0)), drawn(&firsts[1]));
}

#[test]
fn a_fractional_drift_a_new_connector_and_a_mirror_at_another_scale_trace_nothing_anew() {
    let exact = [0.0, 0.0, 2_560.0 / 1.5, 960.0];
    let whole = [0.0, 0.0, 1_707.0, 960.0];
    let windows = [window(1, [500.0, 300.0, 500.0, 300.0])];
    let mut desk = Desk::new(built_in(), &[(whole, 1.5)], &windows);
    let first = desk.picture_on(1, exact, 1.5);
    let row = filings(&first).1[3];
    // Drawn a fraction of a pixel larger, it is the same display with the same ribbons.
    let drifted = desk.picture_on(1, whole, 1.5);
    assert_eq!(filings(&drifted).1[3], row);
    assert_eq!(poles(&drifted), poles(&first));
    assert!(
        drifted.fuel_used * 2 < first.fuel_used,
        "{} after {}",
        drifted.fuel_used,
        first.fuel_used
    );
    // The same display on another connector keeps its field.
    let replugged = desk.picture_on(9, whole, 1.5);
    assert_eq!(filings(&replugged).1[3], row);
    assert!(replugged.fuel_used * 2 < first.fuel_used);
    // A mirror at another scale has a field of its own, and neither traces again as they
    // take turns.
    let mirror = desk.picture_on(3, exact, 1.0);
    assert_ne!(filings(&mirror).1[3], row);
    let traced = mirror.fuel_used;
    let mut elsewhere = window(99, [-5_000.0, 0.0, 100.0, 100.0]);
    for _ in 0..3 {
        // A step, so that both are drawn anew.
        elsewhere.rect[0] -= 10.0;
        desk.move_together(&[elsewhere]);
        let ours = desk.picture_on(1, exact, 1.5);
        let theirs = desk.picture_on(3, exact, 1.0);
        assert_eq!(filings(&ours).1[3], row);
        assert!(ours.fuel_used * 2 < first.fuel_used && theirs.fuel_used * 2 < traced);
    }
}

#[test]
fn windows_at_the_ends_of_the_float_range_make_finite_poles_and_ribbons() {
    let mut desk = Desk::one(&[]);
    desk.move_together(&[
        window(1, [-1.0e20, 100.0, 2.0e20, 200.0]),
        window(2, [-3.0e38, 300.0, f32::MAX, 200.0]),
        window(3, [400.0, -1.0e30, 300.0, 2.0e30]),
        window(4, [1.0e30, 1.0e30, 1.0e30, 1.0e30]),
        window(5, [500.0, 500.0, 3.0e38, 3.0e38]),
    ]);
    let picture = desk.picture();
    let found = poles(&picture);
    assert_eq!(found.len(), 4, "{found:?}");
    assert!(
        found
            .iter()
            .flatten()
            .all(|v| v.is_finite() && v.abs() <= 70_000.0),
        "{found:?}"
    );
    assert_within_limits(&picture, "extreme windows");
    for path in picture.vector_paths() {
        assert!(path
            .commands
            .iter()
            .all(|command| !format!("{command:?}").contains("NaN")));
    }
    // Back to ordinary windows, the field is an ordinary one again.
    desk.move_together(&[
        window(1, [440.0, 260.0, 400.0, 200.0]),
        window(2, [-900.0, 0.0, 10.0, 10.0]),
        window(3, [-900.0, 0.0, 10.0, 10.0]),
        window(4, [-900.0, 0.0, 10.0, 10.0]),
        window(5, [-900.0, 0.0, 10.0, 10.0]),
    ]);
    assert_eq!(poles(&desk.picture()), [[856.0, 360.0, 424.0, 360.0]]);
}

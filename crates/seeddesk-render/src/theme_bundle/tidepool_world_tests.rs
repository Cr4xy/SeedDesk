//! Deterministic tests for the self-contained Tidepool (`themes/tidepool/`)
//! Theme Bundle 2.0 package: a world module stepping a float simulation of the
//! water (material 0) and showing it on the desktop's background (material 1).
//!
//! They cover built-in and repository parity under any name, both shaders
//! inside the theme material profile with their declared digests and costs,
//! ripples that run across the water and settle to an idle world on the CPU,
//! GLES3 and Vulkan tiers, the pass and fill budget at every display size and
//! scale, many displays, windows and events, a redrawn picture that steps
//! nothing twice, and accessibility.

use std::collections::BTreeMap;
use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{
    bundle::{MAX_WASM_FUEL_PER_FRAME, WASM_PAGE_BYTES},
    named, AssetDecodeBudgets,
};
use seeddesk_scene::{
    FrameEvalContext, MaterialInput, NodeId, NodeKind, RectF, ResourceId, SceneId, SceneNode,
    SceneTree, ShaderId, TileCacheHint, Transform3D,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::pass3d::{PingPongFormat, MATERIAL_PASS_PRELUDE_WGSL};
use crate::quality::{AccessibilityOverrides, QualityLevel};
use crate::sandbox::{
    measured_quality_cost, world_data_texture_resource_id, AnonymizedWindowRect, DecorationLayer,
    HostProtectedZones, OutputSnapshot, SandboxPlanePolicy, WorldEvent, WorldPolicy,
    WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState, MAX_DATA_TEXTURE_SLOTS,
    MAX_SANDBOX_MATERIAL_PASSES, SANDBOX_FRAME_FILL_OUTPUTS,
};
use crate::wgsl::{
    validate_and_compile_with_policy, ShaderCompileWorker, ShaderCompileWorkerConfig, ShaderPolicy,
};
use crate::RenderTier;

const FRAME_MS: f64 = 1000.0 / 60.0;
const MODE_INIT: u32 = 0;
const MODE_DISPLACE: u32 = 1;
const MODE_ADVANCE: u32 = 2;
const MODE_CLEAR: u32 = 3;
const MODE_MARK: u32 = 4;

const NORMAL: AccessibilityOverrides = AccessibilityOverrides {
    high_contrast: false,
    reduce_motion: false,
    screen_effects_off: false,
};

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
        initial_quality: QualityLevel::High,
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    }
}

fn renderer(tier: RenderTier) -> SceneRenderer {
    SceneRenderer::with_tier(tier, renderer_config())
        .unwrap_or_else(|err| panic!("tier {tier:?} must be available: {err:#}"))
}

fn prepared_built_in(renderer: &mut SceneRenderer) -> PreparedThemeBundle {
    let prepared = prepare_shipped_bundle("tidepool", &worker(), renderer)
        .expect("tidepool's built-in bundle prepares");
    assert_eq!(prepared.trust, WasmTrustContext::BuiltInTheme);
    prepared
}

/// Tidepool installed from a repository under `name`, with its module built
/// from source and approved by digest.
fn prepared_external(name: &str, renderer: &mut SceneRenderer) -> PreparedThemeBundle {
    let compiled = shipped_theme_wasm("tidepool").expect("tidepool ships a compiled module");
    let mut theme = named("tidepool").expect("tidepool parses");
    theme.name = name.to_owned();
    let wasm = theme
        .bundle
        .as_mut()
        .and_then(|bundle| bundle.wasm.as_mut())
        .expect("tidepool declares a module");
    wasm.sha256 = compiled.sha256.to_owned();
    wasm.origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "wasm-src/lib.rs".to_owned(),
        toolchain_pin: "rust-pinned".to_owned(),
        source_sha256: "0".repeat(64),
    };
    let trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(compiled.sha256),
        sighted: false,
    };
    let source = shipped_bundle_source("tidepool").expect("tidepool's bundle files");
    let prepared = ThemeBundleLoader::prepare(theme, trust, &source, &worker(), renderer)
        .expect("tidepool prepares alike from a repository");
    assert_eq!(prepared.trust, trust);
    prepared
}

fn factory(prepared: &PreparedThemeBundle) -> WorldVmFactory {
    prepared
        .world_module
        .clone()
        .expect("tidepool prepares as a world module")
}

fn policy(accessibility: AccessibilityOverrides, plane_policy: SandboxPlanePolicy) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        plane_policy,
        pointer_withheld: true,
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

fn window(id: u64, rect: [f32; 4]) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect,
        focused: false,
    }
}

/// One display drawn by the world: where it lies and at which scale.
#[derive(Clone, Copy, Debug)]
struct Output {
    id: u32,
    bounds: [f32; 4],
    scale: f32,
}

impl Output {
    const fn new(id: u32, bounds: [f32; 4], scale: f32) -> Self {
        Self { id, bounds, scale }
    }

    fn request(&self) -> WorldRenderRequest {
        let [x, y, w, h] = self.bounds;
        WorldRenderRequest {
            viewport: RectF::new(x, y, w, h),
            scale_factor: self.scale,
            protected: HostProtectedZones::default(),
        }
    }
}

/// A material pass of a picture: its material's place in the bundle and, for
/// a step, its slot and mode.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pass {
    material: usize,
    slot: u32,
    mode: u32,
    number: f32,
    ticks: f32,
    fraction: f32,
    calm: bool,
}

/// The world module on its runner, driven frame by frame on a manual clock.
struct Pond {
    runner: WorldVmRunner,
    shaders: Vec<ShaderId>,
    now_ms: f64,
    windows: Vec<AnonymizedWindowRect>,
    peak_step_fuel: u64,
    peak_render_fuel: u64,
}

/// What a pond needs of a prepared bundle, which goes live on a renderer.
#[derive(Clone)]
struct Parts {
    factory: WorldVmFactory,
    shaders: Vec<ShaderId>,
    uniforms: Vec<[f32; 16]>,
}

impl Parts {
    fn of(prepared: &PreparedThemeBundle) -> Self {
        Self {
            factory: factory(prepared),
            shaders: prepared.materials.iter().map(|m| m.shader_id).collect(),
            uniforms: prepared.materials.iter().map(|m| m.uniforms).collect(),
        }
    }
}

impl Pond {
    fn new(prepared: &PreparedThemeBundle, windows: &[AnonymizedWindowRect]) -> Self {
        Self::of(&Parts::of(prepared), windows)
    }

    fn of(parts: &Parts, windows: &[AnonymizedWindowRect]) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(policy(NORMAL, SandboxPlanePolicy::Normal));
        runner.install(Some(parts.factory.clone()));
        runner.set_window_rects(windows);
        let mut pond = Self {
            runner,
            shaders: parts.shaders.clone(),
            now_ms: 1_000.0,
            windows: windows.to_vec(),
            peak_step_fuel: 0,
            peak_render_fuel: 0,
        };
        pond.tick(0.0);
        pond
    }

    fn set_policy(&self, accessibility: AccessibilityOverrides, plane: SandboxPlanePolicy) {
        self.runner.set_policy(policy(accessibility, plane));
    }

    fn tick(&mut self, dt_ms: f64) {
        self.now_ms += dt_ms;
        self.runner.advance(self.now_ms);
        self.runner.wait_idle();
        assert_eq!(
            self.runner.quarantine_reason(),
            None,
            "at {:.0} ms",
            self.now_ms
        );
        self.peak_step_fuel = self.peak_step_fuel.max(self.runner.step_fuel_used());
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now_ms)
    }

    fn render(&mut self, output: Output) -> Arc<OutputSnapshot> {
        self.runner
            .request_output_render(output.id, output.request());
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        let snapshot = self
            .runner
            .latest_snapshot(output.id)
            .expect("tidepool draws every display");
        self.peak_render_fuel = self.peak_render_fuel.max(snapshot.fuel_used);
        snapshot
    }

    /// One frame of every display, after a step `dt_ms` on.
    fn frame(&mut self, dt_ms: f64, outputs: &[Output]) -> Vec<Arc<OutputSnapshot>> {
        self.tick(dt_ms);
        outputs.iter().map(|output| self.render(*output)).collect()
    }

    fn set_windows(&mut self, windows: &[AnonymizedWindowRect]) {
        self.windows = windows.to_vec();
        self.runner.set_window_rects(windows);
    }

    fn move_window(&mut self, id: u64, rect: [f32; 4]) {
        let mut windows = self.windows.clone();
        let found = windows
            .iter_mut()
            .find(|w| w.id == id)
            .expect("open window");
        found.rect = rect;
        assert!(self.runner.push_event(WorldEvent::WindowMoved {
            window_id: id,
            rect,
            velocity: [0.0, 0.0],
            timestamp_ms: self.now_ms,
        }));
        self.set_windows(&windows);
    }

    /// Nudges window `id` back and forth, so the water it stands in keeps moving.
    fn wiggle(&mut self, id: u64) {
        let window = *self
            .windows
            .iter()
            .find(|w| w.id == id)
            .expect("open window");
        let mut rect = window.rect;
        rect[0] += if self.runner.call_counts().steps.is_multiple_of(2) {
            12.0
        } else {
            -12.0
        };
        self.move_window(id, rect);
    }

    fn display_pass(&self, snapshot: &OutputSnapshot) -> Pass {
        *self
            .passes(snapshot)
            .last()
            .filter(|pass| pass.material == 1)
            .expect("the water is shown last")
    }

    /// The slot the step passes of a picture name, if it has any.
    fn slot_of(&self, snapshot: &OutputSnapshot) -> Option<u32> {
        self.passes(snapshot)
            .iter()
            .find(|pass| pass.material == 0)
            .map(|pass| pass.slot)
    }

    fn passes(&self, snapshot: &OutputSnapshot) -> Vec<Pass> {
        snapshot
            .decorations
            .iter()
            .filter_map(|decoration| match &decoration.node.kind {
                NodeKind::MaterialPass {
                    shader_id,
                    uniforms,
                    ping_pong_id,
                    ..
                } => {
                    let material = self
                        .shaders
                        .iter()
                        .position(|id| id == shader_id)
                        .expect("only the bundle's own materials");
                    let packed = uniforms[3].round() as u32;
                    Some(if ping_pong_id.is_some() {
                        assert_eq!(material, 0, "only material 0 steps the water");
                        Pass {
                            material,
                            slot: packed / 8,
                            mode: packed % 8,
                            number: uniforms[0],
                            ticks: uniforms[1],
                            fraction: 0.0,
                            calm: false,
                        }
                    } else {
                        Pass {
                            material,
                            slot: 0,
                            mode: u32::MAX,
                            number: 0.0,
                            ticks: 0.0,
                            fraction: uniforms[0],
                            calm: uniforms[1] > 0.5,
                        }
                    })
                }
                _ => None,
            })
            .collect()
    }

    fn modes(&self, snapshot: &OutputSnapshot) -> Vec<u32> {
        self.passes(snapshot)
            .iter()
            .filter(|pass| pass.material == 0)
            .map(|pass| pass.mode)
            .collect()
    }
}

fn assert_clean(snapshot: &OutputSnapshot, context: &str) {
    let stats = &snapshot.stats;
    assert_eq!(stats.stripped_over_budget, 0, "{context}: over budget");
    assert_eq!(stats.stripped_forbidden_kind, 0, "{context}: forbidden");
    assert_eq!(stats.stripped_disallowed_layer, 0, "{context}: layer");
    assert_eq!(stats.stripped_offscreen, 0, "{context}: offscreen");
    assert!(
        snapshot
            .decorations
            .iter()
            .all(|d| d.layer == DecorationLayer::Background && d.parent_id.is_none()),
        "{context}: tidepool draws only on the background"
    );
}

/// The display pass comes last and is the only one not stepping the water.
fn assert_shows_water_last(pond: &Pond, snapshot: &OutputSnapshot, context: &str) {
    let passes = pond.passes(snapshot);
    let last = passes
        .last()
        .unwrap_or_else(|| panic!("{context}: no passes"));
    assert_eq!(last.material, 1, "{context}: the water is shown last");
    assert_eq!(
        passes.iter().filter(|pass| pass.material == 1).count(),
        1,
        "{context}: the water is shown once"
    );
    assert!(passes.len() <= MAX_SANDBOX_MATERIAL_PASSES, "{context}");
}

/// The cost-weighted share of the display a picture fills, as the sanitizer
/// weighs it.
fn fill_outputs(snapshot: &OutputSnapshot) -> f64 {
    let viewport = snapshot.request.viewport;
    let area = f64::from(viewport.width) * f64::from(viewport.height);
    let mut background = false;
    let mut used = 0.0;
    for decoration in &snapshot.decorations {
        let NodeKind::MaterialPass {
            bounds,
            quality_cost,
            ..
        } = &decoration.node.kind
        else {
            continue;
        };
        let traits = decoration.material;
        let weight = if traits.background && !background {
            background = true;
            1.0
        } else {
            let work = f64::from(*quality_cost) * f64::from(traits.pixel_share.clamp(0.0025, 1.0));
            if traits.shown {
                work.max(1.0)
            } else {
                work
            }
        };
        used += f64::from(bounds.width) * f64::from(bounds.height) * weight;
    }
    used / area
}

/// A renderer with the bundle live on it, drawing the world's pictures frame
/// by frame as the render daemon does, data textures bound and all.
struct Screen {
    renderer: SceneRenderer,
    revisions: [Option<u64>; MAX_DATA_TEXTURE_SLOTS],
    size: [u32; 2],
}

impl Screen {
    fn new(tier: RenderTier, size: [u32; 2]) -> (Self, Parts) {
        let mut renderer = renderer(tier);
        let prepared = prepared_built_in(&mut renderer);
        let parts = Parts::of(&prepared);
        let mut switcher = AtomicThemeSwitcher::new();
        switcher.stage(prepared);
        switcher
            .commit_on_vblank(&mut renderer, 1)
            .unwrap()
            .expect("the bundle goes live");
        assert_eq!(renderer.ping_pong_format(1), PingPongFormat::Rgba32f);
        assert!((renderer.ping_pong_scale(1) - 0.2).abs() < 1e-6);
        (
            Self {
                renderer,
                revisions: [None; MAX_DATA_TEXTURE_SLOTS],
                size,
            },
            parts,
        )
    }

    fn draw(&mut self, pond: &Pond, snapshot: &OutputSnapshot) -> crate::RenderedFrame {
        let slots = pond.runner.data_textures();
        self.renderer
            .sync_world_data_textures(&slots, &mut self.revisions)
            .unwrap();
        let walls = slots[0].is_some();
        let mut tree = SceneTree::new(SceneId(0x7469_6465));
        let mut children = Vec::new();
        for decoration in &snapshot.decorations {
            let mut node = decoration.node.clone();
            if let NodeKind::MaterialPass { inputs, .. } = &mut node.kind {
                // As the render daemon binds them: a pass reading a simulation reads the
                // world's first data texture beside it.
                if walls && inputs.len() == 1 {
                    inputs.push(MaterialInput::Resource(
                        world_data_texture_resource_id(0).unwrap(),
                    ));
                }
            }
            children.push(node.id);
            tree.upsert_node(node).unwrap();
        }
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children,
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        self.renderer
            .render_scene(&tree, &FrameEvalContext::default(), self.size)
            .unwrap()
    }
}

fn pixel(frame: &crate::RenderedFrame, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * frame.width + x) * 4) as usize;
    frame.pixels[at..at + 4].try_into().unwrap()
}

/// How many pixels of `region` (in pixels) differ between two frames by more
/// than a rounding step.
fn changed(a: &crate::RenderedFrame, b: &crate::RenderedFrame, region: [u32; 4]) -> usize {
    let [x0, y0, x1, y1] = region;
    let mut count = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let (p, q) = (pixel(a, x, y), pixel(b, x, y));
            if (0..3).any(|c| p[c].abs_diff(q[c]) > 2) {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn tidepool_ships_a_world_module_and_two_materials_alike_built_in_and_from_a_repository() {
    let compiled = shipped_theme_wasm("tidepool").expect("tidepool ships a compiled module");
    let interface = read_interface(compiled.bytes).expect("a valid module");
    assert!(
        interface
            .imports
            .iter()
            .all(|(module, _)| module == HOST_MODULE),
        "only {HOST_MODULE} imports: {:?}",
        interface.imports
    );
    for export in ["world_step", "world_render_output"] {
        assert!(interface.exports.iter().any(|e| e == export), "{export}");
    }
    assert!(
        compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes,
        "tidepool.wasm ({} bytes) fits a repository's budget",
        compiled.bytes.len()
    );

    let theme = named("tidepool").expect("tidepool parses");
    let bundle = theme.bundle.as_ref().expect("tidepool is packaged");
    let wasm = bundle.wasm.as_ref().expect("tidepool has a module");
    assert_eq!(wasm.origin, WasmOriginPolicy::BuiltIn);
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    assert!(!wasm.uses_pointer && !wasm.deforms_windows);
    assert!(wasm.max_fuel_per_frame <= MAX_WASM_FUEL_PER_FRAME);
    let memory = interface.memory_pages as u64 * u64::from(WASM_PAGE_BYTES);
    assert!(
        memory + u64::from(WASM_PAGE_BYTES) <= u64::from(wasm.max_memory_bytes),
        "a page spare: the module takes {memory} bytes of {}",
        wasm.max_memory_bytes
    );

    let [step, display] = &bundle.materials[..] else {
        panic!("tidepool has two materials: {:?}", bundle.materials);
    };
    assert_eq!(step.id, "tidepool-step");
    assert_eq!(step.role, BundleMaterialRole::PingPongSim);
    assert_eq!(step.ping_pong_id, Some(1));
    assert_eq!(step.ping_pong_format, Some(BundlePingPongFormat::Rgba32f));
    assert_eq!(step.ping_pong_scale, Some(0.2));
    assert_eq!(display.id, "tidepool-display");
    assert_eq!(display.role, BundleMaterialRole::LivingBackground);
    assert_eq!(display.read_ping_pong_id, Some(1));
    for material in [step, display] {
        assert!(material.kept_under_reduce_motion, "{}", material.id);
        assert!(
            !(material.uses_clock
                || material.uses_pointer
                || material.uses_rain
                || material.reads_screen),
            "{} reads nothing beyond the water",
            material.id
        );
    }
    // The water keeps the desktop's own wave field's physics and colours.
    let rgb = |hex: u32| [16, 8, 0].map(|shift| f32::from(((hex >> shift) & 0xff) as u8) / 255.0);
    let close = |a: f32, b: f32| (a - b).abs() < 1e-5;
    let c = 47.0f32 / 120.0;
    for (got, want) in step.uniforms[4..8].iter().zip([c * c, 1.35, 0.025, 0.23]) {
        assert!(close(*got, want), "physics {got} vs {want}");
    }
    let u = &display.uniforms;
    assert_eq!(
        u[..4],
        [0.0, 1.0, 0.0, 0.0],
        "drawn without the module, the water lies calm"
    );
    let crest = [u[7], u[11], u[15]];
    for (got, want) in [
        ([u[4], u[5], u[6]], rgb(0x010e23)),
        ([u[8], u[9], u[10]], rgb(0x081934)),
        ([u[12], u[13], u[14]], rgb(0x276781)),
        (crest, rgb(0x95cdd2)),
    ] {
        assert!(
            got.iter().zip(want).all(|(g, w)| close(*g, w)),
            "{got:?} vs {want:?}"
        );
    }
    assert_eq!(
        theme.palette.shell.desktop_background,
        seeddesk_appearance::appearance::theme::Color::rgb(0x08, 0x19, 0x34),
        "the ramp's base is the desktop's colour"
    );

    // Both shaders run inside the theme material profile, as declared.
    let files = seeddesk_appearance::appearance::theme::shipped_bundle_files("tidepool");
    for material in [step, display] {
        let wgsl = files
            .iter()
            .find(|(path, _)| *path == material.wgsl_path)
            .map(|(_, bytes)| std::str::from_utf8(bytes).unwrap())
            .unwrap_or_else(|| panic!("{} ships", material.wgsl_path));
        assert!(
            wgsl.starts_with(MATERIAL_PASS_PRELUDE_WGSL),
            "{}",
            material.id
        );
        assert_eq!(bundle_file_sha256(wgsl.as_bytes()), material.sha256);
        let compiled = validate_and_compile_with_policy(wgsl, &ShaderPolicy::theme_material())
            .unwrap_or_else(|err| panic!("{} validates: {err:#}", material.id));
        let measured = measured_quality_cost(&compiled.cost);
        assert!(
            material.quality_cost >= measured,
            "{} declares {} but costs {measured} ({:?})",
            material.id,
            material.quality_cost,
            compiled.cost
        );
        assert!(
            compiled.cost.quality_tier <= crate::wgsl::ShaderQualityClass::High,
            "{} runs at High quality: {:?}",
            material.id,
            compiled.cost
        );
    }
    // Seven steps of the water and the pass showing it fit one frame's fill.
    let steps = 7.0 * f64::from(step.quality_cost) * 0.2 * 0.2;
    assert!(
        steps + 1.0 <= SANDBOX_FRAME_FILL_OUTPUTS as f64,
        "seven steps fill {steps} displays"
    );

    // The same package prepares alike built in and from a repository under any
    // name, and the module finds its materials by their place.
    let mut probe = renderer(RenderTier::Cpu);
    let built_in = prepared_built_in(&mut probe);
    let names = ["tidepool-copy", "harbour-basin-7f3a", "x"];
    let script = |prepared: &PreparedThemeBundle| {
        let window_a = window(5, [200.0, 150.0, 400.0, 260.0]);
        let display = Output::new(1, [0.0, 0.0, 1280.0, 720.0], 1.0);
        let mut pond = Pond::new(prepared, &[window_a]);
        let mut trace = Vec::new();
        let first = pond.frame(FRAME_MS, &[display]).remove(0);
        trace.push(pond.passes(&first));
        pond.move_window(5, [260.0, 190.0, 400.0, 260.0]);
        for _ in 0..12 {
            let snap = pond.frame(FRAME_MS, &[display]).remove(0);
            assert_clean(&snap, "parity");
            trace.push(pond.passes(&snap));
        }
        (trace, pond.runner.data_texture(0).map(|t| t.texels.clone()))
    };
    let expected = script(&built_in);
    assert_eq!(
        expected.0[0].len(),
        2,
        "the first frame starts the water and shows it"
    );
    assert_eq!(expected.0[0][0].mode, MODE_INIT);
    assert!(expected.1.is_some(), "the windows reach the materials");
    for name in names {
        let external = prepared_external(name, &mut probe);
        let names_of = |p: &PreparedThemeBundle| {
            p.materials
                .iter()
                .map(|m| (m.id.clone(), m.role, m.ping_pong_id, m.read_ping_pong_id))
                .collect::<Vec<_>>()
        };
        assert_eq!(names_of(&external), names_of(&built_in), "{name}");
        assert_ne!(
            external.materials[0].shader_id,
            built_in.materials[0].shader_id
        );
        assert_eq!(script(&external), expected, "{name} draws alike");
    }
}

#[test]
fn a_moved_window_sends_ripples_across_the_water_that_settle_to_an_idle_world_on_every_tier() {
    let size = [480u32, 270u32];
    let display = Output::new(1, [0.0, 0.0, 480.0, 270.0], 1.0);
    let stand = window(9, [60.0, 70.0, 120.0, 90.0]);
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let (mut screen, prepared) = Screen::new(tier, size);
        let mut pond = Pond::of(&prepared, &[stand]);
        let first = pond.frame(FRAME_MS, &[display]).remove(0);
        assert_eq!(pond.modes(&first), [MODE_INIT], "{tier:?}");
        let calm = screen.draw(&pond, &first);
        // Deep coastal blue all over: the four-stop ramp around the desktop's colour.
        let px = pixel(&calm, 400, 200);
        assert!(
            px[2] > px[0] && px[2] >= px[1] && px[0] < 120,
            "{tier:?} {px:?}"
        );
        assert_eq!(
            pond.wake(),
            WorldWakeState::Idle,
            "{tier:?}: still water sleeps"
        );

        pond.move_window(9, [100.0, 80.0, 120.0, 90.0]);
        let moved = pond.frame(FRAME_MS, &[display]).remove(0);
        assert_eq!(
            &pond.modes(&moved)[..2],
            [MODE_MARK, MODE_DISPLACE],
            "{tier:?}"
        );
        assert_shows_water_last(&pond, &moved, "moved");
        assert_eq!(pond.wake(), WorldWakeState::Immediate, "{tier:?}");
        let mut frames = vec![screen.draw(&pond, &moved)];
        for _ in 0..40 {
            let snap = pond.frame(FRAME_MS, &[display]).remove(0);
            assert_clean(&snap, "rippling");
            frames.push(screen.draw(&pond, &snap));
        }
        // The water beside the advanced edge moved at once; far water only later.
        let near = [222, 60, 260, 200];
        let far = [330, 20, 470, 260];
        assert!(
            changed(&calm, &frames[0], near) > 50,
            "{tier:?}: a push at the edge"
        );
        assert!(
            changed(&calm, &frames[1], far) < changed(&calm, &frames[40], far),
            "{tier:?}: the ripples travel"
        );
        assert!(
            changed(&calm, &frames[40], far) > 50,
            "{tier:?}: they reach far water"
        );
        assert!(
            changed(&frames[30], &frames[31], [0, 0, 480, 270]) > 100,
            "{tier:?}: every frame moves"
        );

        // Within five seconds of stillness the waves die away and the world sleeps. The
        // module alone decides that, so only the frame clearing the water is drawn here.
        let mut settled_at = None;
        let mut previous = pond.frame(FRAME_MS, &[display]).remove(0);
        for frame in 0..400 {
            let snap = pond.frame(FRAME_MS, &[display]).remove(0);
            if pond.wake() == WorldWakeState::Idle {
                settled_at = Some(frame);
                assert_eq!(pond.modes(&previous), [MODE_CLEAR], "{tier:?}");
                assert!(pond.modes(&snap).is_empty(), "{tier:?}");
                screen.draw(&pond, &previous);
                break;
            }
            previous = snap;
        }
        let settled_at = settled_at.unwrap_or_else(|| panic!("{tier:?} never settled"));
        assert!(
            (200..=300).contains(&(settled_at + 42)),
            "{tier:?} settles after {} frames",
            settled_at + 42
        );
        let rest = pond.frame(FRAME_MS, &[display]).remove(0);
        assert!(pond.modes(&rest).is_empty(), "{tier:?}: no steps at rest");
        assert!(
            pond.display_pass(&rest).calm,
            "{tier:?}: shown calm at rest"
        );
        assert!(!pond.display_pass(&moved).calm, "{tier:?}: shown moving");
        let still = screen.draw(&pond, &rest);
        assert!(
            changed(&calm, &still, [0, 0, 480, 270]) < 200,
            "{tier:?}: calm water again, the window at its new place"
        );
        let steps = pond.runner.call_counts().steps;
        pond.tick(60_000.0);
        assert_eq!(
            pond.runner.call_counts().steps,
            steps,
            "{tier:?}: no wakeups"
        );
        let again = screen.draw(&pond, &rest);
        assert!(again.reused_idle_frame, "{tier:?}: the frame is reused");
    }
}

#[test]
fn a_picture_drawn_again_steps_the_water_only_once() {
    let size = [320u32, 180u32];
    let display = Output::new(1, [0.0, 0.0, 320.0, 180.0], 1.0);
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let (mut screen, prepared) = Screen::new(tier, size);
        let (mut twice, _) = Screen::new(tier, size);
        let mut pond = Pond::of(&prepared, &[window(3, [40.0, 40.0, 80.0, 60.0])]);
        let first = pond.frame(FRAME_MS, &[display]).remove(0);
        screen.draw(&pond, &first);
        twice.draw(&pond, &first);
        pond.move_window(3, [70.0, 50.0, 80.0, 60.0]);
        for frame in 0..10 {
            let snap = pond.frame(FRAME_MS, &[display]).remove(0);
            let once = screen.draw(&pond, &snap);
            // A display that draws the same picture again, as one waiting for the next
            // picture does, shows the very same water.
            twice.draw(&pond, &snap);
            let repeated = twice.draw(&pond, &snap);
            assert_eq!(
                changed(&once, &repeated, [0, 0, 320, 180]),
                0,
                "{tier:?} frame {frame}"
            );
        }
    }
}

#[test]
fn every_frame_fits_the_pass_and_fill_budget_at_every_size_and_scale() {
    let mut probe = renderer(RenderTier::Cpu);
    let prepared = prepared_built_in(&mut probe);
    let declared = named("tidepool")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    for size in [
        [640.0, 360.0],
        [800.0, 600.0],
        [1920.0, 1080.0],
        [2560.0, 1440.0],
        [5120.0, 1440.0],
        [7680.0, 2160.0],
    ] {
        for scale in [1.0f32, 2.0, 3.0] {
            let logical = [size[0] / scale, size[1] / scale];
            let display = Output::new(1, [0.0, 0.0, logical[0], logical[1]], scale);
            let context = format!("{size:?} at {scale}x");
            let windows: Vec<_> = (0..6)
                .map(|i| {
                    let at = i as f32;
                    window(
                        i + 1,
                        [
                            logical[0] * (0.05 + 0.15 * at),
                            logical[1] * 0.2,
                            logical[0] * 0.12,
                            logical[1] * 0.4,
                        ],
                    )
                })
                .collect();
            let mut pond = Pond::new(&prepared, &windows);
            pond.frame(FRAME_MS, &[display]);
            let mut worst = 0usize;
            for frame in 0..30 {
                if frame % 3 == 0 {
                    let shifted = windows
                        .iter()
                        .map(|w| {
                            let mut w = *w;
                            w.rect[0] += 4.0 * frame as f32;
                            w.rect[1] += 3.0 * frame as f32;
                            w
                        })
                        .collect::<Vec<_>>();
                    pond.set_windows(&shifted);
                }
                // A slow frame owes the most steps.
                let snap = pond.frame(100.0, &[display]).remove(0);
                assert_clean(&snap, &context);
                assert_shows_water_last(&pond, &snap, &context);
                let fill = fill_outputs(&snap);
                assert!(
                    fill <= SANDBOX_FRAME_FILL_OUTPUTS as f64,
                    "{context}: fills {fill}"
                );
                let modes = pond.modes(&snap);
                if modes.starts_with(&[MODE_MARK, MODE_DISPLACE]) {
                    // Still water is pushed alone; moving water also takes five steps.
                    assert!(modes.len() == 2 || modes.len() == 7, "{context}: {modes:?}");
                }
                worst = worst.max(snap.decorations.len());
                for pass in pond.passes(&snap).iter().filter(|p| p.mode == MODE_ADVANCE) {
                    assert!((1.0..=1.5).contains(&pass.ticks), "{context}: {pass:?}");
                }
            }
            assert_eq!(
                worst, MAX_SANDBOX_MATERIAL_PASSES,
                "{context}: the worst frame"
            );
            let ceiling = declared * 3 / 4;
            assert!(
                pond.peak_step_fuel <= ceiling,
                "{context}: step fuel {}",
                pond.peak_step_fuel
            );
            assert!(
                pond.peak_render_fuel <= ceiling,
                "{context}: render fuel {}",
                pond.peak_render_fuel
            );
        }
    }
}

#[test]
fn many_displays_windows_and_events_keep_each_display_s_water_its_own() {
    let mut probe = renderer(RenderTier::Cpu);
    let prepared = prepared_built_in(&mut probe);
    let declared = named("tidepool")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    // Eleven displays in a row, the odd ones at 150 % whose logical bounds round
    // differently frame to frame.
    let outputs: Vec<Output> = (0..11)
        .map(|i| {
            let scale = if i % 2 == 1 { 1.5 } else { 1.0 };
            let width = 2560.0 / scale;
            Output::new(
                i + 1,
                [i as f32 * 2600.0, 0.0, width, 1440.0 / scale],
                scale,
            )
        })
        .collect();
    let windows: Vec<_> = (0..64u64)
        .map(|i| {
            let x = (i % 11) as f32 * 2600.0 + 40.0 + (i / 11) as f32 * 150.0;
            window(i + 1, [x, 100.0 + (i % 5) as f32 * 120.0, 140.0, 110.0])
        })
        .collect();
    let mut pond = Pond::new(&prepared, &windows);
    let first = pond.frame(FRAME_MS, &outputs);
    for (index, snap) in first.iter().enumerate() {
        assert_clean(snap, "first frame");
        let modes = pond.modes(snap);
        if index < 8 {
            assert_eq!(modes, [MODE_INIT], "display {index} starts its water");
            assert_eq!(pond.passes(snap)[0].slot, index as u32);
        } else {
            assert!(modes.is_empty(), "display {index} shows calm water only");
        }
    }
    // Wandering fractional bounds never start a display's water over.
    let wobbly: Vec<Output> = outputs
        .iter()
        .map(|o| {
            let mut o = *o;
            o.bounds[2] += 0.67;
            o.bounds[3] -= 0.33;
            o
        })
        .collect();
    let again = pond.frame(FRAME_MS, &wobbly);
    assert!(again.iter().all(|snap| pond.modes(snap).is_empty()));

    // A flood of events and every window moving at once.
    for i in 0..300u64 {
        let _ = pond.runner.push_event(WorldEvent::PointerMoved {
            pos: [i as f32, 0.0],
            vel: [1.0, 0.0],
            timestamp_ms: pond.now_ms,
        });
    }
    let moved: Vec<_> = windows
        .iter()
        .map(|w| {
            let mut w = *w;
            w.rect[0] += 30.0;
            w
        })
        .collect();
    pond.set_windows(&moved);
    let pushed = pond.frame(FRAME_MS, &wobbly);
    for (index, snap) in pushed.iter().enumerate() {
        assert_clean(snap, "flood");
        assert_shows_water_last(&pond, snap, "flood");
        if index < 8 {
            assert_eq!(
                &pond.modes(snap)[..2],
                [MODE_MARK, MODE_DISPLACE],
                "{index}"
            );
        } else {
            assert!(pond.modes(snap).is_empty(), "{index}");
        }
    }
    // Every display's row of the data texture lists at most 24 windows, as shares of it.
    let texture = pond.runner.data_texture(0).expect("walls written");
    assert_eq!((texture.width, texture.height), (24, 8));
    for row in texture.texels.chunks(24) {
        let walls = row.iter().filter(|t| t[2] > t[0]).count();
        assert!(walls > 0 && walls <= 24);
        assert!(row.iter().flatten().all(|v| (0.0..=1.0).contains(v)));
    }

    // Each display keeps its own clock and step numbers.
    let mut numbers: BTreeMap<u32, f32> = BTreeMap::new();
    for _ in 0..20 {
        let snaps = pond.frame(FRAME_MS, &wobbly);
        for snap in &snaps[..8] {
            for pass in pond.passes(snap).iter().filter(|p| p.material == 0) {
                let last = numbers.insert(pass.slot, pass.number).unwrap_or(0.0);
                assert!(pass.number > last, "{pass:?} after {last}");
            }
        }
    }
    let ceiling = declared * 3 / 4;
    assert!(
        pond.peak_step_fuel <= ceiling,
        "step fuel {}",
        pond.peak_step_fuel
    );
    assert!(
        pond.peak_render_fuel <= ceiling,
        "render fuel {}",
        pond.peak_render_fuel
    );

    // A display left undrawn keeps its slot: a ninth display elsewhere shows calm
    // water, and the first display, drawn again, finds its own slot and starts over.
    let ninth = outputs[8];
    let mut drawn = wobbly[1..8].to_vec();
    drawn.push(ninth);
    for _ in 0..14 {
        pond.wiggle(2);
        let snaps = pond.frame(300.0, &drawn);
        for snap in &snaps[..7] {
            assert!(
                !pond.modes(snap).contains(&MODE_INIT),
                "drawn displays keep their water"
            );
        }
        assert!(
            pond.modes(&snaps[7]).is_empty(),
            "the ninth display has no slot"
        );
        assert!(pond.display_pass(&snaps[7]).calm, "and shows calm water");
    }
    let first = pond.frame(FRAME_MS, &wobbly[..1]).remove(0);
    assert_eq!(
        pond.modes(&first),
        [MODE_INIT],
        "back, the first display starts over"
    );
    assert_eq!(pond.slot_of(&first), Some(0), "in its own slot");

    // A long pause in the middle of moving water starts it over calm, never with a
    // jump of the clock.
    let display = outputs[1];
    pond.move_window(2, [2700.0, 300.0, 140.0, 110.0]);
    pond.frame(FRAME_MS, &[display]);
    let resumed = pond.frame(30_000.0, &[display]).remove(0);
    assert_eq!(pond.modes(&resumed), [MODE_INIT], "restarted after the gap");
}

#[test]
fn accessibility_holds_the_water_calm_and_it_resumes_without_a_jump() {
    let mut probe = renderer(RenderTier::Cpu);
    let prepared = prepared_built_in(&mut probe);
    let display = Output::new(1, [0.0, 0.0, 1280.0, 720.0], 1.0);
    let mut pond = Pond::new(&prepared, &[window(4, [300.0, 200.0, 400.0, 300.0])]);
    pond.frame(FRAME_MS, &[display]);
    pond.move_window(4, [340.0, 220.0, 400.0, 300.0]);
    pond.frame(FRAME_MS, &[display]);
    assert_eq!(pond.wake(), WorldWakeState::Immediate);

    // Reduce motion: the water is shown calm, takes no steps and the world sleeps.
    let still = AccessibilityOverrides {
        reduce_motion: true,
        ..NORMAL
    };
    pond.set_policy(still, SandboxPlanePolicy::Normal);
    let held = pond.frame(FRAME_MS, &[display]).remove(0);
    assert_clean(&held, "reduce motion");
    assert!(pond.modes(&held).is_empty(), "no steps under Reduce motion");
    assert_eq!(pond.passes(&held).len(), 1);
    assert_eq!(pond.passes(&held)[0].fraction, 0.0);
    assert_eq!(pond.wake(), WorldWakeState::Idle);
    pond.move_window(4, [500.0, 260.0, 400.0, 300.0]);
    let moved = pond.frame(FRAME_MS, &[display]).remove(0);
    assert!(
        pond.modes(&moved).is_empty(),
        "a move under Reduce motion steps nothing"
    );
    assert_eq!(pond.wake(), WorldWakeState::Idle);
    let steps = pond.runner.call_counts().steps;
    pond.tick(30_000.0);
    assert_eq!(pond.runner.call_counts().steps, steps, "no wakeups");

    // Motion back: calm water where the windows stand, no burst of old waves.
    pond.set_policy(NORMAL, SandboxPlanePolicy::Normal);
    let back = pond.frame(FRAME_MS, &[display]).remove(0);
    assert_eq!(pond.modes(&back), [MODE_INIT]);
    assert_eq!(pond.wake(), WorldWakeState::Idle);

    // High contrast and screen effects off draw nothing and resume calm.
    for (label, overrides) in [
        (
            "high contrast",
            AccessibilityOverrides {
                high_contrast: true,
                ..NORMAL
            },
        ),
        (
            "screen effects off",
            AccessibilityOverrides {
                screen_effects_off: true,
                ..NORMAL
            },
        ),
    ] {
        pond.move_window(4, [300.0, 200.0, 400.0, 300.0]);
        pond.frame(FRAME_MS, &[display]);
        pond.set_policy(overrides, SandboxPlanePolicy::Normal);
        pond.tick(FRAME_MS);
        pond.runner
            .request_output_render(display.id, display.request());
        pond.runner.wait_idle();
        let shown = pond.runner.latest_snapshot(display.id);
        assert!(
            shown.is_none_or(|snap| snap.decorations.is_empty()),
            "{label}: nothing drawn"
        );
        pond.move_window(4, [420.0, 240.0, 400.0, 300.0]);
        pond.tick(5_000.0);
        pond.set_policy(NORMAL, SandboxPlanePolicy::Normal);
        let resumed = pond.frame(FRAME_MS, &[display]).remove(0);
        let modes = pond.modes(&resumed);
        assert_eq!(modes, [MODE_INIT], "{label}: resumes calm");
        let settled = pond.frame(FRAME_MS, &[display]).remove(0);
        assert!(pond.modes(&settled).is_empty(), "{label}");
        assert_eq!(pond.wake(), WorldWakeState::Idle, "{label}");
    }

    // The lock screen's exclusive plane silences the water; unlocked it carries on.
    pond.move_window(4, [300.0, 200.0, 400.0, 300.0]);
    pond.frame(FRAME_MS, &[display]);
    pond.set_policy(NORMAL, SandboxPlanePolicy::ExclusiveLock);
    pond.tick(FRAME_MS);
    pond.runner
        .request_output_render(display.id, display.request());
    pond.runner.wait_idle();
    if let Some(snap) = pond.runner.latest_snapshot(display.id) {
        assert!(snap.decorations.is_empty() || snap.stats.suppressed_by_exclusive_plane);
    }
    pond.set_policy(NORMAL, SandboxPlanePolicy::Normal);
    let unlocked = pond.frame(5_000.0, &[display]).remove(0);
    assert_clean(&unlocked, "unlocked");
    let modes = pond.modes(&unlocked);
    assert!(
        modes == [MODE_INIT] || modes.iter().filter(|m| **m == MODE_ADVANCE).count() <= 7,
        "{modes:?}"
    );
    for pass in pond.passes(&unlocked) {
        assert!(pass.ticks <= 1.5, "{pass:?}");
    }
}

/// `count` displays side by side, each 1280 x 720 device pixels at `scale`, numbered from
/// `first_id`.
fn row_of_displays(count: u32, first_id: u32, scale: f32) -> Vec<Output> {
    (0..count)
        .map(|i| {
            Output::new(
                first_id + i,
                [i as f32 * 1400.0, 0.0, 1280.0 / scale, 720.0 / scale],
                scale,
            )
        })
        .collect()
}

/// The windows data texture slot 0 holds in row `slot`.
fn row(pond: &Pond, slot: u32) -> Vec<[f32; 4]> {
    let texture = pond.runner.data_texture(0).expect("walls written");
    let start = slot as usize * texture.width as usize;
    texture.texels[start..start + texture.width as usize].to_vec()
}

#[test]
fn an_undrawn_display_stops_asking_for_frames_and_starts_over_calm_when_drawn_again() {
    let mut probe = renderer(RenderTier::Cpu);
    let prepared = prepared_built_in(&mut probe);
    let [one, two] = [
        Output::new(1, [0.0, 0.0, 1280.0, 720.0], 1.0),
        Output::new(2, [1280.0, 0.0, 1280.0, 720.0], 1.0),
    ];
    let mut pond = Pond::new(&prepared, &[window(7, [1500.0, 200.0, 300.0, 200.0])]);
    pond.frame(FRAME_MS, &[one, two]);
    pond.move_window(7, [1540.0, 220.0, 300.0, 200.0]);
    let moving = pond.frame(FRAME_MS, &[one, two]);
    assert_eq!(&pond.modes(&moving[1])[..2], [MODE_MARK, MODE_DISPLACE]);
    assert_eq!(pond.wake(), WorldWakeState::Immediate);

    // The second display is unplugged while its water moves: within about a second
    // the world stops asking for frames.
    let mut idle_after = None;
    for frame in 0..200 {
        pond.frame(FRAME_MS, &[one]);
        if pond.wake() == WorldWakeState::Idle {
            idle_after = Some(frame);
            break;
        }
    }
    let idle_after = idle_after.expect("the world sleeps without the unplugged display");
    assert!(idle_after <= 70, "asleep after {idle_after} frames");
    let steps = pond.runner.call_counts().steps;
    pond.tick(60_000.0);
    assert_eq!(pond.runner.call_counts().steps, steps, "no wakeups");

    // A window moving where the undrawn display was wakes the world once only.
    pond.move_window(7, [1700.0, 260.0, 300.0, 200.0]);
    pond.frame(FRAME_MS, &[one]);
    assert_eq!(pond.wake(), WorldWakeState::Idle, "nothing to draw for it");

    // Drawn again, the display starts over calm in its own slot.
    let back = pond.frame(FRAME_MS, &[one, two]);
    assert_eq!(pond.modes(&back[1]), [MODE_INIT]);
    assert_eq!(pond.slot_of(&back[1]), Some(1));
    assert_eq!(
        pond.wake(),
        WorldWakeState::Idle,
        "calm water asks for nothing"
    );
}

#[test]
fn a_display_that_changes_place_or_takes_another_s_slot_keeps_no_windows_of_before() {
    let mut probe = renderer(RenderTier::Cpu);
    let prepared = prepared_built_in(&mut probe);
    let main = Output::new(1, [0.0, 0.0, 1280.0, 720.0], 1.0);
    let mirror = Output::new(2, [0.0, 0.0, 1280.0, 720.0], 1.0);
    let corner = window(3, [3010.0, 10.0, 100.0, 100.0]);
    let side = Output::new(3, [3000.0, 0.0, 1000.0, 800.0], 1.0);
    let windows = [window(1, [100.0, 100.0, 400.0, 300.0]), corner];
    // Five more displays far away hold the remaining slots throughout.
    let far: Vec<Output> = (0..5)
        .map(|i| {
            Output::new(
                10 + i,
                [10_000.0 + i as f32 * 1400.0, 0.0, 1280.0, 720.0],
                1.0,
            )
        })
        .collect();
    let with_far = |shown: &[Output]| [shown, &far[..]].concat();
    let mut pond = Pond::new(&prepared, &windows);
    let first = pond.frame(FRAME_MS, &with_far(&[main, mirror, side]));
    let slots: Vec<_> = first
        .iter()
        .map(|snap| pond.slot_of(snap).unwrap())
        .collect();
    assert_eq!(
        slots,
        [0, 1, 2, 3, 4, 5, 6, 7],
        "mirrored displays keep slots of their own"
    );
    assert!(
        row(&pond, 1).iter().any(|wall| wall[2] > wall[0]),
        "the mirror sees the window"
    );

    // Unmirrored onto empty desktop: its row holds nothing of before.
    let unmirrored = Output::new(2, [1400.0, 0.0, 1280.0, 720.0], 1.0);
    let moved = pond.frame(FRAME_MS, &with_far(&[main, unmirrored, side]));
    assert_eq!(pond.modes(&moved[1]), [MODE_INIT]);
    assert!(
        row(&pond, 1).iter().all(|wall| *wall == [0.0; 4]),
        "{:?}",
        row(&pond, 1)
    );

    // The side display goes away; one overlapping its place, with no window on it,
    // takes its slot once it has gone undrawn, and finds an empty row.
    for _ in 0..10 {
        pond.wiggle(1);
        pond.frame(200.0, &with_far(&[main, unmirrored]));
    }
    let shifted = Output::new(4, [3500.0, 0.0, 1000.0, 800.0], 1.0);
    let taken = pond.frame(FRAME_MS, &with_far(&[main, unmirrored, shifted]));
    assert_eq!(pond.modes(&taken[2]), [MODE_INIT]);
    assert_eq!(pond.slot_of(&taken[2]), Some(2));
    assert!(
        row(&pond, 2).iter().all(|wall| *wall == [0.0; 4]),
        "{:?}",
        row(&pond, 2)
    );
}

#[test]
fn displays_keep_their_slots_while_idle_and_a_replugged_screen_takes_its_own_back() {
    let mut probe = renderer(RenderTier::Cpu);
    let prepared = prepared_built_in(&mut probe);
    let mut outputs = row_of_displays(8, 1, 1.0);
    outputs[2].scale = 1.5;
    outputs[2].bounds[2] = 2560.0 / 1.5;
    outputs[2].bounds[3] = 1440.0 / 1.5;
    let windows: Vec<_> = (0..8u64)
        .map(|i| window(i + 1, [i as f32 * 1400.0 + 200.0, 200.0, 300.0, 200.0]))
        .collect();
    let mut pond = Pond::new(&prepared, &windows);
    let first = pond.frame(FRAME_MS, &outputs);
    let slot_of: BTreeMap<u32, u32> = outputs
        .iter()
        .zip(&first)
        .map(|(o, snap)| (o.id, pond.slot_of(snap).expect("a slot each")))
        .collect();

    // The first display rests unredrawn for two seconds while the second ripples and
    // a ninth display appears elsewhere: the ninth shows calm water, the first keeps
    // its slot.
    let ninth = Output::new(9, [8.0 * 1400.0, 0.0, 1280.0, 720.0], 1.0);
    let mut others = outputs[1..].to_vec();
    others.push(ninth);
    for _ in 0..10 {
        pond.wiggle(2);
        let snaps = pond.frame(250.0, &others);
        assert!(pond.modes(snaps.last().unwrap()).is_empty());
    }
    // A window moving on the first display pushes its water in its own slot.
    pond.move_window(1, [260.0, 220.0, 300.0, 200.0]);
    let first_back = pond.frame(FRAME_MS, &outputs[..1]).remove(0);
    assert_eq!(pond.modes(&first_back)[..2], [MODE_MARK, MODE_DISPLACE]);
    assert_eq!(pond.slot_of(&first_back), Some(slot_of[&1]));

    // The third display, at 150 %, is plugged in again under another number with
    // bounds rounding half a pixel apart: it takes back its own slot.
    let mut without_third = outputs.clone();
    without_third.remove(2);
    for _ in 0..10 {
        pond.wiggle(2);
        pond.frame(200.0, &without_third);
    }
    let mut replugged = outputs[2];
    replugged.id = 23;
    replugged.bounds[0] += 0.5;
    replugged.bounds[2] -= 0.67;
    let again = pond.frame(FRAME_MS, &[outputs[0], replugged]);
    assert_eq!(pond.modes(&again[1]), [MODE_INIT]);
    assert_eq!(pond.slot_of(&again[1]), Some(slot_of[&3]));

    // Thirty-two screens plugged in one after another at places overlapping the one
    // before each take the slot it gave up.
    let mut roaming = outputs[7];
    for plug in 0..32u32 {
        let mut drawn = outputs[..7].to_vec();
        drawn[2] = replugged;
        for _ in 0..10 {
            pond.wiggle(1);
            pond.frame(200.0, &drawn);
        }
        let mut next = roaming;
        next.id = 100 + plug;
        next.bounds[0] += 150.0;
        next.bounds[1] += if plug % 2 == 0 { 40.0 } else { -40.0 };
        drawn.push(next);
        let snaps = pond.frame(FRAME_MS, &drawn);
        let last = snaps.last().unwrap();
        assert_eq!(pond.modes(last), [MODE_INIT], "plug {plug}");
        assert_eq!(pond.slot_of(last), Some(slot_of[&8]), "plug {plug}");
        roaming = next;
    }

    // Eleven displays drawn in a turning order, one of them changing size: the eight
    // with slots keep them, the others always show calm water.
    let mut pond = Pond::new(&prepared, &windows);
    let mut eleven = row_of_displays(11, 1, 1.0);
    let mut slots: BTreeMap<u32, Option<u32>> = BTreeMap::new();
    for frame in 0..30usize {
        pond.wiggle(1);
        eleven[8].bounds[2] = 1280.0 - 40.0 * (frame % 3) as f32;
        let mut order = eleven.clone();
        order.rotate_left(frame % 11);
        let snaps = pond.frame(FRAME_MS, &order);
        for (output, snap) in order.iter().zip(&snaps) {
            assert_clean(snap, "turning order");
            let slot = pond.slot_of(snap);
            let known = *slots.entry(output.id).or_insert(slot);
            if known.is_some() {
                assert!(
                    slot.is_none() || slot == known,
                    "display {} moved slot",
                    output.id
                );
            } else {
                assert_eq!(slot, None, "display {} took a slot", output.id);
                assert!(pond.display_pass(snap).calm);
            }
        }
    }
    assert_eq!(slots.values().filter(|slot| slot.is_some()).count(), 8);
}

/// One frame of the step and display materials, drawn by hand as the module would.
fn hand_frame(
    screen: &mut Screen,
    parts: &Parts,
    walls: ResourceId,
    steps: &[[f32; 4]],
) -> crate::RenderedFrame {
    let bounds = RectF::new(0.0, 0.0, screen.size[0] as f32, screen.size[1] as f32);
    let mut tree = SceneTree::new(SceneId(0x6861_6e64));
    let mut children = Vec::new();
    let mut id = 10;
    let mut pass = |params: [f32; 4], material: usize, tree: &mut SceneTree| {
        let mut uniforms = parts.uniforms[material];
        uniforms[..4].copy_from_slice(&params);
        let stepping = material == 0;
        let mut inputs = vec![MaterialInput::PingPong(1)];
        if stepping {
            inputs.push(MaterialInput::Resource(walls));
        }
        id += 1;
        tree.upsert_node(SceneNode::new(
            NodeId(id),
            NodeKind::MaterialPass {
                bounds,
                shader_id: parts.shaders[material],
                uniforms,
                inputs,
                ping_pong_id: stepping.then_some(1),
                quality_cost: 1,
            },
        ))
        .unwrap();
        NodeId(id)
    };
    for step in steps {
        children.push(pass(*step, 0, &mut tree));
    }
    children.push(pass([0.0; 4], 1, &mut tree));
    tree.upsert_node(SceneNode::new(
        NodeId(1),
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children,
        },
    ))
    .unwrap();
    tree.set_root(Some(NodeId(1))).unwrap();
    screen
        .renderer
        .render_scene(&tree, &FrameEvalContext::default(), screen.size)
        .unwrap()
}

#[test]
fn a_basin_always_takes_a_start_and_step_numbers_carry_on_across_the_modulus() {
    let size = [240u32, 135u32];
    let walls = ResourceId(0x7464_0001);
    let one_wall = |x: f32| {
        let mut texels = vec![[0.0f32; 4]; 24 * 8];
        texels[0] = [x, 0.3, x + 0.25, 0.7];
        texels
    };
    let step = |number: f32, mode: u32| [number, 1.0, 1.0 / 120.0, mode as f32];
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let (mut screen, parts) = Screen::new(tier, size);
        let walls_at = |screen: &mut Screen, x: f32| {
            screen
                .renderer
                .register_data_texture(walls, 24, 8, &one_wall(x))
                .unwrap();
        };
        walls_at(&mut screen, 0.2);
        let calm = hand_frame(&mut screen, &parts, walls, &[step(1000.0, MODE_INIT)]);
        // Steps numbered before the basin's last are pictures drawn again: nothing moves.
        walls_at(&mut screen, 0.35);
        let older = hand_frame(
            &mut screen,
            &parts,
            walls,
            &[step(5.0, MODE_MARK), step(6.0, MODE_DISPLACE)],
        );
        assert_eq!(changed(&calm, &older, [0, 0, 240, 135]), 0, "{tier:?}");
        // A start under a lower number is taken, after a display took another slot.
        walls_at(&mut screen, 0.2);
        hand_frame(&mut screen, &parts, walls, &[step(7.0, MODE_INIT)]);
        walls_at(&mut screen, 0.35);
        let pushed = hand_frame(
            &mut screen,
            &parts,
            walls,
            &[step(8.0, MODE_MARK), step(9.0, MODE_DISPLACE)],
        );
        assert!(
            changed(&calm, &pushed, [0, 0, 240, 135]) > 50,
            "{tier:?}: pushed"
        );
        // Numbers going over the modulus are newer still.
        walls_at(&mut screen, 0.2);
        let restarted = hand_frame(&mut screen, &parts, walls, &[step(8_388_600.0, MODE_INIT)]);
        assert_eq!(
            changed(&calm, &restarted, [0, 0, 240, 135]),
            0,
            "{tier:?}: calm again"
        );
        walls_at(&mut screen, 0.35);
        let wrapped = hand_frame(
            &mut screen,
            &parts,
            walls,
            &[step(8_388_606.0, MODE_MARK), step(2.0, MODE_DISPLACE)],
        );
        assert!(
            changed(&calm, &wrapped, [0, 0, 240, 135]) > 50,
            "{tier:?}: wrapped"
        );
    }
}

#[test]
fn ripples_return_once_reduce_motion_is_off_and_slivers_stand_in_no_water() {
    let mut probe = renderer(RenderTier::Cpu);
    let prepared = prepared_built_in(&mut probe);
    let display = Output::new(1, [0.0, 0.0, 1280.0, 720.0], 1.0);
    let mut pond = Pond::new(&prepared, &[window(4, [300.0, 200.0, 400.0, 300.0])]);
    pond.frame(FRAME_MS, &[display]);
    pond.set_policy(
        AccessibilityOverrides {
            reduce_motion: true,
            ..NORMAL
        },
        SandboxPlanePolicy::Normal,
    );
    pond.frame(FRAME_MS, &[display]);
    pond.move_window(4, [340.0, 220.0, 400.0, 300.0]);
    pond.frame(FRAME_MS, &[display]);
    pond.set_policy(NORMAL, SandboxPlanePolicy::Normal);
    let back = pond.frame(FRAME_MS, &[display]).remove(0);
    assert_eq!(
        pond.modes(&back),
        [MODE_INIT],
        "calm where the windows stand"
    );
    pond.move_window(4, [400.0, 240.0, 400.0, 300.0]);
    let pushed = pond.frame(FRAME_MS, &[display]).remove(0);
    assert_eq!(pond.modes(&pushed), [MODE_MARK, MODE_DISPLACE]);
    assert_eq!(pond.wake(), WorldWakeState::Immediate, "the ripples run");
    let running = pond.frame(FRAME_MS, &[display]).remove(0);
    assert!(pond.modes(&running).contains(&MODE_ADVANCE));
    assert!(!pond.display_pass(&running).calm);

    // Windows without a finite size, or under a pixel across, stand in no water.
    let slivers = [
        window(10, [100.0, 100.0, 0.5, 300.0]),
        window(11, [100.0, 100.0, 300.0, 0.25]),
        window(12, [100.0, 100.0, f32::INFINITY, 300.0]),
        window(13, [100.0, 100.0, 300.0, f32::NAN]),
        window(14, [f32::NAN, 100.0, 300.0, 300.0]),
    ];
    let mut pond = Pond::new(&prepared, &slivers);
    pond.frame(FRAME_MS, &[display]);
    assert!(
        row(&pond, 0).iter().all(|wall| *wall == [0.0; 4]),
        "{:?}",
        row(&pond, 0)
    );
}

#[test]
fn a_display_without_water_of_its_own_shows_the_same_calm_water() {
    let size = [320u32, 180u32];
    let outputs: Vec<Output> = (0..9)
        .map(|i| Output::new(i + 1, [i as f32 * 400.0, 0.0, 320.0, 180.0], 1.0))
        .collect();
    let windows = [window(1, [40.0, 40.0, 80.0, 60.0])];
    let (mut slotted, parts) = Screen::new(RenderTier::Cpu, size);
    let (mut spare, _) = Screen::new(RenderTier::Cpu, size);
    let mut pond = Pond::of(&parts, &windows);
    let first = pond.frame(FRAME_MS, &outputs);
    assert_eq!(pond.modes(&first[0]), [MODE_INIT]);
    assert!(
        pond.modes(&first[8]).is_empty(),
        "the ninth display has no slot"
    );
    assert!(pond.display_pass(&first[8]).calm);
    let with_basin = slotted.draw(&pond, &first[0]);
    let without = spare.draw(&pond, &first[8]);
    assert_eq!(changed(&with_basin, &without, [0, 0, 320, 180]), 0);
}

#[test]
fn a_quiet_display_beside_rippling_water_ripples_at_once_when_its_window_moves() {
    let mut probe = renderer(RenderTier::Cpu);
    let prepared = prepared_built_in(&mut probe);
    let [one, two] = [
        Output::new(1, [0.0, 0.0, 1280.0, 720.0], 1.0),
        Output::new(2, [1280.0, 0.0, 1280.0, 720.0], 1.0),
    ];
    let windows = [
        window(1, [200.0, 200.0, 300.0, 200.0]),
        window(2, [1500.0, 200.0, 300.0, 200.0]),
    ];
    let mut pond = Pond::new(&prepared, &windows);
    pond.frame(FRAME_MS, &[one, two]);
    // The second display ripples for two seconds while the first, calm, is never
    // drawn again, as a display with nothing new on it is not.
    for _ in 0..120 {
        pond.wiggle(2);
        pond.frame(FRAME_MS, &[two]);
    }
    pond.move_window(1, [260.0, 230.0, 300.0, 200.0]);
    let pushed = pond.frame(FRAME_MS, &[one, two]);
    assert_eq!(pond.modes(&pushed[0])[..2], [MODE_MARK, MODE_DISPLACE]);
    assert_eq!(pond.slot_of(&pushed[0]), Some(0));
    assert_eq!(pond.wake(), WorldWakeState::Immediate);
    let running = pond.frame(FRAME_MS, &[one, two]).remove(0);
    assert!(pond.modes(&running).contains(&MODE_ADVANCE));

    // Alone and calm too, a quiet display's next move still sets it rippling.
    let mut pond = Pond::new(&prepared, &windows);
    pond.frame(FRAME_MS, &[one, two]);
    pond.tick(30_000.0);
    pond.move_window(1, [300.0, 250.0, 300.0, 200.0]);
    let later = pond.frame(FRAME_MS, &[one]).remove(0);
    assert_eq!(pond.modes(&later), [MODE_MARK, MODE_DISPLACE]);
}

#[test]
fn a_mirror_of_an_idle_display_takes_a_free_slot_and_replugs_never_run_out() {
    let mut probe = renderer(RenderTier::Cpu);
    let prepared = prepared_built_in(&mut probe);
    let [one, two] = [
        Output::new(1, [0.0, 0.0, 1280.0, 720.0], 1.0),
        Output::new(2, [1280.0, 0.0, 1280.0, 720.0], 1.0),
    ];
    let windows = [
        window(1, [200.0, 200.0, 300.0, 200.0]),
        window(2, [1500.0, 200.0, 300.0, 200.0]),
    ];
    let mut pond = Pond::new(&prepared, &windows);
    pond.frame(FRAME_MS, &[one, two]);
    for _ in 0..10 {
        pond.wiggle(2);
        pond.frame(200.0, &[two]);
    }
    // Mirrored onto a third output, the idle first display keeps its slot.
    let mirror = Output::new(3, one.bounds, 1.0);
    let mirrored = pond.frame(FRAME_MS, &[two, mirror]);
    assert_eq!(pond.modes(&mirrored[1]), [MODE_INIT]);
    assert_eq!(pond.slot_of(&mirrored[1]), Some(2));
    pond.move_window(1, [240.0, 220.0, 300.0, 200.0]);
    let both = pond.frame(FRAME_MS, &[one, two, mirror]);
    assert_eq!(pond.modes(&both[0])[..2], [MODE_MARK, MODE_DISPLACE]);
    assert_eq!(pond.slot_of(&both[0]), Some(0));
    assert_eq!(pond.modes(&both[2])[..2], [MODE_MARK, MODE_DISPLACE]);
    assert_eq!(pond.slot_of(&both[2]), Some(2));

    // The second display plugged in again thirty-two times under new numbers takes
    // the free slots, then each time the slot of the one before.
    let mut current = two;
    for plug in 0..32u32 {
        for _ in 0..10 {
            pond.wiggle(1);
            pond.frame(200.0, &[one, mirror]);
        }
        let mut next = current;
        next.id = 200 + plug;
        let snaps = pond.frame(FRAME_MS, &[one, mirror, next]);
        assert_eq!(pond.modes(&snaps[2]), [MODE_INIT], "plug {plug}");
        let slot = pond.slot_of(&snaps[2]).expect("a slot");
        assert!(slot != 0 && slot != 2, "plug {plug} took slot {slot}");
        current = next;
    }
}

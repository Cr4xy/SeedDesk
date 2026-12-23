//! Deterministic tests for preparing Theme Bundles 2.0 and switching them
//! on one vblank.

use std::path::PathBuf;

use seeddesk_appearance::appearance::theme::bundle::WASM_PAGE_BYTES;
use seeddesk_appearance::appearance::theme::Color;
use seeddesk_scene::{NodeKind, ShaderId};

use super::shipped_bundles::bundle_source;
use super::*;
use crate::engine::SceneRenderer;
use crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL;
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    measured_quality_cost, DecorationLayer, HostProtectedZones, SandboxFrameInput, SandboxMaterial,
    SandboxPlanePolicy, SandboxStatus, SANDBOX_FRAME_FILL_OUTPUTS,
};
use crate::test_support::cpu_default as cpu_renderer;
use crate::test_support::wasm::{
    call_emit_material_pass_const, call_emit_sdf_box_const, import_emit_material_pass,
    import_emit_sdf_box, op_drop, WasmBuilder,
};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::BuiltinEffect;

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig {
        worker_threads: 1,
        ..ShaderCompileWorkerConfig::default()
    })
    .unwrap()
}

/// A PNG's signature and IHDR chunk announcing `width`×`height`: all the
/// header-only validator reads.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    png.extend_from_slice(&[0, 0, 0, 0]);
    png
}

const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path d="M0 0 L10 0 L10 10 Z"/></svg>"#;

fn material_wgsl() -> String {
    format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let prev = load_input0(v.position.xy);
    return clamp(prev + mp.params[0], vec4<f32>(0.0), vec4<f32>(1.0));
}}
"
    )
}

/// A theme module whose `tick` draws one 20×20 box at x = 40·i on each of
/// `layers` (`DecorationLayer` numbers) through `emit_sdf_box`.
fn decoration_module(layers: &[i32]) -> Vec<u8> {
    let mut b = WasmBuilder::default();
    let fn_sdf = import_emit_sdf_box(&mut b);
    let mut body = Vec::new();
    for (index, &layer) in layers.iter().enumerate() {
        call_emit_sdf_box_const(
            fn_sdf,
            0,
            40.0 * index as f32,
            0.0,
            20.0,
            20.0,
            2.0,
            [1.0, 0.5, 0.0, 1.0],
            layer,
            &mut body,
        );
        op_drop(&mut body);
    }
    b.add_func(&[], &[], &[], body, Some("tick"));
    b.finish()
}

struct Fixture {
    theme: Theme,
    source: InMemoryAssetSource,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let mut theme = Theme::original();
        theme.name = name.to_owned();
        theme.label = format!("Bundle {name}");
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: Vec::new(),
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: seeddesk_appearance::appearance::theme::BundleFonts::default(),
        });
        Self {
            theme,
            source: InMemoryAssetSource::new(),
        }
    }

    fn bundle(&mut self) -> &mut ThemeBundleSpec {
        self.theme.bundle.as_mut().unwrap()
    }

    fn asset(&mut self, id: &str, kind: BundleAssetKind, path: &str, bytes: Vec<u8>) {
        let sha256 = bundle_file_sha256(&bytes);
        self.source.insert(path, bytes);
        self.bundle().assets.push(BundleAsset {
            id: id.to_owned(),
            kind,
            path: path.to_owned(),
            sha256,
            max_bytes: kind.max_allowed_bytes(),
        });
    }

    fn material(&mut self, id: &str, wgsl: &str) {
        let path = format!("materials/{id}.wgsl");
        self.source.insert(path.clone(), wgsl.as_bytes().to_vec());
        self.bundle().materials.push(BundleMaterial {
            id: id.to_owned(),
            role: BundleMaterialRole::ScreenPost,
            wgsl_path: path,
            sha256: bundle_file_sha256(wgsl.as_bytes()),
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
            reads_screen: true,
        });
    }

    fn wasm(&mut self, bytes: Vec<u8>, origin: WasmOriginPolicy) {
        let sha256 = bundle_file_sha256(&bytes);
        let origin = match origin {
            WasmOriginPolicy::PrecompiledWithApproval { source_url, .. } => {
                WasmOriginPolicy::PrecompiledWithApproval {
                    artifact_sha256: sha256.clone(),
                    source_url,
                }
            }
            other => other,
        };
        self.source.insert("decor.wasm", bytes);
        self.bundle().wasm = Some(BundleWasmModule {
            path: "decor.wasm".to_owned(),
            sha256,
            max_fuel_per_frame: 500_000,
            max_memory_bytes: 16 * WASM_PAGE_BYTES,
            origin,
            uses_pointer: false,
            deforms_windows: false,
            chrome_slots: Vec::new(),
            links_controls: false,
            allowed_layers: vec![
                WasmDecorationLayer::Background,
                WasmDecorationLayer::AmbientForeground,
            ],
        });
    }

    /// The full bundle: a PNG texture, an SVG, a material and a module
    /// drawing a background box and an ambient foreground box.
    fn complete(name: &str) -> Self {
        let mut fixture = Self::new(name);
        fixture.asset(
            "grain",
            BundleAssetKind::Texture,
            "textures/grain.png",
            png_header(64, 64),
        );
        fixture.asset(
            "crest",
            BundleAssetKind::Svg,
            "pictures/crest.svg",
            SVG.as_bytes().to_vec(),
        );
        fixture.material("glow", &material_wgsl());
        fixture.wasm(decoration_module(&[0, 2]), WasmOriginPolicy::BuiltIn);
        fixture
    }

    fn prepare(&self, trust: WasmTrustContext) -> anyhow::Result<PreparedThemeBundle> {
        let mut renderer = cpu_renderer();
        self.prepare_on(trust, &mut renderer)
    }

    fn prepare_on(
        &self,
        trust: WasmTrustContext,
        renderer: &mut SceneRenderer,
    ) -> anyhow::Result<PreparedThemeBundle> {
        ThemeBundleLoader::prepare(self.theme.clone(), trust, &self.source, &worker(), renderer)
    }
}

/// A bundle stepping simulation 1 in half floats at a quarter size, and showing it on the
/// desktop's background with uniforms of its own.
fn simulating(name: &str) -> Fixture {
    let mut fixture = Fixture::new(name);
    fixture.material("field", &material_wgsl());
    fixture.material("shown", &material_wgsl());
    let materials = &mut fixture.bundle().materials;
    materials[0].role = BundleMaterialRole::PingPongSim;
    materials[0].reads_screen = false;
    materials[0].ping_pong_id = Some(1);
    materials[0].ping_pong_format = Some(BundlePingPongFormat::Rgba16f);
    materials[0].ping_pong_scale = Some(0.25);
    materials[1].role = BundleMaterialRole::LivingBackground;
    materials[1].reads_screen = false;
    materials[1].read_ping_pong_id = Some(1);
    materials[1].uniforms[5] = 0.75;
    fixture.wasm(decoration_module(&[0]), WasmOriginPolicy::BuiltIn);
    fixture
}

/// A module finds each material where its bundle's manifest declares it, also when materials
/// before it were withheld for want of a permission.
#[test]
fn a_module_finds_materials_at_their_declared_places_around_withheld_ones() {
    let fixture = simulating("tide-withheld");
    let places = |withheld: &[usize]| -> Vec<usize> {
        let prepared = ThemeBundleLoader::prepare_withholding(
            fixture.theme.clone(),
            withheld,
            WasmTrustContext::BuiltInTheme,
            &fixture.source,
            &worker(),
            &mut cpu_renderer(),
        )
        .unwrap();
        let config = prepared.module.as_ref().unwrap().config();
        config
            .allowed_materials
            .iter()
            .map(|m| m.declared_index)
            .collect()
    };
    assert_eq!(places(&[]), [0, 1]);
    assert_eq!(places(&[0]), [1, 2]);
    assert_eq!(places(&[1, 3]), [0, 2]);
}

/// A screen post reading a simulation of its bundle finds it in `input0` without asking to read
/// the screen; one sampling `input0` with neither is still refused.
#[test]
fn a_screen_post_reads_its_simulation_without_reading_the_screen() {
    let with_post = |reads: Option<u64>| {
        let mut fixture = simulating("tide-post");
        fixture.material("post", &material_wgsl());
        let post = fixture.bundle().materials.last_mut().unwrap();
        post.reads_screen = false;
        post.read_ping_pong_id = reads;
        fixture.prepare(WasmTrustContext::BuiltInTheme)
    };
    let prepared = with_post(Some(1)).unwrap();
    let post = prepared.materials.last().unwrap();
    assert_eq!(post.role, BundleMaterialRole::ScreenPost);
    assert_eq!(post.read_ping_pong_id, Some(1));
    assert!(refusal(with_post(None)).contains("samples input0 without declaring"));
}

#[test]
fn a_theme_s_simulations_take_its_format_and_scale_and_start_over_on_every_switch() {
    use crate::pass3d::PingPongFormat;
    use crate::test_support::scene_of;
    use seeddesk_scene::{FrameEvalContext, MaterialInput, NodeId, RectF, SceneNode};

    let mut renderer = cpu_renderer();
    let prepare = |name: &str| {
        simulating(name)
            .prepare(WasmTrustContext::BuiltInTheme)
            .unwrap()
    };
    let a = prepare("tide-a");
    let field = &a.materials[0];
    assert_eq!(
        (field.ping_pong_format, field.ping_pong_scale),
        (PingPongFormat::Rgba16f, 0.25)
    );
    let shown = &a.materials[1];
    assert_eq!(shown.read_ping_pong_id, Some(1));
    assert_eq!(shown.uniforms[5], 0.75);
    assert_eq!(
        (shown.ping_pong_format, shown.ping_pong_scale),
        (PingPongFormat::Rgba8, 1.0)
    );
    // The module may draw the materials as the bundle lists them, with their uniforms.
    let allowed = &a.module.as_ref().unwrap().config().allowed_materials;
    let listed: Vec<_> = allowed
        .iter()
        .map(|m| {
            (
                m.shader_id,
                m.ping_pong_id,
                m.read_ping_pong_id,
                m.default_uniforms[5],
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            (field.shader_id, Some(1), None, 0.0),
            (shown.shader_id, None, Some(1), 0.75)
        ]
    );
    let step = field.shader_id;

    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(a);
    switcher
        .commit_on_vblank(&mut renderer, 1)
        .unwrap()
        .unwrap();
    assert_eq!(renderer.ping_pong_format(1), PingPongFormat::Rgba16f);
    assert_eq!(renderer.ping_pong_scale(1), 0.25);
    let stepping = |renderer: &mut SceneRenderer, shader| {
        let pass = SceneNode::new(
            NodeId(2),
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 32.0, 32.0),
                shader_id: shader,
                uniforms: [0.0; 16],
                inputs: vec![MaterialInput::PingPong(1)],
                ping_pong_id: Some(1),
                quality_cost: 1,
            },
        );
        let tree = scene_of(71, 1, vec![pass]);
        renderer
            .render_scene(&tree, &FrameEvalContext::default(), [32, 32])
            .unwrap();
    };
    stepping(&mut renderer, step);
    assert_eq!(renderer.ping_pong_iterations(1), Some(1));

    // The same theme under another name holds its simulation alike, and starts it over.
    let renamed = prepare("tide-renamed");
    let renamed_step = renamed.materials[0].shader_id;
    assert_ne!(renamed_step, step);
    switcher.stage(renamed);
    switcher
        .commit_on_vblank(&mut renderer, 2)
        .unwrap()
        .unwrap();
    assert_eq!(renderer.ping_pong_format(1), PingPongFormat::Rgba16f);
    assert_eq!(renderer.ping_pong_scale(1), 0.25);
    assert_eq!(
        renderer.ping_pong_iterations(1),
        None,
        "nothing carried over"
    );
    stepping(&mut renderer, renamed_step);
    assert_eq!(renderer.ping_pong_iterations(1), Some(1));

    // A theme without simulations leaves none in a format or size of the one before.
    switcher.stage(
        Fixture::complete("plain")
            .prepare(WasmTrustContext::BuiltInTheme)
            .unwrap(),
    );
    switcher
        .commit_on_vblank(&mut renderer, 3)
        .unwrap()
        .unwrap();
    assert_eq!(renderer.ping_pong_format(1), PingPongFormat::Rgba8);
    assert_eq!(renderer.ping_pong_scale(1), 1.0);
    assert_eq!(renderer.ping_pong_iterations(1), None);

    // Nor does clearing one.
    switcher.stage(prepare("tide-a"));
    switcher
        .commit_on_vblank(&mut renderer, 4)
        .unwrap()
        .unwrap();
    stepping(&mut renderer, step);
    assert_eq!(renderer.ping_pong_iterations(1), Some(1));
    switcher.clear_active(&mut renderer);
    assert_eq!(renderer.ping_pong_format(1), PingPongFormat::Rgba8);
    assert_eq!(renderer.ping_pong_scale(1), 1.0);
    assert_eq!(renderer.ping_pong_iterations(1), None);
}

fn refusal(result: anyhow::Result<PreparedThemeBundle>) -> String {
    format!("{:#}", result.expect_err("the bundle should be refused"))
}

fn approved_external(fixture: &Fixture) -> WasmTrustContext {
    let module = fixture
        .theme
        .bundle
        .as_ref()
        .and_then(|bundle| ModuleDigest::parse(&bundle.wasm.as_ref()?.sha256));
    WasmTrustContext::ExternalRepository {
        approved_module: module,
        sighted: false,
    }
}

fn hermetic() -> WasmOriginPolicy {
    WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "src/Cargo.toml".to_owned(),
        toolchain_pin: "1.95.0".to_owned(),
        source_sha256: "0".repeat(64),
    }
}

fn live(theme: PreparedThemeBundle, renderer: &mut SceneRenderer) -> AtomicThemeSwitcher {
    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(theme);
    switcher.commit_on_vblank(renderer, 1).unwrap().unwrap();
    switcher
}

fn frame(
    accessibility: AccessibilityOverrides,
    plane_policy: SandboxPlanePolicy,
) -> SandboxFrameInput {
    SandboxFrameInput {
        accessibility,
        plane_policy,
        ..SandboxFrameInput::default()
    }
}

#[test]
fn bundle_ids_are_deterministic_namespaced_and_apart_from_built_in_effects() {
    let shader = derive_bundle_shader_id("aurora", "glow");
    assert_eq!(shader, derive_bundle_shader_id("aurora", "glow"));
    assert_ne!(shader, derive_bundle_shader_id("aurora", "glow2"));
    assert_ne!(shader, derive_bundle_shader_id("borealis", "glow"));
    assert_eq!(shader.0 >> 48, BUNDLE_SHADER_ID_TAG);
    assert!(BuiltinEffect::from_shader_id(shader).is_none());
    // A theme module passes ids as non-negative i64s.
    assert!(i64::try_from(shader.0).is_ok());

    let resource = derive_bundle_resource_id("aurora", "glow");
    assert_eq!(resource, derive_bundle_resource_id("aurora", "glow"));
    assert_eq!(resource.0 >> 48, BUNDLE_RESOURCE_ID_TAG);
    assert_ne!(resource.0, shader.0);
    assert!(i64::try_from(resource.0).is_ok());
    for effect in BuiltinEffect::ALL {
        assert_ne!(effect.shader_id().0 >> 48, BUNDLE_SHADER_ID_TAG);
    }
}

#[test]
fn a_complete_bundle_prepares_off_thread_stages_quietly_and_goes_live_on_one_vblank() {
    fn assert_send<T: Send>() {}
    assert_send::<PreparedThemeBundle>();

    let fixture = Fixture::complete("aurora");
    let mut probe = cpu_renderer();
    let before = probe.accessibility();
    let prepared = fixture
        .prepare_on(WasmTrustContext::BuiltInTheme, &mut probe)
        .unwrap();
    // Measuring readability leaves the probe renderer as it was.
    assert_eq!(probe.accessibility(), before);
    assert!(probe.material_shaders().is_empty());

    assert!(prepared.readability_normal.reads());
    assert!(prepared.readability_high_contrast.reads());
    assert!(!prepared.readability_normal.high_contrast);
    assert!(prepared.readability_high_contrast.high_contrast);
    assert_eq!(prepared.assets.len(), 2);
    assert_eq!(
        prepared.total_asset_bytes,
        (png_header(64, 64).len() + SVG.len()) as u64
    );
    let glow = derive_bundle_shader_id("aurora", "glow");
    assert_eq!(prepared.materials.len(), 1);
    assert_eq!(prepared.materials[0].shader_id, glow);
    assert_eq!(prepared.materials[0].compiled().spirv[0], 0x0723_0203);
    let sandbox = prepared.module.as_ref().unwrap();
    assert_eq!(
        sandbox.instantiate().unwrap().status(),
        &SandboxStatus::Ready
    );
    assert_eq!(
        sandbox.config().allowed_materials,
        vec![SandboxMaterial {
            shader_id: glow,
            declared_index: 0,
            ping_pong_id: prepared.materials[0].ping_pong_id,
            read_ping_pong_id: None,
            default_uniforms: [0.0; 16],
            living_background: false,
            kept_under_reduce_motion: false,
            ping_pong_scale: 1.0,
            ping_pong_format: crate::pass3d::PingPongFormat::Rgba8,
            quality_cost: prepared.materials[0].quality_cost,
            measured_cost: prepared.materials[0].compiled().cost,
        }]
    );
    assert_eq!(
        sandbox.config().allowed_resource_ids,
        vec![
            derive_bundle_resource_id("aurora", "grain"),
            derive_bundle_resource_id("aurora", "crest"),
        ]
    );

    let mut renderer = cpu_renderer();
    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(prepared);
    assert!(switcher.has_staged());
    assert_eq!(switcher.active_theme_name(), None);
    assert_eq!(switcher.active_generation(), 0);
    assert!(!renderer.material_shaders().contains(glow));
    assert!(!switcher.has_active_module());

    let receipt = switcher
        .commit_on_vblank(&mut renderer, 7)
        .unwrap()
        .unwrap();
    assert_eq!(
        receipt,
        ThemeSwitchReceipt {
            theme_name: "aurora".to_owned(),
            generation: 1,
            vblank_seq: 7,
            materials_installed: 1,
            // The SVG picture, drawn when the bundle was prepared.
            assets_installed: 1,
            has_sandbox: true,
        }
    );
    assert!(!switcher.has_staged());
    assert_eq!(switcher.active_theme_name(), Some("aurora"));
    assert_eq!(switcher.active_generation(), 1);
    assert_eq!(switcher.last_receipt(), Some(&receipt));
    assert!(renderer.material_shaders().contains(glow));
    assert_eq!(switcher.commit_on_vblank(&mut renderer, 8).unwrap(), None);
    assert_eq!(switcher.active_generation(), 1);

    let tick = active_instance(&switcher).tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    assert!(!tick.quarantined);
    assert_eq!(tick.decorations.len(), 2, "{:?}", tick.stats);
    assert!(tick.fuel_used > 0);
}

/// A fresh instance of the live theme's module, as the renderer starts one
/// for each output.
fn active_instance(switcher: &AtomicThemeSwitcher) -> crate::sandbox::ThemeSandbox {
    switcher
        .active_bundle()
        .and_then(|bundle| bundle.module.as_ref())
        .expect("the live theme runs a module")
        .instantiate()
        .unwrap()
}

#[test]
fn an_unbundled_theme_prepares_and_goes_live_with_nothing_to_install() {
    let mut renderer = cpu_renderer();
    let prepared = ThemeBundleLoader::prepare(
        Theme::original(),
        WasmTrustContext::BuiltInTheme,
        &InMemoryAssetSource::new(),
        &worker(),
        &mut renderer,
    )
    .unwrap();
    assert!(prepared.module.is_none());
    let switcher = live(prepared, &mut renderer);
    assert_eq!(switcher.active_theme_name(), Some("original"));
    assert!(!switcher.has_active_module());
}

#[test]
fn a_file_material_or_module_not_matching_its_named_sha256_is_refused() {
    let mut fixture = Fixture::complete("aurora");
    fixture
        .source
        .insert("textures/grain.png", png_header(65, 64));
    let found = refusal(fixture.prepare(WasmTrustContext::BuiltInTheme));
    assert!(
        found.contains("\"grain\"") && found.contains("SHA-256"),
        "{found}"
    );

    let mut fixture = Fixture::complete("aurora");
    fixture
        .source
        .insert("materials/glow.wgsl", format!("{}\n", material_wgsl()));
    let found = refusal(fixture.prepare(WasmTrustContext::BuiltInTheme));
    assert!(
        found.contains("\"glow\"") && found.contains("SHA-256"),
        "{found}"
    );

    let mut fixture = Fixture::complete("aurora");
    fixture.source.insert("decor.wasm", decoration_module(&[0]));
    let found = refusal(fixture.prepare(WasmTrustContext::BuiltInTheme));
    assert!(
        found.contains("WebAssembly") && found.contains("SHA-256"),
        "{found}"
    );
}

#[test]
fn an_untrusted_repository_is_held_to_the_strict_budgets() {
    let mut fixture = Fixture::new("bomb");
    fixture.asset(
        "huge",
        BundleAssetKind::Texture,
        "textures/huge.png",
        png_header(4096, 4096),
    );
    // A co-developed repository is held to the default budgets, where the
    // picture fits.
    fixture
        .prepare(WasmTrustContext::CoDevRepository {
            approved_commit: false,
        })
        .unwrap();
    // A repository the person added is held to the strict ones, where its
    // header alone refuses it.
    let found = refusal(fixture.prepare(approved_external(&fixture)));
    assert!(found.contains("\"huge\""), "{found}");
    assert!(found.contains("4096"), "{found}");
}

/// A material that sums three taps of its first input, each through some
/// arithmetic: within the strict policy, but several plain fills dear.
fn expensive_material_wgsl() -> String {
    format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    var acc = vec4<f32>(0.0);
    for (var i = 0; i < 3; i = i + 1) {{
        let offset = vec2<f32>(f32(i), f32(i) * 0.5);
        let tap = load_input0(v.position.xy + offset);
        acc = acc + sin(tap * mp.params[0]) * cos(tap + mp.params[1]) + tap * tap;
    }}
    return clamp(acc / 3.0, vec4<f32>(0.0), vec4<f32>(1.0));
}}
"
    )
}

/// A theme module whose `tick` draws `passes` full-output (1920×1080)
/// Background passes of `shader` through `emit_material_pass`.
fn material_pass_module(shader: ShaderId, passes: usize) -> Vec<u8> {
    let mut b = WasmBuilder::default();
    let fn_mat = import_emit_material_pass(&mut b);
    let shader = i64::try_from(shader.0).unwrap();
    let mut body = Vec::new();
    for _ in 0..passes {
        call_emit_material_pass_const(
            fn_mat,
            shader,
            [0.0, 0.0, 1920.0, 1080.0],
            [0.0; 4],
            0,
            DecorationLayer::Background,
            &mut body,
        );
    }
    b.add_func(&[], &[], &[], body, Some("tick"));
    b.finish()
}

#[test]
fn a_modules_material_is_weighed_by_its_measured_cost_whatever_the_bundle_declares() {
    let shader = derive_bundle_shader_id("ledger", "dear");
    let full_outputs = usize::try_from(SANDBOX_FRAME_FILL_OUTPUTS).unwrap();
    let drawn = |quality_cost: u16| -> (usize, u16) {
        let mut fixture = Fixture::new("ledger");
        fixture.material("dear", &expensive_material_wgsl());
        fixture.bundle().materials[0].role = BundleMaterialRole::SurfaceMaterial;
        fixture.bundle().materials[0].reads_screen = false;
        fixture.bundle().materials[0].quality_cost = quality_cost;
        fixture.wasm(
            material_pass_module(shader, full_outputs),
            WasmOriginPolicy::BuiltIn,
        );
        let prepared = fixture.prepare(WasmTrustContext::BuiltInTheme).unwrap();
        let measured = measured_quality_cost(&prepared.materials[0].compiled().cost);
        let tick = prepared
            .module
            .as_ref()
            .unwrap()
            .instantiate()
            .unwrap()
            .tick(
                &frame(
                    AccessibilityOverrides::default(),
                    SandboxPlanePolicy::Normal,
                ),
                &HostProtectedZones::default(),
            );
        assert!(!tick.quarantined);
        let passes = tick
            .decorations
            .iter()
            .filter(|dec| matches!(dec.node.kind, NodeKind::MaterialPass { .. }))
            .count();
        (passes, measured)
    };

    // Omitted (0) or understated (1) quality_cost falls back to validator measurement: the fixture
    // scores 303 points (3 fills), so 2 full-output passes fit in 6 outputs' worth, not 6.
    let (omitted, measured) = drawn(0);
    assert_eq!(measured, 3);
    assert_eq!(omitted, 2);
    assert_eq!(drawn(1), (omitted, measured));
    // Declared dearer, five fills, it counts what the bundle declares.
    let dearer = drawn(measured + 2).0;
    assert_eq!(dearer, 1);
    assert!(omitted > dearer && dearer > 0);
}

#[test]
fn a_material_the_compile_worker_refuses_is_refused_with_its_name() {
    let mut fixture = Fixture::complete("aurora");
    fixture.material(
        "broken",
        "@fragment fn fs_main() -> @location(0) vec4<f32> { return 1; }",
    );
    let found = refusal(fixture.prepare(WasmTrustContext::BuiltInTheme));
    assert!(found.contains("\"broken\""), "{found}");

    // Valid WGSL outside the material-pass interface is refused too.
    let mut fixture = Fixture::new("aurora");
    fixture.material("compute", "@compute @workgroup_size(1) fn main() {}");
    let found = refusal(fixture.prepare(WasmTrustContext::BuiltInTheme));
    assert!(found.contains("\"compute\""), "{found}");
}

#[test]
fn a_module_whose_origin_may_not_load_for_its_repository_is_refused() {
    let precompiled = || WasmOriginPolicy::PrecompiledWithApproval {
        artifact_sha256: String::new(),
        source_url: "https://example.invalid/decor.wasm".to_owned(),
    };
    let mut fixture = Fixture::complete("aurora");
    fixture.wasm(decoration_module(&[0]), precompiled());
    let found = refusal(fixture.prepare(WasmTrustContext::ExternalRepository {
        approved_module: None,
        sighted: false,
    }));
    assert!(found.contains("approved"), "{found}");
    fixture.prepare(approved_external(&fixture)).unwrap();

    // A repository may not claim its module is built in.
    let fixture = Fixture::complete("aurora");
    let found = refusal(fixture.prepare(approved_external(&fixture)));
    assert!(found.contains("built into SeedDesk"), "{found}");

    let mut fixture = Fixture::complete("aurora");
    fixture.wasm(decoration_module(&[0]), hermetic());
    let found = refusal(fixture.prepare(WasmTrustContext::ExternalRepository {
        approved_module: None,
        sighted: false,
    }));
    assert!(found.contains("approved"), "{found}");

    // Nor does one that is not the module the person approved, even when the
    // theme declares the approved one's digest for it.
    let found = refusal(fixture.prepare(WasmTrustContext::ExternalRepository {
        approved_module: Some(ModuleDigest::new([7; 32])),
        sighted: false,
    }));
    assert!(found.contains("not the one the person approved"), "{found}");
    let approved = approved_external(&fixture);
    fixture.prepare(approved).unwrap();
    let path = fixture
        .theme
        .bundle
        .as_ref()
        .unwrap()
        .wasm
        .as_ref()
        .unwrap()
        .path
        .clone();
    fixture.source.insert(path, decoration_module(&[1]));
    let found = refusal(fixture.prepare(approved));
    assert!(found.contains("module"), "{found}");
}

#[test]
fn only_a_built_in_theme_s_built_in_module_may_come_without_a_digest() {
    let mut fixture = Fixture::complete("aurora");
    fixture.bundle().wasm.as_mut().unwrap().sha256.clear();
    let ready = fixture.prepare(WasmTrustContext::BuiltInTheme).unwrap();
    assert!(ready.has_module());

    // The digest it does name still has to be the module's.
    fixture.bundle().wasm.as_mut().unwrap().sha256 = "0".repeat(64);
    let found = refusal(fixture.prepare(WasmTrustContext::BuiltInTheme));
    assert!(found.contains("does not match the SHA-256"), "{found}");

    for trust in [
        WasmTrustContext::ExternalRepository {
            approved_module: None,
            sighted: false,
        },
        approved_external(&Fixture::complete("aurora")),
        WasmTrustContext::CoDevRepository {
            approved_commit: true,
        },
    ] {
        for origin in [WasmOriginPolicy::BuiltIn, hermetic()] {
            let wasm = fixture.bundle().wasm.as_mut().unwrap();
            wasm.sha256.clear();
            wasm.origin = origin;
            refusal(fixture.prepare(trust));
        }
    }
}

#[test]
fn a_compiled_module_joins_its_theme_s_files_or_stands_alone() {
    let compiled = seeddesk_theme_wasm::ShippedThemeWasm {
        theme_name: "aurora",
        wasm_path: "wasm/aurora.wasm",
        bytes: b"module",
        sha256: "",
    };
    assert!(bundle_source(&[], None).is_none());
    let alone = bundle_source(&[], Some(&compiled)).expect("a module is a bundle");
    assert_eq!(alone.read_asset("wasm/aurora.wasm", 64).unwrap(), b"module");
    let both = bundle_source(&[("a.svg", b"svg")], Some(&compiled)).unwrap();
    assert_eq!(both.read_asset("a.svg", 64).unwrap(), b"svg");
    assert_eq!(both.read_asset("wasm/aurora.wasm", 64).unwrap(), b"module");
}

#[test]
fn a_module_that_is_not_webassembly_or_imports_outside_the_host_is_refused() {
    let mut fixture = Fixture::complete("aurora");
    fixture.wasm(b"not webassembly".to_vec(), WasmOriginPolicy::BuiltIn);
    let found = refusal(fixture.prepare(WasmTrustContext::BuiltInTheme));
    assert!(found.contains("WebAssembly"), "{found}");
}

struct TempFolder(PathBuf);

impl TempFolder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "seeddesk-theme-bundle-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

/// Writes a fixture file into a test's own temporary folder.
#[allow(clippy::disallowed_methods)] // atomic-write: exempt a fixture in the test's private folder, which nothing reads until it is written
fn write_fixture(path: impl AsRef<std::path::Path>, bytes: Vec<u8>) {
    std::fs::write(path, bytes).unwrap();
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_folder_bundle_reads_only_bounded_regular_files_inside_its_folder() {
    let outside = TempFolder::new("outside");
    write_fixture(outside.0.join("secret.png"), png_header(8, 8));
    let folder = TempFolder::new("bundle");
    std::fs::create_dir_all(folder.0.join("textures")).unwrap();
    write_fixture(folder.0.join("textures/grain.png"), png_header(8, 8));
    std::os::unix::fs::symlink(
        outside.0.join("secret.png"),
        folder.0.join("textures/escape.png"),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside.0, folder.0.join("linked")).unwrap();
    std::fs::create_dir_all(folder.0.join("textures/folder.png")).unwrap();

    let source = DirectoryAssetSource::new(&folder.0).unwrap();
    assert_eq!(
        source.read_asset("textures/grain.png", 64).unwrap(),
        png_header(8, 8)
    );
    let refused = |path: &str, max: u64| {
        format!(
            "{:#}",
            source
                .read_asset(path, max)
                .expect_err("the read should be refused")
        )
    };
    assert!(refused("../outside/secret.png", 64).contains(".."));
    assert!(refused("/etc/passwd", 64).contains("relative"));
    assert!(refused("textures/escape.png", 64).contains("outside the bundle"));
    assert!(refused("linked/secret.png", 64).contains("outside the bundle"));
    assert!(refused("textures/folder.png", 64).contains("not a regular file"));
    assert!(refused("textures/missing.png", 64).contains("cannot be opened"));
    assert!(refused("textures/grain.png", 10).contains("more than the 10 bytes"));

    let mut fixture = Fixture::new("aurora");
    fixture.asset(
        "escape",
        BundleAssetKind::Texture,
        "textures/escape.png",
        png_header(8, 8),
    );
    let found = refusal(ThemeBundleLoader::prepare(
        fixture.theme.clone(),
        WasmTrustContext::BuiltInTheme,
        &source,
        &worker(),
        &mut cpu_renderer(),
    ));
    assert!(found.contains("outside the bundle"), "{found}");

    let mut memory = InMemoryAssetSource::new();
    memory.insert("../x", vec![1]);
    assert!(memory.read_asset("../x", 8).is_err());
}

#[test]
fn text_must_read_with_high_contrast_on_and_seeddesk_themes_with_it_off_too() {
    let mut fixture = Fixture::new("dim");
    fixture.theme.palette.shell.text = Color::rgb(60, 60, 60);
    // SeedDesk's own theme promises ordinary contrast and is refused.
    let found = refusal(fixture.prepare(WasmTrustContext::BuiltInTheme));
    assert!(
        found.contains("readable") && found.contains("shell.text"),
        "{found}"
    );
    // Another theme is held only to reading with High contrast on, which
    // this one does; its ordinary shortfall is still reported.
    let prepared = fixture.prepare(approved_external(&fixture)).unwrap();
    assert!(!prepared.readability_normal.reads());
    assert!(prepared.readability_high_contrast.reads());
}

#[test]
fn accessibility_and_the_exclusive_plane_override_a_live_bundle_module() {
    let mut renderer = cpu_renderer();
    let prepared = Fixture::complete("aurora")
        .prepare(WasmTrustContext::BuiltInTheme)
        .unwrap();
    let switcher = live(prepared, &mut renderer);
    let mut instance = active_instance(&switcher);
    let zones = HostProtectedZones::default();
    let normal = AccessibilityOverrides::default();

    let locked = instance.tick(&frame(normal, SandboxPlanePolicy::ExclusiveLock), &zones);
    assert!(locked.decorations.is_empty());
    assert_eq!(locked.fuel_used, 0, "nothing runs on an exclusive plane");
    assert!(locked.stats.suppressed_by_exclusive_plane);

    let high_contrast = AccessibilityOverrides {
        high_contrast: true,
        ..normal
    };
    let tick = instance.tick(&frame(high_contrast, SandboxPlanePolicy::Normal), &zones);
    assert!(tick.decorations.is_empty());
    assert_eq!(tick.fuel_used, 0, "nothing runs under High contrast");

    for overrides in [
        AccessibilityOverrides {
            reduce_motion: true,
            ..normal
        },
        AccessibilityOverrides {
            screen_effects_off: true,
            ..normal
        },
    ] {
        let tick = instance.tick(&frame(overrides, SandboxPlanePolicy::Normal), &zones);
        // The background box stays; the ambient foreground box goes.
        assert_eq!(tick.decorations.len(), 1, "{overrides:?}");
        assert_eq!(tick.stats.suppressed_by_accessibility, 1, "{overrides:?}");
    }

    let tick = instance.tick(&frame(normal, SandboxPlanePolicy::Normal), &zones);
    assert_eq!(tick.decorations.len(), 2);
}

/// `prepared` with a picture's pixels to register under `asset`, of
/// `len` bytes for a 2×2 texture (16 is right).
fn with_pixels(mut prepared: PreparedThemeBundle, asset: &str, len: usize) -> PreparedThemeBundle {
    let entry = prepared
        .assets
        .iter_mut()
        .find(|entry| entry.id == asset)
        .unwrap();
    entry.decoded_rgba = Some((2, 2, vec![0x80; len]));
    prepared
}

#[test]
fn switching_a_to_b_to_original_replaces_every_shader_and_texture() {
    let mut renderer = cpu_renderer();
    let a = with_pixels(
        Fixture::complete("aurora")
            .prepare(WasmTrustContext::BuiltInTheme)
            .unwrap(),
        "grain",
        16,
    );
    let b = with_pixels(
        Fixture::complete("borealis")
            .prepare(WasmTrustContext::BuiltInTheme)
            .unwrap(),
        "grain",
        16,
    );
    let original = Fixture {
        theme: Theme::original(),
        source: InMemoryAssetSource::new(),
    }
    .prepare(WasmTrustContext::BuiltInTheme)
    .unwrap();
    let a_glow = derive_bundle_shader_id("aurora", "glow");
    let a_grain = derive_bundle_resource_id("aurora", "grain");
    let b_glow = derive_bundle_shader_id("borealis", "glow");
    let b_grain = derive_bundle_resource_id("borealis", "grain");

    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(a);
    let receipt = switcher
        .commit_on_vblank(&mut renderer, 1)
        .unwrap()
        .unwrap();
    // The texture's pixels and the rasterised SVG.
    assert_eq!(receipt.assets_installed, 2);
    assert!(renderer.material_shaders().contains(a_glow));
    assert!(renderer.resource_textures().get(a_grain).is_some());
    let a_crest = derive_bundle_resource_id("aurora", "crest");
    assert!(renderer.resource_textures().get(a_crest).is_some());
    assert!(renderer.atlas().peek_image(a_crest).is_some());

    switcher.stage(b);
    assert!(renderer.material_shaders().contains(a_glow));
    assert!(!renderer.material_shaders().contains(b_glow));
    let receipt = switcher
        .commit_on_vblank(&mut renderer, 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        (receipt.theme_name.as_str(), receipt.generation),
        ("borealis", 2)
    );
    assert!(!renderer.material_shaders().contains(a_glow));
    assert!(renderer.resource_textures().get(a_grain).is_none());
    assert!(renderer.material_shaders().contains(b_glow));
    assert!(renderer.resource_textures().get(b_grain).is_some());

    switcher.stage(original);
    let receipt = switcher
        .commit_on_vblank(&mut renderer, 3)
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            receipt.theme_name.as_str(),
            receipt.generation,
            receipt.has_sandbox
        ),
        ("original", 3, false)
    );
    assert!(renderer.material_shaders().is_empty());
    assert!(renderer.resource_textures().is_empty());
    assert!(renderer.atlas().peek_image(a_crest).is_none());
    assert!(renderer
        .atlas()
        .peek_image(derive_bundle_resource_id("borealis", "crest"))
        .is_none());
    assert!(!switcher.has_active_module());
}

#[test]
fn a_refused_bundle_gives_back_the_data_texture_its_picture_replaced() {
    let mut renderer = cpu_renderer();
    let grain = derive_bundle_resource_id("borealis", "grain");
    let texels = [[-1.5, 1.0e6, 1.0 / 3.0, 0.25]; 3];
    renderer
        .register_data_texture(grain, 3, 1, &texels)
        .unwrap();
    let before = renderer.resource_textures().get(grain).unwrap().clone();

    let mut borealis = Fixture::complete("borealis");
    borealis.asset(
        "speck",
        BundleAssetKind::Texture,
        "textures/speck.png",
        png_header(2, 2),
    );
    let b = borealis.prepare(WasmTrustContext::BuiltInTheme).unwrap();
    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(with_pixels(with_pixels(b, "grain", 16), "speck", 15));
    assert!(switcher.commit_on_vblank(&mut renderer, 1).is_err());

    let after = renderer.resource_textures().get(grain).unwrap();
    assert_eq!((after.width, after.height), (3, 1));
    assert_eq!(after.format, before.format);
    assert_eq!(after.rgba, before.rgba);
    assert!(
        after.generation > before.generation,
        "the GPU tiers upload it again"
    );
    assert!(
        renderer.atlas().peek_image(grain).is_none(),
        "the refused picture is not left behind as an image"
    );
}

#[test]
fn a_bundle_refused_on_its_vblank_rolls_back_and_leaves_the_previous_theme_whole() {
    let mut renderer = cpu_renderer();
    let mut aurora = Fixture::complete("aurora");
    aurora.asset(
        "speck",
        BundleAssetKind::Texture,
        "textures/speck.png",
        png_header(2, 2),
    );
    let a = with_pixels(
        aurora.prepare(WasmTrustContext::BuiltInTheme).unwrap(),
        "grain",
        16,
    );
    let a_glow = derive_bundle_shader_id("aurora", "glow");
    let a_grain = derive_bundle_resource_id("aurora", "grain");
    let mut switcher = live(a, &mut renderer);
    let a_key = renderer
        .material_shaders()
        .get(a_glow)
        .unwrap()
        .compiled
        .cache_key
        .clone();
    let a_pixels = renderer
        .resource_textures()
        .get(a_grain)
        .unwrap()
        .rgba
        .clone();

    // B's first texture registers, its second is mis-sized: B goes, A stays.
    let mut borealis = Fixture::complete("borealis");
    borealis.asset(
        "speck",
        BundleAssetKind::Texture,
        "textures/speck.png",
        png_header(2, 2),
    );
    let b = borealis.prepare(WasmTrustContext::BuiltInTheme).unwrap();
    let b = with_pixels(with_pixels(b, "grain", 16), "speck", 15);
    switcher.stage(b);
    let found = format!(
        "{:#}",
        switcher.commit_on_vblank(&mut renderer, 2).unwrap_err()
    );
    assert!(
        found.contains("previous theme stays") && found.contains("\"speck\""),
        "{found}"
    );
    assert!(!switcher.has_staged(), "a refused bundle is not retried");
    assert_eq!(switcher.active_theme_name(), Some("aurora"));
    assert_eq!(switcher.active_generation(), 1);
    assert!(!renderer
        .material_shaders()
        .contains(derive_bundle_shader_id("borealis", "glow")));
    assert!(renderer
        .resource_textures()
        .get(derive_bundle_resource_id("borealis", "grain"))
        .is_none());
    assert_eq!(renderer.material_shaders().len(), 1);
    assert_eq!(renderer.resource_textures().len(), 2);
    assert!(renderer
        .atlas()
        .peek_image(derive_bundle_resource_id("borealis", "crest"))
        .is_none());
    assert!(renderer
        .atlas()
        .peek_image(derive_bundle_resource_id("aurora", "crest"))
        .is_some());

    // A again, failing on its second texture after replacing its own shader
    // and first texture: each is put back as it was.
    let again = with_pixels(
        with_pixels(
            aurora.prepare(WasmTrustContext::BuiltInTheme).unwrap(),
            "grain",
            16,
        ),
        "speck",
        3,
    );
    switcher.stage(again);
    assert!(switcher.commit_on_vblank(&mut renderer, 3).is_err());
    assert_eq!(switcher.active_generation(), 1);
    assert_eq!(
        renderer
            .material_shaders()
            .get(a_glow)
            .unwrap()
            .compiled
            .cache_key,
        a_key
    );
    assert_eq!(
        renderer.resource_textures().get(a_grain).unwrap().rgba,
        a_pixels
    );
    assert!(renderer
        .resource_textures()
        .get(derive_bundle_resource_id("aurora", "speck"))
        .is_none());

    // A material whose id a built-in effect owns is refused on the vblank
    // after the bundle's other shaders registered; they are removed again.
    let mut c = Fixture::new("cirrus");
    c.material("first", &material_wgsl());
    c.material("second", &material_wgsl());
    let mut c = c.prepare(WasmTrustContext::BuiltInTheme).unwrap();
    c.materials[1].shader_id = BuiltinEffect::Particles.shader_id();
    switcher.stage(c);
    assert!(switcher.commit_on_vblank(&mut renderer, 4).is_err());
    assert!(!renderer
        .material_shaders()
        .contains(derive_bundle_shader_id("cirrus", "first")));
    assert_eq!(renderer.material_shaders().len(), 1);
    assert_eq!(switcher.active_theme_name(), Some("aurora"));

    switcher.clear_active(&mut renderer);
    assert_eq!(switcher.active_theme_name(), None);
    assert_eq!(switcher.active_generation(), 2);
    assert!(renderer.material_shaders().is_empty());
    assert!(renderer.resource_textures().is_empty());
}

#[test]
fn shipped_svg_emblems_go_live_as_pictures_the_scene_draws_and_clear_with_their_theme() {
    use seeddesk_scene::{
        FrameEvalContext, ImageSampling, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree,
    };

    let worker = worker();
    for (theme, emblem, rgb) in [
        ("paper", "paper-seal", [0x2b, 0x21, 0x18]),
        ("sci-fi", "scifi-reticle", [0x7f, 0xe8, 0xff]),
        ("conversation-pit", "pit-arch", [0xb4, 0x53, 0x2a]),
        ("kintsugi", "kintsugi-crest", [0xeb, 0xb4, 0x46]),
        ("vitrail", "vitrail-rosette", [0x69, 0xa6, 0xff]),
    ] {
        let mut probe = cpu_renderer();
        let prepared = prepare_shipped_bundle(theme, &worker, &mut probe).unwrap();
        let id = derive_bundle_resource_id(theme, emblem);
        let asset = prepared.assets.iter().find(|a| a.id == emblem).unwrap();
        let (width, height, rgba) = asset.decoded_rgba.clone().expect("the emblem is drawn");
        assert_eq!((width, height), (200, 200), "{theme}");
        let pixels = rgba.as_chunks::<4>().0;
        assert!(pixels.iter().any(|p| p[3] == 255), "{theme}");

        let mut renderer = cpu_renderer();
        let mut switcher = live(prepared, &mut renderer);
        assert!(renderer.resource_textures().get(id).is_some(), "{theme}");
        assert!(renderer.atlas().peek_image(id).is_some(), "{theme}");

        let mut tree = SceneTree::new(SceneId(1));
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Image {
                bounds: RectF::new(0.0, 0.0, 200.0, 200.0),
                source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                resource_id: id,
                tint: seeddesk_scene::ColorRgba::WHITE,
                sampling: ImageSampling::ExactBox,
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [200, 200])
            .unwrap();
        let painted = pixels
            .iter()
            .position(|p| p[3] == 255)
            .expect("an opaque pixel") as u32;
        let (x, y) = (painted % 200, painted / 200);
        let at = ((y * 200 + x) * 4) as usize;
        assert_eq!(
            &frame.pixels[at..at + 3],
            &rgb,
            "{theme}: the emblem draws at ({x}, {y})"
        );

        switcher.clear_active(&mut renderer);
        assert!(renderer.resource_textures().get(id).is_none(), "{theme}");
        assert!(renderer.atlas().peek_image(id).is_none(), "{theme}");
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [200, 200])
            .unwrap();
        assert_ne!(
            &frame.pixels[at..at + 3],
            &rgb,
            "{theme}: gone once cleared"
        );
    }
}

#[test]
fn every_shipped_bundled_theme_loads_all_declared_files_with_matching_sha256() {
    use seeddesk_appearance::appearance::theme::{AssetDecodeBudgets, SHIPPED};

    let mut bundled = 0usize;
    for shipped in SHIPPED {
        let theme = Theme::parse(shipped.file).expect("shipped theme parses");
        let Some(bundle) = theme.bundle else {
            assert!(
                shipped_bundle_source(shipped.name).is_none(),
                "{}: theme without bundle has no bundle source",
                shipped.name
            );
            continue;
        };
        bundled += 1;
        let source = shipped_bundle_source(shipped.name)
            .unwrap_or_else(|| panic!("{}: bundled theme exposes sidecar files", shipped.name));
        for material in &bundle.materials {
            let bytes = source
                .read_asset(&material.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
                .unwrap_or_else(|e| panic!("{}/{}: {e:#}", shipped.name, material.wgsl_path));
            assert_eq!(
                bundle_file_sha256(&bytes),
                material.sha256,
                "{}/{}: WGSL SHA-256 matches theme.json",
                shipped.name,
                material.wgsl_path
            );
        }
        for asset in &bundle.assets {
            let bytes = source
                .read_asset(&asset.path, asset.max_bytes)
                .unwrap_or_else(|e| panic!("{}/{}: {e:#}", shipped.name, asset.path));
            assert_eq!(
                bundle_file_sha256(&bytes),
                asset.sha256,
                "{}/{}: asset SHA-256 matches theme.json",
                shipped.name,
                asset.path
            );
        }
        if let Some(wasm) = &bundle.wasm {
            let bytes = source
                .read_asset(&wasm.path, AssetDecodeBudgets::DEFAULT.max_wasm_bytes)
                .unwrap_or_else(|e| panic!("{}/{}: {e:#}", shipped.name, wasm.path));
            // A module compiled along with SeedDesk is named by none.
            if !wasm.sha256.is_empty() {
                assert_eq!(
                    bundle_file_sha256(&bytes),
                    wasm.sha256,
                    "{}/{}: wasm SHA-256 matches theme.json",
                    shipped.name,
                    wasm.path
                );
            }
        }
    }
    assert!(bundled > 0, "at least one shipped theme carries a bundle");
}

#[test]
fn text_bundle_assets_prepare_without_gpu_texture_and_refuse_invalid_content() {
    use seeddesk_appearance::appearance::theme::AssetDecodeBudgets;
    let mut fixture = Fixture::new("lettered");
    let story = "The harbour lights are steady across the water.\n";
    fixture.asset(
        "edition",
        BundleAssetKind::Text,
        "text/edition.txt",
        story.as_bytes().to_vec(),
    );

    let mut renderer = cpu_renderer();
    let prepared = fixture
        .prepare_on(WasmTrustContext::BuiltInTheme, &mut renderer)
        .expect("valid UTF-8 text bundle prepares");
    assert_eq!(prepared.assets.len(), 1);
    let asset = &prepared.assets[0];
    assert_eq!(asset.kind, BundleAssetKind::Text);
    assert_eq!(asset.decoded_rgba, None);
    assert_eq!(asset.text.as_deref(), Some(story));
    assert_eq!(prepared.total_asset_bytes, story.len() as u64);

    let id = asset.resource_id;
    let switcher = live(prepared, &mut renderer);
    assert_eq!(switcher.active_theme_name(), Some("lettered"));
    assert!(
        renderer.resource_textures().get(id).is_none(),
        "text assets must not upload a GPU texture"
    );
    assert!(
        renderer.atlas().peek_image(id).is_none(),
        "text assets must not register a raster atlas image"
    );

    // Invalid UTF-8 and NUL bytes are refused at preparation time.
    for bad in [&b"bad\0text"[..], &[0x68, 0xFF, 0xFE][..]] {
        let mut invalid = Fixture::new("bad-text");
        invalid.asset(
            "broken",
            BundleAssetKind::Text,
            "text/broken.txt",
            bad.to_vec(),
        );
        let err = refusal(invalid.prepare(WasmTrustContext::BuiltInTheme));
        assert!(err.contains("broken"), "{err}");
    }

    // Over STRICT_UNTRUSTED text budget is refused for external repositories.
    let mut big = Fixture::new("big-text");
    let text = vec![b'x'; (AssetDecodeBudgets::STRICT_UNTRUSTED.max_text_bytes + 1) as usize];
    big.asset("long", BundleAssetKind::Text, "text/long.txt", text);
    assert!(big.prepare(WasmTrustContext::BuiltInTheme).is_ok());
    let err = refusal(big.prepare(WasmTrustContext::ExternalRepository {
        approved_module: None,
        sighted: false,
    }));
    assert!(err.contains("512 KiB"), "{err}");

    // Cumulative text bytes are capped per bundle (2 MiB strict / 4 MiB default).
    let mut multi = Fixture::new("many-texts");
    let chunk = vec![b'a'; AssetDecodeBudgets::STRICT_UNTRUSTED.max_text_bytes as usize];
    for idx in 0..5 {
        multi.asset(
            &format!("page-{idx}"),
            BundleAssetKind::Text,
            &format!("text/page-{idx}.txt"),
            chunk.clone(),
        );
    }
    // 5 x 1 MiB declared max_bytes exceeds DEFAULT 4 MiB cap at manifest validation.
    let err = refusal(multi.prepare(WasmTrustContext::BuiltInTheme));
    assert!(err.contains("text documents together"), "{err}");
    // Lowering declared max_bytes to actual 512 KiB (2.5 MiB total) passes DEFAULT,
    // while STRICT_UNTRUSTED (2 MiB) still refuses the external bundle.
    for asset in &mut multi.bundle().assets {
        asset.max_bytes = chunk.len() as u64;
    }
    assert!(multi.prepare(WasmTrustContext::BuiltInTheme).is_ok());
    let err = refusal(multi.prepare(WasmTrustContext::ExternalRepository {
        approved_module: None,
        sighted: false,
    }));
    assert!(err.contains("2 MiB"), "{err}");
}

#[test]
fn background_image_asset_requires_non_interlaced_png_at_prepare() {
    use seeddesk_appearance::appearance::theme::BundleBackgroundImage;

    let png_ihdr = |interlace: u8| {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13_u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&16_u32.to_be_bytes());
        png.extend_from_slice(&16_u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, interlace, 0, 0, 0, 0]);
        png
    };
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8];
    jpeg.extend(16_u16.to_be_bytes());
    jpeg.extend(16_u16.to_be_bytes());
    jpeg.extend([1, 1, 0x11, 0]);

    let mut ok = Fixture::new("still-ok");
    ok.asset(
        "backdrop",
        BundleAssetKind::Texture,
        "assets/bg.png",
        png_ihdr(0),
    );
    ok.bundle().background_image = Some(BundleBackgroundImage {
        asset: "backdrop".into(),
        rotate_portrait: false,
    });
    assert!(ok.prepare(WasmTrustContext::BuiltInTheme).is_ok());

    for (label, bytes, expected) in [
        ("jpeg-bg", jpeg, "not PNG"),
        ("interlaced-bg", png_ihdr(1), "interlaced"),
    ] {
        let mut bad = Fixture::new(label);
        bad.asset("backdrop", BundleAssetKind::Texture, "assets/bg.img", bytes);
        bad.bundle().background_image = Some(BundleBackgroundImage {
            asset: "backdrop".into(),
            rotate_portrait: false,
        });
        let err = refusal(bad.prepare(WasmTrustContext::BuiltInTheme));
        assert!(err.contains(expected), "{label}: {err}");
    }
}

#[test]
fn font_and_sample_audio_assets_are_validated_at_prepare() {
    use seeddesk_appearance::appearance::theme::sounds::Sound;
    use seeddesk_appearance::appearance::theme::BundleFonts;

    let make_pcm16_wav = |rate: u32, samples: &[i16]| {
        let data_bytes = (samples.len() * 2) as u32;
        let mut out = Vec::with_capacity(44 + data_bytes as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16_u32.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2_u16.to_le_bytes());
        out.extend_from_slice(&16_u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());
        for &s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    };

    // Valid TTF font + valid <=3s WAV sample audio pass prepare.
    let valid_ttf = seeddesk_appearance::appearance::theme::Face::Orbitron
        .proportional_bytes()
        .unwrap()
        .to_vec();
    let valid_wav = make_pcm16_wav(48_000, &vec![500_i16; 4_800]);
    let mut ok = Fixture::new("font-audio-ok");
    ok.asset("ui", BundleAssetKind::Font, "assets/ui.ttf", valid_ttf);
    ok.asset(
        "chime",
        BundleAssetKind::Audio,
        "assets/chime.wav",
        valid_wav,
    );
    ok.bundle().fonts = BundleFonts {
        interface: Some("ui".into()),
        heading: None,
        display: None,
        monospace: None,
    };
    ok.theme.sounds.notification = Sound::Sample {
        asset: "chime".into(),
        gain: 0.25,
        variation: None,
        stereo: false,
    };
    assert!(ok.prepare(WasmTrustContext::BuiltInTheme).is_ok());

    // WOFF2 font is refused at prepare.
    let mut woff2 = Fixture::new("woff2-bad");
    woff2.asset(
        "ui",
        BundleAssetKind::Font,
        "assets/ui.woff2",
        b"wOF2\x00\x01\x00\x00\x00\x00\x00\x20".to_vec(),
    );
    woff2.bundle().fonts.interface = Some("ui".into());
    let err = refusal(woff2.prepare(WasmTrustContext::BuiltInTheme));
    assert!(err.contains("WOFF"), "{err}");

    // Over-3s WAV referenced by Sound::Sample is refused at prepare.
    let long_wav = make_pcm16_wav(8_000, &vec![200_i16; 8_000 * 3 + 16]);
    let mut too_long = Fixture::new("audio-too-long");
    too_long.asset("chime", BundleAssetKind::Audio, "assets/long.wav", long_wav);
    too_long.theme.sounds.notification = Sound::Sample {
        asset: "chime".into(),
        gain: 0.25,
        variation: None,
        stereo: false,
    };
    let err = refusal(too_long.prepare(WasmTrustContext::BuiltInTheme));
    assert!(err.contains("longer than"), "{err}");
}

#[test]
fn screen_post_sampling_input0_requires_reads_screen_true() {
    // 1. Calling load_input0() without `reads_screen: true` is refused.
    let mut via_helper = Fixture::new("sneaky-helper");
    via_helper.material("veil", &material_wgsl());
    via_helper.bundle().materials[0].reads_screen = false;
    let err = refusal(via_helper.prepare(WasmTrustContext::BuiltInTheme));
    assert!(err.contains("reads_screen"), "{err}");

    // 2. Direct textureLoad(input0, ...) without `reads_screen: true` is refused.
    let direct_wgsl = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(_v: MaterialVertex) -> @location(0) vec4<f32> {{
    return textureLoad(input0, vec2<i32>(0, 0), 0);
}}
"
    );
    let mut direct = Fixture::new("sneaky-direct");
    direct.material("veil", &direct_wgsl);
    direct.bundle().materials[0].reads_screen = false;
    let err = refusal(direct.prepare(WasmTrustContext::BuiltInTheme));
    assert!(err.contains("reads_screen"), "{err}");

    // 3. Pure overlay (prelude declares load_input0, but fs_main never calls it) succeeds with
    //    `reads_screen: false`.
    let overlay_wgsl = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(_v: MaterialVertex) -> @location(0) vec4<f32> {{
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}}
"
    );
    let mut pure = Fixture::new("pure-overlay");
    pure.material("veil", &overlay_wgsl);
    pure.bundle().materials[0].reads_screen = false;
    assert!(pure.prepare(WasmTrustContext::BuiltInTheme).is_ok());

    // 4. Sampling input0 with `reads_screen: true` succeeds.
    let mut declared = Fixture::new("declared-screen-reader");
    declared.material("veil", &material_wgsl());
    declared.bundle().materials[0].reads_screen = true;
    assert!(declared.prepare(WasmTrustContext::BuiltInTheme).is_ok());
}

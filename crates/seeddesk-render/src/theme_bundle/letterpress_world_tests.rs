//! End-to-end deterministic tests for the shipped `letterpress` Theme Bundle 2.0
//! World-VM package: built-in vs `ExternalRepository` (`STRICT_UNTRUSTED`) parity,
//! dynamic text reflow around left/right/center windows with zero overlap, immediate
//! window open/move/close updates, multi-output and 2x HiDPI rendering, unbreakable
//! accessibility & ExclusiveLock silence/resume, and tight fuel/memory bounds.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{named, AssetDecodeBudgets};
use seeddesk_scene::{
    ColorRgba, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree,
    TileCacheHint, Transform3D,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    AnonymizedWindowRect, DecorationLayer, EmittedDecoration, HostProtectedZones, OutputSnapshot,
    SandboxPlanePolicy, WorldEvent, WorldPolicy, WorldRenderRequest, WorldVmCalls, WorldVmRunner,
    WorldWakeState, SANDBOX_NODE_ID_BASE,
};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::RenderTier;

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig {
        worker_threads: 2,
        ..ShaderCompileWorkerConfig::default()
    })
    .unwrap()
}

fn renderer_config(scale_percent: u16) -> SceneRendererConfig {
    SceneRendererConfig {
        allow_software_vulkan: true,
        background: ColorRgba([247.0 / 255.0, 235.0 / 255.0, 207.0 / 255.0, 1.0]),
        scale_percent,
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    }
}

fn cpu_probe() -> SceneRenderer {
    SceneRenderer::with_tier(RenderTier::Cpu, renderer_config(100)).unwrap()
}

fn active_policy(a11y: AccessibilityOverrides, plane: SandboxPlanePolicy) -> WorldPolicy {
    WorldPolicy {
        accessibility: a11y,
        plane_policy: plane,
        pointer_withheld: false,
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

fn output_req(origin: [f32; 2], size: [f32; 2], scale: f32) -> WorldRenderRequest {
    WorldRenderRequest {
        viewport: RectF::new(origin[0], origin[1], size[0], size[1]),
        scale_factor: scale,
        protected: HostProtectedZones::default(),
    }
}

fn assert_background_decorations_clean(decs: &[EmittedDecoration]) {
    assert!(!decs.is_empty(), "expected non-empty letterpress spread");
    for dec in decs {
        assert_eq!(
            dec.layer,
            DecorationLayer::Background,
            "letterpress must draw strictly on Background"
        );
        assert!(dec.parent_id.is_none());
        assert!(dec.node.id.0 >= SANDBOX_NODE_ID_BASE);
        assert!(dec.node.shown_text.is_none());
        assert!(dec.node.control_anchor.is_none());
        if let NodeKind::GlyphRun {
            shown_line, glyphs, ..
        } = &dec.node.kind
        {
            assert!(shown_line.is_none());
            assert!(!glyphs.is_empty());
        }
    }
}

fn glyph_runs(decs: &[EmittedDecoration]) -> Vec<RectF> {
    decs.iter()
        .filter_map(|dec| match &dec.node.kind {
            NodeKind::GlyphRun { bounds, .. } => Some(*bounds),
            _ => None,
        })
        .collect()
}

fn assert_zero_overlap_with_windows(
    decs: &[EmittedDecoration],
    output_origin: [f32; 2],
    windows: &[AnonymizedWindowRect],
    min_margin: f32,
) {
    for win in windows {
        let local_win = RectF::new(
            win.rect[0] - output_origin[0],
            win.rect[1] - output_origin[1],
            win.rect[2],
            win.rect[3],
        );
        let padded = RectF::new(
            local_win.x - min_margin,
            local_win.y - min_margin,
            local_win.width + 2.0 * min_margin,
            local_win.height + 2.0 * min_margin,
        );
        for dec in decs {
            let bounds = dec
                .node
                .kind
                .local_bounds()
                .expect("letterpress nodes carry explicit bounds");
            assert!(
                bounds.intersect(local_win).is_none(),
                "decoration {:?} ({bounds:?}) overlapped open window {local_win:?}",
                dec.node.kind
            );
            if matches!(dec.node.kind, NodeKind::GlyphRun { .. }) {
                assert!(
                    bounds.intersect(padded).is_none(),
                    "text line {bounds:?} violated {min_margin}px breathing margin around {local_win:?}"
                );
            }
        }
    }
}

fn assert_snapshots_match(a: &OutputSnapshot, b: &OutputSnapshot) {
    assert_eq!(a.decorations.len(), b.decorations.len());
    for (da, db) in a.decorations.iter().zip(&b.decorations) {
        assert_eq!(da.layer, db.layer);
        assert_eq!(da.parent_id, db.parent_id);
        assert_eq!(da.node.kind, db.node.kind);
    }
}

#[test]
fn letterpress_compiles_prepares_and_matches_external_repository_parity() {
    let compiled = shipped_theme_wasm("letterpress")
        .expect("letterpress ships a compiled Rust WASM module via seeddesk-theme-wasm");
    let interface = read_interface(compiled.bytes).expect("valid compiled WASM module");
    assert!(
        interface
            .imports
            .iter()
            .all(|(module, _)| module == HOST_MODULE),
        "only seeddesk_theme_v1 imports are allowed: {:?}",
        interface.imports
    );
    assert!(
        interface.exports.iter().any(|e| e == "world_step")
            && interface.exports.iter().any(|e| e == "world_render_output"),
        "expected world exports, got {:?}",
        interface.exports
    );
    assert!(
        interface.memory_pages <= 4,
        "letterpress linear memory should stay tight (got {} pages)",
        interface.memory_pages
    );
    assert!(
        compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes,
        "letterpress.wasm ({} bytes) must fit STRICT_UNTRUSTED",
        compiled.bytes.len()
    );

    let worker = worker();
    let mut probe = cpu_probe();
    let prepared = prepare_shipped_bundle("letterpress", &worker, &mut probe)
        .expect("letterpress built-in bundle prepares cleanly");
    assert!(prepared.module.is_none());
    assert!(prepared.materials.is_empty());
    assert_eq!(prepared.assets.len(), 1);
    assert_eq!(prepared.assets[0].id, "night-ferry");
    assert_eq!(prepared.assets[0].kind, BundleAssetKind::Text);
    assert!(prepared.assets[0].decoded_rgba.is_none());
    let text = prepared.assets[0]
        .text
        .as_deref()
        .expect("validated edition text loaded");
    assert!(text.contains("The Night Ferry"));
    assert!(text.contains("A red boat came down the street last night."));
    assert!(prepared.readability_normal.reads());
    assert!(prepared.readability_high_contrast.reads());
    assert_eq!(
        prepared.allowed_module_layers(),
        &[DecorationLayer::Background]
    );

    let wasm_spec = prepared
        .theme
        .bundle
        .as_ref()
        .and_then(|b| b.wasm.as_ref())
        .expect("letterpress declares bundle.wasm");
    assert!(
        wasm_spec.sha256.is_empty(),
        "built-in letterpress omits wasm.sha256"
    );
    assert!(
        wasm_spec.max_memory_bytes <= 1_048_576,
        "max_memory_bytes {} exceeds 1 MiB ceiling",
        wasm_spec.max_memory_bytes
    );
    let declared_fuel = wasm_spec.max_fuel_per_frame;
    let built_in_factory = prepared
        .world_module
        .clone()
        .expect("letterpress prepares as WorldVmFactory");

    // Prepare the exact same manifest, text asset, and compiled `.wasm` as an
    // external repository bundle under STRICT_UNTRUSTED budgets (Rule 1/3 parity).
    let mut ext_theme = named("letterpress").unwrap();
    let ext_wasm = ext_theme.bundle.as_mut().unwrap().wasm.as_mut().unwrap();
    ext_wasm.sha256 = compiled.sha256.to_owned();
    ext_wasm.origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "wasm-src/lib.rs".to_owned(),
        toolchain_pin: "rust-pinned".to_owned(),
        source_sha256: "0".repeat(64),
    };
    let source = shipped_bundle_source("letterpress").expect("letterpress bundle source");
    let external_trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(compiled.sha256),
        sighted: false,
    };
    let mut ext_probe = cpu_probe();
    let ext_prepared =
        ThemeBundleLoader::prepare(ext_theme, external_trust, &source, &worker, &mut ext_probe)
            .expect("letterpress must load identically under ExternalRepository STRICT_UNTRUSTED");
    assert_eq!(ext_prepared.trust, external_trust);
    let ext_factory = ext_prepared
        .world_module
        .expect("external letterpress world module");

    let normal = active_policy(
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
    );
    let win = AnonymizedWindowRect {
        id: 42,
        rect: [620.0, 180.0, 680.0, 560.0],
        focused: true,
    };
    let req = output_req([0.0, 0.0], [1920.0, 1080.0], 1.0);

    let builtin_runner = WorldVmRunner::spawn().unwrap();
    builtin_runner.set_policy(normal);
    builtin_runner.install(Some(built_in_factory));
    builtin_runner.set_window_rects(&[win]);
    builtin_runner.advance(0.0);
    builtin_runner.request_output_render(1, req.clone());
    builtin_runner.wait_idle();
    assert_eq!(builtin_runner.quarantine_reason(), None);
    let first_step_fuel = builtin_runner.step_fuel_used();
    let builtin_snap = builtin_runner
        .latest_snapshot(1)
        .expect("built-in snapshot");

    // Trigger a steady-state step via window move to measure steady step & render fuel.
    let moved = AnonymizedWindowRect {
        rect: [1080.0, 140.0, 740.0, 620.0],
        ..win
    };
    builtin_runner.set_window_rects(&[moved]);
    builtin_runner.advance(16.0);
    builtin_runner.request_output_render(1, req.clone());
    builtin_runner.wait_idle();
    assert_eq!(builtin_runner.quarantine_reason(), None);
    let steady_step_fuel = builtin_runner.step_fuel_used();
    let steady_render_snap = builtin_runner
        .latest_snapshot(1)
        .expect("steady built-in snapshot");

    let ext_runner = WorldVmRunner::spawn().unwrap();
    ext_runner.set_policy(normal);
    ext_runner.install(Some(ext_factory));
    ext_runner.set_window_rects(&[win]);
    ext_runner.advance(0.0);
    ext_runner.request_output_render(1, req.clone());
    ext_runner.wait_idle();
    assert_eq!(ext_runner.quarantine_reason(), None);
    let ext_snap = ext_runner.latest_snapshot(1).expect("external snapshot");

    assert_background_decorations_clean(&builtin_snap.decorations);
    assert_snapshots_match(&builtin_snap, &ext_snap);

    ext_runner.set_window_rects(&[moved]);
    ext_runner.advance(16.0);
    ext_runner.request_output_render(1, req);
    ext_runner.wait_idle();
    assert_eq!(ext_runner.quarantine_reason(), None);
    let ext_moved_snap = ext_runner
        .latest_snapshot(1)
        .expect("external moved snapshot");
    assert_snapshots_match(&steady_render_snap, &ext_moved_snap);

    println!(
        "letterpress.wasm: {} bytes, {} pages; world_step fuel: first={first_step_fuel}, steady={steady_step_fuel}; world_render_output fuel: center={}, right={} (declared budget {declared_fuel})",
        compiled.bytes.len(),
        interface.memory_pages,
        builtin_snap.fuel_used,
        steady_render_snap.fuel_used,
    );
    assert!(
        first_step_fuel > 0 && first_step_fuel <= declared_fuel && first_step_fuel <= 200_000,
        "first world_step fuel {first_step_fuel} out of tight bounds (declared {declared_fuel})"
    );
    assert!(
        steady_step_fuel > 0 && steady_step_fuel <= 20_000,
        "steady world_step fuel {steady_step_fuel} out of tight bounds"
    );
    assert!(
        builtin_snap.fuel_used > 0
            && builtin_snap.fuel_used <= declared_fuel
            && builtin_snap.fuel_used <= 200_000,
        "center-window render fuel {} out of tight bounds (declared {declared_fuel})",
        builtin_snap.fuel_used
    );
    assert!(
        steady_render_snap.fuel_used > 0
            && steady_render_snap.fuel_used <= declared_fuel
            && steady_render_snap.fuel_used <= 200_000,
        "right-window render fuel {} out of tight bounds (declared {declared_fuel})",
        steady_render_snap.fuel_used
    );
}

#[test]
fn letterpress_reflows_around_left_right_center_windows_and_stays_idle() {
    let worker = worker();
    let mut probe = cpu_probe();
    let factory = prepare_shipped_bundle("letterpress", &worker, &mut probe)
        .unwrap()
        .world_module
        .unwrap();

    let wakes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&wakes);
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_waker(Some(Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    })));
    runner.set_policy(active_policy(
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
    ));
    runner.install(Some(factory));

    let req = output_req([0.0, 0.0], [1920.0, 1080.0], 1.0);

    // 1. Unobstructed desktop: balanced two-column spread with text, hairline rules,
    //    drop-cap vector frame, and colophon fleurons.
    runner.advance(0.0);
    runner.request_output_render(1, req.clone());
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    let clear_snap = runner.latest_snapshot(1).expect("clear spread");
    assert_background_decorations_clean(&clear_snap.decorations);

    let clear_runs = glyph_runs(&clear_snap.decorations);
    let clear_rects = clear_snap
        .decorations
        .iter()
        .filter(|d| matches!(d.node.kind, NodeKind::SdfBox { .. }))
        .count();
    let clear_vectors = clear_snap.vector_paths().len();
    assert!(
        clear_runs.len() >= 15,
        "expected full edition lines + heads + drop-cap + folios, got {}",
        clear_runs.len()
    );
    assert!(
        clear_rects >= 20,
        "expected double header rules + ledger hairlines, got {clear_rects}"
    );
    assert!(
        clear_vectors >= 4,
        "expected drop-cap surround + colophon fleurons, got {clear_vectors}"
    );
    let left_col_runs = clear_runs.iter().filter(|r| r.x < 960.0).count();
    let right_col_runs = clear_runs.iter().filter(|r| r.x >= 960.0).count();
    assert!(
        left_col_runs >= 6 && right_col_runs >= 6,
        "unobstructed spread should populate both columns (left={left_col_runs}, right={right_col_runs})"
    );

    // Zero idle wakeups once laid out: advancing 24 hours triggers zero steps or renders.
    assert_eq!(runner.wake_state(0.0), WorldWakeState::Idle);
    let settled_calls = runner.call_counts();
    assert_eq!(
        settled_calls,
        WorldVmCalls {
            steps: 1,
            renders: 1
        }
    );
    let settled_wakes = wakes.load(Ordering::SeqCst);
    let mut now = 0.0;
    for _ in 0..2_000 {
        now += 43_200.0;
        runner.advance(now);
        runner.request_output_render(1, req.clone());
        assert_eq!(runner.wake_state(now), WorldWakeState::Idle);
    }
    runner.wait_idle();
    assert_eq!(runner.call_counts(), settled_calls);
    assert_eq!(wakes.load(Ordering::SeqCst), settled_wakes);

    // 2. Open a window covering the left column -> text reflows cleanly to the right.
    let left_win = AnonymizedWindowRect {
        id: 10,
        rect: [80.0, 110.0, 820.0, 760.0],
        focused: true,
    };
    assert!(runner.set_window_rects(&[left_win]));
    assert_eq!(runner.wake_state(now), WorldWakeState::Immediate);
    runner.advance(now);
    runner.request_output_render(1, req.clone());
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    let left_snap = runner.latest_snapshot(1).expect("left-window snapshot");
    assert_eq!(left_snap.step_seq, 2);
    assert_background_decorations_clean(&left_snap.decorations);
    assert_zero_overlap_with_windows(&left_snap.decorations, [0.0, 0.0], &[left_win], 23.0);
    let left_case_runs = glyph_runs(&left_snap.decorations);
    assert!(
        left_case_runs.iter().filter(|r| r.x >= 960.0).count() >= 10,
        "expected text to flow into right column beside left window"
    );
    assert_eq!(runner.wake_state(now + 10_000.0), WorldWakeState::Idle);

    // 3. Move the window to the right half -> text immediately reflows to the left.
    let right_win = AnonymizedWindowRect {
        rect: [1020.0, 110.0, 820.0, 760.0],
        ..left_win
    };
    now += 16.0;
    assert!(runner.set_window_rects(&[right_win]));
    runner.advance(now);
    runner.request_output_render(1, req.clone());
    runner.wait_idle();
    let right_snap = runner.latest_snapshot(1).expect("right-window snapshot");
    assert_eq!(right_snap.step_seq, 3);
    assert_background_decorations_clean(&right_snap.decorations);
    assert_zero_overlap_with_windows(&right_snap.decorations, [0.0, 0.0], &[right_win], 23.0);
    let right_case_runs = glyph_runs(&right_snap.decorations);
    assert!(
        right_case_runs
            .iter()
            .filter(|r| r.right() <= right_win.rect[0] - 23.0)
            .count()
            >= 10,
        "expected text to flow into left column beside right window"
    );
    assert_eq!(runner.wake_state(now + 10_000.0), WorldWakeState::Idle);

    // 4. Move the window to the center -> text reflows into open margins beside and around it.
    let center_win = AnonymizedWindowRect {
        rect: [580.0, 160.0, 760.0, 680.0],
        ..left_win
    };
    now += 16.0;
    assert!(runner.set_window_rects(&[center_win]));
    runner.advance(now);
    runner.request_output_render(1, req.clone());
    runner.wait_idle();
    let center_snap = runner.latest_snapshot(1).expect("center-window snapshot");
    assert_eq!(center_snap.step_seq, 4);
    assert_background_decorations_clean(&center_snap.decorations);
    assert_zero_overlap_with_windows(&center_snap.decorations, [0.0, 0.0], &[center_win], 23.0);
    let center_runs = glyph_runs(&center_snap.decorations);
    let beside_left = center_runs
        .iter()
        .filter(|r| r.y >= 160.0 && r.y < 840.0 && r.right() <= 580.0)
        .count();
    let beside_right = center_runs
        .iter()
        .filter(|r| r.y >= 160.0 && r.y < 840.0 && r.x >= 1340.0)
        .count();
    assert!(
        beside_left >= 5 && beside_right >= 5,
        "expected lines in both open margins beside center window (left={beside_left}, right={beside_right})"
    );
    assert_eq!(runner.wake_state(now + 10_000.0), WorldWakeState::Idle);

    // 5. Close the window -> immediately restores the exact unobstructed spread.
    now += 16.0;
    assert!(runner.set_window_rects(&[]));
    runner.advance(now);
    runner.request_output_render(1, req);
    runner.wait_idle();
    let restored_snap = runner.latest_snapshot(1).expect("restored clear snapshot");
    assert_eq!(restored_snap.step_seq, 5);
    assert_snapshots_match(&clear_snap, &restored_snap);
    assert_eq!(runner.wake_state(now + 10_000.0), WorldWakeState::Idle);
}

#[test]
fn letterpress_multi_output_and_hidpi_2x_scale_cleanly() {
    let worker = worker();
    let mut probe = cpu_probe();
    let factory = prepare_shipped_bundle("letterpress", &worker, &mut probe)
        .unwrap()
        .world_module
        .unwrap();

    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(active_policy(
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
    ));
    runner.install(Some(factory));

    // Three displays: left negative-origin output, primary center output, right secondary output.
    let out_left = output_req([-1920.0, 0.0], [1920.0, 1080.0], 1.0);
    let out_center = output_req([0.0, 0.0], [1920.0, 1080.0], 1.0);
    let out_right = output_req([1920.0, 0.0], [1920.0, 1080.0], 1.0);

    // Window exclusively on right output + window straddling left/center boundary.
    let wins = [
        AnonymizedWindowRect {
            id: 1,
            rect: [2080.0, 120.0, 760.0, 720.0],
            focused: true,
        },
        AnonymizedWindowRect {
            id: 2,
            rect: [-400.0, 160.0, 820.0, 620.0],
            focused: false,
        },
    ];
    assert!(runner.set_window_rects(&wins));
    runner.advance(0.0);
    runner.request_output_render(1, out_left.clone());
    runner.request_output_render(2, out_center.clone());
    runner.request_output_render(3, out_right.clone());
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);

    let snap_left = runner.latest_snapshot(1).expect("left output snapshot");
    let snap_center = runner.latest_snapshot(2).expect("center output snapshot");
    let snap_right = runner.latest_snapshot(3).expect("right output snapshot");

    assert_background_decorations_clean(&snap_left.decorations);
    assert_background_decorations_clean(&snap_center.decorations);
    assert_background_decorations_clean(&snap_right.decorations);

    assert_zero_overlap_with_windows(&snap_left.decorations, [-1920.0, 0.0], &wins, 23.0);
    assert_zero_overlap_with_windows(&snap_center.decorations, [0.0, 0.0], &wins, 23.0);
    assert_zero_overlap_with_windows(&snap_right.decorations, [1920.0, 0.0], &wins, 23.0);

    // Each display's geometry differs because the windows sit in different local positions.
    assert_ne!(
        glyph_runs(&snap_center.decorations),
        glyph_runs(&snap_right.decorations)
    );

    // Display layout change event wakes the world cleanly and returns to Idle.
    assert!(runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 4,
        bounds: [0.0, 0.0, 1920.0, 1080.0],
        scale: 2.0,
    }));
    assert_eq!(runner.wake_state(16.0), WorldWakeState::Immediate);
    runner.advance(16.0);
    runner.wait_idle();
    assert_eq!(runner.wake_state(16.0), WorldWakeState::Idle);

    // 2x HiDPI scaling: logical [960, 540] at 1x vs 2x renders crisp 2x glyphs and ~4x inked pixels.
    runner.set_window_rects(&[]);
    runner.advance(32.0);
    runner.request_output_render(10, output_req([0.0, 0.0], [960.0, 540.0], 1.0));
    runner.request_output_render(11, output_req([0.0, 0.0], [960.0, 540.0], 2.0));
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);

    let snap_1x = runner.latest_snapshot(10).expect("1x snapshot");
    let snap_2x = runner.latest_snapshot(11).expect("2x snapshot");
    assert_background_decorations_clean(&snap_1x.decorations);
    assert_background_decorations_clean(&snap_2x.decorations);
    assert_eq!(snap_1x.decorations.len(), snap_2x.decorations.len());

    let build_tree = |snap: &OutputSnapshot, transform: Transform3D| -> SceneTree {
        let mut tree = SceneTree::new(SceneId(0x1e77));
        let mut children = Vec::with_capacity(snap.decorations.len());
        for dec in &snap.decorations {
            tree.upsert_node(dec.node.clone()).unwrap();
            children.push(dec.node.id);
        }
        let root_id = NodeId(1);
        tree.upsert_node(SceneNode::new(
            root_id,
            NodeKind::Group {
                transform,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children,
            },
        ))
        .unwrap();
        tree.set_root(Some(root_id)).unwrap();
        tree
    };

    let count_ink = |pixels: &[u8]| -> usize {
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| {
                // Distinct from warm cream paper (#f7ebcf).
                (i32::from(px[0]) - 247).abs()
                    + (i32::from(px[1]) - 235).abs()
                    + (i32::from(px[2]) - 207).abs()
                    > 36
            })
            .count()
    };

    let tree_1x = build_tree(&snap_1x, Transform3D::IDENTITY);
    let tree_2x = build_tree(&snap_2x, Transform3D::scale(2.0, 2.0, 1.0));
    let ctx = FrameEvalContext::default();

    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let mut r1 = SceneRenderer::with_tier(tier, renderer_config(100))
            .unwrap_or_else(|e| panic!("tier {tier:?} unavailable: {e:#}"));
        let f1 = r1.render_scene(&tree_1x, &ctx, [960, 540]).unwrap();
        assert_eq!(
            r1.atlas().missing_glyphs(),
            0,
            "{tier:?}: 1x frame 1 must rasterize all glyphs with zero misses"
        );
        let ink_1x = count_ink(&f1.pixels);
        assert!(
            ink_1x > 2_000,
            "{tier:?}: expected substantial letterpress ink at 1x, got {ink_1x}"
        );

        let mut r2 = SceneRenderer::with_tier(tier, renderer_config(200))
            .unwrap_or_else(|e| panic!("tier {tier:?} unavailable: {e:#}"));
        let f2 = r2.render_scene(&tree_2x, &ctx, [1920, 1080]).unwrap();
        assert_eq!(
            r2.atlas().missing_glyphs(),
            0,
            "{tier:?}: 2x frame 1 must rasterize all HiDPI glyphs with zero misses"
        );
        let ink_2x = count_ink(&f2.pixels);
        let area_ratio = ink_2x as f32 / ink_1x.max(1) as f32;
        assert!(
            (3.2..=4.8).contains(&area_ratio),
            "{tier:?}: 2x HiDPI should render ~4x inked pixels (1x={ink_1x}, 2x={ink_2x}, ratio={area_ratio:.2})"
        );
    }
}

#[test]
fn letterpress_overrides_silence_zero_idle_wakeups_and_resume_cleanly() {
    let worker = worker();
    let mut probe = cpu_probe();
    let factory = prepare_shipped_bundle("letterpress", &worker, &mut probe)
        .unwrap()
        .world_module
        .unwrap();

    let normal_a11y = AccessibilityOverrides::default();
    let normal_policy = active_policy(normal_a11y, SandboxPlanePolicy::Normal);
    let req = output_req([0.0, 0.0], [1920.0, 1080.0], 1.0);

    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(normal_policy);
    runner.install(Some(factory));

    let win = AnonymizedWindowRect {
        id: 1,
        rect: [80.0, 120.0, 740.0, 680.0],
        focused: true,
    };
    runner.set_window_rects(&[win]);
    runner.advance(1_000.0);
    runner.request_output_render(1, req.clone());
    runner.wait_idle();
    let baseline = runner.latest_snapshot(1).expect("baseline snapshot");
    assert_background_decorations_clean(&baseline.decorations);
    assert_eq!(runner.wake_state(1_000.0), WorldWakeState::Idle);

    let mut clock_ms = 1_100.0;
    for (label, a11y, plane) in [
        (
            "reduce_motion",
            AccessibilityOverrides {
                reduce_motion: true,
                ..normal_a11y
            },
            SandboxPlanePolicy::Normal,
        ),
        (
            "high_contrast",
            AccessibilityOverrides {
                high_contrast: true,
                ..normal_a11y
            },
            SandboxPlanePolicy::Normal,
        ),
        (
            "screen_effects_off",
            AccessibilityOverrides {
                screen_effects_off: true,
                ..normal_a11y
            },
            SandboxPlanePolicy::Normal,
        ),
        (
            "ExclusiveLock",
            normal_a11y,
            SandboxPlanePolicy::ExclusiveLock,
        ),
    ] {
        clock_ms += 100.0;
        runner.set_policy(active_policy(a11y, plane));
        runner.advance(clock_ms);
        runner.request_output_render(1, req.clone());
        runner.wait_idle();
        assert_eq!(runner.quarantine_reason(), None, "{label}");

        let count = runner
            .latest_snapshot(1)
            .map_or(0, |snap| snap.decorations.len());
        assert_eq!(count, 0, "expected zero decorations under {label}");
        assert_eq!(
            runner.wake_state(clock_ms),
            WorldWakeState::Idle,
            "expected idle wake state under {label}"
        );

        let steps_while_off = runner.call_counts().steps;
        for _ in 0..50 {
            clock_ms += 16.0;
            runner.advance(clock_ms);
        }
        runner.wait_idle();
        assert_eq!(
            runner.call_counts().steps,
            steps_while_off,
            "{label} must burn zero idle steps"
        );

        // Clear override and confirm full typeset spread resumes cleanly.
        clock_ms += 100.0;
        runner.set_policy(normal_policy);
        runner.advance(clock_ms);
        runner.request_output_render(1, req.clone());
        runner.wait_idle();
        assert_eq!(runner.quarantine_reason(), None, "resume from {label}");
        let resumed = runner
            .latest_snapshot(1)
            .unwrap_or_else(|| panic!("expected resumed snapshot after {label}"));
        assert_snapshots_match(&baseline, &resumed);
        assert_eq!(
            runner.wake_state(clock_ms + 1_000.0),
            WorldWakeState::Idle,
            "must stay idle after resuming from {label}"
        );
    }

    // Window move during reduce_motion stays silent while active and shows the
    // updated reflowed spread as soon as reduce_motion clears.
    clock_ms += 100.0;
    runner.set_policy(active_policy(
        AccessibilityOverrides {
            reduce_motion: true,
            ..normal_a11y
        },
        SandboxPlanePolicy::Normal,
    ));
    let moved_win = AnonymizedWindowRect {
        rect: [1080.0, 120.0, 740.0, 680.0],
        ..win
    };
    runner.set_window_rects(&[moved_win]);
    runner.advance(clock_ms);
    runner.request_output_render(1, req.clone());
    runner.wait_idle();
    assert_eq!(
        runner.latest_snapshot(1).map_or(0, |s| s.decorations.len()),
        0
    );
    assert_eq!(runner.wake_state(clock_ms), WorldWakeState::Idle);

    clock_ms += 16.0;
    runner.set_policy(normal_policy);
    runner.advance(clock_ms);
    runner.request_output_render(1, req);
    runner.wait_idle();
    let resumed_moved = runner
        .latest_snapshot(1)
        .expect("resumed moved snapshot after reduce_motion");
    assert_background_decorations_clean(&resumed_moved.decorations);
    assert_zero_overlap_with_windows(&resumed_moved.decorations, [0.0, 0.0], &[moved_win], 23.0);
    assert_ne!(
        glyph_runs(&resumed_moved.decorations),
        glyph_runs(&baseline.decorations)
    );
    assert_eq!(runner.wake_state(clock_ms + 1_000.0), WorldWakeState::Idle);
}

#[test]
fn letterpress_sixty_four_windows_stress_never_quarantines_and_keeps_headroom() {
    let worker = worker();
    let mut probe = cpu_probe();
    let prepared = prepare_shipped_bundle("letterpress", &worker, &mut probe).unwrap();
    let declared_fuel = prepared
        .theme
        .bundle
        .as_ref()
        .and_then(|b| b.wasm.as_ref())
        .unwrap()
        .max_fuel_per_frame;
    let factory = prepared.world_module.unwrap();
    let normal = active_policy(
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
    );
    let req = output_req([0.0, 0.0], [1920.0, 1080.0], 1.0);

    // 1) 8x8 scattered non-contained grid across both columns (maximum fragmentation).
    let scattered_64: Vec<AnonymizedWindowRect> = (0..64u64)
        .map(|i| {
            let col = (i % 8) as f32;
            let row = (i / 8) as f32;
            AnonymizedWindowRect {
                id: 100 + i,
                rect: [340.0 + col * 170.0, 120.0 + row * 105.0, 72.0, 48.0],
                focused: i == 0,
            }
        })
        .collect();

    // 2) 64 staggered overlapping windows in reverse-x order across both columns.
    let reverse_cascade_64: Vec<AnonymizedWindowRect> = (0..64u64)
        .map(|i| {
            let rev = (63 - i) as f32;
            AnonymizedWindowRect {
                id: 200 + i,
                rect: [
                    330.0 + rev * 18.0,
                    110.0 + (i % 16) as f32 * 52.0,
                    220.0,
                    110.0,
                ],
                focused: i == 63,
            }
        })
        .collect();

    // 3) 64 narrow staggered bands down the spine leaving narrow margins on every row.
    let spine_64: Vec<AnonymizedWindowRect> = (0..64u64)
        .map(|i| {
            let y = 110.0 + (i as f32) * 13.0;
            let x = 660.0 + ((i * 37) % 520) as f32;
            AnonymizedWindowRect {
                id: 300 + i,
                rect: [x, y, 160.0, 28.0],
                focused: i == 32,
            }
        })
        .collect();

    // 4) 64 overlapping nested + off-page mix verifying page-bbox and containment pruning.
    let nested_mixed_64: Vec<AnonymizedWindowRect> = (0..64u64)
        .map(|i| {
            let rect = if i < 20 {
                [2100.0 + (i as f32) * 10.0, 100.0, 200.0, 200.0]
            } else if i < 44 {
                let inset = (i - 20) as f32 * 6.0;
                [
                    600.0 + inset,
                    200.0 + inset,
                    700.0 - 2.0 * inset,
                    600.0 - 2.0 * inset,
                ]
            } else {
                let k = (i - 44) as f32;
                [
                    350.0 + (k % 5.0) * 280.0,
                    120.0 + (k / 5.0) * 210.0,
                    110.0,
                    75.0,
                ]
            };
            AnonymizedWindowRect {
                id: 400 + i,
                rect,
                focused: i == 20,
            }
        })
        .collect();

    // 5) 15 deterministic pseudo-random 64-window layouts across the desktop.
    let mut random_layouts: Vec<(String, Vec<AnonymizedWindowRect>)> = Vec::with_capacity(19);
    random_layouts.push(("scattered_64".into(), scattered_64));
    random_layouts.push(("reverse_cascade_64".into(), reverse_cascade_64));
    random_layouts.push(("spine_64".into(), spine_64));
    random_layouts.push(("nested_mixed_64".into(), nested_mixed_64));
    for seed in 0..15u64 {
        let mut state = 0x5EED_6400_u64.wrapping_add(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut next_u32 = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 32) as u32
        };
        let wins = (0..64u64)
            .map(|i| {
                let w = 60.0 + (next_u32() % 220) as f32;
                let h = 36.0 + (next_u32() % 140) as f32;
                let x = 200.0 + (next_u32() % 1480) as f32;
                let y = 40.0 + (next_u32() % 880) as f32;
                AnonymizedWindowRect {
                    id: 1_000 + seed * 100 + i,
                    rect: [x, y, w, h],
                    focused: i == 0,
                }
            })
            .collect();
        random_layouts.push((format!("seeded_64_{seed}"), wins));
    }

    // Verify cold-start render before any world_step runs (triggers sync_edition inside render).
    let cold_runner = WorldVmRunner::spawn().unwrap();
    cold_runner.set_policy(normal);
    cold_runner.install(Some(factory.clone()));
    cold_runner.request_output_render(1, req.clone());
    cold_runner.wait_idle();
    assert_eq!(
        cold_runner.quarantine_reason(),
        None,
        "cold-start first render must not quarantine"
    );
    let cold_first_render_fuel = cold_runner
        .latest_snapshot(1)
        .expect("cold first render snapshot")
        .fuel_used;

    let mut worst_first_step = 0u64;
    let mut worst_first_render = 0u64;
    let mut worst_steady_render = 0u64;

    for (label, wins) in &random_layouts {
        // Fresh runner & fresh WASM instance for every 64-window scenario.
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(normal);
        runner.install(Some(factory.clone()));
        assert!(runner.set_window_rects(wins));
        runner.advance(0.0);
        runner.request_output_render(1, req.clone());
        runner.wait_idle();
        assert_eq!(
            runner.quarantine_reason(),
            None,
            "64-window scenario {label} quarantined on first render"
        );
        let step_fuel = runner.step_fuel_used();
        let snap1 = runner
            .latest_snapshot(1)
            .unwrap_or_else(|| panic!("{label}: missing first snapshot"));
        worst_first_step = worst_first_step.max(step_fuel);
        worst_first_render = worst_first_render.max(snap1.fuel_used);
        assert_zero_overlap_with_windows(&snap1.decorations, [0.0, 0.0], wins, 23.0);

        // Shift every window and verify steady-state re-layout fuel and zero overlap.
        let shifted: Vec<AnonymizedWindowRect> = wins
            .iter()
            .map(|w| AnonymizedWindowRect {
                rect: [w.rect[0] + 12.0, w.rect[1] + 8.0, w.rect[2], w.rect[3]],
                ..*w
            })
            .collect();
        assert!(runner.set_window_rects(&shifted));
        runner.advance(16.0);
        runner.request_output_render(1, req.clone());
        runner.wait_idle();
        assert_eq!(
            runner.quarantine_reason(),
            None,
            "64-window scenario {label} quarantined on steady render"
        );
        let snap2 = runner
            .latest_snapshot(1)
            .unwrap_or_else(|| panic!("{label}: missing steady snapshot"));
        worst_steady_render = worst_steady_render.max(snap2.fuel_used);
        assert_zero_overlap_with_windows(&snap2.decorations, [0.0, 0.0], &shifted, 23.0);
        assert_eq!(runner.wake_state(100.0), WorldWakeState::Idle);
    }

    println!(
        "letterpress 64-window stress (19 layouts): cold_first_render={cold_first_render_fuel}, worst_first_step={worst_first_step}, worst_first_render={worst_first_render}, worst_steady_render={worst_steady_render}, budget={declared_fuel}"
    );
    let peak = cold_first_render_fuel
        .max(worst_first_step)
        .max(worst_first_render)
        .max(worst_steady_render);
    assert!(
        peak * 2 <= declared_fuel,
        "expected >=2x headroom on worst-case 64-window fuel (peak={peak}, declared={declared_fuel})"
    );
}

#[test]
fn letterpress_clears_desktop_icon_rail_and_matches_legacy_typography() {
    let worker = worker();
    let mut probe = cpu_probe();
    let factory = prepare_shipped_bundle("letterpress", &worker, &mut probe)
        .unwrap()
        .world_module
        .unwrap();

    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(active_policy(
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
    ));
    runner.install(Some(factory));
    runner.advance(0.0);

    // Every desktop resolution from 1280x720 through 1920x1080 (including 1366x768)
    // must keep all text and stationery strictly clear of the left 128 px icon rail.
    for (idx, [w, h]) in [
        [1280.0f32, 720.0],
        [1366.0, 768.0],
        [1440.0, 900.0],
        [1600.0, 900.0],
        [1920.0, 1080.0],
    ]
    .into_iter()
    .enumerate()
    {
        let out_id = idx as u32 + 1;
        runner.request_output_render(out_id, output_req([0.0, 0.0], [w, h], 1.0));
        runner.wait_idle();
        assert_eq!(runner.quarantine_reason(), None, "{w}x{h}");
        let snap = runner
            .latest_snapshot(out_id)
            .unwrap_or_else(|| panic!("missing snapshot for {w}x{h}"));
        assert_background_decorations_clean(&snap.decorations);

        let runs = glyph_runs(&snap.decorations);
        assert!(
            runs.len() >= 12,
            "{w}x{h}: expected full edition text runs, got {}",
            runs.len()
        );
        for rect in &runs {
            assert!(
                rect.x >= 128.0,
                "{w}x{h}: text glyph run {rect:?} encroaches into left 128 px desktop icon rail"
            );
        }
        for dec in &snap.decorations {
            let bounds = dec.node.kind.local_bounds().unwrap();
            assert!(
                bounds.x >= 128.0,
                "{w}x{h}: decoration {bounds:?} encroaches into left 128 px desktop icon rail"
            );
        }
    }

    // Verify legacy typography scales on 1920x1080:
    // - Left running head at pitch (33.0 px)
    // - Drop cap at 0.91 * (3 * pitch) = 90.09 px
    // - Body lines at 22.0 px
    let full_snap = runner.latest_snapshot(5).expect("1920x1080 snapshot");
    let mut saw_left_head_33 = false;
    let mut saw_drop_cap_90 = false;
    let mut body_line_count = 0usize;
    let mut body_glyph_count = 0usize;
    for dec in &full_snap.decorations {
        if let NodeKind::GlyphRun {
            font_size_px,
            glyphs,
            ..
        } = &dec.node.kind
        {
            if (*font_size_px - 33.0).abs() < 0.2 {
                saw_left_head_33 = true;
            } else if (*font_size_px - 3.0 * 33.0 * 0.91).abs() < 0.2 {
                saw_drop_cap_90 = true;
            } else if (*font_size_px - 22.0).abs() < 0.01 {
                body_line_count += 1;
                body_glyph_count += glyphs.len();
            }
        }
    }
    assert!(
        saw_left_head_33,
        "expected left running head at legacy 33 px pitch size"
    );
    assert!(
        saw_drop_cap_90,
        "expected illuminated drop cap at legacy 0.91x plate height (~90.09 px)"
    );
    assert!(
        body_line_count >= 10 && body_glyph_count >= 450,
        "expected full edition body lines at 22 px (lines={body_line_count}, glyphs={body_glyph_count})"
    );
}

//! Deterministic tests for the Theme Bundles 2.0 WebAssembly sandbox,
//! `"seeddesk_theme_v1"` host interface, and hard anti-UI-spoofing guard.

use seeddesk_scene::{
    BoxFill, ColorRgba, ControlAnchor, CornerSpec, NodeId, NodeKind, PositionedGlyph, RectF,
    ResourceId, SceneId, SceneNode, SceneTree, ShaderId, ShownLine, ShownTextMeta, SurfaceId,
    TileCacheHint, Transform3D,
};

use super::*;
use crate::sandbox::runner::{ModuleTickRequest, RunnerTestHooks, ThemeModuleRunner};
use crate::test_support::solid_box;
use crate::test_support::wasm::{
    call_emit_image_const, call_emit_material_pass_const as emit_mat_pass,
    call_emit_sdf_box_const as emit_sdf_box, import_emit_group, import_emit_image_asset,
    import_emit_material_pass, import_emit_mesh3d_quad, import_emit_sdf_box, op_call, op_drop,
    op_f32_add, op_f32_const, op_f32_demote_f64, op_i32_const, op_i64_const, op_local_get,
    op_local_set, run_module, ValType, WasmBuilder, INFINITE_LOOP,
};
use crate::wgsl::ShaderCostReport;
use crate::AccessibilityOverrides;

#[allow(clippy::too_many_arguments)]
fn call_emit_sdf_box_const(
    fn_idx: u32,
    parent_id: i64,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    rgba: [f32; 4],
    layer: DecorationLayer,
    body: &mut Vec<u8>,
) {
    emit_sdf_box(
        fn_idx,
        parent_id,
        x,
        y,
        w,
        h,
        radius,
        rgba,
        layer as i32,
        body,
    );
}

#[allow(clippy::too_many_arguments)]
fn call_emit_material_pass_const(
    fn_idx: u32,
    shader_id: i64,
    rect: [f32; 4],
    ping_pong_id: i64,
    layer: DecorationLayer,
    body: &mut Vec<u8>,
) {
    emit_mat_pass(fn_idx, shader_id, rect, [0.0; 4], ping_pong_id, layer, body);
}

#[test]
fn preserved_run_fuel_bounded_noop_handles_finite_and_infinite_modules() {
    match run_fuel_bounded_noop(&run_module(vec![0x01]), 5_000).unwrap() {
        Outcome::Finished { fuel_left } => {
            assert!(fuel_left < 5_000 && fuel_left > 4_000, "{fuel_left}");
        }
        other => panic!("expected Finished, got {other:?}"),
    }

    assert_eq!(
        run_fuel_bounded_noop(&run_module(INFINITE_LOOP.to_vec()), 5_000).unwrap(),
        Outcome::OutOfFuel
    );
}

#[test]
fn valid_theme_wasm_emits_sanitized_decorations_in_reserved_id_range() {
    let mut b = WasmBuilder::default();
    let fn_time = b.import_func(HOST_MODULE_NAME, "host_time_ms", &[], &[ValType::F64]);
    let fn_px = b.import_func(HOST_MODULE_NAME, "host_pointer_x", &[], &[ValType::F32]);
    let fn_sdf = import_emit_sdf_box(&mut b);
    let fn_mat = import_emit_material_pass(&mut b);
    let fn_mesh = import_emit_mesh3d_quad(&mut b);

    let mut body = Vec::new();
    op_i64_const(0, &mut body);
    op_call(fn_px, &mut body);
    op_call(fn_time, &mut body);
    op_f32_demote_f64(&mut body);
    op_f32_const(80.0, &mut body);
    op_f32_const(40.0, &mut body);
    op_f32_const(6.0, &mut body);
    op_f32_const(0.25, &mut body);
    op_f32_const(0.5, &mut body);
    op_f32_const(0.75, &mut body);
    op_f32_const(1.5, &mut body); // clamped to 1.0
    op_i32_const(DecorationLayer::Background as i32, &mut body);
    op_call(fn_sdf, &mut body);
    op_drop(&mut body);

    emit_mat_pass(
        fn_mat,
        42,
        [0.0, 0.0, 320.0, 180.0],
        [1.0, 2.0, 3.0, 4.0],
        7,
        DecorationLayer::Background,
        &mut body,
    );

    op_i64_const(0, &mut body);
    op_f32_const(20.0, &mut body);
    op_f32_const(30.0, &mut body);
    op_f32_const(100.0, &mut body);
    op_f32_const(60.0, &mut body);
    op_f32_const(12.0, &mut body);
    op_f32_const(0.15, &mut body);
    op_f32_const(-0.1, &mut body);
    op_f32_const(0.9, &mut body);
    op_f32_const(0.8, &mut body);
    op_f32_const(0.7, &mut body);
    op_f32_const(1.0, &mut body);
    op_i32_const(DecorationLayer::WindowChromeDecoration as i32, &mut body);
    op_call(fn_mesh, &mut body);
    op_drop(&mut body);

    // 4. Invalid negative-width box must be refused silently (returns 0, not emitted).
    call_emit_sdf_box_const(
        fn_sdf,
        0,
        0.0,
        0.0,
        -10.0,
        10.0,
        0.0,
        [1.0, 1.0, 1.0, 1.0],
        DecorationLayer::Background,
        &mut body,
    );
    op_drop(&mut body);

    b.add_func(&[], &[], &[], body, Some("tick"));

    let mut ev_body = Vec::new();
    op_i64_const(0, &mut ev_body);
    op_local_get(1, &mut ev_body); // x
    op_local_get(2, &mut ev_body); // y
    op_f32_const(24.0, &mut ev_body);
    op_f32_const(24.0, &mut ev_body);
    op_f32_const(4.0, &mut ev_body);
    op_f32_const(1.0, &mut ev_body);
    op_f32_const(0.4, &mut ev_body);
    op_f32_const(0.2, &mut ev_body);
    op_f32_const(0.9, &mut ev_body);
    op_i32_const(DecorationLayer::AmbientForeground as i32, &mut ev_body);
    op_call(fn_sdf, &mut ev_body);
    op_drop(&mut ev_body);
    b.add_func(
        &[
            ValType::I32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
        ],
        &[],
        &[],
        ev_body,
        Some("on_event"),
    );

    let config = ThemeSandboxConfig {
        allowed_materials: vec![SandboxMaterial {
            shader_id: ShaderId(42),
            declared_index: 0,
            ping_pong_id: Some(7),
            read_ping_pong_id: None,
            default_uniforms: [0.0; 16],
            living_background: false,
            kept_under_reduce_motion: false,
            ping_pong_scale: 1.0,
            ping_pong_format: crate::pass3d::PingPongFormat::Rgba8,
            quality_cost: 2,
            measured_cost: ShaderCostReport::default(),
        }],
        ..ThemeSandboxConfig::default()
    };
    let mut sandbox = ThemeSandbox::new(&b.finish(), config).unwrap();
    assert_eq!(sandbox.status(), &SandboxStatus::Ready);

    let input = SandboxFrameInput {
        time_ms: 125.0,
        dt_ms: 6.94,
        frame_seq: 9,
        pointer_pos: [350.0, 210.0],
        ..SandboxFrameInput::default()
    };
    let protected = HostProtectedZones::default();
    let res = sandbox.tick(&input, &protected);

    assert!(!res.quarantined);
    assert!(res.fuel_used > 0, "expected positive fuel_used");
    assert_eq!(
        res.fuel_used + res.fuel_remaining,
        sandbox.config().max_fuel_per_frame
    );
    assert_eq!(res.decorations.len(), 3);
    assert_eq!(res.stats.kept, 3);

    for dec in &res.decorations {
        assert!(
            dec.node.id.0 >= SANDBOX_NODE_ID_BASE,
            "node id {:?} must be in sandbox reserved range",
            dec.node.id
        );
    }

    match &res.decorations[0].node.kind {
        NodeKind::SdfBox {
            bounds,
            corners,
            fill,
            ..
        } => {
            assert_eq!(*bounds, RectF::new(350.0, 125.0, 80.0, 40.0));
            assert_eq!(*corners, [CornerSpec::Radius(6.0); 4]);
            assert_eq!(*fill, BoxFill::Solid(ColorRgba([0.25, 0.5, 0.75, 1.0])));
        }
        other => panic!("expected SdfBox, got {other:?}"),
    }

    match &res.decorations[1].node.kind {
        NodeKind::MaterialPass {
            shader_id,
            uniforms,
            ping_pong_id,
            quality_cost,
            ..
        } => {
            assert_eq!(*shader_id, ShaderId(42));
            assert_eq!(&uniforms[..4], &[1.0, 2.0, 3.0, 4.0]);
            assert_eq!(*ping_pong_id, Some(7));
            assert_eq!(*quality_cost, 2, "the material's declared cost");
        }
        other => panic!("expected MaterialPass, got {other:?}"),
    }

    match &res.decorations[2].node.kind {
        NodeKind::Mesh3D {
            vertices,
            indices,
            material,
            ..
        } => {
            assert_eq!(vertices.len(), 4);
            assert_eq!(indices, &[0, 1, 2, 0, 2, 3]);
            assert_eq!(material.base_color, ColorRgba([0.9, 0.8, 0.7, 1.0]));
        }
        other => panic!("expected Mesh3D, got {other:?}"),
    }

    let ev = sandbox.dispatch_event(1, 512.0, 256.0, 0.0, 0.0, &input, &protected);
    assert!(!ev.quarantined);
    assert!(ev.fuel_used > 0);
    assert_eq!(ev.decorations.len(), 1);
    assert_eq!(ev.decorations[0].layer, DecorationLayer::AmbientForeground);
    assert_eq!(
        ev.decorations[0].node.kind.local_bounds(),
        Some(RectF::new(512.0, 256.0, 24.0, 24.0))
    );
}

#[test]
fn infinite_loop_hits_out_of_fuel_quarantines_and_discards_partial_output() {
    let mut b = WasmBuilder::default();
    let fn_sdf = import_emit_sdf_box(&mut b);

    let mut body = Vec::new();
    call_emit_sdf_box_const(
        fn_sdf,
        0,
        10.0,
        10.0,
        50.0,
        50.0,
        0.0,
        [1.0, 0.0, 0.0, 1.0],
        DecorationLayer::Background,
        &mut body,
    );
    op_drop(&mut body);
    // Infinite loop: loop br 0 end
    body.extend_from_slice(&[0x03, 0x40, 0x0C, 0x00, 0x0B]);
    b.add_func(&[], &[], &[], body, Some("tick"));

    let cfg = ThemeSandboxConfig {
        max_fuel_per_frame: 10_000,
        ..ThemeSandboxConfig::default()
    };
    let mut sandbox = ThemeSandbox::new(&b.finish(), cfg).unwrap();
    let input = SandboxFrameInput::default();
    let protected = HostProtectedZones::default();

    let first = sandbox.tick(&input, &protected);
    assert!(first.quarantined);
    assert!(
        first.decorations.is_empty(),
        "partial output before OutOfFuel must be discarded"
    );
    assert!(matches!(
        sandbox.status(),
        SandboxStatus::Quarantined { reason } if reason.contains("fuel")
    ));

    let second = sandbox.tick(&input, &protected);
    assert!(second.quarantined);
    assert_eq!(second.fuel_used, 0);
    assert_eq!(second.fuel_remaining, 0);
    assert!(second.decorations.is_empty());
}

#[test]
fn memory_bombs_over_cap_are_refused_cleanly() {
    // 4a. Declaring > 16 MiB initial memory (257 pages = 16 MiB + 64 KiB) fails instantiation.
    let mut initial_bomb = WasmBuilder::default();
    initial_bomb.add_memory(257, None);
    initial_bomb.add_func(&[], &[], &[], vec![0x01], Some("tick"));
    assert!(
        ThemeSandbox::new(&initial_bomb.finish(), ThemeSandboxConfig::default()).is_err(),
        "declaring >16 MiB initial linear memory must fail instantiation"
    );

    // 4b. Declaring 1 page and calling memory.grow(300) past 16 MiB cap is refused:
    // memory.grow returns -1 (no allocation occurs), and if the module still
    // writes into the unallocated region it traps and quarantines cleanly.
    let mut grow_bomb = WasmBuilder::default();
    grow_bomb.add_memory(1, None);
    let fn_sdf = import_emit_sdf_box(&mut grow_bomb);
    let mut body = Vec::new();
    // Try to grow by 300 pages (> 16 MiB). If grow != -1, emit a box (must NOT happen!).
    op_i32_const(300, &mut body);
    body.extend_from_slice(&[0x40, 0x00]); // memory.grow 0
    op_i32_const(-1, &mut body);
    body.push(0x47); // i32.ne
    body.extend_from_slice(&[0x04, 0x40]); // if (grow != -1)
    call_emit_sdf_box_const(
        fn_sdf,
        0,
        0.0,
        0.0,
        10.0,
        10.0,
        0.0,
        [1.0, 0.0, 0.0, 1.0],
        DecorationLayer::Background,
        &mut body,
    );
    op_drop(&mut body);
    body.push(0x0B); // end if
    grow_bomb.add_func(&[], &[], &[], body, Some("tick"));

    let mut sandbox =
        ThemeSandbox::new(&grow_bomb.finish(), ThemeSandboxConfig::default()).unwrap();
    let res = sandbox.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    assert!(!res.quarantined);
    assert!(
        res.decorations.is_empty(),
        "memory.grow(300) must return -1 (refused)"
    );

    let mut oob_after_grow = WasmBuilder::default();
    oob_after_grow.add_memory(1, None);
    let mut oob_body = Vec::new();
    op_i32_const(300, &mut oob_body);
    oob_body.extend_from_slice(&[0x40, 0x00]); // memory.grow 0 -> -1
    op_drop(&mut oob_body);
    op_i32_const(MEMORY_LIMIT_BYTES as i32, &mut oob_body);
    op_i32_const(0x1234, &mut oob_body);
    oob_body.extend_from_slice(&[0x36, 0x02, 0x00]); // i32.store align=2 offset=0
    oob_after_grow.add_func(&[], &[], &[], oob_body, Some("tick"));

    let mut oob_sandbox =
        ThemeSandbox::new(&oob_after_grow.finish(), ThemeSandboxConfig::default()).unwrap();
    let oob_res = oob_sandbox.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    assert!(oob_res.quarantined);
    assert!(oob_res.decorations.is_empty());
}

#[test]
fn unauthorized_wasi_import_is_rejected_at_instantiation() {
    let mut b = WasmBuilder::default();
    let fd_write = b.import_func(
        "wasi_snapshot_preview1",
        "fd_write",
        &[ValType::I32, ValType::I32, ValType::I32, ValType::I32],
        &[ValType::I32],
    );
    let mut body = Vec::new();
    op_i32_const(1, &mut body);
    op_i32_const(0, &mut body);
    op_i32_const(0, &mut body);
    op_i32_const(0, &mut body);
    op_call(fd_write, &mut body);
    op_drop(&mut body);
    b.add_func(&[], &[], &[], body, Some("tick"));

    let err = ThemeSandbox::new(&b.finish(), ThemeSandboxConfig::default())
        .err()
        .expect("WASI import must fail instantiation");
    assert!(
        format!("{err:#}").contains("wasi_snapshot_preview1"),
        "{err:#}"
    );
}

#[test]
fn exclusive_lock_plane_never_invokes_wasm() {
    // Module would immediately trap with `unreachable` if invoked.
    let mut b = WasmBuilder::default();
    b.add_func(&[], &[], &[], vec![0x00], Some("tick"));

    let mut sandbox = ThemeSandbox::new(&b.finish(), ThemeSandboxConfig::default()).unwrap();
    let input = SandboxFrameInput {
        plane_policy: SandboxPlanePolicy::ExclusiveLock,
        ..SandboxFrameInput::default()
    };
    let res = sandbox.tick(&input, &HostProtectedZones::default());
    assert!(!res.quarantined, "WASM must not have been invoked");
    assert_eq!(sandbox.status(), &SandboxStatus::Ready);
    assert_eq!(res.fuel_used, 0);
    assert!(res.decorations.is_empty());
    assert!(res.stats.suppressed_by_exclusive_plane);
}

#[test]
fn anti_spoofing_strips_overlapping_decorations_and_preserves_safe_ones() {
    let mut tree = SceneTree::new(SceneId(1));
    tree.upsert_node(SceneNode::new(
        NodeId(2),
        NodeKind::GlyphRun {
            bounds: RectF::new(10.0, 20.0, 120.0, 24.0),
            origin: [10.0, 38.0],
            color: ColorRgba::WHITE,
            font_id: 1,
            font_size_px: 16.0,
            glyphs: vec![PositionedGlyph {
                glyph_id: 65,
                x: 0.0,
                y: 0.0,
                advance: 10.0,
            }],
            shown_line: Some(ShownLine {
                text: "Approve action?".into(),
                baseline: 38.0,
                bounds: RectF::new(10.0, 20.0, 120.0, 24.0),
                language: Some("en".into()),
            }),
        },
    ))
    .unwrap();
    tree.upsert_node(SceneNode::new(
        NodeId(3),
        NodeKind::ControlAnchorNode {
            control_id: "approve-btn".into(),
            role: "push button".into(),
            name: "Approve".into(),
            bounds: RectF::new(10.0, 60.0, 90.0, 32.0),
            source: None,
        },
    ))
    .unwrap();
    tree.upsert_node(SceneNode::new(
        NodeId(4),
        NodeKind::ExternalSurface {
            bounds: RectF::new(300.0, 100.0, 300.0, 180.0),
            surface_id: SurfaceId(7),
            buffer_id: 1,
            source_rect: RectF::EMPTY,
            opacity: 1.0,
            color_description_id: None,
        },
    ))
    .unwrap();
    tree.upsert_node(SceneNode::new(
        NodeId(1),
        NodeKind::Group {
            transform: Transform3D::translation(100.0, 100.0, 0.0),
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Auto,
            children: vec![NodeId(2), NodeId(3), NodeId(4)],
        },
    ))
    .unwrap();
    tree.set_root(Some(NodeId(1))).unwrap();

    // Host text is at world (110, 120, 120x24); control hit area at world
    // (110, 160, 90x32); a client window (the Mutator, say, with an approval
    // card) at world (400, 200, 300x180).
    let mut protected = HostProtectedZones::from_scene_tree(&tree);
    let kinds: Vec<ProtectedZoneKind> = protected.zones.iter().map(|zone| zone.kind).collect();
    assert_eq!(
        kinds,
        vec![
            ProtectedZoneKind::HostText,
            ProtectedZoneKind::ControlHitArea,
            ProtectedZoneKind::ClientWindow,
        ]
    );
    assert_eq!(
        protected.zones[2].bounds,
        RectF::new(400.0, 200.0, 300.0, 180.0)
    );
    // An overlay surface the renderer adds from the frame's live surfaces.
    protected.push(
        ProtectedZoneKind::SystemOverlay,
        RectF::new(800.0, 100.0, 260.0, 140.0),
    );

    let mut b = WasmBuilder::default();
    let fn_group = import_emit_group(&mut b);
    let fn_sdf = import_emit_sdf_box(&mut b);
    let mut body = Vec::new();

    call_emit_sdf_box_const(
        fn_sdf,
        0,
        420.0,
        220.0,
        200.0,
        100.0,
        8.0,
        [0.1, 0.8, 0.2, 1.0],
        DecorationLayer::AmbientForeground,
        &mut body,
    );
    op_drop(&mut body);

    call_emit_sdf_box_const(
        fn_sdf,
        0,
        810.0,
        110.0,
        100.0,
        50.0,
        0.0,
        [1.0, 0.0, 0.0, 1.0],
        DecorationLayer::WindowChromeDecoration,
        &mut body,
    );
    op_drop(&mut body);

    // 3. Spoof overlapping tree-derived GlyphRun via translated Group -> BOTH child and emptied Group STRIPPED!
    op_f32_const(100.0, &mut body);
    op_f32_const(100.0, &mut body);
    op_f32_const(0.0, &mut body);
    op_f32_const(1.0, &mut body);
    op_i32_const(DecorationLayer::AmbientForeground as i32, &mut body);
    op_call(fn_group, &mut body);
    op_local_set(0, &mut body); // local 0 = group_id

    op_local_get(0, &mut body);
    op_f32_const(15.0, &mut body);
    op_f32_const(22.0, &mut body);
    op_f32_const(50.0, &mut body);
    op_f32_const(20.0, &mut body);
    op_f32_const(0.0, &mut body);
    op_f32_const(0.0, &mut body);
    op_f32_const(0.0, &mut body);
    op_f32_const(0.0, &mut body);
    op_f32_const(1.0, &mut body);
    op_i32_const(DecorationLayer::AmbientForeground as i32, &mut body);
    op_call(fn_sdf, &mut body);
    op_drop(&mut body);

    call_emit_sdf_box_const(
        fn_sdf,
        0,
        1200.0,
        600.0,
        64.0,
        64.0,
        12.0,
        [0.4, 0.6, 1.0, 0.5],
        DecorationLayer::AmbientForeground,
        &mut body,
    );
    op_drop(&mut body);

    // 5. Background decoration behind the client window -> KEPT strictly on Background.
    call_emit_sdf_box_const(
        fn_sdf,
        0,
        400.0,
        200.0,
        300.0,
        180.0,
        0.0,
        [0.05, 0.05, 0.1, 1.0],
        DecorationLayer::Background,
        &mut body,
    );
    op_drop(&mut body);

    b.add_func(&[], &[], &[(1, ValType::I64)], body, Some("tick"));

    let mut sandbox = ThemeSandbox::new(&b.finish(), ThemeSandboxConfig::default()).unwrap();
    let res = sandbox.tick(&SandboxFrameInput::default(), &protected);

    assert!(!res.quarantined);
    assert_eq!(res.stats.stripped_spoof_overlap, 4); // 3 boxes + 1 emptied group
    assert_eq!(res.stats.kept, 2);
    assert_eq!(res.decorations.len(), 2);
    assert_eq!(res.decorations[0].layer, DecorationLayer::AmbientForeground);
    assert_eq!(
        res.decorations[0].node.kind.local_bounds(),
        Some(RectF::new(1200.0, 600.0, 64.0, 64.0))
    );
    assert_eq!(res.decorations[1].layer, DecorationLayer::Background);
}

#[test]
fn sanitize_decorations_strips_forbidden_kinds_bogus_ids_and_disallowed_layers() {
    let valid_id = |offset: u64| NodeId(SANDBOX_NODE_ID_BASE + offset);

    let mut smuggled_text_box = solid_box(
        valid_id(5).0,
        RectF::new(0.0, 0.0, 20.0, 20.0),
        ColorRgba::WHITE.0,
    );
    smuggled_text_box.shown_text = Some(ShownTextMeta {
        node: valid_id(5),
        text: "spoofed".into(),
        language: None,
    });

    let mut smuggled_anchor_box = solid_box(
        valid_id(6).0,
        RectF::new(0.0, 0.0, 20.0, 20.0),
        ColorRgba::WHITE.0,
    );
    smuggled_anchor_box.control_anchor = Some(ControlAnchor {
        node: valid_id(6),
        role: "push button".into(),
        name: "Fake".into(),
        bounds: RectF::new(0.0, 0.0, 20.0, 20.0),
    });

    let injected = vec![
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                valid_id(0),
                NodeKind::GlyphRun {
                    bounds: RectF::new(0.0, 0.0, 50.0, 20.0),
                    origin: [0.0, 16.0],
                    color: ColorRgba::WHITE,
                    font_id: 1,
                    font_size_px: 14.0,
                    glyphs: Vec::new(),
                    shown_line: None,
                },
            ),
        },
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                valid_id(1),
                NodeKind::ControlAnchorNode {
                    control_id: "fake".into(),
                    role: "button".into(),
                    name: "Fake".into(),
                    bounds: RectF::new(0.0, 0.0, 40.0, 20.0),
                    source: None,
                },
            ),
        },
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                valid_id(2),
                NodeKind::ExternalSurface {
                    bounds: RectF::new(0.0, 0.0, 40.0, 20.0),
                    surface_id: SurfaceId(1),
                    buffer_id: 1,
                    source_rect: RectF::EMPTY,
                    opacity: 1.0,
                    color_description_id: None,
                },
            ),
        },
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                valid_id(3),
                NodeKind::BackdropBlur {
                    bounds: RectF::new(0.0, 0.0, 40.0, 20.0),
                    corners: [CornerSpec::Square; 4],
                    blur_radius: 8.0,
                    tint: ColorRgba::TRANSPARENT,
                },
            ),
        },
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                NodeId(42),
                NodeKind::SdfBox {
                    bounds: RectF::new(0.0, 0.0, 10.0, 10.0),
                    corners: [CornerSpec::Square; 4],
                    fill: BoxFill::Solid(ColorRgba::WHITE),
                    border_width: 0.0,
                    border_color: ColorRgba::TRANSPARENT,
                    shadow: None,
                },
            ),
        },
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: smuggled_text_box,
        },
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: smuggled_anchor_box,
        },
        // Disallowed layer (only Background is allowed below)
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::AmbientForeground,
            parent_id: None,
            node: SceneNode::new(
                valid_id(7),
                NodeKind::SdfBox {
                    bounds: RectF::new(500.0, 500.0, 20.0, 20.0),
                    corners: [CornerSpec::Square; 4],
                    fill: BoxFill::Solid(ColorRgba::WHITE),
                    border_width: 0.0,
                    border_color: ColorRgba::TRANSPARENT,
                    shadow: None,
                },
            ),
        },
        EmittedDecoration {
            chrome_slot: None,
            material: crate::sandbox::MaterialPassTraits::default(),
            layer: DecorationLayer::Background,
            parent_id: None,
            node: SceneNode::new(
                valid_id(8),
                NodeKind::SdfBox {
                    bounds: RectF::new(10.0, 10.0, 20.0, 20.0),
                    corners: [CornerSpec::Square; 4],
                    fill: BoxFill::Solid(ColorRgba::WHITE),
                    border_width: 0.0,
                    border_color: ColorRgba::TRANSPARENT,
                    shadow: None,
                },
            ),
        },
    ];

    let (kept, stats) = sanitize_decorations(
        injected,
        &[DecorationLayer::Background],
        &HostProtectedZones::default(),
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
        [1920.0, 1080.0],
    );

    assert_eq!(stats.stripped_forbidden_kind, 7);
    assert_eq!(stats.stripped_disallowed_layer, 1);
    assert_eq!(stats.kept, 1);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].node.id, valid_id(8));
}

#[test]
fn unbreakable_accessibility_overrides_govern_sandbox_output() {
    let mut b = WasmBuilder::default();
    let fn_dt = b.import_func(HOST_MODULE_NAME, "host_dt_ms", &[], &[ValType::F32]);
    let fn_sdf = import_emit_sdf_box(&mut b);
    let fn_mat = import_emit_material_pass(&mut b);

    let mut body = Vec::new();
    // 1. Background SdfBox whose width = 50.0 + host_dt_ms() so we observe host_dt_ms().
    op_i64_const(0, &mut body);
    op_f32_const(10.0, &mut body);
    op_f32_const(10.0, &mut body);
    op_f32_const(50.0, &mut body);
    op_call(fn_dt, &mut body);
    op_f32_add(&mut body);
    op_f32_const(20.0, &mut body);
    op_f32_const(0.0, &mut body);
    op_f32_const(0.5, &mut body);
    op_f32_const(0.5, &mut body);
    op_f32_const(0.5, &mut body);
    op_f32_const(1.0, &mut body);
    op_i32_const(DecorationLayer::Background as i32, &mut body);
    op_call(fn_sdf, &mut body);
    op_drop(&mut body);

    call_emit_material_pass_const(
        fn_mat,
        1,
        [0.0, 0.0, 100.0, 100.0],
        0,
        DecorationLayer::Background,
        &mut body,
    );

    call_emit_sdf_box_const(
        fn_sdf,
        0,
        200.0,
        200.0,
        30.0,
        30.0,
        4.0,
        [1.0, 1.0, 0.0, 0.8],
        DecorationLayer::AmbientForeground,
        &mut body,
    );
    op_drop(&mut body);

    b.add_func(&[], &[], &[], body, Some("tick"));

    let config = ThemeSandboxConfig {
        allowed_materials: vec![SandboxMaterial {
            shader_id: ShaderId(1),
            declared_index: 0,
            ping_pong_id: None,
            read_ping_pong_id: None,
            default_uniforms: [0.0; 16],
            living_background: false,
            kept_under_reduce_motion: false,
            ping_pong_scale: 1.0,
            ping_pong_format: crate::pass3d::PingPongFormat::Rgba8,
            quality_cost: 1,
            measured_cost: ShaderCostReport::default(),
        }],
        ..ThemeSandboxConfig::default()
    };
    let mut sandbox = ThemeSandbox::new(&b.finish(), config).unwrap();
    let protected = HostProtectedZones::default();

    let baseline = sandbox.tick(
        &SandboxFrameInput {
            dt_ms: 8.5,
            ..SandboxFrameInput::default()
        },
        &protected,
    );
    assert_eq!(baseline.decorations.len(), 3);
    assert_eq!(
        baseline.decorations[0].node.kind.local_bounds(),
        Some(RectF::new(10.0, 10.0, 58.5, 20.0))
    );

    // 9a. high_contrast suppresses all output without even invoking WASM.
    let hc = sandbox.tick(
        &SandboxFrameInput {
            dt_ms: 8.5,
            accessibility: AccessibilityOverrides {
                high_contrast: true,
                reduce_motion: false,
                screen_effects_off: false,
            },
            ..SandboxFrameInput::default()
        },
        &protected,
    );
    assert_eq!(hc.fuel_used, 0);
    assert!(hc.decorations.is_empty());
    assert_eq!(hc.stats.suppressed_by_accessibility, 1);

    let seo = sandbox.tick(
        &SandboxFrameInput {
            dt_ms: 8.5,
            accessibility: AccessibilityOverrides {
                high_contrast: false,
                reduce_motion: false,
                screen_effects_off: true,
            },
            ..SandboxFrameInput::default()
        },
        &protected,
    );
    assert_eq!(seo.decorations.len(), 1);
    assert_eq!(seo.stats.suppressed_by_accessibility, 2);
    assert!(matches!(
        seo.decorations[0].node.kind,
        NodeKind::SdfBox { .. }
    ));

    let rm = sandbox.tick(
        &SandboxFrameInput {
            dt_ms: 8.5,
            accessibility: AccessibilityOverrides {
                high_contrast: false,
                reduce_motion: true,
                screen_effects_off: false,
            },
            ..SandboxFrameInput::default()
        },
        &protected,
    );
    assert_eq!(rm.decorations.len(), 1);
    assert_eq!(rm.stats.suppressed_by_accessibility, 2);
    assert_eq!(
        rm.decorations[0].node.kind.local_bounds(),
        Some(RectF::new(10.0, 10.0, 50.0, 20.0)),
        "host_dt_ms() must return 0.0 when reduce_motion is active"
    );
}

#[test]
fn shader_and_resource_allowlists_refuse_undeclared_ids() {
    let mut b = WasmBuilder::default();
    let fn_img = import_emit_image_asset(&mut b);
    let fn_mat = import_emit_material_pass(&mut b);

    let mut body = Vec::new();
    call_emit_image_const(fn_img, 10, &mut body);
    call_emit_image_const(fn_img, 99, &mut body);
    call_emit_material_pass_const(
        fn_mat,
        7,
        [0.0, 0.0, 64.0, 64.0],
        0,
        DecorationLayer::Background,
        &mut body,
    );
    call_emit_material_pass_const(
        fn_mat,
        77,
        [0.0, 0.0, 64.0, 64.0],
        0,
        DecorationLayer::Background,
        &mut body,
    );

    b.add_func(&[], &[], &[], body, Some("tick"));

    let cfg = ThemeSandboxConfig {
        allowed_materials: vec![SandboxMaterial {
            shader_id: ShaderId(7),
            declared_index: 0,
            ping_pong_id: None,
            read_ping_pong_id: None,
            default_uniforms: [0.0; 16],
            living_background: false,
            kept_under_reduce_motion: false,
            ping_pong_scale: 1.0,
            ping_pong_format: crate::pass3d::PingPongFormat::Rgba8,
            quality_cost: 1,
            measured_cost: ShaderCostReport::default(),
        }],
        allowed_resource_ids: vec![ResourceId(10)],
        ..ThemeSandboxConfig::default()
    };
    let mut sandbox = ThemeSandbox::new(&b.finish(), cfg).unwrap();
    let res = sandbox.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );

    assert!(!res.quarantined);
    assert_eq!(res.decorations.len(), 2);
    assert!(matches!(
        res.decorations[0].node.kind,
        NodeKind::Image {
            resource_id: ResourceId(10),
            ..
        }
    ));
    assert!(matches!(
        res.decorations[1].node.kind,
        NodeKind::MaterialPass {
            shader_id: ShaderId(7),
            ..
        }
    ));
}

const FULL_OUTPUT: [f32; 4] = [0.0, 0.0, 1920.0, 1080.0];

#[test]
fn a_bundle_declaring_nothing_lets_its_module_name_nothing() {
    let mut b = WasmBuilder::default();
    let fn_img = import_emit_image_asset(&mut b);
    let fn_mat = import_emit_material_pass(&mut b);
    let mut body = Vec::new();
    // Ids a registered built-in picture or effect, or another theme's, could
    // carry: a module whose bundle lists none may name none of them.
    call_emit_image_const(fn_img, 10, &mut body);
    call_emit_material_pass_const(
        fn_mat,
        7,
        [0.0, 0.0, 64.0, 64.0],
        0,
        DecorationLayer::Background,
        &mut body,
    );
    b.add_func(&[], &[], &[], body, Some("tick"));

    let mut sandbox = ThemeSandbox::new(&b.finish(), ThemeSandboxConfig::default()).unwrap();
    let res = sandbox.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    assert!(!res.quarantined);
    assert!(res.decorations.is_empty(), "{:?}", res.decorations);
}

#[test]
fn a_material_steps_only_the_simulation_its_bundle_names() {
    let mut b = WasmBuilder::default();
    let fn_mat = import_emit_material_pass(&mut b);
    let mut body = Vec::new();
    for ping_pong in [3, 9, -1, 0] {
        call_emit_material_pass_const(
            fn_mat,
            7,
            [0.0, 0.0, 64.0, 64.0],
            ping_pong,
            DecorationLayer::Background,
            &mut body,
        );
    }
    b.add_func(&[], &[], &[], body, Some("tick"));

    let config = ThemeSandboxConfig {
        allowed_materials: vec![SandboxMaterial {
            shader_id: ShaderId(7),
            declared_index: 0,
            ping_pong_id: Some(3),
            read_ping_pong_id: None,
            default_uniforms: [0.0; 16],
            living_background: false,
            kept_under_reduce_motion: false,
            ping_pong_scale: 1.0,
            ping_pong_format: crate::pass3d::PingPongFormat::Rgba8,
            quality_cost: 1,
            measured_cost: ShaderCostReport::default(),
        }],
        ..ThemeSandboxConfig::default()
    };
    let mut sandbox = ThemeSandbox::new(&b.finish(), config).unwrap();
    let res = sandbox.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    let simulations: Vec<Option<u64>> = res
        .decorations
        .iter()
        .map(|dec| match dec.node.kind {
            NodeKind::MaterialPass { ping_pong_id, .. } => ping_pong_id,
            ref other => panic!("expected MaterialPass, got {other:?}"),
        })
        .collect();
    // Its own simulation, and none; never another's (9) or a malformed id.
    assert_eq!(simulations, vec![Some(3), None]);
}

/// A module finds the bundle's materials by where the bundle lists them, so it never needs the
/// ids its theme's name derives. A pass of a material reading a simulation reads it as `input0`
/// and steps nothing; every pass starts from the bundle's uniforms and the module gives only the
/// first four.
#[test]
fn materials_are_found_in_bundle_order_and_read_the_simulation_they_declare() {
    let mut b = WasmBuilder::default();
    let fn_mat = import_emit_material_pass(&mut b);
    let fn_id = b.import_func(
        HOST_MODULE_NAME,
        "host_material_id",
        &[ValType::I32],
        &[ValType::I64],
    );
    let mut body = Vec::new();
    // (index whose id is asked, ping-pong id): the simulation stepping its own state, the
    // display reading it, the display trying to step it, and past the last material.
    // Last, the display drawn over the windows, where it is no background, at whichever of its
    // two places it was declared.
    let layers = [DecorationLayer::Background; 5]
        .into_iter()
        .chain([DecorationLayer::AmbientForeground; 2]);
    let calls = [(0, 1), (1, 0), (1, 1), (2, 0), (-1, 0), (1, 0), (2, 0)];
    for ((index, ping_pong), layer) in calls.into_iter().zip(layers) {
        op_i64_const(0, &mut body);
        op_i32_const(index, &mut body);
        op_call(fn_id, &mut body);
        for v in [0.0, 0.0, 64.0, 64.0, 0.25, 0.5, 0.75, 1.0] {
            op_f32_const(v, &mut body);
        }
        op_i64_const(ping_pong, &mut body);
        op_i32_const(layer as i32, &mut body);
        op_call(fn_mat, &mut body);
        op_drop(&mut body);
    }
    b.add_func(&[], &[], &[], body, Some("tick"));

    let mut palette = [0.0; 16];
    for (at, value) in palette.iter_mut().enumerate() {
        *value = 10.0 + at as f32;
    }
    let material = |declared_index, shader: u64, ping_pong_id, read_ping_pong_id| SandboxMaterial {
        shader_id: ShaderId(shader),
        declared_index,
        ping_pong_id,
        read_ping_pong_id,
        default_uniforms: palette,
        // The simulation steps at a quarter size; the background showing it is kept still.
        living_background: ping_pong_id.is_none(),
        kept_under_reduce_motion: ping_pong_id.is_none(),
        ping_pong_scale: if ping_pong_id.is_some() { 0.25 } else { 1.0 },
        ping_pong_format: crate::pass3d::PingPongFormat::Rgba8,
        quality_cost: 1,
        measured_cost: ShaderCostReport::default(),
    };
    // Whatever ids the theme's name derives, the module's calls are the same.
    // A material withheld at place 1 (a screen post without the overlay permission) leaves the
    // display at its declared place 2: asking for place 1 finds nothing, place 2 finds it.
    for (sim, show, shown_at) in [
        (0x7e57_0001, 0x7e57_0002, 1),
        (0x0bad_cafe, 0x1234_5678, 1),
        (0x7e57_0001, 0x7e57_0002, 2),
    ] {
        let config = ThemeSandboxConfig {
            allowed_materials: vec![
                material(0, sim, Some(1), None),
                material(shown_at, show, None, Some(1)),
            ],
            ..ThemeSandboxConfig::default()
        };
        let mut sandbox = ThemeSandbox::new(&b.finish(), config).unwrap();
        let res = sandbox.tick(
            &SandboxFrameInput::default(),
            &HostProtectedZones::default(),
        );
        assert!(!res.quarantined);
        let passes: Vec<_> = res
            .decorations
            .iter()
            .map(|dec| match &dec.node.kind {
                NodeKind::MaterialPass {
                    shader_id,
                    uniforms,
                    inputs,
                    ping_pong_id,
                    ..
                } => (*shader_id, *uniforms, inputs.clone(), *ping_pong_id),
                other => panic!("expected MaterialPass, got {other:?}"),
            })
            .collect();
        let mut drawn = palette;
        drawn[..4].copy_from_slice(&[0.25, 0.5, 0.75, 1.0]);
        let state = vec![seeddesk_scene::MaterialInput::PingPong(1)];
        assert_eq!(
            passes,
            vec![
                (ShaderId(sim), drawn, state.clone(), Some(1)),
                (ShaderId(show), drawn, state.clone(), None),
                (ShaderId(show), drawn, state, None),
            ],
            "only the step and the display twice; nothing past the materials"
        );
        let traits: Vec<_> = res.decorations.iter().map(|dec| dec.material).collect();
        assert_eq!(
            traits,
            [
                MaterialPassTraits {
                    pixel_share: 0.0625,
                    ..MaterialPassTraits::default()
                },
                MaterialPassTraits {
                    kept_under_reduce_motion: true,
                    background: true,
                    pixel_share: 1.0,
                    shown: true,
                },
                MaterialPassTraits {
                    kept_under_reduce_motion: true,
                    ..MaterialPassTraits::default()
                },
            ]
        );
    }
}

/// A module finds the bundle's image assets by where the bundle lists them, so it never needs the
/// resource ids derived from its theme's name; out-of-range or negative indices answer 0.
#[test]
fn assets_are_found_in_bundle_order_regardless_of_derived_ids() {
    let mut b = WasmBuilder::default();
    let fn_img = b.import_func(
        HOST_MODULE_NAME,
        "emit_image_asset",
        &[
            ValType::I64,
            ValType::I64,
            ValType::F32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
            ValType::I32,
        ],
        &[ValType::I64],
    );
    let fn_asset_id = b.import_func(
        HOST_MODULE_NAME,
        "host_asset_id",
        &[ValType::I32],
        &[ValType::I64],
    );
    let mut body = Vec::new();
    for index in [0, 1, 2, -1] {
        op_i64_const(0, &mut body);
        op_i32_const(index, &mut body);
        op_call(fn_asset_id, &mut body);
        for v in [8.0, 12.0, 32.0, 32.0, 1.0, 1.0, 1.0, 1.0] {
            op_f32_const(v, &mut body);
        }
        op_i32_const(DecorationLayer::Background as i32, &mut body);
        op_call(fn_img, &mut body);
        op_drop(&mut body);
    }
    b.add_func(&[], &[], &[], body, Some("tick"));
    let wasm = b.finish();

    for (first, second) in [
        (0x5eba_0001_u64, 0x5eba_0002_u64),
        (0x5eba_cafe_1111, 0x5eba_beef_2222),
    ] {
        let config = ThemeSandboxConfig {
            allowed_resource_ids: vec![ResourceId(first), ResourceId(second)],
            ..ThemeSandboxConfig::default()
        };
        let mut sandbox = ThemeSandbox::new(&wasm, config).unwrap();
        let res = sandbox.tick(
            &SandboxFrameInput::default(),
            &HostProtectedZones::default(),
        );
        assert!(!res.quarantined);
        let ids: Vec<ResourceId> = res
            .decorations
            .iter()
            .map(|dec| match dec.node.kind {
                NodeKind::Image { resource_id, .. } => resource_id,
                ref other => panic!("expected Image, got {other:?}"),
            })
            .collect();
        assert_eq!(ids, vec![ResourceId(first), ResourceId(second)]);
    }

    // Empty bundle asset list: every lookup returns 0 and emits nothing.
    let mut empty = ThemeSandbox::new(&wasm, ThemeSandboxConfig::default()).unwrap();
    let res = empty.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    assert!(!res.quarantined);
    assert!(res.decorations.is_empty());
}

#[test]
fn a_materials_fill_weight_is_its_declared_or_measured_cost_whichever_is_dearer() {
    let scored = |cost_score: u32| ShaderCostReport {
        cost_score,
        ..ShaderCostReport::default()
    };
    // One plain fill per COST_SCORE_PER_FILL points, rounded up, at least one.
    assert_eq!(COST_SCORE_PER_FILL, 128);
    for (score, fills) in [
        (0, 1),
        (1, 1),
        (128, 1),
        (129, 2),
        (256, 2),
        (257, 3),
        // The most the strict theme policy lets a shader score:
        // 2,048 ALU operations, 32 texture samples, loops three deep.
        (2_048 + 32 * 24 + 3 * 16, 23),
        (u32::MAX, u16::MAX),
    ] {
        assert_eq!(measured_quality_cost(&scored(score)), fills, "{score}");
    }
    let material = |quality_cost: u16, cost_score: u32| SandboxMaterial {
        shader_id: ShaderId(1),
        declared_index: 0,
        ping_pong_id: None,
        read_ping_pong_id: None,
        default_uniforms: [0.0; 16],
        living_background: false,
        kept_under_reduce_motion: false,
        ping_pong_scale: 1.0,
        ping_pong_format: crate::pass3d::PingPongFormat::Rgba8,
        quality_cost,
        measured_cost: scored(cost_score),
    };
    assert_eq!(material(0, 0).fill_weight(), 1);
    assert_eq!(material(0, 1_000).fill_weight(), 8, "omitted");
    assert_eq!(material(2, 1_000).fill_weight(), 8, "understated");
    assert_eq!(material(9, 1_000).fill_weight(), 9, "declared dearer");
}

#[test]
fn a_frames_material_passes_are_bounded_by_count_and_declared_cost() {
    let mut b = WasmBuilder::default();
    let fn_mat = import_emit_material_pass(&mut b);
    let mut body = Vec::new();
    for _ in 0..12 {
        call_emit_material_pass_const(
            fn_mat,
            1,
            FULL_OUTPUT,
            0,
            DecorationLayer::Background,
            &mut body,
        );
    }
    b.add_func(&[], &[], &[], body, Some("tick"));
    let materials = vec![
        SandboxMaterial {
            shader_id: ShaderId(1),
            declared_index: 0,
            ping_pong_id: None,
            read_ping_pong_id: None,
            default_uniforms: [0.0; 16],
            living_background: false,
            kept_under_reduce_motion: false,
            ping_pong_scale: 1.0,
            ping_pong_format: crate::pass3d::PingPongFormat::Rgba8,
            quality_cost: 0,
            measured_cost: ShaderCostReport::default(),
        },
        SandboxMaterial {
            shader_id: ShaderId(2),
            declared_index: 0,
            ping_pong_id: None,
            read_ping_pong_id: None,
            default_uniforms: [0.0; 16],
            living_background: false,
            kept_under_reduce_motion: false,
            ping_pong_scale: 1.0,
            ping_pong_format: crate::pass3d::PingPongFormat::Rgba8,
            quality_cost: 4,
            measured_cost: ShaderCostReport::default(),
        },
    ];
    let config = ThemeSandboxConfig {
        allowed_materials: materials.clone(),
        ..ThemeSandboxConfig::default()
    };
    let mut cheap = ThemeSandbox::new(&b.finish(), config.clone()).unwrap();
    let res = cheap.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    // A cost of 0 still counts as 1: the fill budget stops it at six outputs.
    assert_eq!(res.decorations.len() as u64, SANDBOX_FRAME_FILL_OUTPUTS);
    assert_eq!(res.stats.stripped_over_budget, 12 - 6);

    // Small passes stop at the pass count instead.
    let mut b = WasmBuilder::default();
    let fn_mat = import_emit_material_pass(&mut b);
    let mut body = Vec::new();
    for _ in 0..12 {
        call_emit_material_pass_const(
            fn_mat,
            1,
            [0.0, 0.0, 16.0, 16.0],
            0,
            DecorationLayer::Background,
            &mut body,
        );
    }
    b.add_func(&[], &[], &[], body, Some("tick"));
    let mut small = ThemeSandbox::new(&b.finish(), config.clone()).unwrap();
    let res = small.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    assert_eq!(res.decorations.len(), MAX_SANDBOX_MATERIAL_PASSES);

    // A costly material fills its budget sooner: cost 4 fits once in six.
    let mut b = WasmBuilder::default();
    let fn_mat = import_emit_material_pass(&mut b);
    let mut body = Vec::new();
    for _ in 0..3 {
        call_emit_material_pass_const(
            fn_mat,
            2,
            FULL_OUTPUT,
            0,
            DecorationLayer::Background,
            &mut body,
        );
    }
    b.add_func(&[], &[], &[], body, Some("tick"));
    let mut costly = ThemeSandbox::new(&b.finish(), config).unwrap();
    let res = costly.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    assert_eq!(res.decorations.len(), 1);
    assert_eq!(res.stats.stripped_over_budget, 2);
}

/// A full-output material pass of `shader` weighing `weight` fills, with `traits`.
fn weighed_pass(
    id: u64,
    shader: u64,
    weight: u16,
    traits: MaterialPassTraits,
) -> EmittedDecoration {
    EmittedDecoration {
        chrome_slot: None,
        layer: DecorationLayer::Background,
        parent_id: None,
        node: SceneNode::new(
            NodeId(SANDBOX_NODE_ID_BASE + id),
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 1920.0, 1080.0),
                shader_id: ShaderId(shader),
                uniforms: [0.0; 16],
                inputs: Vec::new(),
                ping_pong_id: None,
                quality_cost: weight,
            },
        ),
        material: traits,
    }
}

fn kept(decorations: &[EmittedDecoration]) -> Vec<u64> {
    decorations
        .iter()
        .map(|dec| dec.node.id.0 - SANDBOX_NODE_ID_BASE)
        .collect()
}

fn sanitized(
    emitted: Vec<EmittedDecoration>,
    accessibility: AccessibilityOverrides,
    plane: SandboxPlanePolicy,
) -> (Vec<EmittedDecoration>, SanitizeStats) {
    sanitize_decorations(
        emitted,
        &DecorationLayer::ALL,
        &HostProtectedZones::default(),
        accessibility,
        plane,
        [1920.0, 1080.0],
    )
}

/// Reduce motion keeps a module's pass of a material its bundle keeps, drawn still, and drops
/// every other; high contrast, screen effects off and the lock screen drop them all.
#[test]
fn reduce_motion_keeps_only_the_materials_their_bundle_keeps() {
    let still = MaterialPassTraits {
        kept_under_reduce_motion: true,
        ..MaterialPassTraits::default()
    };
    let frame = || {
        vec![
            weighed_pass(1, 1, 1, still),
            weighed_pass(2, 2, 1, MaterialPassTraits::default()),
        ]
    };
    let normal = SandboxPlanePolicy::Normal;
    let motion = AccessibilityOverrides::default();
    assert_eq!(kept(&sanitized(frame(), motion, normal).0), [1, 2]);
    let reduced = AccessibilityOverrides {
        reduce_motion: true,
        ..AccessibilityOverrides::default()
    };
    let (shown, stats) = sanitized(frame(), reduced, normal);
    assert_eq!(kept(&shown), [1]);
    assert_eq!(stats.suppressed_by_accessibility, 1);
    for blocked in [
        AccessibilityOverrides {
            high_contrast: true,
            reduce_motion: true,
            ..AccessibilityOverrides::default()
        },
        AccessibilityOverrides {
            screen_effects_off: true,
            reduce_motion: true,
            ..AccessibilityOverrides::default()
        },
        AccessibilityOverrides {
            screen_effects_off: true,
            ..AccessibilityOverrides::default()
        },
    ] {
        assert!(
            sanitized(frame(), blocked, normal).0.is_empty(),
            "{blocked:?}"
        );
    }
    assert!(
        sanitized(frame(), reduced, SandboxPlanePolicy::ExclusiveLock)
            .0
            .is_empty()
    );
}

/// A module may draw the dearest background the theme policy admits, as the desktop does, and
/// beside it steps of a simulation weighed on the pixels their smaller targets hold. A second
/// background, or any other dear pass, is weighed by what it costs and refused when it does not
/// fit.
#[test]
fn a_frame_fits_one_dear_background_and_simulation_steps_but_no_stack_of_dear_passes() {
    let dearest = measured_quality_cost(&ShaderCostReport {
        cost_score: 2_048 + 32 * 24 + 3 * 16,
        ..ShaderCostReport::default()
    });
    assert_eq!(dearest, 23);
    let background = MaterialPassTraits {
        background: true,
        ..MaterialPassTraits::default()
    };
    // Steps of simulations held in floats, which are never shown.
    let quarter = MaterialPassTraits {
        pixel_share: 0.25 * 0.25,
        shown: false,
        ..MaterialPassTraits::default()
    };
    let normal = SandboxPlanePolicy::Normal;
    let motion = AccessibilityOverrides::default();

    // Six steps at a quarter size each way weighing 12 fills, then the background showing them:
    // 6 * 12 / 16 + 1 = 5.5 outputs of six.
    let mut frame: Vec<_> = (1..=6).map(|id| weighed_pass(id, 1, 12, quarter)).collect();
    frame.push(weighed_pass(7, 2, dearest, background));
    let (shown, stats) = sanitized(frame, motion, normal);
    assert_eq!(kept(&shown), [1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(stats.stripped_over_budget, 0);

    // The most passes a frame may draw: a step clearing the simulation, six advancing it, all at
    // a fifth of the size each way weighing 9 fills, and a background of 17 showing it.
    let fifth = MaterialPassTraits {
        pixel_share: 0.2 * 0.2,
        shown: false,
        ..MaterialPassTraits::default()
    };
    let mut frame: Vec<_> = (1..=7).map(|id| weighed_pass(id, 1, 9, fifth)).collect();
    frame.push(weighed_pass(8, 2, 17, background));
    assert_eq!(frame.len(), MAX_SANDBOX_MATERIAL_PASSES);
    let (shown, stats) = sanitized(frame, motion, normal);
    assert_eq!(kept(&shown), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(stats.stripped_over_budget, 0);

    // Steps of an 8-bit simulation are shown over their whole bounds, so however small its
    // targets each costs a plain fill at least: six fit, not eight.
    let tiny_shown = MaterialPassTraits {
        pixel_share: 0.05 * 0.05,
        ..MaterialPassTraits::default()
    };
    let frame: Vec<_> = (1..=8)
        .map(|id| weighed_pass(id, 1, 1, tiny_shown))
        .collect();
    let (shown, stats) = sanitized(frame, motion, normal);
    assert_eq!(kept(&shown), [1, 2, 3, 4, 5, 6]);
    assert_eq!(stats.stripped_over_budget, 2);

    // The same steps at full size are weighed whole: the budget takes none of them.
    let frame: Vec<_> = (1..=6)
        .map(|id| weighed_pass(id, 1, 12, MaterialPassTraits::default()))
        .collect();
    let (shown, stats) = sanitized(frame, motion, normal);
    assert!(shown.is_empty());
    assert_eq!(stats.stripped_over_budget, 6);

    // A background drawn on any other layer is weighed by what it costs.
    for layer in [
        DecorationLayer::AmbientForeground,
        DecorationLayer::WindowChromeDecoration,
    ] {
        let mut over = weighed_pass(1, 2, dearest, background);
        over.layer = layer;
        let (shown, stats) = sanitized(vec![over], motion, normal);
        assert!(shown.is_empty(), "{layer:?}");
        assert_eq!(stats.stripped_over_budget, 1, "{layer:?}");
    }

    // Only the first background counts as a plain fill; dear passes stacked on it are refused.
    let frame = vec![
        weighed_pass(1, 2, dearest, background),
        weighed_pass(2, 2, dearest, background),
        weighed_pass(3, 3, dearest, MaterialPassTraits::default()),
        weighed_pass(4, 3, 4, MaterialPassTraits::default()),
        weighed_pass(5, 3, 2, MaterialPassTraits::default()),
    ];
    let (shown, stats) = sanitized(frame, motion, normal);
    assert_eq!(kept(&shown), [1, 4]);
    assert_eq!(stats.stripped_over_budget, 3);
}

#[test]
fn every_layer_is_clipped_to_the_output_before_it_counts() {
    let mut b = WasmBuilder::default();
    let fn_sdf = import_emit_sdf_box(&mut b);
    let mut body = Vec::new();
    // Wholly off the output: dropped on every layer, Background included.
    for layer in DecorationLayer::ALL {
        call_emit_sdf_box_const(
            fn_sdf, 0, 5000.0, 5000.0, 40.0, 40.0, 0.0, [1.0; 4], layer, &mut body,
        );
        op_drop(&mut body);
    }
    // Enormous but mostly off the output: counts only what it covers, one
    // output each, so six of them fit and the seventh does not.
    for _ in 0..7 {
        call_emit_sdf_box_const(
            fn_sdf,
            0,
            -1.0e7,
            -1.0e7,
            3.0e7,
            3.0e7,
            0.0,
            [1.0; 4],
            DecorationLayer::Background,
            &mut body,
        );
        op_drop(&mut body);
    }
    b.add_func(&[], &[], &[], body, Some("tick"));
    let mut sandbox = ThemeSandbox::new(&b.finish(), ThemeSandboxConfig::default()).unwrap();
    let res = sandbox.tick(
        &SandboxFrameInput::default(),
        &HostProtectedZones::default(),
    );
    assert_eq!(res.stats.stripped_offscreen, 3);
    assert_eq!(res.decorations.len() as u64, SANDBOX_FRAME_FILL_OUTPUTS);
    assert_eq!(res.stats.stripped_over_budget, 1);
}

/// Seals a runner test and bounds how long it may wait: a runner that never
/// goes idle, or a lock taken twice, fails the test instead of hanging until
/// its job's bound.
macro_rules! runner_hang_guard {
    ($label:literal) => {
        seeddesk_test_seal::seal_test!();
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            $label,
            std::time::Duration::from_secs(60),
        );
    };
}

/// A module counting its own ticks in memory and drawing one Background box
/// at `x = ticks`, `width = 50 + host_dt_ms()`.
fn counting_module() -> Vec<u8> {
    let mut b = WasmBuilder::default();
    let fn_dt = b.import_func(HOST_MODULE_NAME, "host_dt_ms", &[], &[ValType::F32]);
    let fn_sdf = import_emit_sdf_box(&mut b);
    b.add_memory(1, Some(1));
    let load_count = |body: &mut Vec<u8>| {
        op_i32_const(0, body);
        body.extend_from_slice(&[0x28, 0x02, 0x00]); // i32.load align=4 offset=0
    };
    let mut body = Vec::new();
    op_i32_const(0, &mut body);
    load_count(&mut body);
    op_i32_const(1, &mut body);
    body.push(0x6A); // i32.add
    body.extend_from_slice(&[0x36, 0x02, 0x00]); // i32.store align=4 offset=0
    op_i64_const(0, &mut body);
    load_count(&mut body);
    body.push(0xB2); // f32.convert_i32_s
    op_f32_const(0.0, &mut body);
    op_f32_const(50.0, &mut body);
    op_call(fn_dt, &mut body);
    op_f32_add(&mut body);
    for v in [10.0, 0.0, 1.0, 1.0, 1.0, 1.0] {
        op_f32_const(v, &mut body);
    }
    op_i32_const(DecorationLayer::Background as i32, &mut body);
    op_call(fn_sdf, &mut body);
    op_drop(&mut body);
    b.add_func(&[], &[], &[], body, Some("tick"));
    b.finish()
}

fn module_frame(time_ms: f64) -> ModuleTickRequest {
    ModuleTickRequest {
        input: SandboxFrameInput {
            time_ms,
            // What a caller passes is replaced by the output's own clock.
            dt_ms: 1000.0,
            ..SandboxFrameInput::default()
        },
        protected: HostProtectedZones::default(),
    }
}

#[test]
fn each_output_runs_its_own_module_instance_on_its_own_clock() {
    runner_hang_guard!("each output's own instance");
    let factory =
        ThemeSandboxFactory::new(&counting_module(), ThemeSandboxConfig::default()).unwrap();
    let runner = ThemeModuleRunner::spawn().unwrap();
    runner.install(Some(factory));
    assert!(runner.is_active());
    let tick = |output: u32, time_ms: f64| -> (f32, f32) {
        runner.request(output, module_frame(time_ms));
        runner.wait_idle();
        let result = runner.latest(output).unwrap().result;
        assert!(!result.quarantined);
        let bounds = result.decorations[0].node.kind.local_bounds().unwrap();
        (bounds.x, bounds.width)
    };
    let near = |(x, width): (f32, f32), (ex, ew): (f32, f32)| {
        assert_eq!(x, ex);
        assert!((width - ew).abs() < 1e-3, "{width} != {ew}");
    };
    // A 60 Hz and a 144 Hz output, their frames interleaved as they arrive:
    // the faster one presents earlier frames after the slower one's later
    // ones, and each instance still sees its own ticks and its own interval.
    near(tick(1, 1000.0), (1.0, 50.0));
    near(tick(1, 1016.667), (2.0, 66.667));
    near(tick(2, 1006.944), (1.0, 50.0));
    near(tick(2, 1013.889), (2.0, 56.944));
    near(tick(1, 1033.333), (3.0, 66.667));
    near(tick(2, 1020.833), (3.0, 56.944));

    runner.install(None);
    assert!(!runner.is_active());
    assert!(runner.latest(1).is_none());
}

/// A module drawing one Background box every tick until its frame time
/// reaches `stop_at_ms`, where it traps.
fn module_trapping_at(stop_at_ms: f64) -> Vec<u8> {
    let mut b = WasmBuilder::default();
    let fn_time = b.import_func(HOST_MODULE_NAME, "host_time_ms", &[], &[ValType::F64]);
    let fn_sdf = import_emit_sdf_box(&mut b);
    let mut body = Vec::new();
    op_call(fn_time, &mut body);
    body.push(0x44); // f64.const
    body.extend_from_slice(&stop_at_ms.to_le_bytes());
    body.push(0x66); // f64.ge
    body.extend_from_slice(&[0x04, 0x40, 0x00, 0x0B]); // if unreachable end
    call_emit_sdf_box_const(
        fn_sdf,
        0,
        0.0,
        0.0,
        10.0,
        10.0,
        0.0,
        [1.0; 4],
        DecorationLayer::Background,
        &mut body,
    );
    op_drop(&mut body);
    b.add_func(&[], &[], &[], body, Some("tick"));
    b.finish()
}

#[test]
fn a_trap_in_one_outputs_instance_stops_the_module_for_every_output() {
    runner_hang_guard!("a trap stops every output");
    let factory =
        ThemeSandboxFactory::new(&module_trapping_at(100.0), ThemeSandboxConfig::default())
            .unwrap();
    let runner = ThemeModuleRunner::spawn().unwrap();
    let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&wakes);
    runner.set_waker(Some(std::sync::Arc::new(move || {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    })));
    let woken = || wakes.load(std::sync::atomic::Ordering::SeqCst);
    runner.install(Some(factory));

    for output in [1, 2] {
        runner.request(output, module_frame(0.0));
        runner.wait_idle();
        let result = runner.latest(output).unwrap().result;
        assert!(!result.quarantined);
        assert_eq!(result.decorations.len(), 1);
    }
    assert_eq!(woken(), 0, "a running module wakes nobody");

    // Output 1's instance traps: neither output has anything left to draw,
    // including output 2, whose own instance never trapped.
    runner.request(1, module_frame(200.0));
    runner.wait_idle();
    assert!(runner.is_quarantined());
    assert!(runner.quarantine_reason().is_some());
    assert_eq!(woken(), 1, "the quarantine wakes the owner once");
    for output in [1, 2] {
        assert!(
            runner.latest(output).is_none(),
            "output {output} still holds the stopped module's decorations"
        );
    }

    // A quarantined module runs nowhere, so no later frame brings any back.
    runner.request(2, module_frame(16.0));
    runner.wait_idle();
    assert!(
        runner.latest(2).is_none(),
        "a quarantined module runs nowhere"
    );
    assert!(runner.is_active());
    assert_eq!(woken(), 1);

    let factory =
        ThemeSandboxFactory::new(&module_trapping_at(100.0), ThemeSandboxConfig::default())
            .unwrap();
    runner.install(Some(factory));
    assert!(!runner.is_quarantined());
    runner.request(2, module_frame(0.0));
    runner.wait_idle();
    assert_eq!(runner.latest(2).unwrap().result.decorations.len(), 1);
}

/// Installs `wasm` in a fresh runner counting its wakes, and runs one tick of
/// output 1 on it.
fn run_one_tick(wasm: &[u8], config: ThemeSandboxConfig) -> (ThemeModuleRunner, usize) {
    let factory = ThemeSandboxFactory::new(wasm, config).unwrap();
    let runner = ThemeModuleRunner::spawn().unwrap();
    let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&wakes);
    runner.set_waker(Some(std::sync::Arc::new(move || {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    })));
    runner.install(Some(factory));
    runner.request(1, module_frame(0.0));
    runner.wait_idle();
    let woken = wakes.load(std::sync::atomic::Ordering::SeqCst);
    (runner, woken)
}

#[test]
fn the_runner_wakes_its_owner_with_its_lock_released() {
    use std::sync::{Arc, Mutex};
    runner_hang_guard!("the waker with the lock released");
    let factory =
        ThemeSandboxFactory::new(&module_trapping_at(100.0), ThemeSandboxConfig::default())
            .unwrap();
    let runner = Arc::new(ThemeModuleRunner::spawn().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let owner = Arc::downgrade(&runner);
    runner.set_waker(Some(Arc::new(move || {
        // Both calls take the runner's lock: were the waker called with it
        // held, neither would ever return.
        if let Some(runner) = owner.upgrade() {
            let state = (runner.is_quarantined(), runner.latest(1).is_none());
            record.lock().unwrap().push(state);
        }
    })));
    runner.install(Some(factory));
    runner.request(1, module_frame(200.0));
    runner.wait_idle();
    // Woken once, and already able to see the module stopped.
    assert_eq!(*seen.lock().unwrap(), vec![(true, true)]);
}

/// Hook takes the runner's lock on instance free, deadlocking if called with the lock held.
fn recording_frees(
    runner: &std::sync::Arc<ThemeModuleRunner>,
) -> (RunnerTestHooks, std::sync::Arc<std::sync::Mutex<Vec<bool>>>) {
    let freed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = std::sync::Arc::clone(&freed);
    let owner = std::sync::Arc::downgrade(runner);
    let hooks = RunnerTestHooks {
        instance_freed: Some(std::sync::Arc::new(move || {
            if let Some(runner) = owner.upgrade() {
                let active = runner.is_active();
                record.lock().unwrap().push(active);
            }
        })),
        ..RunnerTestHooks::default()
    };
    (hooks, freed)
}

#[test]
fn installing_a_module_frees_the_one_before_with_the_runners_lock_released() {
    runner_hang_guard!("install frees outside the lock");
    let factory =
        ThemeSandboxFactory::new(&counting_module(), ThemeSandboxConfig::default()).unwrap();
    let runner = std::sync::Arc::new(ThemeModuleRunner::spawn().unwrap());
    let (hooks, freed) = recording_frees(&runner);
    runner.set_test_hooks(hooks);
    runner.install(Some(factory));
    runner.request(1, module_frame(0.0));
    runner.request(2, module_frame(0.0));
    runner.wait_idle();
    assert!(freed.lock().unwrap().is_empty());

    runner.install(None);
    // Both outputs' instances are freed, each able to take the lock, and
    // after the runner already holds no module.
    assert_eq!(*freed.lock().unwrap(), vec![false, false]);
}

#[test]
fn a_tick_outliving_its_module_frees_its_instance_with_the_runners_lock_released() {
    use std::sync::mpsc;
    runner_hang_guard!("a stale tick frees outside the lock");
    let factory =
        ThemeSandboxFactory::new(&counting_module(), ThemeSandboxConfig::default()).unwrap();
    let runner = std::sync::Arc::new(ThemeModuleRunner::spawn().unwrap());
    let (mut hooks, freed) = recording_frees(&runner);
    // The tick waits, with the lock released, until the test lets it go.
    let (entered, ticking) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let (entered, released) = (
        std::sync::Mutex::new(entered),
        std::sync::Mutex::new(released),
    );
    hooks.before_tick = Some(std::sync::Arc::new(move || {
        entered.lock().unwrap().send(()).unwrap();
        released.lock().unwrap().recv().unwrap();
    }));
    runner.set_test_hooks(hooks);
    runner.install(Some(factory.clone()));
    runner.request(1, module_frame(0.0));
    ticking.recv().unwrap();
    runner.install(Some(factory));
    release.send(()).unwrap();
    runner.wait_idle();
    // The tick's instance, of the module before, is freed with the lock
    // released, and what it drew is not kept.
    assert_eq!(*freed.lock().unwrap(), vec![true]);
    assert!(runner.latest(1).is_none());
}

#[test]
fn a_module_running_out_of_fuel_is_quarantined_for_every_output() {
    runner_hang_guard!("a module out of fuel");
    let mut b = WasmBuilder::default();
    b.add_func(
        &[],
        &[],
        &[],
        vec![0x03, 0x40, 0x0C, 0x00, 0x0B],
        Some("tick"),
    ); // loop br 0 end
    let config = ThemeSandboxConfig {
        max_fuel_per_frame: 10_000,
        ..ThemeSandboxConfig::default()
    };
    let (runner, woken) = run_one_tick(&b.finish(), config);
    assert!(runner.is_quarantined());
    assert!(
        runner.quarantine_reason().unwrap().contains("fuel"),
        "{:?}",
        runner.quarantine_reason()
    );
    assert_eq!(woken, 1);
    runner.request(2, module_frame(16.0));
    runner.wait_idle();
    assert!(runner.latest(1).is_none());
    assert!(runner.latest(2).is_none());
}

#[test]
fn a_module_that_cannot_start_is_quarantined_for_every_output() {
    runner_hang_guard!("a module that cannot start");
    // Valid, with allowed imports only, but exporting no `tick`: the factory
    // accepts it and starting an instance fails.
    let mut b = WasmBuilder::default();
    b.add_func(&[], &[], &[], vec![], Some("draw"));
    let (runner, woken) = run_one_tick(&b.finish(), ThemeSandboxConfig::default());
    assert!(runner.is_quarantined());
    assert!(
        runner
            .quarantine_reason()
            .unwrap()
            .starts_with("the theme module cannot start"),
        "{:?}",
        runner.quarantine_reason()
    );
    assert_eq!(woken, 1);
    runner.request(2, module_frame(16.0));
    runner.wait_idle();
    assert!(runner.latest(1).is_none());
    assert!(runner.latest(2).is_none());
}

#[test]
fn retired_theme_specific_3d_host_imports_are_not_offered_by_the_sandbox() {
    for removed in [
        "emit_mesh3d_crystal",
        "emit_mesh3d_astrolabe",
        "emit_mesh3d_rosette",
    ] {
        let mut b = WasmBuilder::default();
        b.import_func(
            HOST_MODULE_NAME,
            removed,
            &[
                ValType::I64,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::I32,
            ],
            &[ValType::I64],
        );
        b.add_func(&[], &[], &[], Vec::new(), Some("tick"));
        let err = ThemeSandbox::new(&b.finish(), ThemeSandboxConfig::default())
            .err()
            .unwrap_or_else(|| panic!("{removed} must no longer be registered"));
        assert!(
            format!("{err:#}").contains("cannot be instantiated"),
            "{removed}: {err:#}"
        );
    }
}

#[test]
fn seeddesk_theme_v1_abi_is_frozen() {
    use seeddesk_theme_sdk as sdk;
    use std::collections::BTreeMap;
    use wasmi::ValType as WVal;

    type FrozenImport = (&'static str, &'static [WVal], &'static [WVal]);

    // 21 base host imports registered by `host_api::register_host_functions`.
    const FROZEN_BASE_IMPORTS: &[FrozenImport] = &[
        ("host_time_ms", &[], &[WVal::F64]),
        ("host_dt_ms", &[], &[WVal::F32]),
        ("host_frame_seq", &[], &[WVal::I64]),
        ("host_pointer_x", &[], &[WVal::F32]),
        ("host_pointer_y", &[], &[WVal::F32]),
        ("host_pointer_vx", &[], &[WVal::F32]),
        ("host_pointer_vy", &[], &[WVal::F32]),
        ("host_viewport_w", &[], &[WVal::F32]),
        ("host_viewport_h", &[], &[WVal::F32]),
        ("host_scale_factor", &[], &[WVal::F32]),
        ("host_reduce_motion", &[], &[WVal::I32]),
        ("host_high_contrast", &[], &[WVal::I32]),
        ("host_screen_effects_off", &[], &[WVal::I32]),
        (
            "emit_group",
            &[WVal::F32, WVal::F32, WVal::F32, WVal::F32, WVal::I32],
            &[WVal::I64],
        ),
        (
            "emit_sdf_box",
            &[
                WVal::I64,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::I32,
            ],
            &[WVal::I64],
        ),
        (
            "emit_image_asset",
            &[
                WVal::I64,
                WVal::I64,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::I32,
            ],
            &[WVal::I64],
        ),
        (
            "emit_material_pass",
            &[
                WVal::I64,
                WVal::I64,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::I64,
                WVal::I32,
            ],
            &[WVal::I64],
        ),
        (
            "emit_mesh3d_quad",
            &[
                WVal::I64,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::I32,
            ],
            &[WVal::I64],
        ),
        (
            "emit_mesh3d_buffers",
            &[
                WVal::I64,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
            ],
            &[WVal::I64],
        ),
        ("host_material_id", &[WVal::I32], &[WVal::I64]),
        ("host_asset_id", &[WVal::I32], &[WVal::I64]),
    ];

    // 23 World-VM host imports registered by `host_api::register_world_host_functions`.
    const FROZEN_WORLD_IMPORTS: &[FrozenImport] = &[
        ("host_event_count", &[], &[WVal::I32]),
        ("host_event_kind", &[WVal::I32], &[WVal::I32]),
        ("host_event_id", &[WVal::I32], &[WVal::I64]),
        ("host_event_value", &[WVal::I32, WVal::I32], &[WVal::F32]),
        ("host_event_time_ms", &[WVal::I32], &[WVal::F64]),
        ("host_viewport_x", &[], &[WVal::F32]),
        ("host_viewport_y", &[], &[WVal::F32]),
        ("host_set_next_wake_ms", &[WVal::I32], &[]),
        (
            "audio_play_synth",
            &[
                WVal::I32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
            ],
            &[WVal::I32],
        ),
        ("host_window_count", &[], &[WVal::I32]),
        ("host_window_rect", &[WVal::I32, WVal::I32], &[WVal::I32]),
        ("host_lattice_target", &[WVal::I32], &[WVal::I32]),
        ("host_text_asset_len", &[WVal::I32], &[WVal::I32]),
        (
            "host_read_text_asset",
            &[WVal::I32, WVal::I32, WVal::I32, WVal::I32],
            &[WVal::I32],
        ),
        (
            "host_measure_background_text",
            &[WVal::I32, WVal::I32, WVal::F32, WVal::I32],
            &[WVal::I32],
        ),
        (
            "host_emit_background_text",
            &[
                WVal::I32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
            ],
            &[WVal::I32],
        ),
        (
            "emit_vector_path",
            &[
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
            ],
            &[WVal::I32],
        ),
        (
            "emit_vector_path_in",
            &[
                WVal::I64,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::I32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
            ],
            &[WVal::I32],
        ),
        ("host_chrome_slot_count", &[], &[WVal::I32]),
        (
            "host_chrome_slot_info",
            &[WVal::I32, WVal::I32],
            &[WVal::I32],
        ),
        (
            "host_chrome_slot_control",
            &[WVal::I32, WVal::I32],
            &[WVal::I64],
        ),
        (
            "host_emit_chrome_slot_group",
            &[WVal::I64, WVal::F32],
            &[WVal::I64],
        ),
        (
            "write_data_texture",
            &[WVal::I32, WVal::I32, WVal::I32, WVal::I32, WVal::I32],
            &[WVal::I32],
        ),
    ];

    assert_eq!(FROZEN_BASE_IMPORTS.len(), 21);
    assert_eq!(FROZEN_WORLD_IMPORTS.len(), 23);

    // (a) Introspect a live `wasmi::Linker` through `RecordingLinker` after base
    // and World-VM registrations, assert 1-to-1 equality with the frozen golden
    // table and `seeddesk_theme_sdk::ffi::IMPORTS`, and verify live linking of a
    // WASM module importing all 44 host functions.
    let collect_recorded = |recorded: &[(String, String, Vec<WVal>, Vec<WVal>)]| -> BTreeMap<
        String,
        (Vec<WVal>, Vec<WVal>),
    > {
        let mut out = BTreeMap::new();
        for (module, name, params, results) in recorded {
            assert_eq!(
                module, HOST_MODULE_NAME,
                "unexpected linker module `{module}::{name}`"
            );
            let prev = out.insert(name.clone(), (params.clone(), results.clone()));
            assert!(prev.is_none(), "duplicate linker import `{name}`");
        }
        out
    };

    let to_map = |entries: &[FrozenImport]| -> BTreeMap<String, (Vec<WVal>, Vec<WVal>)> {
        let mut out = BTreeMap::new();
        for &(name, params, results) in entries {
            let prev = out.insert(name.to_owned(), (params.to_vec(), results.to_vec()));
            assert!(prev.is_none(), "duplicate frozen entry `{name}`");
        }
        out
    };

    let to_builder_val = |ty: WVal| match ty {
        WVal::I32 => ValType::I32,
        WVal::I64 => ValType::I64,
        WVal::F32 => ValType::F32,
        WVal::F64 => ValType::F64,
        other => panic!("unexpected WASM ValType in ABI: {other:?}"),
    };

    let build_importing_module = |entries: &BTreeMap<String, (Vec<WVal>, Vec<WVal>)>| -> Vec<u8> {
        let mut b = WasmBuilder::default();
        for (name, (params, results)) in entries {
            let p: Vec<ValType> = params.iter().copied().map(to_builder_val).collect();
            let r: Vec<ValType> = results.iter().copied().map(to_builder_val).collect();
            b.import_func(HOST_MODULE_NAME, name, &p, &r);
        }
        b.add_func(&[], &[], &[], Vec::new(), Some("tick"));
        b.finish()
    };

    let engine = wasmi::Engine::default();
    let limits = wasmi::StoreLimitsBuilder::new().build();
    let mut store = wasmi::Store::new(
        &engine,
        SandboxHostState::new(limits, Vec::new(), Vec::new(), Vec::new()),
    );
    let mut linker = wasmi::Linker::<SandboxHostState>::new(&engine);
    let mut rec = host_api::RecordingLinker {
        linker: &mut linker,
        store: &mut store,
        recorded: Vec::new(),
    };
    host_api::register_host_functions_into(&mut rec).expect("register base host imports");

    let live_base = collect_recorded(&rec.recorded);
    let expected_base = to_map(FROZEN_BASE_IMPORTS);
    assert_eq!(rec.recorded.len(), 21);
    assert_eq!(live_base.len(), 21);
    assert_eq!(live_base, expected_base);

    // Live link check: a WASM module declaring all 21 base imports instantiates cleanly.
    let base_module = wasmi::Module::new(&engine, build_importing_module(&live_base)).unwrap();
    rec.linker
        .instantiate_and_start(&mut *rec.store, &base_module)
        .expect("live linker satisfies all 21 base imports with exact signatures");

    host_api::register_world_host_functions_into(&mut rec).expect("register world host imports");
    let live_all = collect_recorded(&rec.recorded);
    let mut expected_all = expected_base;
    for &(name, params, results) in FROZEN_WORLD_IMPORTS {
        let prev = expected_all.insert(name.to_owned(), (params.to_vec(), results.to_vec()));
        assert!(
            prev.is_none(),
            "world import `{name}` collides with base import"
        );
    }
    assert_eq!(rec.recorded.len(), 44);
    assert_eq!(live_all.len(), 44);
    assert_eq!(live_all, expected_all);

    // Live link check: a WASM module declaring all 44 imports instantiates cleanly.
    let all_module = wasmi::Module::new(&engine, build_importing_module(&live_all)).unwrap();
    rec.linker
        .instantiate_and_start(&mut *rec.store, &all_module)
        .expect("live linker satisfies all 44 base + world imports with exact signatures");

    // Live negative check: mismatched signature on an existing import fails linking.
    let mut bad_import = WasmBuilder::default();
    bad_import.import_func(HOST_MODULE_NAME, "host_time_ms", &[], &[ValType::I32]);
    bad_import.add_func(&[], &[], &[], Vec::new(), Some("tick"));
    let bad_module = wasmi::Module::new(&engine, bad_import.finish()).unwrap();
    assert!(
        rec.linker
            .instantiate_and_start(&mut *rec.store, &bad_module)
            .is_err(),
        "mismatched import signature must fail linking"
    );

    let sdk_val = |ty: sdk::ffi::ValueType| match ty {
        sdk::ffi::ValueType::I32 => WVal::I32,
        sdk::ffi::ValueType::I64 => WVal::I64,
        sdk::ffi::ValueType::F32 => WVal::F32,
        sdk::ffi::ValueType::F64 => WVal::F64,
    };
    let mut sdk_imports = BTreeMap::new();
    for import in sdk::ffi::IMPORTS {
        let params: Vec<WVal> = import.params.iter().copied().map(sdk_val).collect();
        let results: Vec<WVal> = import.result.into_iter().map(sdk_val).collect();
        let prev = sdk_imports.insert(import.name.to_owned(), (params, results));
        assert!(prev.is_none(), "duplicate SDK import `{}`", import.name);
    }
    assert_eq!(sdk::ffi::IMPORTS.len(), 44);
    assert_eq!(sdk_imports, live_all);

    // (b) Lock ABI constants across both renderer sandbox and `seeddesk-theme-sdk`.
    assert_eq!(HOST_MODULE_NAME, "seeddesk_theme_v1");
    assert_eq!(sdk::HOST_MODULE_NAME, HOST_MODULE_NAME);
    assert_eq!(THEME_WASM_ABI_VERSION, 1);
    assert_eq!(sdk::THEME_WASM_ABI_VERSION, THEME_WASM_ABI_VERSION);
    assert_eq!(
        seeddesk_appearance::appearance::theme::bundle::BUNDLE_SCHEMA,
        2
    );

    assert_eq!(HOST_ERR_FORBIDDEN, -1);
    assert_eq!(HOST_ERR_WRONG_PHASE, -2);
    assert_eq!(HOST_ERR_OUT_OF_RANGE, -3);
    assert_eq!(HOST_ERR_BAD_MEMORY, -4);
    assert_eq!(HOST_ERR_INVALID_INPUT, -5);
    assert_eq!(HOST_ERR_BUDGET_EXCEEDED, -6);
    assert_eq!(sdk::HOST_ERR_FORBIDDEN, HOST_ERR_FORBIDDEN);
    assert_eq!(sdk::HOST_ERR_WRONG_PHASE, HOST_ERR_WRONG_PHASE);
    assert_eq!(sdk::HOST_ERR_OUT_OF_RANGE, HOST_ERR_OUT_OF_RANGE);
    assert_eq!(sdk::HOST_ERR_BAD_MEMORY, HOST_ERR_BAD_MEMORY);
    assert_eq!(sdk::HOST_ERR_INVALID_INPUT, HOST_ERR_INVALID_INPUT);
    assert_eq!(sdk::HOST_ERR_BUDGET_EXCEEDED, HOST_ERR_BUDGET_EXCEEDED);

    assert_eq!(SANDBOX_WINDOW_RECT_BYTES, 28);
    assert_eq!(sdk::SANDBOX_WINDOW_RECT_BYTES, SANDBOX_WINDOW_RECT_BYTES);
    assert_eq!(CHROME_SLOT_INFO_BYTES, 64);
    assert_eq!(sdk::CHROME_SLOT_INFO_BYTES, CHROME_SLOT_INFO_BYTES);

    let host_events = [
        (
            WorldEvent::WindowMoved {
                window_id: 1,
                rect: [0.0; 4],
                velocity: [0.0; 2],
                timestamp_ms: 0.0,
            },
            sdk::WorldEvent::WindowMoved {
                window_id: 1,
                rect: [0.0; 4],
                velocity: [0.0; 2],
                timestamp_ms: 0.0,
            },
            1,
        ),
        (
            WorldEvent::WindowOpened {
                window_id: 2,
                rect: [0.0; 4],
                timestamp_ms: 0.0,
            },
            sdk::WorldEvent::WindowOpened {
                window_id: 2,
                rect: [0.0; 4],
                timestamp_ms: 0.0,
            },
            2,
        ),
        (
            WorldEvent::WindowClosed {
                window_id: 3,
                timestamp_ms: 0.0,
            },
            sdk::WorldEvent::WindowClosed {
                window_id: 3,
                timestamp_ms: 0.0,
            },
            3,
        ),
        (
            WorldEvent::PointerMoved {
                pos: [0.0; 2],
                vel: [0.0; 2],
                timestamp_ms: 0.0,
            },
            sdk::WorldEvent::PointerMoved {
                pos: [0.0; 2],
                vel: [0.0; 2],
                timestamp_ms: 0.0,
            },
            4,
        ),
        (
            WorldEvent::PointerButton {
                button: 1,
                pressed: true,
                pos: [0.0; 2],
                timestamp_ms: 0.0,
            },
            sdk::WorldEvent::PointerButton {
                button: 1,
                pressed: true,
                pos: [0.0; 2],
                timestamp_ms: 0.0,
            },
            5,
        ),
        (
            WorldEvent::ControlStateChanged {
                control_id: 6,
                value: 1.0,
            },
            sdk::WorldEvent::ControlStateChanged {
                control_id: 6,
                value: 1.0,
            },
            6,
        ),
        (
            WorldEvent::DisplayLayoutChanged {
                output_id: 7,
                bounds: [0.0; 4],
                scale: 1.0,
            },
            sdk::WorldEvent::DisplayLayoutChanged {
                output_id: 7,
                bounds: [0.0; 4],
                scale: 1.0,
            },
            7,
        ),
        (
            WorldEvent::OverflowResync { dropped_count: 8 },
            sdk::WorldEvent::OverflowResync { dropped_count: 8 },
            8,
        ),
    ];
    for (host_ev, sdk_ev, code) in host_events {
        assert_eq!(host_ev.kind_code(), code);
        assert_eq!(sdk_ev.kind_code(), code);
    }

    assert_eq!(ChromeSlotKind::PanelBarSpare as u32, 0);
    assert_eq!(ChromeSlotKind::WindowTitleSpare as u32, 1);
    assert_eq!(sdk::ChromeSlotKind::PanelBarSpare as u32, 0);
    assert_eq!(sdk::ChromeSlotKind::WindowTitleSpare as u32, 1);

    assert_eq!(sdk::WORLD_STEP_EXPORT, "world_step");
    assert_eq!(sdk::WORLD_RENDER_EXPORT, "world_render_output");
    assert_eq!(WINDOW_LATTICE_EXPORT, "eval_window_lattice");
    assert_eq!(sdk::WINDOW_LATTICE_EXPORT, WINDOW_LATTICE_EXPORT);

    // (c) Lock all 5 guest export signatures plus `memory` against both live
    // instantiation (`ThemeSandboxFactory`, `WorldVmFactory`) and negative rejection.
    let mut world_b = WasmBuilder::default();
    world_b.add_exported_memory(1, Some(1));
    world_b.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    world_b.add_func(
        &[ValType::I32],
        &[],
        &[],
        Vec::new(),
        Some("world_render_output"),
    );
    let mut lattice_body = Vec::new();
    op_i32_const(0, &mut lattice_body);
    world_b.add_func(
        &[
            ValType::I32,
            ValType::I32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
            ValType::I32,
            ValType::I32,
        ],
        &[ValType::I32],
        &[],
        lattice_body,
        Some("eval_window_lattice"),
    );
    let world_wasm = world_b.finish();
    let world_sandbox =
        ThemeSandboxFactory::new(&world_wasm, ThemeSandboxConfig::default()).unwrap();
    let world_factory = WorldVmFactory::new(&world_sandbox, EventModes::default())
        .expect("world exports match frozen signatures")
        .expect("world module recognized");
    assert!(world_factory.bends_windows());
    world_factory
        .probe_instantiate()
        .expect("world module instantiates with frozen exports + memory");

    let mut tick_b = WasmBuilder::default();
    tick_b.add_exported_memory(1, Some(1));
    tick_b.add_func(&[], &[], &[], Vec::new(), Some("tick"));
    tick_b.add_func(
        &[
            ValType::I32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
        ],
        &[],
        &[],
        Vec::new(),
        Some("on_event"),
    );
    let tick_wasm = tick_b.finish();
    let tick_factory = ThemeSandboxFactory::new(&tick_wasm, ThemeSandboxConfig::default()).unwrap();
    let _tick_instance = tick_factory
        .instantiate()
        .expect("tick + on_event + memory match frozen signatures");

    // Inspect the compiled exports directly via `wasmi::Module::exports` and lock all 5 + memory.
    let inspect_exports = |wasm: &[u8]| -> BTreeMap<String, (Vec<WVal>, Vec<WVal>)> {
        let module = wasmi::Module::new(&engine, wasm).unwrap();
        let mut funcs = BTreeMap::new();
        let mut saw_memory = false;
        for export in module.exports() {
            match export.ty() {
                wasmi::ExternType::Func(ty) => {
                    funcs.insert(
                        export.name().to_owned(),
                        (ty.params().to_vec(), ty.results().to_vec()),
                    );
                }
                wasmi::ExternType::Memory(_) => {
                    assert_eq!(export.name(), "memory");
                    saw_memory = true;
                }
                other => panic!("unexpected export `{}`: {other:?}", export.name()),
            }
        }
        assert!(saw_memory, "guest module must export `memory`");
        funcs
    };

    let mut observed_exports = inspect_exports(&world_wasm);
    observed_exports.extend(inspect_exports(&tick_wasm));
    let expected_exports = to_map(&[
        ("world_step", &[], &[]),
        ("world_render_output", &[WVal::I32], &[]),
        (
            "eval_window_lattice",
            &[
                WVal::I32,
                WVal::I32,
                WVal::F32,
                WVal::F32,
                WVal::F32,
                WVal::I32,
                WVal::I32,
            ],
            &[WVal::I32],
        ),
        ("tick", &[], &[]),
        (
            "on_event",
            &[WVal::I32, WVal::F32, WVal::F32, WVal::F32, WVal::F32],
            &[],
        ),
    ]);
    assert_eq!(observed_exports.len(), 5);
    assert_eq!(observed_exports, expected_exports);

    // Negative check: mutating any of the 5 guest export signatures must be rejected.
    let mut bad_step = WasmBuilder::default();
    bad_step.add_func(&[ValType::I32], &[], &[], Vec::new(), Some("world_step"));
    bad_step.add_func(
        &[ValType::I32],
        &[],
        &[],
        Vec::new(),
        Some("world_render_output"),
    );
    let bad_step_factory =
        ThemeSandboxFactory::new(&bad_step.finish(), ThemeSandboxConfig::default()).unwrap();
    assert!(WorldVmFactory::new(&bad_step_factory, EventModes::default()).is_err());

    let mut bad_render = WasmBuilder::default();
    bad_render.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    bad_render.add_func(&[], &[], &[], Vec::new(), Some("world_render_output"));
    let bad_render_factory =
        ThemeSandboxFactory::new(&bad_render.finish(), ThemeSandboxConfig::default()).unwrap();
    assert!(WorldVmFactory::new(&bad_render_factory, EventModes::default()).is_err());

    let mut bad_lattice = WasmBuilder::default();
    bad_lattice.add_func(&[], &[], &[], Vec::new(), Some("world_step"));
    bad_lattice.add_func(
        &[ValType::I32],
        &[],
        &[],
        Vec::new(),
        Some("world_render_output"),
    );
    bad_lattice.add_func(&[], &[], &[], Vec::new(), Some("eval_window_lattice"));
    let bad_lattice_factory =
        ThemeSandboxFactory::new(&bad_lattice.finish(), ThemeSandboxConfig::default()).unwrap();
    assert!(WorldVmFactory::new(&bad_lattice_factory, EventModes::default()).is_err());

    let mut bad_tick = WasmBuilder::default();
    bad_tick.add_func(&[ValType::I32], &[], &[], Vec::new(), Some("tick"));
    let bad_tick_factory =
        ThemeSandboxFactory::new(&bad_tick.finish(), ThemeSandboxConfig::default()).unwrap();
    assert!(bad_tick_factory.instantiate().is_err());

    let mut bad_event = WasmBuilder::default();
    bad_event.add_func(&[], &[], &[], Vec::new(), Some("tick"));
    bad_event.add_func(&[ValType::I32], &[], &[], Vec::new(), Some("on_event"));
    let bad_event_factory =
        ThemeSandboxFactory::new(&bad_event.finish(), ThemeSandboxConfig::default()).unwrap();
    assert!(bad_event_factory.instantiate().is_err());
}

//! Deterministic tests for chrome slots and control impulses: what a world
//! module is handed of unused chrome, what it may put there, and when it is
//! told the bar's controls switching.

use std::sync::Arc;

use seeddesk_scene::{NodeId, NodeKind, RectF, SceneNode};

use super::*;
use crate::test_support::wasm::{
    import_emit_group, import_emit_sdf_box, op_call, op_drop, op_f32_const, op_i32_const,
    op_i64_const, op_local_get, op_local_set, ValType, WasmBuilder,
};
use crate::AccessibilityOverrides;

const SLOT_ID: u64 = 0x1_0000_0007;
const CONTROL: u64 = 0x42;
/// Where the module keeps the newest control it was told of, its value, and
/// the slot record `host_chrome_slot_info` writes.
const LAST_CONTROL: u32 = 0;
const LAST_VALUE: u32 = 8;
const SLOT_RECORD: u32 = 64;
const PATH: i32 = 512;

const IF: [u8; 2] = [0x04, 0x40];
const END: u8 = 0x0B;
const I32_EQ: u8 = 0x46;
const F32_CONVERT_I64_S: u8 = 0xB4;
const F32_ADD: u8 = 0x92;

fn f32_load(offset: u32, body: &mut Vec<u8>) {
    op_i32_const(0, body);
    body.extend([0x2A, 2]);
    crate::test_support::wasm::uleb128(offset, body);
}

fn f32_store(offset: u32, body: &mut Vec<u8>) {
    body.extend([0x38, 2]);
    crate::test_support::wasm::uleb128(offset, body);
}

fn i64_load(offset: u32, body: &mut Vec<u8>) {
    op_i32_const(0, body);
    body.extend([0x29, 3]);
    crate::test_support::wasm::uleb128(offset, body);
}

fn i64_store(offset: u32, body: &mut Vec<u8>) {
    body.extend([0x37, 3]);
    crate::test_support::wasm::uleb128(offset, body);
}

/// A triangle inside the test slot's strip, as `emit_vector_path` reads it.
fn triangle() -> Vec<u8> {
    let mut bytes = Vec::new();
    for (verb, x, y) in [
        (0u32, 410.0f32, 6.0f32),
        (1, 440.0, 6.0),
        (1, 425.0, 30.0),
        (4, 0.0, 0.0),
    ] {
        bytes.extend(verb.to_le_bytes());
        for value in [x, y, 0.0, 0.0, 0.0, 0.0] {
            bytes.extend(value.to_le_bytes());
        }
    }
    bytes
}

/// A world that remembers the newest control it was told of and, in every
/// slot it is handed, draws a box over the slot's strip and a triangle; it
/// also tries a chrome group of its own, which its bundle does not allow.
/// Its background box tells the test the control (as `x`) and its value
/// plus two (as the width), and how many controls the slot links plus the
/// second control's name (as `y`).
fn slot_module() -> Vec<u8> {
    use ValType::{F32, I32, I64};
    let mut b = WasmBuilder::default();
    let event_count = b.import_func(HOST_MODULE_NAME, "host_event_count", &[], &[I32]);
    let event_kind = b.import_func(HOST_MODULE_NAME, "host_event_kind", &[I32], &[I32]);
    let event_id = b.import_func(HOST_MODULE_NAME, "host_event_id", &[I32], &[I64]);
    let event_value = b.import_func(HOST_MODULE_NAME, "host_event_value", &[I32, I32], &[F32]);
    let slot_count = b.import_func(HOST_MODULE_NAME, "host_chrome_slot_count", &[], &[I32]);
    let slot_info = b.import_func(
        HOST_MODULE_NAME,
        "host_chrome_slot_info",
        &[I32, I32],
        &[I32],
    );
    let slot_control = b.import_func(
        HOST_MODULE_NAME,
        "host_chrome_slot_control",
        &[I32, I32],
        &[I64],
    );
    let slot_group = b.import_func(
        HOST_MODULE_NAME,
        "host_emit_chrome_slot_group",
        &[I64, F32],
        &[I64],
    );
    let path_in = b.import_func(
        HOST_MODULE_NAME,
        "emit_vector_path_in",
        &[I64, I32, I32, I32, I32, I32, I32, F32, F32, F32],
        &[I32],
    );
    let sdf_box = import_emit_sdf_box(&mut b);
    let group = import_emit_group(&mut b);
    b.add_exported_memory(1, Some(1));
    b.add_data_segment(PATH, triangle());

    // world_step: for each ControlStateChanged, keep its id and value.
    let event = 0;
    let mut step = Vec::new();
    op_i32_const(0, &mut step);
    op_local_set(event, &mut step);
    step.extend([0x02, 0x40, 0x03, 0x40]);
    op_local_get(event, &mut step);
    op_call(event_count, &mut step);
    step.extend([0x48, 0x45, 0x0D, 1]);
    op_local_get(event, &mut step);
    op_call(event_kind, &mut step);
    op_i32_const(6, &mut step);
    step.push(I32_EQ);
    step.extend(IF);
    op_i32_const(0, &mut step);
    op_local_get(event, &mut step);
    op_call(event_id, &mut step);
    i64_store(LAST_CONTROL, &mut step);
    op_i32_const(0, &mut step);
    op_local_get(event, &mut step);
    op_i32_const(0, &mut step);
    op_call(event_value, &mut step);
    f32_store(LAST_VALUE, &mut step);
    step.push(END);
    op_local_get(event, &mut step);
    op_i32_const(1, &mut step);
    step.push(0x6A);
    op_local_set(event, &mut step);
    step.extend([0x0C, 0, END, END]);
    b.add_func(&[], &[], &[(1, I32)], step, Some("world_step"));

    // world_render_output(output)
    let slot = 1;
    let mut render = Vec::new();
    op_call(slot_count, &mut render);
    render.extend(IF);
    op_i32_const(0, &mut render);
    op_i32_const(SLOT_RECORD as i32, &mut render);
    op_call(slot_info, &mut render);
    op_drop(&mut render);
    i64_load(SLOT_RECORD, &mut render);
    op_f32_const(1.0, &mut render);
    op_call(slot_group, &mut render);
    op_local_set(slot, &mut render);
    op_local_get(slot, &mut render);
    for offset in [16, 20, 24, 28] {
        f32_load(SLOT_RECORD + offset, &mut render);
    }
    for value in [0.0, 1.0, 0.5, 0.0, 1.0] {
        op_f32_const(value, &mut render);
    }
    op_i32_const(DecorationLayer::WindowChromeDecoration as i32, &mut render);
    op_call(sdf_box, &mut render);
    op_drop(&mut render);
    op_local_get(slot, &mut render);
    op_i32_const(DecorationLayer::WindowChromeDecoration as i32, &mut render);
    op_i32_const(PATH, &mut render);
    op_i32_const(4, &mut render);
    op_i32_const(vector_paths::VECTOR_PATH_FILL as i32, &mut render);
    op_i32_const(-1, &mut render);
    op_i32_const(0, &mut render);
    for value in [1.0, 4.0, 1.0] {
        op_f32_const(value, &mut render);
    }
    op_call(path_in, &mut render);
    op_drop(&mut render);
    render.push(END);
    // A chrome group of its own is refused: its bundle names no chrome layer.
    for value in [0.0, 0.0, 0.0, 1.0] {
        op_f32_const(value, &mut render);
    }
    op_i32_const(DecorationLayer::WindowChromeDecoration as i32, &mut render);
    op_call(group, &mut render);
    op_drop(&mut render);
    // The background box telling the test what the module knows.
    op_i64_const(0, &mut render);
    i64_load(LAST_CONTROL, &mut render);
    render.push(F32_CONVERT_I64_S);
    op_i32_const(0, &mut render);
    render.extend([0x28, 2]);
    crate::test_support::wasm::uleb128(SLOT_RECORD + 48, &mut render);
    render.push(0xB2);
    op_i32_const(0, &mut render);
    op_i32_const(1, &mut render);
    op_call(slot_control, &mut render);
    render.push(F32_CONVERT_I64_S);
    render.push(F32_ADD);
    f32_load(LAST_VALUE, &mut render);
    op_f32_const(2.0, &mut render);
    render.push(F32_ADD);
    for value in [1.0, 0.0, 1.0, 1.0, 1.0, 1.0] {
        op_f32_const(value, &mut render);
    }
    op_i32_const(DecorationLayer::Background as i32, &mut render);
    op_call(sdf_box, &mut render);
    op_drop(&mut render);
    b.add_func(
        &[I32],
        &[],
        &[(1, I64)],
        render,
        Some("world_render_output"),
    );
    b.finish()
}

fn runner(policy: WorldPolicy) -> WorldVmRunner {
    let config = ThemeSandboxConfig {
        allowed_layers: vec![DecorationLayer::Background],
        ..ThemeSandboxConfig::default()
    };
    let sandbox = ThemeSandboxFactory::new(&slot_module(), config).unwrap();
    let factory = WorldVmFactory::new(&sandbox, EventModes::default())
        .unwrap()
        .unwrap();
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(policy);
    runner.install(Some(factory));
    runner
}

fn bar_slot() -> ChromeSlot {
    ChromeSlot {
        slot_id: SLOT_ID,
        kind: ChromeSlotKind::PanelBarSpare,
        edge_flags: 0,
        bounds: RectF::new(400.0, 2.0, 300.0, 36.0),
        anchor: [120.0, 37.0, 280.0, 3.0],
        visible_clips: vec![
            RectF::new(400.0, 2.0, 300.0, 36.0),
            RectF::new(120.0, 37.0, 280.0, 3.0),
        ],
        linked_controls: vec![CONTROL, 0x77],
        active_control_index: Some(0),
        anonymized_target_id: 0,
    }
}

/// The output with the bar's text and buttons as host zones over all of it.
fn request(slots: Vec<ChromeSlot>) -> WorldRenderRequest {
    let mut protected = HostProtectedZones::default();
    protected.push(
        ProtectedZoneKind::HostText,
        RectF::new(0.0, 0.0, 1920.0, 40.0),
    );
    protected.set_chrome_slots(slots);
    WorldRenderRequest {
        viewport: RectF::new(0.0, 0.0, 1920.0, 1080.0),
        scale_factor: 1.0,
        protected,
    }
}

fn draw(runner: &WorldVmRunner, slots: Vec<ChromeSlot>, now_ms: f64) -> Arc<OutputSnapshot> {
    runner.advance(now_ms);
    runner.wait_idle();
    runner.request_output_render(1, request(slots));
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    runner.latest_snapshot(1).expect("drawn")
}

fn background_box(snapshot: &OutputSnapshot) -> RectF {
    snapshot
        .decorations
        .iter()
        .find_map(|dec| match (&dec.node.kind, dec.layer) {
            (NodeKind::SdfBox { bounds, .. }, DecorationLayer::Background) => Some(*bounds),
            _ => None,
        })
        .expect("background box")
}

fn in_slot(snapshot: &OutputSnapshot) -> Vec<&EmittedDecoration> {
    snapshot
        .decorations
        .iter()
        .filter(|dec| dec.chrome_slot.is_some())
        .collect()
}

#[test]
fn a_module_decorates_only_the_slots_it_is_handed_and_over_host_zones_only_inside_them() {
    let runner = runner(WorldPolicy::default());
    let snapshot = draw(&runner, vec![bar_slot()], 16.0);
    let slotted = in_slot(&snapshot);
    assert_eq!(slotted.len(), 3, "{:?}", snapshot.decorations);
    assert!(slotted.iter().all(|dec| dec.chrome_slot == Some(SLOT_ID)
        && dec.layer == DecorationLayer::WindowChromeDecoration));
    let group = slotted
        .iter()
        .find(|dec| dec.parent_id.is_none())
        .expect("the slot's group");
    let NodeKind::Group { children, .. } = &group.node.kind else {
        panic!("a group");
    };
    assert_eq!(children.len(), 2);
    assert!(slotted.iter().any(|dec| matches!(
        dec.node.kind,
        NodeKind::SdfBox { bounds, .. } if bounds == RectF::new(400.0, 2.0, 300.0, 36.0)
    )));
    assert!(slotted
        .iter()
        .any(|dec| matches!(dec.node.kind, NodeKind::VectorPath { .. })));
    // Nothing else stands on the chrome layer: its own chrome group was refused.
    assert!(snapshot.decorations.iter().all(|dec| dec.layer
        != DecorationLayer::WindowChromeDecoration
        || dec.chrome_slot.is_some()));
    // Two linked controls, the second named 0x77.
    assert_eq!(background_box(&snapshot).y, 2.0 + 0x77 as f32);

    // Handed no slot, it draws nothing in one, and is told of no control in one (the record
    // it kept from before still counts two).
    let bare = draw(&runner, Vec::new(), 32.0);
    assert!(in_slot(&bare).is_empty());
    assert_eq!(background_box(&bare).y, 2.0);
}

#[test]
fn control_impulses_need_linking_controls_and_never_the_pointer() {
    for (allow_link_controls, pointer_withheld, host_card_shown, told) in [
        (true, true, false, true),
        (true, false, false, true),
        (false, false, false, false),
        (true, true, true, false),
    ] {
        let runner = runner(WorldPolicy {
            pointer_withheld,
            host_card_shown,
            allow_link_controls,
            ..WorldPolicy::default()
        });
        runner.push_event(WorldEvent::ControlStateChanged {
            control_id: CONTROL,
            value: 0.5,
        });
        let shown = background_box(&draw(&runner, Vec::new(), 16.0));
        let expected = if told {
            (CONTROL as f32, 2.5)
        } else {
            (0.0, 2.0)
        };
        assert_eq!(
            (shown.x, shown.width),
            expected,
            "links {allow_link_controls} pointer withheld {pointer_withheld} card {host_card_shown}"
        );
    }
    // Withdrawing the permission takes back an impulse not yet told.
    let runner = runner(WorldPolicy {
        allow_link_controls: true,
        ..WorldPolicy::default()
    });
    runner.push_event(WorldEvent::ControlStateChanged {
        control_id: CONTROL,
        value: -1.0,
    });
    runner.set_policy(WorldPolicy::default());
    assert_eq!(background_box(&draw(&runner, Vec::new(), 16.0)).x, 0.0);
}

#[test]
fn a_control_changing_is_control_input_and_not_pointer_input() {
    let control = WorldEvent::ControlStateChanged {
        control_id: 1,
        value: 1.0,
    };
    assert!(control.is_control_input() && !control.is_pointer_input());
    let pointer = WorldEvent::PointerMoved {
        pos: [0.0; 2],
        vel: [0.0; 2],
        timestamp_ms: 0.0,
    };
    assert!(pointer.is_pointer_input() && !pointer.is_control_input());
    let mut queue = WorldEventQueue::new(EventModes::default());
    queue.push(control);
    queue.push(pointer);
    queue.withhold(WorldEvent::is_pointer_input);
    let mut kept = Vec::new();
    queue.drain_into(&mut kept);
    assert_eq!(kept, vec![control]);
}

fn slotted(id: u64, parent: Option<u64>, slot: Option<u64>, kind: NodeKind) -> EmittedDecoration {
    EmittedDecoration {
        layer: DecorationLayer::WindowChromeDecoration,
        parent_id: parent.map(|p| NodeId(SANDBOX_NODE_ID_BASE + p)),
        node: SceneNode::new(NodeId(SANDBOX_NODE_ID_BASE + id), kind),
        material: MaterialPassTraits::default(),
        chrome_slot: slot,
    }
}

fn group(children: &[u64]) -> NodeKind {
    NodeKind::Group {
        transform: seeddesk_scene::Transform3D::IDENTITY,
        clip: None,
        opacity: 1.0,
        tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
        children: children
            .iter()
            .map(|c| NodeId(SANDBOX_NODE_ID_BASE + c))
            .collect(),
    }
}

fn plate(x: f32, y: f32) -> NodeKind {
    NodeKind::SdfBox {
        bounds: RectF::new(x, y, 20.0, 20.0),
        corners: [seeddesk_scene::CornerSpec::Square; 4],
        fill: seeddesk_scene::BoxFill::Solid(seeddesk_scene::ColorRgba([1.0, 0.0, 0.0, 1.0])),
        border_width: 0.0,
        border_color: seeddesk_scene::ColorRgba::TRANSPARENT,
        shadow: None,
    }
}

fn sanitize(
    emitted: Vec<EmittedDecoration>,
    accessibility: AccessibilityOverrides,
) -> (Vec<EmittedDecoration>, SanitizeStats) {
    sanitize_decorations(
        emitted,
        &[DecorationLayer::Background],
        &request(vec![bar_slot()]).protected,
        accessibility,
        SandboxPlanePolicy::Normal,
        [1920.0, 1080.0],
    )
}

#[test]
fn a_slot_holds_only_pictures_that_show_in_it_and_only_its_own_children() {
    let glyphs = NodeKind::GlyphRun {
        bounds: RectF::new(420.0, 10.0, 40.0, 16.0),
        origin: [420.0, 22.0],
        color: seeddesk_scene::ColorRgba([1.0; 4]),
        font_id: 0,
        font_size_px: 14.0,
        glyphs: vec![seeddesk_scene::PositionedGlyph {
            glyph_id: 1,
            x: 0.0,
            y: 0.0,
            advance: 8.0,
        }],
        shown_line: None,
    };
    let emitted = vec![
        slotted(0, None, Some(SLOT_ID), group(&[1, 2, 3, 4, 5, 10])),
        // Over the host's text zone, but inside the strip: kept.
        slotted(1, Some(0), Some(SLOT_ID), plate(420.0, 10.0)),
        // On the rail: kept.
        slotted(2, Some(0), Some(SLOT_ID), plate(200.0, 30.0)),
        // Outside every clip: dropped.
        slotted(3, Some(0), Some(SLOT_ID), plate(10.0, 10.0)),
        // Text is never a slot's.
        slotted(4, Some(0), Some(SLOT_ID), glyphs),
        // A child claiming no slot under a slot's group.
        slotted(5, Some(0), None, plate(430.0, 10.0)),
        // A slot the host never handed.
        slotted(6, None, Some(99), group(&[7])),
        slotted(7, Some(6), Some(99), plate(430.0, 10.0)),
        // Chrome decorations outside any slot still keep off every host zone.
        slotted(8, None, None, group(&[9])),
        slotted(9, Some(8), None, plate(430.0, 10.0)),
        // Nor is a shader pass ever a slot's: the host may draw a slot once a piece.
        slotted(
            10,
            Some(0),
            Some(SLOT_ID),
            NodeKind::MaterialPass {
                bounds: RectF::new(420.0, 10.0, 40.0, 16.0),
                shader_id: seeddesk_scene::ShaderId(5),
                uniforms: [0.0; 16],
                inputs: Vec::new(),
                ping_pong_id: None,
                quality_cost: 1,
            },
        ),
    ];
    let (kept, stats) = sanitize(emitted.clone(), AccessibilityOverrides::default());
    let ids: Vec<u64> = kept
        .iter()
        .map(|dec| dec.node.id.0 - SANDBOX_NODE_ID_BASE)
        .collect();
    assert_eq!(ids, vec![0, 1, 2], "{stats:?}");
    let NodeKind::Group { children, .. } = &kept[0].node.kind else {
        panic!("a group");
    };
    assert_eq!(children.len(), 2);
    assert!(stats.stripped_offscreen >= 1 && stats.stripped_forbidden_kind >= 4);

    // Stillness takes every slot's decoration; High contrast all of them.
    for accessibility in [
        AccessibilityOverrides {
            reduce_motion: true,
            ..Default::default()
        },
        AccessibilityOverrides {
            screen_effects_off: true,
            ..Default::default()
        },
        AccessibilityOverrides {
            high_contrast: true,
            ..Default::default()
        },
    ] {
        let (kept, _) = sanitize(emitted.clone(), accessibility);
        assert!(
            kept.iter().all(|dec| dec.chrome_slot.is_none()),
            "{accessibility:?}"
        );
    }
}

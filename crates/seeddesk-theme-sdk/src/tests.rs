//! The interface's numbers and layouts, which hold with and without the mock
//! host.

use std::string::{String, ToString};
use std::vec::Vec;

use crate::ffi::{ValueType, IMPORTS};
use crate::*;

/// Every import as the sandbox registers it: name, arguments, answer. `i` and
/// `I` are 32 and 64 bit integers, `f` and `F` floats.
const REGISTERED: [(&str, &str, &str); 44] = [
    ("host_time_ms", "", "F"),
    ("host_dt_ms", "", "f"),
    ("host_frame_seq", "", "I"),
    ("host_pointer_x", "", "f"),
    ("host_pointer_y", "", "f"),
    ("host_pointer_vx", "", "f"),
    ("host_pointer_vy", "", "f"),
    ("host_viewport_w", "", "f"),
    ("host_viewport_h", "", "f"),
    ("host_scale_factor", "", "f"),
    ("host_reduce_motion", "", "i"),
    ("host_high_contrast", "", "i"),
    ("host_screen_effects_off", "", "i"),
    ("emit_group", "ffffi", "I"),
    ("emit_sdf_box", "Ifffffffffi", "I"),
    ("emit_image_asset", "IIffffffffi", "I"),
    ("emit_material_pass", "IIffffffffIi", "I"),
    ("emit_mesh3d_quad", "Ifffffffffffi", "I"),
    ("emit_mesh3d_buffers", "Iiiiiiiii", "I"),
    ("host_event_count", "", "i"),
    ("host_event_kind", "i", "i"),
    ("host_event_id", "i", "I"),
    ("host_event_value", "ii", "f"),
    ("host_event_time_ms", "i", "F"),
    ("host_viewport_x", "", "f"),
    ("host_viewport_y", "", "f"),
    ("host_set_next_wake_ms", "i", ""),
    ("audio_play_synth", "ifffffff", "i"),
    ("host_window_count", "", "i"),
    ("host_window_rect", "ii", "i"),
    ("host_lattice_target", "i", "i"),
    ("host_text_asset_len", "i", "i"),
    ("host_read_text_asset", "iiii", "i"),
    ("host_measure_background_text", "iifi", "i"),
    ("host_emit_background_text", "ifffiii", "i"),
    ("emit_vector_path", "iiiiiifff", "i"),
    ("write_data_texture", "iiiii", "i"),
    ("emit_vector_path_in", "Iiiiiiifff", "i"),
    ("host_chrome_slot_count", "", "i"),
    ("host_chrome_slot_info", "ii", "i"),
    ("host_chrome_slot_control", "ii", "I"),
    ("host_emit_chrome_slot_group", "If", "I"),
    ("host_material_id", "i", "I"),
    ("host_asset_id", "i", "I"),
];

fn letters(types: &[ValueType]) -> String {
    let letter = |value: &ValueType| match value {
        ValueType::I32 => 'i',
        ValueType::I64 => 'I',
        ValueType::F32 => 'f',
        ValueType::F64 => 'F',
    };
    types.iter().map(letter).collect()
}

#[test]
fn every_import_has_the_signature_the_sandbox_registers() {
    assert_eq!(HOST_MODULE_NAME, "seeddesk_theme_v1");
    assert_eq!(THEME_WASM_ABI_VERSION, 1);
    let declared: Vec<_> = IMPORTS
        .iter()
        .map(|import| {
            let result = import.result.as_slice();
            (import.name, letters(import.params), letters(result))
        })
        .collect();
    let registered: Vec<_> = REGISTERED
        .iter()
        .map(|(name, params, result)| (*name, params.to_string(), result.to_string()))
        .collect();
    assert_eq!(declared, registered);
}

#[test]
fn error_codes_go_there_and_back() {
    let errors = [
        HostError::Forbidden,
        HostError::WrongPhase,
        HostError::OutOfRange,
        HostError::BadMemory,
        HostError::InvalidInput,
        HostError::BudgetExceeded,
        HostError::Unknown(-7),
    ];
    for (code, error) in (1..).map(|n: i32| -n).zip(errors) {
        assert_eq!(error.code(), code);
        assert_eq!(HostError::from_code(code), Some(error));
        assert_eq!(HostError::check(code), Err(error));
        assert!(!error.to_string().is_empty());
    }
    assert_eq!(HostError::from_code(0), None);
    assert_eq!(HostError::check(12), Ok(12));
}

#[test]
fn a_window_record_has_the_sandbox_s_layout() {
    let window = AnonymizedWindowRect {
        id: 0x1122_3344_5566_7788,
        rect: [1.5, -2.0, 640.0, 480.25],
        focused: true,
    };
    let bytes = window.to_wire_bytes();
    assert_eq!(bytes.len(), 28);
    assert_eq!(bytes[..8], [0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11]);
    assert_eq!(bytes[8..12], 1.5f32.to_le_bytes());
    assert_eq!(bytes[12..16], (-2.0f32).to_le_bytes());
    assert_eq!(bytes[16..20], 640.0f32.to_le_bytes());
    assert_eq!(bytes[20..24], 480.25f32.to_le_bytes());
    assert_eq!(bytes[24..], [1, 0, 0, 0]);
    assert_eq!(AnonymizedWindowRect::from_wire_bytes(&bytes), window);
}

/// The bytes the host reads where `record` lies.
fn memory_of<T: Copy, const SIZE: usize>(record: &T) -> [u8; SIZE] {
    assert_eq!(size_of::<T>(), SIZE);
    // SAFETY: only given the interface's `repr(C)` records of 4-byte numbers,
    // which have no padding, and of just this size.
    unsafe { core::ptr::from_ref(record).cast::<[u8; SIZE]>().read() }
}

fn words(numbers: &[u32]) -> Vec<u8> {
    numbers
        .iter()
        .flat_map(|number| number.to_le_bytes())
        .collect()
}

#[test]
fn mesh_records_lie_in_memory_as_the_sandbox_reads_them() {
    let vertex = Mesh3dVertex {
        pos: [1.0, 2.0, 3.0],
        normal: [4.0, 5.0, 6.0],
        uv: [7.0, 8.0],
        color: 0x1122_3344,
    };
    let bytes: [u8; SANDBOX_MESH3D_VERTEX_BYTES] = memory_of(&vertex);
    let mut expected: Vec<u32> = (1..=8).map(|n| (n as f32).to_bits()).collect();
    expected.push(0x1122_3344);
    assert_eq!(bytes[..], words(&expected));
    assert_eq!(bytes[32..], [0x44, 0x33, 0x22, 0x11]);

    let pose = MeshPose {
        center: [5.0, 6.0, 7.0],
        rotation: [8.0, 9.0, 10.0],
    };
    let desc = Mesh3dDesc::new(Rect::new(1.0, 2.0, 3.0, 4.0), pose)
        .with_material(11.0, 12.0)
        .with_opacity(13.0);
    let bytes: [u8; SANDBOX_MESH3D_DESCRIPTOR_BYTES] = memory_of(&desc);
    let mut expected: Vec<u32> = (1..=13).map(|n| (n as f32).to_bits()).collect();
    expected.push(MESH3D_CULL_BACK_FACES);
    assert_eq!(bytes[..], words(&expected));
    let bytes: [u8; SANDBOX_MESH3D_DESCRIPTOR_BYTES] = memory_of(&desc.double_sided());
    assert_eq!(bytes[52..], [0; 4]);

    let light = Mesh3dLight::point([1.0, 2.0, 3.0], 0x5566_7788, 4.0, 5.0);
    let bytes: [u8; SANDBOX_MESH3D_LIGHT_BYTES] = memory_of(&light);
    let [x, y, z, intensity, radius] = [1.0f32, 2.0, 3.0, 4.0, 5.0].map(f32::to_bits);
    let expected = [MESH3D_LIGHT_POINT, x, y, z, 0x5566_7788, intensity, radius];
    assert_eq!(bytes[..], words(&expected));
    let light = Mesh3dLight::directional([1.0, 2.0, 3.0], 0, 1.0);
    let bytes: [u8; SANDBOX_MESH3D_LIGHT_BYTES] = memory_of(&light);
    assert_eq!(bytes[..4], MESH3D_LIGHT_DIRECTIONAL.to_le_bytes());
}

#[test]
fn colours_pack_red_first_and_round() {
    assert_eq!(rgba_u32(0x12, 0x34, 0x56, 0x78), 0x1234_5678);
    assert_eq!(pack_rgba_u32([1.0, 0.5, 0.0, 1.0]), 0xFF80_00FF);
    assert_eq!(
        pack_rgba_u32([7.0, -7.0, f32::NAN, f32::INFINITY]),
        0xFF00_00FF
    );
    for channel in 0..=255 {
        let packed = rgba_u32(channel, 255 - channel, channel / 2, 255);
        assert_eq!(pack_rgba_u32(unpack_rgba_u32(packed)), packed);
    }
}

/// One event of each kind, every number it carries other than 0.
pub(crate) fn some_of_each_event() -> [WorldEvent; 8] {
    [
        WorldEvent::WindowMoved {
            window_id: u64::MAX,
            rect: [1.0, 2.0, 3.0, 4.0],
            velocity: [5.0, 6.0],
            timestamp_ms: 7.5,
        },
        WorldEvent::WindowOpened {
            window_id: 2,
            rect: [1.0, 2.0, 3.0, 4.0],
            timestamp_ms: 8.5,
        },
        WorldEvent::WindowClosed {
            window_id: 3,
            timestamp_ms: 9.5,
        },
        WorldEvent::PointerMoved {
            pos: [1.0, 2.0],
            vel: [3.0, 4.0],
            timestamp_ms: 10.5,
        },
        WorldEvent::PointerButton {
            button: 0x110,
            pressed: true,
            pos: [1.0, 2.0],
            timestamp_ms: 11.5,
        },
        WorldEvent::ControlStateChanged {
            control_id: 6,
            value: 0.25,
        },
        WorldEvent::DisplayLayoutChanged {
            output_id: 7,
            bounds: [1.0, 2.0, 3.0, 4.0],
            scale: 1.5,
        },
        WorldEvent::OverflowResync { dropped_count: 8 },
    ]
}

#[test]
fn every_event_survives_its_wire_form() {
    for (kind, event) in (1..).zip(some_of_each_event()) {
        assert_eq!(event.kind_code(), kind);
        let read = WorldEvent::from_wire(kind, event.id(), event.values(), event.timestamp_ms());
        assert_eq!(read, Some(event));
    }
    assert_eq!(WorldEvent::from_wire(0, 0, [0.0; 6], 0.0), None);
    assert_eq!(WorldEvent::from_wire(9, 0, [0.0; 6], 0.0), None);
}

#[test]
fn event_fields_are_in_the_sandbox_s_order() {
    let values = some_of_each_event().map(|event| event.values());
    assert_eq!(values[0], [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    assert_eq!(values[1], [1.0, 2.0, 3.0, 4.0, 0.0, 0.0]);
    assert_eq!(values[2], [0.0; 6]);
    assert_eq!(values[3], [1.0, 2.0, 3.0, 4.0, 0.0, 0.0]);
    assert_eq!(values[4], [1.0, 2.0, 1.0, 0.0, 0.0, 0.0]);
    assert_eq!(values[5], [0.25, 0.0, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!(values[6], [1.0, 2.0, 3.0, 4.0, 1.5, 0.0]);
    assert_eq!(values[7], [0.0; 6]);
}

#[test]
fn path_commands_are_28_bytes_with_the_verb_first() {
    let commands = [
        PathCommand::MoveTo([1.0, 2.0]),
        PathCommand::LineTo([3.0, 4.0]),
        PathCommand::QuadTo([5.0, 6.0], [7.0, 8.0]),
        PathCommand::CubicTo([9.0, 10.0], [11.0, 12.0], [13.0, 14.0]),
        PathCommand::Close,
    ];
    let expected: [(u32, &[f32]); 5] = [
        (0, &[1.0, 2.0]),
        (1, &[3.0, 4.0]),
        (2, &[5.0, 6.0, 7.0, 8.0]),
        (3, &[9.0, 10.0, 11.0, 12.0, 13.0, 14.0]),
        (4, &[]),
    ];
    let mut path = VectorPathBuilder::<5>::new();
    for command in commands {
        path.push(command);
    }
    assert_eq!(path.check(), Ok(()));
    assert_eq!(path.as_wire_bytes().len(), 5 * SANDBOX_VECTOR_COMMAND_BYTES);
    for (record, (verb, points)) in path.as_wire_bytes().chunks(28).zip(expected) {
        assert_eq!(record[..4], verb.to_le_bytes());
        for slot in 0..6 {
            let value = points.get(slot).copied().unwrap_or(0.0);
            assert_eq!(record[4 + slot * 4..][..4], value.to_le_bytes());
        }
    }
    assert!(path.commands().eq(commands));
    assert_eq!(PathCommand::from_wire_bytes(&[9; 28]), None);
}

#[test]
fn a_path_that_does_not_fit_or_is_malformed_is_never_drawn_in_part() {
    let mut path = VectorPathBuilder::<2>::new();
    assert_eq!(path.check(), Err(HostError::InvalidInput), "empty");
    path.move_to([0.0; 2]).line_to([1.0; 2]).close();
    assert_eq!(path.check(), Err(HostError::BudgetExceeded));
    path.clear().line_to([1.0; 2]);
    assert_eq!(path.check(), Err(HostError::InvalidInput), "no start");
    path.clear().move_to([0.0, f32::NAN]);
    assert_eq!(path.check(), Err(HostError::InvalidInput), "not a number");
    path.move_to([0.0; 2]);
    assert_eq!(path.check(), Err(HostError::InvalidInput), "stays spoiled");
    path.clear().move_to([0.0; 2]).close();
    assert_eq!(path.check(), Ok(()));
    assert_eq!(path.remaining(), 0);
}

#[test]
fn path_flags_match_the_interface() {
    assert_eq!(PathStyle::filled(1).flags(), VECTOR_PATH_FILL);
    let stroke = Stroke::new(1, 2.0);
    assert_eq!(PathStyle::stroked(stroke).flags(), VECTOR_PATH_STROKE);
    let round = PathStyle::stroked(stroke.rounded());
    assert_eq!(round.flags(), 0b0101_0010);
    let everything = PathStyle {
        fill: Some(1),
        stroke: Some(Stroke {
            cap: LineCap::Square,
            join: LineJoin::Bevel,
            ..stroke
        }),
        even_odd: true,
        opacity: 1.0,
    };
    assert_eq!(everything.flags(), 0b1010_0111);
}

#[test]
fn a_lattice_is_flags_then_offsets_then_shades() {
    let mut lattice = LatticeWriter::<6>::new();
    assert_eq!(lattice.wire_words().count(), 0, "no grid, no answer");
    assert!(lattice.begin(3, 2));
    for row in 0..2 {
        for col in 0..3 {
            lattice.set_offset(col, row, [col as f32, row as f32 * 10.0]);
        }
    }
    let words: Vec<u32> = lattice.wire_words().collect();
    assert_eq!(words.len(), 1 + 6 * 2);
    assert_eq!(words[0], WINDOW_LATTICE_SMOOTH);
    // Row-major: column 2 of row 1 is the sixth point.
    assert_eq!(words[1 + 5 * 2], 2.0f32.to_bits());
    assert_eq!(words[1 + 5 * 2 + 1], 10.0f32.to_bits());

    lattice.set_smooth(false);
    lattice.set_shade(1, 1, 0.5);
    let words: Vec<u32> = lattice.wire_words().collect();
    assert_eq!(words.len(), 1 + 6 * 3);
    assert_eq!(words[0], WINDOW_LATTICE_SHADE);
    assert_eq!(words[1 + 6 * 2 + 4], 0.5f32.to_bits());
    assert_eq!(lattice.shade(1, 1), Some(0.5));
    assert_eq!(lattice.offset(2, 1), Some([2.0, 10.0]));

    assert!(lattice.begin(2, 2), "a new grid starts flat and unshaded");
    let words: Vec<u32> = lattice.wire_words().collect();
    assert_eq!(words[0], WINDOW_LATTICE_SMOOTH);
    assert!(words[1..].iter().all(|word| *word == 0));
}

#[test]
fn the_lattice_words_are_the_writer_s_own_first_bytes() {
    // The host reads the writer in place, so what `wire_words` tells a test
    // has to be what lies in memory.
    let mut lattice = LatticeWriter::<9>::new();
    assert!(lattice.begin(2, 3));
    for (index, row) in (0..3).enumerate() {
        lattice.set_offset(1, row, [index as f32 + 0.5, -3.0]);
        lattice.set_shade(0, row, index as f32 * 0.25);
    }
    let words: Vec<u32> = lattice.wire_words().collect();
    let start = (&raw const lattice).cast::<u32>();
    // SAFETY: the words are the `repr(C)` writer's own initialised fields,
    // whose alignment is that of a `u32`.
    let in_memory = unsafe { core::slice::from_raw_parts(start, words.len()) };
    assert_eq!(in_memory, words);
}

#[test]
fn a_lattice_keeps_every_number_within_the_host_s_bounds() {
    let mut lattice = LatticeWriter::<4>::new();
    assert!(!lattice.begin(3, 2), "more points than fit");
    assert!(!lattice.begin(1, 2));
    assert!(!lattice.begin(18, 2));
    assert_eq!(lattice.offset(0, 0), None);
    assert!(lattice.begin(2, 2));
    lattice.set_offset(0, 0, [f32::INFINITY, f32::NAN]);
    lattice.set_shade(0, 0, -9.0);
    lattice.set_shade(1, 0, f32::NAN);
    lattice.set_offset(2, 0, [1.0; 2]);
    lattice.set_shade(0, 2, 1.0);
    assert_eq!(
        lattice.offset(0, 0),
        Some([MAX_WINDOW_LATTICE_DISPLACEMENT, 0.0])
    );
    assert_eq!(lattice.shade(0, 0), Some(-1.0));
    assert_eq!(lattice.shade(1, 0), Some(0.0));
    assert_eq!(
        lattice.offset(0, 1),
        Some([0.0; 2]),
        "ignored outside the grid"
    );
}

#[test]
fn adding_to_every_point_is_setting_each() {
    let bent = |col: u32, row: u32| {
        let offset = [col as f32 * 1.5, row as f32 * -2.5 - 1.0];
        (offset, if col == row { 0.25 } else { 0.0 })
    };
    let mut one_by_one = LatticeWriter::<12>::new();
    let mut at_once = LatticeWriter::<12>::new();
    assert!(one_by_one.begin(4, 3) && at_once.begin(4, 3));
    for (row, col) in (0..3).flat_map(|row| (0..4).map(move |col| (row, col))) {
        let (offset, shade) = bent(col, row);
        one_by_one.set_offset(col, row, offset.map(|along| along * 2.0));
        one_by_one.set_shade(col, row, shade * 2.0);
    }
    at_once.add_each(bent);
    at_once.add_each(bent);
    assert!(at_once.wire_words().eq(one_by_one.wire_words()));

    at_once.add_each(|_, _| ([f32::INFINITY, f32::NAN], f32::NEG_INFINITY));
    let limit = MAX_WINDOW_LATTICE_DISPLACEMENT;
    assert_eq!(at_once.offset(3, 2), Some([limit, -12.0]));
    assert_eq!(at_once.shade(0, 0), Some(-0.5));

    assert!(at_once.begin(4, 3));
    at_once.add_each(|_, _| ([0.0; 2], f32::NAN));
    let flags = at_once.wire_words().next();
    assert_eq!(flags, Some(WINDOW_LATTICE_SMOOTH), "no shade was added");
}

#[test]
fn a_data_texture_is_refused_before_the_host_when_it_cannot_be_one() {
    let write = |slot, width, height, count| {
        write_data_texture(slot, width, height, &std::vec![0.0; count])
    };
    assert_eq!(write(4, 1, 1, 4), Err(HostError::OutOfRange));
    assert_eq!(write(0, 0, 1, 0), Err(HostError::InvalidInput));
    assert_eq!(write(0, 2, 1, 4), Err(HostError::InvalidInput));
    assert_eq!(
        write(0, 65, 64, 65 * 64 * 4),
        Err(HostError::BudgetExceeded)
    );
    assert_eq!(
        write(0, u32::MAX, u32::MAX, 4),
        Err(HostError::BudgetExceeded)
    );
    // Nothing is wrong with this one but that no export runs.
    assert_eq!(write(3, 64, 64, 64 * 64 * 4), Err(HostError::WrongPhase));

    assert!(DataTextureWriter::<4>::new(5, 1).is_none());
    assert!(DataTextureWriter::<4>::new(0, 1).is_none());
    let mut texture = DataTextureWriter::<4>::new(2, 2).unwrap();
    assert!(texture.set(1, 1, [1.0; 4]));
    assert!(!texture.set(2, 0, [1.0; 4]));
    assert_eq!(texture.get(1, 1), Some([1.0; 4]));
    assert_eq!(texture.get(0, 2), None);
}

#[test]
fn a_world_cell_is_never_lent_twice() {
    static CELL: WorldCell<Vec<u32>> = WorldCell::new(Vec::new());
    let nested = CELL.with(|values| {
        values.push(1);
        CELL.with(|values| values.push(2))
    });
    assert_eq!(nested, Some(None));
    let broken = std::panic::catch_unwind(|| CELL.with(|_| panic!("on purpose")));
    assert!(broken.is_err());
    assert_eq!(CELL.with(|values| values.len()), Some(1));
}

#[test]
fn between_calls_the_host_offers_nothing() {
    assert_eq!(time_ms(), 0.0);
    assert_eq!(viewport_size(), [0.0; 2]);
    assert_eq!(scale_factor(), 1.0);
    assert_eq!(events().next_event(), None);
    assert_eq!(window_rect(0), Err(HostError::Forbidden));
    assert_eq!(text_asset_len(0), Err(HostError::OutOfRange));
    assert_eq!(material_id(0), None);
    assert_eq!(material_id(usize::MAX), None);
    assert_eq!(asset_id(0), None);
    assert_eq!(asset_id(usize::MAX), None);
    assert_eq!(emit_group(DecorationLayer::Background, [0.0; 3], 1.0), None);
    let voice = SynthVoice {
        waveform: SynthWaveform::Sine,
        frequency_hz: 440.0,
        duration_ms: 10.0,
        gain: 0.1,
        attack_ms: 1.0,
        decay_ms: 1.0,
        brightness: 0.0,
        pan: 0.0,
    };
    assert_eq!(play_synth(&voice), SynthAnswer::NotStepping);
}

#[test]
fn raw_enums_have_the_sandbox_s_numbers() {
    for raw in 0..8 {
        assert_eq!(WindowLatticeMode::from_u32(raw).unwrap() as u32, raw);
    }
    assert_eq!(WindowLatticeMode::from_u32(8), None);
    for raw in 0..5 {
        assert_eq!(SynthWaveform::from_i32(raw).unwrap() as i32, raw);
    }
    assert_eq!(SynthWaveform::from_i32(5), None);
    for raw in 0..3 {
        assert_eq!(DecorationLayer::from_i32(raw).unwrap() as i32, raw);
    }
    assert_eq!(DecorationLayer::from_i32(3), None);
    for code in -4..=1 {
        assert_eq!(SynthAnswer::from_code(code) as i32, code);
    }
}

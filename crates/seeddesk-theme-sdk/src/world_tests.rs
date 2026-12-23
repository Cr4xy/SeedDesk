//! A small world run through its exports by the mock host.

use std::string::ToString;
use std::vec::Vec;

use crate::mock::{MockHost, MockMaterial, Shape};
use crate::*;

/// Rings spread from every press, chime once, and die away.
mod ripples {
    use crate::*;

    #[derive(Clone, Copy)]
    struct Ring {
        center: [f32; 2],
        age_ms: f32,
    }

    struct World {
        rings: [Option<Ring>; 4],
        field: DataTextureWriter<16>,
    }

    static WORLD: WorldCell<World> = WorldCell::new(World {
        rings: [None; 4],
        field: match DataTextureWriter::new(4, 4) {
            Some(field) => field,
            None => panic!("the field fits its capacity"),
        },
    });
    static LATTICE: LatticeSlot = LatticeSlot::new();

    const LIFE_MS: f32 = 500.0;

    fn step() {
        WORLD.with(|world| {
            for ring in &mut world.rings {
                *ring = ring
                    .map(|ring| Ring {
                        age_ms: ring.age_ms + dt_ms(),
                        ..ring
                    })
                    .filter(|ring| ring.age_ms < LIFE_MS);
            }
            for event in events() {
                let WorldEvent::PointerButton {
                    pressed: true, pos, ..
                } = event
                else {
                    continue;
                };
                if let Some(free) = world.rings.iter_mut().find(|ring| ring.is_none()) {
                    *free = Some(Ring {
                        center: pos,
                        age_ms: 0.0,
                    });
                }
                play_synth(&SynthVoice {
                    waveform: SynthWaveform::DampedHarmonic,
                    frequency_hz: 660.0,
                    duration_ms: 90_000.0,
                    gain: 0.2,
                    attack_ms: 2.0,
                    decay_ms: 120.0,
                    brightness: 0.4,
                    pan: 0.0,
                });
            }
            let ringing = world.rings.iter().flatten().count();
            world.field.fill([ringing as f32, 0.0, 0.0, 1.0]);
            let _ = world.field.write(1);
            if ringing > 0 {
                set_next_wake_ms(0);
            }
        });
    }

    fn render(output_id: u32) {
        WORLD.with(|world| {
            let [left, top] = viewport_origin();
            for ring in world.rings.iter().flatten() {
                let [x, y] = [ring.center[0] - left, ring.center[1] - top];
                let reach = 4.0 + ring.age_ms * 0.1;
                let mut path = VectorPathBuilder::<5>::new();
                path.move_to([x - reach, y])
                    .quad_to([x, y - reach * 2.0], [x + reach, y])
                    .quad_to([x, y + reach * 2.0], [x - reach, y])
                    .close();
                let stroke = Stroke::new(rgba_u32(20, 40, 60, 255), 2.0).rounded();
                let _ = path.emit(DecorationLayer::Background, &PathStyle::stroked(stroke));
            }
        });
        if output_id == 0 {
            let _ = emit_background_text("still water", [8.0, 8.0], 12.0, 0x1428_3CFF);
        }
    }

    fn bend(request: &WindowLatticeRequest) -> LatticeAnswer {
        if request.mode != WindowLatticeMode::Drag {
            return LatticeAnswer::FLAT;
        }
        LATTICE.answer(request, |lattice| {
            for col in 0..request.cols {
                lattice.set_offset(col, request.rows - 1, [-20.0 * request.progress, 0.0]);
                lattice.set_shade(col, request.rows - 1, -0.5);
            }
        })
    }

    crate::export_world!(step: step, render: render, bend: bend);
}

/// One test runs the world from rest to rest, as its state is the module's.
#[test]
fn a_world_steps_draws_sounds_bends_and_falls_asleep() {
    let mut host = MockHost::new();
    host.viewport_origin = [1920.0, 0.0];
    let press = WorldEvent::PointerButton {
        button: 0x110,
        pressed: true,
        pos: [2020.0, 50.0],
        timestamp_ms: 1.0,
    };
    let moved = WorldEvent::PointerMoved {
        pos: [2020.0, 50.0],
        vel: [0.0; 2],
        timestamp_ms: 0.5,
    };

    let step = host.step(&[moved, press], || ripples::world_step());
    assert_eq!(step.voices.len(), 1);
    assert_eq!(step.voices[0].duration_ms, *SYNTH_DURATION_MS.end());
    assert_eq!(step.next_wake_ms, Some(0));
    let field = step.data_textures[1].as_ref().unwrap();
    assert_eq!((field.width, field.height, field.texels.len()), (4, 4, 16));
    assert_eq!(field.texels[15], [1.0, 0.0, 0.0, 1.0]);

    let frame = host.render(|| ripples::world_render_output(0));
    assert_eq!(frame.drawn.len(), 2);
    let Shape::Path {
        commands, flags, ..
    } = &frame.drawn[0].what
    else {
        panic!("the ring is a path: {:?}", frame.drawn[0]);
    };
    assert_eq!(commands.len(), 4);
    assert_eq!(commands[0], PathCommand::MoveTo([96.0, 50.0]));
    assert_eq!(*flags, 0b0101_0010);
    let Shape::Text { text, rgba, .. } = &frame.drawn[1].what else {
        panic!("the words are text: {:?}", frame.drawn[1]);
    };
    assert_eq!((text.as_str(), *rgba), ("still water", 0x1428_3CFF));
    let again = host.render(|| ripples::world_render_output(0));
    assert_eq!(again, frame, "drawing changes nothing");
    let other = host.render(|| ripples::world_render_output(1));
    assert_eq!(other.drawn.len(), 1);

    host.dt_ms = 600.0;
    let step = host.step(&[], || ripples::world_step());
    assert_eq!(step.next_wake_ms, None);
    assert!(step.voices.is_empty());

    let request = WindowLatticeRequest {
        window_id_hash: 9,
        mode: WindowLatticeMode::Drag,
        progress: 0.5,
        width: 800.0,
        height: 600.0,
        cols: 5,
        rows: 4,
    };
    let bent = host.bend(&request, ripples::eval_window_lattice).unwrap();
    assert!(bent.smooth);
    assert_eq!(bent.offsets.len(), 20);
    assert_eq!(bent.offsets[14], [0.0, 0.0]);
    assert_eq!(bent.offsets[15], [-10.0, 0.0]);
    assert_eq!(bent.shade[19], -0.5);
    let opening = WindowLatticeRequest {
        mode: WindowLatticeMode::Open,
        ..request
    };
    assert_eq!(host.bend(&opening, ripples::eval_window_lattice), None);
    let too_fine = WindowLatticeRequest {
        cols: 18,
        ..request
    };
    assert_eq!(host.bend(&too_fine, ripples::eval_window_lattice), None);
}

/// Leans every control point toward where the transition leads.
extern "C" fn leaning(
    name: u32,
    mode: u32,
    progress: f32,
    width: f32,
    height: f32,
    cols: u32,
    rows: u32,
) -> i32 {
    static LATTICE: LatticeSlot = LatticeSlot::new();
    let request =
        WindowLatticeRequest::from_wire(name, mode, progress, width, height, cols, rows).unwrap();
    assert_eq!(request.window_id(), u64::from(name));
    let Some(target) = lattice_target() else {
        return LatticeAnswer::FLAT.into_raw();
    };
    let answer = LATTICE.answer(&request, |lattice| {
        lattice.add_each(|_, _| (target.map(|along| along * progress), 0.0));
    });
    answer.into_raw()
}

#[test]
fn a_transition_leads_where_the_host_says_and_only_while_it_bends() {
    let mut host = MockHost::new();
    let request = WindowLatticeRequest {
        window_id_hash: u32::MAX,
        mode: WindowLatticeMode::Minimise,
        progress: 0.5,
        width: 800.0,
        height: 600.0,
        cols: 2,
        rows: 2,
    };
    assert_eq!(host.bend(&request, leaning), None);
    host.lattice_target = Some([-200.0, 340.0]);
    let bent = host.bend(&request, leaning).unwrap();
    assert_eq!(bent.offsets, [[-100.0, 170.0]; 4]);
    // The sandbox hands on no place it could not check.
    for beyond in [f32::NAN, MAX_WINDOW_LATTICE_TARGET * 2.0] {
        host.lattice_target = Some([0.0, beyond]);
        assert_eq!(host.bend(&request, leaning), None);
    }
    host.lattice_target = Some([1.0, 2.0]);
    host.step(&[], || assert_eq!(lattice_target(), None));
    host.render(|| assert_eq!(lattice_target(), None));
    assert_eq!(lattice_target(), None);
}

#[test]
fn queries_answer_what_the_host_holds() {
    let mut host = MockHost::new();
    host.time_ms = 1234.5;
    host.dt_ms = 7.0;
    host.frame_seq = 42;
    host.pointer_pos = [3.0, 4.0];
    host.pointer_vel = [f32::NAN, 6.0];
    host.viewport_size = [800.0, 600.0];
    host.viewport_origin = [10.0, 20.0];
    host.scale_factor = 1.5;
    host.accessibility.high_contrast = true;
    let window = AnonymizedWindowRect {
        id: u64::MAX - 1,
        rect: [1.0, 2.0, 300.0, 200.0],
        focused: true,
    };
    host.windows = Some(std::vec![window; 2]);
    host.render(|| {
        assert_eq!((time_ms(), dt_ms(), frame_seq()), (1234.5, 7.0, 42));
        assert_eq!((pointer_pos(), pointer_vel()), ([3.0, 4.0], [0.0, 6.0]));
        assert_eq!(viewport_size(), [800.0, 600.0]);
        assert_eq!(viewport_origin(), [10.0, 20.0]);
        assert_eq!(scale_factor(), 1.5);
        assert!(accessibility().high_contrast && !accessibility().reduce_motion);
        assert!(windows().eq([window; 2]));
        assert_eq!(window_rect(2), Err(HostError::OutOfRange));
    });
    host.accessibility.reduce_motion = true;
    host.windows = None;
    host.step(&[], || {
        assert_eq!(dt_ms(), 0.0);
        assert_eq!(viewport_origin(), [0.0; 2]);
        assert_eq!(windows().count(), 0);
        assert_eq!(window_rect(0), Err(HostError::Forbidden));
    });
}

/// A module finds its materials by where its bundle lists them, in a frame and in a step alike,
/// and draws them by the id it was given; past the last there is none.
#[test]
fn materials_are_found_in_the_order_the_bundle_lists_them() {
    let mut host = MockHost::new();
    host.materials = std::vec![
        MockMaterial {
            shader_id: 0x51a1_0001,
            simulation: Some(1),
        },
        MockMaterial {
            shader_id: 0x51a1_0002,
            simulation: None,
        },
    ];
    let mut found = Vec::new();
    let frame = host.render(|| {
        found.extend((0..4).map(material_id));
        let rect = Rect::new(0.0, 0.0, 8.0, 8.0);
        let sim = material_id(0).unwrap();
        let show = material_id(1).unwrap();
        let steps = core::num::NonZeroU64::new(1);
        let layer = DecorationLayer::Background;
        assert!(emit_material_pass(layer, sim, rect, [0.0; 4], steps).is_some());
        assert!(emit_material_pass(layer, show, rect, [0.5; 4], None).is_some());
        assert!(emit_material_pass(layer, show, rect, [0.5; 4], steps).is_none());
    });
    assert_eq!(found, [Some(0x51a1_0001), Some(0x51a1_0002), None, None]);
    assert_eq!(frame.drawn.len(), 2);
    host.step(&[], || {
        assert_eq!(material_id(1), Some(0x51a1_0002));
        assert_eq!(material_id(usize::MAX), None);
    });
    // Without a host, as on a build for the host machine, nothing is found.
    assert_eq!(material_id(0), None);
    let mut bare = MockHost::new();
    bare.render(|| assert_eq!(material_id(0), None, "a bundle with none lists none"));
}

/// A module finds its assets by where its bundle lists them, in a frame and in a step alike,
/// and draws images by the id it was given; past the last there is none.
#[test]
fn assets_are_found_in_the_order_the_bundle_lists_them() {
    let mut host = MockHost::new();
    host.images = std::vec![0x5eba_0001, 0x5eba_0002];
    let mut found = Vec::new();
    let frame = host.render(|| {
        found.extend((0..4).map(asset_id));
        let rect = Rect::new(0.0, 0.0, 16.0, 16.0);
        let first = asset_id(0).unwrap();
        let second = asset_id(1).unwrap();
        let layer = DecorationLayer::AmbientForeground;
        assert!(emit_image(layer, first, rect, [1.0; 4]).is_some());
        assert!(emit_image(layer, second, rect, [0.5; 4]).is_some());
        assert!(emit_image(layer, 0x5eba_9999, rect, [1.0; 4]).is_none());
    });
    assert_eq!(found, [Some(0x5eba_0001), Some(0x5eba_0002), None, None]);
    assert_eq!(frame.drawn.len(), 2);
    host.step(&[], || {
        assert_eq!(asset_id(1), Some(0x5eba_0002));
        assert_eq!(asset_id(usize::MAX), None);
    });
    assert_eq!(asset_id(0), None);
    let mut bare = MockHost::new();
    bare.render(|| assert_eq!(asset_id(0), None, "a bundle with none lists none"));
}

#[test]
fn every_event_reaches_the_step_in_order() {
    let sent = crate::tests::some_of_each_event();
    let mut received = Vec::new();
    let mut host = MockHost::new();
    host.step(&sent, || received.extend(events()));
    assert_eq!(received, sent);
    host.render(|| assert_eq!(event_count(), 0));
}

#[test]
fn emitters_pass_every_argument_in_its_place() {
    let mut host = MockHost::new();
    host.images = std::vec![5];
    host.materials = std::vec![MockMaterial {
        shader_id: 6,
        simulation: Some(7),
    }];
    let color = [0.1, 0.2, 0.3, 0.4];
    let rect = Rect::new(1.0, 2.0, 3.0, 4.0);
    let uniforms = [1.0, 2.0, 3.0, 4.0];
    let layer = DecorationLayer::WindowChromeDecoration;
    let mut group = None;
    let frame = host.render(|| {
        group = emit_group(layer, [1.0, 2.0, 3.0], 0.5);
        let group = group.unwrap();
        assert!(emit_sdf_box(group, rect, 1.5, color).is_some());
        assert!(emit_image(layer, 5, rect, color).is_some());
        assert!(emit_image(layer, 4, rect, color).is_none());
        let simulation = core::num::NonZeroU64::new(7);
        assert!(emit_material_pass(layer, 6, rect, uniforms, simulation).is_some());
        let foreign = core::num::NonZeroU64::new(8);
        assert!(emit_material_pass(layer, 6, rect, uniforms, foreign).is_none());
        assert!(emit_mesh3d_quad(layer, rect, 5.0, [0.6, 0.7], color).is_some());
        assert!(emit_rect(layer, Rect::new(0.0, 0.0, -1.0, 1.0), color).is_none());
        assert!(emit_rect(layer, Rect::new(f32::NAN, 0.0, 1.0, 1.0), color).is_none());
    });
    let shapes: Vec<_> = frame.drawn.iter().map(|drawn| drawn.what.clone()).collect();
    let expected = [
        Shape::Group {
            translation: [1.0, 2.0, 3.0],
            opacity: 0.5,
        },
        Shape::SdfBox {
            rect,
            corner_radius: 1.5,
            color,
        },
        Shape::Image {
            resource_id: 5,
            rect,
            tint: color,
        },
        Shape::MaterialPass {
            shader_id: 6,
            rect,
            uniforms,
            simulation: Some(7),
        },
        Shape::Quad {
            rect,
            z: 5.0,
            tilt: [0.6, 0.7],
            color,
        },
    ];
    assert_eq!(shapes, expected);
    let parent = group.map(|group: Group| group.node().get());
    assert_eq!(frame.drawn[1].parent, parent);
    assert!(frame.drawn.iter().all(|drawn| drawn.layer == layer));
}

/// A square and its two triangles, all in one colour.
fn sheet(color: u32) -> ([Mesh3dVertex; 4], [u16; 6]) {
    let corners = [[-5.0, -5.0], [5.0, -5.0], [5.0, 5.0], [-5.0, 5.0]];
    let vertices = corners.map(|[x, y]| Mesh3dVertex {
        pos: [x, y, 0.0],
        normal: [0.0, 0.0, 1.0],
        uv: [0.0, 1.0],
        color,
    });
    (vertices, [0, 1, 2, 0, 2, 3])
}

fn sheet_desc() -> Mesh3dDesc {
    let pose = MeshPose {
        center: [50.0, 40.0, 0.0],
        rotation: [0.1, 0.2, 0.3],
    };
    Mesh3dDesc::new(Rect::new(40.0, 30.0, 20.0, 20.0), pose)
}

#[test]
fn a_mesh_reaches_the_host_whole() {
    let lights = [
        Mesh3dLight::directional([0.0, 0.5, -1.0], 0xFFEE_DDFF, 1.5),
        Mesh3dLight::point([10.0, 20.0, 30.0], 0x1020_30FF, 0.5, 200.0),
    ];
    let desc = sheet_desc()
        .with_material(0.2, 7.0)
        .with_opacity(0.5)
        .double_sided();
    let (vertices, indices) = sheet(0xAABB_CCFF);
    let mut host = MockHost::new();
    let frame = host.render(|| {
        let group = emit_group(DecorationLayer::Background, [1.0; 3], 1.0).unwrap();
        let node = emit_mesh3d_buffers(group, &desc, &vertices, &indices, &lights);
        assert!(matches!(node, Ok(Some(_))), "{node:?}");
        // An unlit mesh passes no lights at all.
        let node = emit_mesh3d_buffers(group, &desc, &vertices, &indices, &[]);
        assert!(matches!(node, Ok(Some(_))), "{node:?}");
    });
    let [group, mesh, _] = &frame.drawn[..] else {
        panic!("{:?}", frame.drawn);
    };
    assert_eq!(mesh.parent, Some(group.node));
    let expected = Shape::Mesh {
        desc: Mesh3dDesc {
            metallic: 1.0,
            ..desc
        },
        vertices: vertices.to_vec(),
        indices: indices.to_vec(),
        lights: lights.to_vec(),
    };
    assert_eq!(mesh.what, expected);
}

#[test]
fn a_mesh_is_refused_as_the_sandbox_refuses_it() {
    /// A mesh of two triangles, to be broken in one place.
    struct Sheet {
        desc: Mesh3dDesc,
        corners: [Mesh3dVertex; 4],
        indices: Vec<u16>,
        light: Mesh3dLight,
    }
    const BACKGROUND: DecorationLayer = DecorationLayer::Background;
    let (vertices, indices) = sheet(1);
    let light = Mesh3dLight::directional([0.0, 0.0, -1.0], 1, 1.0);
    let draw = |change: fn(&mut Sheet)| {
        let mut sheet = Sheet {
            desc: sheet_desc(),
            corners: vertices,
            indices: indices.to_vec(),
            light,
        };
        change(&mut sheet);
        emit_mesh3d_buffers(
            BACKGROUND,
            &sheet.desc,
            &sheet.corners,
            &sheet.indices,
            &[sheet.light],
        )
    };
    let mut host = MockHost::new();
    host.allowed_layers = std::vec![BACKGROUND];
    let frame = host.render(|| {
        let invalid = Err(HostError::InvalidInput);
        assert_eq!(draw(|s| s.indices.truncate(5)), invalid);
        assert_eq!(draw(|s| s.indices.clear()), invalid);
        assert_eq!(draw(|s| s.indices[4] = 4), invalid);
        assert_eq!(draw(|s| s.corners[3].color = 2), invalid);
        assert_eq!(draw(|s| s.corners[1].pos[2] = 1.1e6), invalid);
        assert_eq!(draw(|s| s.corners[1].normal = [0.0; 3]), invalid);
        assert_eq!(draw(|s| s.corners[1].uv[0] = f32::NAN), invalid);
        assert_eq!(draw(|s| s.desc.bounds.width = 0.0), invalid);
        assert_eq!(draw(|s| s.desc.pose.rotation[1] = f32::INFINITY), invalid);
        assert_eq!(draw(|s| s.desc.opacity = f32::NAN), invalid);
        assert_eq!(draw(|s| s.desc.flags = 2), invalid);
        assert_eq!(draw(|s| s.light.kind = 2), invalid);
        assert_eq!(draw(|s| s.light.vector = [0.0; 3]), invalid);
        assert_eq!(draw(|s| s.light.intensity = -1.0), invalid);
        assert_eq!(draw(|s| s.light.radius = f32::NAN), invalid);
        let above = DecorationLayer::AmbientForeground;
        let drawn = emit_mesh3d_buffers(above, &sheet_desc(), &vertices, &indices, &[]);
        assert_eq!(drawn, Err(HostError::Forbidden));
        // The layer is looked at before the limits.
        let drawn = emit_mesh3d_buffers(above, &sheet_desc(), &vertices, &indices, &[light; 5]);
        assert_eq!(drawn, Err(HostError::Forbidden));
        let drawn =
            emit_mesh3d_buffers(BACKGROUND, &sheet_desc(), &vertices, &indices, &[light; 5]);
        assert_eq!(drawn, Err(HostError::BudgetExceeded));
    });
    assert!(frame.drawn.is_empty());
    host.step(&[], || {
        let drawn = emit_mesh3d_buffers(BACKGROUND, &sheet_desc(), &vertices, &indices, &[]);
        assert_eq!(drawn, Err(HostError::WrongPhase));
    });
    assert_eq!(
        emit_mesh3d_buffers(BACKGROUND, &sheet_desc(), &vertices, &indices, &[light; 5]),
        Err(HostError::WrongPhase)
    );
}

#[test]
fn a_frame_s_meshes_share_their_limits() {
    let (corners, _) = sheet(1);
    let vertices: Vec<_> = corners.into_iter().cycle().take(2049).collect();
    let indices = std::vec![0u16; 6147];
    let draw = |vertex_count: usize, index_count: usize| {
        emit_mesh3d_buffers(
            DecorationLayer::Background,
            &sheet_desc(),
            &vertices[..vertex_count],
            &indices[..index_count],
            &[],
        )
    };
    let full = Err(HostError::BudgetExceeded);
    MockHost::new().render(|| {
        assert_eq!(draw(2049, 3), full);
        assert_eq!(draw(4, 6147), full);
        assert!(draw(2048, 3).is_ok());
        assert!(draw(2047, 3).is_ok());
        assert_eq!(draw(2, 3), full);
        assert!(draw(1, 3).is_ok());
    });
    MockHost::new().render(|| {
        assert!(draw(1, 6144).is_ok());
        assert!(draw(1, 6144).is_ok());
        assert_eq!(draw(1, 3), full);
    });
    let colored = |colors: u32| {
        let vertices: Vec<_> = (0..colors)
            .map(|color| Mesh3dVertex {
                color,
                ..corners[0]
            })
            .collect();
        let indices: Vec<u16> = (0..colors as u16).flat_map(|index| [index; 3]).collect();
        let layer = DecorationLayer::Background;
        emit_mesh3d_buffers(layer, &sheet_desc(), &vertices, &indices, &[])
    };
    MockHost::new().render(|| {
        assert!(colored(MAX_SANDBOX_MESH3D_COLORS as u32).is_ok());
        assert_eq!(colored(MAX_SANDBOX_MESH3D_COLORS as u32 + 1), full);
    });
}

#[test]
fn a_step_draws_nothing_and_a_frame_plays_nothing() {
    let mut host = MockHost::new();
    host.step(&[], || {
        let rect = Rect::new(0.0, 0.0, 1.0, 1.0);
        assert_eq!(emit_rect(DecorationLayer::Background, rect, [1.0; 4]), None);
        let mut path = VectorPathBuilder::<2>::new();
        path.move_to([0.0; 2]).line_to([1.0; 2]);
        let drawn = path.emit(DecorationLayer::Background, &PathStyle::filled(1));
        assert_eq!(drawn, Err(HostError::WrongPhase));
        let written = emit_background_text("no", [0.0; 2], 12.0, 1);
        assert_eq!(written, Err(HostError::WrongPhase));
    });
    let frame = host.render(|| set_next_wake_ms(5));
    assert!(frame.drawn.is_empty());
}

#[test]
fn waking_is_capped_and_can_be_taken_back() {
    let mut host = MockHost::new();
    let wake = |host: &mut MockHost, ask: fn()| host.step(&[], ask).next_wake_ms;
    assert_eq!(wake(&mut host, || set_next_wake_ms(16)), Some(16));
    // `u32::MAX` would mean idle; a long wait is still a wait.
    let longest = wake(&mut host, || set_next_wake_ms(u32::MAX));
    assert_eq!(longest, Some(MAX_NEXT_WAKE_MS));
    let taken_back = wake(&mut host, || {
        set_next_wake_ms(16);
        set_idle();
    });
    assert_eq!(taken_back, None);
}

#[test]
fn frame_budgets_are_the_sandbox_s() {
    let mut host = MockHost::new();
    let frame = host.render(|| {
        let mut path = VectorPathBuilder::<16>::new();
        path.move_to([0.0; 2]);
        while path.remaining() > 0 {
            path.line_to([1.0; 2]);
        }
        for _ in 0..MAX_SANDBOX_VECTOR_PATHS_PER_FRAME {
            let drawn = path.emit(DecorationLayer::Background, &PathStyle::filled(1));
            assert_eq!(drawn, Ok(()));
        }
        let one_more = path.emit(DecorationLayer::Background, &PathStyle::filled(1));
        assert_eq!(one_more, Err(HostError::BudgetExceeded));
        let rect = Rect::new(0.0, 0.0, 1.0, 1.0);
        while emit_rect(DecorationLayer::Background, rect, [1.0; 4]).is_some() {}
    });
    assert_eq!(frame.drawn.len(), MAX_SANDBOX_NODES);
    let voices = host.step(&[], || {
        let voice = SynthVoice {
            waveform: SynthWaveform::Saw,
            frequency_hz: 1.0,
            duration_ms: 10.0,
            gain: 9.0,
            attack_ms: 50.0,
            decay_ms: 5.0,
            brightness: 2.0,
            pan: -2.0,
        };
        for _ in 0..MAX_SYNTH_VOICES_PER_STEP {
            assert_eq!(play_synth(&voice), SynthAnswer::Playing);
        }
        assert_eq!(play_synth(&voice), SynthAnswer::StepFull);
        let broken = SynthVoice {
            pan: f32::NAN,
            ..voice
        };
        assert_eq!(play_synth(&broken), SynthAnswer::Invalid);
    });
    let voice = voices.voices[0];
    assert_eq!(
        (voice.frequency_hz, voice.gain, voice.attack_ms),
        (20.0, 0.5, 10.0)
    );
    assert_eq!((voice.brightness, voice.pan), (1.0, -1.0));
}

#[test]
fn text_is_measured_checked_and_read_in_pieces() {
    let mut host = MockHost::new();
    let long = "seaweed ".repeat(1200);
    host.text_assets = std::vec!["short".to_string(), long.clone()];
    host.render(|| {
        assert_eq!(measure_background_text("four", 20.0), Ok([40.0, 25.0]));
        let invalid = Err(HostError::InvalidInput);
        assert_eq!(measure_background_text("four", f32::NAN), invalid);
        assert_eq!(measure_background_text("a\u{202E}b", 20.0), invalid);
        assert_eq!(
            emit_background_text("", [0.0; 2], 20.0, 1),
            Err(HostError::InvalidInput)
        );

        let mut buffer = [0; 16];
        assert_eq!(read_whole_text_asset(0, &mut buffer), Ok("short"));
        assert_eq!(read_text_asset(0, 5, &mut buffer), Ok(0));
        assert_eq!(
            read_text_asset(0, 6, &mut buffer),
            Err(HostError::OutOfRange)
        );
        assert_eq!(
            read_whole_text_asset(1, &mut buffer),
            Err(HostError::BudgetExceeded)
        );
        let mut buffer = std::vec![0; long.len()];
        assert_eq!(
            read_text_asset(1, 0, &mut buffer),
            Ok(MAX_TEXT_ASSET_READ_BYTES)
        );
        assert_eq!(read_whole_text_asset(1, &mut buffer), Ok(long.as_str()));
    });
}

#[test]
fn a_panicking_export_leaves_the_thread_free_for_the_next_host() {
    let panicked = std::panic::catch_unwind(|| {
        MockHost::new().step(&[], || panic!("on purpose"));
    });
    assert!(panicked.is_err());
    assert_eq!(MockHost::new().step(&[], || ()).next_wake_ms, None);
}

#[test]
fn numbers_the_wrappers_never_pass_are_refused_as_by_the_sandbox() {
    let mut host = MockHost::new();
    // What -1 would look like to a host that forgot the sign.
    host.images = std::vec![u64::MAX];
    host.materials = std::vec![
        MockMaterial {
            shader_id: 6,
            simulation: Some(u64::MAX),
        },
        MockMaterial {
            shader_id: u64::MAX,
            simulation: None,
        },
    ];
    let frame = host.render(|| {
        // SAFETY: neither call takes a pointer.
        unsafe {
            let image = ffi::emit_image_asset(0, -1, 0., 0., 1., 1., 1., 1., 1., 1., 0);
            assert_eq!(image, 0);
            for (shader, simulation) in [(-1, 0), (6, -1)] {
                let pass = ffi::emit_material_pass(
                    0, shader, 0., 0., 1., 1., 0., 0., 0., 0., simulation, 0,
                );
                assert_eq!(pass, 0);
            }
        }
        let mut path = VectorPathBuilder::<2>::new();
        path.move_to([0.0; 2]).line_to([9.0; 2]);
        for miter_limit in [0.0, 99.0] {
            let stroke = Stroke {
                miter_limit,
                ..Stroke::new(1, 2.0)
            };
            let drawn = path.emit(DecorationLayer::Background, &PathStyle::stroked(stroke));
            assert_eq!(drawn, Ok(()));
        }
    });
    let limits: Vec<f32> = frame
        .drawn
        .iter()
        .filter_map(|drawn| match drawn.what {
            Shape::Path { miter_limit, .. } => Some(miter_limit),
            _ => None,
        })
        .collect();
    assert_eq!(limits, [1.0, MAX_SANDBOX_MITER_LIMIT]);
}

#[test]
fn a_grid_the_host_never_asks_for_is_never_read() {
    extern "C" fn at_the_start(_: u32, _: u32, _: f32, _: f32, _: f32, _: u32, _: u32) -> i32 {
        // Flags and nothing else: enough for a grid without points.
        crate::mock::with_running(|host| host.take_lattice([0].into_iter())).unwrap_or(-1)
    }
    for (cols, rows) in [(0, 0), (1, 2), (2, 18), (u32::MAX, u32::MAX)] {
        let request = WindowLatticeRequest {
            window_id_hash: 1,
            mode: WindowLatticeMode::Open,
            progress: 0.0,
            width: 1.0,
            height: 1.0,
            cols,
            rows,
        };
        assert_eq!(MockHost::new().bend(&request, at_the_start), None);
    }
}

/// A module finds the output's chrome slots only while it draws, learns each slot's place and
/// its linked controls' world names, and draws into a slot's group on the chrome layer, which
/// its bundle need not allow; a slot it was not handed refuses it.
#[test]
fn a_world_decorates_only_the_chrome_slots_it_is_handed() {
    use crate::mock::MockChromeSlot;
    let mut host = MockHost::new();
    host.allowed_layers = std::vec![DecorationLayer::Background];
    host.chrome_slots = std::vec![
        MockChromeSlot {
            slot_id: 0x1_0009_0000,
            kind: ChromeSlotKind::PanelBarSpare,
            edge_flags: 1,
            bounds: Rect::new(400.0, 2.0, 300.0, 36.0),
            anchor: Rect::new(120.0, 37.0, 280.0, 3.0),
            controls: std::vec![0x42, 0x77],
            active_control: Some(1),
            target_id: 0,
        },
        MockChromeSlot {
            slot_id: 0x2_0009_0055,
            kind: ChromeSlotKind::WindowTitleSpare,
            edge_flags: 0,
            bounds: Rect::new(20.0, 4.0, 120.0, 30.0),
            anchor: Rect::new(10.0, 0.0, 0.0, 0.0),
            controls: Vec::new(),
            active_control: None,
            target_id: 0x55,
        },
    ];
    // Stepping, a world is handed no slot.
    host.step(&[], || assert_eq!(chrome_slot_count(), 0));
    let mut seen = Vec::new();
    let frame = host.render(|| {
        for slot in chrome_slots() {
            seen.push(slot);
            let group = slot.emit_group(0.75).expect("the slot's group");
            assert_eq!(group.layer(), DecorationLayer::WindowChromeDecoration);
            assert!(emit_rect(group, slot.bounds, [1.0, 0.0, 0.0, 1.0]).is_some());
            let mut path = VectorPathBuilder::<4>::new();
            path.move_to([slot.bounds.x, slot.bounds.y])
                .line_to([slot.bounds.x + 10.0, slot.bounds.y])
                .line_to([slot.bounds.x, slot.bounds.y + 10.0])
                .close();
            path.emit_in(group, &PathStyle::filled(rgba_u32(255, 255, 255, 255)))
                .unwrap();
        }
        // The chrome layer outside a slot is the bundle's to allow, and it does not.
        assert!(emit_group(DecorationLayer::WindowChromeDecoration, [0.0; 3], 1.0).is_none());
        assert!(emit_chrome_slot_group(0x3_0000_0000, 1.0).is_none());
    });
    assert_eq!(seen.len(), 2);
    let bar = seen[0];
    assert_eq!(bar.kind, ChromeSlotKind::PanelBarSpare);
    assert_eq!(bar.edge_flags, 1);
    assert_eq!(bar.bounds, Rect::new(400.0, 2.0, 300.0, 36.0));
    assert_eq!(bar.anchor, Rect::new(120.0, 37.0, 280.0, 3.0));
    assert_eq!(bar.control_count, 2);
    assert_eq!(bar.active_control, Some(1));
    let title = seen[1];
    assert_eq!(
        (title.kind, title.target_id),
        (ChromeSlotKind::WindowTitleSpare, 0x55)
    );
    assert_eq!(title.active_control, None);
    let groups: Vec<_> = frame
        .drawn
        .iter()
        .filter_map(|drawn| match drawn.what {
            Shape::ChromeSlotGroup { slot_id, opacity } => Some((drawn.node, slot_id, opacity)),
            _ => None,
        })
        .collect();
    assert_eq!(groups.len(), 2);
    assert_eq!((groups[0].1, groups[0].2), (0x1_0009_0000, 0.75));
    // Each slot's rectangle and path are drawn in its group, on the chrome layer.
    for (node, _, _) in &groups {
        let children: Vec<_> = frame
            .drawn
            .iter()
            .filter(|drawn| drawn.parent == Some(*node))
            .collect();
        assert_eq!(children.len(), 2);
        assert!(children
            .iter()
            .all(|drawn| drawn.layer == DecorationLayer::WindowChromeDecoration));
        assert!(matches!(children[1].what, Shape::Path { .. }));
    }
    // A slot's controls are the names its control events carry.
    let controls = std::cell::RefCell::new(Vec::new());
    host.render(|| {
        let slot = chrome_slot(0).unwrap();
        controls
            .borrow_mut()
            .extend((0..3).map(|at| slot.control(at)));
    });
    assert_eq!(
        controls.into_inner(),
        std::vec![Some(0x42), Some(0x77), None]
    );
    let told = WorldEvent::ControlStateChanged {
        control_id: 0x77,
        value: 0.5,
    };
    assert_eq!(told.id(), 0x77);
}

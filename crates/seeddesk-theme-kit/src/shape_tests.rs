//! Outlines, warps and meshes.

use std::vec::Vec;

use seeddesk_theme_sdk::mock::{MockHost, Shape};
use seeddesk_theme_sdk::{
    DecorationLayer, HostError, LatticeWriter, Mesh3dDesc, Mesh3dLight, Mesh3dVertex, MeshPose,
    PathCommand, PathStyle, Rect, VectorPathBuilder, MAX_WINDOW_LATTICE_DISPLACEMENT,
    SANDBOX_MESH3D_VERTEX_BYTES, WINDOW_LATTICE_SHADE,
};

use crate::geom2d::*;
use crate::lattice_curves::*;
use crate::mesh3d::*;
use crate::tests::EXTREMES;

type Path = VectorPathBuilder<128>;

fn drawn(shape: impl FnOnce(&mut Path) -> Result<(), HostError>) -> Vec<PathCommand> {
    let mut path = Path::new();
    assert_eq!(shape(&mut path), Ok(()));
    path.commands().collect()
}

/// Points along the outline, each curve cut into straight pieces.
fn flattened(commands: &[PathCommand]) -> Vec<[f32; 2]> {
    let mut points: Vec<[f32; 2]> = Vec::new();
    for command in commands {
        match *command {
            PathCommand::MoveTo(to) | PathCommand::LineTo(to) => points.push(to),
            PathCommand::CubicTo(a, b, to) => {
                let from = *points.last().unwrap();
                for step in 1..=16 {
                    let t = step as f32 / 16.0;
                    let s = 1.0 - t;
                    points.push([0, 1].map(|axis| {
                        s * s * s * from[axis]
                            + 3.0 * s * s * t * a[axis]
                            + 3.0 * s * t * t * b[axis]
                            + t * t * t * to[axis]
                    }));
                }
            }
            PathCommand::QuadTo(..) => panic!("the kit draws cubic curves"),
            PathCommand::Close => {}
        }
    }
    points
}

/// The area an outline runs clockwise around on screen.
fn area(points: &[[f32; 2]]) -> f32 {
    let next = points.iter().cycle().skip(1);
    let crossed = points
        .iter()
        .zip(next)
        .map(|(a, b)| a[0] * b[1] - b[0] * a[1]);
    crossed.sum::<f32>() * 0.5
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

#[test]
fn straight_outlines_have_the_area_they_should() {
    let hexagon = drawn(|path| polygon(path, [50.0, 60.0], 10.0, 6, 0.3));
    assert_eq!(hexagon.len(), 7);
    let hexagon = flattened(&hexagon);
    assert!(hexagon
        .iter()
        .all(|p| (distance(*p, [50.0, 60.0]) - 10.0).abs() < 1.0e-4));
    assert!((area(&hexagon) - 259.807).abs() < 0.01);

    let star = flattened(&drawn(|path| star(path, [0.0; 2], [10.0, 4.0], 5, 0.0)));
    assert_eq!(star.len(), 10);
    let reach: Vec<_> = star
        .iter()
        .map(|p| distance(*p, [0.0; 2]).round())
        .collect();
    assert_eq!(reach[..4], [10.0, 4.0, 10.0, 4.0]);
    // Ten triangles between a tip, a notch and the middle.
    let expected = 10.0 * 0.5 * 10.0 * 4.0 * (std::f32::consts::PI / 5.0).sin();
    assert!((area(&star) - expected).abs() < 0.01);

    // A square with its corners cut off half way is the square on its middles.
    let cut = flattened(&drawn(|path| {
        faceted_polygon(path, [0.0; 2], 10.0, 4, 0.5, 0.0)
    }));
    assert!((area(&cut) - 100.0).abs() < 0.01);
}

#[test]
fn round_outlines_follow_the_circle() {
    let circle = flattened(&drawn(|path| ellipse(path, [7.0, 8.0], [100.0, 100.0])));
    for point in &circle {
        assert!(
            (distance(*point, [7.0, 8.0]) - 100.0).abs() < 0.05,
            "{point:?}"
        );
    }
    assert!((area(&circle) / (std::f32::consts::PI * 10_000.0) - 1.0).abs() < 0.003);

    let rect = |radius| {
        flattened(&drawn(|path| {
            rounded_rect(path, [5.0, 5.0], [60.0, 40.0], radius)
        }))
    };
    assert!((area(&rect(0.0)) - 2_400.0).abs() < 0.01);
    let missing = (4.0 - std::f32::consts::PI) * 100.0;
    assert!((area(&rect(10.0)) - (2_400.0 - missing)).abs() < 1.0);
    // A radius too large rounds the short sides fully.
    assert_eq!(rect(20.0), rect(900.0));
    for [x, y] in rect(900.0) {
        assert!((4.999..=65.001).contains(&x) && (4.999..=45.001).contains(&y));
    }
}

#[test]
fn arcs_start_end_and_join_where_they_should() {
    let half = std::f32::consts::PI;
    let commands = drawn(|path| arc(path, [0.0; 2], [10.0, 5.0], 0.0, -half, false));
    assert_eq!(commands.len(), 3, "two quarters");
    let points = flattened(&commands);
    assert!(distance(points[0], [10.0, 0.0]) < 1.0e-4);
    assert!(
        distance(points[16], [0.0, -5.0]) < 1.0e-4,
        "back is up on screen"
    );
    assert!(distance(points[32], [-10.0, 0.0]) < 1.0e-4);

    let slice = drawn(|path| {
        path.move_to([0.0; 2]);
        arc(path, [0.0; 2], [10.0, 10.0], 0.0, half * 0.5, true)?;
        path.close().check()
    });
    assert!(matches!(slice[1], PathCommand::LineTo([10.0, 0.0])));
    let points = flattened(&slice);
    assert_eq!(points[0], [0.0; 2]);
    assert!(points[1..]
        .iter()
        .all(|p| (distance(*p, [0.0; 2]) - 10.0).abs() < 0.005));
    assert!(
        distance(points[17], [0.0, 10.0]) < 1.0e-4,
        "on is down on screen"
    );
    let mut empty = Path::new();
    let joined = arc(&mut empty, [0.0; 2], [1.0; 2], 0.0, 1.0, true);
    assert_eq!(joined, Err(HostError::InvalidInput), "nothing to join");
}

#[test]
fn waves_and_ribbons_follow_the_sine() {
    let line = Wave {
        from: [0.0, 100.0],
        to: [200.0, 100.0],
        amplitude: 12.0,
        cycles: 2.0,
        phase: 0.7,
    };
    let points = flattened(&drawn(|path| wave_line(path, &line, 16)));
    for [x, y] in points {
        let expected = 100.0 + 12.0 * (0.7 + x / 200.0 * 2.0 * std::f32::consts::TAU).sin();
        assert!((y - expected).abs() < 0.05, "{y} is not {expected} at {x}");
    }
    let band = flattened(&drawn(|path| ribbon(path, &line, 6.0, 16)));
    assert!((area(&band) - 1_200.0).abs() < 2.0, "{}", area(&band));
}

#[test]
fn splines_pass_through_their_points() {
    let points = [[0.0, 0.0], [10.0, 5.0], [20.0, -5.0], [40.0, 0.0]];
    for closed in [false, true] {
        let commands = drawn(|path| spline(path, &points, closed));
        let outline = flattened(&commands);
        for (index, point) in points.iter().enumerate() {
            assert_eq!(outline[index * 16], *point);
        }
        // Drawn and sampled curves are the same curve.
        let pieces = if closed { 4 } else { 3 };
        for (index, point) in outline.iter().enumerate() {
            let t = index as f32 / (pieces * 16) as f32;
            let sampled = catmull_rom(&points, closed, t).unwrap();
            assert!(distance(sampled, *point) < 1.0e-3, "{sampled:?} {point:?}");
        }
    }
    assert_eq!(catmull_rom(&[], false, 0.5), None);
    assert_eq!(catmull_rom(&[[1.0, 2.0]], true, 0.5), Some([1.0, 2.0]));
}

#[test]
fn a_shape_that_does_not_fit_leaves_the_path_alone() {
    let mut path = VectorPathBuilder::<8>::new();
    path.move_to([1.0; 2]).line_to([2.0; 2]);
    let before: Vec<_> = path.commands().collect();
    let line = Wave {
        from: [0.0; 2],
        to: [9.0; 2],
        amplitude: 1.0,
        cycles: 1.0,
        phase: 0.0,
    };
    let full = Err(HostError::BudgetExceeded);
    assert_eq!(polygon(&mut path, [0.0; 2], 1.0, 6, 0.0), full);
    assert_eq!(polygon(&mut path, [0.0; 2], 1.0, u32::MAX, 0.0), full);
    assert_eq!(star(&mut path, [0.0; 2], [2.0, 1.0], u32::MAX, 0.0), full);
    assert_eq!(rounded_rect(&mut path, [0.0; 2], [9.0; 2], 1.0), full);
    assert_eq!(wave_line(&mut path, &line, u32::MAX), full);
    assert_eq!(ribbon(&mut path, &line, 1.0, 4), full);
    assert_eq!(spline(&mut path, &[[0.0; 2]; 7], false), full);
    let invalid = Err(HostError::InvalidInput);
    assert_eq!(polygon(&mut path, [0.0; 2], 1.0, 2, 0.0), invalid);
    assert_eq!(ellipse(&mut path, [0.0; 2], [1.0, 0.0]), invalid);
    assert_eq!(spline(&mut path, &[[0.0; 2]; 2], true), invalid);
    let mut small = VectorPathBuilder::<2>::new();
    assert_eq!(ellipse(&mut small, [f32::NAN, 0.0], [1.0; 2]), invalid);
    assert_eq!(ellipse(&mut small, [0.0; 2], [1.0, 0.0]), invalid);
    assert_eq!(ellipse(&mut small, [0.0; 2], [1.0; 2]), full);
    assert!(path.commands().eq(before));
    assert_eq!(polygon(&mut path, [0.0; 2], 1.0, 5, 0.0), Ok(()), "6 fit");
}

#[test]
fn outlines_are_finite_or_refused() {
    let checked = |shape: &dyn Fn(&mut Path) -> Result<(), HostError>| {
        let mut path = Path::new();
        match shape(&mut path) {
            Ok(()) => assert!(path.commands().all(|command| command.is_finite())),
            Err(_) => assert!(path.is_empty()),
        }
    };
    for a in EXTREMES {
        for b in EXTREMES {
            checked(&|path| polygon(path, [a, b], b, 5, a));
            checked(&|path| star(path, [a, 0.0], [a, b], 5, b));
            checked(&|path| faceted_polygon(path, [0.0; 2], a, 5, b, a));
            checked(&|path| rounded_rect(path, [a, b], [b, a], a));
            checked(&|path| arc(path, [0.0; 2], [a, 1.0], b, a, false));
            let line = Wave {
                from: [a, 0.0],
                to: [0.0, b],
                amplitude: b,
                cycles: a,
                phase: b,
            };
            checked(&|path| wave_line(path, &line, 9));
            checked(&|path| ribbon(path, &line, a, 9));
            checked(&|path| spline(path, &[[a, b], [b, a], [0.0; 2]], true));
            let sampled = catmull_rom(&[[a, b], [b, a], [0.0; 2]], false, a).unwrap();
            assert!(sampled.iter().all(|along| along.is_finite()));
        }
    }
}

#[test]
fn the_host_accepts_what_the_kit_draws() {
    let frame = MockHost::new().render(|| {
        let mut path = VectorPathBuilder::<32>::new();
        ellipse(&mut path, [100.0; 2], [80.0; 2]).unwrap();
        star(&mut path, [100.0; 2], [40.0, 20.0], 5, 0.0).unwrap();
        let style = PathStyle {
            even_odd: true,
            ..PathStyle::filled(0x2040_60FF)
        };
        path.emit(DecorationLayer::Background, &style).unwrap();
    });
    let Shape::Path { commands, .. } = &frame.drawn[0].what else {
        panic!("a path was drawn");
    };
    assert_eq!(commands.len(), 6 + 11);
}

fn bent(warp: impl Fn(f32, f32) -> Bend) -> LatticeWriter {
    let mut lattice = LatticeWriter::new();
    assert!(lattice.begin(9, 5));
    bend(&mut lattice, warp);
    lattice
}

const SIZE: [f32; 2] = [800.0, 400.0];

fn near(a: Option<[f32; 2]>, b: [f32; 2]) -> bool {
    distance(a.unwrap(), b) < 0.01
}

#[test]
fn warps_that_do_nothing_leave_the_window_flat() {
    let flat = [
        bent(wave(Axis::Across, 0.0, 2.0, 1.0)),
        bent(shear(Axis::Down, 0.0)),
        bent(pinch(SIZE, [0.5, 0.5], 0.4, 0.0)),
        bent(sag(0.0)),
        bent(drag_lag([0.0; 2], [0.5; 2], 2.0)),
        bent(fold(Axis::Across, SIZE, 0.5, 0.0)),
        bent(curl(Axis::Down, SIZE, 40.0, 0.0)),
        bent(tilt(SIZE, [0.0; 2], 900.0)),
    ];
    for (which, lattice) in flat.iter().enumerate() {
        let words: Vec<u32> = lattice.wire_words().collect();
        assert_eq!(
            words[0] & WINDOW_LATTICE_SHADE,
            0,
            "warp {which} is unshaded"
        );
        let numbers = words[1..].iter().map(|word| f32::from_bits(*word));
        assert!(
            numbers.into_iter().all(|n| n.abs() < 1.0e-3),
            "warp {which}"
        );
    }
}

#[test]
fn every_grid_reaches_from_edge_to_edge() {
    for cols in 2..=17 {
        for rows in 2..=17 {
            let mut lattice = LatticeWriter::<289>::new();
            assert!(lattice.begin(cols, rows));
            bend(&mut lattice, |u, v| Bend::shifted([u, v]));
            assert_eq!(lattice.offset(0, 0), Some([0.0, 0.0]));
            assert_eq!(lattice.offset(cols - 1, rows - 1), Some([1.0, 1.0]));
        }
    }
    bend(&mut LatticeWriter::<4>::new(), |_, _| {
        panic!("there is no grid")
    });
}

#[test]
fn warps_move_the_places_they_should() {
    let hanging = bent(sag(30.0));
    assert!(near(hanging.offset(4, 4), [0.0, 30.0]));
    assert!(near(hanging.offset(0, 4), [0.0; 2]));
    assert!(near(hanging.offset(4, 0), [0.0; 2]));

    let leaning = bent(shear(Axis::Down, 20.0));
    assert!(near(leaning.offset(3, 0), [-20.0, 0.0]));
    assert!(near(leaning.offset(3, 4), [20.0, 0.0]));

    let rippling = bent(wave(Axis::Across, 8.0, 1.0, 0.0));
    assert!(near(rippling.offset(2, 1), [0.0, 8.0]));
    assert!(near(rippling.offset(6, 3), [0.0, -8.0]));

    let trailing = bent(drag_lag([-40.0, 10.0], [0.0, 0.0], 1.0));
    assert!(near(trailing.offset(0, 0), [0.0; 2]));
    assert!(near(trailing.offset(8, 4), [-40.0, 10.0]));

    let stiff = bent(drag_lag([-40.0, 0.0], [0.0, 0.0], 3.0));
    assert!(near(stiff.offset(8, 4), [-40.0, 0.0]));
    let middle = |lattice: &LatticeWriter| lattice.offset(4, 2).unwrap()[0];
    assert!(
        middle(&stiff) > middle(&trailing) * 0.6,
        "held near the grip"
    );

    let folded = bent(fold(Axis::Across, SIZE, 0.5, 1.0));
    assert!(near(folded.offset(4, 0), [0.0; 2]));
    assert!(
        near(folded.offset(8, 2), [-800.0, 0.0]),
        "lies on the near edge"
    );
    let upright = bent(fold(Axis::Across, SIZE, 0.5, 0.5));
    assert!(
        near(upright.offset(8, 2), [-400.0, 0.0]),
        "stands on the crease"
    );
    assert!(upright.shade(8, 2).unwrap() > 0.5);

    let rolled = bent(curl(Axis::Down, SIZE, 30.0, 0.5));
    assert!(near(rolled.offset(4, 2), [0.0; 2]));
    // What was beyond the line lies on the roll, no farther than its radius.
    let end = 400.0 + rolled.offset(4, 4).unwrap()[1];
    assert!((170.0..=230.0).contains(&end), "{end}");
}

#[test]
fn pinching_and_tilting_are_symmetric() {
    let pinched = bent(pinch(SIZE, [0.5, 0.5], 0.7, 0.8));
    let tilted = bent(tilt(SIZE, [0.0, 0.6], 1_500.0));
    for row in 0..5 {
        for col in 0..9 {
            let here = pinched.offset(col, row).unwrap();
            let across = pinched.offset(8 - col, row).unwrap();
            assert!(near(Some([-across[0], across[1]]), here));
            let here = tilted.offset(col, row).unwrap();
            let below = tilted.offset(col, 4 - row).unwrap();
            assert!(near(Some([below[0], -below[1]]), here));
        }
    }
    assert!(near(pinched.offset(4, 2), [0.0; 2]));
    assert!(pinched.offset(2, 2).unwrap()[0] > 10.0, "drawn inwards");
    // Turned around y, one side comes nearer and grows, the other shrinks.
    let height = |col| {
        let edge = |row| tilted.offset(col, row).unwrap()[1];
        400.0 + edge(4) - edge(0)
    };
    assert!(height(0) > 420.0 && height(8) < 380.0);
}

#[test]
fn warps_add_up_and_scale() {
    let mut lattice = bent(sag(30.0));
    bend(&mut lattice, shear(Axis::Down, 20.0));
    let (hanging, leaning) = (sag(60.0), shear(Axis::Down, 20.0));
    let at_once = bent(|u, v| hanging(u, v) * 0.5 + leaning(u, v));
    assert!(lattice.wire_words().eq(at_once.wire_words()));
}

#[test]
fn no_warp_leaves_the_host_s_bounds() {
    let bounded = |warp: &dyn Fn(f32, f32) -> Bend| {
        let one = warp(0.7, 1.0);
        assert!(one.offset.iter().all(|along| along.is_finite()) && one.shade.is_finite());
        let lattice = bent(warp);
        for row in 0..5 {
            for col in 0..9 {
                let offset = lattice.offset(col, row).unwrap();
                assert!(offset
                    .iter()
                    .all(|a| a.abs() <= MAX_WINDOW_LATTICE_DISPLACEMENT));
                assert!(lattice.shade(col, row).unwrap().abs() <= 1.0);
            }
        }
    };
    for a in EXTREMES {
        for b in EXTREMES {
            for axis in [Axis::Across, Axis::Down] {
                bounded(&wave(axis, a, b, a));
                bounded(&shear(axis, a));
                bounded(&fold(axis, [a, b], b, a));
                bounded(&curl(axis, [a, b], b, a));
            }
            bounded(&pinch([a, b], [b, a], a, b));
            bounded(&sag(a));
            bounded(&drag_lag([a, b], [b, a], a));
            bounded(&tilt([a, b], [b, a], a));
        }
    }
    let lattice = bent(|_, _| Bend {
        offset: [f32::NAN, f32::INFINITY],
        shade: f32::NAN,
    });
    let limit = MAX_WINDOW_LATTICE_DISPLACEMENT;
    assert_eq!(lattice.offset(1, 1), Some([0.0, limit]));
    assert_eq!(lattice.shade(1, 1), Some(0.0));
}

type Mesh = MeshBuffers<8192, 16384>;
type Body = fn(&mut MeshBuilder<'_>) -> Result<(), MeshError>;

const BODIES: [(&str, Body); 10] = [
    ("prism", |mesh| mesh.prism(7, [20.0, 20.0], 30.0)),
    ("tapered prism", |mesh| mesh.prism(5, [20.0, 8.0], 30.0)),
    ("crystal", |mesh| mesh.crystal(6, 10.0, 30.0, 12.0)),
    ("plate", |mesh| mesh.beveled_plate([60.0, 40.0, 8.0], 3.0)),
    ("ring", |mesh| mesh.ring(20.0, 30.0, 6.0, 24)),
    ("torus", |mesh| mesh.torus(30.0, 8.0, 32, 16)),
    ("spokes", |mesh| mesh.spokes(6, 10.0, 40.0, 3.0)),
    ("wheel", |mesh| mesh.wheel(8, 9.0, [30.0, 36.0], 6.0, 24)),
    ("octahedron", |mesh| mesh.octahedron([10.0, 20.0, 15.0])),
    ("icosahedron", |mesh| mesh.icosahedron(12.0)),
];

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn triangles<I: MeshIndex>(mesh: &MeshBuilder<'_, I>) -> Vec<[MeshVertex; 3]> {
    let corners = mesh.indices().as_chunks::<3>().0.iter();
    corners
        .map(|triangle| triangle.map(|index| mesh.vertices()[index.vertex()]))
        .collect()
}

fn volume(triangles: &[[MeshVertex; 3]]) -> f32 {
    let parts = triangles
        .iter()
        .map(|[a, b, c]| dot(a.pos, cross(b.pos, c.pos)));
    parts.sum::<f32>() / 6.0
}

#[test]
fn every_body_is_closed_and_faces_outwards() {
    for (name, body) in BODIES {
        let mut buffers = Mesh::new();
        let mut mesh = buffers.builder();
        body(&mut mesh).unwrap();
        // Turned and moved, all of it has to hold still.
        mesh.place(MeshMark::START, [0.5, -1.1, 2.3], [100.0, -50.0, 10.0])
            .unwrap();
        let triangles = triangles(&mesh);
        assert!(!triangles.is_empty(), "{name}");
        let mut edges = std::collections::BTreeMap::new();
        for triangle in &triangles {
            let [a, b, c] = triangle.map(|corner| corner.pos);
            let outwards = cross(sub(b, a), sub(c, a));
            assert!(
                dot(outwards, outwards) > 0.0,
                "{name} has an empty triangle"
            );
            for corner in triangle {
                let length = dot(corner.normal, corner.normal);
                assert!((length - 1.0).abs() < 1.0e-5, "{name}: normal {length}");
                assert!(dot(outwards, corner.normal) > 0.0, "{name} faces inwards");
                assert!(corner.uv.iter().all(|along| (0.0..=1.0).contains(along)));
            }
            let named =
                triangle.map(|corner| corner.pos.map(|along| (along * 64.0).round() as i32));
            for (from, to) in [(0, 1), (1, 2), (2, 0)] {
                *edges.entry((named[from], named[to])).or_insert(0) += 1;
            }
        }
        // In a closed body every edge is run along once each way.
        for ((from, to), count) in &edges {
            assert_eq!(edges.get(&(*to, *from)), Some(count), "{name} has a hole");
        }
        assert!(volume(&triangles) > 0.0, "{name} is inside out");
    }
}

#[test]
fn bodies_have_the_volume_and_size_they_should() {
    let measured = |body: Body| {
        let mut buffers = Mesh::new();
        let mut mesh = buffers.builder();
        body(&mut mesh).unwrap();
        (volume(&triangles(&mesh)), mesh.bounds().unwrap())
    };
    let (octahedron, bounds) = measured(|mesh| mesh.octahedron([10.0, 20.0, 15.0]));
    assert!((octahedron - 4_000.0).abs() < 0.1);
    assert_eq!(bounds, [[-10.0, -20.0, -15.0], [10.0, 20.0, 15.0]]);
    let (cuboid, _) = measured(|mesh| mesh.prism(4, [10.0, 10.0], 5.0));
    assert!((cuboid - 1_000.0).abs() < 0.1);
    let (icosahedron, _) = measured(|mesh| mesh.icosahedron(10.0));
    assert!((icosahedron - 2_536.15).abs() < 0.1, "{icosahedron}");
    let (torus, _) = measured(|mesh| mesh.torus(30.0, 8.0, 64, 32));
    let exact = 2.0 * std::f32::consts::PI.powi(2) * 30.0 * 64.0;
    assert!((torus / exact - 1.0).abs() < 0.01);
    let (_, plate) = measured(|mesh| mesh.beveled_plate([60.0, 40.0, 8.0], 3.0));
    assert_eq!(plate, [[-30.0, -20.0, -4.0], [30.0, 20.0, 4.0]]);
}

#[test]
fn a_body_that_does_not_fit_leaves_the_mesh_alone() {
    let mut buffers = MeshBuffers::<30, 40, u32>::new();
    let mut mesh = buffers.builder();
    mesh.set_color(7);
    mesh.octahedron([1.0; 3]).unwrap();
    let before = mesh.mark();
    assert_eq!(mesh.octahedron([1.0; 3]), Err(MeshError::VerticesFull));
    assert_eq!(mesh.mark(), before);
    assert!(mesh.vertices().iter().all(|vertex| vertex.color == 7));
    let mut buffers = MeshBuffers::<64, 40>::new();
    let mut mesh = buffers.builder();
    mesh.octahedron([1.0; 3]).unwrap();
    let before = mesh.mark();
    assert_eq!(mesh.octahedron([1.0; 3]), Err(MeshError::IndicesFull));
    assert_eq!(mesh.mark(), before);
    assert_eq!(mesh.triangle([0, 1, 24]), Err(MeshError::Invalid));
    assert_eq!(mesh.face(&[[0.0; 3]; 3]), Err(MeshError::Invalid));
    assert_eq!(mesh.face(&[[0.0; 3]; 2]), Err(MeshError::Invalid));
    assert_eq!(mesh.mark(), before);
}

#[test]
fn a_built_mesh_is_emitted_as_it_is() {
    // The kit's corners are the host's own records, so nothing is copied.
    let _: fn(MeshVertex) -> Mesh3dVertex = |corner| corner;
    assert_eq!(size_of::<MeshVertex>(), SANDBOX_MESH3D_VERTEX_BYTES);

    let pose = MeshPose {
        center: [100.0, 80.0, 0.0],
        rotation: [0.4, 0.2, 0.0],
    };
    let desc = Mesh3dDesc::new(Rect::new(40.0, 20.0, 120.0, 120.0), pose).with_material(0.2, 0.8);
    let lights = [Mesh3dLight::directional([0.3, 0.5, -0.8], 0xFFF0_D0FF, 1.2)];
    let bodies: [Body; 3] = [
        |mesh| mesh.prism(6, [20.0, 14.0], 30.0),
        |mesh| mesh.ring(30.0, 40.0, 6.0, 24),
        |mesh| mesh.spokes(8, 10.0, 32.0, 4.0),
    ];
    let mut all = Mesh::new();
    let mut all = all.builder();
    let mut host = MockHost::new();
    for (index, body) in bodies.into_iter().enumerate() {
        let mut buffers = Mesh::new();
        let mut mesh = buffers.builder();
        let color = 0x2040_60FF + ((index as u32) << 24);
        mesh.set_color(color);
        body(&mut mesh).unwrap();
        all.set_color(color);
        body(&mut all).unwrap();
        let frame = host.render(|| {
            let node = mesh.emit(DecorationLayer::Background, &desc, &lights);
            assert!(matches!(node, Ok(Some(_))), "{node:?}");
        });
        let expected = Shape::Mesh {
            desc,
            vertices: mesh.vertices().to_vec(),
            indices: mesh.indices().to_vec(),
            lights: lights.to_vec(),
        };
        assert_eq!(frame.drawn[0].what, expected);
    }
    // Bodies of several colours go in one call, and an empty mesh in none.
    let frame = host.render(|| {
        let node = all.emit(DecorationLayer::Background, &desc, &lights);
        assert!(matches!(node, Ok(Some(_))), "{node:?}");
        let nothing =
            MeshBuffers::<4, 6>::new()
                .builder()
                .emit(DecorationLayer::Background, &desc, &lights);
        assert_eq!(nothing, Ok(None));
    });
    assert_eq!(frame.drawn.len(), 1);
}

#[test]
fn small_indices_never_wrap() {
    let mut vertices = std::vec![MeshVertex::default(); 70_000];
    let mut indices = std::vec![0u16; 12];
    let mut mesh = MeshBuilder::new(&mut vertices, &mut indices);
    let up = [0.0, 0.0, 1.0];
    for expected in 0..1 << 16 {
        assert_eq!(mesh.vertex([0.0; 3], up, [0.0; 2]), Ok(expected));
    }
    let one_more = mesh.vertex([0.0; 3], up, [0.0; 2]);
    assert_eq!(one_more, Err(MeshError::VerticesFull));
}

#[test]
fn placing_moves_only_what_came_after_the_mark() {
    let mut buffers = Mesh::new();
    let mut mesh = buffers.builder();
    mesh.octahedron([1.0; 3]).unwrap();
    let first = mesh.vertices().to_vec();
    let mark = mesh.mark();
    mesh.octahedron([1.0; 3]).unwrap();
    let quarter = std::f32::consts::FRAC_PI_2;
    mesh.place(mark, [0.0, 0.0, quarter], [10.0, 0.0, 0.0])
        .unwrap();
    assert_eq!(mesh.vertices()[..24], first);
    // A quarter turn around z takes x to y.
    let turned = sub(mesh.vertices()[24].pos, [10.0, 1.0, 0.0]);
    assert_eq!(first[0].pos, [1.0, 0.0, 0.0]);
    assert!(dot(turned, turned) < 1.0e-6, "{turned:?}");
    let far = mesh.place(mark, [0.0; 3], [f32::NAN, 0.0, 0.0]);
    assert_eq!(far, Err(MeshError::Invalid));
}

#[test]
fn meshes_are_finite_or_refused() {
    let mut buffers = std::boxed::Box::new(Mesh::new());
    for a in EXTREMES.into_iter().chain([1.0e-2, 1.0e5]) {
        for b in EXTREMES.into_iter().chain([1.0e-2, 1.0e5, 30.0]) {
            let mut mesh = buffers.builder();
            let added = [
                mesh.prism(6, [a, b], b),
                mesh.crystal(5, a, b, a),
                mesh.beveled_plate([a, b, a], b),
                mesh.ring(a, b, a, 9),
                mesh.torus(a, b, 9, 5),
                mesh.spokes(3, a, b, a),
                mesh.wheel(3, a, [b, a], b, 9),
                mesh.octahedron([a, b, a]),
                mesh.icosahedron(a),
                mesh.place(MeshMark::START, [a; 3], [b; 3]),
            ];
            assert!(added
                .iter()
                .all(|added| !matches!(added, Err(MeshError::VerticesFull))));
            for vertex in mesh.vertices() {
                let length = dot(vertex.normal, vertex.normal);
                assert!((length - 1.0).abs() < 1.0e-4, "{a} {b}: {length}");
                assert!(vertex.pos.iter().chain(&vertex.uv).all(|n| n.is_finite()));
            }
        }
    }
    let mut mesh = buffers.builder();
    assert_eq!(mesh.prism(2, [1.0; 2], 1.0), Err(MeshError::Invalid));
    assert_eq!(mesh.torus(9.0, 1.0, u32::MAX, 3), Err(MeshError::Invalid));
}

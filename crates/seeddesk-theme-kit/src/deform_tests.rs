//! The warps that take windows away, and the sheets that swing behind a drag.

use std::vec::Vec;

use seeddesk_theme_sdk::{
    LatticeWriter, MAX_WINDOW_LATTICE_DISPLACEMENT, WINDOW_LATTICE_SHADE, WINDOW_LATTICE_SMOOTH,
};

use crate::accordion::*;
use crate::cloth::*;
use crate::deform_curves::*;
use crate::lattice_curves::{bend, Axis, Bend};
use crate::motion::SpringTuning;
use crate::wobble::*;

const SIZE: [f32; 2] = [800.0, 600.0];
const EDGES: [Edge; 4] = [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right];

fn bent(warp: impl Fn(f32, f32) -> Bend) -> LatticeWriter {
    let mut lattice = LatticeWriter::new();
    assert!(lattice.begin(9, 9));
    bend(&mut lattice, warp);
    lattice
}

fn points(lattice: &LatticeWriter) -> impl Iterator<Item = ([f32; 2], f32)> + '_ {
    let grid = (0..lattice.rows()).flat_map(|row| (0..lattice.cols()).map(move |col| (col, row)));
    grid.map(|(col, row)| {
        (
            lattice.offset(col, row).unwrap(),
            lattice.shade(col, row).unwrap(),
        )
    })
}

fn is_flat(lattice: &LatticeWriter) -> bool {
    points(lattice).all(|(offset, shade)| offset == [0.0; 2] && shade == 0.0)
}

/// Every warp that takes a window of `size` away, in each of its ways, every
/// number of its shape scaled by `scale`.
fn every_way(size: [f32; 2], toward: [f32; 2], away: f32, scale: f32) -> Vec<LatticeWriter> {
    let mut all = std::vec![
        bent(funnel(
            size,
            toward,
            away,
            Funnel {
                lag: 0.8 * scale,
                pinch: 0.08 * scale,
                shade: 0.15 * scale,
            }
        )),
        bent(tapered_funnel(
            size,
            toward,
            away,
            TaperedFunnel {
                lag: 0.8 * scale,
                pinch: 0.08 * scale,
                point: 0.3 * scale,
                depth: 2.5 * scale,
                shade: 0.4 * scale,
            }
        )),
        bent(folded_plane(
            size,
            toward,
            away,
            FoldedPlane {
                flight: scale,
                lift: 0.35 * scale,
                arrive: 0.08 * scale,
                shade: 0.4 * scale,
            }
        )),
        bent(crease_crumple(
            size,
            [9, 9],
            away,
            Crumple {
                ball: 0.22 * scale,
                creases: 0.6 * scale,
                shade: 0.4 * scale,
                seed: 77,
            }
        )),
        bent(swirl_twist(
            size,
            away,
            Swirl {
                turns: 0.75 * scale,
                shrink: 0.6 * scale,
            }
        )),
        bent(pointed_arch(
            size,
            away,
            PointedArch {
                crown: 0.24 * scale,
                taper: 0.36 * scale,
                vault: 0.24 * scale,
                depth: 2.5 * scale,
                shade: 0.4 * scale,
            }
        )),
        bent(ribbed_dome(
            size,
            away,
            RibbedDome {
                dome: 0.26 * scale,
                pinch: 0.34 * scale,
                ribs: 0.16 * scale,
                depth: 2.5 * scale,
                shade: 0.4 * scale,
            }
        )),
    ];
    let waves = Waves {
        waves: 2.0 * scale,
        amplitude: 24.0 * scale,
        shade: 0.4 * scale,
    };
    all.push(bent(radial_ripple(size, away, waves)));
    let turn = Turn {
        angle: 1.5 * scale,
        depth: 2.5 * scale,
        shade: 0.4 * scale,
    };
    for axis in [Axis::Across, Axis::Down] {
        all.push(bent(flip(size, axis, away, turn)));
    }
    for edge in EDGES {
        all.push(bent(pole_flag(size, edge, away, waves)));
        all.push(bent(edge_swing(size, edge, away, turn)));
        all.push(bent(panel_fold(
            size,
            away,
            PanelFold {
                panels: 4,
                onto: edge,
                depth: 2.5 * scale,
                shade: 0.4 * scale,
            },
        )));
    }
    for from in [
        PeelFrom::TopLeft,
        PeelFrom::TopRight,
        PeelFrom::BottomLeft,
        PeelFrom::BottomRight,
    ]
    .into_iter()
    .chain(EDGES.map(PeelFrom::Edge))
    {
        all.push(bent(peel(
            size,
            away,
            Peel {
                from,
                radius: 0.1 * scale,
                depth: 2.5 * scale,
                shade: 0.4 * scale,
            },
        )));
    }
    for anchor in [Anchor::Bottom, Anchor::Top, Anchor::Middle] {
        all.push(bent(squash_jelly(
            size,
            away,
            Squash {
                squash: 0.3 * scale,
                bulge: 0.2 * scale,
                wobbles: 2.5 * scale,
                anchor,
            },
        )));
    }
    all
}

#[test]
fn a_window_that_is_all_there_is_exactly_flat_and_one_on_its_way_is_not() {
    for (which, lattice) in every_way(SIZE, [120.0, 500.0], 0.0, 1.0).iter().enumerate() {
        assert!(is_flat(lattice), "warp {which}");
    }
    for (which, lattice) in every_way(SIZE, [120.0, 500.0], 0.6, 1.0).iter().enumerate() {
        assert!(!is_flat(lattice), "warp {which}");
    }
}

/// The host refuses an answer out of its bounds, and the window with it.
#[test]
fn whatever_it_is_asked_a_warp_answers_what_the_host_accepts() {
    let extremes = [
        0.0,
        -1.0,
        0.5,
        1.0,
        1.0e30,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
    ];
    for one in extremes {
        for other in extremes {
            for lattice in every_way([one, other], [other, one], one, other)
                .into_iter()
                .chain(every_way(SIZE, [one, other], 0.7, one))
            {
                for (offset, shade) in points(&lattice) {
                    let held = |along: &f32| along.abs() <= MAX_WINDOW_LATTICE_DISPLACEMENT;
                    assert!(offset.iter().all(held), "{one} {other}: {offset:?}");
                    assert!(shade.abs() <= 1.0, "{one} {other}: {shade}");
                }
            }
        }
    }
    // Nor does a warp itself answer anything but numbers.
    let warp = tapered_funnel(
        [f32::NAN; 2],
        [f32::INFINITY; 2],
        f32::NAN,
        TaperedFunnel::default(),
    );
    let Bend { offset, shade } = warp(0.3, 0.9);
    assert!(offset.iter().all(|along| along.is_finite()) && shade.is_finite());
}

#[test]
fn a_poured_window_arrives_narrow_where_it_was_sent() {
    for toward in [[90.0, 700.0], [-60.0, -650.0], [900.0, 40.0], [-880.0, 0.0]] {
        for lattice in [
            bent(funnel(SIZE, toward, 1.0, Funnel::default())),
            bent(tapered_funnel(SIZE, toward, 1.0, TaperedFunnel::default())),
        ] {
            let pinched = 0.5 * 0.08 * SIZE[0] + 1.0;
            for (index, (offset, _)) in points(&lattice).enumerate() {
                let share = [index % 9, index / 9].map(|step| step as f32 / 8.0);
                for axis in 0..2 {
                    let at = (share[axis] - 0.5) * SIZE[axis] + offset[axis];
                    assert!((at - toward[axis]).abs() <= pinched, "{toward:?}: {at}");
                }
            }
        }
        // On the way there, the side nearest to it leads.
        let lattice = bent(funnel(SIZE, toward, 0.4, Funnel::default()));
        let gone = |col, row| {
            let [x, y] = lattice.offset(col, row).unwrap();
            x.hypot(y)
        };
        let (near, far) = if toward[1].abs() > toward[0].abs() {
            (gone(4, 8), gone(4, 0))
        } else {
            (gone(8, 4), gone(0, 4))
        };
        let forward = toward[0] + toward[1] > 0.0;
        assert_eq!(near > far, forward, "{toward:?}: {near} {far}");
    }
}

#[test]
fn a_hinge_a_pole_and_an_anchor_hold_still() {
    let on = |edge: Edge, index: u32| match edge {
        Edge::Top => (index, 0),
        Edge::Bottom => (index, 8),
        Edge::Left => (0, index),
        Edge::Right => (8, index),
    };
    for edge in EDGES {
        let held = [
            bent(pole_flag(SIZE, edge, 0.8, Waves::default())),
            bent(edge_swing(SIZE, edge, 0.8, Turn::default())),
        ];
        for lattice in &held {
            for index in 0..9 {
                let (col, row) = on(edge, index);
                let [x, y] = lattice.offset(col, row).unwrap();
                assert!(x.hypot(y) < 0.01, "{edge:?}: {x} {y}");
            }
            assert!(!is_flat(lattice));
        }
        // Folded up, every panel lies on the edge.
        let shape = PanelFold {
            onto: edge,
            ..PanelFold::default()
        };
        let shut = bent(panel_fold(SIZE, 1.0, shape));
        for (index, (offset, _)) in points(&shut).enumerate() {
            let place = [index % 9, index / 9].map(|step| step as f32 / 8.0);
            let along = usize::from(matches!(edge, Edge::Top | Edge::Bottom));
            let at = place[along] * SIZE[along] + offset[along];
            let edge_at = match edge {
                Edge::Top | Edge::Left => 0.0,
                Edge::Bottom | Edge::Right => SIZE[along],
            };
            assert!((at - edge_at).abs() < 0.12 * SIZE[along], "{edge:?}: {at}");
        }
    }
    let squashed = bent(squash_jelly(SIZE, 1.0, Squash::default()));
    assert_eq!(squashed.offset(4, 8), Some([0.0, 0.0]));
    assert!(squashed.offset(4, 0).unwrap()[1] > 100.0);
}

#[test]
fn panels_land_their_creases_on_the_grid() {
    let on_nine = [1, 2, 3, 4, 5, 6, 7, 8, 12].map(|wanted| panels_on(9, wanted));
    assert_eq!(on_nine, [1, 2, 4, 4, 4, 8, 8, 8, 8]);
    assert_eq!(panels_on(13, 3), 3);
    assert_eq!([panels_on(0, 0), panels_on(2, 5)], [1, 1]);
    // Each crease then stands on a line, alternately lit and shaded.
    let lattice = bent(panel_fold(SIZE, 0.5, PanelFold::default()));
    let shades: Vec<bool> = (0..9)
        .step_by(2)
        .map(|row| lattice.shade(4, row).unwrap() > 0.0)
        .collect();
    assert_eq!(shades, [false, true, false, true, false]);
}

#[test]
fn an_accordion_keeps_its_edge_at_the_wall_and_what_is_held_flat() {
    let press = |edge, penetration, contact| Press {
        edge,
        penetration,
        grip: match edge {
            Edge::Left | Edge::Top => 0.75,
            Edge::Right | Edge::Bottom => 0.25,
        },
        contact,
    };
    let shape = Accordion::default();
    for edge in EDGES {
        let folds = contact_accordion(SIZE, press(edge, 60.0, 1.0), shape).unwrap();
        let lattice = bent(folds);
        let across = matches!(edge, Edge::Left | Edge::Right);
        let starts = matches!(edge, Edge::Left | Edge::Top);
        let at = |step: u32| {
            let step = if starts { step } else { 8 - step };
            let (col, row) = if across { (step, 4) } else { (4, step) };
            lattice.offset(col, row).unwrap()[usize::from(!across)]
        };
        let inward = if starts { 1.0 } else { -1.0 };
        assert!((at(0) - 60.0 * inward).abs() < 0.01, "{edge:?}: {}", at(0));
        for step in 0..8 {
            // Panels close toward the edge, and none folds over the next.
            let shorter = (at(step) - at(step + 1)) * inward;
            assert!((-0.01..100.0).contains(&shorter), "{edge:?} {step}");
        }
        for step in 6..9 {
            assert_eq!(at(step), 0.0, "{edge:?}: the held part stays");
        }
    }
    let folds = |penetration, contact| {
        contact_accordion(SIZE, press(Edge::Left, penetration, contact), shape)
            .map(|folds| folds(0.0, 0.5).offset[0])
    };
    assert_eq!(folds(0.0, 1.0), None, "it does not touch");
    assert_eq!(folds(f32::NAN, 1.0), None);
    assert_eq!(folds(40.0, 0.0), None, "it slid off");
    assert_eq!(folds(96.0, 1.0), Some(96.0));
    let slipping = folds(140.0, 1.0).unwrap();
    assert!((1.0..95.0).contains(&slipping), "{slipping}");
    assert_eq!(folds(400.0, 1.0), None, "it slipped free");
    let near_edge = Press {
        grip: 0.1,
        ..press(Edge::Left, 40.0, 1.0)
    };
    assert!(contact_accordion(SIZE, near_edge, shape).is_none());
}

#[test]
fn a_wobble_trails_behind_the_hand_and_comes_to_rest() {
    let tuning = WobbleTuning::default();
    let mut wobble = Wobble::held_at(SIZE, [0.5, 0.0]);
    assert!(wobble.settle(0.3), "nothing moved it yet");
    wobble.pull([30.0, -10.0], tuning);
    let lattice = bent(wobble.warp());
    assert_eq!(lattice.offset(4, 0), Some([0.0, 0.0]), "it is held here");
    let [x, y] = lattice.offset(0, 8).unwrap();
    assert!((x + 30.0).abs() < 0.01 && (y - 10.0).abs() < 0.01);
    assert!(!wobble.settle(0.3));
    let words: Vec<u32> = lattice.wire_words().collect();
    assert_eq!(words[0] & WINDOW_LATTICE_SHADE, 0, "nothing to shade");
    assert_ne!(words[0] & WINDOW_LATTICE_SMOOTH, 0);

    // It never lags farther than it may, however it is torn about.
    for _ in 0..50 {
        wobble.pull([900.0, f32::NAN], tuning);
    }
    assert!(points(&bent(wobble.warp())).all(|(offset, _)| offset[0].abs() <= tuning.reach));

    // It looks the same at every refresh rate, and swings past its place.
    let (mut coarse, mut fine) = (wobble, wobble);
    let mut overshot = false;
    for _ in 0..6 {
        coarse.step(tuning, 33.0);
        for _ in 0..4 {
            fine.step(tuning, 8.25);
        }
        overshot |= fine.warp()(0.0, 1.0).offset[0] > 1.0;
    }
    let [a, b] = [coarse, fine].map(|wobble| wobble.warp()(0.0, 1.0).offset[0]);
    assert!((a - b).abs() < 0.05, "{a} {b}");
    assert!(overshot);
    let mut frames = 0;
    while !wobble.settle(0.3) {
        wobble.step(tuning, 16.0);
        frames += 1;
        assert!(frames < 156, "it rests within the host's settling time");
    }
    assert!(is_flat(&bent(wobble.warp())));
    let stiff = WobbleTuning {
        spring: SpringTuning::critical(f32::NAN),
        reach: f32::INFINITY,
    };
    wobble.pull([f32::INFINITY; 2], stiff);
    wobble.step(stiff, f32::NAN);
    assert!(points(&bent(wobble.warp())).all(|(offset, _)| offset[0].is_finite()));
}

#[test]
fn cloth_hangs_behind_the_hand_folds_and_comes_to_rest() {
    let weave = Weave::default();
    let mut cloth = Cloth::new(SIZE);
    cloth.pull([40.0, 0.0], weave);
    assert!(is_flat(&bent(cloth.warp(weave))), "nothing holds it yet");
    cloth.hold([0.5, 0.05]);
    for _ in 0..8 {
        cloth.pull([14.0, 6.0], weave);
        cloth.step(weave, 8.0);
    }
    let lattice = bent(cloth.warp(weave));
    assert_eq!(lattice.offset(4, 0), Some([0.0, 0.0]), "it is held here");
    let [x, y] = lattice.offset(0, 8).unwrap();
    assert!(x < -10.0 && y < -4.0, "the far corner trails: {x} {y}");
    assert!(points(&lattice).any(|(_, shade)| shade > 0.02), "it folds");

    // No two neighbours pass each other, so it never turns inside out.
    for row in 0..9 {
        for col in 0..8 {
            let apart =
                lattice.offset(col + 1, row).unwrap()[0] - lattice.offset(col, row).unwrap()[0];
            assert!(apart > -100.0 * 0.6, "{col} {row}: {apart}");
        }
    }

    // Between the masses it is drawn as straight as the host draws it.
    let halfway = cloth.warp(weave)(1.0 / 16.0, 1.0).offset[0];
    let [one, other] = [0, 1].map(|col| lattice.offset(col, 8).unwrap()[0]);
    assert!((halfway - (one + other) * 0.5).abs() < 0.01);

    cloth.let_go();
    let mut frames = 0;
    while !cloth.settle() {
        cloth.step(weave, 16.0);
        frames += 1;
        assert!(frames < 156, "it rests within the host's settling time");
    }
    assert!(is_flat(&bent(cloth.warp(weave))));
}

#[test]
fn the_stiffest_and_the_loosest_cloth_stay_within_reach() {
    for value in [0.0, 1.0, f32::NAN, f32::INFINITY] {
        let weave = Weave {
            down: value,
            across: value,
            shear: value,
            bending: value,
            damping: value,
            reach: 60.0,
            shade: 1.0,
        };
        let mut cloth = Cloth::new([320.0, 240.0]);
        cloth.hold([0.0, 1.0]);
        for frame in 0..200 {
            let to_and_fro = if frame % 7 < 3 { 90.0 } else { -70.0 };
            cloth.pull([to_and_fro, -to_and_fro], weave);
            cloth.step(weave, 16.7);
            for (offset, shade) in points(&bent(cloth.warp(weave))) {
                assert!(
                    offset[0].hypot(offset[1]) <= 60.1 && shade.abs() <= 1.0,
                    "{value}, frame {frame}: {offset:?} {shade}"
                );
            }
        }
    }
}

/// A step too long for its stiffness would shake it for ever.
#[test]
fn the_stiffest_cloth_comes_to_rest_with_the_least_damping() {
    let weave = Weave {
        down: 1.0,
        across: 1.0,
        shear: 1.0,
        bending: 1.0,
        damping: 0.0,
        ..Weave::default()
    };
    for size in [[320.0, 240.0], [3800.0, 200.0], [200.0, 2100.0]] {
        let mut cloth = Cloth::new(size);
        cloth.hold([0.5, 0.0]);
        cloth.pull([50.0, -30.0], weave);
        let mut frames = 0;
        while !cloth.settle() {
            cloth.step(weave, 16.0);
            frames += 1;
            assert!(frames < 156, "{size:?}: within the host's settling time");
        }
    }
}

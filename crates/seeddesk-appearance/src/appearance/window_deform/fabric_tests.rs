use super::*;
use crate::appearance::theme::motion::{Fabric, Motion, Wobble};

const LINEN: Fabric = Fabric {
    warp: 0.86,
    weft: 0.54,
    shear: 0.42,
    bending: 0.32,
    damping: 0.29,
    reach: 112.0,
    shade: 0.20,
};
const SIDE: usize = MAX_SIDE as usize;

#[test]
fn fabric_propagates_from_the_grip_then_releases_the_corner() {
    let mut sheet = Sheet::new(LINEN, [640, 480], [11.5, 17.0]).unwrap();
    assert!(sheet.lattice().is_flat());
    sheet.pull([21, 9]);
    let start = sheet.lattice();
    assert_eq!(start.offsets[2], start.offsets[8]);
    sheet.advance(4_000);
    let first = sheet.lattice();
    // The wave has reached the second column, but not the far edge.
    assert_ne!(first.offsets[2], first.offsets[8]);
    assert_eq!(first.offsets[6], first.offsets[8]);
    assert_eq!(first.shade[8], 0.0);
    for i in [0, 1, SIDE, SIDE + 1] {
        assert_eq!(first.offsets[i], [0.0; 2]);
    }
    sheet.advance(80_000);
    let later = sheet.lattice();
    assert_ne!(later.offsets[6], later.offsets[8]);
    assert_ne!(later.shade[8], 0.0);
    assert_eq!(later.offsets[0], [0.0; 2]);
    sheet.release();
    sheet.advance(24_000);
    assert_ne!(sheet.lattice().offsets[0], [0.0; 2]);
    let mut copy = sheet.clone();
    sheet.pull([10, 10]);
    for _ in 0..165 {
        sheet.advance(6_061);
    }
    copy.advance(165 * 6_061);
    assert_eq!(sheet.lattice(), copy.lattice());
    assert!(sheet.still());
    sheet.advance(u64::MAX);
    assert!(sheet.lattice().is_flat());
}

#[test]
fn fabric_light_and_motion_follow_the_yarns_and_the_grip() {
    let drawn = |fabric, grip| {
        let mut sheet = Sheet::new(fabric, [560, 360], grip).unwrap();
        sheet.pull([23, 28]);
        sheet.advance(28_000);
        sheet.lattice()
    };
    let left = drawn(LINEN, [4.0, 12.0]);
    let right = drawn(LINEN, [548.0, 12.0]);
    assert_eq!(left.offsets[0], [0.0; 2]);
    assert_eq!(right.offsets[8], [0.0; 2]);
    assert_ne!(left.offsets[0], right.offsets[0]);
    assert_ne!(left.shade, right.shade);
    assert!(left.shade.iter().any(|v| v.abs() > 0.04));
    for other in [
        Fabric {
            warp: 0.12,
            ..LINEN
        },
        Fabric {
            weft: 0.19,
            ..LINEN
        },
        Fabric {
            shear: 0.88,
            ..LINEN
        },
        Fabric {
            bending: 0.0,
            ..LINEN
        },
    ] {
        let changed = drawn(other, [4.0, 12.0]);
        assert_ne!(left.offsets, changed.offsets);
        assert_ne!(left.shade, changed.shade);
    }
    let dark = drawn(
        Fabric {
            shade: 0.0,
            ..LINEN
        },
        [4.0, 12.0],
    );
    assert_eq!(left.offsets, dark.offsets);
    assert!(dark.shade.iter().all(|v| *v == 0.0));
}

#[test]
fn transverse_pull_casts_a_shadow_at_the_pins_before_relief_arrives() {
    let side_lit = |distance| {
        let mut sheet = Sheet::new(LINEN, [640, 480], [8.0, 12.0]).unwrap();
        sheet.pull([0, distance]);
        sheet.lattice()
    };
    // Here every neighbour moves vertically and the column moves together.
    // No height or area change yet. Only the horizontal shear is visible.
    let down = side_lit(20);
    assert!(down.shade[2] > 0.0);
    assert_eq!(down.shade[2], side_lit(-20).shade[2]);
    assert!(down.shade[2] > side_lit(10).shade[2]);
    assert_eq!(down.shade[3], 0.0);
}

#[test]
fn hard_reversals_never_invert_a_cell_or_escape_the_travel_limit() {
    for fabric in [
        Fabric {
            warp: 1.0,
            weft: 1.0,
            shear: 1.0,
            bending: 1.0,
            damping: 0.0,
            ..LINEN
        },
        Fabric {
            warp: 0.1,
            weft: 0.1,
            shear: 0.1,
            bending: 0.0,
            damping: 1.0,
            reach: 2.0,
            ..LINEN
        },
    ] {
        for size in [[32, 32], [32, 3200], [1024, 240], [300, 1200]] {
            let mut sheet = Sheet::new(fabric, size, [9999.0, -7.0]).unwrap();
            for frame in 0..80 {
                sheet.pull(if frame % 3 == 0 {
                    [i32::MAX, 450]
                } else {
                    [-235, i32::MIN]
                });
                sheet.advance(15_003);
                let lattice = sheet.lattice();
                for (i, [x, y]) in lattice.offsets.iter().copied().enumerate() {
                    assert!(x.hypot(y) <= fabric.reach + 0.001);
                    assert!(lattice.shade[i].abs() <= fabric.shade);
                    for (j, len) in [(i + 1, size[0]), (i + SIDE, size[1])] {
                        if j < lattice.offsets.len() && !(j == i + 1 && j % SIDE == 0) {
                            let [u, v] = lattice.offsets[j];
                            assert!((u - x).hypot(v - y) <= 0.57 * len as f32 / (SIDE - 1) as f32);
                        }
                    }
                }
            }
            sheet.release();
            sheet.advance(1_980_000);
            assert!(sheet.still());
        }
    }
}

#[test]
fn malformed_or_conflicting_fabric_never_runs() {
    for bad in [
        Fabric {
            shade: 0.3,
            ..LINEN
        },
        Fabric {
            warp: f32::NAN,
            ..LINEN
        },
        Fabric {
            damping: -0.05,
            ..LINEN
        },
        Fabric {
            reach: 500.0,
            ..LINEN
        },
    ] {
        assert!(Sheet::new(bad, [640, 480], [0.0; 2]).is_none());
        assert!(Motion {
            window_fabric: Some(bad),
            ..Motion::ORIGINAL
        }
        .validate()
        .is_err());
    }
    assert!(Sheet::new(LINEN, [0, 240], [0.0; 2]).is_none());
    assert!(Sheet::new(LINEN, [320, 240], [f32::NAN, 0.0]).is_none());
    let motion = Motion {
        window_fabric: Some(LINEN),
        ..Motion::ORIGINAL
    };
    assert!(motion.validate().is_ok());
    assert!(Motion {
        window_drag: Some(Wobble {
            reach: 22.0,
            damping: 0.1,
            stiffness: 0.3
        }),
        ..motion
    }
    .validate()
    .is_err());
    let json = serde_json::to_string(&motion).unwrap();
    assert_eq!(serde_json::from_str::<Motion>(&json).unwrap(), motion);
    assert!(!serde_json::to_string(&Motion::ORIGINAL)
        .unwrap()
        .contains("window_fabric"));
}

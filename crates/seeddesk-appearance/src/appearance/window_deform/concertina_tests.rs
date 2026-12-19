use super::*;
use crate::appearance::theme::motion::{Concertina, Fabric, Motion, Wobble};
use ContactSide::{Left, Right};

const ATLAS: Concertina = Concertina {
    panels: 8,
    compression: 0.58,
    reach: 128.,
    shade: 0.35,
};
const SHUTTER: Concertina = Concertina {
    panels: 4,
    compression: 0.22,
    reach: 36.,
    shade: 0.,
};

#[test]
fn concertina_closes_one_hinge_at_a_time_from_either_end() {
    let press = |x| ATLAS.press([400, 300], 75., Right, x, 200.).unwrap();
    let shallow = press(38.);
    assert!(shallow.offsets[..7].iter().all(|p| *p == [0.; 2]));
    assert_eq!(shallow.offsets[7][0], -19.);
    assert_eq!(shallow.offsets[8], [-38., 0.]);
    let high = press(104.);
    assert_eq!(high.offsets[8][0], -104.);
    assert_eq!(high.offsets[6][0], -46.);
    assert_eq!(high.offsets[5][0], -23.);
    assert_eq!(high.offsets[4][0], 0.);
    assert!(high.shade[8] > 0. && high.shade[7] < 0. && high.shade[6] > 0. && high.shade[5] < 0.);
    assert_eq!(shallow, press(38.));
    assert_eq!(high, press(104.));
    let mirror = ATLAS.press([400, 300], 325., Left, 104., 200.).unwrap();
    for x in 0..9 {
        let [dx, dy] = high.offsets[x];
        assert_eq!(mirror.offsets[8 - x], [-dx, dy]);
        assert_eq!(mirror.shade[8 - x], high.shade[x]);
    }
    let other = SHUTTER.press([400, 300], 75., Right, 30., 200.).unwrap();
    assert_eq!(other.columns, 5);
    assert_eq!(other.offsets[3][0], -15.);
    assert!(other.shade.iter().all(|s| *s == 0.));
    assert_ne!(press(30.).offsets, other.offsets);
}

#[test]
fn concertina_keeps_the_grip_flat_and_the_panels_ordered_through_release() {
    for recipe in [
        ATLAS,
        SHUTTER,
        Concertina {
            panels: 6,
            compression: 0.75,
            reach: 160.,
            shade: 0.45,
        },
    ] {
        for width in [32, 373, 16384] {
            let pitch = width as f32 / f32::from(recipe.panels);
            for grip in [0., 0.17, 0.5, 0.92] {
                let grip = grip * width as f32;
                let mut last = 0.;
                for travel in 0..=256 {
                    let mesh = recipe.press([width, 120], grip, Right, travel as f32, 100.);
                    let dx = mesh
                        .as_ref()
                        .map_or(0., |m| -m.offsets[usize::from(recipe.panels)][0]);
                    assert!((last - dx).abs() < 2.6);
                    last = dx;
                    let Some(mesh) = mesh else { continue };
                    assert!(!mesh.smooth);
                    let n = usize::from(mesh.columns);
                    let stop = (grip / pitch).ceil() as usize;
                    for i in 0..n {
                        let [x, y] = mesh.offsets[i];
                        assert!((-recipe.reach..=0.).contains(&x));
                        assert!((-14.0..=0.).contains(&y));
                        assert_eq!(mesh.offsets[i + n], [x, -y]);
                        assert!(mesh.shade[i].abs() <= recipe.shade);
                        if i <= stop {
                            assert_eq!([x, y, mesh.shade[i]], [0.; 3]);
                        }
                        if i > 0 {
                            assert!(pitch + x - mesh.offsets[i - 1][0] >= 0.25 * pitch - 0.001);
                        }
                    }
                }
                assert_eq!(last, 0.);
            }
        }
    }
    let press = |travel, overlap| ATLAS.press([400, 350], 50., Right, travel, overlap);
    assert!(press(1., 0.).is_none());
    assert_eq!(press(20., 24.).unwrap().offsets[8][0], -10.);
    assert!(press(0., 60.).is_none());
    assert!(press(f32::INFINITY, 60.).is_none());
    assert!(press(4., f32::NAN).is_none());
    assert!(ATLAS.press([31, 33], 5., Right, 5., 60.).is_none());
    assert!(ATLAS.press([400, 300], f32::NAN, Left, 5., 60.).is_none());
}

#[test]
fn concertina_rejects_invalid_or_competing_recipes() {
    let motion = |recipe| Motion {
        window_concertina: Some(recipe),
        ..Motion::ORIGINAL
    };
    for recipe in [ATLAS, SHUTTER] {
        let m = motion(recipe);
        m.validate().unwrap();
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<Motion>(&json).unwrap(), m);
    }
    assert!(!serde_json::to_string(&Motion::ORIGINAL)
        .unwrap()
        .contains("window_concertina"));
    for bad in [
        Concertina { panels: 5, ..ATLAS },
        Concertina {
            panels: 10,
            ..ATLAS
        },
        Concertina {
            compression: 0.76,
            ..ATLAS
        },
        Concertina {
            compression: 0.19,
            ..ATLAS
        },
        Concertina {
            reach: 161.,
            ..ATLAS
        },
        Concertina { reach: 7., ..ATLAS },
        Concertina {
            shade: f32::NAN,
            ..ATLAS
        },
        Concertina {
            shade: 0.46,
            ..ATLAS
        },
    ] {
        assert!(motion(bad).validate().is_err());
        assert!(bad.press([640, 480], 80., Right, 15., 100.).is_none());
    }
    assert!(Motion {
        window_drag: Some(Wobble {
            stiffness: 0.8,
            damping: 0.6,
            reach: 32.
        }),
        ..motion(ATLAS)
    }
    .validate()
    .is_err());
    assert!(Motion {
        window_fabric: Some(Fabric {
            warp: 0.6,
            weft: 0.5,
            shear: 0.4,
            bending: 0.3,
            damping: 0.2,
            reach: 56.,
            shade: 0.1
        }),
        ..motion(ATLAS)
    }
    .validate()
    .is_err());
}

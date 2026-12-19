use super::generation_primitives::builders;
use super::*;
use crate::desktop_protocol::state::state;

const UNIT: i32 = SCENE_UNITS_PER_PIXEL;

fn bent() -> Deformation {
    let mut offsets = vec![[0, 0]; 6];
    offsets[1] = [0, 10 * UNIT];
    Deformation {
        lattice: [3, 2],
        frame: [100 * UNIT, 50 * UNIT, 200 * UNIT, 100 * UNIT],
        smooth: false,
        keeps_input: false,
        step_micros: 8_000,
        frames: vec![DeformationFrame {
            offsets,
            shade: Vec::new(),
        }],
    }
}

fn point(x: f64, y: f64) -> [f64; 2] {
    [x * f64::from(UNIT), y * f64::from(UNIT)]
}

fn pixels(moved: [f64; 2]) -> [f64; 2] {
    moved.map(|value| value / f64::from(UNIT))
}

fn track(samples: usize) -> PresentationTrack {
    PresentationTrack {
        id: 3,
        step_micros: 8_000,
        samples: vec![
            PresentationSample {
                opacity: 1000,
                scale: [1000, 1000],
                translation: [0, 0],
                progress: 0,
            };
            samples
        ],
    }
}

#[test]
fn deformation_lattice_displacement_curves_shading_and_bounds() {
    let deform = bent();
    for (x, y, expected) in [
        (200.0, 50.0, [0.0, 10.0]),
        (100.0, 50.0, [0.0, 0.0]),
        (150.0, 50.0, [0.0, 5.0]),
        (200.0, 100.0, [0.0, 5.0]),
        (200.0, 150.0, [0.0, 0.0]),
        (200.0, 0.0, [0.0, 10.0]),
        (500.0, 20.0, [0.0, 0.0]),
    ] {
        assert_eq!(pixels(deform.displacement(point(x, y)).0), expected);
    }
    assert_eq!(deform.displacement(point(200.0, 50.0)).1, 0.0);

    let mut smooth = bent();
    smooth.lattice = [5, 2];
    let mut offsets = vec![[0, 0]; 10];
    (offsets[2], offsets[7]) = ([0, 20 * UNIT], [0, 20 * UNIT]);
    smooth.frames[0].offsets = offsets;
    let straight = smooth.displacement(point(125.0, 50.0)).0;
    smooth.smooth = true;
    assert_eq!(
        pixels(smooth.displacement(point(200.0, 50.0)).0),
        [0.0, 20.0]
    );
    assert_eq!(
        pixels(smooth.displacement(point(150.0, 50.0)).0),
        [0.0, 0.0]
    );
    assert!(smooth.displacement(point(125.0, 50.0)).0[1] < straight[1]);

    let mut shaded = bent();
    shaded.frames[0].shade = vec![0, 1000, 0, -1000, -1000, -1000];
    assert_eq!(shaded.displacement(point(200.0, 50.0)).1, 1.0);
    assert_eq!(shaded.displacement(point(150.0, 150.0)).1, -1.0);
    assert_eq!(shaded.displacement(point(200.0, 100.0)).1, 0.0);
    assert!((shaded.displacement(point(150.0, 50.0)).1 - 0.5).abs() < 1e-6);

    let frame = [100.0, 50.0, 200.0, 100.0].map(|v| v * f64::from(UNIT));
    let [left, top, width, height] = bent().bent_bounds(frame, 4.0 * f64::from(UNIT), 0.0);
    assert_eq!(
        (pixels([left, top]), pixels([width, height])),
        ([100.0, 50.0], [200.0, 100.0])
    );
    let mut lifted = bent();
    lifted.frames[0].offsets[1] = [0, -10 * UNIT];
    let [_, top, _, height] = lifted.bent_bounds(frame, 4.0 * f64::from(UNIT), f64::from(UNIT));
    assert_eq!(pixels([top, height]), [39.0, 112.0]);
}

#[test]
fn deformation_tracks_interpolation_and_input_acceptance() {
    let mut deform = bent();
    let mut second = deform.frames[0].clone();
    second.offsets[1] = [3, 30 * UNIT];
    second.shade = vec![500; 6];
    deform.frames.push(second.clone());
    assert_eq!((deform.duration_micros(), deform.points()), (8_000, 12));
    let resolved = deform.at(4_000);
    assert_eq!(
        (
            resolved.frames.len(),
            resolved.frames[0].offsets[1],
            &resolved.frames[0].shade,
            resolved.frame
        ),
        (1, [2, 20 * UNIT], &vec![250; 6], deform.frame)
    );
    assert_eq!(
        (
            &deform.at(0).frames[0],
            &deform.at(8_000).frames[0],
            &deform.at(u64::MAX).frames[0]
        ),
        (&deform.frames[0], &second, &second)
    );

    let mut tr_deform = bent();
    let mut f2 = tr_deform.frames[0].clone();
    f2.offsets[1] = [0, 30 * UNIT];
    tr_deform.frames.push(f2);
    let mut transform = builders::window_transform(9);
    transform.track = Some(track(2));
    transform.deform = Some(tr_deform.clone());
    let resolved = transform.at(4_000);
    assert_eq!(resolved.track, None);
    let frames = &resolved.deform.as_ref().unwrap().frames;
    assert_eq!((frames.len(), frames[0].offsets[1]), (1, [0, 20 * UNIT]));
    let mut standing = builders::window_transform(9);
    standing.deform = Some(bent());
    assert!(!standing.is_identity());
    let run = ScenePresentation {
        solid_elements: [0, 1],
        opacity: 1000,
        scale: [1000; 2],
        pivot: [0; 2],
        translation: [0; 2],
        effect: None,
        track: Some(track(2)),
        deform: Some(tr_deform),
    };
    assert_eq!(
        run.at(8_000).deform.unwrap().frames[0].offsets[1],
        [0, 30 * UNIT]
    );

    let mut wobbling = builders::window_transform(9);
    let mut keep = bent();
    keep.keeps_input = true;
    keep.frames.push(keep.frames[0].clone());
    wobbling.deform = Some(keep);
    wobbling.track = Some(track(2));
    assert!(wobbling.takes_input());
    assert!(GpuScene {
        windows: vec![wobbling.clone()],
        ..GpuScene::default()
    }
    .accepts_window_input(9));
    for mutate in [
        (|t: &mut WindowVisualTransform| t.track.as_mut().unwrap().samples[1].opacity = 900)
            as fn(&mut WindowVisualTransform),
        |t| t.scale = [990, 1000],
        |t| t.deform.as_mut().unwrap().keeps_input = false,
    ] {
        let mut denied = wobbling.clone();
        mutate(&mut denied);
        assert!(!denied.takes_input());
        if !denied.deform.as_ref().unwrap().keeps_input {
            assert!(!GpuScene {
                windows: vec![denied],
                ..GpuScene::default()
            }
            .accepts_window_input(9));
        }
    }
    let mut tracked_only = builders::window_transform(9);
    tracked_only.track = Some(track(2));
    assert!(!tracked_only.takes_input() && builders::window_transform(9).takes_input());
}

#[test]
fn deformation_validation_bounds_and_wire_defaults() {
    let mut st = state();
    let mut transform = builders::window_transform(9);
    transform.deform = Some(bent());
    st.appearance.gpu_scene.windows = vec![transform];
    validate_migration(&st, &st).unwrap();
    let refused = |change: fn(&mut WindowVisualTransform)| {
        let mut s = st.clone();
        change(&mut s.appearance.gpu_scene.windows[0]);
        validate_migration(&s, &s).is_err()
    };
    for change in [
        (|t: &mut WindowVisualTransform| t.deform.as_mut().unwrap().lattice = [1, 2])
            as fn(&mut WindowVisualTransform),
        |t| t.deform.as_mut().unwrap().lattice = [MAX_LATTICE_SIDE + 1, 2],
        |t| t.deform.as_mut().unwrap().frame[2] = 0,
        |t| t.deform.as_mut().unwrap().frame[3] = MAX_PRIMITIVE_EXTENT + 1,
        |t| t.deform.as_mut().unwrap().step_micros = MIN_TRACK_STEP_MICROS - 1,
        |t| t.deform.as_mut().unwrap().frames.clear(),
        |t| {
            t.deform.as_mut().unwrap().frames[0].offsets.pop();
        },
        |t| t.deform.as_mut().unwrap().frames[0].shade = vec![0; 5],
        |t| t.deform.as_mut().unwrap().frames[0].shade = vec![1001; 6],
        |t| t.deform.as_mut().unwrap().frames[0].offsets[0][1] = MAX_PRIMITIVE_EXTENT + 1,
        |t| {
            let d = t.deform.as_mut().unwrap();
            d.frames.push(d.frames[0].clone());
        },
        |t| {
            t.track = Some(track(2));
            let d = t.deform.as_mut().unwrap();
            d.frames = vec![d.frames[0].clone(); 4];
        },
        |t| {
            t.track = Some(track(MAX_TRACK_SAMPLES));
            let d = t.deform.as_mut().unwrap();
            d.frames = vec![d.frames[0].clone(); MAX_DEFORMATION_FRAMES + 1];
        },
    ] {
        assert!(refused(change));
    }
    for ok_change in [
        (|t: &mut WindowVisualTransform| {
            t.track = Some(track(2));
            let d = t.deform.as_mut().unwrap();
            d.frames.push(d.frames[0].clone());
        }) as fn(&mut WindowVisualTransform),
        |t| {
            t.track = Some(track(2));
            let d = t.deform.as_mut().unwrap();
            d.frames = vec![d.frames[0].clone(); 3];
        },
    ] {
        assert!(!refused(ok_change));
    }

    let wide = Deformation {
        lattice: [MAX_LATTICE_SIDE; 2],
        frames: vec![
            DeformationFrame {
                offsets: vec![[0, 0]; usize::from(MAX_LATTICE_SIDE).pow(2)],
                shade: Vec::new()
            };
            MAX_DEFORMATION_FRAMES
        ],
        ..bent()
    };
    let run = |solids: u32| ScenePresentation {
        solid_elements: [solids, solids + 1],
        opacity: 1000,
        scale: [1000; 2],
        pivot: [0; 2],
        translation: [0; 2],
        effect: None,
        track: Some(track(MAX_TRACK_SAMPLES)),
        deform: Some(wide.clone()),
    };
    assert!((MAX_SCENE_PRESENTATIONS..2 * MAX_SCENE_PRESENTATIONS)
        .contains(&(MAX_DEFORMATION_POINTS / wide.points())));
    let mut gpu = GpuScene {
        scene_presentations: (0..MAX_SCENE_PRESENTATIONS as u32).map(run).collect(),
        ..GpuScene::default()
    };
    gpu.validate(&[], &[]).unwrap();
    gpu.capture_presentations = (0..MAX_SCENE_PRESENTATIONS as u32).map(run).collect();
    assert!(gpu.validate(&[], &[]).is_err());

    assert!(serde_json::to_value(builders::window_transform(9))
        .unwrap()
        .get("deform")
        .is_none());
    let mut wired = builders::window_transform(9);
    wired.deform = Some(bent());
    let written = serde_json::to_value(&wired).unwrap();
    let d = written.get("deform").unwrap();
    assert!(
        d.get("smooth").is_none()
            && d.get("keeps_input").is_none()
            && d["frames"][0].get("shade").is_none()
    );
    assert_eq!(
        serde_json::from_value::<WindowVisualTransform>(written).unwrap(),
        wired
    );
}

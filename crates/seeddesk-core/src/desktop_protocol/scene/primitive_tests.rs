use super::generation_primitives::{builders, reference::*};
use super::*;
use crate::desktop_protocol::state::state;

const IDENTITY_EFFECT: &str =
    "vec4 seeddesk_window_effect(vec2 point, vec4 colour) { return colour; }";

fn window_effect(progress: u16, frame: [i32; 4], time_ms: u32) -> WindowEffect {
    WindowEffect {
        program: 0,
        parameters: [0; WINDOW_EFFECT_PARAMETER_COUNT],
        more_parameters: [0; WINDOW_EFFECT_MORE_PARAMETER_COUNT],
        progress,
        frame,
        time_ms,
        overlay: None,
    }
}

fn presentation(solid_elements: [u32; 2], opacity: u16) -> ScenePresentation {
    ScenePresentation {
        solid_elements,
        opacity,
        scale: [1000; 2],
        pivot: [0; 2],
        translation: [0; 2],
        effect: None,
        track: None,
        deform: None,
    }
}

fn canvas(pixels: &mut [u8]) -> RgbaCanvas<'_> {
    RgbaCanvas {
        pixels,
        size: [16, 16],
        viewport: rectangle(),
        scale_percent: 100,
    }
}

fn retained_payload(
    scene_id: u32,
    revision: u64,
    active: bool,
    delta_bytes: &[u8],
) -> RetainedScenePayload {
    RetainedScenePayload {
        scene_id,
        revision,
        is_full_reset: active,
        has_active_animations: active,
        delta_bytes: Arc::from(delta_bytes),
    }
}

#[track_caller]
fn effect_change_rejected(state: &DesktopState, change: impl FnOnce(&mut WindowEffect)) -> bool {
    let mut state = state.clone();
    change(
        state.appearance.gpu_scene.windows[0]
            .effect
            .as_mut()
            .expect("an effect"),
    );
    validate_migration(&state, &state).is_err()
}

fn retained_art() -> DesktopState {
    let mut held = state();
    let solid = SolidSceneElement {
        rectangle: rectangle(),
        rgba: [255; 4],
        pointer_opaque: false,
    };
    held.scene = vec![solid.clone(); 3];
    held.capture_scene = vec![solid; 5];
    held.scene_id = scene_identity(&held.scene);
    held.capture_scene_id = scene_identity(&held.capture_scene);
    let value = builders::shaped_box(rectangle(), [255; 4]);
    let gpu = &mut held.appearance.gpu_scene;
    let scene_box = |n| SceneBox {
        solid_elements_before: n,
        value: value.clone(),
        clip: Vec::new(),
    };
    let backdrop = builders::backdrop_blur(value.shape.clone(), 1024, [0; 4]);
    let scene_backdrop = |n| SceneBackdrop {
        solid_elements_before: n,
        value: backdrop.clone(),
        clip: Vec::new(),
    };
    gpu.scene_boxes = vec![scene_box(2)];
    gpu.capture_boxes = vec![scene_box(4)];
    gpu.scene_backdrops = vec![scene_backdrop(2)];
    gpu.capture_backdrops = vec![scene_backdrop(4)];
    gpu.scene_presentations = vec![presentation([0, 2], 500)];
    gpu.capture_presentations = vec![presentation([0, 4], 500)];
    held
}

#[test]
fn retained_scene_indices_deltas_and_payload_bounds() {
    let held = retained_art();
    validate_migration(&held, &held).unwrap();
    let handed = held.for_generation();
    let previous = ComposedOutputs::of(&held);
    let mut answer = handed.clone();
    answer.appearance.cursor.clone_from(&previous.cursor);
    let changes = DesktopChanges::answer(&handed, &answer, &previous);
    assert!(changes.is_empty());
    let mut received = handed;
    serde_json::from_slice::<DesktopChanges>(&serde_json::to_vec(&changes).unwrap())
        .unwrap()
        .write_answer_into(&mut received, &previous)
        .unwrap();
    assert!(received.scene.is_empty() && received.capture_scene.is_empty());
    validate_migration(&held, &received).unwrap();
    received.adopt_unchanged_scene_from(&held);
    assert_eq!(
        (
            &received.scene,
            &received.capture_scene,
            &received.appearance.gpu_scene
        ),
        (&held.scene, &held.capture_scene, &held.appearance.gpu_scene)
    );

    for capture in [false, true] {
        let solids = if capture {
            held.capture_scene.len()
        } else {
            held.scene.len()
        } as u32;
        for kind in ["box", "backdrop", "presentation", "order", "clip", "budget"] {
            let mut bad = held.for_generation();
            bad.appearance.cursor.clone_from(&held.appearance.cursor);
            let gpu = &mut bad.appearance.gpu_scene;
            let (boxes, backdrops, presentations) = if capture {
                (
                    &mut gpu.capture_boxes,
                    &mut gpu.capture_backdrops,
                    &mut gpu.capture_presentations,
                )
            } else {
                (
                    &mut gpu.scene_boxes,
                    &mut gpu.scene_backdrops,
                    &mut gpu.scene_presentations,
                )
            };
            match kind {
                "box" => boxes[0].solid_elements_before = solids + 1,
                "backdrop" => backdrops[0].solid_elements_before = solids + 1,
                "presentation" => presentations[0].solid_elements[1] = solids + 1,
                "order" => boxes.push(SceneBox {
                    solid_elements_before: 0,
                    ..boxes[0].clone()
                }),
                "clip" => boxes[0].clip = vec![rectangle(); 2],
                "budget" => *boxes = vec![boxes[0].clone(); MAX_SHAPED_BOXES + 1],
                _ => unreachable!(),
            }
            assert!(
                validate_migration(&held, &bad).is_err(),
                "capture={capture}, {kind}"
            );
        }
        let mut renamed = held.for_generation();
        renamed
            .appearance
            .cursor
            .clone_from(&held.appearance.cursor);
        if capture {
            renamed.capture_scene_id ^= 1;
        } else {
            renamed.scene_id ^= 1;
        }
        assert!(validate_migration(&held, &renamed).is_err());
    }

    let before = state();
    assert!(!serde_json::to_string(&before.appearance)
        .unwrap()
        .contains("gpu_scene"));
    let mut after = before.clone();
    after
        .appearance
        .gpu_scene
        .scene
        .push(ScenePrimitive::Box(builders::shaped_box(
            rectangle(),
            [125, 60, 90, 255],
        )));
    let encoded = serde_json::to_string(&DesktopChanges::request(&before, &after)).unwrap();
    assert!(encoded.contains("gpu_scene"));
    let mut rebuilt = before;
    serde_json::from_str::<DesktopChanges>(&encoded)
        .unwrap()
        .write_request_into(&mut rebuilt)
        .unwrap();
    assert_eq!(rebuilt.appearance.gpu_scene, after.appearance.gpu_scene);
    assert!(
        !serde_json::to_string(&DesktopChanges::request(&after, &after))
            .unwrap()
            .contains("gpu_scene")
    );

    let payload = retained_payload(1, 7, true, &[1, 2, 3, 4]);
    let mut scene = GpuScene::default();
    assert!(!serde_json::to_string(&scene)
        .unwrap()
        .contains("retained_scene"));
    scene.retained_scene = Some(payload.clone());
    assert_eq!(
        serde_json::from_value::<GpuScene>(serde_json::to_value(&scene).unwrap())
            .unwrap()
            .retained_scene,
        Some(payload)
    );
    let mut st = state();
    st.appearance.gpu_scene = scene;
    validate_migration(&st, &st).unwrap();
    for invalid in [
        retained_payload(1, 1, false, &[]),
        retained_payload(0, 1, false, &[9]),
    ] {
        let mut bad = st.clone();
        bad.appearance.gpu_scene.retained_scene = Some(invalid);
        assert!(validate_migration(&bad, &bad).is_err());
    }
}

fn rectangle() -> SceneRect {
    SceneRect::from_logical(Rect {
        x: 0,
        y: 0,
        width: 16,
        height: 16,
    })
}

#[test]
fn gpu_scene_primitives_shader_and_texture_limits() {
    let mut st = state();
    let mut value = builders::shaped_box(rectangle(), [255; 4]);
    value.shape.corners = [
        BoxCorner::Radius(4 * 1024),
        BoxCorner::Cut(4 * 1024),
        BoxCorner::Scoop(4 * 1024),
        BoxCorner::Square,
    ];
    st.appearance.gpu_scene.scene = vec![ScenePrimitive::Box(value.clone())];
    st.appearance.gpu_scene.windows = vec![builders::window_transform(9)];
    validate_migration(&st, &st).unwrap();
    st.appearance.gpu_scene.windows[0].window = 10;
    assert!(validate_migration(&st, &st).is_err());
    st.appearance.gpu_scene.windows.clear();
    st.appearance.gpu_scene.scene = vec![ScenePrimitive::Box(value.clone()); MAX_SHAPED_BOXES + 1];
    assert!(validate_migration(&st, &st).is_err());

    let blur = builders::backdrop_blur(value.shape.clone(), MAX_BLUR_RADIUS, [0; 4]);
    let invalid_scenes: [Vec<ScenePrimitive>; 6] = [
        vec![ScenePrimitive::Box({
            let mut v = value.clone();
            v.shape.corners[0] = BoxCorner::Radius(9 * 1024);
            v
        })],
        vec![ScenePrimitive::Box({
            let mut v = value.clone();
            v.shape.corners[0] = BoxCorner::Square;
            v.fill = BoxFill::Linear {
                start: [0, 0],
                end: [0, 0],
                colors: [[255; 4]; 2],
            };
            v
        })],
        vec![ScenePrimitive::Box({
            let mut v = value.clone();
            v.shape.corners[0] = BoxCorner::Square;
            v.fill = BoxFill::Radial {
                center: [512; 2],
                radius: 0,
                colors: [[255; 4]; 2],
            };
            v
        })],
        vec![ScenePrimitive::Backdrop(blur.clone()); MAX_BACKDROP_REGIONS + 1],
        vec![ScenePrimitive::Backdrop(BackdropBlur {
            blur_radius: MAX_BLUR_RADIUS + 1,
            ..blur
        })],
        vec![ScenePrimitive::Box({
            let mut v = value;
            v.shape.corners[0] = BoxCorner::Square;
            v.fill = BoxFill::Solid { rgba: [255; 4] };
            v.shape.rectangle.x = i32::MAX;
            v
        })],
    ];
    for scene in invalid_scenes {
        st.appearance.gpu_scene.scene = scene;
        assert!(validate_migration(&st, &st).is_err());
    }

    let mut scene = GpuScene {
        effect: Some(builders::full_screen_effect(
            "vec4 seeddesk_effect(vec2 uv, vec4 c) { return c; }",
            [0; 16],
        )),
        ..GpuScene::default()
    };
    scene.validate(&[], &[]).unwrap();
    assert!(scene
        .validate_texture_budget(
            &[Rect {
                x: 0,
                y: 0,
                width: 16000,
                height: 16000
            }],
            &[]
        )
        .is_err());
    for bad_src in ["a".repeat(MAX_EFFECT_SOURCE_BYTES + 1), "a\0b".into()] {
        scene.effect.as_mut().unwrap().source = bad_src;
        assert!(scene.validate(&[], &[]).is_err());
    }
}

fn sample(opacity: u16, scale: u32, translation: i32, progress: u16) -> PresentationSample {
    PresentationSample {
        opacity,
        scale: [scale; 2],
        translation: [translation, -translation],
        progress,
    }
}

fn track() -> PresentationTrack {
    PresentationTrack {
        id: 7,
        step_micros: 8_000,
        samples: vec![
            sample(0, 500, 0, 0),
            sample(500, 900, 100, 400),
            sample(1000, 1000, 101, 1000),
        ],
    }
}

#[test]
fn window_effects_tracks_interpolation_and_validation() {
    let mut st = state();
    let mut tr = builders::window_transform(9);
    tr.effect = Some(window_effect(500, [0, 0, 64 * 1024, 48 * 1024], 0));
    assert!(!tr.is_identity());
    st.appearance.gpu_scene.windows = vec![tr];
    assert!(validate_migration(&st, &st).is_err());
    st.appearance.gpu_scene.window_effects = vec![IDENTITY_EFFECT.into()];
    validate_migration(&st, &st).unwrap();
    for mutate in [
        (|e: &mut WindowEffect| e.program = 1) as fn(&mut WindowEffect),
        |e| e.progress = 1001,
        |e| e.frame[2] = 0,
        |e| e.frame[0] = i32::MAX,
    ] {
        assert!(effect_change_rejected(&st, mutate));
    }
    for effects in [
        vec!["void main() {}".into()],
        vec!["a".into(); MAX_WINDOW_EFFECTS + 1],
    ] {
        let mut sources = st.clone();
        sources.appearance.gpu_scene.window_effects = effects;
        assert!(validate_migration(&sources, &sources).is_err());
    }
    let written = serde_json::to_value(builders::window_transform(9)).unwrap();
    assert!(written.get("effect").is_none() && written.get("track").is_none());
    assert!(!serde_json::to_string(&GpuScene::default())
        .unwrap()
        .contains("window_effects"));

    let legacy_json = serde_json::json!({"program": 0, "parameters": [1, 2, 3, 4, 5, 6, 7, 8], "progress": 250, "frame": [0, 0, 1024, 1024]});
    let effect: WindowEffect = serde_json::from_value(legacy_json.clone()).unwrap();
    assert_eq!(
        (effect.more_parameters, effect.time_ms, effect.overlay),
        ([0; WINDOW_EFFECT_MORE_PARAMETER_COUNT], 0, None)
    );
    assert_eq!(serde_json::to_value(&effect).unwrap(), legacy_json);

    let mut ov = state();
    let mut ov_tr = builders::window_transform(9);
    ov_tr.effect = Some(WindowEffect {
        more_parameters: [9; WINDOW_EFFECT_MORE_PARAMETER_COUNT],
        time_ms: MAX_WINDOW_EFFECT_TIME_MS,
        overlay: Some([0, 96 * 1024, 0, MAX_WINDOW_OVERLAY_MARGIN * 1024]),
        ..effect
    });
    ov.appearance.gpu_scene.windows = vec![ov_tr];
    ov.appearance.gpu_scene.window_effects = vec![IDENTITY_EFFECT.into()];
    assert!(validate_migration(&ov, &ov).is_err());
    ov.appearance.gpu_scene.window_effects = vec![format!(
        "{IDENTITY_EFFECT}\nvec4 seeddesk_window_overlay(vec2 point) {{ return vec4(0.0); }}"
    )];
    validate_migration(&ov, &ov).unwrap();
    for mutate in [
        (|e: &mut WindowEffect| e.time_ms = MAX_WINDOW_EFFECT_TIME_MS + 1) as fn(&mut WindowEffect),
        |e| e.overlay = Some([-1, 0, 0, 0]),
        |e| e.overlay = Some([0, (MAX_WINDOW_OVERLAY_MARGIN + 1) * 1024, 0, 0]),
    ] {
        assert!(effect_change_rejected(&ov, mutate));
    }
    assert!(!effect_change_rejected(&ov, |e| e.overlay = None));

    let mut clocked = builders::window_transform(9);
    clocked.effect = Some(window_effect(0, [0, 0, 1024, 1024], 40));
    clocked.track = Some(track());
    for (elapsed, expected_ms) in [
        (0, 40),
        (8_000, 48),
        (12_500, 52),
        (16_000, 56),
        (90_000, 56),
    ] {
        assert_eq!(clocked.at(elapsed).effect.unwrap().time_ms, expected_ms);
    }
    assert!((clocked.at(8_000).effect.unwrap().seconds() - 0.048).abs() < 1e-6);

    let t = track();
    assert_eq!(
        (t.duration_micros(), t.finished(15_999), t.finished(16_000)),
        (16_000, false, true)
    );
    assert_eq!(
        (
            t.at(0),
            t.at(8_000),
            t.at(4_000),
            t.at(16_000),
            t.at(u64::MAX)
        ),
        (
            t.samples[0],
            t.samples[1],
            sample(250, 700, 50, 200),
            t.samples[2],
            t.samples[2]
        )
    );
    assert_eq!(
        t.at(12_000),
        PresentationSample {
            opacity: 750,
            scale: [950, 950],
            translation: [101, -101],
            progress: 700
        }
    );
    assert_eq!(t.at(2_000).opacity, 125);
    let one = PresentationTrack {
        samples: vec![sample(300, 1000, 0, 0)],
        ..t.clone()
    };
    assert_eq!(
        (one.duration_micros(), one.finished(0), one.at(5_000)),
        (0, true, one.samples[0])
    );

    let mut resolved_src = builders::window_transform(9);
    resolved_src.pivot = [10, 20];
    resolved_src.effect = Some(WindowEffect {
        parameters: [3; WINDOW_EFFECT_PARAMETER_COUNT],
        ..window_effect(0, [0, 0, 64 * 1024, 48 * 1024], 0)
    });
    resolved_src.track = Some(t.clone());
    assert!(!resolved_src.is_identity());
    let resolved = resolved_src.at(8_000);
    assert_eq!(
        (
            resolved.track,
            resolved.opacity,
            resolved.scale,
            resolved.translation,
            resolved.pivot
        ),
        (None, 500, [900, 900], [100, -100], [10, 20])
    );
    let eff = resolved.effect.unwrap();
    assert_eq!(
        (eff.progress, eff.parameters),
        (400, [3; WINDOW_EFFECT_PARAMETER_COUNT])
    );
    let run = ScenePresentation {
        pivot: [5, 5],
        track: Some(t.clone()),
        ..presentation([2, 6], 1000)
    }
    .at(16_000);
    assert_eq!(
        (run.solid_elements, run.track, run.opacity, run.scale),
        ([2, 6], None, 1000, [1000, 1000])
    );
    let standing = builders::window_transform(9);
    assert_eq!(standing.at(1_000), standing);

    let mut tracked_state = state();
    let mut tracked_tr = builders::window_transform(9);
    tracked_tr.track = Some(t.clone());
    tracked_state.appearance.gpu_scene.windows = vec![tracked_tr];
    validate_migration(&tracked_state, &tracked_state).unwrap();
    let bad_tracks: [fn(&mut PresentationTrack); 9] = [
        |tr| tr.step_micros = MIN_TRACK_STEP_MICROS - 1,
        |tr| tr.step_micros = MAX_TRACK_STEP_MICROS + 1,
        |tr| tr.samples.clear(),
        |tr| tr.samples = vec![sample(0, 1000, 0, 0); MAX_TRACK_SAMPLES + 1],
        |tr| tr.samples[1].opacity = 1001,
        |tr| tr.samples[1].progress = 1001,
        |tr| tr.samples[1].scale[0] = 0,
        |tr| tr.samples[1].scale[1] = 8001,
        |tr| tr.samples[1].translation[0] = MAX_PRIMITIVE_EXTENT + 1,
    ];
    for mutate in bad_tracks {
        let mut bad = tracked_state.clone();
        mutate(bad.appearance.gpu_scene.windows[0].track.as_mut().unwrap());
        assert!(validate_migration(&bad, &bad).is_err());
    }
    let mut gpu = GpuScene {
        scene_presentations: vec![ScenePresentation {
            effect: Some(window_effect(0, [0, 0, 1024, 1024], 0)),
            track: Some(t),
            ..presentation([0, 1], 1000)
        }],
        ..GpuScene::default()
    };
    assert!(gpu.validate(&[], &[]).is_err());
    gpu.window_effects = vec![IDENTITY_EFFECT.into()];
    gpu.validate(&[], &[]).unwrap();
    gpu.scene_presentations[0]
        .track
        .as_mut()
        .unwrap()
        .step_micros = 0;
    assert!(gpu.validate(&[], &[]).is_err());
}

#[test]
fn reference_renderer_box_blur_transform_and_effect() {
    let mut pixels = vec![0; 16 * 16 * 4];
    let mut value = builders::shaped_box(rectangle(), [255, 0, 0, 255]);
    value.fill = BoxFill::Linear {
        start: [0, 0],
        end: [1024, 0],
        colors: [[255, 0, 0, 255], [0, 0, 255, 255]],
    };
    value.shape.corners = [
        BoxCorner::Radius(4 * 1024),
        BoxCorner::Cut(4 * 1024),
        BoxCorner::Scoop(4 * 1024),
        BoxCorner::Square,
    ];
    value.border_width = 1024;
    value.border_rgba = [0, 255, 0, 255];
    draw_shaped_box(&mut canvas(&mut pixels), &value).unwrap();
    assert_eq!(
        (
            &pixels[0..4],
            &pixels[15 * 4..16 * 4],
            &pixels[(8 * 16) * 4..][..4],
            &pixels[(8 * 16 + 8) * 4..][..4]
        ),
        (
            &[0; 4][..],
            &[0; 4][..],
            &[0, 255, 0, 255][..],
            &[120, 0, 135, 255][..]
        )
    );

    pixels.fill(255);
    let original = pixels.clone();
    let blur = builders::backdrop_blur(
        BoxShape {
            rectangle: rectangle(),
            corners: [BoxCorner::Square; 4],
        },
        4 * 1024,
        [0; 4],
    );
    draw_backdrop_blur(&mut canvas(&mut pixels), &blur).unwrap();
    assert_eq!(pixels, original);
    pixels.fill(0);
    let mut transform = builders::window_transform(1);
    transform.scale = [500; 2];
    transform.translation = [4 * 1024; 2];
    draw_window_transform(
        &mut canvas(&mut pixels),
        &original,
        [16, 16],
        rectangle(),
        &transform,
    )
    .unwrap();
    assert_eq!(
        (&pixels[0..4], &pixels[(8 * 16 + 8) * 4..][..4]),
        (&[0; 4][..], &[255; 4][..])
    );
    let uniforms = EffectUniforms {
        time_seconds: 0.0,
        output_size: [16.0; 2],
        pointer: [0.0; 2],
        parameters: [0.0; 16],
    };
    draw_full_screen_effect(&mut canvas(&mut pixels), &uniforms, |_, c, _| {
        [1.0 - c[0], c[1], c[2], c[3]]
    })
    .unwrap();
    assert_eq!(&pixels[(8 * 16 + 8) * 4..][..4], &[0, 255, 255, 255]);
}

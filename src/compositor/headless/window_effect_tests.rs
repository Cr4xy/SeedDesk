//! The window effects a theme can name, compiled by the broker and drawn over
//! a real client's window by its own GLES renderer, held against the
//! evaluator written beside each effect's GLSL — the arithmetic the shell
//! draws a window's title bar through.
use super::*;
use crate::desktop_protocol::{GpuScene, WindowEffect};
use crate::generation_primitives::builders;
use seeddesk_ui::appearance::window_effect::{self, Effect, Kind};

const OUTPUT: &str = "Virtual-1";

fn adopt(session: &mut HeadlessSession, scene: GpuScene) -> Result<()> {
    session.adopt_gpu_scene(scene)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Plain,
    Cropped,
    /// Inside a morph's program, cut to its reach while it holds.
    Morph,
}

fn effects() -> Vec<Effect> {
    let read = |value: serde_json::Value| -> Effect {
        serde_json::from_value(value).expect("a library effect")
    };
    let effects = vec![
        read(serde_json::json!({ "name": "burn", "parameters": {
            "ember": "#ffb347", "scorch": "#3a2414", "edge": 0.14, "grain": 36 } })),
        read(serde_json::json!({ "name": "wipe", "parameters": {
            "direction": 2, "edge": "#ffe8b0", "glow": 0.7, "width": 40, "shade": 0.4 } })),
        read(serde_json::json!({ "name": "hologram", "parameters": {
            "tint": "#5ee6ff", "bands": 6, "strength": 0.8, "edge": 24 } })),
        read(serde_json::json!({ "name": "slices", "parameters": {
            "height": 12, "spread": 0.5, "glow": "#9af4ff", "fringe": 20 } })),
        read(serde_json::json!({ "name": "glitch", "parameters": {
            "width": 40, "height": 14, "tint": "#ff3df0", "jitter": 0.6 } })),
        read(serde_json::json!({ "name": "materialise", "parameters": {
            "glow": "#c8fbff", "grain": 6, "edge": 0.25 } })),
        read(serde_json::json!({ "name": "fold", "parameters": {
            "across": 3, "down": 2, "shade": 0.45, "crease": "#7a6a55" } })),
        read(serde_json::json!({ "name": "prism", "parameters": {
            "sapphire": "#3f7cff", "ruby": "#e84878", "gold": "#ffd566",
            "shard": 36, "dispersion": 0, "lead": 2.4, "glint": 0.7, "spread": 0.6 } })),
    ];
    assert_eq!(
        effects.iter().map(|effect| effect.kind).collect::<Vec<_>>(),
        Kind::ALL,
        "every effect of the library is drawn here"
    );
    effects
}

/// A picture with edges and colours of every kind, so every branch of an
/// effect meets ground it can change.
fn picture(width: i32, height: i32) -> Vec<u8> {
    let colours = [
        [240, 236, 228, 255],
        [24, 22, 30, 255],
        [210, 52, 48, 255],
        [44, 190, 96, 255],
        [48, 92, 224, 255],
        [246, 206, 52, 255],
    ];
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let index = ((x / 37 + y / 29 + (x % 5 == 0) as i32) % 6) as usize;
            pixels.extend_from_slice(&colours[index]);
        }
    }
    pixels
}

#[test]
fn every_window_effect_the_broker_compiles_draws_what_its_evaluator_draws() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    session.move_pointer(point(790.0, 590.0));
    let (mut client, window) = session.open_window("Effected", (320, 240));
    let id = session.window_id("Effected");
    let content = session.client_rectangle(id);
    let (width, height) = client.buffer_size(window);
    let drawn = picture(width, height);
    client.draw_rgba(&mut session, window, &drawn);
    // What stands under the window, as the broker draws it there: the window
    // drawn through a program that leaves all of it out.
    let frame = [content.x, content.y, content.width, content.height].map(|value| value * 1024);
    let mut hidden = builders::window_transform(id);
    hidden.effect = Some(WindowEffect {
        program: 0,
        parameters: [0; 8],
        more_parameters: [0; 8],
        progress: 0,
        frame,
        time_ms: 0,
        overlay: None,
    });
    adopt(
        &mut session,
        GpuScene {
            windows: vec![hidden],
            window_effects: vec![
                "vec4 seeddesk_window_effect(vec2 point, vec4 colour) {\n    return vec4(0.0);\n}\n"
                    .into(),
            ],
            ..GpuScene::default()
        },
    )
    .expect("the broker compiles a program leaving the window out");
    let bare = session.render_output(OUTPUT);
    let mut cases = Vec::new();
    for effect in effects() {
        cases.push((Some(effect), Mode::Plain));
        cases.push((Some(effect), Mode::Cropped));
        if effect.kind.slots() <= window_effect::MORPH_SLOTS {
            cases.push((Some(effect), Mode::Morph));
        }
    }
    cases.push((None, Mode::Morph));
    // How far a holding morph's frame reaches: the place it stood.
    let reach = [0.7, 0.8];
    // An unfolding morph: across at once, then down.
    let stagger = [0.0, 0.4];
    for (effect, mode) in cases {
        let source = match (effect, mode) {
            (Some(effect), Mode::Plain) => effect.source(),
            (Some(effect), Mode::Cropped) => effect.cropped_source(),
            (effect, _) => window_effect::morph_source(effect, stagger),
        };
        let fixed = effect.map_or([0; window_effect::PARAMETER_SLOTS], Effect::fixed);
        let mut parameters = [0; 8];
        parameters.copy_from_slice(&fixed[..8]);
        let mut more_parameters = [0; 8];
        more_parameters.copy_from_slice(&fixed[8..]);
        if mode == Mode::Morph {
            parameters[6] = (reach[0] * window_effect::FIXED_POINT) as i32;
            parameters[7] = (reach[1] * window_effect::FIXED_POINT) as i32;
        }
        let progresses: &[u16] = if mode == Mode::Morph {
            // Holding, from as drawn to its far end, then travelling back.
            &[0, 200, 498, 500, 700, 1_000]
        } else {
            &[0, 150, 400, 650, 900, 1_000]
        };
        let cropped = mode == Mode::Cropped;
        for &progress in progresses {
            {
                // A cropped effect is drawn over a frame the window overruns,
                // as a morph's hold crops a window drawn larger than it stood.
                let frame = if cropped {
                    Rect {
                        width: content.width - 60,
                        height: content.height - 40,
                        ..content
                    }
                } else {
                    content
                };
                let mut visual = builders::window_transform(id);
                visual.effect = Some(WindowEffect {
                    program: 0,
                    parameters,
                    more_parameters,
                    progress,
                    frame: [frame.x, frame.y, frame.width, frame.height].map(|value| value * 1024),
                    time_ms: 0,
                    overlay: None,
                });
                adopt(
                    &mut session,
                    GpuScene {
                        windows: vec![visual],
                        window_effects: vec![source.clone()],
                        ..GpuScene::default()
                    },
                )
                .unwrap_or_else(|error| {
                    panic!("the broker compiles {effect:?} {mode:?}: {error:#}")
                });
                let shown = session.render_output(OUTPUT);
                let frame_size = [frame.width as f32, frame.height as f32];
                let mut apart = 0;
                let mut first = None;
                for y in 0..content.height {
                    for x in 0..content.width {
                        let at = |pixels: &[u8]| {
                            let index = ((y * width + x) * 4) as usize;
                            [0, 1, 2, 3].map(|channel| f32::from(pixels[index + channel]) / 255.0)
                        };
                        let point = [
                            (x as f32 + 0.5) / frame_size[0],
                            (y as f32 + 0.5) / frame_size[1],
                        ];
                        let colour = at(&drawn);
                        let progress = f32::from(progress) / 1_000.0;
                        let evaluated = match (effect, mode) {
                            (_, Mode::Morph) => window_effect::morph_apply(
                                effect, stagger, reach, point, frame_size, progress, colour,
                            ),
                            (Some(effect), Mode::Cropped) => window_effect::cropped(
                                point,
                                effect.apply(point, frame_size, progress, colour),
                            ),
                            (Some(effect), _) => effect.apply(point, frame_size, progress, colour),
                            (None, _) => colour,
                        };
                        let evaluated = evaluated.map(|channel| channel.clamp(0.0, 1.0));
                        let (sx, sy) = ((content.x + x) as u32, (content.y + y) as u32);
                        let under = bare.pixel(sx, sy).map(|channel| f32::from(channel) / 255.0);
                        // Translucent window-effect pixels compose over the
                        // desktop in linear light, as `window_effect_engine_tests`
                        // verifies for partial alpha.
                        let over = srgb_premul_to_linear(evaluated);
                        let below = srgb_premul_to_linear([under[0], under[1], under[2], 1.0]);
                        let expected = [0, 1, 2].map(|channel| {
                            let linear = over[channel] + below[channel] * (1.0 - over[3]);
                            (linear_to_srgb(linear.clamp(0.0, 1.0)) * 255.0)
                                .round()
                                .clamp(0.0, 255.0) as u8
                        });
                        let actual = shown.pixel(sx, sy);
                        if (0..3).any(|channel| actual[channel].abs_diff(expected[channel]) > 3) {
                            apart += 1;
                            first.get_or_insert(((x, y), actual, expected));
                        }
                    }
                }
                // Allow <=0.1% pixel difference for float threshold rounding between GPU and
                // evaluator.
                let pixels = content.width * content.height;
                if apart * 1_000 > pixels {
                    if let Some(directory) = std::env::var_os(seeddesk_test_seal::FRAME_DIRECTORY) {
                        let directory = PathBuf::from(directory);
                        fs::create_dir_all(&directory).expect("the pictures' directory");
                        seeddesk_atomic_file::write(
                            directory.join("window-effect-apart.png"),
                            crate::png::encode_rgba(
                                shown.identity.width,
                                shown.identity.height,
                                &shown.pixels,
                            )
                            .expect("a picture"),
                        )
                        .expect("the picture is written");
                    }
                }
                assert!(
                    apart * 1_000 <= pixels,
                    "{effect:?} ({mode:?}) at progress {progress} draws {apart} of {pixels} \
                     pixels apart from its evaluator; the first, as (place, drawn, evaluated): \
                     {first:?}"
                );
            }
        }
    }
    let _ = &mut client;
}

fn srgb_premul_to_linear(colour: [f32; 4]) -> [f32; 4] {
    let decode = |channel: f32| {
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    let alpha = colour[3];
    if alpha <= 0.0 {
        return [0.0; 4];
    }
    [
        decode(colour[0] / alpha) * alpha,
        decode(colour[1] / alpha) * alpha,
        decode(colour[2] / alpha) * alpha,
        alpha,
    ]
}

fn linear_to_srgb(channel: f32) -> f32 {
    if channel <= 0.003_130_8 {
        channel * 12.92
    } else {
        1.055 * channel.powf(1.0 / 2.4) - 0.055
    }
}

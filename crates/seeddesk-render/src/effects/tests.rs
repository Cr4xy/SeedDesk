//! The built-in effects' shaders, their CPU mirrors against the appearance
//! library's reference arithmetic, and their builders.

use super::*;

#[test]
fn every_built_in_effect_validates_and_compiles_to_spirv_and_glsl_es_300() {
    for effect in BuiltinEffect::ALL {
        let compiled =
            compile(effect, None).unwrap_or_else(|error| panic!("{}: {error:#}", effect.name()));
        assert_eq!(compiled.spirv[0], 0x0723_0203, "{}", effect.name());
        let stages: Vec<_> = compiled
            .glsl_es
            .iter()
            .map(|entry| (entry.name.as_str(), entry.gl_shader_kind))
            .collect();
        assert_eq!(
            stages,
            [
                (effect.vertex_entry(), glow::VERTEX_SHADER),
                (effect.fragment_entry(), glow::FRAGMENT_SHADER)
            ],
            "{}",
            effect.name()
        );
        for entry in &compiled.glsl_es {
            assert!(
                entry.source.starts_with("#version 300 es"),
                "{}",
                effect.name()
            );
        }
    }
}

use std::collections::BTreeMap;

use seeddesk_appearance::appearance::effect::{self as screen_library, Layer, Value};
use seeddesk_appearance::appearance::living_background::{
    self as background_library, Surroundings,
};
use seeddesk_appearance::appearance::theme::Color;
use seeddesk_appearance::appearance::window_deform::Lattice;
use seeddesk_appearance::appearance::window_effect::{
    Effect, Kind as WindowKind, Moment, ParameterKind, Written,
};
use seeddesk_scene::{FrameEvalContext, NodeId, NodeKind, RectF, SceneNode, SceneTree, SurfaceId};

use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::test_support::{
    external_surface_node, held_background_renderer, renderer_on, scene_of, TIERS,
};
use crate::RenderTier;

fn pattern(width: u32, height: u32, translucent: bool) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            rgba.extend_from_slice(&[
                ((x * 37 + y * 11) % 256) as u8,
                ((x * 7 + y * 53 + 40) % 256) as u8,
                ((x * x + y * 3 + 90) % 256) as u8,
                if translucent {
                    (128 + (x * 13 + y * 29) % 128) as u8
                } else {
                    255
                },
            ]);
        }
    }
    rgba
}

const PATTERN: SurfaceId = SurfaceId(41);
const WINDOW: SurfaceId = SurfaceId(42);

#[track_caller]
fn scene(nodes: Vec<NodeKind>) -> SceneTree {
    let children = nodes
        .into_iter()
        .enumerate()
        .map(|(index, kind)| SceneNode::new(NodeId(10 + index as u64), kind))
        .collect();
    scene_of(0x0E1F_0001, 1, children)
}

fn backdrop(width: u32, height: u32) -> NodeKind {
    let rect = RectF::new(0.0, 0.0, width as f32, height as f32);
    external_surface_node(1, PATTERN, rect, rect, 1.0).kind
}

#[track_caller]
fn renderer(tier: RenderTier, overrides: AccessibilityOverrides) -> SceneRenderer {
    renderer_on(
        tier,
        SceneRendererConfig {
            accessibility: overrides,
            // These tests compare whole frames: pipelines build on first use.
            pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
            ..SceneRendererConfig::default()
        },
    )
}

#[track_caller]
fn cpu(overrides: AccessibilityOverrides) -> SceneRenderer {
    renderer(RenderTier::Cpu, overrides)
}

fn draw(
    renderer: &mut SceneRenderer,
    nodes: Vec<NodeKind>,
    viewport: [u32; 2],
    seconds: f64,
    progress: f32,
) -> Vec<u8> {
    draw_at_ns(renderer, nodes, viewport, (seconds * 1e9) as u64, progress)
}

fn draw_at_ns(
    renderer: &mut SceneRenderer,
    nodes: Vec<NodeKind>,
    viewport: [u32; 2],
    present_time_ns: u64,
    progress: f32,
) -> Vec<u8> {
    let [width, height] = viewport;
    renderer
        .register_external_surface(
            PATTERN,
            width,
            height,
            pattern(width, height, false),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
    renderer
        .register_external_surface(
            WINDOW,
            40,
            30,
            pattern(40, 30, true),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
    let mut ctx = FrameEvalContext {
        present_time_ns,
        ..FrameEvalContext::default()
    };
    ctx.transition_progress.insert(WINDOW.0, progress);
    renderer.invalidate_frame();
    renderer
        .render_scene(&scene(nodes), &ctx, viewport)
        .unwrap()
        .pixels
}

fn byte(channel: f32) -> u8 {
    (channel.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn largest_difference(a: &[u8], b: &[u8], width: u32) -> (u8, usize, usize) {
    assert_eq!(a.len(), b.len());
    let mut worst = (0, 0, 0);
    for (index, (x, y)) in a.iter().zip(b).enumerate() {
        let difference = x.abs_diff(*y);
        if difference > worst.0 {
            let pixel = index / 4;
            worst = (difference, pixel % width as usize, pixel / width as usize);
        }
    }
    worst
}

/// The straight colour of `rgba` at texel position `p`, mixed bilinearly
/// as the shared WGSL `bilinear` mixes it.
fn picture_at(rgba: &[u8], size: [u32; 2], p: [f32; 2], premultiplied: bool) -> [f32; 4] {
    let texels: Vec<[f32; 4]> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| px.map(|c| f32::from(c) / 255.0))
        .collect();
    Texels {
        width: size[0],
        height: size[1],
        texels: &texels,
    }
    .bilinear(p, premultiplied)
}

fn layer(name: &str, values: &[(&str, f64)], colours: &[(&str, Color)]) -> Layer {
    let mut parameters: BTreeMap<String, Value> = values
        .iter()
        .map(|(k, v)| ((*k).to_owned(), Value::Number(*v)))
        .collect();
    for (k, c) in colours {
        parameters.insert((*k).to_owned(), Value::Colour(*c));
    }
    Layer {
        name: name.to_owned(),
        parameters,
    }
}

/// Every screen layer the tests draw: each effect's gallery example, and
/// the moving ones in motion.
fn screen_layers() -> Vec<Layer> {
    let mut layers: Vec<Layer> = screen_library::LIBRARY
        .iter()
        .map(|definition| screen_library::example(definition.name).unwrap())
        .collect();
    layers.push(layer(
        "scanlines",
        &[("strength", 0.3), ("period", 4.0), ("speed", 6.0)],
        &[],
    ));
    layers.push(layer(
        "grain",
        &[("strength", 0.12), ("size", 2.0), ("speed", 2.0)],
        &[],
    ));
    layers.push(layer(
        "vignette",
        &[("strength", 0.6), ("radius", 0.1), ("softness", 0.4)],
        &[("colour", Color::rgb(40, 0, 90))],
    ));
    layers.push(layer("aberration", &[("offset", 2.0)], &[]));
    layers.push(layer("crt", &[("curvature", 0.2), ("glow", 0.3)], &[]));
    layers
}

#[test]
fn every_screen_layer_on_the_cpu_matches_the_appearance_reference_within_two_levels() {
    let viewport = [48, 32];
    let size = [48.0, 32.0];
    let seconds = 0.7;
    let picture = pattern(48, 32, false);
    let mut renderer = cpu(AccessibilityOverrides::default());
    for layer in screen_layers() {
        let layers = std::slice::from_ref(&layer);
        let nodes =
            screen::screen_effect_nodes(layers, false, RectF::new(0.0, 0.0, 48.0, 32.0)).unwrap();
        assert_eq!(nodes.len(), 1);
        let mut all = vec![backdrop(48, 32)];
        all.extend(nodes);
        let drawn = draw(&mut renderer, all, viewport, seconds, 1.0);
        let program = screen_library::program(layers, false).unwrap().unwrap();
        let uniforms = screen_library::Uniforms {
            time_seconds: seconds as f32,
            output_size: size,
        };
        let sample =
            |uv: [f32; 2]| picture_at(&picture, [48, 32], [uv[0] * 48.0, uv[1] * 32.0], false);
        let mut expected = Vec::new();
        for y in 0..32 {
            for x in 0..48 {
                let idx = (y * 48 + x) * 4;
                let composed = [0, 1, 2, 3].map(|i| f32::from(picture[idx + i]) / 255.0);
                let uv = [(x as f32 + 0.5) / 48.0, (y as f32 + 0.5) / 32.0];
                let shown = program.evaluate(uv, composed, &uniforms, &sample);
                expected.extend(shown.map(byte));
            }
        }
        let (difference, x, y) = largest_difference(&drawn, &expected, 48);
        assert!(
            difference <= 2,
            "{} differs by {difference} at {x},{y}",
            layer.name
        );
    }
}

#[test]
fn a_moving_screen_layer_runs_as_smoothly_after_days_of_uptime_as_after_boot() {
    // Simulates 144 Hz frames of 6 row/s scanlines after 6 days of uptime: verifies frames match
    // the same hour-long shader-clock reading rather than jumping in 62.5 ms steps from raw uptime
    // f32 precision loss.
    let viewport = [48, 32];
    let rolling = layer(
        "scanlines",
        &[("strength", 0.5), ("period", 4.0), ("speed", 6.0)],
        &[],
    );
    let nodes = || {
        let mut all = vec![backdrop(48, 32)];
        all.extend(
            screen::screen_effect_nodes(
                std::slice::from_ref(&rolling),
                false,
                RectF::new(0.0, 0.0, 48.0, 32.0),
            )
            .unwrap(),
        );
        all
    };
    let mut renderer = cpu(AccessibilityOverrides::default());
    let six_days_ns = 6 * 86_400 * 1_000_000_000u64;
    let interval_ns = 1_000_000_000_000 / 144_000;
    let mut frames_differ = false;
    let mut previous: Option<Vec<u8>> = None;
    for frame in 0..12u64 {
        let since_boot = 700_000_000 + frame * interval_ns;
        let early = draw_at_ns(&mut renderer, nodes(), viewport, since_boot, 1.0);
        let late = draw_at_ns(
            &mut renderer,
            nodes(),
            viewport,
            six_days_ns + since_boot,
            1.0,
        );
        assert_eq!(late, early, "frame {frame} after six days");
        if let Some(previous) = &previous {
            frames_differ |= *previous != early;
        }
        previous = Some(early);
    }
    assert!(frames_differ, "the layer rolls from frame to frame");
}

fn surroundings(day: f32, rain: bool) -> Surroundings {
    Surroundings {
        base: Color::rgb(30, 40, 60),
        day,
        rain,
        still: false,
        on_battery: false,
    }
}

#[test]
fn every_living_background_on_the_cpu_matches_the_appearance_reference_within_two_levels() {
    let viewport = [96, 54];
    let size = [96.0, 54.0];
    let seconds = 31.0;
    let mut renderer = cpu(AccessibilityOverrides::default());
    for definition in background_library::LIBRARY {
        let spec = background_library::example(definition.name).unwrap();
        for (day, rain) in [(0.4, false), (0.55, true), (0.95, true)] {
            let around = surroundings(day, rain);
            let node =
                background::background_node(&spec, &around, RectF::new(0.0, 0.0, 96.0, 54.0))
                    .unwrap();
            let mut protected = cpu(AccessibilityOverrides {
                protected_wallpaper: true,
                ..overrides(false, false, true)
            });
            let backdrop = draw(&mut protected, vec![node.clone()], viewport, seconds, 1.0);
            let drawn = draw(&mut renderer, vec![node.clone()], viewport, seconds, 1.0);
            assert_eq!(backdrop, drawn);
            for level in [crate::QualityLevel::Low, crate::QualityLevel::Minimal] {
                renderer.set_quality_level(level);
                assert_eq!(
                    draw(&mut renderer, vec![node.clone()], viewport, seconds, 1.0),
                    drawn
                );
            }
            renderer.set_quality_level(crate::QualityLevel::High);
            let program = background_library::program(&spec, &around).unwrap();
            let mut expected = Vec::new();
            for y in 0..54 {
                for x in 0..96 {
                    let uv = [(x as f32 + 0.5) / 96.0, (y as f32 + 0.5) / 54.0];
                    let c = program.evaluate(uv, size, seconds as f32);
                    expected.extend([byte(c[0]), byte(c[1]), byte(c[2]), 255]);
                }
            }
            let (difference, x, y) = largest_difference(&drawn, &expected, 96);
            assert!(
                difference <= 2,
                "{} at day {day}, rain {rain} differs by {difference} at {x},{y}",
                definition.name
            );
        }
    }
}

/// `kind` with every parameter at a value between its bounds, burning from
/// a point off its middle.
fn window_effect(kind: WindowKind) -> Effect {
    let mut written = BTreeMap::new();
    for (index, parameter) in kind.parameters().iter().enumerate() {
        let value = match parameter.kind {
            ParameterKind::Number { least, most } => {
                Written::Number(least + (most - least) * (0.35 + 0.1 * (index % 4) as f32))
            }
            ParameterKind::Whole { least, most } => Written::Number(((least + most) / 2) as f32),
            ParameterKind::Colour => Written::Colour(Color::rgb(
                (60 + index * 40) as u8,
                (200 - index * 15) as u8,
                (90 + index * 25) as u8,
            )),
        };
        written.insert(parameter.name.to_owned(), value);
    }
    Effect::new(kind, &written).unwrap().from_origin([0.3, 0.7])
}

#[test]
fn every_window_effect_on_the_cpu_matches_the_appearance_reference_within_two_levels() {
    let seconds = 0.8_f32;
    let surface = pattern(40, 30, true);
    let mut renderer = cpu(AccessibilityOverrides::default());
    for kind in WindowKind::ALL {
        let effect = window_effect(kind);
        let top = effect.margin().map_or(0.0, |margin| margin[1]);
        let frame = RectF::new(22.0, top + 4.0, 40.0, 30.0);
        let viewport = [84, (top + 40.0) as u32];
        let node = window::window_effect_node(&effect, frame, WINDOW);
        let bounds = node.local_bounds().unwrap();
        for progress in [0.3_f32, 0.62] {
            let mut background = cpu(AccessibilityOverrides::default());
            let drawn = draw(
                &mut renderer,
                vec![node.clone()],
                viewport,
                f64::from(seconds),
                progress,
            );
            let blank = draw(&mut background, Vec::new(), viewport, 0.0, 1.0);
            let moment = Moment {
                size: [40.0, 30.0],
                progress,
                seconds,
            };
            let sample = |at: [f32; 2]| {
                if at[0] < 0.0 || at[1] < 0.0 || at[0] > 1.0 || at[1] > 1.0 {
                    [0.0; 4]
                } else {
                    picture_at(&surface, [40, 30], [at[0] * 40.0, at[1] * 30.0], true)
                }
            };
            let mut expected = blank.clone();
            for y in 0..viewport[1] {
                for x in 0..viewport[0] {
                    let p = [x as f32 + 0.5, y as f32 + 0.5];
                    if !bounds.contains(p[0], p[1]) {
                        continue;
                    }
                    let point = [(p[0] - frame.x) / 40.0, (p[1] - frame.y) / 30.0];
                    let mut shown = [0.0; 4];
                    if (0.0..=1.0).contains(&point[0]) && (0.0..=1.0).contains(&point[1]) {
                        shown = effect
                            .apply_at(point, moment, sample(point), sample)
                            .map(|c| c.clamp(0.0, 1.0));
                    }
                    let mut o = effect.overlay(point, moment).map(|c| c.clamp(0.0, 1.0));
                    for channel in 0..3 {
                        o[channel] = o[channel].min(o[3]);
                    }
                    let res: [f32; 4] = std::array::from_fn(|i| o[i] + shown[i] * (1.0 - o[3]));
                    let idx = ((y * viewport[0] + x) * 4) as usize;
                    // Over the opaque black ground, a premultiplied colour is its own channels.
                    expected[idx..idx + 3].copy_from_slice(&[
                        byte(res[0]),
                        byte(res[1]),
                        byte(res[2]),
                    ]);
                }
            }
            let (difference, x, y) = largest_difference(&drawn, &expected, viewport[0]);
            assert!(
                difference <= 2,
                "{} at {progress} differs by {difference} at {x},{y}",
                kind.name()
            );
        }
    }
}

#[test]
fn a_flat_bend_draws_the_window_exactly_and_a_uniform_one_moves_it_whole() {
    let viewport = [80, 60];
    let frame = RectF::new(10.0, 12.0, 40.0, 30.0);
    let plain = NodeKind::ExternalSurface {
        bounds: frame,
        surface_id: WINDOW,
        buffer_id: 1,
        source_rect: RectF::new(0.0, 0.0, 40.0, 30.0),
        opacity: 1.0,
        color_description_id: None,
    };
    let mut renderer = cpu(AccessibilityOverrides::default());
    let expected = draw(&mut renderer, vec![plain.clone()], viewport, 0.0, 1.0);
    let flat = deform::deform_mesh(&Lattice::flat(), frame, WINDOW);
    let drawn = draw(&mut renderer, vec![flat], viewport, 0.0, 1.0);
    let (difference, x, y) = largest_difference(&drawn, &expected, 80);
    assert!(
        difference <= 1,
        "flat bend differs by {difference} at {x},{y}"
    );

    let moved = Lattice {
        columns: 3,
        rows: 3,
        smooth: true,
        offsets: vec![[6.0, 4.0]; 9],
        shade: vec![0.0; 9],
    };
    let drawn = draw(
        &mut renderer,
        vec![deform::deform_mesh(&moved, frame, WINDOW)],
        viewport,
        0.0,
        1.0,
    );
    let shifted = NodeKind::ExternalSurface {
        bounds: frame.translate(6.0, 4.0),
        surface_id: WINDOW,
        buffer_id: 1,
        source_rect: RectF::new(0.0, 0.0, 40.0, 30.0),
        opacity: 1.0,
        color_description_id: None,
    };
    let expected = draw(&mut renderer, vec![shifted], viewport, 0.0, 1.0);
    let (difference, x, y) = largest_difference(&drawn, &expected, 80);
    assert!(
        difference <= 1,
        "moved bend differs by {difference} at {x},{y}"
    );

    let darkened = Lattice {
        shade: vec![1.0; 9],
        offsets: vec![[0.0, 0.0]; 9],
        ..moved
    };
    let drawn = draw(
        &mut renderer,
        vec![deform::deform_mesh(&darkened, frame, WINDOW)],
        viewport,
        0.0,
        1.0,
    );
    let inside = ((20 * 80 + 20) * 4) as usize;
    assert_eq!(
        &drawn[inside..inside + 3],
        &[0, 0, 0],
        "a fully shaded bend is black"
    );

    let mut still = cpu(AccessibilityOverrides {
        reduce_motion: true,
        ..AccessibilityOverrides::default()
    });
    let drawn = draw(
        &mut still,
        vec![deform::deform_mesh(&moved, frame, WINDOW)],
        viewport,
        0.0,
        1.0,
    );
    let expected = draw(&mut still, vec![plain], viewport, 0.0, 1.0);
    let (difference, x, y) = largest_difference(&drawn, &expected, 80);
    assert!(
        difference <= 1,
        "reduce motion bend differs by {difference} at {x},{y}"
    );
}

#[test]
fn a_particle_draws_its_colour_at_its_middle_and_nothing_past_its_reach() {
    let sprite = particles::ParticleSprite {
        centre: [20.0, 16.0],
        axis: [1.0, 0.0],
        extent: [5.0, 5.0],
        flip: 1.0,
        colour: [1.0, 0.5, 0.0, 1.0],
        glow: 0.0,
        sprite: 0,
        variant: 0.0,
    };
    let mut renderer = cpu(AccessibilityOverrides::default());
    let drawn = draw(
        &mut renderer,
        vec![particles::particle_node(&sprite)],
        [40, 32],
        0.0,
        1.0,
    );
    let at = |x: usize, y: usize| &drawn[(y * 40 + x) * 4..(y * 40 + x) * 4 + 3];
    assert_eq!(at(20, 16), &[255, 128, 0]);
    assert_eq!(at(1, 1), &[0, 0, 0]);
    assert_eq!(at(20, 30), &[0, 0, 0]);
    for number in 0..12 {
        let shown = particles::shade_pixel(
            &particles::ParticleSprite {
                sprite: number,
                glow: 0.5,
                ..sprite
            }
            .uniforms([0.0, 0.0]),
            [20.0, 16.0],
            [20.3, 16.2],
        );
        assert!(
            shown[3] > 0.0,
            "sprite {number} draws nothing at its middle"
        );
    }
}

#[test]
fn shader_ids_name_every_effect_once_and_carry_their_still_clock() {
    let mut seen = std::collections::BTreeSet::new();
    for effect in BuiltinEffect::ALL {
        assert!(
            seen.insert(effect.shader_id().0),
            "{} collides",
            effect.name()
        );
        assert_eq!(
            BuiltinEffect::from_shader_id(effect.shader_id()),
            Some((effect, false))
        );
        assert_eq!(
            BuiltinEffect::from_shader_id(effect.still_shader_id()),
            Some((effect, true))
        );
        assert_eq!(BuiltinEffect::named(effect.name()), Some(effect));
    }
    assert_eq!(
        BuiltinEffect::from_shader_id(seeddesk_scene::ShaderId(7)),
        None
    );
    // A layer whose whole point is moving is exactly what the appearance
    // library leaves out under Reduce motion.
    for definition in screen_library::LIBRARY {
        let example = screen_library::example(definition.name).unwrap();
        let kept = screen_library::program(std::slice::from_ref(&example), true)
            .unwrap()
            .is_some();
        let effect = BuiltinEffect::ALL
            .into_iter()
            .find(|effect| effect.library_name() == definition.name)
            .unwrap();
        assert_eq!(effect.moving_only(), !kept, "{}", definition.name);
    }
}

fn overrides(
    high_contrast: bool,
    reduce_motion: bool,
    screen_effects_off: bool,
) -> AccessibilityOverrides {
    AccessibilityOverrides {
        high_contrast,
        reduce_motion,
        screen_effects_off,
        protected_wallpaper: false,
    }
}

#[test]
fn accessibility_overrides_turn_effects_off_hold_them_still_and_keep_windows_plain() {
    let viewport = [48, 32];
    let display = RectF::new(0.0, 0.0, 48.0, 32.0);
    let strong = layer(
        "vignette",
        &[("strength", 0.6), ("radius", 0.0), ("softness", 0.05)],
        &[("colour", Color::rgb(0, 0, 0))],
    );
    let passes =
        screen::screen_effect_nodes(std::slice::from_ref(&strong), false, display).unwrap();
    let mut with = vec![backdrop(48, 32)];
    with.extend(passes);
    let bare = draw(
        &mut cpu(AccessibilityOverrides::default()),
        vec![backdrop(48, 32)],
        viewport,
        0.0,
        1.0,
    );
    let effected = draw(
        &mut cpu(AccessibilityOverrides::default()),
        with.clone(),
        viewport,
        0.0,
        1.0,
    );
    assert_ne!(bare, effected, "the vignette darkens the screen");
    for off in [
        overrides(false, false, true),
        overrides(true, false, false),
        AccessibilityOverrides {
            protected_wallpaper: true,
            ..overrides(false, false, true)
        },
    ] {
        assert_eq!(
            draw(&mut cpu(off), with.clone(), viewport, 0.0, 1.0),
            bare,
            "{off:?} leaves the screen exactly as composed"
        );
    }

    let sweep = screen_library::example("sweep").unwrap();
    let rolling = layer(
        "scanlines",
        &[("strength", 0.3), ("period", 4.0), ("speed", 6.0)],
        &[],
    );
    let mut nodes = vec![backdrop(48, 32)];
    nodes.extend(screen::screen_effect_nodes(&[rolling.clone(), sweep], false, display).unwrap());
    let still = overrides(false, true, false);
    let held = draw(&mut cpu(still), nodes.clone(), viewport, 3.3, 1.0);
    let mut at_zero = vec![backdrop(48, 32)];
    at_zero.extend(screen::screen_effect_nodes(&[rolling], false, display).unwrap());
    assert_eq!(
        held,
        draw(
            &mut cpu(AccessibilityOverrides::default()),
            at_zero,
            viewport,
            0.0,
            1.0
        )
    );

    // A window drawn through an effect is drawn plain under every override,
    // never hidden.
    let frame = RectF::new(4.0, 1.0, 40.0, 30.0);
    let effect = window_effect(WindowKind::Glitch);
    let node = window::window_effect_node(&effect, frame, WINDOW);
    let plain = NodeKind::ExternalSurface {
        bounds: frame,
        surface_id: WINDOW,
        buffer_id: 1,
        source_rect: RectF::new(0.0, 0.0, 40.0, 30.0),
        opacity: 1.0,
        color_description_id: None,
    };
    let expected = draw(
        &mut cpu(AccessibilityOverrides::default()),
        vec![plain],
        viewport,
        0.0,
        1.0,
    );
    for setting in [
        overrides(true, false, false),
        overrides(false, true, false),
        overrides(false, false, true),
    ] {
        let drawn = draw(&mut cpu(setting), vec![node.clone()], viewport, 0.4, 0.2);
        let (difference, x, y) = largest_difference(&drawn, &expected, 48);
        assert!(
            difference <= 1,
            "{setting:?} window differs by {difference} at {x},{y}"
        );
    }

    let particle = particles::particle_node(&particles::ParticleSprite {
        centre: [20.0, 16.0],
        axis: [1.0, 0.0],
        extent: [6.0, 6.0],
        flip: 1.0,
        colour: [1.0, 1.0, 1.0, 1.0],
        glow: 0.4,
        sprite: 5,
        variant: 0.0,
    });
    let spec = background_library::example("lava").unwrap();
    let living = background::background_node(&spec, &surroundings(0.5, false), display).unwrap();
    let empty = draw(
        &mut cpu(AccessibilityOverrides::default()),
        Vec::new(),
        viewport,
        0.0,
        1.0,
    );
    for setting in [overrides(true, false, false), overrides(false, false, true)] {
        assert_eq!(
            draw(
                &mut cpu(setting),
                vec![living.clone(), particle.clone()],
                viewport,
                0.0,
                1.0
            ),
            empty
        );
    }
    assert_eq!(
        draw(&mut cpu(still), vec![particle], viewport, 0.0, 1.0),
        empty
    );
}

#[test]
fn original_draws_no_effect_and_a_layer_that_changes_nothing_is_exact() {
    let original = seeddesk_appearance::appearance::theme::Theme::original();
    assert!(original.effect.is_none() && original.living_background.is_none());
    let nothing = layer(
        "vignette",
        &[("strength", 0.0), ("radius", 0.5), ("softness", 0.5)],
        &[("colour", Color::rgb(0, 0, 0))],
    );
    let display = RectF::new(0.0, 0.0, 48.0, 32.0);
    let mut nodes = vec![backdrop(48, 32)];
    nodes.extend(screen::screen_effect_nodes(&[nothing], false, display).unwrap());
    let mut renderer = cpu(AccessibilityOverrides::default());
    let bare = draw(&mut renderer, vec![backdrop(48, 32)], [48, 32], 0.0, 1.0);
    assert_eq!(draw(&mut renderer, nodes, [48, 32], 0.0, 1.0), bare);
}

fn gpu_scenes() -> Vec<(String, Vec<NodeKind>, [u32; 2], f32)> {
    let display = RectF::new(0.0, 0.0, 48.0, 32.0);
    let mut scenes = Vec::new();
    for layer in screen_layers() {
        let mut nodes = vec![backdrop(48, 32)];
        nodes.extend(
            screen::screen_effect_nodes(std::slice::from_ref(&layer), false, display).unwrap(),
        );
        scenes.push((format!("screen {}", layer.name), nodes, [48, 32], 1.0));
    }
    for definition in background_library::LIBRARY {
        let spec = background_library::example(definition.name).unwrap();
        let node = background::background_node(
            &spec,
            &surroundings(0.55, true),
            RectF::new(0.0, 0.0, 96.0, 54.0),
        )
        .unwrap();
        scenes.push((
            format!("background {}", definition.name),
            vec![node],
            [96, 54],
            1.0,
        ));
    }
    for kind in WindowKind::ALL {
        let effect = window_effect(kind);
        let top = effect.margin().map_or(0.0, |margin| margin[1]);
        let frame = RectF::new(22.0, top + 4.0, 40.0, 30.0);
        let node = window::window_effect_node(&effect, frame, WINDOW);
        scenes.push((
            format!("window {}", kind.name()),
            vec![node],
            [84, (top + 40.0) as u32],
            0.62,
        ));
    }
    scenes.push((
        "particle".to_owned(),
        vec![particles::particle_node(&particles::ParticleSprite {
            centre: [20.0, 16.0],
            axis: [0.8, 0.6],
            extent: [8.0, 4.0],
            flip: 0.7,
            colour: [0.9, 0.6, 0.2, 0.9],
            glow: 0.5,
            sprite: 4,
            variant: 0.3,
        })],
        [48, 32],
        1.0,
    ));
    let lattice = Lattice {
        columns: 3,
        rows: 2,
        smooth: false,
        offsets: vec![
            [0.0, 0.0],
            [3.0, -2.0],
            [0.0, 0.0],
            [2.0, 3.0],
            [0.0, 4.0],
            [-2.0, 1.0],
        ],
        shade: vec![0.0, 0.4, 0.0, -0.3, 0.2, 0.0],
    };
    scenes.push((
        "bend".to_owned(),
        vec![deform::deform_mesh(
            &lattice,
            RectF::new(4.0, 1.0, 40.0, 30.0),
            WINDOW,
        )],
        [48, 32],
        1.0,
    ));
    scenes
}

#[test]
fn every_effect_on_every_gpu_tier_matches_the_cpu_within_two_levels() {
    for tier in [RenderTier::Vulkan, RenderTier::Gles3] {
        let mut gpu = renderer(tier, AccessibilityOverrides::default());
        let mut reference = cpu(AccessibilityOverrides::default());
        for (name, nodes, viewport, progress) in gpu_scenes() {
            // Bends rasterize their triangles' edges with the GPU's own
            // fixed-point rule; a pixel on an edge may fall either side.
            let tolerance = if name == "bend" { 255 } else { 2 };
            let drawn = draw(&mut gpu, nodes.clone(), viewport, 0.7, progress);
            if name.starts_with("background ") {
                for level in [crate::QualityLevel::Low, crate::QualityLevel::Minimal] {
                    gpu.set_quality_level(level);
                    gpu.set_accessibility(AccessibilityOverrides {
                        protected_wallpaper: true,
                        ..overrides(false, false, true)
                    });
                    let protected = draw(&mut gpu, nodes.clone(), viewport, 0.7, progress);
                    assert_eq!(
                        largest_difference(&drawn, &protected, viewport[0]).0,
                        0,
                        "{name} under a notice at {level:?} on {tier:?}"
                    );
                }
                gpu.set_accessibility(AccessibilityOverrides::default());
                gpu.set_quality_level(crate::QualityLevel::High);
            }
            let expected = draw(&mut reference, nodes, viewport, 0.7, progress);
            let (difference, x, y) = largest_difference(&drawn, &expected, viewport[0]);
            assert!(
                difference <= tolerance,
                "{name} on {tier:?} differs by {difference} at {x},{y}"
            );
            if name == "bend" {
                let differing = drawn
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(expected.as_chunks::<4>().0)
                    .filter(|(a, b)| a.iter().zip(b.iter()).any(|(p, q)| p.abs_diff(*q) > 2))
                    .count();
                assert!(
                    differing <= 48,
                    "the bend on {tier:?} differs at {differing} pixels"
                );
            }
        }
        eprintln!("measured the effects' GPU parity on {tier:?}");
    }
}

/// Verifies the render thread never blocks on pipeline compilation: holds the build thread before
/// it starts while frames keep completing without the effect, then draws the effect once released
/// and idles on unchanged frames.
#[test]
fn a_frame_draws_without_an_effect_still_building_and_with_it_once_ready() {
    let viewport = [48, 32];
    let display = RectF::new(0.0, 0.0, 48.0, 32.0);
    let vignette = layer(
        "vignette",
        &[("strength", 0.6), ("radius", 0.1), ("softness", 0.4)],
        &[("colour", Color::rgb(40, 0, 90))],
    );
    let mut nodes = vec![backdrop(48, 32)];
    nodes.extend(screen::screen_effect_nodes(&[vignette], true, display).unwrap());
    let with_effect = scene(nodes);
    let bare = scene(vec![backdrop(48, 32)]);
    let ctx = FrameEvalContext::default();
    let picture = pattern(48, 32, false);
    for tier in [RenderTier::Vulkan, RenderTier::Gles3] {
        let (mut background, release) =
            held_background_renderer(tier, SceneRendererConfig::default());
        let mut complete = renderer(tier, AccessibilityOverrides::default());
        for r in [&mut background, &mut complete] {
            r.register_external_surface(
                PATTERN,
                48,
                32,
                picture.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        }
        let without = complete.render_scene(&bare, &ctx, viewport).unwrap().pixels;
        let expected = complete
            .render_scene(&with_effect, &ctx, viewport)
            .unwrap()
            .pixels;
        assert!(
            largest_difference(&expected, &without, 48).0 > 8,
            "{tier:?}: the vignette visibly darkens the frame"
        );

        for _ in 0..2 {
            let frame = background
                .render_scene(&with_effect, &ctx, viewport)
                .unwrap();
            assert!(
                !frame.reused_idle_frame,
                "{tier:?}: drawn again, not reused"
            );
            assert!(
                frame.has_active_animations,
                "{tier:?}: a frame missing a pipeline keeps frames coming"
            );
            assert_eq!(frame.pixels, without, "{tier:?}: drawn without the effect");
        }
        assert!(background.pipelines_pending(), "{tier:?}");

        release.send(()).unwrap();
        background.wait_for_pipelines();
        assert!(!background.pipelines_pending(), "{tier:?}");
        let ready = background
            .render_scene(&with_effect, &ctx, viewport)
            .unwrap();
        assert!(
            !ready.reused_idle_frame && !ready.has_active_animations,
            "{tier:?}"
        );
        assert_eq!(ready.pixels, expected, "{tier:?}: drawn with the effect");
        assert!(
            background
                .render_scene(&with_effect, &ctx, viewport)
                .unwrap()
                .reused_idle_frame,
            "{tier:?}: an unchanged frame goes idle"
        );
    }
}

/// A window effect reads a premultiplied window surface, as a Wayland
/// client's buffer is, straight: it draws the window exactly as it draws the
/// straight surface those premultiplied bytes encode, on every tier.
#[test]
fn a_window_effect_reads_a_premultiplied_surface_straight_on_every_tier() {
    let effect = window_effect(WindowKind::ALL[0]);
    let top = effect.margin().map_or(0.0, |margin| margin[1]);
    let node = window::window_effect_node(&effect, RectF::new(22.0, top + 4.0, 40.0, 30.0), WINDOW);
    let viewport = [84, (top + 40.0) as u32];
    let premultiplied: Vec<u8> = pattern(40, 30, true)
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|px| {
            let a = u32::from(px[3]);
            let scale = |c: u8| ((u32::from(c) * a + 127) / 255) as u8;
            [scale(px[0]), scale(px[1]), scale(px[2]), px[3]]
        })
        .collect();
    for tier in TIERS {
        let mut renderer = renderer(tier, AccessibilityOverrides::default());
        let straight = draw(&mut renderer, vec![node.clone()], viewport, 0.7, 0.62);
        renderer
            .register_external_surface(
                WINDOW,
                40,
                30,
                premultiplied.clone(),
                crate::SurfaceAlpha::Premultiplied,
            )
            .unwrap();
        let mut ctx = FrameEvalContext {
            present_time_ns: 700_000_000,
            ..FrameEvalContext::default()
        };
        ctx.transition_progress.insert(WINDOW.0, 0.62);
        let drawn = renderer
            .render_scene(&scene(vec![node.clone()]), &ctx, viewport)
            .unwrap()
            .pixels;
        let (diff, x, y) = largest_difference(&drawn, &straight, viewport[0]);
        assert!(
            diff <= 2,
            "{tier:?}: the premultiplied surface differs by {diff} at ({x}, {y})"
        );
    }
}

/// The frame `renderer` draws of `nodes` at 0.7 s with window progress
/// 0.62, the surfaces registered by [`draw`] already, and without asking
/// for a redraw: what a display's next refresh draws.
fn next_frame(
    renderer: &mut SceneRenderer,
    nodes: Vec<NodeKind>,
    viewport: [u32; 2],
) -> crate::RenderedFrame {
    let mut ctx = FrameEvalContext {
        present_time_ns: 700_000_000,
        ..FrameEvalContext::default()
    };
    ctx.transition_progress.insert(WINDOW.0, 0.62);
    renderer
        .render_scene(&scene(nodes), &ctx, viewport)
        .unwrap()
}

/// Holds the build thread so missing-pipeline frames are guaranteed: verifies both GPU tiers draw
/// the window plain (never hidden) without animating while building, fire the waker once built, and
/// then draw the effect.
#[test]
fn a_window_whose_effect_is_still_building_draws_plain_and_is_woken_for_once_ready() {
    let viewport = [64, 48];
    let frame = RectF::new(12.0, 10.0, 40.0, 30.0);
    let plain = NodeKind::ExternalSurface {
        bounds: frame,
        surface_id: WINDOW,
        buffer_id: 1,
        source_rect: RectF::new(0.0, 0.0, 40.0, 30.0),
        opacity: 1.0,
        color_description_id: None,
    };
    let bent = Lattice {
        columns: 3,
        rows: 3,
        smooth: true,
        offsets: vec![[6.0, 4.0]; 9],
        shade: vec![0.0; 9],
    };
    let passes = [
        (
            "window effect",
            window::window_effect_node(&window_effect(WindowKind::ALL[0]), frame, WINDOW),
        ),
        ("bend", deform::deform_mesh(&bent, frame, WINDOW)),
    ];
    for tier in [RenderTier::Vulkan, RenderTier::Gles3] {
        for (what, pass) in &passes {
            let what = format!("{tier:?} {what}");
            let mut complete = renderer(tier, AccessibilityOverrides::default());
            let nothing = draw(&mut complete, vec![], viewport, 0.7, 0.62);
            let shown_plain = draw(&mut complete, vec![plain.clone()], viewport, 0.7, 0.62);
            let expected = draw(&mut complete, vec![pass.clone()], viewport, 0.7, 0.62);
            assert!(
                largest_difference(&shown_plain, &nothing, viewport[0]).0 > 8,
                "{what}: the plain window shows"
            );
            assert!(
                largest_difference(&expected, &shown_plain, viewport[0]).0 > 8,
                "{what}: the effect changes the window"
            );

            let (mut background, release) =
                held_background_renderer(tier, SceneRendererConfig::default());
            let (woken_tx, woken) = std::sync::mpsc::channel::<()>();
            let woken_tx = std::sync::Mutex::new(woken_tx);
            background.set_pipeline_waker(Some(std::sync::Arc::new(move || {
                let _ = woken_tx.lock().unwrap().send(());
            })));
            assert!(background.wakes_for_pipelines(), "{what}");
            // Registers both surfaces; the frame it draws is not looked at.
            let _ = draw(&mut background, vec![], viewport, 0.7, 0.62);

            for _ in 0..2 {
                let building = next_frame(&mut background, vec![pass.clone()], viewport);
                let (difference, x, y) =
                    largest_difference(&building.pixels, &shown_plain, viewport[0]);
                assert!(
                    difference <= 2,
                    "{what}: drawn as the plain window while building, off by {difference} at ({x}, {y})"
                );
                assert!(
                    building.waits_for_pipelines && !building.has_active_animations,
                    "{what}: woken for, not animating"
                );
                assert!(!building.reused_idle_frame, "{what}");
            }
            assert!(woken.try_recv().is_err(), "{what}: nothing built yet");

            release.send(()).unwrap();
            woken.recv().unwrap();
            let ready = next_frame(&mut background, vec![pass.clone()], viewport);
            assert!(
                !ready.reused_idle_frame && !ready.waits_for_pipelines,
                "{what}: drawn again once woken"
            );
            let (difference, x, y) = largest_difference(&ready.pixels, &expected, viewport[0]);
            assert!(
                difference <= 2,
                "{what}: drawn with the effect, off by {difference} at ({x}, {y})"
            );
            drop(background);
            assert!(
                woken.try_recv().is_err(),
                "{what}: one wake for the pipeline the frames left out"
            );
        }
    }
}

//! What a window effect can do beyond recolouring each pixel where it
//! stands — read its clock, read its own surface elsewhere, and draw an
//! overlay past the window's edges — compiled by the broker and drawn by its
//! own GLES renderer; and the library's burn, fire and all, held against the
//! evaluator written beside its GLSL.
use super::*;
use crate::desktop_protocol::{
    GpuScene, WindowEffect, WINDOW_EFFECT_MORE_PARAMETER_COUNT, WINDOW_EFFECT_PARAMETER_COUNT,
};
use crate::generation_primitives::builders;
use seeddesk_ui::appearance::window_effect::{Effect, Moment};

const OUTPUT: &str = "Virtual-1";
const WIDTH: u32 = 800;
const HEIGHT: u32 = 600;

fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    session.move_pointer(point(790.0, 590.0));
    session
}

fn paint_window(
    session: &mut HeadlessSession,
    client: &mut super::probe::Probe,
    window: usize,
    paint: impl Fn(i32, i32, i32, i32) -> [u8; 4],
) {
    let (width, height) = client.buffer_size(window);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            pixels.extend(paint(x, y, width, height));
        }
    }
    client.draw_rgba(session, window, &pixels);
}

/// Test fixture for a 300x200 red/blue window positioned `lowered` pixels down near the screen
/// bottom so overlays have room above it.
struct Painted {
    session: HeadlessSession,
    id: u64,
    content: Rect,
    lowered: i32,
    behind: Vec<u8>,
    /// The desktop before the window was there: where `behind` differs from
    /// it, the shell draws its own art, which stands in front of whatever a
    /// window effect draws.
    bare: Vec<u8>,
}

/// How far above the screen's bottom a lowered window stands, clear of the
/// desktop's bar, which is drawn over windows.
const BAR_CLEARANCE: i32 = 60;

const RED: [u8; 4] = [200, 40, 80, 255];
const BLUE: [u8; 4] = [30, 60, 210, 255];

fn painted() -> Painted {
    painted_with(
        (300, 200),
        |x, _, width, _| if x < width / 2 { RED } else { BLUE },
    )
}

fn painted_with(size: (i32, i32), paint: impl Fn(i32, i32, i32, i32) -> [u8; 4]) -> Painted {
    let mut session = start();
    let bare = session.render_output(OUTPUT).pixels;
    let (mut client, window) = session.open_window("Effected", size);
    let id = session.window_id("Effected");
    paint_window(&mut session, &mut client, window, paint);
    let standing = session.client_rectangle(id);
    let lowered = HEIGHT as i32 - BAR_CLEARANCE - standing.height - standing.y;
    assert!(
        lowered >= 0,
        "the window stands above the bar: {standing:?}"
    );
    let mut painted = Painted {
        session,
        id,
        content: Rect {
            y: standing.y + lowered,
            ..standing
        },
        lowered,
        behind: Vec::new(),
        bare,
    };
    // What stands behind the lowered window: everything the desktop draws,
    // its title bar where the window was included, but the window.
    let hidden = painted.effect(1000, 0, None);
    painted.behind = painted.draw(
        "vec4 seeddesk_window_effect(vec2 point, vec4 colour) { return vec4(0.0); }",
        hidden,
    );
    painted
}

impl Painted {
    fn draw(&mut self, source: &str, effect: WindowEffect) -> Vec<u8> {
        self.draw_over(source, effect, Vec::new())
    }

    fn draw_over(
        &mut self,
        source: &str,
        effect: WindowEffect,
        background: Vec<crate::desktop_protocol::ScenePrimitive>,
    ) -> Vec<u8> {
        let mut visual = builders::window_transform(self.id);
        visual.translation = [0, self.lowered * 1024];
        visual.effect = Some(effect);
        self.session
            .adopt_gpu_scene(GpuScene {
                background,
                windows: vec![visual],
                window_effects: vec![source.into()],
                ..GpuScene::default()
            })
            .unwrap_or_else(|error| panic!("the broker compiles the effect: {error:#}"));
        self.session.render_output(OUTPUT).pixels
    }

    /// An effect over the window's content, as it stands before lowering.
    fn effect(&self, progress: u16, time_ms: u32, overlay: Option<[i32; 4]>) -> WindowEffect {
        let content = self.content;
        WindowEffect {
            program: 0,
            parameters: [0; WINDOW_EFFECT_PARAMETER_COUNT],
            more_parameters: [0; WINDOW_EFFECT_MORE_PARAMETER_COUNT],
            progress,
            frame: [
                content.x * 1024,
                (content.y - self.lowered) * 1024,
                content.width * 1024,
                content.height * 1024,
            ],
            time_ms,
            overlay,
        }
    }

    fn at(&self, frame: &[u8], dx: i32, dy: i32) -> [u8; 4] {
        let (x, y) = (self.content.x + dx, self.content.y + dy);
        let index = ((y as u32 * WIDTH + x as u32) * 4) as usize;
        frame[index..index + 4].try_into().expect("one pixel")
    }

    fn behind_at(&self, dx: i32, dy: i32) -> [u8; 4] {
        self.at(&self.behind, dx, dy)
    }
}

const PLAIN: &str = "vec4 seeddesk_window_effect(vec2 point, vec4 colour) { return colour; }";

/// The effect's clock reaches its program as `window_time`, in seconds.
#[test]
fn a_window_effect_reads_its_clock() {
    seeddesk_test_seal::seal_test!();
    let mut painted = painted();
    let source = "vec4 seeddesk_window_effect(vec2 point, vec4 colour) {\n\
        return window_time > 0.25 ? vec4(0.0, colour.a, 0.0, colour.a) : colour;\n}";
    let early = painted.draw(source, painted.effect(1000, 200, None));
    assert_eq!(painted.at(&early, 20, 20), RED);
    let late = painted.draw(source, painted.effect(1000, 300, None));
    assert_eq!(painted.at(&late, 20, 20), [0, 255, 0, 255]);
}

#[test]
fn a_window_effect_reads_its_surface_elsewhere_and_nothing_beyond_it() {
    seeddesk_test_seal::seal_test!();
    let mut painted = painted();
    let source = "vec4 seeddesk_window_effect(vec2 point, vec4 colour) {\n\
        return seeddesk_window_sample(point + vec2(0.6, 0.0));\n}";
    let shifted = painted.draw(source, painted.effect(1000, 0, None));
    assert_eq!(
        painted.at(&shifted, 20, 100),
        BLUE,
        "the left edge shows the right half"
    );
    assert_eq!(
        painted.at(&shifted, 280, 100),
        painted.behind_at(280, 100),
        "past the surface it reads nothing, and the desktop shows"
    );
}

/// An effect with an overlay draws it in front of the window, over its frame
/// widened by the overlay's margins and no further; without one, or for a
/// program written before overlays, nothing is drawn past the window.
#[test]
fn a_window_effect_s_overlay_draws_past_the_window_within_its_margins() {
    seeddesk_test_seal::seal_test!();
    let mut painted = painted();
    let source = format!(
        "{PLAIN}\nvec4 seeddesk_window_overlay(vec2 point) {{\n\
         return point.y < 0.0 ? vec4(0.0, 1.0, 0.0, 1.0) : vec4(0.0);\n}}"
    );
    let margins = Some([0, 40 * 1024, 0, 0]);
    let lit = painted.draw(&source, painted.effect(1000, 0, margins));
    assert_eq!(
        painted.at(&lit, 150, -20),
        [0, 255, 0, 255],
        "above the window"
    );
    assert_eq!(
        painted.at(&lit, 150, -60),
        painted.behind_at(150, -60),
        "beyond the margin nothing is drawn"
    );
    assert_eq!(
        painted.at(&lit, 20, 20),
        RED,
        "the window itself is unchanged"
    );
    let unlit = painted.draw(&source, painted.effect(1000, 0, None));
    assert_eq!(painted.at(&unlit, 150, -20), painted.behind_at(150, -20));
    let mut visual = builders::window_transform(painted.id);
    visual.effect = Some(painted.effect(1000, 0, margins));
    let refused = painted.session.adopt_gpu_scene(GpuScene {
        windows: vec![visual],
        window_effects: vec![PLAIN.into()],
        ..GpuScene::default()
    });
    assert!(
        refused.is_err(),
        "a program drawing no overlay is refused one"
    );
}

/// The library's burn — a fire with every part of it lit, spreading from the
/// top right — drawn by the broker as its evaluator draws it, the window,
/// the shimmer reading it elsewhere and the overlay past its top included.
#[test]
fn the_library_s_fire_draws_what_its_evaluator_draws() {
    seeddesk_test_seal::seal_test!();
    let mut painted = painted();
    let effect: Effect = serde_json::from_value(serde_json::json!({
        "name": "burn",
        "parameters": {
            "ember": "#ffa040", "scorch": "#2f1d0f", "edge": 0.12, "grain": 30,
            "spread": 0.85, "flame": 0.8, "smoke": 0.6, "shimmer": 3, "ash": 0.7,
            "brown": 0.6
        }
    }))
    .expect("a fire");
    let effect = effect.from_origin([0.92, 0.05]);
    let fixed = effect.fixed();
    let margin = effect.margin().expect("the fire draws an overlay");
    let content = painted.content;
    let size = [content.width as f32, content.height as f32];
    for (progress, time_ms) in [(500, 120), (300, 330)] {
        let mut declared = painted.effect(
            progress,
            time_ms,
            Some(margin.map(|value| (value * 1024.0).round() as i32)),
        );
        declared
            .parameters
            .copy_from_slice(&fixed[..WINDOW_EFFECT_PARAMETER_COUNT]);
        declared
            .more_parameters
            .copy_from_slice(&fixed[WINDOW_EFFECT_PARAMETER_COUNT..]);
        let drawn = painted.draw(&effect.source(), declared);
        let moment = Moment {
            size,
            progress: f32::from(progress) / 1000.0,
            seconds: time_ms as f32 / 1000.0,
        };
        let surface = |point: [f32; 2]| {
            if !(0.0..=1.0).contains(&point[0]) || !(0.0..=1.0).contains(&point[1]) {
                return [0.0; 4];
            }
            let colour = if point[0] * size[0] < size[0] / 2.0 {
                RED
            } else {
                BLUE
            };
            colour.map(|channel| f32::from(channel) / 255.0)
        };
        let (mut compared, mut apart, mut first) = (0, 0, None);
        let (mut overlaid, mut burned) = (0, 0);
        let top = -(margin[1] as i32);
        for dy in top.max(-content.y)..content.height {
            for dx in -(margin[0] as i32)..content.width + margin[2] as i32 {
                let (x, y) = (content.x + dx, content.y + dy);
                if x < 0 || y < 0 || x >= WIDTH as i32 || y >= HEIGHT as i32 {
                    continue;
                }
                let point = [(dx as f32 + 0.5) / size[0], (dy as f32 + 0.5) / size[1]];
                let index = ((y as u32 * WIDTH + x as u32) * 4) as usize;
                if painted.behind[index..index + 4] != painted.bare[index..index + 4] {
                    continue;
                }
                // The desktop composes in linear light: what the effect and
                // its overlay draw, in encoded sRGB, is taken to light and
                // laid over what stands behind there.
                let back: [f32; 4] = std::array::from_fn(|channel| {
                    f32::from(painted.behind[index + channel]) / 255.0
                });
                let mut shown = light([back[0], back[1], back[2], 1.0]);
                if (0.0..1.0).contains(&point[0]) && (0.0..1.0).contains(&point[1]) {
                    let own = light(effect.apply_at(point, moment, surface(point), surface));
                    shown = over_linear(own, shown);
                    burned += usize::from(own[3] < 1.0);
                }
                let over = effect.overlay(point, moment);
                overlaid += usize::from(over[3] > 0.1 && dy < 0);
                shown = over_linear(light(over), shown);
                let expected = [encode(shown[0]), encode(shown[1]), encode(shown[2]), 1.0]
                    .map(|channel| (channel * 255.0).round().clamp(0.0, 255.0) as u8);
                let actual = &drawn[index..index + 4];
                compared += 1;
                if actual.iter().zip(expected).any(|(a, b)| a.abs_diff(b) > 4) {
                    apart += 1;
                    first.get_or_insert((
                        dx,
                        dy,
                        [actual[0], actual[1], actual[2], actual[3]],
                        expected,
                    ));
                }
            }
        }
        assert!(
            burned > 1_000,
            "part of the window has burned at {progress}"
        );
        assert!(
            overlaid > 300,
            "flames and smoke rise past its top at {progress}: {overlaid}"
        );
        // Allow <=1% pixel difference for float rounding on fire front and speck thresholds.
        assert!(
            apart * 100 <= compared,
            "{apart} of {compared} pixels differ from the evaluator at {progress}; \
             the first, as (dx, dy, drawn, evaluated): {first:?}"
        );
    }
}

/// The library's prism — Voronoi stained-glass shatter with chromatic
/// dispersion, dark lead cames and flying diamond overlay shards — drawn by
/// the broker as its evaluator draws it.
#[test]
fn the_library_s_prism_draws_what_its_evaluator_draws() {
    seeddesk_test_seal::seal_test!();
    let mut painted = painted();
    let effect: Effect = serde_json::from_value(serde_json::json!({
        "name": "prism",
        "parameters": {
            "sapphire": "#3f7cff",
            "ruby": "#e84878",
            "gold": "#ffd566",
            "shard": 38,
            "dispersion": 10,
            "lead": 2.4,
            "glint": 0.9,
            "spread": 0.85
        }
    }))
    .expect("a prism");
    let effect = effect.from_origin([0.92, 0.05]);
    let fixed = effect.fixed();
    let margin = effect.margin().expect("prism draws an overlay");
    let content = painted.content;
    let size = [content.width as f32, content.height as f32];
    for (progress, time_ms) in [(550, 120), (350, 280)] {
        let mut declared = painted.effect(
            progress,
            time_ms,
            Some(margin.map(|value| (value * 1024.0).round() as i32)),
        );
        declared
            .parameters
            .copy_from_slice(&fixed[..WINDOW_EFFECT_PARAMETER_COUNT]);
        declared
            .more_parameters
            .copy_from_slice(&fixed[WINDOW_EFFECT_PARAMETER_COUNT..]);
        let drawn = painted.draw(&effect.source(), declared);
        let moment = Moment {
            size,
            progress: f32::from(progress) / 1000.0,
            seconds: time_ms as f32 / 1000.0,
        };
        let surface = |point: [f32; 2]| {
            if !(0.0..=1.0).contains(&point[0]) || !(0.0..=1.0).contains(&point[1]) {
                return [0.0; 4];
            }
            let colour = if point[0] * size[0] < size[0] / 2.0 {
                RED
            } else {
                BLUE
            };
            colour.map(|channel| f32::from(channel) / 255.0)
        };
        let (mut compared, mut apart, mut first) = (0, 0, None);
        let (mut overlaid, mut shattered) = (0, 0);
        let top = -(margin[1] as i32);
        let bottom = content.height + margin[3] as i32;
        for dy in top.max(-content.y)..bottom {
            for dx in -(margin[0] as i32)..content.width + margin[2] as i32 {
                let (x, y) = (content.x + dx, content.y + dy);
                if x < 0 || y < 0 || x >= WIDTH as i32 || y >= HEIGHT as i32 {
                    continue;
                }
                let point = [(dx as f32 + 0.5) / size[0], (dy as f32 + 0.5) / size[1]];
                let index = ((y as u32 * WIDTH + x as u32) * 4) as usize;
                if painted.behind[index..index + 4] != painted.bare[index..index + 4] {
                    continue;
                }
                let back: [f32; 4] = std::array::from_fn(|channel| {
                    f32::from(painted.behind[index + channel]) / 255.0
                });
                let mut shown = light([back[0], back[1], back[2], 1.0]);
                if (0.0..1.0).contains(&point[0]) && (0.0..1.0).contains(&point[1]) {
                    let own = light(effect.apply_at(point, moment, surface(point), surface));
                    shown = over_linear(own, shown);
                    shattered += usize::from(own[3] < 1.0);
                }
                let over = effect.overlay(point, moment);
                overlaid += usize::from(over[3] > 0.05 && dy < 0);
                shown = over_linear(light(over), shown);
                let expected = [encode(shown[0]), encode(shown[1]), encode(shown[2]), 1.0]
                    .map(|channel| (channel * 255.0).round().clamp(0.0, 255.0) as u8);
                let actual = &drawn[index..index + 4];
                compared += 1;
                if actual.iter().zip(expected).any(|(a, b)| a.abs_diff(b) > 4) {
                    apart += 1;
                    first.get_or_insert((
                        dx,
                        dy,
                        [actual[0], actual[1], actual[2], actual[3]],
                        expected,
                    ));
                }
            }
        }
        assert!(
            shattered > 500,
            "part of the window has shattered at {progress}: {shattered}"
        );
        assert!(
            overlaid > 20,
            "diamond prism shards reach past its top at {progress}: {overlaid}"
        );
        assert!(
            apart * 100 <= compared,
            "{apart} of {compared} pixels differ from the evaluator at {progress}; \
             the first, as (dx, dy, drawn, evaluated): {first:?}"
        );
    }
}

/// End-to-end Paper close on Alt+F4: burns the window and its title bar (with flames above) frame
/// by frame before asking the client to close. Saves `paper-fire-NN.png` frames when
/// `SEEDDESK_APP_FRAME_DIR` is set.
#[test]
fn paper_closes_a_window_in_fire_title_bar_and_all() {
    seeddesk_test_seal::seal_test!();
    let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
    snapshot.preferences.theme =
        seeddesk_ui::appearance::theme::ThemeName::new("paper").expect("a theme name");
    let mut session =
        HeadlessSession::start_with(HeadlessStart::single(OUTPUT, 800, 600).home_file(
            ".config/seeddesk/appearance/preferences.json",
            serde_json::to_vec(&snapshot).expect("appearance preferences"),
        ));
    session.enable_software_rendering();
    session.move_pointer(point(790.0, 590.0));
    let (mut client, window) = session.open_window("Report", (420, 240));
    let id = session.window_id("Report");
    paint_window(&mut session, &mut client, window, |x, y, width, _| {
        let ink = y > 24 && y % 22 < 3 && x > 24 && x < width - 24 - (y * 7) % 90;
        if ink {
            [52, 44, 38, 255]
        } else {
            [247, 241, 228, 255]
        }
    });
    // Past the window's own opening.
    session.advance(Duration::from_secs(1));
    let content = session.client_rectangle(id);
    let before = session.render_output(OUTPUT).pixels;
    let differs = |frame: &[u8], rows: std::ops::Range<i32>| {
        rows.flat_map(|y| (content.x..content.x + content.width).map(move |x| (x, y)))
            .filter(|(_, y)| (0..HEIGHT as i32).contains(y))
            .filter(|(x, y)| {
                let index = ((*y as u32 * WIDTH + *x as u32) * 4) as usize;
                frame[index..index + 4] != before[index..index + 4]
            })
            .count()
    };
    // The title bar SeedDesk draws stands just above the content; the
    // flames rise above that.
    let bar = content.y - 24..content.y - 4;
    let above = content.y - 160..content.y - 40;
    let directory = std::env::var_os(seeddesk_test_seal::FRAME_DIRECTORY).map(PathBuf::from);
    session.chord(&[keys::ALT], keys::F4);
    let mut burning = false;
    let (mut bar_burned, mut flames) = (0, 0);
    let mut asked = false;
    for step in 0..48 {
        session.advance(Duration::from_millis(16));
        session.roundtrip(&mut client);
        asked |= client.state.windows[window].close_requested;
        let scene = session
            .runtime
            .wayland
            .desktop_snapshot()
            .appearance
            .gpu_scene;
        burning |= !scene.window_effects.is_empty();
        let frame = session.render_output(OUTPUT).pixels;
        bar_burned = bar_burned.max(differs(&frame, bar.clone()));
        flames = flames.max(differs(&frame, above.clone()));
        if let Some(directory) = &directory {
            seeddesk_atomic_file::write(
                directory.join(format!("paper-fire-{step:02}.png")),
                crate::png::encode_rgba(WIDTH, HEIGHT, &frame).unwrap(),
            )
            .unwrap();
        }
    }
    assert!(burning, "Paper closes the window through a window effect");
    assert!(
        bar_burned > (content.width * 10) as usize,
        "the title bar burns with the window: {bar_burned}"
    );
    assert!(
        flames > 2_000,
        "flames stand past the window's top: {flames}"
    );
    assert!(
        asked,
        "the program is asked to close once the window has burned"
    );
}

/// A premultiplied encoded-sRGB colour as the linear-light composition holds
/// it: premultiplied linear light.
fn light(colour: [f32; 4]) -> [f32; 4] {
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

fn encode(channel: f32) -> f32 {
    if channel <= 0.003_130_8 {
        channel * 12.92
    } else {
        1.055 * channel.powf(1.0 / 2.4) - 0.055
    }
}

fn over_linear(over: [f32; 4], under: [f32; 4]) -> [f32; 4] {
    [0, 1, 2, 3].map(|c| over[c] + under[c] * (1.0 - over[3]))
}

/// Verifies partial-alpha window effects let underlying desktop content (here a green box) show
/// through in proportion, composed in linear light.
#[test]
fn a_window_effect_s_partial_alpha_shows_the_desktop_beneath() {
    seeddesk_test_seal::seal_test!();
    let mut painted = painted();
    let content = painted.content;
    const GREEN: [u8; 4] = [40, 200, 90, 255];
    let beneath = crate::desktop_protocol::ScenePrimitive::Box(builders::shaped_box(
        crate::desktop_protocol::SceneRect::from_logical(Rect {
            x: content.x - 20,
            y: content.y - 20,
            width: content.width + 40,
            height: content.height + 40,
        }),
        GREEN,
    ));
    for (share, source) in [
        (
            0.5,
            "vec4 seeddesk_window_effect(vec2 point, vec4 colour) { return colour * 0.5; }",
        ),
        (
            0.25,
            "vec4 seeddesk_window_effect(vec2 point, vec4 colour) { return colour * 0.25; }",
        ),
    ] {
        let effect = painted.effect(1000, 0, None);
        let frame = painted.draw_over(source, effect, vec![beneath.clone()]);
        let unit = |channel: u8| f32::from(channel) / 255.0;
        let expected = |window: [u8; 4]| {
            let under = light([unit(GREEN[0]), unit(GREEN[1]), unit(GREEN[2]), 1.0]);
            let over = light([
                unit(window[0]) * share,
                unit(window[1]) * share,
                unit(window[2]) * share,
                share,
            ]);
            let shown = over_linear(over, under);
            [encode(shown[0]), encode(shown[1]), encode(shown[2])]
                .map(|channel| (channel * 255.0).round() as u8)
        };
        for (dx, colour) in [(40, RED), (260, BLUE)] {
            let drawn = painted.at(&frame, dx, 100);
            let wanted = expected(colour);
            assert!(
                drawn[..3]
                    .iter()
                    .zip(wanted)
                    .all(|(drawn, wanted)| drawn.abs_diff(wanted) <= 3),
                "at {share} of its alpha the window over green draws {drawn:?}, not {wanted:?}"
            );
        }
    }
}

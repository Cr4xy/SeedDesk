//! Windows drawn bent (desktop API 162): a window's surfaces drawn through
//! the lattice of its transform's deformation, as a mesh, with the
//! production GLES renderer; and a window moving on its track handing the
//! pointer where it is drawn to the desktop.
use super::*;
use crate::desktop_protocol::{
    Deformation, DeformationFrame, GpuScene, PresentationSample, PresentationTrack,
    WindowVisualTransform,
};
use crate::generation_primitives::builders;
use seeddesk_ui::appearance::theme::motion::Motion;
use seeddesk_ui::appearance::window_deform::{Context, Deform, Lattice};

pub(super) const OUTPUT: &str = "Virtual-1";
pub(super) const RED: [u8; 4] = [200, 40, 80, 255];
const BLUE: [u8; 4] = [40, 60, 210, 255];
pub(super) const UNIT: i32 = SCENE_UNITS_PER_PIXEL;

pub(super) fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    session.move_pointer(point(780.0, 580.0));
    session
}

fn adopt(session: &mut HeadlessSession, windows: Vec<WindowVisualTransform>) -> Result<()> {
    session.adopt_gpu_scene(GpuScene {
        windows,
        ..GpuScene::default()
    })
}

fn adopt_bent(session: &mut HeadlessSession, id: u64, deform: Deformation) -> Result<()> {
    adopt(session, vec![bent(id, deform)])
}

/// A window `size` large whose left half is red and right half blue, its
/// identity and the rectangle its content stands in.
pub(super) fn halves(
    session: &mut HeadlessSession,
    title: &str,
    size: (i32, i32),
) -> (super::probe::Probe, u64, Rect) {
    let (mut client, window) = session.open_window(title, size);
    let id = session.window_id(title);
    let content = session.client_rectangle(id);
    let (width, height) = client.buffer_size(window);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(if x < width / 2 { &RED } else { &BLUE });
        }
    }
    client.draw_rgba(session, window, &pixels);
    (client, id, content)
}

/// A bend of `content` by one lattice of `columns` by `rows` points, each
/// moved by `offset(column, row)` logical pixels and shaded `shade`.
pub(super) fn bend(
    content: Rect,
    [columns, rows]: [u8; 2],
    offset: impl Fn(u8, u8) -> [i32; 2],
    shade: i16,
) -> Deformation {
    let mut offsets = Vec::new();
    for row in 0..rows {
        for column in 0..columns {
            offsets.push(offset(column, row).map(|value| value * UNIT));
        }
    }
    let points = offsets.len();
    Deformation {
        lattice: [columns, rows],
        frame: [content.x, content.y, content.width, content.height].map(|value| value * UNIT),
        smooth: false,
        keeps_input: false,
        step_micros: 40_000,
        frames: vec![DeformationFrame {
            offsets,
            shade: if shade == 0 {
                Vec::new()
            } else {
                vec![shade; points]
            },
        }],
    }
}

fn bent(id: u64, deform: Deformation) -> WindowVisualTransform {
    WindowVisualTransform {
        deform: Some(deform),
        ..builders::window_transform(id)
    }
}

/// A bent window draws at its lattice positions, returns to normal once withdrawn, and steals input
/// unless keeps_input is set.
#[test]
fn a_bent_window_is_drawn_where_its_lattice_carries_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_client, id, content) = halves(&mut session, "Bent", (160, 120));
    let pixel_at = |frame: &super::software_rendering::SoftwareFrame, dx: i32, dy: i32| {
        frame.pixel((content.x + dx) as u32, (content.y + dy) as u32)
    };
    let standing = session.render_output(OUTPUT);
    assert_eq!(pixel_at(&standing, 40, 60), RED);
    let point = point(f64::from(content.x + 40), f64::from(content.y + 60));
    assert!(session.runtime.wayland.pointer_focus_at(point).is_some());

    adopt_bent(&mut session, id, bend(content, [2, 2], |_, _| [100, 40], 0)).unwrap();
    let moved = session.render_output(OUTPUT);
    assert_eq!(
        pixel_at(&moved, 140, 100),
        RED,
        "the red half moved with it"
    );
    assert_eq!(
        pixel_at(&moved, 220, 100),
        BLUE,
        "the blue half moved with it"
    );
    assert!(
        ![RED, BLUE].contains(&pixel_at(&moved, 40, 20)),
        "where it stood shows what is behind it"
    );
    assert!(
        session.runtime.wayland.pointer_focus_at(point).is_none(),
        "a bent window takes no input"
    );

    adopt_bent(
        &mut session,
        id,
        bend(
            content,
            [2, 2],
            |_, row| [if row == 0 { 80 } else { 0 }, 0],
            0,
        ),
    )
    .unwrap();
    let sheared = session.render_output(OUTPUT);
    assert_ne!(
        pixel_at(&sheared, 30, 4),
        RED,
        "the top's left corner moved away"
    );
    assert_eq!(
        pixel_at(&sheared, 150, 4),
        RED,
        "the top's red half leans right"
    );
    assert_eq!(pixel_at(&sheared, 30, 116), RED, "the bottom stands still");

    adopt_bent(&mut session, id, bend(content, [2, 2], |_, _| [0, 0], 1000)).unwrap();
    assert_eq!(
        pixel_at(&session.render_output(OUTPUT), 40, 60),
        [0, 0, 0, 255]
    );
    adopt_bent(
        &mut session,
        id,
        bend(content, [2, 2], |_, _| [0, 0], -1000),
    )
    .unwrap();
    assert_eq!(
        pixel_at(&session.render_output(OUTPUT), 40, 60),
        [255, 255, 255, 255]
    );
    adopt_bent(&mut session, id, bend(content, [2, 2], |_, _| [0, 0], 500)).unwrap();
    let shaded = pixel_at(&session.render_output(OUTPUT), 40, 60);
    // Halfway to black, in the light the desktop composes in: darker than
    // the window, and not black.
    assert!(
        (1..RED[0]).contains(&shaded[0]) && shaded[0] > RED[0] / 3 && shaded[3] == 255,
        "half shaded: {shaded:?}"
    );

    // A bend that keeps input, and does nothing else, leaves the window
    // taking it where it stands unbent.
    let mut wobble = bend(content, [2, 2], |column, _| [i32::from(column) * 6, 0], 0);
    wobble.keeps_input = true;
    adopt_bent(&mut session, id, wobble).unwrap();
    assert!(session.runtime.wayland.pointer_focus_at(point).is_some());

    adopt(&mut session, Vec::new()).unwrap();
    assert_eq!(session.render_output(OUTPUT).pixels, standing.pixels);
}

/// A changing bend rides its transform's track: drawn at the lattice its
/// clock has reached at every frame, without another answer, and held at its
/// last once it has run.
#[test]
fn a_bend_follows_its_transform_s_track_at_every_frame() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_client, id, content) = halves(&mut session, "Bent", (160, 120));
    let step = 40_000;
    let mut deform = bend(content, [2, 2], |_, _| [0, 0], 0);
    let mut far = deform.frames[0].clone();
    far.offsets = vec![[200 * UNIT, 0]; 4];
    deform.frames.push(far);
    let still = PresentationSample {
        opacity: 1000,
        scale: [1000, 1000],
        translation: [0, 0],
        progress: 0,
    };
    let mut transform = bent(id, deform);
    transform.track = Some(PresentationTrack {
        id: 77,
        step_micros: step,
        samples: vec![still; 2],
    });
    adopt(&mut session, vec![transform.clone()]).unwrap();
    let red_at = |session: &mut HeadlessSession, shift: i32| {
        let frame = session.render_output(OUTPUT);
        frame.pixel((content.x + 40 + shift) as u32, (content.y + 60) as u32)
    };
    assert_eq!(red_at(&mut session, 0), RED, "at its first lattice");
    session
        .clock
        .advance(Duration::from_micros(u64::from(step) / 2));
    assert_eq!(red_at(&mut session, 100), RED, "halfway to its second");
    assert_ne!(red_at(&mut session, 0), RED);
    // The generation names the same track again: it goes on.
    adopt(&mut session, vec![transform]).unwrap();
    assert_eq!(
        red_at(&mut session, 100),
        RED,
        "named again, where it stood"
    );
    session.clock.advance(Duration::from_secs(1));
    assert_eq!(red_at(&mut session, 200), RED, "held at its last lattice");
}

#[test]
fn a_bend_the_protocol_does_not_allow_is_refused() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_client, id, content) = halves(&mut session, "Bent", (160, 120));
    let good = bend(content, [3, 3], |_, _| [10, 0], 0);
    adopt_bent(&mut session, id, good.clone()).unwrap();
    let standing = session.render_output(OUTPUT);
    for broken in [
        Deformation {
            lattice: [10, 3],
            ..good.clone()
        },
        Deformation {
            frames: vec![good.frames[0].clone(); 2],
            ..good.clone()
        },
        Deformation {
            frames: vec![DeformationFrame {
                offsets: vec![[0, 0]; 4],
                shade: Vec::new(),
            }],
            ..good.clone()
        },
    ] {
        assert!(adopt_bent(&mut session, id, broken).is_err());
        assert_eq!(session.render_output(OUTPUT).pixels, standing.pixels);
    }
}

fn deformation_of(content: Rect, lattice: &Lattice) -> Deformation {
    Deformation {
        lattice: [lattice.columns, lattice.rows],
        frame: [content.x, content.y, content.width, content.height].map(|value| value * UNIT),
        smooth: lattice.smooth,
        keeps_input: false,
        step_micros: 20_000,
        frames: vec![DeformationFrame {
            offsets: lattice
                .offsets
                .iter()
                .map(|offset| offset.map(|value| (value * UNIT as f32).round() as i32))
                .collect(),
            shade: lattice
                .shade
                .iter()
                .map(|shade| (shade * 1000.0).round() as i16)
                .collect(),
        }],
    }
}

fn keep(frame: &super::software_rendering::SoftwareFrame, label: &str) {
    if let Some(directory) = std::env::var_os("SEEDDESK_APP_FRAME_DIR") {
        let directory = std::path::Path::new(&directory);
        fs::create_dir_all(directory).unwrap();
        let png =
            crate::png::encode_rgba(frame.identity.width, frame.identity.height, &frame.pixels)
                .unwrap();
        seeddesk_atomic_file::write(directory.join(format!("{label}.png")), png).unwrap();
    }
}

/// A transition's name, the bend it names, and what it bends toward.
type NamedBend = (&'static str, Option<Deform>, Option<[f32; 2]>);

/// Every shipped theme bend renders deformed mid-way and matches the standing window at completion.
/// With SEEDDESK_APP_FRAME_DIR set, saves frames as bend-<theme>-<transition>-<step>.png.
#[test]
fn every_shipped_bend_is_drawn_along_its_way() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 960, 720);
    session.move_pointer(point(950.0, 710.0));
    let (mut client, window) = session.open_window("Bent", (360, 260));
    let id = session.window_id("Bent");
    let content = session.client_rectangle(id);
    let (width, height) = client.buffer_size(window);
    // A grid of bands, so every bend shows in its lines.
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let line = x % 40 < 3 || y % 40 < 3;
            let colour = if line {
                [30, 30, 40, 255]
            } else if (x / 40 + y / 40) % 2 == 0 {
                [236, 226, 204, 255]
            } else if y < height / 2 {
                RED
            } else {
                BLUE
            };
            pixels.extend_from_slice(&colour);
        }
    }
    client.draw_rgba(&mut session, window, &pixels);
    let standing = session.render_output(OUTPUT);
    keep(&standing, "bend-standing");
    let size = [content.width as f32, content.height as f32];
    let mut drawn = 0;
    for name in [
        "paper",
        "sci-fi",
        "conversation-pit",
        "kintsugi",
        "kohaku",
        "vitrail",
    ] {
        let motion: Motion = seeddesk_ui::appearance::theme::named(name)
            .expect("a shipped theme")
            .motion;
        let bends: [NamedBend; 3] = [
            (
                "open",
                motion.window_open.and_then(|reveal| reveal.deform),
                None,
            ),
            (
                "close",
                motion.window_close.and_then(|reveal| reveal.deform),
                None,
            ),
            (
                "minimise",
                motion.window_minimise.and_then(|minimise| minimise.deform),
                // Its button, below and to the left, on the bar.
                Some([-220.0, 420.0]),
            ),
        ];
        for (transition, deform, toward) in bends {
            let Some(deform) = deform else {
                continue;
            };
            for (step, shown) in [0.05_f32, 0.25, 0.45, 0.65, 0.85, 1.0]
                .into_iter()
                .enumerate()
            {
                let lattice = deform.lattice(
                    shown,
                    &Context {
                        size,
                        toward,
                        seed: 7,
                    },
                );
                adopt_bent(&mut session, id, deformation_of(content, &lattice)).unwrap();
                let frame = session.render_output(OUTPUT);
                keep(&frame, &format!("bend-{name}-{transition}-{step}"));
                if shown >= 1.0 {
                    assert_eq!(
                        frame.pixels, standing.pixels,
                        "{name}'s {transition} stands flat as drawn"
                    );
                } else if shown <= 0.5 {
                    assert_ne!(
                        frame.pixels, standing.pixels,
                        "{name}'s {transition} bends the window on its way"
                    );
                }
                drawn += 1;
            }
        }
    }
    assert!(drawn >= 6 * 6, "the shipped themes bend their windows");
}

/// Opt-in 1600x900 on 1920x1080 benchmark (standing, translated, jelly, crumple, coupled sheet)
/// printing BEND_RENDER submit/complete ns. Software rendering on a busy host is exploratory, not
/// hardware latency.
#[test]
#[ignore = "opt-in bent-window rendering workload"]
fn render_bent_windows() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_single(OUTPUT, 1920, 1080);
    session.clock.measure_real_time();
    session.enable_software_rendering();
    session.move_pointer(point(1910.0, 1070.0));
    let (_client, id, content) = halves(&mut session, "Bent", (1600, 900));
    let size = [content.width as f32, content.height as f32];
    let lattice = |theme: &str, closing: bool| {
        let motion = seeddesk_ui::appearance::theme::named(theme)
            .expect("a shipped theme")
            .motion;
        let reveal = if closing {
            motion.window_close
        } else {
            motion.window_open
        };
        let deform = reveal.and_then(|reveal| reveal.deform).expect("a bend");
        deformation_of(
            content,
            &deform.lattice(
                0.4,
                &Context {
                    size,
                    toward: None,
                    seed: 3,
                },
            ),
        )
    };
    let mut moved = builders::window_transform(id);
    moved.translation = [40 * UNIT, 20 * UNIT];
    // An ordinary material independent of any shipped theme. Measure
    // prediction separately from drawing the adopted lattice below.
    let mut sheet = seeddesk_ui::appearance::window_deform::Sheet::new(
        seeddesk_ui::appearance::theme::motion::Fabric {
            warp: 0.48,
            weft: 0.72,
            shear: 0.6,
            bending: 0.5,
            damping: 0.4,
            reach: 92.0,
            shade: 0.17,
        },
        [content.width, content.height],
        [36.0, 14.0],
    )
    .unwrap();
    sheet.pull([86, 28]);
    sheet.advance(32_000);
    let fabric = deformation_of(content, &sheet.lattice());
    assert!(!fabric.is_flat());
    for held in [true, false] {
        if !held {
            sheet.release();
        }
        let mut times = Vec::new();
        for _ in 0..31 {
            let start = crate::clock::measurement();
            let frames = std::hint::black_box(sheet.forecast());
            times.push(crate::clock::measured_since(start).as_nanos() as u64);
            assert!(!frames[0].is_flat());
        }
        times.sort_unstable();
        println!(
            "BEND_SOLVER {}",
            serde_json::json!({
                "held":held, "samples": times.len(), "forecast_median_ns":times[15],
                "forecast_p95_ns": times[29], "lattices":sheet.forecast().len()
            })
        );
    }
    let cases = [
        ("standing", Vec::new()),
        ("moved", vec![moved]),
        ("jelly", vec![bent(id, lattice("conversation-pit", false))]),
        ("fabric", vec![bent(id, fabric)]),
        ("crumple", vec![bent(id, lattice("paper", true))]),
    ];
    let samples = 20;
    let mut rows = Vec::new();
    for (name, windows) in cases {
        adopt(&mut session, windows).unwrap();
        let mut submit = Vec::new();
        let mut complete = Vec::new();
        let mut total = Vec::new();
        for _ in 0..samples {
            let start = crate::clock::measurement();
            let token = session.submit_render_with_age(OUTPUT, Some(0));
            submit.push(crate::clock::measured_since(start).as_nanos() as u64);
            let start = crate::clock::measurement();
            let frame = session.complete_render(token);
            complete.push(crate::clock::measured_since(start).as_nanos() as u64);
            total.push(submit.last().unwrap() + complete.last().unwrap());
            assert!(!frame.damage.is_empty());
        }
        submit.sort_unstable();
        complete.sort_unstable();
        total.sort_unstable();
        rows.push(serde_json::json!({
            "case": name,
            "samples": samples,
            "submit_median_ns": submit[samples / 2],
            "complete_median_ns": complete[samples / 2],
            "frame_median_ns": total[samples / 2],
            "frame_p95_ns": total[samples * 95 / 100 - 1],
        }));
    }
    println!("BEND_RENDER {}", serde_json::Value::Array(rows));
}

/// A window moving on its track takes no input. Naming a catch area, it
/// hands the pointer where the track draws it to the desktop instead: what
/// it is drawn over hears nothing there, and only the drawn place counts.
#[test]
fn a_flying_window_hands_the_pointer_where_it_is_drawn_to_the_desktop() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_first, first, _) = halves(&mut session, "First", (160, 120));
    let (_second, second, _) = halves(&mut session, "Second", (160, 120));
    let front = session
        .runtime
        .wayland
        .windows
        .iter()
        .rev()
        .find(|window| window.presented() && [first, second].contains(&window.id))
        .map(|window| window.id)
        .expect("both windows are shown");
    let (flying, behind) = if front == first {
        (first, second)
    } else {
        (second, first)
    };
    let content = session.client_rectangle(flying);
    let below = session.client_rectangle(behind);
    let over = point(f64::from(below.x + 80), f64::from(below.y + 60));
    let shift = [
        (below.x + 80 - (content.x + 80)) * UNIT,
        (below.y + 60 - (content.y + 60)) * UNIT,
    ];
    let sample = PresentationSample {
        opacity: 1000,
        scale: [1000, 1000],
        translation: shift,
        progress: 0,
    };
    let flight = |catch: Option<[i32; 4]>| WindowVisualTransform {
        translation: shift,
        track: Some(PresentationTrack {
            id: 0xCA7C,
            step_micros: 16_000,
            samples: vec![sample],
        }),
        catch,
        ..builders::window_transform(flying)
    };

    adopt(&mut session, vec![flight(None)]).unwrap();
    assert_eq!(
        session.runtime.wayland.desktop_owned_window_at(over),
        None,
        "without a catch area the press goes to what is below"
    );
    assert!(session.runtime.wayland.pointer_focus_at(over).is_some());

    let catching = flight(Some(
        [content.x, content.y, content.width, content.height].map(|value| value * UNIT),
    ));
    assert!(
        catching.catches([over.x * f64::from(UNIT), over.y * f64::from(UNIT)]),
        "the catch area, carried by the track, covers where the window is drawn"
    );
    adopt(&mut session, vec![catching]).unwrap();
    assert_eq!(
        session.runtime.wayland.desktop_owned_window_at(over),
        Some(flying),
        "where it is drawn, the desktop takes the press for it"
    );
    assert!(
        session.runtime.wayland.pointer_focus_at(over).is_none(),
        "and the window it is drawn over hears nothing"
    );
    let beside = point(f64::from(below.x + 80 + 200), f64::from(below.y + 60));
    assert_ne!(
        session.runtime.wayland.desktop_owned_window_at(beside),
        Some(flying),
        "nowhere else"
    );

    // A catch area with nothing carrying the window is refused.
    let still = WindowVisualTransform {
        track: None,
        ..flight(Some([0, 0, UNIT, UNIT]))
    };
    assert!(adopt(&mut session, vec![still]).is_err());
}

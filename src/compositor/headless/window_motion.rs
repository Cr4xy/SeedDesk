//! A window's changes of state — growing to fill its screen, going back,
//! minimising and coming back — as the real broker draws the real desktop
//! generation's motion over a real client that redraws only when its test
//! says, and the frames of the way written down where the pool keeps
//! pictures.
use super::probe::*;
use super::*;
use seeddesk_ui::appearance::{self as visual, Preferences, Snapshot};

pub(super) const OUTPUT: &str = "Virtual-1";

/// A session on one display with `theme` chosen, once the desktop has
/// adopted it.
pub(super) fn themed(theme: &str) -> HeadlessSession {
    themed_with(theme, |start| start)
}

fn themed_with(
    theme: &str,
    extend: impl FnOnce(HeadlessStart) -> HeadlessStart,
) -> HeadlessSession {
    let snapshot = Snapshot {
        preferences: Preferences {
            theme: visual::theme::ThemeName::new(theme).expect("a theme name"),
            ..Preferences::default()
        },
        ..Snapshot::default()
    };
    let mut session =
        HeadlessSession::start_with(extend(HeadlessStart::single(OUTPUT, 1280, 800).home_file(
            ".config/seeddesk/appearance/preferences.json",
            serde_json::to_vec(&snapshot).expect("appearance preferences"),
        )));
    session.enable_software_rendering();
    session.wait_for("the desktop to adopt the chosen theme", |session| {
        session
            .ui_inventory()
            .sources
            .iter()
            .flat_map(|source| &source.nodes)
            .any(|node| match &node.value {
                Some(crate::widget_inspection::WidgetValue::Resource {
                    namespace,
                    identity,
                    complete: true,
                    ..
                }) if namespace == "appearance.adopted" => {
                    serde_json::from_str::<Snapshot>(identity)
                        .is_ok_and(|adopted| adopted.preferences.theme.as_str() == theme)
                }
                _ => false,
            })
    });
    session
}

/// The colour every test window is drawn in, unlike anything the shell
/// draws.
const WINDOW: [u8; 4] = [228, 36, 196, 255]; // theme-ratchet: content

/// Whether a pixel shows the test window, however an effect shades it.
fn shows_window(pixel: [u8; 4]) -> bool {
    let [red, green, blue, _] = pixel.map(u16::from);
    red > 90 && blue > 70 && red > green * 2 && blue > green * 2
}

fn paint(client: &mut Probe, session: &mut HeadlessSession, window: usize) {
    client.draw_solid(session, window, WINDOW);
}

fn middle(rectangle: Rect) -> (u32, u32) {
    (
        (rectangle.x + rectangle.width / 2) as u32,
        (rectangle.y + rectangle.height / 2) as u32,
    )
}

fn keep(frame: &super::software_rendering::SoftwareFrame, name: &str) {
    if let Some(directory) = std::env::var_os(seeddesk_test_seal::FRAME_DIRECTORY) {
        let directory = PathBuf::from(directory).join("window-motion");
        fs::create_dir_all(&directory).expect("the pictures' directory");
        seeddesk_atomic_file::write(
            directory.join(format!("{name}.png")),
            crate::png::encode_rgba(frame.identity.width, frame.identity.height, &frame.pixels)
                .expect("a picture"),
        )
        .expect("the picture is written");
    }
}

/// Verifies a maximizing window stays clipped to its prior rect while holding—both before and after
/// the client redraws at the new size—until travel completes.
#[test]
fn a_maximised_window_is_cut_to_where_it_stood_until_it_travels_whatever_its_program_drew() {
    seeddesk_test_seal::seal_test!();
    let mut session = themed("conversation-pit");
    let mut client = session.connect();
    let window = client.create_window(&mut session, "Morph", (420, 300), None);
    let id = session.window_id("Morph");
    // The arrow stands out of the way of every pixel looked at.
    session.move_pointer(crate::model::Point { x: 4.0, y: 4.0 });
    paint(&mut client, &mut session, window);
    session.advance(Duration::from_secs(1));
    let before = session.client_rectangle(id);
    client.maximize(&mut session, window);
    let after = session.client_rectangle(id);
    assert!(after.width > before.width && after.height > before.height);
    // A point the window will cover once it fills its screen, far from
    // where it stood.
    let far = if before.x > after.x + after.width / 2 {
        (after.x + 24, after.y + after.height - 24)
    } else {
        (after.right() - 24, after.bottom() - 24)
    };
    assert!(!before.contains(crate::model::Point {
        x: f64::from(far.0),
        y: f64::from(far.1)
    }));
    let far = (far.0 as u32, far.1 as u32);
    let held = session.render_output(OUTPUT);
    keep(&held, "conversation-pit-maximise-held");
    let scene = session
        .runtime
        .wayland
        .desktop_snapshot()
        .appearance
        .gpu_scene;
    let presented = scene
        .windows
        .iter()
        .find(|transform| transform.window == id)
        .unwrap_or_else(|| panic!("the window is presented on its way: {:?}", scene.windows));
    assert!(
        presented
            .effect
            .as_ref()
            .is_some_and(|effect| effect.morph.is_some()),
        "drawn through native morph crop: {presented:?}"
    );
    assert!(
        shows_window(held.pixel(middle(before).0, middle(before).1)),
        "{presented:?} before {before:?} after {after:?}"
    );
    assert!(!shows_window(held.pixel(far.0, far.1)));
    // The program draws itself at its new size while the window holds.
    paint(&mut client, &mut session, window);
    session.advance(Duration::from_millis(40));
    let caught_up = session.render_output(OUTPUT);
    keep(&caught_up, "conversation-pit-maximise-caught-up");
    assert!(shows_window(
        caught_up.pixel(middle(before).0, middle(before).1)
    ));
    assert!(
        !shows_window(caught_up.pixel(far.0, far.1)),
        "drawn at its new size, it is still cut to where it stood"
    );
    session.advance(Duration::from_secs(1));
    let standing = session.render_output(OUTPUT);
    keep(&standing, "conversation-pit-maximise-standing");
    assert!(
        shows_window(standing.pixel(far.0, far.1)),
        "it fills the screen"
    );
}

type Change = fn(&mut Probe, &mut HeadlessSession, usize);

/// Tests maximize, restore, minimize, and unminimize for every non-Original theme through the real
/// broker, saving per-refresh frames when `FRAME_DIRECTORY` is set.
#[test]
fn every_theme_s_window_changes_of_state_end_where_they_belong() {
    seeddesk_test_seal::seal_test!();
    let frames = std::env::var_os(seeddesk_test_seal::FRAME_DIRECTORY).is_some();
    for theme in ["sci-fi", "paper", "conversation-pit"] {
        let mut session = themed(theme);
        let mut client = session.connect();
        let window = client.create_window(&mut session, "Morph", (420, 300), None);
        let id = session.window_id("Morph");
        // The arrow stands out of the way of every pixel looked at.
        session.move_pointer(crate::model::Point { x: 4.0, y: 4.0 });
        paint(&mut client, &mut session, window);
        session.advance(Duration::from_secs(1));
        let floating = session.client_rectangle(id);
        let changes: [(&str, Change); 4] = [
            ("maximise", Probe::maximize),
            ("restore", Probe::unmaximize),
            ("minimise", Probe::minimize),
            ("unminimise", |_, session, _| {
                let inventory = session.inventory();
                let place = centre(
                    inventory
                        .one("the window's button", |node| node.role == "window_button")
                        .1,
                );
                session.click(place);
            }),
        ];
        for (change, act) in changes {
            act(&mut client, &mut session, window);
            // A program catches up a couple of frames in, as a quick one does.
            for frame in 0..36 {
                if frame == 2 {
                    paint(&mut client, &mut session, window);
                }
                if frames {
                    let drawn = session.render_output(OUTPUT);
                    keep(&drawn, &format!("{theme}-{change}-{frame:02}"));
                }
                session.advance(Duration::from_micros(16_667));
            }
            session.advance(Duration::from_secs(1));
            paint(&mut client, &mut session, window);
            let standing = session.render_output(OUTPUT);
            let place = session.client_rectangle(id);
            let (x, y) = middle(floating);
            match change {
                "maximise" => assert!(place.width > floating.width, "{theme}"),
                "restore" => assert_eq!(place, floating, "{theme}"),
                _ => {}
            }
            assert_eq!(
                shows_window(standing.pixel(x, y)),
                change != "minimise",
                "{theme} after {change}"
            );
        }
    }
}

/// Broker signals when a resizing window commits at its new size, extending the morph hold (up to
/// its max wait) instead of stretching stale content. Tested on `sci-fi` and `paper` (folded toward
/// top edge at 1/3s before client redraw).
#[test]
fn a_slow_program_s_window_holds_where_it_stood_until_its_program_catches_up() {
    seeddesk_test_seal::seal_test!();
    for theme in ["sci-fi", "paper"] {
        let mut session = themed(theme);
        let mut client = session.connect();
        let window = client.create_window(&mut session, "Slow", (420, 300), None);
        let id = session.window_id("Slow");
        session.move_pointer(crate::model::Point { x: 4.0, y: 4.0 });
        paint(&mut client, &mut session, window);
        session.advance(Duration::from_secs(1));
        let changes: [(&str, Change); 2] = [
            ("maximise", Probe::maximize),
            ("restore", Probe::unmaximize),
        ];
        for (change, act) in changes {
            let before = session.client_rectangle(id);
            act(&mut client, &mut session, window);
            let after = session.client_rectangle(id);
            let (large, small) = if after.width > before.width {
                (after, before)
            } else {
                (before, after)
            };
            let far = if small.x > large.x + large.width / 2 {
                (large.x + 24, large.bottom() - 24)
            } else {
                (large.right() - 24, large.bottom() - 24)
            };
            let far = (far.0 as u32, far.1 as u32);
            for frame in 0..44 {
                // The program is slow: it draws at its new size only a
                // third of a second in, after every theme's own hold.
                if frame == 20 {
                    paint(&mut client, &mut session, window);
                }
                let drawn = session.render_output(OUTPUT);
                keep(&drawn, &format!("slow-{theme}-{change}-{frame:02}"));
                if theme == "paper" && change == "restore" && frame == 16 {
                    // Paper folds the window up toward its top edge as it
                    // holds, so it waits there, folded, on the screen it
                    // filled rather than travelling to its new place.
                    let column = (large.x + large.width / 2) as u32;
                    let top = large.y.max(0) as u32;
                    assert!(
                        (top..top + (large.height / 8) as u32)
                            .any(|row| shows_window(drawn.pixel(column, row))),
                        "waiting for its program, the window still stands where it stood"
                    );
                }
                session.advance(Duration::from_micros(16_667));
            }
            session.advance(Duration::from_secs(1));
            paint(&mut client, &mut session, window);
            let standing = session.render_output(OUTPUT);
            assert_eq!(
                shows_window(standing.pixel(far.0, far.1)),
                change == "maximise",
                "{theme} after {change}"
            );
        }
    }
}

/// Verifies Conversation Pit's `Super+F2` cube switch turns windows edge-on over multiple frames
/// while keeping semantic UI inventory responsive (required by the footage recorder). Measures
/// window pixels directly because the live background animates every frame.
#[test]
fn a_desktop_switch_turns_over_frames_and_its_inventory_is_answered_throughout() {
    seeddesk_test_seal::seal_test!();
    let mut session = themed("conversation-pit");
    let mut client = session.connect();
    let first = client.create_window(&mut session, "First", (420, 300), None);
    let second = client.create_window(&mut session, "Second", (360, 260), None);
    session.move_pointer(crate::model::Point { x: 4.0, y: 4.0 });
    paint(&mut client, &mut session, first);
    paint(&mut client, &mut session, second);
    session.advance(Duration::from_secs(1));
    let showing = |frame: &super::software_rendering::SoftwareFrame| {
        let (width, height) = (frame.identity.width, frame.identity.height);
        (0..height)
            .step_by(4)
            .flat_map(|y| (0..width).step_by(4).map(move |x| (x, y)))
            .filter(|&(x, y)| shows_window(frame.pixel(x, y)))
            .count()
    };
    let standing = showing(&session.render_output(OUTPUT));
    assert!(standing > 0, "the windows stand");
    let switch = seeddesk_ui::appearance::theme::named("conversation-pit")
        .expect("ships")
        .motion
        .desktop_switch
        .expect("it turns desktops");
    session.chord(&[keys::LEFT_META], keys::F2);
    let mut shares = Vec::new();
    let mut frames = 0u32;
    while shares.len() < 120 {
        let inventory = session.ui_inventory();
        assert!(inventory.sources_complete, "frame {frames}");
        let drawn = session.render_output(OUTPUT);
        keep(&drawn, &format!("conversation-pit-switch-{frames:02}"));
        let share = showing(&drawn) * 100 / standing;
        shares.push(share);
        frames += 1;
        if share == 0 {
            break;
        }
        session.advance_a_frame();
    }
    let turning = shares
        .iter()
        .filter(|share| (5..=95).contains(*share))
        .count();
    let refresh_mhz = session.displays()[0].mode.refresh_mhz;
    let expected =
        u64::from(switch.duration_ms) * u64::try_from(refresh_mhz).expect("a rate") / 1_000_000;
    // The leaving face stands edge-on well before the turn ends, the easing
    // slowing it most there, so the windows are seen turning away over a
    // good part of the switch's frames rather than all of them.
    assert!(
        turning as u64 >= expected / 3,
        "the cube turns the window away over many of the switch's {} ms, about {expected} \
         frames, not in one: {shares:?}",
        switch.duration_ms
    );
    session.advance(Duration::from_secs(1));
    assert_eq!(
        showing(&session.render_output(OUTPUT)),
        0,
        "once it has turned, the window is gone"
    );
}

/// The colours of the halves of the two windows a cube's turn carries,
/// unlike anything the shell draws: the leaving window's left half is drawn
/// in [`WINDOW`].
const LEAVING_RIGHT: [u8; 4] = [36, 228, 60, 255]; // theme-ratchet: content
const ARRIVING_LEFT: [u8; 4] = [36, 228, 228, 255]; // theme-ratchet: content
const ARRIVING_RIGHT: [u8; 4] = [48, 72, 236, 255]; // theme-ratchet: content

/// Whether a pixel shows [`LEAVING_RIGHT`], however the turn shades it:
/// shading mixes toward black, keeping the colour's proportions, which the
/// theme's warm browns, ambers and drifting yellow lights never share.
fn shows_leaving_right(pixel: [u8; 4]) -> bool {
    let [red, green, blue, _] = pixel.map(u16::from);
    green > 60 && red * 3 < green && blue * 3 < green
}

fn shows_arriving_left(pixel: [u8; 4]) -> bool {
    let [red, green, blue, _] = pixel.map(u16::from);
    green > 60 && green.abs_diff(blue) * 8 < green && red * 3 < green
}

fn shows_arriving_right(pixel: [u8; 4]) -> bool {
    let [red, green, blue, _] = pixel.map(u16::from);
    blue > 60 && red * 3 < blue && green * 2 < blue
}

type ShowsHalf = fn([u8; 4]) -> bool;

type Face = (&'static str, [ShowsHalf; 2]);

const FACES: [Face; 2] = [
    ("leaving", [shows_window, shows_leaving_right]),
    ("arriving", [shows_arriving_left, shows_arriving_right]),
];

/// How many pixels of `frame` show each half of each window of [`FACES`],
/// sampled every second pixel, and the sum of their columns.
fn faces_shown(frame: &super::software_rendering::SoftwareFrame) -> [[(u64, u64); 2]; 2] {
    let (width, height) = (frame.identity.width, frame.identity.height);
    let mut shown = [[(0u64, 0u64); 2]; 2];
    for y in (0..height).step_by(2) {
        for x in (0..width).step_by(2) {
            let pixel = frame.pixel(x, y);
            for (face, (_, halves)) in FACES.iter().enumerate() {
                for (half, shows) in halves.iter().enumerate() {
                    if shows(pixel) {
                        shown[face][half].0 += 1;
                        shown[face][half].1 += u64::from(x);
                    }
                }
            }
        }
    }
    shown
}

fn paint_halves(
    client: &mut Probe,
    session: &mut HeadlessSession,
    window: usize,
    [left, right]: [[u8; 4]; 2],
) {
    let (width, height) = client.buffer_size(window);
    let pixels = (0..height)
        .flat_map(|_| (0..width).map(|x| if x < width / 2 { left } else { right }))
        .flatten()
        .collect::<Vec<_>>();
    client.draw_rgba(session, window, &pixels);
}

/// Cube faces must be back-face culled so arriving/leaving windows never appear mirrored from
/// behind (left half stays left of right half). Saves
/// `window-motion/conversation-pit-cube-faces-<frame>.png` when `SEEDDESK_APP_FRAME_DIR` is set.
#[test]
fn a_turning_cube_never_shows_a_face_turned_away() {
    seeddesk_test_seal::seal_test!();
    let mut session = themed("conversation-pit");
    let mut client = session.connect();
    let leaving = client.create_window(&mut session, "Leaving", (420, 300), None);
    let arriving = client.create_window(&mut session, "Arriving", (360, 260), None);
    session.move_pointer(crate::model::Point { x: 4.0, y: 4.0 });
    paint_halves(&mut client, &mut session, leaving, [WINDOW, LEAVING_RIGHT]);
    paint_halves(
        &mut client,
        &mut session,
        arriving,
        [ARRIVING_LEFT, ARRIVING_RIGHT],
    );
    session.advance(Duration::from_secs(1));
    let shows_whole = |shown: [(u64, u64); 2]| shown.iter().all(|(count, _)| *count > 100);
    let shows_none = |shown: [(u64, u64); 2]| shown.iter().all(|(count, _)| *count == 0);
    let standing = faces_shown(&session.render_output(OUTPUT));
    assert!(
        standing.iter().all(|face| shows_whole(*face)),
        "both windows stand drawn in their two halves: {standing:?}"
    );
    // The focused window goes to the second desktop, out of sight.
    session.focus_window(&mut client, "Arriving");
    session.chord(&[keys::LEFT_META, keys::LEFT_SHIFT], keys::F2);
    session.advance(Duration::from_secs(1));
    let alone = faces_shown(&session.render_output(OUTPUT));
    assert!(
        shows_whole(alone[0]) && shows_none(alone[1]),
        "the arriving window waits on the second desktop: {alone:?}"
    );
    session.chord(&[keys::LEFT_META], keys::F2);
    let mut seen = [0u32; 2];
    for frame in 0..90u32 {
        let drawn = session.render_output(OUTPUT);
        keep(&drawn, &format!("conversation-pit-cube-faces-{frame:02}"));
        for (face, [(left, left_columns), (right, right_columns)]) in
            faces_shown(&drawn).into_iter().enumerate()
        {
            if left > 20 && right > 20 {
                seen[face] += 1;
                assert!(
                    left_columns * right < right_columns * left,
                    "frame {frame} shows the {} window from behind, its left half right of \
                     its right half ({left} and {right} pixels)",
                    FACES[face].0
                );
            }
        }
        session.advance_a_frame();
    }
    assert!(
        seen.iter().all(|frames| *frames > 0),
        "both windows are seen on their way: {seen:?}"
    );
    let turned = faces_shown(&session.render_output(OUTPUT));
    assert!(
        shows_none(turned[0]) && shows_whole(turned[1]),
        "once the cube has turned, the arriving window stands and the leaving one is gone: \
         {turned:?}"
    );
}

/// Whether any run of shell art the adopted desktop presents on a track — a
/// launch's frame, a menu — stands short of the end of its track now.
fn shell_runs_moving(session: &HeadlessSession) -> bool {
    let scene = &session.runtime.wayland.desktop_appearance.gpu_scene;
    let runs = crate::desktop_protocol::GpuScene {
        scene_presentations: scene.scene_presentations.clone(),
        ..Default::default()
    };
    session
        .runtime
        .wayland
        .presentation_tracks
        .moving(&runs, crate::clock::behaviour())
}

fn far_wake(session: &HeadlessSession) -> Option<Duration> {
    session.runtime.desktop_wake.as_ref().map(|wake| {
        wake.deadline
            .saturating_duration_since(crate::clock::behaviour())
    })
}

/// Brings the open Start menu through its opening and any startup background
/// checks until nothing in the shell moves and the desktop waits on a wake-up
/// farther than `far_enough`.
fn settle_open_start_menu(session: &mut HeadlessSession, far_enough: Duration) {
    session.advance_through_wakes(Duration::from_secs(1));
    session.wait_for(
        "the open Start menu to settle onto a far wake-up",
        |session| {
            let settled = |session: &HeadlessSession| {
                !shell_runs_moving(session) && far_wake(session).is_some_and(|far| far > far_enough)
            };
            if settled(session) {
                return true;
            }
            session.advance_through_wakes(Duration::from_millis(250));
            settled(session)
        },
    );
}

/// Guards against a motion-clock catch-up bug: after pausing on the open Start menu (waiting on a
/// far wake-up), launching via Enter must not credit the pause into `window_open` and finish the
/// opening animation on frame 1.
#[test]
fn a_program_opened_from_the_start_menu_after_a_pause_opens_over_its_theme_s_whole_time() {
    seeddesk_test_seal::seal_test!();
    let mut session = themed_with("conversation-pit", |start| {
        start.application(super::launches::StandIn::settings())
    });
    let opening = seeddesk_ui::appearance::theme::named("conversation-pit")
        .expect("ships")
        .motion
        .window_open
        .expect("it opens windows");
    const PAUSE: Duration = Duration::from_millis(1500);
    session.tap(keys::LEFT_META);
    session.type_text("settings");
    session.start_menu_entry("Settings");
    // Whatever the menu's own opening and the typing asked for runs out. How
    // long that takes is the theme's and the generation's, so the desktop is
    // brought through its wake-ups until it waits on a far one.
    settle_open_start_menu(&mut session, PAUSE * 2);
    assert!(
        !shell_runs_moving(&session),
        "nothing the shell presents moves once the open menu has settled"
    );
    let far = far_wake(&session);
    assert!(
        far.is_some_and(|far| far > PAUSE * 2),
        "the open menu waits on a far wake-up and nothing nearer, or this is not the \
         case being driven: {far:?}"
    );
    session.advance(PAUSE);
    let before = session.launches().len();
    session.tap(keys::ENTER);
    assert_eq!(
        session.launches().len(),
        before + 1,
        "Enter launches Settings"
    );
    let refresh_mhz = u64::try_from(session.displays()[0].mode.refresh_mhz).expect("a rate");
    let expected = u64::from(opening.duration_ms) * refresh_mhz / 1_000_000;
    let mut moving = Vec::new();
    while moving.len() < 120 {
        let now = shell_runs_moving(&session);
        moving.push(now);
        if !now && moving.len() > 1 {
            break;
        }
        session.advance_a_frame();
    }
    let frames = moving.iter().filter(|moving| **moving).count() as u64;
    assert!(
        frames + 2 >= expected,
        "the launch frame opens over the theme's {} ms, about {expected} frames, not {frames}: \
         {moving:?}",
        opening.duration_ms
    );
}

/// What the generation was asked since the recorder was last read: how many
/// requests, and how many of them were wake-ups bringing it up to an event.
fn generation_requests() -> (u64, u64) {
    let report = crate::performance::recorder().take().report();
    let count = |name: &str| report.counters.get(name).copied().unwrap_or(0);
    (
        count("generation_requests"),
        count("desktop_wakes_caught_up"),
    )
}

/// Performance invariant: pre-event motion catch-up triggers zero extra wake-ups at rest
/// (wall-clock ticks only) and at most one per refresh during 1ms pointer input or typing over an
/// open Start menu.
#[test]
fn catching_the_desktop_up_costs_at_most_a_wake_up_a_refresh_and_nothing_at_rest() {
    seeddesk_test_seal::seal_test!();
    const REST: Duration = Duration::from_secs(10);
    const REPORTS: u32 = 1000;
    const REPORT_INTERVAL: Duration = Duration::from_millis(1);
    const KEYSTROKES: u32 = 40;
    const KEYSTROKE_INTERVAL: Duration = Duration::from_millis(90);
    const BACKSPACE: u32 = 14;
    let mut session = themed("conversation-pit");
    session.run_the_bar_clock();
    session.tap(keys::LEFT_META);
    settle_open_start_menu(&mut session, REST);
    let _ = generation_requests();

    // At rest the bar clock still ticks every wall second, and the frame
    // counts follow each tick.
    session.advance_in_steps(REST, Duration::from_millis(10));
    let (at_rest, at_rest_caught_up) = generation_requests();

    let refresh_mhz = u64::try_from(session.displays()[0].mode.refresh_mhz).expect("a rate");
    let refreshes_in = |span: Duration| {
        u64::try_from(span.as_micros()).expect("fits") * refresh_mhz / 1_000_000_000
    };
    for report in 0..REPORTS {
        // A slow circle, so every report moves the pointer somewhere new.
        let angle = f64::from(report) * std::f64::consts::TAU / f64::from(REPORTS);
        session.move_pointer(crate::model::Point {
            x: 640.0 + 200.0 * angle.cos(),
            y: 400.0 + 200.0 * angle.sin(),
        });
        session.advance(REPORT_INTERVAL);
    }
    let (moving, moving_caught_up) = generation_requests();
    let moving_refreshes = refreshes_in(REPORT_INTERVAL * REPORTS);

    // A query typed and erased at a person's pace: a press and a release a
    // keystroke.
    settle_open_start_menu(&mut session, KEYSTROKE_INTERVAL * 2);
    let _ = generation_requests();
    for stroke in 0..KEYSTROKES {
        session.tap(if stroke % 2 == 0 { keys::A } else { BACKSPACE });
        session.advance(KEYSTROKE_INTERVAL);
    }
    let (typing, typing_caught_up) = generation_requests();

    assert_eq!(
        at_rest_caught_up, 0,
        "an open menu nothing reaches but the clock's ticks is brought up to none of them \
         ({at_rest} requests in {REST:?})"
    );
    assert!(
        moving_caught_up <= moving_refreshes + 1,
        "{REPORTS} pointer reports over {moving_refreshes} refreshes brought the desktop up \
         {moving_caught_up} times ({moving} requests)"
    );
    assert!(
        typing_caught_up <= u64::from(KEYSTROKES) * 2,
        "{KEYSTROKES} keystrokes brought the desktop up {typing_caught_up} times \
         ({typing} requests)"
    );
}

/// Even when the headless input thread answers the first bar-clock tick's
/// device queries as late as scheduling allows, `settle` drains those replies
/// before the rest window begins, so no stray catch-up wake-up lands at rest.
#[test]
fn late_input_thread_device_replies_settle_before_rest() {
    seeddesk_test_seal::seal_test!();
    const REST: Duration = Duration::from_secs(2);
    let mut session = themed("conversation-pit");
    session.hold_input_answers();
    session.run_the_bar_clock();
    session.tap(keys::LEFT_META);
    session.advance_through_wakes(Duration::from_secs(1));
    // If `settle` left the input thread's replies behind, releasing them now
    // lets them land during rest, as a busy machine does.
    session.release_input_answers();
    let _ = generation_requests();

    session.advance_in_steps(REST, Duration::from_millis(10));
    let (at_rest, at_rest_caught_up) = generation_requests();
    assert_eq!(
        at_rest_caught_up, 0,
        "an open menu nothing reaches but the clock's ticks is brought up to none of them \
         ({at_rest} requests in {REST:?})"
    );
}

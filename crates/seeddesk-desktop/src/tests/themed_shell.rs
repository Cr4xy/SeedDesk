//! The shell's heaviest scenes under a theme: the ordinary test holding
//! every shipped theme and every bundled face within what the broker draws,
//! and the opt-in composition timings for the broker's real renderer.
use super::*;
use seeddesk_ui::appearance::theme::{
    Color, Face, Faces, Published, RadiusScale, Shadow, Skins, Theme, ThemeName, SHIPPED,
};
use seeddesk_ui::appearance::{self as visual, Snapshot, TextSize};
use std::collections::BTreeMap;

fn adopt_theme(name: &str) {
    let theme = match name {
        "heavy" => {
            let mut theme = Theme::original();
            theme.name = "heavy".into();
            theme.label = "Shell workload".into();
            theme.shape.shell.radius = RadiusScale {
                small: 4,
                medium: 12,
                large: 18,
            };
            let shadow = Shadow {
                offset: [0, 4],
                blur: 18,
                spread: 0,
                color: Color::rgba(0, 0, 0, 160),
            };
            theme.elevation.shell.menu = shadow;
            theme.elevation.shell.panel = shadow;
            theme.elevation.shell.window = shadow;
            theme.elevation.shell.popup = Shadow {
                offset: [0, 0],
                blur: 18,
                spread: 2,
                color: Color::rgba(30, 180, 255, 140),
            };
            theme.skins = Skins::standard().with("veil", seeddesk_ui::appearance::skin::FROSTED);
            theme.elevation.shell.veil_blur = 16;
            theme
        }
        // A screen effect over Original (`effect-layers`, `effect-crt`, …),
        // so the broker's frames carry the effect's full-screen pass.
        _ if name.starts_with(seeddesk_ui::appearance::effect::GALLERY_PREFIX) => {
            seeddesk_ui::appearance::effect::gallery_theme(name).expect("an effect's gallery theme")
        }
        _ => seeddesk_ui::appearance::theme::named(name)
            .expect("a shipped theme, heavy, or an effect's gallery theme"),
    };
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new(name).unwrap();
    snapshot.theme = Some(Arc::new(Published {
        accent: snapshot.preferences.accent,
        theme,
    }));
    visual::adopt(snapshot);
    forget_processor_art();
}

const SCENES: [&str; 6] = [
    "menu",
    "notifications",
    "notification-detail",
    "switcher",
    "lock",
    "veil",
];

/// Opt-in perf scenes for moving-menu themes (halfway in/out) and particle themes (still desk vs.
/// all events' particles sustained to isolate per-frame particle cost).
const MOVING_SCENES: [&str; 4] = [
    "menu-opening",
    "menu-leaving",
    "desk-still",
    "particles-every-event",
];

fn fixture(scene: &str, scale: u32) -> DesktopState {
    // The open notification is held beside the desktop, so a scene before
    // this one cannot leave it standing over the next.
    close_notification_detail();
    let state = match scene {
        "menu" => open_desk_menu(framed_state()),
        "notifications" => {
            let mut state = framed_state();
            // Three is the production popup limit. Each retains real action buttons.
            for id in 1..=3 {
                add_notification(
                    &mut state,
                    published_notification(
                        id,
                        "Synthetic download ready",
                        &[("open", "Open"), ("dismiss", "Dismiss")],
                    ),
                    true,
                );
            }
            assert_eq!(notification_popup_layouts(&state).len(), 3);
            state
        }
        "notification-detail" => {
            let mut state = framed_state();
            for id in 1..=5 {
                add_notification(
                    &mut state,
                    published_notification(
                        id,
                        "Synthetic download ready",
                        &[("open", "Open"), ("dismiss", "Dismiss")],
                    ),
                    true,
                );
            }
            let mut long = published_notification(
                6,
                "Synthetic build finished with a long report",
                &[("open", "Open"), ("dismiss", "Dismiss")],
            );
            long.body = "Every step of the synthetic build ran and wrote a line \
                of what it did, which the sender put in the body whole. "
                .repeat(16);
            assert!(
                long.is_valid(),
                "the fixture is a provider-accepted snapshot"
            );
            add_notification(&mut state, long.clone(), true);
            open_notification_center(&mut state, 0);
            open_notification_detail_for(&state, &long.key);
            assert!(open_notification_detail(&state).is_some());
            state
        }
        "switcher" => tab(grouped_desk(), alt()),
        "lock" => locked_state(),
        "veil" => process_picker_over_desktop(),
        _ => unreachable!(),
    };
    let mut state = at_scale(state, scale);
    // Compose once before advancing the motion clock so card arrival animations start and earlier
    // closed fade-outs finish before measuring settled state.
    refresh(&mut state);
    let _ = advance_motion(&mut state, SETTLED_TRANSITIONS_MICROS);
    state
}

pub(super) fn at_scale(mut state: DesktopState, scale: u32) -> DesktopState {
    state.outputs = vec![desk_output()];
    rehome_displays(&mut state);
    state.displays[0].scale_percent = scale;
    state.displays[0].mode.width = desk_output().width * scale as i32 / 100;
    state.displays[0].mode.height = desk_output().height * scale as i32 / 100;
    state.displays[0].modes = vec![state.displays[0].mode];
    state
}

fn refresh(state: &mut DesktopState) {
    refresh_scene(state);
}

fn moving_fixture(scene: &str, scale: u32) -> Option<DesktopState> {
    use seeddesk_ui::appearance::motion::running;
    let mut desk = at_scale(framed_state(), scale);
    let _ = advance_motion(&mut desk, SETTLED_TRANSITIONS_MICROS);
    refresh(&mut desk);
    if matches!(scene, "desk-still" | "particles-every-event") {
        if seeddesk_ui::appearance::theme::with(|theme| theme.particles.is_empty()) {
            return None;
        }
        if scene == "particles-every-event" {
            let subject = desk.windows[0].rectangle;
            assert!(particles::sustain_every_event_for_tests(&desk, subject));
            refresh(&mut desk);
            assert!(!desk.appearance.gpu_scene.particles.is_empty());
        }
        return Some(desk);
    }
    let (mut state, duration_ms) = match scene {
        "menu-opening" => (
            open_desk_menu(desk),
            running(|motion| motion.menu_open)?.duration_ms,
        ),
        "menu-leaving" => {
            let duration_ms = running(|motion| motion.menu_close)?.duration_ms;
            let mut standing = open_desk_menu(desk);
            let _ = advance_motion(&mut standing, SETTLED_TRANSITIONS_MICROS);
            refresh(&mut standing);
            let (leaving, _, _) = press_key(standing, MOD_NONE, ESCAPE_EVDEV_CODE);
            (leaving, duration_ms)
        }
        _ => unreachable!(),
    };
    let _ = advance_motion(&mut state, u64::from(duration_ms) * 500);
    refresh(&mut state);
    assert!(surfaces_in_motion(), "{scene}: the menu is on its way");
    Some(state)
}

fn fallback_surfaces(
    state: &DesktopState,
    scene: &str,
    areas: Vec<seeddesk_ui::appearance::skin::Area>,
) -> BTreeMap<String, usize> {
    let output = state.outputs[0];
    let mut regions = Vec::new();
    match scene {
        "menu" | "menu-opening" | "menu-leaving" => {
            regions.push(("menu", menu_panel_rect(shell(output))))
        }
        "notifications" => regions.extend(
            notification_popup_layouts(state)
                .iter()
                .map(|p| ("notification", p.card.panel)),
        ),
        "switcher" => {
            let generation = generation_state(state);
            let switcher = switcher_view(state, generation.switcher.as_ref().unwrap()).unwrap();
            let panel = switcher_layout(
                shell(output),
                switcher.slots.len(),
                switcher.index,
                switcher.first,
            )
            .unwrap()
            .panel;
            regions.push(("switcher", panel));
        }
        "lock" => regions.push(("lock", output)),
        // Scenes with no shell surface of their own to name: a fallback in
        // them is counted outside every named surface.
        "veil" | "notification-detail" | "desk-still" | "particles-every-event" => {}
        _ => unreachable!(),
    }
    regions.extend(
        state
            .windows
            .iter()
            .filter_map(window_title_bar)
            .map(|bar| ("title-bar", bar)),
    );
    regions.extend(
        state
            .windows
            .iter()
            .filter(|window| state.focused_window == Some(window.id))
            .flat_map(|window| {
                seeddesk_ui::appearance::skin::focus_bands(
                    area(window.rectangle),
                    focus_border_width(),
                )
            })
            .map(|band| {
                (
                    "focus-border",
                    rect(band.x, band.y, band.width, band.height),
                )
            }),
    );
    regions.push(("bar", bar_rect(shell(output))));
    let mut counts = BTreeMap::new();
    for a in areas {
        let region = regions.iter().find(|(_, r)| {
            a.x >= r.x && a.y >= r.y && a.right() <= r.right() && a.bottom() <= r.bottom()
        });
        *counts
            .entry(region.map_or("other", |(name, _)| *name).to_owned())
            .or_default() += 1;
    }
    counts
}

#[test]
#[ignore = "opt-in composed-shell performance workload"]
fn export_themed_shell_scenes() {
    let _restore = AppearanceGuard::capture();
    let _clock = StableTargetClock::new();
    let directory = std::path::PathBuf::from(
        std::env::var_os("SEEDDESK_APP_FRAME_DIR").expect("workload output"),
    );
    fs::create_dir_all(&directory).unwrap();
    // The harness's standard 1/4/16 sweep stays bounded to ordinary 1x/2x outputs.
    let scale = perf_support::scale().min(2) as u32;
    let seconds: u64 = std::env::var("SEEDDESK_PERF_SECONDS")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .unwrap();
    assert!(seconds <= 600);
    let samples = perf_support::setting("SEEDDESK_PERF_SAMPLES", 31, 200);
    let themes = std::env::var("SEEDDESK_SHELL_THEMES").unwrap_or_else(|_| "original,heavy".into());
    let mut rows = Vec::new();
    for name in themes.split(',') {
        adopt_theme(name);
        // Each fixture is made just before it is composed: the motion
        // clock they share moves on with every one made.
        for scene in SCENES.into_iter().chain(MOVING_SCENES) {
            let state = if MOVING_SCENES.contains(&scene) {
                moving_fixture(scene, scale * 100)
            } else {
                Some(fixture(scene, scale * 100))
            };
            let Some(mut state) = state else { continue };
            forget_processor_art();
            trace_fallbacks();
            let start = seeddesk_core::clock::measurement();
            refresh(&mut state);
            let cold_ns = seeddesk_core::clock::measured_since(start).as_nanos() as u64;
            let fallback = fallback_surfaces(&state, scene, take_fallbacks());
            let mut warm = Vec::new();
            for _ in 0..samples {
                let start = seeddesk_core::clock::measurement();
                refresh(&mut state);
                warm.push(seeddesk_core::clock::measured_since(start).as_nanos() as u64);
            }
            let rungs = composed_rungs().expect("the scene was composed");
            let requested = compose_scene(&state, None, SceneDetail::IMAGES);
            let requested_fits =
                composition_fits(&requested, &requested, &state.background, &state.outputs);
            let leaf = format!("{name}-{scene}.json");
            seeddesk_atomic_file::write(directory.join(&leaf), serde_json::to_vec(&state).unwrap())
                .unwrap();
            super::style_gallery::keep_scene(&state, &format!("{name}-{scene}"));
            rows.push(serde_json::json!({"theme":name,"scene":scene,"fixture":leaf,
                "scale_percent":scale*100,"sustain_seconds_per_scene":seconds as f64 / (themes.split(',').count() * (SCENES.len() + MOVING_SCENES.len())) as f64,"solids":state.scene.len(),"rasters":state.scene_rasters.len(),
                "raster_bytes":state.scene_rasters.iter().map(|r|r.image.pixels.len()).sum::<usize>(),
                "shaped_boxes":state.appearance.gpu_scene.scene.iter().filter(|p|matches!(p,seeddesk_core::desktop_protocol::ScenePrimitive::Box(_))).count()+state.appearance.gpu_scene.scene_boxes.len(),
                "backdrops":state.appearance.gpu_scene.scene.iter().filter(|p|matches!(p,seeddesk_core::desktop_protocol::ScenePrimitive::Backdrop(_))).count()+state.appearance.gpu_scene.scene_backdrops.len(),
                "requested_solids":requested.elements.len(),"requested_rasters":requested.rasters.len(),"requested_fits":requested_fits,"rungs":format!("{:?}/{:?}",rungs.standing,rungs.moving),"fallbacks_by_surface":fallback,"cold_generation_ns":cold_ns,"warm_generation_ns":warm}));
        }
    }
    seeddesk_atomic_file::write(
        directory.join("scenes.json"),
        serde_json::to_vec(&rows).unwrap(),
    )
    .unwrap();
    println!("SHELL_GENERATION {}", serde_json::to_string(&rows).unwrap());
}

fn adopt_theme_in(theme: &str, face: Option<Face>) {
    let mut drawn = seeddesk_ui::appearance::theme::named(theme).expect("a shipped theme");
    if let Some(face) = face {
        drawn.typography.faces = Faces {
            interface: face,
            heading: face,
            display: face,
            monospace: drawn.typography.faces.monospace,
        };
    }
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new(theme).unwrap();
    snapshot.preferences.text_size = TextSize::LARGEST;
    snapshot.theme = Some(Arc::new(Published {
        accent: snapshot.preferences.accent,
        theme: drawn,
    }));
    visual::adopt(snapshot);
    forget_processor_art();
}

fn adopted(label: &str, before: &DesktopState, after: &DesktopState) -> SceneRungs {
    if let Err(error) = validate_migration(before, after) {
        panic!("{label}: the broker refuses this answer: {error:#}");
    }
    composed_rungs().expect("the answer was composed")
}

#[test]
fn every_shipped_style_keeps_gpu_placements_valid_through_retained_event_answers() {
    let _restore = AppearanceGuard::capture();
    for name in ["original", "conversation-pit", "paper", "sci-fi"] {
        adopt_theme(name);
        let mut held = fixture("menu", 100);
        held.pointer = pt(1800.0, 900.0);
        refresh(&mut held);
        for event in [
            pointer_motion(1800.0, 900.0),
            DesktopEvent::Wake { elapsed_micros: 0 },
            DesktopEvent::StateChanged,
        ] {
            let mut before = held.clone();
            write_event_facts(&mut before, event_pointer(&event), is_input_event(&event));
            // The private state stays with this in-process generation;
            // composition data is shaped exactly like an ordinary request.
            let request = before.for_generation();
            let (mut state, _) = expect_updated(answered_event(request, event));
            assert_eq!(state.scene_id, before.scene_id, "{name}: unchanged menu");
            assert_eq!(state.capture_scene_id, before.capture_scene_id);
            assert!(
                state.scene.is_empty() && state.capture_scene.is_empty(),
                "{name}: retained solids travelled again"
            );
            validate_migration(&before, &state).unwrap_or_else(|e| panic!("{name}: {e:#}"));
            state.adopt_unchanged_scene_from(&before);
            assert_eq!(state.scene, before.scene);
            assert_eq!(state.capture_scene, before.capture_scene);
            held = state;
        }
    }
}

fn assert_moved_without_loss(
    label: &str,
    before: &DesktopState,
    after: &DesktopState,
    moves: bool,
) {
    let rungs = adopted(label, before, after);
    assert_eq!(
        surfaces_in_motion(),
        moves,
        "{label}: a surface is on its way exactly when the theme moves its menus"
    );
    assert_eq!(
        rungs,
        SceneRungs::TOP,
        "{label}: the composition gave up detail to fit"
    );
    assert_eq!(
        !after.appearance.gpu_scene.scene_presentations.is_empty(),
        moves,
        "{label}: a surface on its way is presented apart"
    );
}

/// Verifies worst-case static and moving-menu scenes fit within MAX_SCENE_ELEMENTS at 100%/200%
/// scale and max text size without dropping detail; automatically covers any addition to SHIPPED or
/// Face::BUNDLED.
#[test]
fn every_theme_and_face_keeps_the_heaviest_shell_scenes_within_the_broker_s_budget() {
    let _restore = AppearanceGuard::capture();
    let _clock = StableTargetClock::new();
    let faces = std::iter::once(None).chain(
        Face::BUNDLED
            .into_iter()
            .filter(|face| !face.is_monospace())
            .map(Some),
    );
    let faces = faces.collect::<Vec<_>>();
    let mut composed = 0;
    for shipped in SHIPPED {
        let motion = seeddesk_ui::appearance::theme::named(shipped.name)
            .expect("a shipped theme")
            .motion;
        for face in &faces {
            adopt_theme_in(shipped.name, *face);
            for scale in [100, 200] {
                let case = |scene: &str| {
                    format!(
                        "{} with {} at {scale} %, {scene}",
                        shipped.name,
                        face.map_or("its own faces", Face::name)
                    )
                };
                for scene in SCENES {
                    let before = fixture(scene, scale);
                    let mut after = before.clone();
                    refresh(&mut after);
                    let rungs = adopted(&case(scene), &before, &after);
                    // The top rung is the frame with no budget at all: the
                    // ladder composes it first and keeps it whenever it fits.
                    assert_eq!(
                        rungs,
                        SceneRungs::TOP,
                        "{}: the composition gave up detail to fit",
                        case(scene)
                    );
                    assert!(
                        !surfaces_in_motion(),
                        "{}: a surface of an earlier scene is still drawn",
                        case(scene)
                    );
                    composed += 1;
                }

                let mut standing = fixture("menu", scale);
                refresh(&mut standing);
                let standing = physical_key_state(standing, MOD_NONE);
                let (leaving, _, _) = press_key(standing.clone(), MOD_NONE, ESCAPE_EVDEV_CODE);
                assert!(
                    open_menu_output(&leaving).is_none(),
                    "Escape closes the menu"
                );
                assert_moved_without_loss(
                    &case("the Start menu leaving"),
                    &standing,
                    &leaving,
                    motion.menu_close.is_some(),
                );

                let mut grouped = at_scale(open_desk_menu(grouped_desk()), scale);
                let _ = advance_motion(&mut grouped, SETTLED_TRANSITIONS_MICROS);
                refresh(&mut grouped);
                let (leaving, _, _) = press_key(grouped, MOD_NONE, ESCAPE_EVDEV_CODE);
                let leaving = physical_key_state(leaving, alt());
                let (walking, _, _) = press_key(leaving.clone(), alt(), TAB_EVDEV_CODE);
                assert!(
                    switcher_state(&walking).is_some(),
                    "Alt+Tab puts the switcher up"
                );
                assert_moved_without_loss(
                    &case("the switcher over a menu leaving"),
                    &leaving,
                    &walking,
                    motion.menu_close.is_some(),
                );

                // The Start menu's first frame on its way in, one wake-up
                // after it opened, as the desktop asked to be woken.
                let mut desk = at_scale(framed_state(), scale);
                let _ = advance_motion(&mut desk, SETTLED_TRANSITIONS_MICROS);
                refresh(&mut desk);
                let opening = open_desk_menu(desk);
                if motion.menu_open.is_some() {
                    let elapsed_micros = motion_wake().expect("a menu opening asks to be woken");
                    let (opened, _) = expect_updated(answered_event(
                        opening.clone(),
                        DesktopEvent::Wake { elapsed_micros },
                    ));
                    assert_moved_without_loss(
                        &case("the Start menu opening"),
                        &opening,
                        &opened,
                        true,
                    );
                }
                composed += 3;
            }
        }
    }
    assert!(composed > 0, "no scene was composed");
}

fn with_three_crash_cards(mut state: DesktopState) -> DesktopState {
    for (incident, program) in [
        ("0123456789abcdef0123456789abcde1", "Files"),
        ("0123456789abcdef0123456789abcde2", "Terminal"),
        ("0123456789abcdef0123456789abcde3", "Text Editor"),
    ] {
        crash_investigation_notification(
            &mut state,
            incident,
            format!("{program} stopped unexpectedly"),
            "SeedDesk could not prepare an investigation. A later crash of this build will retry."
                .to_owned(),
            false,
        );
    }
    assert_eq!(notification_popup_layouts(&state).len(), 3);
    state
}

/// Adds count tiled windows with long titles on display 0 to deterministically increase text
/// element load.
fn with_titled_windows(mut state: DesktopState, count: usize) -> DesktopState {
    let template = state.windows[0].clone();
    for index in 0..count {
        let column = i32::try_from(index % 5).expect("a small index");
        let row = i32::try_from(index / 5).expect("a small index");
        state.windows.push(DesktopWindow {
            launch_context: 0,
            id: 100 + u64::try_from(index).expect("a small index"),
            rectangle: rect(10 + column * 370, 10 + row * 300, 360, 280),
            title: format!("A window with a name long enough to rasterize, number {index}"),
            decoration: WindowDecoration::Server,
            application_id: Some(format!("program-{index}")),
            ..template.clone()
        });
    }
    settle_window_frames(&mut state);
    state
}

type Displays = fn(DesktopState) -> DesktopState;

fn menu_over_crash_cards(setup: Displays, windows: usize) -> DesktopState {
    close_notification_detail();
    let state = setup(with_three_crash_cards(with_titled_windows(
        framed_state(),
        windows,
    )));
    let mut state = open_desk_menu(state);
    refresh(&mut state);
    let _ = advance_motion(&mut state, SETTLED_TRANSITIONS_MICROS);
    assert_eq!(
        notification_popup_layouts(&state).len(),
        3,
        "the three cards still stand"
    );
    state
}

fn top_cost(state: &DesktopState) -> SceneCost {
    let scene = compose_scene(state, None, SceneDetail::IMAGES);
    let background = compose_background(state, SceneDetail::IMAGES);
    SceneCost::of(&scene, &scene, &background.elements, &state.outputs)
}

fn one_display_at_200(state: DesktopState) -> DesktopState {
    at_scale(state, 200)
}

fn on_three_displays(mut state: DesktopState) -> DesktopState {
    let displays = [(3840, 2160, 200), (3840, 2160, 175), (1920, 1080, 100)];
    let mut x = 0;
    state.outputs = displays
        .iter()
        .map(|&(width, height, scale)| {
            let output = rect(x, 0, width * 100 / scale, height * 100 / scale);
            x += output.width;
            output
        })
        .collect();
    rehome_displays(&mut state);
    for (display, &(width, height, scale)) in state.displays.iter_mut().zip(&displays) {
        display.scale_percent = u32::try_from(scale).expect("a positive scale");
        display.mode.width = width;
        display.mode.height = height;
        display.modes = vec![display.mode];
    }
    state
}

fn shown_lines() -> Vec<String> {
    shown_text::shown()
        .lines()
        .iter()
        .map(|line| line.text.to_string())
        .collect()
}

/// Verifies modest budget overflow drops crash-card bodies while keeping Menu, row, window-title,
/// and summary labels, with each walk step lighter in the refusing bound. Window count is computed
/// dynamically because glyph cost varies by face and scale.
#[test]
fn the_start_menu_over_three_crash_cards_keeps_its_text_at_a_high_scale() {
    let _restore = AppearanceGuard::capture();
    let _clock = StableTargetClock::new();
    adopt_theme("original");
    let setups: [(&str, Displays); 2] = [
        ("one display at 200 %", one_display_at_200),
        ("three displays at 200, 175 and 100 %", on_three_displays),
    ];
    for (label, setup) in setups {
        let mut windows = 0;
        let mut state = loop {
            let state = menu_over_crash_cards(setup, windows);
            if !top_cost(&state).fits() {
                break state;
            }
            assert!(
                windows < 15,
                "{label}: titled windows must eventually overflow the display"
            );
            windows += 1;
        };
        let walk = scene_walk(&state);
        // Every level the walk steps to sheds something in this scene, so
        // every step is lighter than the one above it.
        assert_walk_lightens(label, &walk, true);
        let before = state.clone();
        shown_text::reset();
        refresh(&mut state);
        let rungs = adopted(label, &before, &state);
        assert_eq!(
            Some(rungs.standing),
            walk.last().map(|(detail, _)| *detail),
            "{label}: the desktop stops where the walk does"
        );
        assert!(
            rungs.standing.draws_controls() && rungs.standing.draws_entry_names(),
            "{label}: the composition gave up the shell's labels at {rungs:?}: {walk:?}"
        );
        let shown = shown_lines();
        for text in [ui_static("Menu"), "Files stopped unexpectedly"] {
            assert!(
                shown.iter().any(|line| line == text),
                "{label}: {text:?} is not drawn at {rungs:?}; shown: {shown:?}"
            );
        }
        assert!(
            shown.iter().any(|line| line.starts_with("A window with")),
            "{label}: no window's title is drawn at {rungs:?}; shown: {shown:?}"
        );
        let items = menu_items();
        let (_, output) = open_menu_output(&state).expect("the menu is open");
        let layout =
            menu_layout_of(output, &items, &menu_session()).expect("the open menu is laid out");
        let drawn = shown_text::shown();
        let named = layout
            .rows
            .iter()
            .filter(|row| {
                let Some(item) = layout
                    .matched
                    .get(row.matched)
                    .and_then(|index| items.get(*index))
                else {
                    return false;
                };
                drawn.lines().iter().any(|line| {
                    let bounds = line.bounds();
                    *line.text == *item.name
                        && row.rectangle.contains(pt(
                            f64::from(bounds.x + bounds.width / 2),
                            f64::from(bounds.y + bounds.height / 2),
                        ))
                })
            })
            .count();
        assert!(
            named > 0 && 2 * named > layout.rows.len(),
            "{label}: only {named} of the Start menu's {} rows are named at {rungs:?}",
            layout.rows.len()
        );
    }
}

/// The journal hears of the rung the desktop is drawn at on every
/// composition and writes a line only for a change of rung, at most one per
/// [`RUNG_LINE_INTERVAL`], counting the changes it held back.
#[test]
fn the_journal_names_a_change_of_rung_at_most_once_per_interval() {
    let start = seeddesk_core::clock::behaviour();
    let at = |seconds: u64| start + std::time::Duration::from_secs(seconds);
    let notices = SceneDetail::of(SceneLevel::Notices, true);
    let mut journal = RungJournal::new();
    // A desktop at full detail writes nothing, however often it is drawn.
    for _ in 0..1000 {
        assert_eq!(journal.note(SceneDetail::IMAGES, at(0)), None);
    }
    assert_eq!(journal.note(notices, at(1)), Some(1));
    for _ in 0..1000 {
        assert_eq!(journal.note(notices, at(2)), None);
    }
    assert_eq!(journal.note(SceneDetail::IMAGES, at(3)), None);
    assert_eq!(journal.note(notices, at(4)), None);
    assert_eq!(journal.note(SceneDetail::MARK, at(5)), None);
    let due = at(1) + RUNG_LINE_INTERVAL;
    assert_eq!(
        journal.note(SceneDetail::MARK, due - std::time::Duration::from_millis(1)),
        None
    );
    assert_eq!(journal.note(SceneDetail::MARK, due), Some(3));
    // A rung that went and came back inside an interval is still told of.
    assert_eq!(
        journal.note(SceneDetail::IMAGES, due + RUNG_LINE_INTERVAL),
        Some(1)
    );
    assert_eq!(
        journal.note(SceneDetail::MARK, due + RUNG_LINE_INTERVAL),
        None
    );
    assert_eq!(
        journal.note(SceneDetail::IMAGES, due + RUNG_LINE_INTERVAL),
        None
    );
    assert_eq!(
        journal.note(SceneDetail::IMAGES, due + 2 * RUNG_LINE_INTERVAL),
        Some(2)
    );
    assert_eq!(
        journal.note(SceneDetail::IMAGES, due + 3 * RUNG_LINE_INTERVAL),
        None
    );
}

/// A journal line names the rung, how many changes it stands for, and what
/// the drawn composition and the one refused above it cost against each
/// bound, in key=value form and nothing else.
#[test]
fn a_journal_line_names_the_rung_and_what_refused_the_one_above_it() {
    let cost = |busiest| SceneCost {
        busiest,
        elements: 2 * busiest,
        rasters: 7,
        raster_bytes: 4096,
    };
    let line = rung_line(
        SceneRungs::both(SceneDetail::of(SceneLevel::Notices, true)),
        2,
        cost(30_000),
        Some((SceneDetail::of(SceneLevel::Full, true), cost(40_000))),
    );
    for field in [
        "shell_scene_detail ".to_owned(),
        " rung=Notices+images ".to_owned(),
        " changes=2 ".to_owned(),
        " drawn_busiest=30000 ".to_owned(),
        " drawn_elements=60000 ".to_owned(),
        format!(" busiest_budget={SCENE_ELEMENT_BUDGET} "),
        " refused=Full+images ".to_owned(),
        " refused_busiest=40000 ".to_owned(),
        " refused_raster_bytes=4096".to_owned(),
    ] {
        assert!(line.contains(&field), "{field:?} is missing from {line:?}");
    }
    assert!(!line.contains('\n'), "one line: {line:?}");
}

#[test]
fn style_gallery_scene_picture_tracks_trusted_pixels_and_clears_under_untrusted_paint() {
    let _restore = AppearanceGuard::capture();
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme =
        ThemeName::new(seeddesk_ui::appearance::theme::probe::NAME).unwrap();
    snapshot.theme = Some(Arc::new(seeddesk_ui::appearance::theme::probe::published()));
    visual::adopt(snapshot);

    let _warnings = hold_warnings(3);
    let mut state = ticked_desk_state();
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    let badge = warning_tray_item_rect(shell(state.outputs[0]))
        .expect("ticked desktop bar carries the protected warning badge");
    let picture = super::style_gallery::scene_picture(&state);
    let trusted_at = |x: i32, y: i32| picture.trusted[y as usize * picture.width + x as usize] != 0;

    assert!(
        trusted_at(badge.x + badge.width / 2, badge.y + badge.height / 2),
        "protected warning badge center must be marked trusted"
    );
    let bar = bar_rect(shell(state.outputs[0]));
    assert!(
        !trusted_at(bar.x + 8, bar.y + bar.height / 2),
        "untrusted bar pixels must remain unmarked"
    );
    assert!(
        !trusted_at(20, 20),
        "untrusted desktop background pixels must remain unmarked"
    );

    let output = rect(0, 0, 4, 2);
    let full = SceneRect::from_logical(output);
    let right_half = SceneRect::from_logical(rect(2, 0, 2, 2));
    let untrusted_top = SolidSceneElement {
        rectangle: right_half,
        rgba: [10, 20, 30, 255],
        pointer_opaque: false,
    };
    let trusted_bottom = SolidSceneElement {
        rectangle: full,
        rgba: [22, 22, 22, 255],
        pointer_opaque: false,
    };
    let mut manual = super::style_gallery::Picture::new(4, 2, [0, 0, 0, 255]);
    manual.scene_trusted(
        &[untrusted_top, trusted_bottom],
        &[],
        &[false, true],
        &[],
        output,
        100,
    );
    assert_eq!(
        manual.trusted[0], 1,
        "uncovered trusted pixel stays trusted"
    );
    assert_eq!(
        manual.trusted[3], 0,
        "untrusted layer painted over a trusted pixel clears trust there"
    );

    let mut locked = locked_state();
    locked.outputs = vec![desk_output()];
    rehome_displays(&mut locked);
    refresh_scene(&mut locked);
    let lock_picture = super::style_gallery::scene_picture(&locked);
    assert!(
        lock_picture.trusted.iter().all(|&pixel| pixel != 0),
        "lock screen curtain and prompt must be fully marked trusted"
    );
}

/// The gallery Start menu replaces host `.desktop` entries with deterministic
/// SeedDesk rows using built-in vector marks, answers `"term"` search with
/// SeedTerm, and restores the previous catalog on drop.
#[test]
fn gallery_start_menu_is_deterministic_and_restores_previous_items() {
    let outer = program::hold_test_catalog();
    let sentinel = tempfile::tempdir().expect("sentinel catalog dir");
    seeddesk_atomic_file::write(
        sentinel.path().join("host-sentinel.desktop"),
        "[Desktop Entry]\nType=Application\nName=Host Sentinel\nComment=External host program\nExec=/bin/sh\nCategories=Utility;\n",
    )
    .expect("write sentinel desktop entry");
    outer.publish(sentinel.path());
    let before = menu_items();
    assert!(
        before
            .iter()
            .any(|item| item.name.as_ref() == "Host Sentinel"),
        "outer catalog starts with sentinel entry"
    );
    assert!(
        !before.iter().any(|item| item.name.as_ref() == "SeedTerm"),
        "outer catalog does not carry gallery entries before install"
    );
    {
        let _guard = super::style_gallery::GalleryStartMenu::install();
        let installed = menu_items();
        assert!(
            !installed
                .iter()
                .any(|item| item.name.as_ref() == "Host Sentinel"),
            "gallery Start menu replaces outer host entries"
        );
        let program_rows: Vec<&MenuItem> = installed
            .iter()
            .filter(|item| {
                !matches!(
                    item.filter,
                    MenuFilter::Actions
                        | MenuFilter::Clipboard
                        | MenuFilter::Emoji
                        | MenuFilter::Shortcuts
                )
            })
            .collect();
        for expected in [
            "Calculator",
            "Calendar",
            "Clock",
            "File Explorer",
            "Mutator",
            "Notepad",
            "Paint",
            "SeedTerm",
            "Settings",
            "Task Manager",
        ] {
            assert!(
                program_rows
                    .iter()
                    .any(|item| item.name.as_ref() == expected),
                "deterministic gallery menu includes {expected}"
            );
        }
        assert!(
            program_rows
                .iter()
                .all(|item| matches!(item.mark, WindowMark::Art(_))),
            "gallery Start menu rows use built-in themed marks rather than host icon PNGs"
        );
        let searched = open_desk_menu(ticked_desk_state());
        update_menu_query(|editor| editor.insert_str("term"));
        let current = menu_items();
        let layout = menu_layout(shell(searched.outputs[0])).expect("start menu layout");
        assert!(
            layout
                .matched
                .iter()
                .any(|&index| current[index].name.as_ref() == "SeedTerm"),
            "searching \"term\" finds SeedTerm in the deterministic gallery menu"
        );
        reset_menu_session();
    }
    let after = menu_items();
    assert!(
        after
            .iter()
            .any(|item| item.name.as_ref() == "Host Sentinel"),
        "dropping GalleryStartMenu restores the previous catalog"
    );
    assert!(
        !after.iter().any(|item| item.name.as_ref() == "SeedTerm"),
        "gallery entries are gone after GalleryStartMenu drops"
    );
    assert_eq!(before.len(), after.len());
}

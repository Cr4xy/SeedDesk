use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rect, validated_wake, AppearanceGuard,
};
use layout::{Axis, Plan};
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use theme_access::{grant_for_test, Operation::ReactToWindows};

fn spec() -> Dimensions {
    theme::named("drafting-room").unwrap().dimensions.unwrap()
}

fn fixture_plan_on(spec: Dimensions, grid: OutputGrid) -> Plan {
    Plan {
        area: rect(100, 40, 1800, 980),
        grid,
        spec,
        advance: 13,
        height: 25,
    }
}

fn fixture_plan(spec: Dimensions) -> Plan {
    fixture_plan_on(
        spec,
        OutputGrid {
            output: rect(0, 0, 1920, 1080),
            scale_percent: 100,
        },
    )
}

#[test]
fn exact_chains_use_visible_edges_and_deterministic_common_tracks() {
    let plan = fixture_plan(spec());
    let mut walls = [
        rect(40, 100, 290, 430),
        rect(530, 200, 280, 400),
        rect(1010, 180, 210, 420),
        rect(1420, 80, 350, 380),
    ];
    let lines = plan.solve(&mut walls);
    assert_eq!(lines.len(), 3);
    for line in &lines {
        assert!(line.equal);
        assert_eq!(line.length(), 200);
        assert_eq!(line.bounds.y + line.bounds.height / 2, 330);
    }
    walls.reverse();
    assert_eq!(lines, plan.solve(&mut walls));
    walls[3].x += 1;
    let lines = plan.solve(&mut walls);
    assert_eq!(
        lines
            .iter()
            .map(|d| (d.length(), d.equal))
            .collect::<Vec<_>>(),
        [(200, true), (200, true), (201, false)]
    );
    // The cropped first window is still measured from x=330. Moving
    // that edge outside the work area must never measure from x=100.
    walls[0].x -= 260;
    assert_eq!(plan.solve(&mut walls).len(), 2);
    let narrow = Dimensions {
        axes: Axes::Vertical,
        size: 16,
        clearance: 20,
        limit: 1,
    };
    narrow.validate().unwrap();
    let mut turned = walls.map(|r| Axis::Down.orient(r));
    let mut vertical = fixture_plan(narrow);
    vertical.area = Axis::Down.orient(plan.area);
    vertical.grid.output = Axis::Down.orient(plan.grid.output);
    let lines = vertical.solve(&mut turned);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].length(), 200);
    assert!(!lines[0].equal);
    assert!(vertical.solve(&mut walls).is_empty());
}

#[test]
fn cuts_split_intervals_and_crossing_labels_make_room_or_withdraw() {
    let _restore = AppearanceGuard::theme("drafting-room", |_| {});
    let mut walls = [
        rect(200, 150, 300, 600),
        rect(900, 150, 300, 600),
        rect(590, 310, 235, 320),
    ];
    let grid = OutputGrid {
        output: rect(-113, 0, 2100, 1080),
        scale_percent: 125,
    };
    let plan = fixture_plan_on(spec(), grid);
    let lines = plan.solve(&mut walls);
    assert_eq!(lines.len(), 1);
    let line = lines[0];
    assert_eq!(line.length(), 500);
    assert!(line.bounds.bottom() < 310);
    let art = ink::draw(spec(), plan.area, grid, &mut walls).unwrap();
    assert_eq!(art.images.len(), 4);
    let shell = &theme::current().palette.shell;
    let font = ShellFont {
        face: theme::Face::JetbrainsMono,
        size: 21.,
        line_height: 25,
    };
    for (image, digit) in art.images.iter().zip(["5", "0", "0"]) {
        assert_eq!(
            image.image.id,
            text_raster(font, digit, shell.text.to_rgba(), grid)
                .unwrap()
                .image
                .id
        );
    }
    for image in &art.images {
        assert!(image.rectangle.fits(line.bounds));
        assert!(walls.iter().all(|w| !image.rectangle.intersects(*w)));
    }
    for stroke in art.solids.iter().filter(|s| s.rgba[3] == 255) {
        assert!(stroke.rectangle.fits(line.bounds));
    }
    walls[1].y = 100;
    walls[1].height = 690;
    assert!(plan.solve(&mut walls).is_empty());
    // Each opposed pair alone prefers the centre. They cannot both
    // occupy it, even when one is a vertical reading with upright type.
    let plan = fixture_plan(spec());
    let mut cross = [
        rect(200, 410, 200, 180),
        rect(1000, 410, 200, 180),
        rect(630, 200, 140, 100),
        rect(630, 700, 140, 100),
    ];
    let lines = plan.solve(&mut cross);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].axis, Axis::Across);
    // With the ends extended over the right window, two shorter
    // vertical bays can instead share a track to the right of the first.
    for r in &mut cross {
        if r.width == 140 {
            r.width = 560;
        }
    }
    let lines = plan.solve(&mut cross);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[2].axis, Axis::Across);
    for line in &lines[..2] {
        assert!(line.equal);
        assert_eq!(line.length(), 110);
        assert!(!SceneRect::from_logical(line.bounds).intersects(lines[2].bounds));
    }
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("drafting-room", |_| {})
    } else {
        AppearanceGuard::theme("drafting-room", |_| {})
    };
    base.with_cleanup(|| {
        retained_scene::reset_session();
        shown_text::reset();
        reset_portal_indicators();
    })
}

fn desk() -> DesktopState {
    let mut state = desk_state();
    state.windows.truncate(2);
    state.windows[0].decoration = WindowDecoration::Server;
    state.windows[0].title = "Section".into();
    state.windows[0].rectangle = rect(220, 185, 340, 470);
    state.windows[1].rectangle = rect(781, 185, 320, 460);
    migrate_state(state)
}

#[test]
fn fractional_ink_tracks_real_motion_without_owning_input_or_a_clock() {
    let _reset = guard();
    let mut state = desk();
    state.displays[0].scale_percent = 125;
    refresh_scene(&mut state);
    assert!(state.background_rasters.is_empty());
    let before = (
        state.scene.clone(),
        state.capture_scene.clone(),
        state.background.clone(),
    );
    grant_for_test(&mut state, &[ReactToWindows]);
    refresh_scene(&mut state);
    assert_eq!(state.scene, before.0);
    assert_eq!(state.capture_scene, before.1);
    assert!(state.background[before.2.len()..]
        .iter()
        .all(|s| !s.pointer_opaque));
    let first = state.background_rasters.clone();
    let grid = OutputGrid::of(&state, 0);
    let shell = &theme::current().palette.shell;
    let font = ShellFont {
        face: theme::Face::JetbrainsMono,
        size: 21.,
        line_height: 25,
    };
    assert_eq!(first.len(), 4);
    for (r, digit) in first.iter().zip(["2", "7", "6"]) {
        assert_eq!(
            r.image.id,
            text_raster(font, digit, shell.text.to_rgba(), grid)
                .unwrap()
                .image
                .id
        );
    }
    assert!(first
        .iter()
        .all(|r| !r.pointer_opaque && r.rectangle.fits(rect(560, 185, 221, 460))));
    assert!(!shown_text::shown()
        .lines()
        .iter()
        .any(|l| l.text.contains("276")));
    let mut peak = (0, 0);
    let start = seeddesk_core::clock::measurement();
    for dx in 0..120 {
        state.windows[1].rectangle.x = 781 + dx;
        let walls = state.windows.clone();
        state.background.clone_from(&before.2);
        state.background_rasters.clear();
        append(&mut state, false);
        assert_eq!(state.windows, walls);
        assert_eq!(state.background_rasters.len(), 4);
        let count = state.background.len() - before.2.len() + state.background_rasters.len();
        let bytes: usize = state
            .background_rasters
            .iter()
            .map(|r| r.image.pixels.len())
            .sum();
        peak = (peak.0.max(count), peak.1.max(bytes));
        assert!(count < 240 && bytes <= MAX_BYTES);
        std::hint::black_box(composition_identity(
            &state.background,
            &state.background_rasters,
        ));
    }
    eprintln!(
        "120 moving layouts and background hashes in {:?}, peak {} placements and {} raster bytes",
        seeddesk_core::clock::measured_since(start),
        peak.0,
        peak.1
    );
    state.windows[1].rectangle.x = 781;
    state.windows[1].title = "The geometry has not changed".into();
    refresh_scene(&mut state);
    assert_eq!(first, state.background_rasters);
    assert_eq!(validated_wake(state, 1_000_000).wake_after_micros, None);
}

fn check_both(
    state: &DesktopState,
    trees: &mut [Option<SceneTree>; 2],
    ids: &[u64],
    present: bool,
) {
    let gpu = &state.appearance.gpu_scene;
    for (tree, payload) in trees
        .iter_mut()
        .zip([&gpu.retained_scene, &gpu.capture_retained_scene])
    {
        let payload = payload.as_ref().unwrap();
        let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default()).unwrap();
        if payload.is_full_reset {
            *tree = Some(SceneTree::new(batch.scene_id));
        }
        let tree = tree.as_mut().unwrap();
        tree.apply_batch(batch).unwrap();
        for &id in ids {
            assert_eq!(tree.nodes().values().any(|node|
                matches!(&node.kind, NodeKind::Image{resource_id,..} if resource_id.0 == id)), present);
        }
    }
}

#[test]
fn final_privacy_decisions_remove_dimensions_from_both_retained_trees_even_during_selection() {
    for condition in 0..10 {
        let _reset = guard_for(matches!(condition, 1 | 2 | 4));
        let mut state = desk();
        grant_for_test(&mut state, &[ReactToWindows]);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        let ids: Vec<_> = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect();
        assert_eq!(ids.len(), 4);
        let mut trees = [None, None];
        check_both(&state, &mut trees, &ids, true);
        let bounds = shown_text::shown()
            .lines()
            .iter()
            .find(|line| &*line.text == "Section")
            .unwrap()
            .bounds();
        state.pointer = Point {
            x: f64::from(bounds.x + 2),
            y: f64::from(bounds.y + bounds.height / 2),
        };
        let mut modifiers = held_modifiers();
        modifiers.alt = true;
        let previous = HELD_MODIFIERS.with(|held| held.replace(modifiers));
        shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, true, None);
        HELD_MODIFIERS.with(|held| held.set(previous));
        state.pointer.x += 28.;
        assert!(shown_text::motion(&state));
        assert!(shown_text::holding());
        state.windows[0].title = "Changed".into();
        match condition {
            0 => grant_for_test(&mut state, &[]),
            1 => state.target_geometry.caret_sensitive = true,
            2 => state.target_geometry.host_card_shown = true,
            3 => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
            4 => {
                attach_portal_monitor_share(
                    &mut state,
                    "/org/freedesktop/portal/desktop/session/1_2/share",
                    91,
                    1,
                );
                assert!(theme_access::allows(&state, ReactToWindows));
            }
            5 => {
                Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                    Some("b".repeat(32))
            }
            _ => {
                let mut snapshot = visual::current();
                match condition {
                    6 => snapshot.preferences.high_contrast = true,
                    7 => snapshot.preferences.reduced_motion = true,
                    8 => snapshot.preferences.screen_effects = false,
                    _ => snapshot = visual::Snapshot::default(),
                }
                visual::adopt(snapshot);
            }
        }
        refresh_scene(&mut state);
        assert!(state.background_rasters.is_empty(), "condition {condition}");
        check_both(&state, &mut trees, &ids, false);
    }
    // Built-in Drafting Room stays visible across sensitive fields, host cards
    // and passive sharing indicators.
    for condition in [1, 2, 4] {
        let _reset = guard();
        let mut state = desk();
        grant_for_test(&mut state, &[ReactToWindows]);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        assert_eq!(state.background_rasters.len(), 4);
        match condition {
            1 => state.target_geometry.caret_sensitive = true,
            2 => state.target_geometry.host_card_shown = true,
            _ => attach_portal_monitor_share(
                &mut state,
                "/org/freedesktop/portal/desktop/session/1_2/share",
                91,
                1,
            ),
        }
        refresh_scene(&mut state);
        assert_eq!(
            state.background_rasters.len(),
            4,
            "built-in drafting-room stays visible for condition {condition}"
        );
    }
}

#[test]
fn only_ordinary_outlines_on_unoccupied_builtin_paper_are_measured() {
    let _reset = guard();
    let mut state = desk();
    let output = shell_outputs(&state)[0];
    let area = sheet(&state, 0, output).unwrap();
    assert!(area.bottom() < work_area(output).bottom());
    assert_eq!(windows(&state, area).unwrap().len(), 2);
    let ordinary = state.windows[1].clone();
    for exclusion in 0..6 {
        let target = &mut state.windows[1];
        *target = ordinary.clone();
        match exclusion {
            0 => target.presentation.pointer_input = WindowPointerInput::Desktop,
            1 => target.presentation.minimized = true,
            2 => target.presentation.shown = false,
            3 => target.parent = Some(1),
            4 => target.client_modal = true,
            _ => target.mapped = false,
        }
        assert!(windows(&state, area).is_none());
    }
    state.windows[1] = ordinary;
    state.background.push(SolidSceneElement {
        rectangle: SceneRect::from_logical(rect(
            area.x + DESKTOP_TILE_WIDTH + 10,
            area.y + 5,
            10,
            10,
        )),
        rgba: theme::current().palette.shell.text.premultiplied(),
        pointer_opaque: false,
    });
    assert!(sheet(&state, 0, output).unwrap().x >= area.x + 2 * DESKTOP_TILE_WIDTH);
    grant_for_test(&mut state, &[ReactToWindows]);
    append(&mut state, true);
    assert!(state.background_rasters.is_empty());
    state.windows = vec![state.windows[0].clone(); MAX_WINDOWS + 1];
    assert!(windows(&state, area).is_none());
    let _solid = AppearanceGuard::theme("drafting-room", |s| {
        s.preferences.background = visual::Background::Solid { rgb: [1, 2, 3] }
    });
    assert!(sheet(&state, 0, output).is_none());
}

#[test]
fn real_pixel_lengths_govern_equality_and_dense_sheets_are_bounded() {
    let _reset = guard();
    let grid = OutputGrid {
        output: rect(0, 0, 1920, 1080),
        scale_percent: 125,
    };
    let mut walls = [
        rect(120, 150, 280, 420),
        rect(602, 150, 300, 420),
        rect(1105, 150, 300, 420),
    ];
    // Both gaps span 253 real display pixels even though their logical widths
    // differ by one (202 vs 203), so they read 253 px and match. Moving the
    // third window left by one logical pixel gives matching logical widths
    // (202 vs 202) that render as 253 px and 252 px, breaking equality.
    assert_eq!(grid.device_x(602) - grid.device_x(400), 253);
    assert_eq!(grid.device_x(1105) - grid.device_x(902), 253);
    assert_eq!(grid.device_x(1104) - grid.device_x(902), 252);
    let drawing = fixture_plan_on(spec(), grid);
    let shell = &theme::current().palette.shell;
    let font = ShellFont {
        face: theme::Face::JetbrainsMono,
        size: 21.,
        line_height: 25,
    };
    let accent = shell.focus_border.premultiplied();
    for (right_x, second_px, matched) in [(1105, 253, true), (1104, 252, false)] {
        walls[2].x = right_x;
        let lines = drawing.solve(&mut walls);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].length(), 253);
        assert_eq!(lines[1].length(), second_px);
        let art = ink::draw(spec(), drawing.area, grid, &mut walls).unwrap();
        assert_eq!(art.images.len(), 8);
        for (index, value) in [253, second_px].into_iter().enumerate() {
            let text = value.to_string();
            for offset in 0..text.len() {
                assert_eq!(
                    art.images[index * 4 + offset].image.id,
                    text_raster(font, &text[offset..=offset], shell.text.to_rgba(), grid)
                        .unwrap()
                        .image
                        .id
                );
            }
        }
        for line in &lines {
            assert_eq!(line.equal, matched);
            assert_eq!(
                art.solids
                    .iter()
                    .filter(|s| s.rgba == accent && s.rectangle.fits(line.bounds))
                    .count(),
                if matched { 14 } else { 0 }
            );
        }
    }
    // The smallest vertical gap at this text size leaves only 13
    // device pixels in one arm at 150%. Preserve the lettering, its
    // six-pixel breathing space and every other measurement across
    // scales, including extra digits when scaled readings cross 100 px.
    let mut stack = [
        rect(200, 100, 300, 140),
        rect(200, 301, 300, 140),
        rect(200, 502, 300, 140),
        rect(200, 842, 300, 140),
    ];
    for scale_percent in [100, 125, 150, 175, 250] {
        let grid = OutputGrid {
            scale_percent,
            ..grid
        };
        let scaled_drawing = fixture_plan_on(spec(), grid);
        let expected = [
            grid.device_y(301) - grid.device_y(240),
            grid.device_y(502) - grid.device_y(441),
            grid.device_y(842) - grid.device_y(642),
        ];
        let lines = scaled_drawing.solve(&mut stack);
        assert_eq!(
            lines.iter().map(|l| l.length()).collect::<Vec<_>>(),
            expected,
            "scale {scale_percent}"
        );
        assert_eq!(
            lines.iter().map(|l| l.equal).collect::<Vec<_>>(),
            [
                expected[0] == expected[1],
                expected[0] == expected[1] || expected[1] == expected[2],
                expected[1] == expected[2],
            ],
            "scale {scale_percent}"
        );
        let expected_images: usize = expected
            .iter()
            .map(|value| value.to_string().len() + 1)
            .sum();
        let art = ink::draw(spec(), scaled_drawing.area, grid, &mut stack).unwrap();
        assert_eq!(art.images.len(), expected_images, "scale {scale_percent}");
        let mut cursor = 0;
        for value in expected {
            let text = value.to_string();
            for offset in 0..text.len() {
                assert_eq!(
                    art.images[cursor + offset].image.id,
                    text_raster(font, &text[offset..=offset], shell.text.to_rgba(), grid)
                        .unwrap()
                        .image
                        .id,
                    "scale {scale_percent}"
                );
            }
            cursor += text.len() + 1;
        }
        for line in &lines {
            let start = grid.device_y(line.bounds.y);
            let end = grid.device_y(line.bounds.bottom());
            let mid = start + (end - start) / 2;
            let top = mid - grid.device_offset(25) / 2 - grid.device_offset(6);
            let bottom = top + grid.device_offset(25) + 2 * grid.device_offset(6);
            let keep_clear = grid.device_rect(
                grid.device_x(200),
                top,
                grid.device_offset(300),
                bottom - top,
            );
            assert!(
                art.solids
                    .iter()
                    .filter(|s| s.rgba[3] == 255)
                    .all(|s| !s.rectangle.overlaps(keep_clear)),
                "scale {scale_percent}"
            );
        }
    }
    // A 600-logical-pixel vertical gap at 200% scale on a secondary output
    // reads 1200 px (4 digits instead of 3); reserve enough upright label width.
    let second_grid = OutputGrid {
        output: rect(1920, 0, 1920, 1080),
        scale_percent: 200,
    };
    let second_area = rect(2020, 40, 1800, 980);
    let mut wide_vertical = [rect(2120, 80, 300, 120), rect(2120, 800, 300, 120)];
    let second_plan = Plan {
        area: second_area,
        ..fixture_plan_on(spec(), second_grid)
    };
    let lines = second_plan.solve(&mut wide_vertical);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].length(), 1200);
    let art = ink::draw(spec(), second_area, second_grid, &mut wide_vertical).unwrap();
    assert_eq!(art.images.len(), 5);
    for (image, digit) in art.images.iter().zip(["1", "2", "0", "0"]) {
        assert_eq!(
            image.image.id,
            text_raster(font, digit, shell.text.to_rgba(), second_grid)
                .unwrap()
                .image
                .id
        );
    }
    assert!(art
        .images
        .iter()
        .all(|image| image.rectangle.fits(lines[0].bounds)));
    let mut walls: Vec<_> = (0..MAX_WINDOWS as i32)
        .map(|n| rect(140 + (n % 6) * 285, 80 + (n / 6) * 235, 125, 119))
        .collect();
    let small = Dimensions {
        size: 14,
        clearance: 4,
        limit: 8,
        axes: Axes::Both,
    };
    small.validate().unwrap();
    let drawing = Plan {
        height: 18,
        advance: 9,
        ..fixture_plan(small)
    };
    let lines = drawing.solve(&mut walls);
    assert_eq!(lines.len(), 8);
    for (index, line) in lines.iter().enumerate() {
        let r = SceneRect::from_logical(line.bounds);
        assert!(r.fits(drawing.area));
        assert!(walls.iter().all(|&w| !r.intersects(w)));
        assert!(lines[..index]
            .iter()
            .all(|other| !r.intersects(other.bounds)));
    }
}

#[test]
fn blueprint_paper_stays_visible_without_measurable_window_gaps_and_hides_when_disallowed() {
    let _reset = guard();
    let mut state = desk();
    let single = state.windows[0].clone();
    state.windows.clear();
    retained_scene::reset_session();
    refresh_scene(&mut state);
    let plain_background = state.background.clone();
    let plain_id = state.background_id;

    let shell_text = theme::current().palette.shell.text;
    let border_rgba = shell_text.with_alpha(118).premultiplied();
    let major_rgba = shell_text.with_alpha(72).premultiplied();
    let minor_rgba = shell_text.with_alpha(38).premultiplied();
    let tick_rgba = shell_text.with_alpha(164).premultiplied();
    let mut trees = [None, None];
    let check_paper = |state: &DesktopState, trees: &mut [Option<SceneTree>; 2], present: bool| {
        let gpu = &state.appearance.gpu_scene;
        for (tree, payload) in trees
            .iter_mut()
            .zip([&gpu.retained_scene, &gpu.capture_retained_scene])
        {
            let payload = payload.as_ref().unwrap();
            let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default()).unwrap();
            if payload.is_full_reset {
                *tree = Some(SceneTree::new(batch.scene_id));
            }
            let tree = tree.as_mut().unwrap();
            tree.apply_batch(batch).unwrap();
            let has_paper = tree.nodes().values().any(|node| {
                matches!(
                    &node.kind,
                    NodeKind::SolidRuns { runs, .. }
                        if runs.iter().any(|run| run.rgba == major_rgba || run.rgba == border_rgba)
                )
            });
            assert_eq!(has_paper, present);
        }
    };

    let output = shell_outputs(&state)[0];
    let area = sheet(&state, 0, output).unwrap();
    check_paper(&state, &mut trees, false);
    grant_for_test(&mut state, &[ReactToWindows]);
    refresh_scene(&mut state);
    let paper_only = state.background[plain_background.len()..].to_vec();
    assert!(!paper_only.is_empty());
    assert!(state.background_rasters.is_empty());
    assert_ne!(state.background_id, plain_id);
    assert!(paper_only
        .iter()
        .all(|s| !s.pointer_opaque && s.rgba[3] < 255 && s.rectangle.fits(area)));
    for rgba in [border_rgba, major_rgba, minor_rgba, tick_rgba] {
        assert!(paper_only.iter().any(|s| s.rgba == rgba));
    }
    check_paper(&state, &mut trees, true);

    // One window, two overlapping windows, and more than MAX_WINDOWS windows
    // omit window measurements while keeping the blueprint sheet intact.
    state.windows = vec![single.clone()];
    refresh_scene(&mut state);
    assert!(state.background_rasters.is_empty());
    assert_eq!(&state.background[plain_background.len()..], paper_only);
    check_paper(&state, &mut trees, true);

    let mut overlapping = single.clone();
    overlapping.id += 10;
    overlapping.rectangle.x += 40;
    state.windows = vec![single.clone(), overlapping];
    refresh_scene(&mut state);
    assert!(state.background_rasters.is_empty());
    assert_eq!(&state.background[plain_background.len()..], paper_only);
    check_paper(&state, &mut trees, true);

    state.windows = (0..=MAX_WINDOWS)
        .map(|i| {
            let mut w = single.clone();
            w.id += i as u64;
            w
        })
        .collect();
    refresh_scene(&mut state);
    assert!(state.background_rasters.is_empty());
    assert_eq!(&state.background[plain_background.len()..], paper_only);
    check_paper(&state, &mut trees, true);

    // HiDPI scaling widens major lines to one logical pixel while keeping
    // minor lines at one crisp device pixel inside the sheet.
    let hidpi_grid = OutputGrid {
        output: output.rectangle,
        scale_percent: 200,
    };
    let hidpi = ink::draw(spec(), area, hidpi_grid, &mut []).unwrap();
    assert!(hidpi.images.is_empty());
    assert!(hidpi
        .solids
        .iter()
        .all(|s| s.rgba[3] < 255 && s.rectangle.fits(area)));
    let one_device = hidpi_grid.device_units(1);
    let two_device = hidpi_grid.device_units(2);
    let major_strokes: Vec<_> = hidpi
        .solids
        .iter()
        .filter(|s| s.rgba == major_rgba)
        .collect();
    let minor_strokes: Vec<_> = hidpi
        .solids
        .iter()
        .filter(|s| s.rgba == minor_rgba)
        .collect();
    assert!(!major_strokes.is_empty() && !minor_strokes.is_empty());
    assert!(major_strokes
        .iter()
        .all(|s| s.rectangle.width.min(s.rectangle.height) == two_device));
    assert!(minor_strokes
        .iter()
        .all(|s| s.rectangle.width.min(s.rectangle.height) == one_device));

    // Revoking access or replacing the built-in background removes the sheet.
    state.windows.clear();
    grant_for_test(&mut state, &[]);
    refresh_scene(&mut state);
    assert_eq!(state.background, plain_background);
    check_paper(&state, &mut trees, false);

    grant_for_test(&mut state, &[ReactToWindows]);
    let _solid = AppearanceGuard::theme("drafting-room", |s| {
        s.preferences.background = visual::Background::Solid { rgb: [1, 2, 3] }
    });
    refresh_scene(&mut state);
    check_paper(&state, &mut trees, false);
}

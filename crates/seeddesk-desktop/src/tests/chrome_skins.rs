//! Tests shell chrome skins and window frames under Original and themed variants, verifying that
//! protected security decisions keep the built-in appearance.
use super::*;
use seeddesk_core::desktop_protocol::{
    validate_scene_backdrops, validate_scene_boxes, validate_scene_presentations, BackdropBlur,
    BoxCorner, BoxShape, GpuScene, SceneBackdrop,
};
use seeddesk_ui::appearance::skin::recipe::{SkinRecipe, SkinRecipes};
use seeddesk_ui::appearance::skin::{self, Kind};
use seeddesk_ui::appearance::theme::{Color, Face, Faces, Shadow, Theme, ThemeName};
use seeddesk_ui::appearance::{self as visual, Snapshot};

/// Unavailable audio sources keep their explanatory words legible. Their
/// face is a disabled surface, not the ink used for a disabled label.
#[test]
fn unavailable_capture_toggles_keep_readable_labels_and_refuse_input() {
    let _restore = AppearanceGuard::capture();
    let _clock = StableTargetClock::new();
    let _ = settle_mouse();
    sound::stand_in_capture(sound::CaptureSources {
        server_checked: true,
        server_available: true,
        microphone_known: true,
        system_known: true,
        microphone: None,
        microphone_muted: None,
        system: None,
    });
    for shipped in seeddesk_ui::appearance::theme::SHIPPED {
        for contrast in [false, true] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.theme = ThemeName::new(shipped.name).unwrap();
            snapshot.preferences.high_contrast = contrast;
            visual::adopt(snapshot);
            let state = snipping_state(Point { x: 600.0, y: 400.0 }, &[desk_output()]);
            let (mut state, _) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
            fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
            let _ = advance_motion(&mut state, SETTLED_TRANSITIONS_MICROS);
            refresh_scene(&mut state);
            let snip = snip_state(&state).unwrap();
            let recording = snip_layout(&state, &snip).unwrap().recording.unwrap();
            let picture = style_gallery::scene_picture(&state);
            let pixel = |x: i32, y: i32| -> [u8; 3] {
                picture.pixels[(y as usize * picture.width + x as usize) * 4..][..3]
                    .try_into()
                    .unwrap()
            };
            for (control, key) in [
                (recording.microphone, MICROPHONE_EVDEV_CODE),
                (recording.system, SYSTEM_AUDIO_EVDEV_CODE),
            ] {
                let ground = pixel(control.x + control.width / 2, control.y + 3);
                let mut strongest: f64 = 1.0;
                for y in control.y + 5..control.bottom() - 5 {
                    for x in control.x + 8..control.right() - 8 {
                        strongest = strongest.max(visual::contrast_ratio(pixel(x, y), ground));
                    }
                }
                assert!(strongest >= 4.5,
                    "{} (contrast {contrast}): unavailable audio label reaches only {strongest:.2}:1",
                    shipped.name);
                let (clicked, action) = press_in(state.clone(), control);
                assert_eq!(action, DesktopAction::None);
                let (keyed, action) = snip_key(clicked, key);
                assert_eq!(action, DesktopAction::None);
                let after = snip_state(&keyed).unwrap();
                assert!(!after.microphone && !after.system);
            }
            style_gallery::keep_scene(
                &state,
                &format!(
                    "capture-disabled-{}-text-100{}",
                    shipped.name,
                    if contrast { "-contrast" } else { "" }
                ),
            );
        }
    }
}

fn themed(skin_recipes: SkinRecipes, window: Shadow) -> AppearanceGuard {
    adopting(|theme| {
        theme.skin_recipes = skin_recipes;
        theme.elevation.shell.window = window;
        theme.validate().expect("a drawable theme");
    })
}

fn recipe(written: serde_json::Value) -> SkinRecipe {
    serde_json::from_value(written).expect("a recipe")
}

/// Frosted glass: the veil blurs what it stands over by the theme's veil blur.
fn frost_recipe() -> SkinRecipe {
    recipe(serde_json::json!({ "base": { "look_blur": 1.0 }, "ops": [] }))
}

fn frosted(blur: i32) -> AppearanceGuard {
    adopting(|theme| {
        theme.skin_recipes = SkinRecipes::default().with(Kind::Veil, frost_recipe());
        theme.elevation.shell.veil_blur = blur;
        theme.validate().expect("a drawable theme");
    })
}

/// A ring of four corner brackets, two arms each, in the look's rest colour.
fn brackets_recipe() -> SkinRecipe {
    let arm = |less: f32| {
        serde_json::json!({ "short": 0.5, "cap": { "short": 0.25, "floor": { "outline": 3.0 } },
            "less": { "outline": less } })
    };
    let ops: Vec<_> = [
        ("top", "start"),
        ("left", "start"),
        ("top", "end"),
        ("right", "start"),
        ("bottom", "end"),
        ("right", "end"),
        ("bottom", "start"),
        ("left", "end"),
    ]
    .into_iter()
    .map(|(place, side)| {
        let rect = if matches!(place, "top" | "bottom") {
            serde_json::json!({ "align_x": side, "width": arm(0.0) })
        } else {
            serde_json::json!({ "align_y": side, "height": arm(1.0) })
        };
        serde_json::json!({ "within": place,
            "draw": { "box": { "rect": rect, "fill": { "solid": "rest" } } } })
    })
    .collect();
    recipe(serde_json::json!({ "ops": ops }))
}

/// A reading drawn as a row of blocks with gaps between them.
fn segmented_recipe() -> SkinRecipe {
    recipe(serde_json::json!({ "ops": [
        { "draw": { "box": { "corners": { "form": "look" }, "fill": { "solid": "rest" } } } },
        { "within": "filled", "draw": { "repeat": {
            "axis": "x",
            "cells": { "every": { "size": { "cross": 2.0, "least": 1.0 } } },
            "gap": { "cross": 0.5, "least": 1.0 },
            "ops": [{ "draw": { "box": {
                "corners": { "form": "look" }, "fill": { "solid": "mark" } } } }],
        } } },
    ] }))
}

/// A veil ruled with a line every four pixels.
fn scanlines_recipe() -> SkinRecipe {
    recipe(
        serde_json::json!({ "ops": [{ "draw": { "tiles": { "down": { "px": 4.0 }, "marks": [
        { "rect": { "align_y": "end", "height": { "px": 1.0 } }, "color": "face" },
    ] } } }] }),
    )
}

/// A curtain ruled into a grid forty pixels apart.
fn lattice_recipe() -> SkinRecipe {
    recipe(serde_json::json!({ "ops": [{ "draw": { "tiles": {
        "across": { "px": 40.0 }, "down": { "px": 40.0 }, "marks": [
            { "rect": { "width": { "px": 1.0 } }, "color": "mark" },
            { "rect": { "height": { "px": 1.0 } }, "color": "mark" },
        ] } } }] }))
}

fn adopting(adjust: impl FnOnce(&mut Theme)) -> AppearanceGuard {
    let mut theme = Theme::original();
    theme.name = "varied".to_owned();
    theme.label = "Varied".to_owned();
    adjust(&mut theme);
    AppearanceGuard::published(theme, |_| {})
}

fn faced(faces: Faces) -> AppearanceGuard {
    let mut theme = Theme::original();
    theme.name = "faced".to_owned();
    theme.label = "Faced".to_owned();
    theme.typography.faces = faces;
    AppearanceGuard::published(theme, |_| {})
}

fn varied() -> AppearanceGuard {
    themed(
        SkinRecipes::default()
            .with(Kind::FocusBorder, brackets_recipe())
            .with(Kind::CaptureOutline, brackets_recipe())
            .with(Kind::Progress, segmented_recipe())
            .with(Kind::Veil, scanlines_recipe())
            .with(Kind::Curtain, lattice_recipe()),
        Shadow::NONE,
    )
}

fn glow() -> Shadow {
    Shadow {
        offset: [0, 3],
        blur: 8,
        spread: 1,
        color: Color::rgba(0, 220, 255, 150),
    }
}

fn added(before: &[SolidSceneElement], after: &[SolidSceneElement]) -> Vec<SolidSceneElement> {
    let mut left = before.to_vec();
    after
        .iter()
        .filter(|element| {
            if let Some(at) = left.iter().position(|old| old == *element) {
                left.swap_remove(at);
                false
            } else {
                true
            }
        })
        .cloned()
        .collect()
}

fn broker_accepts(state: &DesktopState) {
    let gpu = &state.appearance.gpu_scene;
    gpu.validate(&state.windows, &state.outputs)
        .expect("the broker admits the GPU scene");
    gpu.validate_texture_budget(&state.outputs, &state.displays)
        .expect("the broker's textures stretch to it");
    validate_scene_boxes(&gpu.scene_boxes, state.scene.len()).unwrap();
    validate_scene_boxes(&gpu.capture_boxes, state.capture_scene.len()).unwrap();
    validate_scene_backdrops(&gpu.scene_backdrops, state.scene.len()).unwrap();
    validate_scene_backdrops(&gpu.capture_backdrops, state.capture_scene.len()).unwrap();
    validate_scene_presentations(
        &gpu.scene_presentations,
        &gpu.scene_backdrops,
        state.scene.len(),
    )
    .unwrap();
    validate_scene_presentations(
        &gpu.capture_presentations,
        &gpu.capture_backdrops,
        state.capture_scene.len(),
    )
    .unwrap();
}

fn recomposed(state: &DesktopState) -> Vec<SolidSceneElement> {
    let mut state = state.clone();
    refresh_scene(&mut state);
    state.scene.clone()
}

fn in_colour(scene: &[SolidSceneElement], rgba: [u8; 4]) -> Vec<SceneRect> {
    scene
        .iter()
        .filter(|element| element.rgba == rgba)
        .map(|element| element.rectangle)
        .collect()
}

fn covers(rectangles: &[SceneRect], x: i32, y: i32) -> bool {
    let unit = i64::from(SCENE_UNITS_PER_PIXEL);
    let (x, y) = (
        i64::from(x) * unit + unit / 2,
        i64::from(y) * unit + unit / 2,
    );
    rectangles.iter().any(|rectangle| {
        i64::from(rectangle.x) <= x
            && x < rectangle.right()
            && i64::from(rectangle.y) <= y
            && y < rectangle.bottom()
    })
}

fn area_of(rectangles: &[SceneRect]) -> i64 {
    rectangles
        .iter()
        .map(|rectangle| i64::from(rectangle.width) * i64::from(rectangle.height))
        .sum()
}

fn sharing_prompt_held_half_way() -> DesktopState {
    let plain = MOD_NONE;
    let state = interaction_underlay("consent");
    let began = fixed_keyboard_clock();
    let (state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    let state = walk_to(state, |stop| stop.role == "list_item");
    let (state, _, _) = ring_key(state, plain, RETURN_EVDEV_CODE);
    let (state, _, _) = ring_release(state, RETURN_EVDEV_CODE);
    let state = walk_to(state, grants_permission);
    let (state, _, _) = ring_key(state, plain, RETURN_EVDEV_CODE);
    fix_keyboard_clock(began + Duration::from_millis(500));
    ring_wake(state, 500_000).0
}

#[test]
fn the_grant_ring_and_hold_bar_keep_their_builtin_shapes() {
    let state = sharing_prompt_held_half_way();
    let outline = generation_state(&state)
        .shell_focus
        .as_ref()
        .and_then(|focus| focus.outline)
        .expect("the ring stands on the granting button");
    let edge = 2 * SCENE_UNITS_PER_PIXEL;
    let ink = window_button_focus_edge_rgba();
    let within = |outer: SceneRect, rectangle: &SceneRect| {
        rectangle.x >= outer.x
            && rectangle.right() <= outer.right()
            && rectangle.y >= outer.y
            && rectangle.bottom() <= outer.bottom()
    };
    // The track the bar fills, under the ring, and the band the ring stands
    // in round the control, which nothing else in its colour shares.
    let track = SceneRect {
        x: outline.x,
        y: outline.y + outline.height + edge,
        width: outline.width,
        height: 3 * SCENE_UNITS_PER_PIXEL,
    };
    let band = SceneRect {
        x: outline.x - edge,
        y: outline.y - edge,
        width: outline.width + 2 * edge,
        height: outline.height + 2 * edge,
    };
    let split = |scene: &[SolidSceneElement]| -> (Vec<SceneRect>, Vec<SceneRect>) {
        let inked = in_colour(scene, ink);
        (
            inked
                .iter()
                .copied()
                .filter(|rectangle| within(track, rectangle))
                .collect(),
            inked
                .into_iter()
                .filter(|rectangle| within(band, rectangle))
                .collect(),
        )
    };
    let (bar, ring) = split(&state.scene);
    let [bar] = bar.as_slice() else {
        panic!("standard fills the bar as one length: {bar:?}");
    };
    assert_eq!(bar.x, outline.x);
    assert!(0 < bar.width && bar.width < outline.width, "half full");
    assert_eq!(ring.len(), 4, "standard rings the control with four bands");

    let _theme = varied();
    let (protected_bar, protected_ring) = split(&recomposed(&state));
    assert_eq!(protected_bar, [*bar]);
    assert_eq!(protected_ring, ring);

    // The focus painter still honours both recipes outside the
    // protected composition. Use the same outline and held fraction.
    let mut sample = Vec::new();
    push_shell_focus(&mut sample, &state);
    let (blocks, brackets) = split(&sample);
    assert!(
        blocks.len() > 1,
        "the reading is drawn in blocks: {blocks:?}"
    );
    assert!(blocks
        .iter()
        .all(|block| block.x >= bar.x && block.right() <= bar.right() && block.width < bar.width));
    assert!(
        area_of(&blocks) < area_of(&[*bar]),
        "with gaps between them"
    );
    assert_eq!(brackets.len(), 8, "the ring is four corner brackets");
    let middle = outline.x + outline.width / 2;
    let top = outline.y - edge / 2;
    assert!(!brackets.iter().any(|rectangle| {
        rectangle.x <= middle
            && i64::from(middle) < rectangle.right()
            && rectangle.y <= top
            && i64::from(top) < rectangle.bottom()
    }));
}

#[test]
fn a_shared_source_on_another_display_is_protected_with_the_question() {
    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 1024, 768), rect(1024, 0, 1024, 768)];
    rehome_displays(&mut state);
    state.pointer = Point { x: 240.0, y: 320.0 };
    let mut picker = test_portal_picker(48, "second", "/usr/bin/example", portal::SOURCE_MONITOR);
    picker.selected = Some(PortalSourceChoice::Monitor {
        display: state.displays[1].name.clone(),
    });
    update_generation_state(&mut state, |g| g.portal_picker = Some(picker));
    let _theme = varied();
    let second = state.outputs[1];
    retained_scene_tests::assert_protected_plate(&mut state, second, false);
    let generation = generation_state(&state);
    let picker = generation.portal_picker.as_ref().unwrap();
    assert_eq!(portal_picker_layout(&state, picker).unwrap().output, 0);
    assert!(in_colour(&state.scene, portal_selected_rgba())
        .iter()
        .any(|edge| edge.intersects(second)));
}

#[test]
fn the_sharing_prompt_keeps_its_veil_and_chosen_source_frame() {
    let state = sharing_prompt_held_half_way();
    let veil = in_colour(&state.scene, portal_veil_rgba());
    let frame = in_colour(&state.scene, portal_selected_rgba());
    assert_eq!(veil.len(), state.outputs.len(), "one dim over every screen");

    let _theme = varied();
    let mut shown = state.clone();
    refresh_scene(&mut shown);
    let scene = shown.scene.as_slice();
    assert!(!frame.is_empty());
    assert_eq!(in_colour(scene, portal_veil_rgba()), veil);
    assert_eq!(in_colour(scene, portal_selected_rgba()), frame);
    assert!(shown_text::private_input_shown(&shown));
}

#[test]
fn a_drag_without_the_toolbar_protects_every_display_and_the_selection() {
    let outputs = two_screens();
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let (state, _) = snip_press(state, Point { x: 100.0, y: 400.0 });
    let (mut state, _) = pointer_event(state, pointer_motion(700.0, 500.0));
    assert!(snip_layout(&state, &snip_state(&state).unwrap()).is_none());
    for output in &outputs {
        retained_scene_tests::assert_protected_plate(&mut state, *output, true);
    }
    let selection = snip_target(
        &state,
        generation_state(&state)
            .snip
            .as_ref()
            .expect("the tool stands open"),
    )
    .expect("a dragged region is a selection");
    let middle = selection.x + selection.width / 2;
    let veil = in_colour(&state.scene, snip_veil_rgba());
    assert!(covers(
        &in_colour(&state.scene, seed_rgba()),
        middle,
        selection.y
    ));

    assert!(!veil.is_empty());
    let _theme = varied();
    assert!(recomposed(&state) == state.scene);
    let _frost = frosted(10);
    let mut shown = state.clone();
    refresh_scene(&mut shown);
    assert!(shown_text::private_input_shown(&shown));
    assert!(shown.scene == state.scene && shown.capture_scene == state.capture_scene);
    assert!(shown.appearance.gpu_scene.scene_backdrops.is_empty());
    assert!(shown.appearance.gpu_scene.capture_backdrops.is_empty());
    let _paper = AppearanceGuard::published(visual::theme::named("paper").unwrap(), |_| {});
    refresh_scene(&mut shown);
    assert_eq!(shown.appearance.cursor, state.appearance.cursor);

    // The outline skin still supports brackets in an ordinary painter.
    drop(_paper);
    drop(_frost);
    let mut sample = Vec::new();
    push_capture_outline(
        &mut sample,
        OutputGrid::of(&state, 0),
        selection,
        2,
        seed_rgba(),
        &outputs,
    );
    let brackets = in_colour(&sample, seed_rgba());
    assert!(covers(&brackets, selection.x, selection.y));
    assert!(!covers(&brackets, middle, selection.y));
}

#[test]
fn a_recording_keeps_its_entire_frame_even_on_a_neighbouring_display() {
    let (mut state, region) = region_recording_state(
        &two_screens(),
        Point { x: 300.0, y: 300.0 },
        Point { x: 900.0, y: 700.0 },
    );
    let top = region.y - RECORDING_FRAME_GAP - 1;
    let middle = region.x + region.width / 2;
    assert!(covers(
        &in_colour(&state.scene, recording_rgba()),
        middle,
        top
    ));

    let before = recording_frame_art(&state);
    let _theme = varied();
    let output = state.outputs[0];
    retained_scene_tests::assert_protected_plate(&mut state, output, true);
    assert_eq!(recording_frame_art(&state), before);
    let outputs = two_screens();
    let (mut whole, _) = recording_state(Point { x: 12.0, y: 34.0 }, &outputs);
    retained_scene_tests::assert_protected_plate(&mut whole, outputs[1], true);
    let frame = recording_frame_art(&whole);
    assert!(!frame.is_empty());
    assert!(frame.iter().all(|band| !band.intersects(outputs[0])));
    assert!(covers(
        &frame,
        outputs[1].x + RECORDING_FRAME_GAP,
        outputs[1].height / 2
    ));
}

#[test]
fn the_recording_toolbar_keeps_its_source_buttons_and_labels_on_theme_change() {
    let _clock = StableTargetClock::new();
    available_capture_sources();
    let state = snipping_state(Point { x: 600.0, y: 400.0 }, &[desk_output()]);
    let (mut state, _) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
    // A selected camera stays on the toolbar even if it disappears.
    update_snip(&mut state, |snip| snip.camera = true);
    check_notice(&mut state, |state| {
        let layout = snip_layout(state, &snip_state(state).unwrap()).unwrap();
        let video = layout.recording.unwrap();
        (
            layout.panel,
            (
                layout.modes,
                layout.kinds,
                layout.cancel,
                video.qualities,
                video.microphone,
                video.system,
                video.camera.unwrap(),
                layout.status,
                layout.hint,
            ),
        )
    });
}

#[test]
fn veil_variants_leave_protected_decisions_unchanged() {
    let protected = [
        (interaction_underlay("print"), portal_veil_rgba()),
        (interaction_underlay("shortcut"), portal_veil_rgba()),
        (
            interaction_underlay("display"),
            display_confirmation_veil_rgba(),
        ),
        (interaction_underlay("consent"), portal_veil_rgba()),
    ];
    let picking = widget_picker_state(click_focus_state(), 301);
    let plain = in_colour(&picking.scene, widget_pick_veil_rgba());
    assert!(!plain.is_empty());
    let _theme = varied();
    assert!(in_colour(&recomposed(&picking), widget_pick_veil_rgba()).len() > plain.len());
    for (state, dim) in protected {
        let plain = in_colour(&state.scene, dim);
        assert_eq!(plain.len(), state.outputs.len());
        for output in &state.outputs {
            assert!(plain.contains(&SceneRect::from_logical(*output)));
        }
        assert_eq!(in_colour(&recomposed(&state), dim), plain);
        let _frost = frosted(12);
        let mut shown = state;
        refresh_scene(&mut shown);
        assert_eq!(in_colour(&shown.scene, dim), plain);
        assert!(shown.appearance.gpu_scene.scene_backdrops.is_empty());
        assert!(shown_text::private_input_shown(&shown));
    }
}

/// These fixtures have one shared desktop underneath the local-only
/// layer. Compare that layer directly, leaving the bar and windows free
/// to change. Include the Stop control on a live sharing indicator.
#[test]
fn portal_controls_keep_their_paint_and_targets_on_a_live_theme_change() {
    let _clock = StableTargetClock::new();
    let _workers = portal_wallpaper::CardTestWorkers::new();
    let _input = QuestionInputTestScope::new();
    for kind in [
        "consent",
        "print",
        "shortcut",
        "wallpaper",
        "color",
        "sharing",
    ] {
        let mut state = match kind {
            "wallpaper" => wallpaper_card_state(630),
            "color" => color_fixture(),
            "sharing" => active_portal_capture_state(),
            _ => interaction_underlay(kind),
        };
        match kind {
            "sharing" => {
                let plate = portal_indicator_rows(&state)[0].rectangle;
                retained_scene_tests::assert_protected_plate(&mut state, plate, false);
            }
            "consent" => {
                let output = state.outputs[0];
                retained_scene_tests::assert_protected_plate(&mut state, output, false);
            }
            _ => {}
        }
        for contrast in [false, true] {
            let mut render = |theme: Theme| {
                let _theme = AppearanceGuard::published(theme, |snapshot| {
                    snapshot.preferences.high_contrast = contrast;
                    snapshot.preferences.reduced_motion = true;
                });
                refresh_scene(&mut state);
                assert!(shown_text::private_input_shown(&state), "{kind}");
                let local = state
                    .scene
                    .strip_suffix(state.capture_scene.as_slice())
                    .expect("the capture contains only the shared base");
                assert!(!local.is_empty(), "{kind}");
                let generation = generation_state(&state);
                let controls = match kind {
                    "consent" => {
                        let picker = generation.portal_picker.as_ref().unwrap();
                        let layout = portal_picker_layout(&state, picker).unwrap();
                        let mut targets = vec![layout.cancel, layout.confirm];
                        targets.extend(layout.cards.iter().map(|card| card.rectangle));
                        targets
                    }
                    "print" => {
                        let dialog = generation.portal_print.as_ref().unwrap();
                        let (_, panel) = print_panel(&state, dialog).unwrap();
                        PrintLayout::new(panel, dialog.scroll)
                            .visible_controls()
                            .into_iter()
                            .map(|(_, control)| control)
                            .collect()
                    }
                    "shortcut" => shortcut_prompt_layout(&state).unwrap().2,
                    "wallpaper" => {
                        let layout = wallpaper_layout(&state);
                        vec![layout.cancel, layout.approve]
                    }
                    "color" => {
                        assert!(generation.portal_color.as_ref().unwrap().picker.validate());
                        color_panel_inventory_regions(&state).unwrap().1
                    }
                    "sharing" => portal_indicator_rows(&state)
                        .into_iter()
                        .map(|row| row.stop)
                        .collect(),
                    _ => unreachable!(),
                };
                assert!(!controls.is_empty(), "{kind}");
                let boxes = state
                    .appearance
                    .gpu_scene
                    .scene_boxes
                    .iter()
                    .filter(|placed| (placed.solid_elements_before as usize) < local.len())
                    .cloned()
                    .collect::<Vec<_>>();
                (local.to_vec(), boxes, controls)
            };
            let original = render(Theme::original());
            for name in ["paper", "vitrail"] {
                let mut theme = visual::theme::named(name).unwrap();
                theme.typography.shell.detail.line_height = 38;
                theme.typography.shell.body.line_height = 45;
                theme.spacing.shell.bar_height = 75;
                let actual = render(theme);
                assert!(
                    actual.0 == original.0,
                    "{kind}, {name}, contrast={contrast}"
                );
                assert_eq!(actual.1, original.1, "{kind}, {name}");
                assert_eq!(actual.2, original.2, "{kind}, {name}");
            }
        }
    }
    let mut sampling = color_selecting();
    let output = sampling.outputs[0];
    retained_scene_tests::assert_protected_plate(&mut sampling, output, false);
}

#[test]
fn choosing_a_window_for_control_keeps_the_builtin_veil_in_both_projections() {
    let (mut state, _) = pointer_event(
        click_focus_state(),
        DesktopEvent::WindowProcessPickRequested {
            picker: 73,
            purpose: WindowPickPurpose::AgentControl,
        },
    );
    let output = state.outputs[0];
    retained_scene_tests::assert_protected_plate(&mut state, output, true);
    assert!(shown_text::private_input_shown(&state));
    let before = in_colour(&state.scene, widget_pick_veil_rgba());
    assert!(!before.is_empty());
    let _theme = varied();
    refresh_scene(&mut state);
    assert_eq!(in_colour(&state.scene, widget_pick_veil_rgba()), before);
    assert_eq!(
        in_colour(&state.capture_scene, widget_pick_veil_rgba()),
        before
    );
}

/// Compare the art down to the backing of the notice, leaving the
/// rest of the desktop (including the bar) free to follow the theme.
fn check_notice<T: PartialEq>(
    state: &mut DesktopState,
    measure: impl Fn(&DesktopState) -> (Rect, T),
) {
    let (plate, _) = measure(state);
    retained_scene_tests::assert_protected_plate(state, plate, true);
    for contrast in [false, true] {
        let mut render = |theme: Theme| {
            let _guard = AppearanceGuard::published(theme, |snapshot| {
                snapshot.preferences.high_contrast = contrast;
                snapshot.preferences.reduced_motion = true;
            });
            refresh_scene(state);
            assert!(shown_text::private_input_shown(state));
            let targets = measure(state);
            assert_eq!(targets.0, plate);
            let end = state
                .scene
                .iter()
                .position(|solid| {
                    solid.rectangle == SceneRect::from_logical(plate) && solid.pointer_opaque
                })
                .expect("the notice claims its plate");
            let solids = state.scene[..=end].to_vec();
            assert!(state.capture_scene.starts_with(&solids));
            let labels = state
                .scene_rasters
                .iter()
                .take_while(|label| label.solid_elements_before as usize <= end)
                .cloned()
                .collect::<Vec<_>>();
            assert!(state.capture_scene_rasters.starts_with(&labels));
            (targets, solids, labels)
        };
        let original = render(Theme::original());
        for name in ["paper", "vitrail"] {
            let mut theme = visual::theme::named(name).unwrap();
            theme.spacing.shell.warning_window_row_height = 140;
            theme.spacing.shell.warning_window_width = 350;
            theme.spacing.shell.bar_height = 68;
            theme.typography.shell.detail.line_height = 37;
            theme.typography.shell.body.line_height = 42;
            let changed = render(theme);
            assert!(
                changed.0 == original.0,
                "targets, {name}, contrast={contrast}"
            );
            assert!(
                changed.1 == original.1,
                "plate, {name}, contrast={contrast}"
            );
            assert!(changed.2 == original.2, "text, {name}, contrast={contrast}");
        }
    }
}

/// Compare pixels including labels against the built-in display, on a
/// published bar whose background would camouflage the marks.
#[test]
fn bar_privacy_marks_keep_their_paint_and_the_real_buttons_on_every_edge() {
    let _clock = StableTargetClock::new();
    let _warnings = hold_warnings(3);
    let (mut state, _) = recording_state(Point { x: 300.0, y: 300.0 }, &[desk_output()]);
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(sound::CaptureActivity {
                known: true,
                microphone_running: 1,
                ..Default::default()
            }),
            ..ordinary_machine()
        },
    );
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    for edge in BarEdge::ALL {
        let display = state.displays[0].name.clone();
        update_persistent_state(&mut state, |persistent| {
            persistent.bar_edges.insert(display, edge);
        });
        let output = shell_outputs(&state)[0];
        assert_eq!(output.edge, edge);
        let status = bar_status(output);
        let Some(StatusArea::Group(group)) = status.status else {
            panic!("a wide display shows the full status group")
        };
        let mic = status_button_rects(edge, group, output.status)
            .into_iter()
            .find(|(button, _)| *button == SystemButton::Microphone)
            .unwrap()
            .1;
        let warning = warning_tray_item_rect(output).unwrap();
        let recording = status.recording.unwrap();
        let slots = [mic, warning, recording];
        for slot in slots {
            retained_scene_tests::assert_protected_plate(&mut state, slot, true);
        }
        state.pointer = center_of(mic);
        let (_, tip) = status_tip_layout(&state).unwrap();
        assert!(tip.protected && tip.text.contains("recording"));
        retained_scene_tests::assert_protected_plate(&mut state, tip.panel, true);
        for contrast in [false, true] {
            let mut render = |theme| {
                let _guard = AppearanceGuard::published(theme, |snapshot| {
                    snapshot.preferences.high_contrast = contrast;
                    snapshot.preferences.reduced_motion = true;
                });
                state.pointer = center_of(warning);
                assert!(matches!(
                    tray_item_at(&state),
                    Some((0, _, TrayItem::Warnings))
                ));
                state.pointer = center_of(mic);
                assert_eq!(
                    status_button_at(&state),
                    Some((0, SystemButton::Microphone, mic))
                );
                assert_eq!(status_tip_layout(&state).unwrap().1, tip);
                refresh_scene(&mut state);
                broker_accepts(&state);
                let picture = style_gallery::scene_picture(&state);
                let mut pixels = Vec::new();
                for slot in [mic, warning, recording, tip.panel] {
                    for y in slot.y..slot.bottom() {
                        let left = (y as usize * picture.width + slot.x as usize) * 4;
                        pixels.extend_from_slice(
                            &picture.pixels[left..left + slot.width as usize * 4],
                        );
                    }
                }
                pixels
            };
            let original = render(Theme::original());
            let mut theme = Theme::original();
            // A mid-tone bar cannot contrast with either built-in notice
            // palette (and under dark high contrast does not map to black), so
            // `BarNotices` must fall back to the opaque built-in backing.
            theme.palette.shell.bar = Color::rgb(140, 140, 140);
            theme.palette.shell.status.recording = theme.palette.shell.bar;
            theme.palette.shell.status.warning = theme.palette.shell.bar;
            theme.spacing.shell.bar_height = 0;
            theme.spacing.shell.tray_item_width = 0;
            theme.spacing.shell.status_dot_half = 1;
            theme.spacing.shell.status_tip_padding = 31;
            theme.typography.shell.body.line_height = 44;
            assert!(render(theme) == original, "{edge:?}, contrast={contrast}");
        }
        let bare = compose_scene(&state, None, SceneDetail::SOLIDS);
        for slot in slots {
            assert!(shown_text::drawn_dialogs(&bare.drawn).any(|plate| plate == slot));
        }
        for slot in [mic, recording] {
            assert!(bare
                .elements
                .iter()
                .any(|solid| solid.rgba == recording_rgba() && solid.rectangle.fits(slot)));
        }
    }
}

#[test]
fn bar_notices_preserve_themed_bar_background_and_trim_across_themes() {
    let _clock = StableTargetClock::new();
    let pixel_at = |picture: &style_gallery::Picture, x: i32, y: i32| -> [u8; 4] {
        let offset = (y as usize * picture.width + x as usize) * 4;
        picture.pixels[offset..offset + 4].try_into().unwrap()
    };
    let slot_pixels = |picture: &style_gallery::Picture, rect: Rect| -> Vec<[u8; 4]> {
        let mut out = Vec::new();
        for y in rect.y..rect.bottom() {
            for x in rect.x..rect.right() {
                out.push(pixel_at(picture, x, y));
            }
        }
        out
    };
    let original_bar = Theme::original().palette.shell.bar.premultiplied();

    // Vitrail on every bar edge: warning badge, active microphone and recording
    // readout keep Vitrail's stained-glass frieze, border and midnight-blue
    // ground intact instead of stamping Original's `#161616` slab across them.
    for edge in BarEdge::ALL {
        let _theme = AppearanceGuard::theme("vitrail", |snapshot| {
            snapshot.preferences.reduced_motion = true;
            snapshot.preferences.screen_effects = false;
        });
        let baseline = {
            let _warnings = hold_warnings(0);
            let mut state = status_state();
            let display = state.displays[0].name.clone();
            update_persistent_state(&mut state, |persistent| {
                persistent.bar_edges.insert(display, edge);
            });
            ordinary_status(&state);
            fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
            state.pointer = Point { x: 300.0, y: 300.0 };
            refresh_scene(&mut state);
            style_gallery::scene_picture(&state)
        };
        let _warnings = hold_warnings(3);
        let (mut state, _) = recording_state(Point { x: 300.0, y: 300.0 }, &[desk_output()]);
        let display = state.displays[0].name.clone();
        update_persistent_state(&mut state, |persistent| {
            persistent.bar_edges.insert(display, edge);
        });
        status_with_sound(
            &state,
            &sound::StandInMachine {
                activity: Some(sound::CaptureActivity {
                    known: true,
                    microphone_running: 1,
                    ..Default::default()
                }),
                ..ordinary_machine()
            },
        );
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        let output = shell_outputs(&state)[0];
        let status = bar_status(output);
        let warning = warning_tray_item_rect(output).unwrap();
        let Some(StatusArea::Group(group)) = status.status else {
            panic!("wide display shows status group");
        };
        let mic = status_button_rects(edge, group, output.status)
            .into_iter()
            .find(|(button, _)| *button == SystemButton::Microphone)
            .unwrap()
            .1;
        let recording = status.recording.unwrap();
        for slot in [warning, mic, recording] {
            retained_scene_tests::assert_protected_plate(&mut state, slot, true);
        }
        refresh_scene(&mut state);
        broker_accepts(&state);
        let picture = style_gallery::scene_picture(&state);
        // Vitrail's bar trim (top 5 px on horizontal bars: edge + stained-glass
        // frieze + gold hairline; left 3 px on vertical bars: edge + vertical
        // frieze) must remain identical to the notice-free Vitrail bar inside
        // every notice slot.
        for (name, slot) in [("warning", warning), ("mic", mic), ("recording", recording)] {
            let trim = if edge.is_side() {
                Rect { width: 3, ..slot }
            } else {
                Rect { height: 5, ..slot }
            };
            assert_eq!(
                slot_pixels(&picture, trim),
                slot_pixels(&baseline, trim),
                "vitrail {edge:?} {name}: bar trim was cut off inside {slot:?}"
            );
            assert!(
                !slot_pixels(&picture, slot).contains(&original_bar),
                "vitrail {edge:?} {name}: Original bar backing leaked into {slot:?}"
            );
        }
        // Bottom corner of the warning slot keeps Vitrail's own bar background.
        let vitrail_bar = visual::theme::named("vitrail")
            .unwrap()
            .palette
            .shell
            .bar
            .premultiplied();
        let (bg_x, bg_y) = if edge.is_side() {
            (warning.x + 4, warning.bottom() - 2)
        } else {
            (warning.x + 1, warning.bottom() - 2)
        };
        assert_eq!(
            pixel_at(&picture, bg_x, bg_y),
            vitrail_bar,
            "vitrail {edge:?}: warning slot background should match Vitrail bar"
        );
        // Hovering the warning badge in Vitrail uses Vitrail's sapphire hover.
        state.pointer = center_of(warning);
        refresh_scene(&mut state);
        let hovered = style_gallery::scene_picture(&state);
        let vitrail_hover = visual::theme::named("vitrail")
            .unwrap()
            .palette
            .shell
            .button_hover
            .premultiplied();
        assert!(
            slot_pixels(&hovered, warning).contains(&vitrail_hover),
            "vitrail {edge:?}: hovered warning badge should use Vitrail's hover shade"
        );
    }

    // Light woven theme (Letterpress) and Paper in both ordinary and high
    // contrast: keep the light bar + woven binding and paint crisp dark-ink
    // built-in marks (never an Original dark slab or white-on-white text).
    for (name, check_binding) in [("letterpress", true), ("paper", false)] {
        for contrast in [false, true] {
            let _theme = AppearanceGuard::theme(name, |snapshot| {
                snapshot.preferences.high_contrast = contrast;
                snapshot.preferences.reduced_motion = true;
                snapshot.preferences.screen_effects = false;
            });
            let baseline = {
                let _warnings = hold_warnings(0);
                let mut state = status_state();
                ordinary_status(&state);
                fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
                state.pointer = Point { x: 300.0, y: 300.0 };
                refresh_scene(&mut state);
                style_gallery::scene_picture(&state)
            };
            let _warnings = hold_warnings(3);
            let (mut state, _) = recording_state(Point { x: 300.0, y: 300.0 }, &[desk_output()]);
            status_with_sound(
                &state,
                &sound::StandInMachine {
                    activity: Some(sound::CaptureActivity {
                        known: true,
                        microphone_running: 1,
                        ..Default::default()
                    }),
                    ..ordinary_machine()
                },
            );
            fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
            let output = shell_outputs(&state)[0];
            let status = bar_status(output);
            let warning = warning_tray_item_rect(output).unwrap();
            let recording = status.recording.unwrap();
            refresh_scene(&mut state);
            broker_accepts(&state);
            let picture = style_gallery::scene_picture(&state);
            if check_binding && !contrast {
                // Woven binding runs at `y + 2..y + 4` and `bottom - 4..bottom - 2`.
                for slot in [warning, recording] {
                    let top_band = Rect {
                        y: slot.y,
                        height: 4,
                        ..slot
                    };
                    let bottom_band = Rect {
                        y: slot.bottom() - 4,
                        height: 4,
                        ..slot
                    };
                    assert_eq!(
                        slot_pixels(&picture, top_band),
                        slot_pixels(&baseline, top_band),
                        "{name}: woven top binding cut off in {slot:?}"
                    );
                    assert_eq!(
                        slot_pixels(&picture, bottom_band),
                        slot_pixels(&baseline, bottom_band),
                        "{name}: woven bottom binding cut off in {slot:?}"
                    );
                }
            }
            // The light bar ground (or white high-contrast ground) remains in
            // the untouched corners of both warning and recording slots, while
            // the built-in dark amber / crimson marks stand visibly over it.
            let corner_bg = pixel_at(&baseline, warning.x + 1, warning.bottom() - 2);
            assert_eq!(
                pixel_at(&picture, warning.x + 1, warning.bottom() - 2),
                corner_bg,
                "{name} contrast={contrast}: warning slot lost its light bar ground"
            );
            assert!(
                slot_pixels(&picture, warning)
                    .into_iter()
                    .any(|px| px == [108, 73, 0, 255]),
                "{name} contrast={contrast}: warning slot should draw built-in dark amber badge"
            );
            assert!(
                slot_pixels(&picture, recording)
                    .into_iter()
                    .any(|px| px == [174, 43, 35, 255]),
                "{name} contrast={contrast}: recording slot should draw built-in crimson dot"
            );
            assert!(
                slot_pixels(&picture, recording).into_iter().any(|px| {
                    visual::contrast_ratio([px[0], px[1], px[2]], [corner_bg[0], corner_bg[1], corner_bg[2]])
                        >= 7.0
                }),
                "{name} contrast={contrast}: recording label must stay dark high-contrast on light bar"
            );
        }
    }

    // Every non-Original shipped theme keeps its own bar background inside the
    // warning slot instead of Original's `#161616` backing.
    let _warnings = hold_warnings(2);
    let mut state = status_state();
    ordinary_status(&state);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    state.pointer = Point { x: 300.0, y: 300.0 };
    for shipped in visual::theme::SHIPPED {
        if shipped.name == visual::theme::ORIGINAL_NAME {
            continue;
        }
        let _theme = AppearanceGuard::theme(shipped.name, |snapshot| {
            snapshot.preferences.reduced_motion = true;
            snapshot.preferences.screen_effects = false;
        });
        let output = shell_outputs(&state)[0];
        let warning = warning_tray_item_rect(output).unwrap();
        refresh_scene(&mut state);
        let picture = style_gallery::scene_picture(&state);
        let expected_bar = visual::theme::named(shipped.name)
            .unwrap()
            .palette
            .shell
            .bar
            .premultiplied();
        assert_eq!(
            pixel_at(&picture, warning.x + 1, warning.bottom() - 2),
            expected_bar,
            "{}: warning slot did not preserve theme bar ground",
            shipped.name
        );
    }

    // Hostile theme regressions: a translucent bar, an oversized bar edge, or a
    // camouflaging `button_hover` must never hide the warning badge.
    {
        let mut translucent = Theme::original();
        translucent.palette.shell.bar = Color::rgba(8, 12, 25, 160);
        let _guard = AppearanceGuard::published(translucent, |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        let warning = warning_tray_item_rect(shell_outputs(&state)[0]).unwrap();
        refresh_scene(&mut state);
        let picture = style_gallery::scene_picture(&state);
        assert_eq!(
            pixel_at(&picture, warning.x + 1, warning.bottom() - 2),
            original_bar,
            "translucent bar must fall back to opaque built-in backing"
        );
    }
    {
        let mut thick_edge = Theme::original();
        thick_edge.palette.shell.bar = Color::rgb(8, 12, 25);
        thick_edge.palette.shell.bar_edge = Theme::original().palette.shell.status.warning;
        thick_edge.shape.shell.edge = 24;
        let _guard = AppearanceGuard::published(thick_edge, |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        let warning = warning_tray_item_rect(shell_outputs(&state)[0]).unwrap();
        refresh_scene(&mut state);
        let picture = style_gallery::scene_picture(&state);
        assert_eq!(
            pixel_at(&picture, warning.x + 1, warning.bottom() - 2),
            original_bar,
            "oversized bar edge must fall back to opaque built-in backing"
        );
    }
    {
        let mut hostile_hover = visual::theme::named("vitrail").unwrap();
        hostile_hover.palette.shell.button_hover = Theme::original().palette.shell.status.warning;
        let _guard = AppearanceGuard::published(hostile_hover, |snapshot| {
            snapshot.preferences.reduced_motion = true;
            snapshot.preferences.screen_effects = false;
        });
        let warning = warning_tray_item_rect(shell_outputs(&state)[0]).unwrap();
        state.pointer = center_of(warning);
        refresh_scene(&mut state);
        let picture = style_gallery::scene_picture(&state);
        assert_eq!(
            pixel_at(&picture, warning.x + 1, warning.bottom() - 2),
            Theme::original().palette.shell.button_hover.premultiplied(),
            "hostile button_hover matching warning amber must fall back to built-in hover"
        );
    }
}

#[test]
fn a_theme_moving_the_microphone_mark_off_the_display_shows_the_plate() {
    let _clock = StableTargetClock::new();
    let _warnings = hold_warnings(0);
    let mut state = status_state();
    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..Default::default()
    };
    let unsure = sound::CaptureActivity::default();
    let check_case = |state: &mut DesktopState,
                      edge: BarEdge,
                      theme: Theme,
                      activity: sound::CaptureActivity,
                      expected_dot: MicrophoneDot,
                      expected_tone: [u8; 4]| {
        status_with_sound(
            state,
            &sound::StandInMachine {
                activity: Some(activity),
                ..ordinary_machine()
            },
        );
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        let _guard = AppearanceGuard::published(theme, |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        invalidate_scene_refresh_cache();
        let output = shell_outputs(state)[0];
        assert_eq!(output.edge, edge);
        let Some(StatusArea::Group(group)) = bar_status(output).status else {
            panic!("{edge:?}: status area should stay a Group when moved off the display");
        };
        let mic = status_button_rects(edge, group, output.status)
            .into_iter()
            .find(|(button, _)| *button == SystemButton::Microphone)
            .expect("microphone button present in status group")
            .1;
        assert!(
            !rectangle_fits(mic, output.rectangle),
            "{edge:?}: microphone slot {mic:?} should lie outside {:?}",
            output.rectangle
        );
        let plates = camera_awareness_layout(state).microphone;
        assert_eq!(plates.len(), 1, "{edge:?}: expected one microphone plate");
        let plate = &plates[0];
        assert_eq!(plate.output, 0);
        assert_eq!(plate.dot, expected_dot);
        let bare = compose_scene(state, None, SceneDetail::SOLIDS);
        assert!(
            bare.elements
                .iter()
                .any(|solid| solid.rgba == expected_tone && solid.rectangle.fits(plate.rectangle)),
            "{edge:?}: composed scene should paint the plate's tone inside {:?}",
            plate.rectangle
        );
        retained_scene_tests::assert_protected_plate(state, plate.rectangle, true);
    };

    let (red, amber) = {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        (
            recording_rgba(),
            shell_rgba(|palette| palette.status.warning),
        )
    };

    for edge in BarEdge::ALL {
        let display = state.displays[0].name.clone();
        update_persistent_state(&mut state, |persistent| {
            persistent.bar_edges.insert(display, edge);
        });
        let span = edge.length(state.outputs[0]);
        let mut tray_shifted = Theme::original();
        tray_shifted.spacing.shell.tray_gap = -2 * span;
        check_case(
            &mut state,
            edge,
            tray_shifted.clone(),
            recording,
            MicrophoneDot::Recording,
            red,
        );
        check_case(
            &mut state,
            edge,
            tray_shifted,
            unsure,
            MicrophoneDot::Unsure,
            amber,
        );
        if matches!(edge, BarEdge::Bottom | BarEdge::Top) {
            let mut clock_shifted = Theme::original();
            clock_shifted.spacing.shell.clock_margin = -2 * state.outputs[0].width;
            check_case(
                &mut state,
                edge,
                clock_shifted,
                recording,
                MicrophoneDot::Recording,
                red,
            );
        }
    }
}

#[test]
fn a_tall_bar_whose_microphone_mark_lies_under_another_plate_shows_the_plate() {
    let _clock = StableTargetClock::new();
    let _warnings = hold_warnings(0);
    let recording_sound = sound::StandInMachine {
        activity: Some(sound::CaptureActivity {
            known: true,
            microphone_running: 1,
            ..Default::default()
        }),
        ..ordinary_machine()
    };
    let mark_square = |output: ShellOutput, mark_half: i32| {
        let Some(StatusArea::Group(group)) = bar_status(output).status else {
            panic!("status area should be a Group");
        };
        let slot = status_button_rects(output.edge, group, output.status)
            .into_iter()
            .find(|(button, _)| *button == SystemButton::Microphone)
            .expect("microphone button present in status group")
            .1;
        assert!(rectangle_fits(slot, output.rectangle));
        let (cx, cy) = box_center(slot);
        Rect {
            x: cx - mark_half,
            y: cy - mark_half,
            width: mark_half * 2,
            height: mark_half * 2,
        }
    };
    let mark_half = {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        status_mark_half()
    };

    // Tall bar whose microphone mark lies under the camera plate.
    let mut state = status_state();
    status_with_sound(&state, &recording_sound);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(one_running_camera());
    reset_camera_awareness();
    let mut tall = Theme::original();
    tall.spacing.shell.bar_height = 100;
    {
        let _guard = AppearanceGuard::published(tall.clone(), |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        invalidate_scene_refresh_cache();
        let output = shell_outputs(&state)[0];
        let mark = mark_square(output, mark_half);
        let layout = camera_awareness_layout(&state);
        assert_eq!(layout.indicators.len(), 1);
        let camera_plate = layout.indicators[0].rectangle;
        assert!(
            overlaps(mark, camera_plate),
            "mark {mark:?} should lie under camera plate {camera_plate:?}"
        );
        assert_eq!(layout.microphone.len(), 1);
        let plate = &layout.microphone[0];
        assert_eq!(plate.output, 0);
        assert_eq!(plate.dot, MicrophoneDot::Recording);
        assert!(!overlaps(plate.rectangle, camera_plate));
        assert!(rectangle_fits(plate.rectangle, output.rectangle));
        retained_scene_tests::assert_protected_plate(&mut state, plate.rectangle, true);

        drop(fixture);
        reset_camera_awareness();
        assert!(camera_awareness_layout(&state).microphone.is_empty());
    }

    // Tall bar whose microphone mark lies under a screen-sharing plate.
    let mut sharing = active_portal_capture_state();
    status_with_sound(&sharing, &recording_sound);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    {
        let _guard = AppearanceGuard::published(tall, |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        invalidate_scene_refresh_cache();
        let output = shell_outputs(&sharing)[0];
        let mark = mark_square(output, mark_half);
        let share_plate = portal_indicator_rows(&sharing)[0].rectangle;
        assert!(
            overlaps(mark, share_plate),
            "mark {mark:?} should lie under sharing plate {share_plate:?}"
        );
        let layout = camera_awareness_layout(&sharing);
        assert_eq!(layout.microphone.len(), 1);
        let plate = &layout.microphone[0];
        assert_eq!(plate.output, 0);
        assert_eq!(plate.dot, MicrophoneDot::Recording);
        assert!(!overlaps(plate.rectangle, share_plate));
        assert!(rectangle_fits(plate.rectangle, output.rectangle));
        retained_scene_tests::assert_protected_plate(&mut sharing, plate.rectangle, true);
    }

    // Top bar whose microphone mark lies under the power notice.
    let mut powered = power_test_state();
    powered.outputs = vec![desk_output()];
    let display = powered.displays[0].name.clone();
    update_persistent_state(&mut powered, |persistent| {
        persistent.bar_edges.insert(display, BarEdge::Top);
    });
    powered.power.battery_percent = Some(5);
    let _ = settle_power(&mut powered);
    status_with_sound(&powered, &recording_sound);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    let mut top_under_power = Theme::original();
    top_under_power.spacing.shell.bar_height = 68;
    top_under_power.spacing.shell.tray_gap = 1200;
    {
        let _guard = AppearanceGuard::published(top_under_power, |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        invalidate_scene_refresh_cache();
        let output = shell_outputs(&powered)[0];
        let mark = mark_square(output, mark_half);
        let (power_output, power_plate) = power_notice_rectangle(&powered).unwrap();
        assert_eq!(power_output, 0);
        assert!(
            overlaps(mark, power_plate),
            "mark {mark:?} should lie under power notice {power_plate:?}"
        );
        let layout = camera_awareness_layout(&powered);
        assert_eq!(layout.microphone.len(), 1);
        let plate = &layout.microphone[0];
        assert_eq!(plate.output, 0);
        assert_eq!(plate.dot, MicrophoneDot::Recording);
        assert!(!overlaps(plate.rectangle, power_plate));
        assert!(rectangle_fits(plate.rectangle, output.rectangle));
        retained_scene_tests::assert_protected_plate(&mut powered, plate.rectangle, true);

        powered.power.battery_percent = Some(80);
        let _ = settle_power(&mut powered);
        assert!(power_notice_rectangle(&powered).is_none());
        assert!(camera_awareness_layout(&powered).microphone.is_empty());
    }
}

#[test]
fn shipped_themes_keep_the_microphone_mark_on_the_bar() {
    use seeddesk_ui::appearance::TextSize;

    let _restore = AppearanceGuard::capture();
    let _clock = StableTargetClock::new();
    let _warnings = hold_warnings(0);
    let mut state = status_state();
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(sound::CaptureActivity {
                known: true,
                microphone_running: 1,
                ..Default::default()
            }),
            ..ordinary_machine()
        },
    );
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);

    for with_camera in [false, true] {
        reset_camera_awareness_view();
        let _fixture = with_camera.then(|| crate::camera::stand_in(one_running_camera()));
        reset_camera_awareness();
        for shipped in seeddesk_ui::appearance::theme::SHIPPED {
            for size in TextSize::CHECKED {
                let mut snapshot = Snapshot::default();
                snapshot.preferences.theme = ThemeName::new(shipped.name).unwrap();
                snapshot.preferences.text_size = size;
                visual::adopt(snapshot);
                for edge in BarEdge::ALL {
                    let display = state.displays[0].name.clone();
                    update_persistent_state(&mut state, |persistent| {
                        persistent.bar_edges.insert(display, edge);
                    });
                    let output = shell_outputs(&state)[0];
                    if let Some(StatusArea::Group(group)) = bar_status(output).status {
                        let slot = status_button_rects(edge, group, output.status)
                            .into_iter()
                            .find(|(button, _)| *button == SystemButton::Microphone)
                            .expect("microphone button present in status group")
                            .1;
                        assert!(
                            rectangle_fits(slot, output.rectangle),
                            "{} ({size:?}, {edge:?}, camera={with_camera}): slot {slot:?} outside {:?}",
                            shipped.name,
                            output.rectangle
                        );
                        assert!(
                            camera_awareness_layout(&state).microphone.is_empty(),
                            "{} ({size:?}, {edge:?}, camera={with_camera}): unexpected microphone plate",
                            shipped.name
                        );
                    }
                }
            }
        }
    }
    reset_camera_awareness();
}

#[test]
fn a_short_bar_keeps_the_recording_dot_and_explains_it_on_hover() {
    let _clock = StableTargetClock::new();
    let (mut state, _) = recording_state(Point { x: 12.0, y: 34.0 }, &[desk_output()]);
    ordinary_status(&state);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    state.outputs[0].width = 520;
    let output = shell_outputs(&state)[0];
    let slot = bar_status(output).recording.unwrap();
    assert_eq!(slot.width, RECORDING_MARK_LENGTH);
    assert!(bar_boxes(output)
        .windows(2)
        .all(|pair| pair[0].right() <= pair[1].x));
    state.pointer = center_of(slot);
    let (_, tip) = status_tip_layout(&state).unwrap();
    assert!(tip.protected && tip.text.starts_with("REC "));
    let red = recording_rgba();
    let _theme = adopting(|theme| {
        theme.palette.shell.status.recording = theme.palette.shell.bar;
        theme.spacing.shell.status_tip_padding = 42;
    });
    assert_eq!(status_tip_layout(&state).unwrap().1, tip);
    retained_scene_tests::assert_protected_plate(&mut state, slot, true);
    let bare = compose_scene(&state, None, SceneDetail::SOLIDS);
    assert!(bare
        .elements
        .iter()
        .any(|solid| solid.rgba == red && solid.rectangle.fits(slot)));
}

#[test]
fn quiet_microphones_leave_the_bar_themable_and_unsure_ones_keep_their_dot() {
    let _clock = StableTargetClock::new();
    let _warnings = hold_warnings(0);
    let mut state = status_state();
    ordinary_status(&state);
    let mic = button_rect(&state, SystemButton::Microphone);
    let amber = shell_rgba(|palette| palette.status.warning);
    let _theme = adopting(|theme| {
        theme.palette.shell.status.warning = theme.palette.shell.bar;
    });
    let quiet = compose_scene(&state, None, SceneDetail::SOLIDS);
    assert!(!shown_text::drawn_dialogs(&quiet.drawn).any(|slot| slot == mic));
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(sound::CaptureActivity::default()),
            ..ordinary_machine()
        },
    );
    retained_scene_tests::assert_protected_plate(&mut state, mic, true);
    let unsure = compose_scene(&state, None, SceneDetail::SOLIDS);
    assert!(unsure
        .elements
        .iter()
        .any(|solid| solid.rgba == amber && solid.rectangle.fits(mic)));
    ordinary_status(&state);
    let (mut state, _, _) = press_key(state, MOD_NONE, MICROPHONE_MUTE_EVDEV_CODE);
    let panel = notice_layout(shell_outputs(&state)[0], 0).unwrap().panel;
    retained_scene_tests::assert_protected_plate(&mut state, panel, true);
}

#[test]
fn scrolling_warnings_keep_their_rows_and_close_targets_across_theme_changes() {
    let _clock = StableTargetClock::new();
    let _warnings = hold_warnings(40);
    let mut state = desk_state();
    set_warning_window(&mut state, 4);
    check_notice(&mut state, |state| {
        let (_, layout) = open_warning_window(state).unwrap();
        assert_eq!(layout.first, 4);
        (
            layout.panel,
            (layout.title, layout.rows, layout.scrollbar.unwrap()),
        )
    });
}

#[test]
fn a_power_warning_keeps_its_text_and_plate_across_theme_changes() {
    let mut state = power_test_state();
    state.power.battery_percent = Some(5);
    let _ = settle_power(&mut state);
    check_notice(&mut state, |state| {
        (
            power_notice_rectangle(state).unwrap().1,
            power_notice(state),
        )
    });
}

#[test]
fn camera_and_microphone_notices_keep_their_text_and_targets_across_theme_changes() {
    let _clock = StableTargetClock::new();
    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(one_running_camera());
    reset_camera_awareness();
    let mut state = desk_state();
    activate_camera_awareness(&state, CameraAwarenessTarget::Indicator { output: 0 });
    let panel = camera_awareness_layout(&state).panel.unwrap().panel;
    retained_scene_tests::assert_protected_plate(&mut state, panel, true);
    check_notice(&mut state, |state| {
        let layout = camera_awareness_layout(state);
        assert_eq!(layout.panel.as_ref().unwrap().panel, panel);
        (layout.indicators[0].rectangle, layout)
    });
    reset_camera_awareness_view();
    drop(fixture);
    reset_camera_awareness();
    let mut state = plate_display(
        "covered",
        sound::CaptureActivity {
            known: true,
            microphone_running: 1,
            ..Default::default()
        },
    );
    check_notice(&mut state, |state| {
        let layout = camera_awareness_layout(state);
        (layout.microphone[0].rectangle, layout)
    });
}

#[test]
fn lock_and_shutdown_keep_the_builtin_curtain_under_a_grid_theme() {
    let curtained = [
        ("lock", locked_state()),
        ("shutdown", interaction_underlay("shutdown")),
    ];
    let _theme = varied();
    // Exercise the theme's grid through the same painter outside the
    // protected scope, so an ignored recipe cannot make this test pass.
    let lock = &curtained[0].1;
    let mut sample = Vec::new();
    push_curtain(&mut sample, OutputGrid::of(lock, 0), lock.outputs[0]);
    assert!(!in_colour(&sample, curtain_rule_rgba()).is_empty());
    for (name, state) in &curtained {
        let scene = recomposed(state);
        assert_eq!(
            in_colour(&scene, curtain_rule_rgba()),
            in_colour(&state.scene, curtain_rule_rgba()),
            "{name} keeps the built-in curtain"
        );
        for output in &state.outputs {
            assert!(
                scene.iter().any(|element| element.rgba == curtain_rgba()
                    && element.pointer_opaque
                    && element.rectangle == SceneRect::from_logical(*output)),
                "{name}'s curtain still covers {output:?} whole"
            );
        }
    }
}

/// A window's frame casts what the theme gives it: its title bar beyond the
/// strip, onto what stands round it but never onto what its program drew,
/// and the ring it wears while it holds the keyboard beyond the ring.
#[test]
fn a_window_s_frame_casts_its_theme_s_glow_beyond_itself() {
    let focused = framed_state();
    let mut idle = focused.clone();
    idle.focused_window = None;
    refresh_scene(&mut idle);
    let window = focused.windows[0].clone();
    let grown = |rectangle: Rect, by: i32| Rect {
        x: rectangle.x - by,
        y: rectangle.y - by,
        width: rectangle.width + 2 * by,
        height: rectangle.height + 2 * by,
    };
    let bar = framed_bar(&focused);
    let content = window.presentation.frame.inset(window.rectangle);
    let ring = grown(window.rectangle, focus_border_width());
    let output = focused.outputs[0];
    let scale = focused.displays[0].scale_percent;
    let unit = i64::from(SCENE_UNITS_PER_PIXEL);
    let device = |rectangle: Rect| {
        (
            scene_device_pixel(i64::from(rectangle.x - output.x) * unit, scale),
            scene_device_pixel(i64::from(rectangle.y - output.y) * unit, scale),
            scene_device_pixel(i64::from(rectangle.right() - output.x) * unit, scale),
            scene_device_pixel(i64::from(rectangle.bottom() - output.y) * unit, scale),
        )
    };
    let inside =
        |(left, top, right, bottom), x, y| left <= x && x < right && top <= y && y < bottom;
    let differing = |one: &style_gallery::Picture, other: &style_gallery::Picture| {
        assert_eq!((one.width, one.height), (other.width, other.height));
        one.pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(other.pixels.as_chunks::<4>().0)
            .enumerate()
            .filter(|(_, (one, other))| one != other)
            .map(|(index, _)| ((index % one.width) as i64, (index / one.width) as i64))
            .collect::<Vec<_>>()
    };

    // Indexed boxes and CPU art both count: compare the composed pixels.
    let unlit = style_gallery::scene_picture(&idle);
    let _theme = themed(SkinRecipes::default(), glow());
    refresh_scene(&mut idle);
    let idle_picture = style_gallery::scene_picture(&idle);
    let cast = differing(&unlit, &idle_picture);
    let (strip, round_strip) = (device(bar), device(grown(bar, 40)));
    assert!(
        cast.iter()
            .any(|&(x, y)| inside(round_strip, x, y) && !inside(strip, x, y)),
        "the title bar's glow reaches past its strip"
    );
    assert!(
        !cast.iter().any(|&(x, y)| inside(device(content), x, y)),
        "and nothing of it lands on the window's content"
    );
    // Only a focus glow can change what stands just outside the ring.
    let mut focused = focused;
    refresh_scene(&mut focused);
    let focused_picture = style_gallery::scene_picture(&focused);
    assert_eq!(idle_picture.width, focused_picture.width);
    assert_eq!(idle_picture.height, focused_picture.height);
    let reach = grown(ring, 40);
    let (ring, reach) = (device(ring), device(reach));
    assert!(
        idle_picture
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(focused_picture.pixels.as_chunks::<4>().0)
            .enumerate()
            .any(|(index, (idle, focused))| {
                let x = (index % idle_picture.width) as i64;
                let y = (index / idle_picture.width) as i64;
                idle != focused && inside(reach, x, y) && !inside(ring, x, y)
            }),
        "the ring's glow reaches past the ring"
    );
}

/// A frosted veil places a broker backdrop that blurs the bar and windows behind it while keeping
/// the standard veil's solid dim in front.
#[test]
fn a_frosted_veil_blurs_what_it_stands_over_under_its_own_dim() {
    let state = process_picker_over_desktop();
    let gpu = &state.appearance.gpu_scene;
    assert!(gpu.scene_backdrops.is_empty() && gpu.capture_backdrops.is_empty());
    let standard = style_gallery::scene_picture(&state);
    let dims = in_colour(&state.scene, widget_pick_veil_rgba());
    assert_eq!(dims.len(), state.outputs.len());

    let _theme = frosted(12);
    let mut frosted = state.clone();
    refresh_scene(&mut frosted);
    broker_accepts(&frosted);
    let backdrops = &frosted.appearance.gpu_scene.scene_backdrops;
    assert_eq!(
        backdrops.len(),
        frosted.outputs.len(),
        "a blur under every screen's dim"
    );
    for output in &frosted.outputs {
        let backdrop = backdrops
            .iter()
            .find(|backdrop| backdrop.reaches(*output))
            .expect("every screen's dim stands on a blur");
        assert_eq!(
            backdrop.value.blur_radius,
            12 * SCENE_UNITS_PER_PIXEL as u32
        );
        assert_eq!(backdrop.value.tint, [0; 4], "the dim is a solid of its own");
        let behind = backdrop.solid_elements_before as usize;
        let dim = frosted
            .scene
            .iter()
            .position(|element| {
                element.rgba == widget_pick_veil_rgba()
                    && element.rectangle == SceneRect::from_logical(*output)
            })
            .expect("the dim is laid as ever");
        assert!(dim < behind, "the dim stands in front of the blur");
        assert!(
            frosted.scene[behind..]
                .iter()
                .any(|element| element.rgba[3] > 1 && element.rectangle.intersects(*output)),
            "and shell art behind it, which the blur takes in"
        );
    }
    assert_eq!(
        in_colour(&frosted.scene, widget_pick_veil_rgba()),
        dims,
        "the dim is the standard veil's"
    );
    assert_ne!(
        style_gallery::scene_picture(&frosted).pixels,
        standard.pixels,
        "and the frost is seen"
    );
}

/// Runs presented apart render into an isolated texture where the broker cannot blur what stands
/// behind, so frosted veils inside them (e.g. the opening Start menu) draw only their solid dim.
#[test]
fn a_frosted_veil_inside_a_run_presented_apart_lays_its_dim_alone() {
    let _theme = frosted(12);
    let state = interaction_underlay("print");
    let (grid, output) = (OutputGrid::of(&state, 0), state.outputs[0]);
    let mut solids = Vec::new();
    let sink = PlacementSink::open(&solids);
    open_run(&solids, 0);
    push_veil(&mut solids, grid, output, portal_veil_rgba(), true);
    present_run(
        &solids,
        0,
        seeddesk_core::desktop_protocol::ScenePresentation {
            solid_elements: [0, 0],
            opacity: 500,
            scale: [1000, 1000],
            pivot: [0, 0],
            translation: [0, 0],
            effect: None,
            track: None,
            deform: None,
        },
    );
    let run = solids.len();
    assert!(run > 0, "the veil inside the run lays its dim");
    push_veil(&mut solids, grid, output, portal_veil_rgba(), true);
    let placed = sink.close();
    assert_eq!(placed.presentations.len(), 1);
    assert_eq!(
        placed.backdrops.len(),
        1,
        "only the veil outside the run is a blur"
    );
    assert!(placed.backdrops[0].behind >= run);
}

/// The process picker's veil is laid around the window in pieces.
/// Each screen gets one blur, leaving the selected window clear.
#[test]
fn a_frosted_veil_laid_in_pieces_is_one_blur_cut_to_them() {
    let mut state = framed_state();
    state.outputs = two_screens();
    rehome_displays(&mut state);
    state.pointer = pt(450.0, 340.0);
    let selection = state.windows[0].rectangle;
    let (state, _) = pointer_event(
        state,
        DesktopEvent::WindowProcessPickRequested {
            picker: 312,
            purpose: WindowPickPurpose::FindProcess,
        },
    );
    assert_eq!(
        generation_state(&state)
            .widget_picker
            .as_ref()
            .unwrap()
            .window,
        Some(state.windows[0].id)
    );

    let _theme = frosted(10);
    let mut frosted = state.clone();
    refresh_scene(&mut frosted);
    broker_accepts(&frosted);
    let backdrops = &frosted.appearance.gpu_scene.scene_backdrops;
    assert_eq!(
        backdrops.len(),
        frosted.outputs.len(),
        "one blur on each screen, however many pieces its dim is"
    );
    let selected = SceneRect::from_logical(selection);
    assert!(backdrops
        .iter()
        .all(|backdrop| backdrop.clip.iter().all(|piece| !piece.overlaps(selected))));
    assert!(
        backdrops.iter().any(|backdrop| backdrop.clip.len() > 1),
        "the selection's screen is veiled in pieces round it"
    );
}

/// High contrast reads the plain dim: a frosted veil is drawn exactly as the
/// standard one, with nothing handed to the broker.
#[test]
fn high_contrast_draws_a_frosted_veil_as_the_plain_dim() {
    let state = process_picker_over_desktop();
    let _theme = frosted(12);
    let mut snapshot = visual::current();
    snapshot.preferences.high_contrast = true;
    visual::adopt(snapshot.clone());
    let mut contrasted = state.clone();
    refresh_scene(&mut contrasted);
    let gpu = &contrasted.appearance.gpu_scene;
    assert!(gpu.scene_backdrops.is_empty() && gpu.capture_backdrops.is_empty());
    let mut standard = snapshot;
    standard.theme = None;
    standard.preferences.theme = ThemeName::new("original").unwrap();
    visual::adopt(standard);
    let mut plain = state.clone();
    refresh_scene(&mut plain);
    assert_eq!(contrasted.scene, plain.scene);
}

/// Placed backdrops the broker's textures could not hold all together are
/// dropped before the answer, leaving their veils' dims; those that fit stay.
#[test]
fn placed_backdrops_beyond_the_broker_s_textures_are_dropped_whole() {
    // Four screens of 3840 by 2160 at 100%, which is what the budget reads
    // a screen without a display record as.
    let displays = [];
    let outputs = (0..4)
        .map(|index| Rect {
            x: index * 3840,
            y: 0,
            width: 3840,
            height: 2160,
        })
        .collect::<Vec<_>>();
    let backdrop = |output: Rect| SceneBackdrop {
        solid_elements_before: 0,
        value: BackdropBlur {
            shape: BoxShape {
                rectangle: SceneRect::from_logical(output),
                corners: [BoxCorner::Square; 4],
            },
            blur_radius: 12 * SCENE_UNITS_PER_PIXEL as u32,
            tint: [0; 4],
        },
        clip: Vec::new(),
    };
    let mut one = GpuScene {
        scene_backdrops: vec![backdrop(outputs[0])],
        ..GpuScene::default()
    };
    fitted_backdrops(&mut one, &outputs, &displays);
    assert_eq!(one.scene_backdrops.len(), 1, "one blur fits");
    let mut every = GpuScene {
        scene_backdrops: outputs.iter().copied().map(backdrop).collect(),
        capture_backdrops: outputs.iter().copied().map(backdrop).collect(),
        ..GpuScene::default()
    };
    assert!(every.validate_texture_budget(&outputs, &displays).is_err());
    fitted_backdrops(&mut every, &outputs, &displays);
    assert!(every.scene_backdrops.is_empty() && every.capture_backdrops.is_empty());
    every
        .validate_texture_budget(&outputs, &displays)
        .expect("without them the scene fits");
}

/// A window's title bar casts its glow from the broker: its plate is a box
/// cut to what the windows above leave of it and short of its program's
/// content, and nothing of it is drawn here.
#[test]
fn a_window_s_title_bar_is_a_box_cut_round_its_content() {
    let _theme = themed(SkinRecipes::default(), glow());
    let mut state = framed_state();
    state.focused_window = None;
    trace_fallbacks();
    refresh_scene(&mut state);
    let fallbacks = take_fallbacks();
    let bar = framed_bar(&state);
    assert!(
        !fallbacks.iter().any(|drawn| {
            drawn.x >= bar.x
                && drawn.y >= bar.y
                && drawn.right() <= bar.right()
                && drawn.bottom() <= bar.bottom()
        }),
        "no part of the bar is drawn here: {fallbacks:?}"
    );
    broker_accepts(&state);
    let window = &state.windows[0];
    let content = SceneRect::from_logical(window.presentation.frame.inset(window.rectangle));
    let cut = state
        .appearance
        .gpu_scene
        .scene_boxes
        .iter()
        .filter(|placed| !placed.clip.is_empty())
        .collect::<Vec<_>>();
    assert!(
        !cut.is_empty(),
        "the bar's plate is a box cut round the window"
    );
    assert!(cut
        .iter()
        .all(|placed| placed.clip.iter().all(|piece| !piece.overlaps(content))));
}

/// The ring round a window standing against a screen's edge casts its glow
/// from the broker, cut to the screen, rather than being drawn here.
#[test]
fn a_focus_ring_against_a_screen_s_edge_glows_from_the_broker() {
    let _theme = themed(SkinRecipes::default(), glow());
    let mut state = grouped_desk();
    let window = state
        .windows
        .iter()
        .find(|window| state.focused_window == Some(window.id))
        .expect("a window holds the keyboard")
        .rectangle;
    assert_eq!((window.x, window.y), (0, 0), "against the screen's corner");
    trace_fallbacks();
    refresh_scene(&mut state);
    assert!(
        take_fallbacks().is_empty(),
        "nothing of the ring is drawn here"
    );
    broker_accepts(&state);
    let output = SceneRect::from_logical(state.outputs[0]);
    let cut = state
        .appearance
        .gpu_scene
        .scene_boxes
        .iter()
        .filter(|placed| !placed.clip.is_empty())
        .collect::<Vec<_>>();
    assert!(!cut.is_empty(), "the ring's glow is cut to the screen");
    assert!(cut.iter().all(|placed| placed
        .clip
        .iter()
        .all(|piece| piece.intersection(output) == Some(*piece))));
}

/// A window dragged partially off a display keeps its title bar, buttons, tabs,
/// badge and focus ring on the broker's clipped box path without falling back
/// to processor rasterization under any shipped theme.
#[test]
fn a_partially_off_screen_window_keeps_its_title_bar_and_ring_on_the_broker() {
    let _restore = AppearanceGuard::capture();
    let output = desk_output();
    let output_scene = SceneRect::from_logical(output);
    let placements = [
        ("right overhang", rect(output.right() - 260, 150, 600, 400)),
        (
            "close button straddling edge",
            rect(output.right() - 590, 150, 600, 400),
        ),
        ("left overhang", rect(-260, 150, 600, 400)),
        ("top overhang", rect(200, -10, 600, 400)),
        (
            "bottom overhang",
            rect(200, output.bottom() - 120, 600, 400),
        ),
        ("glow only", rect(output.right() + 4, 150, 600, 400)),
    ];
    for shipped in seeddesk_ui::appearance::theme::SHIPPED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.theme = ThemeName::new(shipped.name).unwrap();
        snapshot.preferences.reduced_motion = true;
        visual::adopt(snapshot);
        for (label, place) in placements {
            let mut state = framed_state();
            state.windows[0].rectangle = place;
            trace_fallbacks();
            refresh_scene(&mut state);
            let fallbacks = take_fallbacks();
            let fallback_solids = take_fallback_solids();
            assert!(
                fallbacks.is_empty() && fallback_solids == 0,
                "{} ({label}): off-screen chrome fell back to processor art: \
                 {fallbacks:?} ({fallback_solids} solids)",
                shipped.name
            );
            broker_accepts(&state);
            assert!(
                state.scene.iter().all(|solid| solid.rectangle.fits(output)),
                "{} ({label}): every scene solid stays on the output",
                shipped.name
            );
            if shipped.name == "afterglow" && label == "right overhang" {
                let content = SceneRect::from_logical(
                    state.windows[0]
                        .presentation
                        .frame
                        .inset(state.windows[0].rectangle),
                );
                let clipped = state
                    .appearance
                    .gpu_scene
                    .scene_boxes
                    .iter()
                    .filter(|placed| !placed.clip.is_empty())
                    .collect::<Vec<_>>();
                assert!(
                    !clipped.is_empty(),
                    "afterglow lifts the overhanging title bar and ring as clipped boxes"
                );
                assert!(clipped.iter().all(|placed| {
                    placed
                        .clip
                        .iter()
                        .all(|piece| piece.intersection(output_scene) == Some(*piece))
                }));
                let bar = framed_bar(&state);
                let visible_bar = rectangle_intersection(bar, output).unwrap();
                assert!(
                    state.scene.iter().any(|solid| {
                        solid.pointer_opaque && solid.rectangle.intersects(visible_bar)
                    }),
                    "the on-screen portion of the title bar keeps its pointer claim"
                );
                assert!(
                    clipped
                        .iter()
                        .filter(
                            |placed| placed.value.shape.rectangle == SceneRect::from_logical(bar)
                        )
                        .all(|placed| placed.clip.iter().all(|piece| !piece.overlaps(content))),
                    "the overhanging title bar's clip still clears window content"
                );
            }
        }
    }

    // Grouped tabs, chat-controlled badges and a covering window over an
    // overhanging title bar also stay off the processor fallback path.
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new("afterglow").unwrap();
    snapshot.preferences.reduced_motion = true;
    visual::adopt(snapshot);

    let mut tabbed = two_windows_apart();
    for window in &mut tabbed.windows {
        if window.id == 1 || window.id == 2 {
            window.decoration = WindowDecoration::Server;
            window.rectangle = rect(output.right() - 240, 150, 500, 360);
        }
    }
    update_generation_state(&mut tabbed, |generation| {
        generation.tab_groups.push(TabGroup {
            windows: vec![1, 2],
            front: 2,
        });
    });
    tabbed.focused_window = Some(2);
    trace_fallbacks();
    refresh_scene(&mut tabbed);
    assert!(take_fallbacks().is_empty());
    broker_accepts(&tabbed);

    let mut badged = two_chat_controlled_windows();
    for window in &mut badged.windows {
        if window.id == 1 {
            window.rectangle = rect(output.right() - 260, 150, 600, 400);
        }
    }
    push_cover_window(
        &mut badged,
        9,
        "cover",
        rect(output.right() - 260, 120, 140, 120),
        WindowDecoration::Client,
    );
    badged.focused_window = Some(1);
    trace_fallbacks();
    refresh_scene(&mut badged);
    assert!(take_fallbacks().is_empty());
    broker_accepts(&badged);
}

/// A window spanning a mixed-scale display seam, or standing on another display
/// away from the pointer, keeps its title bar and focus ring on the broker on
/// every display it reaches.
#[test]
fn a_window_spanning_two_displays_keeps_its_title_bar_and_ring_on_both() {
    let _restore = AppearanceGuard::capture();
    let outputs = vec![rect(0, 0, 1966, 823), rect(1966, 0, 1920, 1080)];
    let on_output = |placed: &seeddesk_core::desktop_protocol::SceneBox, output: Rect| {
        if placed.clip.is_empty() {
            placed.value.shape.rectangle.fits(output)
        } else {
            placed.clip.iter().all(|piece| piece.fits(output))
        }
    };
    for name in ["afterglow", "vitrail", "kintsugi"] {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.theme = ThemeName::new(name).unwrap();
        snapshot.preferences.reduced_motion = true;
        visual::adopt(snapshot);

        // Straddling the seam with the pointer on display 0.
        let mut crossing = framed_state();
        crossing.outputs = outputs.clone();
        rehome_displays(&mut crossing);
        crossing.displays[0].scale_percent = 175;
        crossing.displays[1].scale_percent = 200;
        crossing.pointer = pt(1800.0, 200.0);
        crossing.windows[0].rectangle = rect(1760, 150, 420, 300);
        trace_fallbacks();
        refresh_scene(&mut crossing);
        let fallbacks = take_fallbacks();
        assert!(
            fallbacks.is_empty(),
            "{name} seam-crossing window fell back: {fallbacks:?}"
        );
        broker_accepts(&crossing);
        let boxes = &crossing.appearance.gpu_scene.scene_boxes;
        assert!(
            boxes.iter().any(|placed| on_output(placed, outputs[0])),
            "{name}: seam-crossing chrome lifts boxes on display 0"
        );
        assert!(
            boxes.iter().any(|placed| on_output(placed, outputs[1])),
            "{name}: seam-crossing chrome lifts boxes on display 1"
        );

        // Wholly on display 1 while the pointer stays on display 0.
        let mut away = crossing.clone();
        away.windows[0].rectangle = rect(2200, 150, 420, 300);
        trace_fallbacks();
        refresh_scene(&mut away);
        let fallbacks = take_fallbacks();
        assert!(
            fallbacks.is_empty(),
            "{name} away-display window fell back: {fallbacks:?}"
        );
        broker_accepts(&away);
        let boxes = &away.appearance.gpu_scene.scene_boxes;
        assert!(
            boxes.iter().any(|placed| on_output(placed, outputs[1])),
            "{name}: window on display 1 lifts its chrome there even when pointer is on display 0"
        );
    }
}

/// A clipped `ScenePainter` skips shaped boxes wholly outside its clip without
/// invoking processor art, and still clips boxes against `grid.output` when a
/// clip rectangle extends past that display.
#[test]
fn a_clipped_painter_skips_boxes_outside_its_clip_and_clips_boxes_past_the_output() {
    use seeddesk_ui::appearance::skin::Painter as _;

    let _restore = AppearanceGuard::capture();
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new("afterglow").unwrap();
    visual::adopt(snapshot);

    let output = desk_output();
    let grid = OutputGrid {
        output,
        scale_percent: 100,
    };
    let shaped_inside_output = title_bar_look()
        .shaped(skin::Area::new(500, 150, 200, 32), skin::State::REST)
        .unwrap();
    let shaped_past_output = title_bar_look()
        .shaped(
            skin::Area::new(output.right() - 80, 150, 200, 32),
            skin::State::REST,
        )
        .unwrap();

    let mut solids = Vec::new();
    let sink = PlacementSink::open(&solids);
    trace_fallbacks();

    // Box wholly outside the clip (even though inside the output) draws nothing.
    ScenePainter::solids(&mut solids, grid)
        .claiming(Claim::Everything)
        .clipped_to(&[rect(0, 0, 100, 100)])
        .shaped(&shaped_inside_output);
    assert!(
        solids.is_empty(),
        "clipped-out box emits no marker or solid"
    );
    assert!(
        take_fallbacks().is_empty(),
        "clipped-out box must not fall back to processor art"
    );

    // Box extending past the output with a clip larger than the output still
    // clips to `grid.output` and lifts cleanly.
    trace_fallbacks();
    let wide_clip = rect(output.right() - 120, 100, 400, 200);
    ScenePainter::solids(&mut solids, grid)
        .claiming(Claim::Everything)
        .clipped_to(&[wide_clip])
        .shaped(&shaped_past_output);
    assert!(
        take_fallbacks().is_empty(),
        "overhanging box with wider clip lifts cleanly"
    );
    let placed = sink.close();
    assert_eq!(placed.boxes.len(), 1);
    assert!(!placed.boxes[0].clip.is_empty());
    assert!(placed.boxes[0].clip.iter().all(|piece| piece.fits(output)));
}

/// Everything composed over the name on `state`'s one title bar.
fn title_words(state: &DesktopState) -> Vec<SolidSceneElement> {
    let bar = framed_bar(state);
    let label =
        title_bar_label(bar, &title_controls(bar)).expect("a bar this wide writes its name");
    recomposed(state)
        .into_iter()
        .filter(|element| element.rectangle.intersects(label))
        .collect()
}

/// Window titles use the theme's heading face; changing the body face affects titles only when the
/// heading face inherits from body.
#[test]
fn a_window_s_title_is_set_in_its_theme_s_heading_face() {
    let state = framed_state();
    let original = title_words(&state);
    assert_eq!(original, {
        let _theme = faced(Faces::ORIGINAL);
        title_words(&state)
    });
    let orbitron = {
        let _theme = faced(Faces {
            heading: Face::Orbitron,
            ..Faces::ORIGINAL
        });
        title_words(&state)
    };
    assert_ne!(orbitron, original, "the title follows the heading face");
    let under_cabin_body = {
        let _theme = faced(Faces {
            interface: Face::Cabin,
            heading: Face::Orbitron,
            ..Faces::ORIGINAL
        });
        title_words(&state)
    };
    assert_eq!(
        under_cabin_body, orbitron,
        "the body's face does not set the title"
    );
    let cabin = {
        let _theme = faced(Faces {
            interface: Face::Cabin,
            ..Faces::ORIGINAL
        });
        title_words(&state)
    };
    assert_ne!(
        cabin, orbitron,
        "a theme naming no heading face sets titles in its body's"
    );
    assert_ne!(cabin, original);
}

/// The tray overflow takes the theme's dialog recipe. Printing and the
/// snipping toolbar keep the built-in plate and button shapes.
#[test]
fn a_shell_dialog_follows_the_recipe_its_theme_writes() {
    let _clock = StableTargetClock::new();
    let loud = [255, 0, 255, 255];
    let bevel = || {
        themed(
            SkinRecipes::default().with(
                Kind::Dialog,
                recipe(serde_json::json!({ "ops": [
                    { "draw": { "box": { "fill": { "solid": { "literal": "#ff00ff" } } } } }
                ] })),
            ),
            Shadow::NONE,
        )
    };
    // Compare each whole scene while its own tray is still installed.
    // The overflow fixture publishes extra icons on the test thread.
    let unchanged = |state: DesktopState| {
        let _theme = bevel();
        assert!(recomposed(&state) == state.scene);
    };
    unchanged(interaction_underlay("print"));
    unchanged(snipping_state(
        Point { x: 200.0, y: 300.0 },
        &[desk_output()],
    ));
    let mut state = tray_overflow_state(640, 480, 35);
    open_tray_overflow_on(&mut state, 0);
    refresh_scene(&mut state);
    assert!(open_tray_overflow(&state).is_some());
    assert_eq!(
        recomposed(&state),
        state.scene,
        "Original composes as it did"
    );
    let _theme = bevel();
    let dressed = recomposed(&state);
    close_tray_overflow();
    assert!(dressed != state.scene, "the dialog wears the recipe");
    assert!(
        !in_colour(&added(&state.scene, &dressed), loud).is_empty(),
        "the recipe paints the overflow's plate"
    );
}

/// The words a skin asks the shell's painter for are set in the face the
/// theme gives their role, and as a label wherever the theme names none.
#[test]
fn the_shell_s_painter_sets_a_skin_s_words_in_the_face_their_role_names() {
    use seeddesk_ui::appearance::skin::Painter as _;
    use seeddesk_ui::appearance::theme::{FaceRole, TextStyle};

    let words = |face| {
        let mut drawn = Vec::new();
        ScenePainter::solids(
            &mut drawn,
            OutputGrid {
                output: desk_output(),
                scale_percent: 100,
            },
        )
        .text(
            skin::Area::new(10, 10, 200, 30),
            &skin::Text {
                text: "Mark 42",
                style: TextStyle::new(14.0, 18),
                color: Color::rgb(230, 230, 230),
                align: skin::Align::Start,
                face,
            },
        );
        drawn
    };
    let label = {
        let _theme = faced(Faces::ORIGINAL);
        let label = words(FaceRole::Interface);
        assert!(!label.is_empty(), "words were set");
        for role in [FaceRole::Heading, FaceRole::Display] {
            assert_eq!(
                words(role),
                label,
                "Original sets {role:?} words as a label"
            );
        }
        label
    };
    let _theme = faced(Faces {
        heading: Face::Orbitron,
        display: Face::SpaceGrotesk,
        ..Faces::ORIGINAL
    });
    assert_eq!(words(FaceRole::Interface), label);
    let (heading, display) = (words(FaceRole::Heading), words(FaceRole::Display));
    assert_ne!(heading, label, "a title is set in the heading face");
    assert_ne!(display, label, "numerals are set in their own face");
    assert_ne!(heading, display);
}

/// The desktop's painter lays a theme's recipes down within what the broker admits, keeps the
/// ground a press lands on, and shows none of them behind a protected decision.
#[test]
fn recipes_dress_the_shell_and_leave_protected_decisions_alone() {
    let loud = [255, 0, 255, 255];
    let recipe = |ops: serde_json::Value| -> SkinRecipe {
        serde_json::from_value(serde_json::json!({ "ops": ops })).expect("a recipe")
    };
    let flood = recipe(serde_json::json!([
        { "draw": { "box": { "fill": { "solid": { "literal": "#ff00ff" } } } } }
    ]));
    let flooded = || {
        adopting(|theme| {
            theme.skin_recipes = Kind::ALL
                .into_iter()
                .filter(|kind| kind.takes_recipes())
                .fold(SkinRecipes::default(), |recipes, kind| {
                    recipes.with(kind, flood.clone())
                });
            theme.validate().expect("a drawable theme");
        })
    };
    let mut state = desk_state();
    refresh_scene(&mut state);
    assert!(in_colour(&state.scene, loud).is_empty());
    {
        let _theme = flooded();
        let mut dressed = state.clone();
        refresh_scene(&mut dressed);
        assert!(!in_colour(&dressed.scene, loud).is_empty());
        broker_accepts(&dressed);
    }

    let mut asked = desk_state();
    asked.outputs = vec![rect(0, 0, 1024, 768), rect(1024, 0, 1024, 768)];
    rehome_displays(&mut asked);
    asked.pointer = Point { x: 240.0, y: 320.0 };
    let mut picker = test_portal_picker(48, "second", "/usr/bin/example", portal::SOURCE_MONITOR);
    picker.selected = Some(PortalSourceChoice::Monitor {
        display: asked.displays[1].name.clone(),
    });
    update_generation_state(&mut asked, |g| g.portal_picker = Some(picker));
    {
        let _theme = flooded();
        let second = asked.outputs[1];
        retained_scene_tests::assert_protected_plate(&mut asked, second, false);
        // The scene runs from the front to the back. Only what lies behind the question's veil is
        // the theme's; the question and the veil are SeedDesk's own.
        let veil = portal_veil_rgba();
        let first = asked
            .scene
            .iter()
            .position(|solid| solid.rgba == veil)
            .expect("the question stands on its veil");
        assert!(first > 0);
        assert!(in_colour(&asked.scene[..first], loud).is_empty());
        assert!(!in_colour(&asked.scene[first..], loud).is_empty());
    }

    // Slopes, drawn straight into solids: smoothed along the side, whole inside it, and over a
    // ground that still takes the press.
    let mut theme = Theme::original();
    theme.name = "sloped".to_owned();
    theme.skin_recipes = SkinRecipes::default().with(
        Kind::Button,
        recipe(serde_json::json!([
            { "draw": { "polygon": { "color": { "literal": "#ff00ff" }, "points": [
                {}, { "x": { "share": 1.0 } }, { "y": { "share": 1.0 } }
            ] } } },
            { "draw": { "line": { "width": 2.0, "color": { "literal": "#00ff00" }, "points": [
                { "x": { "share": 1.0 } }, { "y": { "share": 1.0 } }
            ] } } },
        ])),
    );
    let look = skin::Look::new(skin::Family::Shell).rest(Color::rgb(40, 40, 40));
    let area = skin::Area::new(20, 20, 40, 40);
    for scale_percent in [100, 150, 200] {
        let grid = OutputGrid {
            output: desk_output(),
            scale_percent,
        };
        let mut solids = Vec::new();
        skin::button(
            &mut ScenePainter::solids(&mut solids, grid).claiming(Claim::Ground),
            &theme,
            area,
            &look,
            skin::State::REST,
        );
        let claimed: Vec<_> = solids.iter().filter(|solid| solid.pointer_opaque).collect();
        assert_eq!(claimed.len(), 1);
        assert_eq!(
            claimed[0].rectangle,
            SceneRect::from_logical(rect(20, 20, 40, 40))
        );
        let filled = in_colour(&solids, loud);
        assert!(covers(&filled, 24, 24) && !covers(&filled, 56, 56));
        assert!(!in_colour(&solids, [0, 255, 0, 255]).is_empty());
        assert!(solids.iter().any(|solid| (2..255).contains(&solid.rgba[3])));
        assert!(solids.len() < 1024, "{} at {scale_percent}%", solids.len());
    }
}

/// Slopes are cut like every rectangle the desktop's painter lays down: to the display, and to what
/// a covered surface still shows.
#[test]
fn a_slope_is_cut_to_the_display_and_to_what_is_left_uncovered() {
    use seeddesk_ui::appearance::skin::{Painter as _, Point};

    let ink = Color::rgb(255, 0, 255);
    let at = |corners: &[(f32, f32)]| -> Vec<Point> {
        corners.iter().map(|(x, y)| Point::new(*x, *y)).collect()
    };
    let star = at(&[(20.0, 20.0), (120.0, 40.0), (100.0, 130.0), (30.0, 100.0)]);
    let vast = at(&[(-1e30, -1e30), (1e30, -1e30), (1e30, 1e30), (-1e30, 1e30)]);
    let shown = [rect(40, 30, 21, 33), rect(70, 50, 17, 40)];
    let output = desk_output();
    for scale_percent in [100, 125, 200] {
        let grid = OutputGrid {
            output,
            scale_percent,
        };
        let drawn = |clip: Option<&[Rect]>, draw: &dyn Fn(&mut ScenePainter<'_>)| {
            let mut solids = Vec::new();
            let painter = ScenePainter::solids(&mut solids, grid);
            draw(&mut match clip {
                Some(clip) => painter.clipped_to(clip),
                None => painter,
            });
            solids
        };
        let polygon =
            |clip, points: &[Point], color| drawn(clip, &|painter| painter.polygon(points, color));
        let whole = polygon(None, &star, ink);
        let cut = polygon(Some(&shown), &star, ink);
        assert!(!whole.is_empty() && !cut.is_empty());
        assert!(cut
            .iter()
            .all(|solid| shown.iter().any(|shown| solid.rectangle.fits(*shown))));
        for (x, y) in [(50, 45), (41, 61), (75, 70), (65, 60), (45, 80), (30, 30)] {
            let inside = shown.iter().any(|shown| {
                (shown.x..shown.right()).contains(&x) && (shown.y..shown.bottom()).contains(&y)
            });
            let has = |solids: &[SolidSceneElement]| {
                let rectangles: Vec<_> = solids.iter().map(|solid| solid.rectangle).collect();
                covers(&rectangles, x, y)
            };
            assert!(has(&whole), "{x}, {y}");
            assert_eq!(has(&cut), inside, "{x}, {y} at {scale_percent}%");
        }
        let line = drawn(Some(&shown), &|painter| {
            painter.stroke(Point::new(10.0, 10.0), Point::new(130.0, 120.0), 6.0, ink);
        });
        assert!(!line.is_empty());
        assert!(line
            .iter()
            .all(|solid| shown.iter().any(|shown| solid.rectangle.fits(*shown))));

        // Corners past every coordinate fill what is shown and no more.
        let filled = polygon(Some(&shown), &vast, ink);
        assert_eq!(
            area_of(
                &filled
                    .iter()
                    .map(|solid| solid.rectangle)
                    .collect::<Vec<_>>()
            ),
            area_of(&shown.map(SceneRect::from_logical))
        );
        assert!(polygon(None, &vast, ink)
            .iter()
            .all(|solid| solid.rectangle.fits(output)));
        assert!(polygon(Some(&[]), &star, ink).is_empty());
        assert!(polygon(None, &star, ink.with_alpha(0)).is_empty());
        for odd in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut broken = star.clone();
            broken[1].y = odd;
            assert!(polygon(None, &broken, ink).is_empty());
            assert!(drawn(None, &|painter| {
                painter.stroke(broken[0], broken[1], 2.0, ink);
            })
            .is_empty());
        }
    }
}

/// The dearest slopes a recipe is let draw on one control are few enough for a scene to hold a
/// whole desktop of them.
#[test]
fn a_recipe_s_slopes_are_a_bounded_number_of_solids() {
    let star: Vec<_> = (0..64)
        .map(|index| {
            serde_json::json!({ "x": { "share": (index * 37 % 64) as f32 / 63.0 },
                "y": { "share": (index * 23 % 64) as f32 / 63.0 } })
        })
        .collect();
    let line = serde_json::json!({ "draw": { "line": { "width": 3.0, "color": "mark",
        "points": [{}, { "x": { "share": 1.0 }, "y": { "share": 1.0 } }] } } });
    let star = serde_json::json!({ "draw": { "polygon": { "color": "mark", "points": star } } });
    for (draw, side) in [(line, 30), (star.clone(), 20), (star, 100)] {
        let ops = serde_json::json!({ "ops": vec![draw; 64] });
        let recipe: SkinRecipe = serde_json::from_value(ops).expect("a recipe");
        let mut theme = Theme::original();
        theme.name = "sloped".to_owned();
        theme.skin_recipes = SkinRecipes::default().with(Kind::Card, recipe);
        theme.validate().expect("a drawable theme");
        for scale_percent in [100, 200] {
            let mut solids = Vec::new();
            let grid = OutputGrid {
                output: desk_output(),
                scale_percent,
            };
            skin::card(
                &mut ScenePainter::solids(&mut solids, grid),
                &theme,
                skin::Area::new(20, 20, side, side),
                &skin::Look::new(skin::Family::Shell)
                    .rest(Color::rgb(40, 40, 40))
                    .mark(Color::rgb(200, 200, 200)),
                skin::State::REST,
            );
            assert!(!solids.is_empty());
            assert!(solids.len() <= 4096, "{} at {scale_percent}%", solids.len());
        }
    }
}

/// The sheet a locked session stands on, ruled by a curtain recipe on the largest display: its
/// rules are few solids, and it hides and takes every press whole.
#[test]
fn a_ruled_curtain_is_a_few_solids_that_hide_and_take_every_press() {
    let _theme = adopting(|theme| {
        theme.skin_recipes = SkinRecipes::default().with(Kind::Curtain, lattice_recipe());
        theme.validate().expect("a drawable theme");
    });
    let output = rect(0, 0, 3840, 2160);
    for scale_percent in [100, 200] {
        let grid = OutputGrid {
            output,
            scale_percent,
        };
        let sheet = || {
            let mut solids = Vec::new();
            push_curtain(&mut solids, grid, output);
            solids
        };
        let ruled = sheet();
        assert_eq!(ruled.len(), 1 + 96 + 54);
        assert_eq!(ruled[0].rectangle, SceneRect::from_logical(output));
        assert_eq!(ruled[0].rgba, curtain_rgba());
        assert!(ruled[0].pointer_opaque);
        let _trusted = visual::TrustedSurface::enter();
        assert_eq!(sheet().len(), 1);
    }
}

/// However a ring's light reaches the screen, as a box the broker draws, as solids worked out here
/// or among those of a window on its way, none of it falls on the window; and a frame round what is
/// captured or recorded casts nothing at all, whatever an unchecked recipe asks for.
#[test]
fn no_light_of_a_ring_s_recipe_falls_on_its_window_or_on_what_is_captured() {
    let recipe = |ops: serde_json::Value| -> SkinRecipe {
        serde_json::from_value(serde_json::json!({ "ops": ops })).expect("a recipe")
    };
    let own = serde_json::json!({ "look_offset": 1.0, "look_blur": 1.0, "look_spread": 1.0,
        "color": "glow" });
    let lit = serde_json::json!({ "draw": { "box": { "glow": own } } });
    let thrown = serde_json::json!({ "draw": { "box": { "fill": { "solid": "rest" }, "glow": {
        "offset": [64.0, 64.0], "spread": 64.0, "color": "error" } } } });
    let mut theme = Theme::original();
    theme.name = "lit".to_owned();
    theme.skin_recipes = SkinRecipes::default().with(
        Kind::FocusBorder,
        recipe(serde_json::json!([lit, lit, lit, lit, lit, lit])),
    );
    theme.validate().expect("a drawable theme");
    let mut hostile = theme.clone();
    hostile.skin_recipes = SkinRecipes::default()
        .with(
            Kind::FocusBorder,
            recipe(serde_json::json!([thrown, thrown])),
        )
        .with(
            Kind::CaptureOutline,
            recipe(serde_json::json!([thrown, lit])),
        );
    assert!(hostile.validate().is_err());

    let look = skin::Look::new(skin::Family::Shell)
        .rest(Color::rgb(0, 120, 255))
        .glow(skin::Glow::of(Shadow {
            offset: [0, 9],
            blur: 12,
            spread: 14,
            color: Color::rgb(255, 0, 0),
        }));
    let output = desk_output();
    let window = rect(200, 150, 301, 203);
    let reach = 3;
    let drawn = |scale_percent: u32, way: &str, captured: bool, theme: &Theme| {
        let grid = OutputGrid {
            output,
            scale_percent,
        };
        let mut solids = Vec::new();
        let sink = (way == "placed").then(|| PlacementSink::open(&solids));
        let _moving = (way == "moving").then(MovingChromeScope::enter);
        let outputs = [output, output];
        let mut painter = ScenePainter::solids(&mut solids, grid).clipped_to(&outputs);
        if captured {
            let around = skin::Area::new(
                window.x - reach,
                window.y - reach,
                window.width + 2 * reach,
                window.height + 2 * reach,
            );
            skin::capture_outline(&mut painter, theme, around, reach, &look);
        } else {
            skin::focus_border(&mut painter, theme, super::area(window), reach, &look);
        }
        let mut laid: Vec<SceneRect> = solids.iter().map(|solid| solid.rectangle).collect();
        for placed in sink.map_or_else(Vec::new, |sink| sink.close().boxes) {
            if placed.clip.is_empty() {
                // Drawn whole: its light reaches this far at most.
                let rectangle = placed.value.shape.rectangle;
                let cast = if placed.value.shadow.is_some() { 40 } else { 0 };
                let by = cast * SCENE_UNITS_PER_PIXEL;
                laid.push(SceneRect {
                    x: rectangle.x - by,
                    y: rectangle.y - by,
                    width: rectangle.width + 2 * by,
                    height: rectangle.height + 2 * by,
                });
            } else {
                laid.extend(placed.clip);
            }
        }
        laid
    };
    let inner = SceneRect::from_logical(window);
    let ring = SceneRect::from_logical(Rect {
        x: window.x - reach,
        y: window.y - reach,
        width: window.width + 2 * reach,
        height: window.height + 2 * reach,
    });
    for scale_percent in [100, 125, 200] {
        for way in ["placed", "solids", "moving"] {
            let what = format!("{way} at {scale_percent}%");
            // The standard ring, lit the same, shows that light on a window would be seen here.
            let standard = drawn(scale_percent, way, false, &Theme::original());
            assert!(standard.iter().any(|at| at.overlaps(inner)), "{what}");
            for theme in [&theme, &hostile] {
                let laid = drawn(scale_percent, way, false, theme);
                assert!(
                    laid.iter().any(|at| at.intersection(ring) != Some(*at)),
                    "{what}: no light"
                );
                assert!(!laid.iter().any(|at| at.overlaps(inner)), "{what}");
            }
            let captured = drawn(scale_percent, way, true, &hostile);
            assert!(!captured.is_empty());
            for at in captured {
                assert!(!at.overlaps(inner), "{what}");
                assert!(at.intersection(ring) == Some(at), "{what}: cast {at:?}");
            }
        }
    }
}

/// A window a chat controls says so on its title bar wherever it would without a recipe, and keeps
/// its own name beside that, however much room the recipe asks for.
#[test]
fn a_title_bar_s_recipe_never_takes_the_chat_badge_or_the_name_off_a_compact_bar() {
    let mut state = framed_state();
    state
        .remote_input
        .push(remote_input_for(1, false, None, Vec::new(), "Scene one", 1));
    let spaced = |button: i32, padding: i32, reserve: Option<i32>| {
        adopting(|theme| {
            theme.spacing.shell.title_button_width = button;
            theme.spacing.shell.title_bar_padding = padding;
            if let Some(reserve) = reserve {
                let recipe: SkinRecipe = serde_json::from_value(serde_json::json!({
                    "reserve": { "width": { "px": reserve } },
                    "ops": [{ "within": "reserved",
                        "draw": { "box": { "fill": { "solid": "accent" } } } }],
                }))
                .expect("a recipe");
                theme.skin_recipes = SkinRecipes::default().with(Kind::TitleBar, recipe);
                theme.validate().expect("a drawable theme");
            }
        })
    };
    let mut kept = 0;
    for (button, padding) in [(34, 10), (52, 18), (24, 4)] {
        for width in [
            130, 150, 200, 240, 260, 300, 320, 360, 400, 440, 480, 560, 700,
        ] {
            let mut state = state.clone();
            state.windows[0].rectangle.width = width;
            let badge = |reserve: Option<i32>| {
                let _theme = spaced(button, padding, reserve);
                let bar = framed_bar(&state);
                let controls = title_controls(bar);
                let label = title_bar_label(bar, &controls).map_or(0, |label| label.width);
                let art = skin::title_art_width(&shell_theme(), &title_bar_look(), bar.width);
                let badge = window_badge(&state, &state.windows[0]);
                let name = label
                    - art
                    - badge
                        .as_ref()
                        .map_or(0, |badge| badge.rectangle.width + title_bar_padding());
                (badge, art, name, controls.is_empty())
            };
            let (plain, ..) = badge(None);
            for reserve in [60, 94, 120, 4000] {
                let (drawn, art, name, bare) = badge(Some(reserve));
                let what = format!("{width} wide, {reserve} asked, {button} and {padding}");
                assert_eq!(drawn.is_some(), plain.is_some(), "{what}");
                assert!(
                    art == 0 || (drawn.is_some() && name >= 60),
                    "{what}: {name}"
                );
                assert!(!bare || art == 0, "{what}");
                kept += usize::from(art > 0);
            }
        }
    }
    assert!(kept > 20, "wide bars still have their art");
}

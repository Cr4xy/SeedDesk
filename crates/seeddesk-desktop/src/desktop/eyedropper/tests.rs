use super::*;

fn display(
    name: &str,
    width: i32,
    height: i32,
    scale_percent: u32,
    orientation: DisplayOrientation,
) -> DesktopDisplay {
    let mode = DisplayMode {
        width,
        height,
        refresh_mhz: 60_000,
    };
    DesktopDisplay {
        adaptive_sync: Default::default(),
        adaptive_sync_state: Default::default(),
        name: name.to_owned(),
        physical: None,
        output_color: None,
        modes: vec![mode],
        mode,
        scale_percent,
        orientation,
        primary: true,
        mirror_of: None,
    }
}

fn state_for(displays: Vec<DesktopDisplay>, origins: &[(i32, i32)]) -> DesktopState {
    let mut state = super::super::tests::desk_state();
    state.outputs = displays
        .iter()
        .zip(origins)
        .map(|(display, (x, y))| {
            let (width, height) = display
                .orientation
                .size(display.mode.width, display.mode.height);
            let scale = i64::from(display.scale_percent);
            Rect {
                x: *x,
                y: *y,
                width: ((i64::from(width) * 100 + scale / 2) / scale) as i32,
                height: ((i64::from(height) * 100 + scale / 2) / scale) as i32,
            }
        })
        .collect();
    state.displays = displays;
    let first = state.outputs[0];
    state.pointer = Point {
        x: f64::from(first.x + 10),
        y: f64::from(first.bottom() - 10),
    };
    state
}

fn pt(x: f64, y: f64) -> Point {
    Point { x, y }
}

fn target(output: usize, x: i32, y: i32) -> EyedropperTarget {
    EyedropperTarget { output, x, y }
}

fn output_grid(output: &EyedropperOutput) -> seeddesk_core::scene::OutputGrid {
    seeddesk_core::scene::OutputGrid {
        rectangle: output.logical,
        device_width: output.device_width,
        device_height: output.device_height,
        scale_percent: output.scale_percent,
    }
}

fn fractional_state() -> DesktopState {
    state_for(
        vec![
            display("left", 1001, 751, 125, DisplayOrientation::Landscape),
            display("right", 1280, 960, 100, DisplayOrientation::Landscape),
        ],
        &[(-1000, -500), (0, 300)],
    )
}

#[test]
fn parent_anchor_chooses_only_the_panel_output_without_moving_the_real_pointer_target() {
    let state = fractional_state();
    let original = Eyedropper::freeze(&state).unwrap();
    let mut anchored = Eyedropper::freeze_at(&state, pt(640.0, 600.0)).unwrap();
    assert_eq!(original.panel_output, 0);
    assert_eq!(anchored.panel_output, 1);
    assert_eq!(anchored.outputs, original.outputs);
    assert_eq!(anchored.target, original.target);
    assert_eq!(anchored.marker(), original.marker());
    assert!(anchored.geometry_matches(&state));
    let layout = anchored.layout();
    anchored.cycle_output(false);
    anchored.update_pointer(pt(-900.0, -100.0));
    assert_eq!(anchored.layout(), layout);
    assert_eq!(state.pointer, pt(-990.0, 91.0));
    let in_gap = Eyedropper::freeze_at(&state, pt(-100.0, 200.0)).unwrap();
    assert_eq!(in_gap.panel_output, 0);
    assert_eq!(in_gap.target, original.target);
}

#[test]
fn fractional_pointer_membership_precedes_edge_rounding_and_never_selects_a_gap() {
    let picker = Eyedropper::freeze(&fractional_state()).unwrap();
    for (point, expected) in [
        (pt(-1000.0, -500.0), Some((0, 0))),
        (pt(-999.5, -499.5), Some((1, 1))),
        (pt(-199.001, 100.999), Some((1000, 750))),
        (pt(-1000.001, -500.0), None),
        (pt(-199.0, -100.0), None),
        (pt(-500.0, 101.0), None),
        (pt(-100.0, 200.0), None),
        (pt(f64::NAN, 400.0), None),
    ] {
        assert_eq!(
            picker.pointer_target(point).map(|p| (p.x, p.y)),
            expected,
            "{point:?}"
        );
    }
    assert_eq!(picker.pointer_target(pt(0.0, 300.0)), Some(target(1, 0, 0)));
}

#[test]
fn rotations_record_upright_native_dimensions_and_marker_round_trips_each_edge() {
    for orientation in [
        DisplayOrientation::Landscape,
        DisplayOrientation::Portrait,
        DisplayOrientation::Inverted,
        DisplayOrientation::PortraitLeft,
    ] {
        let state = state_for(
            vec![display("rotated", 1283, 963, 175, orientation)],
            &[(-800, -700)],
        );
        let mut picker = Eyedropper::freeze(&state).unwrap();
        let output = picker.outputs[0].clone();
        assert_eq!(
            (output.device_width, output.device_height),
            orientation.size(1283, 963)
        );
        assert_eq!(output.orientation, orientation);
        let grid = output_grid(&output);
        for x in [0, 1, 2, output.device_width - 1] {
            for y in [0, 1, output.device_height - 1] {
                picker.target = Some(target(0, x, y));
                let device =
                    seeddesk_core::scene::device_rect(picker.marker().unwrap(), grid).unwrap();
                assert_eq!(
                    (device.x, device.y, device.width, device.height),
                    (x, y, 1, 1),
                    "{orientation:?}"
                );
            }
        }
        let corner = picker
            .pointer_target(Point {
                x: f64::from(output.logical.right()) - 0.001,
                y: f64::from(output.logical.bottom()) - 0.001,
            })
            .unwrap();
        assert_eq!(
            (corner.x, corner.y),
            (output.device_width - 1, output.device_height - 1)
        );
    }
}

#[test]
fn mirrors_use_the_source_once_and_cycling_never_visits_projector_pixels() {
    let mut state = fractional_state();
    let mut mirror = display("projector", 640, 480, 100, DisplayOrientation::PortraitLeft);
    mirror.mirror_of = Some("left".to_owned());
    state.displays.push(mirror);
    let source = state.outputs[0];
    state.outputs.push(source);
    let mut picker = Eyedropper::freeze(&state).unwrap();
    assert_eq!(
        picker
            .outputs
            .iter()
            .map(|o| o.name.as_str())
            .collect::<Vec<_>>(),
        ["left", "right"]
    );
    picker.target = Some(target(0, 1000, 750));
    assert!(picker.cycle_output(false));
    assert_eq!(picker.target, Some(target(1, 1000, 750)));
    assert!(picker.cycle_output(false));
    assert_eq!(picker.target.unwrap().output, 0);
    assert!(picker.cycle_output(true));
    assert_eq!(picker.target.unwrap().output, 1);
    state.displays[2].mode.width = 1920;
    state.displays[2].scale_percent = 200;
    assert!(
        picker.geometry_matches(&state),
        "destination resampling is not a new source"
    );
}

#[test]
fn arrows_reach_every_native_pixel_without_logical_round_trips_and_clamp_at_edges() {
    let mut picker = Eyedropper::freeze(&fractional_state()).unwrap();
    picker.target = Some(target(0, 0, 0));
    assert!(!picker.nudge(EyedropperDirection::Left));
    assert!(!picker.nudge(EyedropperDirection::Up));
    for x in 1..1001 {
        assert!(picker.nudge(EyedropperDirection::Right));
        assert_eq!(picker.target.unwrap().x, x);
    }
    assert!(!picker.nudge(EyedropperDirection::Right));
    for y in 1..751 {
        assert!(picker.nudge(EyedropperDirection::Down));
        assert_eq!(picker.target.unwrap().y, y);
    }
    assert!(!picker.nudge(EyedropperDirection::Down));
    assert!(picker.nudge(EyedropperDirection::Left));
    assert!(picker.nudge(EyedropperDirection::Up));
    assert_eq!(picker.target, Some(target(0, 999, 749)));
    picker.target = None;
    assert!(
        picker.nudge(EyedropperDirection::Right),
        "keyboard operation recovers from a desktop gap"
    );
    assert!(picker.validate());
}

#[test]
fn frozen_target_and_marker_survive_live_geometry_changes_while_matching_detects_them() {
    let mut state = fractional_state();
    let picker = Eyedropper::freeze(&state).unwrap();
    let before = picker.clone();
    let marker = picker.marker();
    state.pointer = Point { x: 100.0, y: 400.0 };
    assert!(picker.geometry_matches(&state));
    state.outputs[0].x += 17;
    state.displays[0].scale_percent = 150;
    assert!(!picker.geometry_matches(&state));
    assert_eq!(picker, before);
    assert_eq!(picker.marker(), marker);
    assert!(
        picker.validate(),
        "migration validation uses the frozen snapshot, not today's layout"
    );
}

#[test]
fn serialized_picker_rejects_unknown_fields_and_invalid_native_targets_or_layouts() {
    let picker = Eyedropper::freeze(&fractional_state()).unwrap();
    let value = serde_json::to_value(&picker).unwrap();
    let decoded: Eyedropper = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(decoded, picker);
    assert!(decoded.validate());
    for path in ["root", "output", "target", "layout"] {
        let mut bad = value.clone();
        let object = match path {
            "root" => &mut bad,
            "output" => &mut bad["outputs"][0],
            "target" => &mut bad["target"],
            "layout" => &mut bad["panel_layout"],
            _ => unreachable!(),
        };
        object["foreign"] = true.into();
        assert!(serde_json::from_value::<Eyedropper>(bad).is_err(), "{path}");
    }
    for (key, invalid) in [("x", -1), ("x", 1001), ("y", 751), ("output", 8)] {
        let mut bad = value.clone();
        bad["target"][key] = invalid.into();
        assert!(!serde_json::from_value::<Eyedropper>(bad)
            .unwrap()
            .validate());
    }
    let mut bad = picker.clone();
    bad.outputs[0].scale_percent = 0;
    assert!(!bad.validate());
    let mut bad = picker.clone();
    bad.outputs[0].logical.x = i32::MAX;
    assert!(!bad.validate());
    let mut bad = picker.clone();
    bad.panel_layout.confirm.x += 1;
    assert!(!bad.validate());
}

fn contains_rect(outer: Rect, inner: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.right() <= outer.right()
        && inner.bottom() <= outer.bottom()
}

#[test]
fn complete_bilingual_panel_falls_back_from_tiny_outputs_and_refuses_no_fit() {
    for (width, height) in [(1, 1), (80, 60), (320, 100), (150, 480)] {
        let mut state = state_for(
            vec![display(
                "tiny",
                width,
                height,
                100,
                DisplayOrientation::Landscape,
            )],
            &[(-1200, -100)],
        );
        assert!(Eyedropper::freeze(&state).is_none());
        state.displays.push(display(
            "large",
            1024,
            768,
            100,
            DisplayOrientation::Landscape,
        ));
        state.outputs.push(Rect {
            x: 200,
            y: 100,
            width: 1024,
            height: 768,
        });
        let picker = Eyedropper::freeze(&state).unwrap();
        assert_eq!(picker.panel_output, 1);
        let layout = picker.layout();
        assert!(contains_rect(state.outputs[1], layout.panel));
        assert!(contains_rect(layout.panel, layout.cancel));
        assert!(contains_rect(layout.panel, layout.confirm));
        assert!(layout.cancel.right() < layout.confirm.x);
        for (selecting, language) in LANGUAGES
            .into_iter()
            .flat_map(|language| [false, true].map(|selecting| (selecting, language)))
        {
            let lines = instruction_lines(selecting, language, layout.panel.width - 24);
            let keys = if selecting {
                SELECTING_KEYS
            } else {
                QUESTION_KEYS
            };
            let original = keys.map(|key| WORDS.static_text(language, key)).join(" ");
            assert_eq!(
                lines.join(" ").split_whitespace().collect::<Vec<_>>(),
                original.split_whitespace().collect::<Vec<_>>()
            );
            let start = layout.panel.y
                + 12
                + heading_font().line_height
                + 8
                + requester_lines(layout.panel.width - 24) * detail_font().line_height
                + detail_font().line_height
                + 12;
            let end = start + lines.len() as i32 * detail_font().line_height;
            assert!(end + 12 + detail_font().line_height <= layout.cancel.y - 12);
        }
    }
}

#[test]
fn panel_and_held_button_targets_stay_fixed_through_pointer_and_keyboard_selection() {
    let mut picker = Eyedropper::freeze(&fractional_state()).unwrap();
    let layout = picker.layout();
    let target = picker.target;
    for rectangle in [layout.cancel, layout.confirm] {
        assert!(!picker.update_pointer(Point {
            x: f64::from(rectangle.x + 2),
            y: f64::from(rectangle.y + 2)
        }));
        assert_eq!(
            picker.target, target,
            "confirming never samples the control's position"
        );
    }
    picker.update_pointer(pt(0.0, 300.0));
    picker.nudge(EyedropperDirection::Right);
    picker.cycle_output(true);
    assert_eq!(picker.layout(), layout);
    assert!(picker.update_pointer(pt(-100.0, 200.0)));
    assert!(picker.target.is_none());
    assert_eq!(picker.layout(), layout);
}

#[test]
fn contrasting_marker_keeps_the_selected_pixel_clear_and_clips_to_native_source() {
    let mut picker = Eyedropper::freeze(&fractional_state()).unwrap();
    let output = picker.outputs[0].clone();
    let grid = output_grid(&output);
    for (x, y) in [(0, 0), (500, 400), (1000, 750)] {
        picker.target = Some(target(0, x, y));
        let mut art = Vec::new();
        push_marker(&mut art, &picker);
        assert!(art.iter().any(|s| s.rgba == cursor_fill_rgba()));
        assert!(art.iter().any(|s| s.rgba == cursor_outline_rgba()));
        for solid in art {
            let d = seeddesk_core::scene::device_rect(solid.rectangle, grid).unwrap();
            assert!(
                d.x >= 0
                    && d.y >= 0
                    && d.x + d.width <= output.device_width
                    && d.y + d.height <= output.device_height
            );
            assert!(!(x >= d.x && x < d.x + d.width && y >= d.y && y < d.y + d.height));
        }
    }
}

#[test]
fn keyboard_selected_pixels_under_the_panel_keep_the_marker_above_every_control() {
    let mut picker = Eyedropper::freeze(&fractional_state()).unwrap();
    let layout = picker.layout();
    for underneath in [layout.panel, layout.cancel, layout.confirm] {
        let point = Point {
            x: f64::from(underneath.x + underneath.width / 2),
            y: f64::from(underneath.y + underneath.height / 2),
        };
        picker.target = picker.pointer_target(point);
        assert!(picker.nudge(EyedropperDirection::Right));
        assert!(picker.marker().unwrap().fits(layout.panel));
        let mut marker = Vec::new();
        push_marker(&mut marker, &picker);
        let mut scene = Vec::new();
        push_eyedropper(
            &mut scene,
            &picker,
            EyedropperRequester::Identified("fixture caller"),
            true,
            true,
            true,
            None,
        );
        assert!(
            scene.len() > marker.len(),
            "the instruction panel and controls are present"
        );
        assert!(
            scene.ends_with(&marker),
            "no opaque panel, label or button may cover a selected-pixel marker"
        );
        assert_eq!(
            picker.layout(),
            layout,
            "drawing above a control never moves its click target"
        );
        let marked = marker.last().unwrap().rectangle;
        let topmost = scene
            .iter()
            .rev()
            .find(|element| {
                let rect = element.rectangle;
                rect.x <= marked.x
                    && rect.y <= marked.y
                    && rect.right() > i64::from(marked.x)
                    && rect.bottom() > i64::from(marked.y)
            })
            .unwrap();
        assert_eq!(topmost.rgba, cursor_outline_rgba());
    }
}

#[test]
fn catalogs_preserve_opaque_native_coordinates_and_measure_both_languages() {
    WORDS.validate().unwrap();
    let state = fractional_state();
    let mut picker = Eyedropper::freeze(&state).unwrap();
    let opaque = "Cancel {title} – Bildschirm";
    picker.outputs[0].name = opaque.into();
    picker.target = Some(target(0, 71, 83));
    for language in LANGUAGES {
        assert_eq!(
            selection_status(&picker, language),
            format!("{opaque}: 71, 83")
        );
        for selecting in [false, true] {
            let lines = instruction_lines(selecting, language, picker.layout().panel.width - 24);
            assert!(!lines.is_empty());
            assert!(lines
                .iter()
                .all(|line| super::super::text_width(detail_font(), line)
                    <= picker.layout().panel.width - 24));
        }
    }
    assert_eq!(
        WORDS.static_text(seeddesk_locale::Language::German, "cancel"),
        "Abbrechen"
    );
    assert_eq!(
        WORDS.static_text(seeddesk_locale::Language::English, "cancel"),
        "Cancel"
    );
}

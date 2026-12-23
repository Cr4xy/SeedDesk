//! Tests a theme's shell layout: the window buttons in every order at either end of a title bar,
//! the window's name set left, centred or right beside the chat badge and the room a title bar's
//! art keeps, and the bar's three sections in every order on every edge. Whatever the order, each
//! thing is drawn, hit-tested, inspected and anchored on at one place, and nothing overlaps.
use super::*;
use seeddesk_ui::appearance::skin::{self, Op, Part, Recording};
use seeddesk_ui::appearance::theme::layout::{
    ArtSide, BarLayout, BarSection, ShellLayout, Side, TitleAlign, TitleBarLayout, TitleButton,
};
use seeddesk_ui::appearance::theme::{named, Scheme, SkinRecipes, Theme};

fn laid_out_theme(layout: ShellLayout, adjust: impl FnOnce(&mut Theme)) -> AppearanceGuard {
    let mut theme = Theme::original();
    theme.name = "laid-out".to_owned();
    theme.label = "Laid out".to_owned();
    theme.layout = layout;
    adjust(&mut theme);
    theme.validate().expect("a drawable theme");
    AppearanceGuard::published(theme, |_| {})
}

/// A title bar of live readings: a sweep along it, and a lamp, the window's code and a trace in
/// room it keeps of its own beside the name.
fn readout_title_bar() -> SkinRecipes {
    let quiet = serde_json::json!({ "mix": ["rest", "mark", 0.35] });
    let lamp = serde_json::json!({ "x": { "px": 6.0 }, "y": { "share": 0.5, "px": -2.0 },
        "width": { "px": 4.0 }, "height": { "px": 4.0 } });
    let beside = serde_json::json!({ "code": 1.0, "px": 22.0 });
    let tall = serde_json::json!({ "share": 0.4, "least": 1.0 });
    let readout = serde_json::json!({
        "reserve": { "width": { "code": 1.0, "px": 58.0 }, "keep": { "cross": 2.0, "px": 1.0 } },
        "ops": [
            { "draw": { "sweep": { "strip": { "cross": 0.25, "least": 2.0 }, "steps": 6,
                "strength": 0.4, "color": "accent" } } },
            { "within": "reserved", "when": [{ "busy": true }], "draw": { "box": { "rect": lamp,
                "glow": { "blur": 4.0, "color": { "mix": ["transparent", "accent", 0.8] } } } } },
            { "within": "reserved", "when": [{ "busy": false, "focused": true }], "draw": { "box": {
                "rect": lamp,
                "glow": { "blur": 4.0, "color": { "mix": ["transparent", "accent", 0.4] } } } } },
            { "within": "reserved", "when": [{ "busy": true }],
                "draw": { "box": { "rect": lamp, "fill": { "solid": "accent" } } } },
            { "within": "reserved", "when": [{ "busy": false }],
                "draw": { "box": { "rect": lamp, "fill": { "solid": quiet } } } },
            { "within": "reserved", "draw": { "code": {
                "rect": { "x": { "px": 16.0 }, "width": { "code": 1.0 } }, "color": "mark" } } },
            { "within": "reserved", "draw": { "box": { "fill": { "solid": quiet }, "rect": {
                "x": beside, "y": { "share": 0.5, "plus": { "share": 0.2 } },
                "width": { "px": 35.0 }, "height": { "px": 1.0 } } } } },
            { "within": "reserved", "when": [{ "focused": true }], "draw": { "trace": {
                "rect": { "x": beside, "width": { "px": 35.0 }, "height": tall,
                    "y": { "share": 0.5, "plus": { "share": 0.2 }, "less": tall } },
                "gap": { "px": 1.0 }, "color": "accent" } } },
        ],
    });
    SkinRecipes::default().with(
        skin::Kind::TitleBar,
        serde_json::from_value(readout).expect("a recipe"),
    )
}

fn laid_out(layout: ShellLayout) -> AppearanceGuard {
    laid_out_theme(layout, |_| {})
}

fn orders<T: Copy + PartialEq>(all: [T; 3]) -> Vec<[T; 3]> {
    let mut orders = Vec::new();
    for a in all {
        for b in all.into_iter().filter(|b| *b != a) {
            for c in all.into_iter().filter(|c| *c != a && *c != b) {
                orders.push([a, b, c]);
            }
        }
    }
    assert_eq!(orders.len(), 6);
    orders
}

fn title_layout(buttons_side: Side, button_order: [TitleButton; 3]) -> ShellLayout {
    ShellLayout {
        title_bar: TitleBarLayout {
            buttons_side,
            button_order,
            ..TitleBarLayout::ORIGINAL
        },
        ..ShellLayout::ORIGINAL
    }
}

fn control_of(button: TitleButton) -> TitleControl {
    match button {
        TitleButton::Minimise => TitleControl::Minimize,
        TitleButton::Maximise => TitleControl::Maximize,
        TitleButton::Close => TitleControl::Close,
    }
}

fn disjoint(boxes: &[(&str, Rect)]) {
    for (index, (name, rectangle)) in boxes.iter().enumerate() {
        for (other, against) in &boxes[index + 1..] {
            assert!(
                rectangle_intersection(*rectangle, *against).is_none(),
                "{name} {rectangle:?} overlaps {other} {against:?}"
            );
        }
    }
}

#[test]
fn title_buttons_stand_in_every_order_at_either_end_and_answer_where_they_are_drawn() {
    let original = {
        let state = framed_state();
        title_controls(framed_bar(&state))
    };
    for side in [Side::Left, Side::Right] {
        for order in orders(TitleButton::ALL) {
            let _guard = laid_out(title_layout(side, order));
            let mut state = framed_state();
            let bar = framed_bar(&state);
            let controls = title_controls(bar);
            let what = format!("{side:?} {order:?}");
            assert_eq!(
                controls.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
                order.map(control_of).to_vec(),
                "{what}"
            );
            for pair in controls.windows(2) {
                assert_eq!(pair[0].1.right(), pair[1].1.x, "{what}: one run");
            }
            match side {
                Side::Left => assert_eq!(controls[0].1.x, bar.x, "{what}"),
                Side::Right => assert_eq!(controls[2].1.right(), bar.right(), "{what}"),
            }
            if side == Side::Right && order == TitleButton::ALL {
                assert_eq!(controls, original, "Original's arrangement is untouched");
            }
            let label = title_bar_label(bar, &controls).expect("a name's strip");
            assert!(rectangle_fits(label, bar), "{what}");
            let mut boxes = vec![("label", label)];
            boxes.extend(controls.iter().map(|(_, rectangle)| ("button", *rectangle)));
            disjoint(&boxes);
            for (control, rectangle) in &controls {
                state.pointer = center_of(*rectangle);
                assert_eq!(
                    title_bar_at(&state),
                    Some((1, Some(*control))),
                    "{what}: {control:?}"
                );
                let inspected = shell_widget_inspection(&state).expect("an inspection");
                assert_eq!(
                    inspected.nodes.last().unwrap().label,
                    control.mark(false).label(),
                    "{what}"
                );
            }
            state.pointer = center_of(label);
            assert_eq!(title_bar_at(&state), Some((1, None)), "{what}");
            // The button drawn as Close closes the window, wherever it stands.
            let close = controls
                .iter()
                .find(|(control, _)| *control == TitleControl::Close)
                .unwrap()
                .1;
            let (_, action) = press_in(framed_state(), close);
            assert_eq!(
                action,
                DesktopAction::RequestWindow {
                    window: 1,
                    request: WindowRequest::Close
                },
                "{what}"
            );
        }
    }
}

/// The marks a title bar's skin draws beside its buttons, which must stand in the art's own room.
fn title_art_marks(bar: Rect, controls: &[(TitleControl, Rect)]) -> Vec<skin::Area> {
    let theme = shell_theme();
    let look = title_bar_look();
    let buttons = controls
        .iter()
        .map(|(control, rectangle)| skin::TitleControl {
            area: area(*rectangle),
            icon: skin::Icon::Close,
            look: title_button_look(*control == TitleControl::Close, text_rgba()),
            state: skin::State::REST,
        })
        .collect::<Vec<_>>();
    let mut drawn = Recording::new();
    skin::title_bar_live(
        &mut drawn,
        &theme,
        area(bar),
        &look,
        &buttons,
        true,
        &skin::TitleLive {
            focused: true,
            code: Some(0x1234),
            activity: &[40; 12],
            ..skin::TitleLive::NONE
        },
    );
    let in_buttons = |laid: skin::Area| {
        controls
            .iter()
            .any(|(_, rectangle)| laid.x >= rectangle.x && laid.right() <= rectangle.right())
    };
    drawn
        .ops
        .into_iter()
        .filter_map(|op| match op {
            Op::Fill(Part::Mark | Part::Label, laid, _)
            | Op::Text(Part::Mark | Part::Label, laid, ..)
            | Op::Icon(Part::Mark | Part::Label, laid, ..) => Some(laid),
            Op::Shaped(Part::Mark | Part::Label, shaped) => Some(shaped.area),
            _ => None,
        })
        .filter(|laid| !in_buttons(*laid))
        .collect()
}

#[test]
fn a_name_its_chat_badge_and_the_art_s_room_never_meet_whatever_the_layout() {
    let words = "Quarterly report for the planning committee";
    for side in [Side::Left, Side::Right] {
        for art_side in [ArtSide::Buttons, ArtSide::Opposite] {
            for align in [TitleAlign::Left, TitleAlign::Center, TitleAlign::Right] {
                let layout = ShellLayout {
                    title_bar: TitleBarLayout {
                        buttons_side: side,
                        button_order: [
                            TitleButton::Close,
                            TitleButton::Maximise,
                            TitleButton::Minimise,
                        ],
                        title_align: align,
                        art_side,
                    },
                    ..ShellLayout::ORIGINAL
                };
                // The readout keeps room of its own beside the name on any bar.
                let _guard = laid_out_theme(layout, |theme| {
                    theme.skin_recipes = readout_title_bar();
                });
                let what = format!("{side:?} {art_side:?} {align:?}");
                let mut state = framed_state();
                state.windows[0].title = words.to_owned();
                state
                    .remote_input
                    .push(remote_input_for(1, false, None, Vec::new(), "Plans", 2));
                let state = migrate_state(state);
                let bar = framed_bar(&state);
                let controls = title_controls(bar);
                let kept = skin::title_art_width(&shell_theme(), &title_bar_look(), bar.width);
                assert!(kept > 0, "{what}");
                let art = title_art_room(bar, &controls, kept).expect("room for the art");
                let strip = title_name_strip(bar, &controls, kept).expect("room for a name");
                let badge = window_badge(&state, &state.windows[0]).expect("a chat badge");
                assert!(rectangle_fits(badge.rectangle, strip), "{what}");
                let room =
                    title_text_room(strip, badge.rectangle.width + title_bar_padding(), align)
                        .expect("room for the name");
                let font = heading_font();
                let text = fitted_text(font, words, room.width);
                assert!(!text.is_empty(), "{what}");
                let advance = text_width(font, &text).min(room.width);
                let x = title_text_x(bar, room, advance, align);
                let name = Rect {
                    x,
                    width: advance,
                    ..room
                };
                assert!(rectangle_fits(name, room), "{what}");
                let mut boxes = vec![("name", name), ("badge", badge.rectangle), ("art", art)];
                boxes.extend(controls.iter().map(|(_, rectangle)| ("button", *rectangle)));
                disjoint(&boxes);
                for (_, placed) in &boxes {
                    assert!(rectangle_fits(*placed, bar), "{what}");
                }
                // The art keeps its room beside the buttons or at the bar's far end.
                let beside = match side {
                    Side::Left => art.x == controls[2].1.right(),
                    Side::Right => art.right() == controls[0].1.x,
                };
                let far = match side {
                    Side::Left => art.right() == bar.right(),
                    Side::Right => art.x == bar.x,
                };
                assert_eq!(
                    (beside, far),
                    (art_side == ArtSide::Buttons, art_side == ArtSide::Opposite),
                    "{what}"
                );
                // And the skin draws it there and nowhere else.
                let marks = title_art_marks(bar, &controls);
                assert!(!marks.is_empty(), "{what}");
                for laid in marks {
                    assert!(
                        laid.x >= art.x && laid.right() <= art.right(),
                        "{what}: {laid:?} outside {art:?}"
                    );
                }
                // The badge is where it is pressed.
                let mut pointed = state.clone();
                pointed.pointer = center_of(badge.rectangle);
                assert_eq!(window_badge_at(&pointed), Some(1), "{what}");
                // A short name stands over the middle of the bar when centred.
                if align == TitleAlign::Center {
                    let short = text_width(font, "Notes");
                    let at = title_text_x(bar, room, short, align);
                    let middle = bar.x + (bar.width - short) / 2;
                    assert_eq!(at, middle.clamp(room.x, room.right() - short), "{what}");
                }
            }
        }
    }
}

#[test]
fn original_s_title_bar_keeps_its_name_beside_the_buttons_and_its_art_beside_them() {
    let _guard = laid_out_theme(ShellLayout::ORIGINAL, |theme| {
        theme.skin_recipes = readout_title_bar();
    });
    let state = framed_state();
    let bar = framed_bar(&state);
    let controls = title_controls(bar);
    let kept = skin::title_art_width(&shell_theme(), &title_bar_look(), bar.width);
    let label = title_bar_label(bar, &controls).unwrap();
    assert_eq!(label.x, bar.x + title_bar_padding());
    assert_eq!(label.right(), controls[0].1.x - title_bar_padding());
    let strip = title_name_strip(bar, &controls, kept).unwrap();
    assert_eq!(
        strip,
        Rect {
            width: label.width - kept,
            ..label
        }
    );
    let room = title_text_room(strip, 30, TitleAlign::Left).unwrap();
    assert_eq!(room.x, label.x);
    assert_eq!(room.width, label.width - kept - 30);
    assert_eq!(title_text_x(bar, room, 40, TitleAlign::Left), label.x);
    assert_eq!(
        title_art_room(bar, &controls, kept).unwrap().right(),
        controls[0].1.x
    );
}

/// What stands on the bar, by section: the launcher's Menu button and desktop switcher, the
/// window strip, and the status section's boxes.
fn sections(output: ShellOutput) -> [Vec<Rect>; 3] {
    let status = bar_status(output);
    [
        std::iter::once(menu_button_rect(output))
            .chain(virtual_desktop_selector(output, output.desktops))
            .collect(),
        window_strip(output).into_iter().collect(),
        status.boxes().collect(),
    ]
}

fn along(edge: BarEdge, boxes: &[Rect]) -> (i32, i32) {
    (
        boxes.iter().map(|b| edge.start(*b)).min().unwrap(),
        boxes.iter().map(|b| edge.end(*b)).max().unwrap(),
    )
}

fn meets_along(edge: BarEdge, panel: Rect, (start, end): (i32, i32)) -> bool {
    edge.start(panel) < end && edge.end(panel) > start
}

#[test]
fn bar_sections_stand_in_every_order_on_every_edge_and_answer_where_they_are_drawn() {
    for edge in BarEdge::ALL {
        let original = {
            let mut output = shell_outputs(&desk_with_bar(edge))[0];
            output.recording = true;
            bar_boxes(output)
        };
        for order in orders(BarSection::ALL) {
            let what = format!("{edge:?} {order:?}");
            let _guard = laid_out(ShellLayout {
                bar: BarLayout {
                    section_order: order,
                },
                ..ShellLayout::ORIGINAL
            });
            let mut state = desk_with_bar(edge);
            update_generation_state(&mut state, |generation| {
                generation.clock = Some(CLOCK_LAYOUT_SAMPLE);
            });
            let mut recording = shell_outputs(&state)[0];
            recording.recording = true;
            let bar = bar_rect(recording);
            let boxes = bar_boxes(recording);
            assert_eq!(boxes.len(), 8, "{what} has room for everything");
            if order == BarSection::ALL {
                assert_eq!(boxes, original, "{what}: Original's bar is untouched");
            }
            for placed in &boxes {
                assert!(rectangle_fits(*placed, bar), "{what}: {placed:?}");
            }
            disjoint(&boxes.iter().map(|b| ("box", *b)).collect::<Vec<_>>());
            // Each section is Original's, moved along the bar as a whole.
            let mut spans = Vec::new();
            for section in BarSection::ALL {
                let placed = bar_boxes_section(&boxes, section);
                let before = bar_boxes_section(&original, section);
                let by = edge.start(placed[0]) - edge.start(before[0]);
                for (now, before) in placed.iter().zip(before) {
                    assert_eq!(*now, moved_along(edge, before, by), "{what}: {section:?}");
                }
                spans.push((section, along(edge, &placed)));
            }
            spans.sort_by_key(|(_, (start, _))| *start);
            assert_eq!(
                spans
                    .iter()
                    .map(|(section, _)| *section)
                    .collect::<Vec<_>>(),
                order.to_vec(),
                "{what}"
            );
            for pair in spans.windows(2) {
                assert!(pair[0].1 .1 <= pair[1].1 .0, "{what}: {pair:?}");
            }
            let output = shell_outputs(&state)[0];
            let [launcher, windows, status] = sections(output).map(|placed| along(edge, &placed));

            // The Menu button opens the menu beside itself.
            let (menu, _) = press_in(state.clone(), menu_button_rect(output));
            let (_, shown) = open_menu_output(&menu).expect("the Menu button opens the menu");
            let panel = menu_panel_rect(shown);
            assert!(rectangle_fits(panel, clear_of_bar(output)), "{what}");
            assert!(meets_along(edge, panel, launcher), "{what}: {panel:?}");

            let (_, second) = virtual_desktop_buttons(output, output.desktops)[1];
            let (switched, _) = press_in(state.clone(), second);
            assert_eq!(active_virtual_desktop(&switched), 1, "{what}");

            for button in displayed_window_buttons(&state, 0) {
                let (start, end) = along(edge, &[button.rectangle]);
                assert!(start >= windows.0 && end <= windows.1, "{what}");
            }

            let StatusArea::Group(group) = bar_status(output).status.expect("a status area") else {
                panic!("{what}: a full bar carries the whole group");
            };
            let displays = status_button_rects(edge, group, output.status)
                .into_iter()
                .find(|(button, _)| *button == SystemButton::Displays)
                .unwrap()
                .1;
            let (settings, _) = press_in(state.clone(), displays);
            let (_, shown) = settings_output(&settings).expect("the display button opens Settings");
            let layout = settings_layout(shown).unwrap();
            assert!(rectangle_fits(layout.panel, clear_of_bar(output)), "{what}");
            assert!(meets_along(edge, layout.panel, status), "{what}");

            let clock = bar_status(output).clock.expect("a clock");
            let (calendar, _) = press_in(state.clone(), clock);
            assert!(calendar_output(&calendar).is_some(), "{what}");
            let panel = calendar_layout(output).unwrap().panel;
            assert!(rectangle_fits(panel, clear_of_bar(output)), "{what}");
            assert!(
                meets_along(edge, panel, status),
                "{what}: calendar {panel:?}"
            );

            // Every other panel the status section opens stands beside it too.
            let mut timed = state.clone();
            open_time_settings(&mut timed, 0, false);
            let (_, panel, _) = time_settings_layout(&timed).expect("time settings");
            assert!(rectangle_fits(panel, clear_of_bar(output)), "{what}");
            assert!(meets_along(edge, panel, status), "{what}: time {panel:?}");

            let mut noted = state.clone();
            open_notification_center(&mut noted, 0);
            let panel = notification_center_layout(&noted)
                .expect("the notification center")
                .panel;
            assert!(rectangle_fits(panel, clear_of_bar(output)), "{what}");
            assert!(
                meets_along(edge, panel, status),
                "{what}: notifications {panel:?}"
            );

            let warned = {
                let _warnings = hold_warnings(2);
                let anchor = warning_tray_item_rect(output).expect("the warning badge");
                let panel = warning_window_layout(output, &current_warnings(), 0)
                    .expect("the warning panel")
                    .panel;
                (anchor, panel)
            };
            assert!(rectangle_fits(warned.1, clear_of_bar(output)), "{what}");
            assert!(
                meets_along(edge, warned.1, along(edge, &[warned.0])),
                "{what}: warnings {warned:?}"
            );
        }
    }
}

/// The boxes [`bar_boxes`] lists for one section, in its order.
fn bar_boxes_section(boxes: &[Rect], section: BarSection) -> Vec<Rect> {
    match section {
        BarSection::Launcher => boxes[..2].to_vec(),
        BarSection::Windows => boxes[2..3].to_vec(),
        BarSection::Status => boxes[3..].to_vec(),
    }
}

#[test]
fn bar_notices_read_against_the_sheen_of_a_bar_recipe_as_against_vitrail_s_own() {
    bar_notice_palette_checks::assert_bar_notice_light_palette_const();
    let vitrail = named("vitrail").expect("SeedDesk ships Vitrail");
    let written = |ops: serde_json::Value| {
        let mut theme = vitrail.clone();
        theme.name = "vitrail-written".to_owned();
        theme.skin_recipes = SkinRecipes::default().with(
            skin::Kind::Bar,
            serde_json::from_value(serde_json::json!({ "ops": ops })).expect("a recipe"),
        );
        theme.validate().expect("a drawable theme");
        theme
    };
    // Vitrail's sheen, written down: the top third of a row, falling from 14% of its highlight.
    let sheen = written(serde_json::json!([
        { "draw": "standard" },
        { "when": [{ "wide": true }], "draw": { "box": {
            "rect": { "height": { "share": 0.34, "least": 1.0 } },
            "fill": { "linear": { "from": [0.5, 0.0], "to": [0.5, 1.0], "colors": [
                { "mix": ["transparent", { "theme": "highlight" }, 0.14] }, "transparent",
            ] } },
        } } },
    ]));
    // A face that leaves no built-in palette readable: black and white halves along the whole bar,
    // a row's split top from bottom and a column's left from right.
    let half = |wide: bool, second: bool, color: &str| {
        let (at, length) = if wide {
            ("y", "height")
        } else {
            ("x", "width")
        };
        serde_json::json!({ "when": [{ "wide": wide }], "draw": { "box": {
            "rect": {
                at: { "share": if second { 0.5 } else { 0.0 } },
                length: { "share": 0.5 },
            },
            "fill": { "solid": { "literal": color } },
        } } })
    };
    let striped = written(serde_json::json!([
        { "draw": "standard" },
        half(true, false, "#000000"),
        half(true, true, "#ffffff"),
        half(false, false, "#000000"),
        half(false, true, "#ffffff"),
    ]));
    // Bright art over part of the bar: a box and a slanted polygon over its far end, where the
    // status section stands. Neither runs the whole bar, and the notices must read against them.
    let boxed = written(serde_json::json!([
        { "draw": "standard" },
        { "draw": { "box": {
            "rect": { "align_x": "end", "align_y": "end",
                "width": { "share": 0.6 }, "height": { "share": 0.6 } },
            "fill": { "solid": { "literal": "#ffffff" } },
        } } },
    ]));
    let pointed = written(serde_json::json!([
        { "draw": "standard" },
        { "draw": { "polygon": { "color": { "literal": "#ffffff" }, "points": [
            { "x": { "share": 0.7 }, "y": { "share": 0.3 } },
            { "x": { "share": 1.0 }, "y": { "share": 0.3 } },
            { "x": { "share": 1.0 }, "y": { "share": 1.0 } },
            { "x": { "share": 0.75 }, "y": { "share": 1.0 } },
        ] } } },
    ]));
    // A bar that never lays its own face, over whatever stands behind it.
    let faceless = written(serde_json::json!([
        { "draw": { "box": {
            "fill": { "solid": { "mix": ["transparent", { "literal": "#101820" }, 0.6] } },
        } } },
    ]));
    // A frosted bar, blurring what stands round it.
    let frosted = written(serde_json::json!([
        { "draw": "standard" },
        { "draw": { "backdrop": { "blur": 8.0,
            "tint": { "mix": ["transparent", { "literal": "#101820" }, 0.4] } } } },
    ]));
    // `count` veils of white `share` deep laid one over another across the whole bar.
    let veiled = |count: usize, share: f32| {
        let veil = serde_json::json!({ "draw": { "box": {
            "fill": { "solid": { "mix": ["transparent", { "literal": "#ffffff" }, share] } },
        } } });
        let mut ops = vec![serde_json::json!({ "draw": "standard" })];
        ops.extend(std::iter::repeat_n(veil, count));
        written(serde_json::Value::Array(ops))
    };
    for edge in BarEdge::ALL {
        let scheme = |theme: &Theme| {
            let _guard = AppearanceGuard::published(theme.clone(), |_| {});
            let output = shell_outputs(&desk_with_bar(edge))[0];
            let tray = bar_status(output).tray.expect("a tray");
            let slot = tray_item_rect(edge, tray, 0);
            bar_notice_scheme(theme, output, slot)
        };
        let legacy = scheme(&vitrail);
        assert!(
            legacy.is_some(),
            "{edge:?}: Vitrail's bar keeps its own ground"
        );
        assert_eq!(scheme(&sheen), legacy, "{edge:?}");
        assert_eq!(scheme(&striped), None, "{edge:?}");
        assert_eq!(
            scheme(&boxed),
            None,
            "{edge:?}: a bright box over the notice"
        );
        assert_eq!(
            scheme(&pointed),
            None,
            "{edge:?}: a bright polygon over the notice"
        );
        assert_eq!(
            scheme(&faceless),
            None,
            "{edge:?}: a bar without its own face"
        );
        assert_eq!(scheme(&frosted), None, "{edge:?}: a blur over the notice");
        // Veils are weighed as they stack: two may take away what one leaves readable, and two
        // never leave readable what one does not.
        let mut told = false;
        for step in 1..20 {
            let share = step as f32 * 0.05;
            let (once, twice) = (scheme(&veiled(1, share)), scheme(&veiled(2, share)));
            assert!(once.is_some() || twice.is_none(), "{edge:?} {share}");
            told |= once.is_some() && twice.is_none();
        }
        assert!(told, "{edge:?}: a second veil is weighed with the first");
        assert!(matches!(legacy, Some(Scheme::Dark | Scheme::Light)));
    }
}

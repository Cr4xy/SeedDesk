#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use seeddesk_ui::appearance::theme::{CornerStyle, Published, Theme, ThemeName};
    use seeddesk_ui::appearance::{self, Accent, Snapshot};
    use seeddesk_ui::ButtonState;
    use serde_json::json;

    use crate::controls::{self, ButtonStyle, CheckBoxStyle, FieldStyle, Look};
    use crate::geom::Rect;
    use crate::test_harness::TestFrame;
    use crate::{choice, number_field, switch, theme};

    struct Restore(Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(self.0.clone());
        }
    }

    const SIZE: (i32, i32) = (120, 40);
    const BUTTON: Rect = Rect::new(10, 6, 100, 28);

    /// One standard button painted under Original, or, with `themed`, under a copy of Original by
    /// another name whose corners are `corners`.
    fn painted_button(
        themed: bool,
        state: ButtonState,
        focused: bool,
        high_contrast: bool,
        corners: CornerStyle,
    ) -> TestFrame {
        adopt(themed, high_contrast, corners);
        TestFrame::paint_text(
            SIZE.0,
            SIZE.1,
            Some(theme::role_background()),
            |canvas, text| {
                controls::button(
                    canvas,
                    text,
                    BUTTON,
                    "Apply",
                    &ButtonStyle::standard(Look::Plain).focused(focused),
                    state,
                );
            },
        )
        .keep()
    }

    fn adopt(themed: bool, high_contrast: bool, corners: CornerStyle) {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.high_contrast = high_contrast;
        if themed {
            let mut skinned = Theme::original();
            skinned.name = "skinned".to_owned();
            skinned.shape.corners = corners;
            snapshot.preferences.theme = ThemeName::new("skinned").expect("a theme's name");
            snapshot.theme = Some(Arc::new(Published {
                accent: Accent::ORIGINAL,
                theme: skinned,
            }));
        }
        appearance::adopt(snapshot);
    }

    #[test]
    fn high_contrast_focus_gains_a_line_inside_the_cut() {
        let _restore = Restore(appearance::current());
        for (themed, corners, thick) in [
            (false, CornerStyle::Round, false),
            (true, CornerStyle::Round, true),
            (true, CornerStyle::Cut, true),
            (true, CornerStyle::Scoop, true),
        ] {
            for contrast in [false, true] {
                let draw =
                    |focused| painted_button(themed, ButtonState::Idle, focused, contrast, corners);
                let idle = draw(false);
                let keyed = draw(true);
                for offset in 0..=2 {
                    let i = offset;
                    for (x, y) in [
                        (BUTTON.x + i, BUTTON.centre_y()),
                        (BUTTON.right() - 1 - i, BUTTON.centre_y()),
                        (BUTTON.centre_x(), BUTTON.y + i),
                        (BUTTON.centre_x(), BUTTON.bottom() - 1 - i),
                    ] {
                        assert_eq!(
                            idle.pixel(x, y) != keyed.pixel(x, y),
                            offset == 0 || (offset == 1 && contrast && thick),
                            "themed={themed} {corners:?} contrast={contrast} at {x}, {y}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_focus_line_passes_dividers_and_lit_arrows_without_a_break() {
        let _restore = Restore(appearance::current());
        for corners in [CornerStyle::Round, CornerStyle::Cut] {
            adopt(true, true, corners);
            let answers = choice::segments(BUTTON, 2);
            let number = number_field::NumberField::whole(42, 0, 100);
            let style = number_field::NumberStyle::standard();
            for focused in [false, true] {
                let width = if focused { 2 } else { 1 };
                let segments = TestFrame::paint(SIZE.0, SIZE.1, None, |canvas| {
                    choice::segmented_with(
                        canvas,
                        BUTTON,
                        &answers,
                        None,
                        |_| ButtonState::Idle,
                        &choice::SegmentedStyle::standard().focused(focused),
                        |_, _, _, _| {},
                    );
                });
                let mut divider = 0;
                let field = TestFrame::paint_text(SIZE.0, SIZE.1, None, |canvas, text| {
                    let layout = number_field::Layout::new(
                        BUTTON,
                        text,
                        &number_field::Format::whole(),
                        &style,
                    );
                    divider = layout.up.x - 1;
                    number_field::paint(
                        canvas,
                        text,
                        &layout,
                        &number,
                        number_field::Look {
                            focused,
                            hovered: Some(number_field::Part::Up),
                            ..number_field::Look::enabled()
                        },
                        &style,
                    );
                });
                for (frame, x) in [(&segments, answers[1].x), (&field, divider)] {
                    for (y, sign) in [(BUTTON.y, 1), (BUTTON.bottom() - 1, -1)] {
                        let edge = frame.pixel(x - 4, y);
                        let face = frame.pixel(x - 4, y + sign * width);
                        assert_ne!(face, edge);
                        for i in 0..width {
                            assert_eq!(frame.pixel(x, y + sign * i), edge);
                            assert_eq!(frame.pixel(x + 4, y + sign * i), edge);
                        }
                        assert_eq!(frame.pixel(x, y + sign * width), face);
                        assert_ne!(frame.pixel(x, y + sign * (width + 1)), face);
                    }
                }
            }
        }
    }

    #[test]
    fn similar_inks_also_change_the_outline_without_high_contrast() {
        let _restore = Restore(appearance::current());
        // The same ink that is distinct on a button is close to the field
        // border. Changing the corner shape must not change that choice.
        for corners in [CornerStyle::Round, CornerStyle::Cut] {
            adopt(true, false, corners);
            let field = FieldStyle::standard();
            assert_eq!(field.look(false, true).edge.unwrap().width, 1.0);
            assert_eq!(field.look(true, false).edge.unwrap().width, 2.0);
            let button = ButtonStyle::standard(Look::Plain).focused(true);
            assert_eq!(button.look().edge.unwrap().width, 1.0);

            let mut small = appearance::current();
            small.preferences.text_size = appearance::TextSize::SMALLEST;
            appearance::adopt(small);
            let radio = choice::RadioStyle::standard();
            assert_eq!(
                (radio.size, radio.ring_width, radio.focused(true).ring_width),
                (12, 1, 2)
            );
            let ring = Rect::new(0, 0, radio.size, radio.size);
            let frame = TestFrame::paint(radio.size, radio.size, None, |canvas| {
                choice::radio_mark(canvas, ring, true, ButtonState::Idle, &radio.focused(true));
            });
            let sample = |y| crate::looks::colour(frame.pixel(6, y)).rgb_channels();
            for mark in [1, 6] {
                assert!(appearance::contrast_ratio(sample(2), sample(mark)) >= 3.0);
            }
            assert_eq!(frame.pixel(6, 6), radio.dot);
        }
    }

    #[test]
    fn contrast_focus_preserves_the_mark_and_explicit_widths() {
        let _restore = Restore(appearance::current());
        let square = Rect::new(4, 4, 20, 20);
        let track = Rect::new(30, 4, 40, 20);
        let ring = Rect::new(80, 4, 16, 16);
        for themed in [false, true] {
            adopt(themed, true, CornerStyle::Round);
            let draw = |focused| {
                TestFrame::paint(102, 28, None, |canvas| {
                    controls::check_box_square(
                        canvas,
                        square,
                        true,
                        ButtonState::Idle,
                        &CheckBoxStyle::standard().focused(focused),
                    );
                    switch::track_alone(
                        canvas,
                        track,
                        true,
                        ButtonState::Idle,
                        &switch::SwitchStyle::standard().focused(focused),
                    );
                    choice::radio_mark(
                        canvas,
                        ring,
                        true,
                        ButtonState::Idle,
                        &choice::RadioStyle::standard().focused(focused),
                    );
                })
            };
            let idle = draw(false);
            let keys = draw(true);
            for (area, line) in [(square, 1), (track, 1), (ring, 2)] {
                let x = area.centre_x();
                let y = area.y + line;
                assert_eq!(keys.pixel(x, y) != idle.pixel(x, y), themed);
                for j in y + 1..area.bottom() - line - 1 {
                    assert_eq!(keys.pixel(x, j), idle.pixel(x, j));
                }
            }
            let width = |style: FieldStyle| style.look(true, false).edge.unwrap().width;
            let field = FieldStyle::standard();
            assert_eq!(width(field), if themed { 2.0 } else { 1.0 });
            assert_eq!(width(field.scaled(3)), 3.0);
            assert_eq!(
                width(FieldStyle {
                    focused_edge: field.edge,
                    ..field
                }),
                1.0
            );
            let button = ButtonStyle::standard(Look::Plain).focused(true).scaled(2);
            assert_eq!(
                button.look().edge.unwrap().width,
                if themed { 4.0 } else { 2.0 }
            );
        }
    }

    /// The canvas's own painter draws a theme's recipes: each state of a shared button as itself,
    /// slopes smoothed, and neither high contrast nor a protected surface showing any of it.
    #[test]
    fn a_menu_panel_recipe_keeps_the_drop_shadow_where_it_asks_for_one() {
        use crate::menu::{self, Anchor, Item, MenuStyle, Row};
        let _restore = Restore(appearance::current());
        const FRAME: (i32, i32) = (200, 120);
        let rows = vec![
            Row::Item(Item::new(1_u8, "Open")),
            Row::Item(Item::new(2, "Close")),
        ];
        let style = MenuStyle::standard();
        let placed = menu::place(
            &rows,
            120,
            Anchor::Point(10, 10),
            Rect::new(0, 0, FRAME.0, FRAME.1),
            &style,
        );
        let painted = |skinned: &dyn Fn(&mut Theme)| {
            let mut theme = Theme::original();
            theme.name = "skinned".to_owned();
            skinned(&mut theme);
            theme.validate().expect("a drawable theme");
            let mut snapshot = Snapshot::default();
            snapshot.preferences.theme = ThemeName::new("skinned").expect("a theme's name");
            snapshot.theme = Some(Arc::new(Published {
                accent: Accent::ORIGINAL,
                theme,
            }));
            appearance::adopt(snapshot);
            TestFrame::paint_text(
                FRAME.0,
                FRAME.1,
                Some(theme::role_background()),
                |canvas, text| menu::paint(canvas, text, &placed, &rows, None, None, &style, 1.0),
            )
            .keep()
        };
        // Just past the panel's right side, where the first shadow layer falls.
        let shade = (
            placed.panel.right(),
            placed.panel.y + placed.panel.height / 2,
        );
        let shaded = |frame: &TestFrame| frame.pixel(shade.0, shade.1);
        let ground = shaded(&painted(&|_| {}));
        let written = |drop_shadow: bool| {
            painted(&|theme| {
                theme.skin_recipes = serde_json::from_value(json!({ "menu_panel": {
                    "drop_shadow": drop_shadow,
                    "ops": [{ "draw": "standard" }],
                }}))
                .expect("recipes");
            })
        };
        assert_ne!(
            shaded(&written(true)),
            ground,
            "a recipe asking for a shadow casts one"
        );
        assert_eq!(
            shaded(&written(false)),
            ground,
            "a recipe casts none unasked"
        );
    }

    #[test]
    fn a_theme_s_recipe_redraws_a_shared_button_in_each_of_its_states() {
        let _restore = Restore(appearance::current());
        let mut recipes = Theme::original();
        recipes.name = "skinned".to_owned();
        recipes.skin_recipes = serde_json::from_value(json!({
            "button": { "ops": [
                { "draw": "standard" },
                { "when": [{ "hovered": true }, { "pressed": true }], "draw": { "repeat": {
                    "rect": { "trim_x": { "corner": 1.0, "least": 1.0 }, "align_y": "end",
                        "y": { "edge": 1.0 }, "height": { "px": 3.0 } },
                    "axis": "x", "cells": { "count": 3 }, "gap": { "px": 1.0 }, "gap_color": "shadow",
                    "ops": [{ "draw": { "box": { "fill": { "solid": { "cycle": [
                        "accent", "secondary", "success"] } } } } }] } } },
                { "when": [{ "pressed": true }], "draw": { "polygon": { "color": "warning", "points": [
                    { "x": { "px": 4.0 }, "y": { "px": 4.0 } },
                    { "x": { "px": 14.0 }, "y": { "share": 0.5 } },
                    { "x": { "px": 4.0 }, "y": { "share": 1.0, "px": -4.0 } }] } } }
            ] }
        }))
        .expect("recipes");
        recipes.validate().expect("a drawable theme");
        let draw = |state, focused, recipes: Option<&Theme>, contrast| {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.high_contrast = contrast;
            if let Some(theme) = recipes {
                snapshot.preferences.theme = ThemeName::new("skinned").expect("a theme's name");
                snapshot.theme = Some(Arc::new(Published {
                    accent: Accent::ORIGINAL,
                    theme: theme.clone(),
                }));
            }
            appearance::adopt(snapshot);
            TestFrame::paint_text(
                SIZE.0,
                SIZE.1,
                Some(theme::role_background()),
                |canvas, text| {
                    let style = ButtonStyle::standard(Look::Plain).focused(focused);
                    controls::button(canvas, text, BUTTON, "", &style, state);
                },
            )
            .keep()
        };
        let mut seen: Vec<TestFrame> = Vec::new();
        for (state, focused, art) in [
            (ButtonState::Idle, false, false),
            (ButtonState::Idle, true, false),
            (ButtonState::Hovered, false, true),
            (ButtonState::Pressed, false, true),
            (ButtonState::Disabled, false, false),
        ] {
            let drawn = draw(state, focused, Some(&recipes), false);
            let plain = draw(state, focused, None, false);
            assert_eq!(drawn != plain, art, "{state:?} focused={focused}");
            assert!(!seen.contains(&drawn), "{state:?} looks like another state");
            seen.push(drawn);
            let _trusted = appearance::TrustedSurface::enter();
            assert_eq!(draw(state, focused, Some(&recipes), false), plain);
        }
        // The triangle's point is solid inside and gone past its tip.
        let held = draw(ButtonState::Pressed, false, Some(&recipes), false);
        let warning = recipes.palette.shell.status.warning.argb();
        assert_eq!(held.pixel(BUTTON.x + 6, BUTTON.centre_y()), warning);
        assert_ne!(held.pixel(BUTTON.x + 16, BUTTON.centre_y()), warning);

        let mut standard = recipes.clone();
        standard.skin_recipes = Default::default();
        for state in [
            ButtonState::Idle,
            ButtonState::Hovered,
            ButtonState::Pressed,
        ] {
            assert_eq!(
                draw(state, true, Some(&recipes), true),
                draw(state, true, Some(&standard), true),
                "{state:?} under high contrast"
            );
        }
    }

    /// A shared control shows the keys by recolouring its outline. A theme whose recipes paint
    /// every control over, or leave its outline out, still shows which one has them.
    #[test]
    fn a_focused_control_keeps_its_outline_under_a_recipe_that_paints_it_over() {
        let _restore = Restore(appearance::current());
        let flood = json!({ "draw": { "box": { "fill": { "solid": { "literal": "#203040" } } } } });
        let face = 0xff20_3040;
        for ops in [json!([flood]), json!([{ "draw": "standard" }, flood])] {
            let mut covering = Theme::original();
            covering.name = "covering".to_owned();
            let recipes = ["button", "check_box", "field", "switch"]
                .map(|kind| (kind.to_owned(), json!({ "ops": ops })));
            covering.skin_recipes =
                serde_json::from_value(recipes.into_iter().collect()).expect("recipes");
            covering.validate().expect("a drawable theme");
            let mut snapshot = Snapshot::default();
            snapshot.preferences.theme = ThemeName::new("covering").expect("a theme's name");
            snapshot.theme = Some(Arc::new(Published {
                accent: Accent::ORIGINAL,
                theme: covering,
            }));
            appearance::adopt(snapshot);

            let ring = theme::field_edge_focused();
            // A switch's round end is smoothed, by a step or two of each channel.
            let near = |drawn: u32, wanted: u32| {
                drawn
                    .to_be_bytes()
                    .iter()
                    .zip(wanted.to_be_bytes())
                    .all(|(drawn, wanted)| drawn.abs_diff(wanted) <= 3)
            };
            type Control = fn(&mut crate::canvas::Canvas, &crate::text::Text, bool);
            let controls: [(&str, Control); 6] = [
                ("button", |canvas, text, focused| {
                    let style = ButtonStyle::standard(Look::Plain).focused(focused);
                    controls::button(canvas, text, BUTTON, "", &style, ButtonState::Idle);
                }),
                ("check box", |canvas, _, focused| {
                    let style = CheckBoxStyle::standard().focused(focused);
                    controls::check_box_square(canvas, BUTTON, true, ButtonState::Idle, &style);
                }),
                ("switch", |canvas, _, focused| {
                    let style = switch::SwitchStyle::standard().focused(focused);
                    switch::track_alone(canvas, BUTTON, true, ButtonState::Idle, &style);
                }),
                ("field", |canvas, _, focused| {
                    controls::field_frame(
                        canvas,
                        BUTTON,
                        &FieldStyle::standard(),
                        focused,
                        false,
                        1.0,
                    );
                }),
                ("segments", |canvas, text, focused| {
                    let style = choice::SegmentedStyle::standard().focused(focused);
                    choice::segmented(
                        canvas,
                        text,
                        BUTTON,
                        &["", ""],
                        None,
                        |_| ButtonState::Idle,
                        &style,
                    );
                }),
                ("chip", |canvas, text, focused| {
                    let chip = crate::chip::Chip {
                        label: "",
                        selected: false,
                        removable: false,
                    };
                    let style = crate::chip::ChipStyle::standard().focused(focused);
                    let idle = ButtonState::Idle;
                    crate::chip::chip(canvas, text, BUTTON, &chip, idle, idle, &style);
                }),
            ];
            for (what, control) in controls {
                let draw = |focused| {
                    TestFrame::paint_text(SIZE.0, SIZE.1, None, |canvas, text| {
                        control(canvas, text, focused);
                    })
                    .keep()
                };
                let (keyed, idle) = (draw(true), draw(false));
                for (x, y) in [
                    (BUTTON.centre_x() + 9, BUTTON.y),
                    (BUTTON.centre_x() + 9, BUTTON.bottom() - 1),
                    (BUTTON.x, BUTTON.centre_y()),
                    (BUTTON.right() - 1, BUTTON.centre_y()),
                ] {
                    assert!(near(keyed.pixel(x, y), ring), "{what} at {x}, {y}");
                    assert_eq!(idle.pixel(x, y), face, "{what} at {x}, {y}");
                }
            }
        }
    }
}

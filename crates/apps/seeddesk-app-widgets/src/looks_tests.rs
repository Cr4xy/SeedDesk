#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use seeddesk_ui::appearance::theme::{CornerStyle, Published, Skins, Theme, ThemeName};
    use seeddesk_ui::appearance::{self, Accent, Snapshot};
    use seeddesk_ui::ButtonState;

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

    /// One standard button painted under Original, or under Original with
    /// its `skins` map naming `variant` for buttons.
    fn button_under(variant: Option<&str>, state: ButtonState) -> TestFrame {
        painted_button(variant, state, false, false, CornerStyle::Round)
    }

    fn painted_button(
        variant: Option<&str>,
        state: ButtonState,
        focused: bool,
        high_contrast: bool,
        corners: CornerStyle,
    ) -> TestFrame {
        adopt(variant, high_contrast, corners);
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

    fn adopt(variant: Option<&str>, high_contrast: bool, corners: CornerStyle) {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.high_contrast = high_contrast;
        if let Some(variant) = variant {
            let mut skinned = Theme::original();
            skinned.name = "skinned".to_owned();
            skinned.shape.corners = corners;
            skinned.skins = Skins::standard().with("button", variant);
            snapshot.preferences.theme = ThemeName::new("skinned").expect("a theme's name");
            snapshot.theme = Some(Arc::new(Published {
                accent: Accent::ORIGINAL,
                theme: skinned,
            }));
        }
        appearance::adopt(snapshot);
    }

    #[test]
    fn a_theme_naming_a_button_variant_redraws_every_shared_button_in_it() {
        let _restore = Restore(appearance::current());
        let original = button_under(None, ButtonState::Idle);
        assert_eq!(button_under(Some("standard"), ButtonState::Idle), original);
        assert_eq!(button_under(Some("hologram"), ButtonState::Idle), original);
        let bevelled = button_under(Some("bevelled"), ButtonState::Idle);
        assert_ne!(bevelled, original);
        let corner = (BUTTON.x, BUTTON.y);
        assert_ne!(
            original.pixel(corner.0, corner.1),
            bevelled.pixel(corner.0, corner.1),
            "the standard button's corner is rounded off, the bevelled one's is not"
        );
        assert_eq!(
            bevelled.pixel(BUTTON.x, BUTTON.centre_y()),
            theme::role_bevel_light()
        );
        assert_eq!(
            bevelled.pixel(BUTTON.right() - 1, BUTTON.centre_y()),
            theme::role_bevel_shadow()
        );
        let focused = painted_button(
            Some("bevelled"),
            ButtonState::Idle,
            true,
            false,
            CornerStyle::Round,
        );
        let line = theme::bevel().thickness + 1;
        for (x, y) in [
            (BUTTON.x + line, BUTTON.centre_y()),
            (BUTTON.right() - 1 - line, BUTTON.centre_y()),
            (BUTTON.centre_x(), BUTTON.y + line),
            (BUTTON.centre_x(), BUTTON.bottom() - 1 - line),
        ] {
            assert_eq!(bevelled.pixel(x, y), theme::role_button_edge());
            assert_eq!(focused.pixel(x, y), theme::field_edge_focused());
            assert_ne!(focused.pixel(x, y), bevelled.pixel(x, y));
        }
        let held = button_under(Some("bevelled"), ButtonState::Pressed);
        assert_eq!(
            held.pixel(BUTTON.x, BUTTON.centre_y()),
            theme::role_bevel_shadow()
        );
        assert_eq!(
            held.pixel(BUTTON.right() - 1, BUTTON.centre_y()),
            theme::role_bevel_light()
        );
    }

    #[test]
    fn high_contrast_focus_gains_a_line_inside_the_cut_or_bevel() {
        let _restore = Restore(appearance::current());
        for (variant, corners, thick) in [
            (None, CornerStyle::Round, false),
            (Some("standard"), CornerStyle::Round, true),
            (Some("standard"), CornerStyle::Cut, true),
            (Some("standard"), CornerStyle::Scoop, true),
            (Some("bevelled"), CornerStyle::Round, true),
        ] {
            for contrast in [false, true] {
                let draw = |focused| {
                    painted_button(variant, ButtonState::Idle, focused, contrast, corners)
                };
                let idle = draw(false);
                let keyed = draw(true);
                let inset = if variant == Some("bevelled") {
                    theme::bevel().thickness + 1
                } else {
                    0
                };
                for offset in 0..=2 {
                    let i = inset + offset;
                    for (x, y) in [
                        (BUTTON.x + i, BUTTON.centre_y()),
                        (BUTTON.right() - 1 - i, BUTTON.centre_y()),
                        (BUTTON.centre_x(), BUTTON.y + i),
                        (BUTTON.centre_x(), BUTTON.bottom() - 1 - i),
                    ] {
                        assert_eq!(
                            idle.pixel(x, y) != keyed.pixel(x, y),
                            offset == 0 || (offset == 1 && contrast && thick),
                            "{variant:?} {corners:?} contrast={contrast} at {x}, {y}"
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
            adopt(Some("standard"), true, corners);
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
    fn bevelled_dividers_stop_inside_the_outline_on_both_axes() {
        let _restore = Restore(appearance::current());
        for contrast in [false, true] {
            adopt(Some("bevelled"), contrast, CornerStyle::Cut);
            let answers = choice::segment_grid(BUTTON, 4, 2);
            let style = choice::SegmentedStyle::standard().focused(true);
            let frame = TestFrame::paint(SIZE.0, SIZE.1, None, |canvas| {
                choice::segmented_with(
                    canvas,
                    BUTTON,
                    &answers,
                    None,
                    |_| ButtonState::Idle,
                    &style,
                    |_, _, _, _| {},
                );
            });
            let inset = theme::bevel().thickness + 1;
            for (x, y, dx, dy) in [
                (answers[1].x, BUTTON.y, 0, 1),
                (answers[1].x, BUTTON.bottom() - 1, 0, -1),
                (BUTTON.x, answers[2].y, 1, 0),
                (BUTTON.right() - 1, answers[2].y, -1, 0),
            ] {
                let sample = |offset: i32| frame.pixel(x + dx * offset, y + dy * offset);
                let ink = frame.pixel(x + dy * 4 + dx * inset, y + dx * 4 + dy * inset);
                assert_ne!(ink, sample(inset - 1));
                for i in 0..style.edge_width {
                    assert_eq!(sample(inset + i), ink);
                }
                assert_ne!(sample(inset + style.edge_width), ink);
            }
        }
    }

    #[test]
    fn similar_inks_also_change_the_outline_without_high_contrast() {
        let _restore = Restore(appearance::current());
        // The same ink that is distinct on a button is close to the field
        // border. Changing the corner shape must not change that choice.
        for corners in [CornerStyle::Round, CornerStyle::Cut] {
            adopt(Some("standard"), false, corners);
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
        for variant in [None, Some("standard")] {
            adopt(variant, true, CornerStyle::Round);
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
                assert_eq!(keys.pixel(x, y) != idle.pixel(x, y), variant.is_some());
                for j in y + 1..area.bottom() - line - 1 {
                    assert_eq!(keys.pixel(x, j), idle.pixel(x, j));
                }
            }
            let width = |style: FieldStyle| style.look(true, false).edge.unwrap().width;
            let field = FieldStyle::standard();
            assert_eq!(width(field), if variant.is_some() { 2.0 } else { 1.0 });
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
                if variant.is_some() { 4.0 } else { 2.0 }
            );
        }
    }
}

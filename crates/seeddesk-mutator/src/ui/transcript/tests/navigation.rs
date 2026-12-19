use super::super::*;
use crate::tests_prelude::*;

#[test]
fn a_resting_end_control_is_one_fifth_visible_over_whatever_it_covers() {
    for under in [
        window_background_color(),
        themed(|palette| palette.transcript.answer_bubble),
        themed(|palette| palette.transcript.user_bubble),
    ] {
        let drawn = drawn_transcript_jump(TranscriptEnd::Top, false, under);
        let middle = transcript_jump_width() as usize / 2;
        // Row two is the control's own fill: past the outline along its top
        // edge, and well above the label written across its middle.
        let (fill, edge) = (drawn[2][middle], drawn[0][middle]);
        let expected_fill = mixed(
            under,
            transcript_jump_color(),
            u16::from(TRANSCRIPT_JUMP_RESTING_OPACITY),
        );
        let expected_edge = mixed(
            under,
            transcript_jump_edge_color(),
            u16::from(TRANSCRIPT_JUMP_RESTING_OPACITY),
        );
        assert_eq!(fill, (expected_fill.0, expected_fill.1, expected_fill.2));
        assert_eq!(edge, (expected_edge.0, expected_edge.1, expected_edge.2));
        assert_eq!(
            drawn[0][0],
            (under.0, under.1, under.2),
            "its corners are rounded away, whatever it stands on"
        );
    }
}

#[test]
fn an_end_control_lights_up_under_the_pointer_and_says_which_end_it_leads_to() {
    let middle = transcript_jump_width() as usize / 2;
    let resting = drawn_transcript_jump(TranscriptEnd::Bottom, false, window_background_color());
    let lit = drawn_transcript_jump(TranscriptEnd::Bottom, true, window_background_color());
    assert_eq!(
        lit[2][middle],
        (
            transcript_jump_hover_color().0,
            transcript_jump_hover_color().1,
            transcript_jump_hover_color().2,
        ),
        "the control under the pointer is fully opaque"
    );
    assert_ne!(lit, resting, "hovering must restore the whole control");
    assert_ne!(
        drawn_transcript_jump(TranscriptEnd::Top, false, window_background_color()),
        resting,
        "and each control must be legible as the end it leads to, not just as a button"
    );
}

#[test]
fn each_end_control_is_wide_enough_for_the_end_it_names() {
    let font = test_font();
    let room = (transcript_jump_width() - TRANSCRIPT_JUMP_TEXT_INSET * 2) as f32;
    for end in TranscriptEnd::ALL {
        let label = end.label();
        assert!(
            text_width(&font, label, transcript_jump_text_size()) <= room,
            "\"{label}\" must fit its pill rather than be cut short in it"
        );
        assert_eq!(
            fit_text_prefix(
                &font,
                label,
                transcript_jump_width() - TRANSCRIPT_JUMP_TEXT_INSET * 2,
                transcript_jump_text_size(),
            ),
            label
        );
    }
}

#[test]
fn the_counter_names_the_match_and_the_total_it_is_one_of() {
    let mut find = TranscriptFind::new();
    assert_eq!(find_counter_label(&find), "");
    find.query.insert_str("menu");
    assert_eq!(
        find_counter_label(&find),
        "No matches",
        "a query the conversation does not hold is the one thing the bar has to say"
    );
    find.matches = vec![found(0, 0, 4), found(2, 0, 4)];
    assert_eq!(find_counter_label(&find), "1 of 2");
    find.cursor = Some(at(1, 0));
    assert_eq!(find_counter_label(&find), "2 of 2");
    find.truncated = true;
    assert_eq!(
        find_counter_label(&find),
        "2 of 2+",
        "a search that stopped counting never claims the total it did not reach"
    );
}

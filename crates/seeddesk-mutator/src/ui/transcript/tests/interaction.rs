use super::super::*;
use crate::tests_prelude::*;

#[test]
fn the_exact_first_user_bubble_reserves_room_for_its_template_control() {
    let font = test_font();
    let agent = ChatAgent::chosen(AgentModel::ClaudeOpus);
    let mut chat = Chat::new(agent);
    chat.push_user_message("Measure the test suite.");
    chat.push_user_message("Now compare the slowest layers.");
    let sidebar = 300;
    let width = 1_200;
    let layout = layout_transcript(&font, &chat, sidebar, width, 800, 72, false, None, 1, 1.0);

    assert_eq!(layout.blocks.len(), 2);
    assert!(layout.blocks[0].offers_template);
    assert!(!layout.blocks[1].offers_template);
    let bubble_y = 120;
    let first = &layout.blocks[0];
    let area = save_template_button_area(sidebar, width, first, bubble_y);
    let bubble_x = bubble_left(sidebar, width, first);
    assert!(area.x >= bubble_x);
    assert!(area.x + area.width <= bubble_x + first.bubble_width);
    assert!(area.y >= bubble_y);
    assert!(area.y + area.height <= bubble_y + first.bubble_height);

    let mut queued = Chat::new(agent);
    queued.queued.push(QueuedMessage {
        item: "queued-1".to_owned(),
        text: "Measure the queued suite.".to_owned(),
    });
    let queued = layout_transcript(&font, &queued, sidebar, width, 800, 72, false, None, 1, 1.0);
    assert!(queued.blocks[0].offers_template);
    assert_eq!(queued.blocks[0].standing, MessageStanding::Queued);
    let delete = queued_delete_button_area(sidebar, width, &queued.blocks[0], 120);
    let bubble_x = bubble_left(sidebar, width, &queued.blocks[0]);
    assert!(delete.x >= bubble_x);
    assert!(delete.x + delete.width <= bubble_x + queued.blocks[0].bubble_width);
    assert!(delete.y + delete.height <= 120 + queued.blocks[0].bubble_height);
    assert!(
        delete.y + delete.height
            <= save_template_button_area(sidebar, width, &queued.blocks[0], 120).y,
        "Delete stands above Save as template when both are offered"
    );

    let mut prepared = Chat::new(agent);
    prepared.push_instruction_message("Prepare this chat without spending its opening.");
    prepared.prepared = vec!["Measure the prepared suite.".to_owned()];
    let prepared = layout_transcript(
        &font, &prepared, sidebar, width, 800, 72, false, None, 1, 1.0,
    );
    assert!(!prepared.blocks[0].offers_template);
    assert!(prepared.blocks[1].offers_template);
    assert_eq!(prepared.blocks[1].standing, MessageStanding::Prepared);
}

#[test]
fn the_empty_chat_template_control_never_returns_partial_geometry() {
    let area = empty_chat_template_area(300, 1_200, 100, 600)
        .expect("a normal conversation has room for the control");
    assert_eq!(area.width, empty_chat_template_button_width());
    assert_eq!(area.height, empty_chat_template_button_height());
    assert_eq!(empty_chat_template_area(300, 480, 100, 600), None);
    assert_eq!(empty_chat_template_area(300, 1_200, 100, 150), None);
}

#[test]
fn a_block_with_no_room_for_a_control_stands_none() {
    let narrow = Area {
        x: 40,
        y: 100,
        width: code_copy_width() + CODE_COPY_INSET * 2 - 1,
        height: 200,
    };
    assert_eq!(
        code_copy_area(narrow),
        None,
        "a control wider than the block it belongs to would cover the whole of it"
    );
    let one_line = Area {
        x: 40,
        y: 100,
        width: 400,
        height: message_line_height(),
    };
    let area = code_copy_area(one_line).expect("one line of code is still a block to copy");
    assert!(
        area.y >= one_line.y && area.y + area.height <= one_line.y + one_line.height,
        "and its control stays inside the one row it has"
    );
    assert_eq!(
        code_copy_area(Area {
            height: code_copy_height() - 1,
            ..one_line
        }),
        None,
        "a block scrolled down to less than the control is left alone"
    );
}

#[test]
fn transcript_clicks_land_on_the_lines_the_reader_sees() {
    let ten = |_: &[MessageInlay], _: char, _: f32| 10.0;
    let drawn = [plain_line("abc"), plain_line("defg"), plain_line("hi")];
    let lines = [
        PlacedLine {
            index: 3,
            line: &drawn[0],
            inlays: &[],
            left: 100,
            top: 40,
        },
        PlacedLine {
            index: 4,
            line: &drawn[1],
            inlays: &[],
            left: 100,
            top: 62,
        },
        PlacedLine {
            index: 7,
            line: &drawn[2],
            inlays: &[],
            left: 320,
            top: 130,
        },
    ];
    // Above every line the drag selects from the very start, and below
    // every line out to the very end.
    assert_eq!(
        transcript_position_at(&lines, 500.0, 10, ten),
        Some(TextPosition { line: 3, byte: 0 })
    );
    assert_eq!(
        transcript_position_at(&lines, 0.0, 152, ten),
        Some(TextPosition { line: 7, byte: 2 })
    );
    assert_eq!(
        transcript_position_at(&lines, 116.0, 70, ten),
        Some(TextPosition { line: 4, byte: 2 })
    );
    // A row between two lines — a gap or a label — belongs to the line
    // above it.
    assert_eq!(
        transcript_position_at(&lines, 60.0, 100, ten),
        Some(TextPosition { line: 4, byte: 0 })
    );
    assert_eq!(transcript_position_at(&[], 0.0, 0, ten), None);
}

#[test]
fn only_the_visible_glyphs_of_a_source_link_follow_it() {
    let mut drawn = plain_line("line 8520");
    let link = markdown::Link {
        kind: markdown::LinkKind::Source,
        destination: "/tmp/source.rs:8520".into(),
    };
    drawn.runs[0].link = Some(link.clone());
    let lines = [PlacedLine {
        index: 3,
        line: &drawn,
        inlays: &[],
        left: 100,
        top: 40,
    }];
    let ten = |_: &[MessageInlay], text: &str, _: f32| text.chars().count() as f32 * 10.0;
    assert_eq!(placed_link_at(&lines, 115.0, 45, ten), Some(&link));
    assert_eq!(
        placed_link_at(&lines, 99.0, 45, ten),
        None,
        "empty room left of the label does not follow it"
    );
    assert_eq!(
        placed_link_at(&lines, 200.0, 45, ten),
        None,
        "the live area ends at the label's last glyph"
    );
    assert_eq!(
        placed_link_at(&lines, 115.0, 39, ten),
        None,
        "a speaker label above the source link does not follow it"
    );
}

#[test]
fn clipboard_projection_is_preflighted_before_selected_text_is_allocated() {
    let mut selection = LineSelection::begin(TextPosition { line: 0, byte: 1 });
    selection.drag_to(TextPosition { line: 1, byte: 4 });
    let lines = ["äbc", "defghi"];
    assert_eq!(
        try_selected_lines_text(selection, lines.iter().copied(), 32).unwrap(),
        "äbc\ndefg"
    );
    assert!(try_selected_lines_text(selection, lines.iter().copied(), 4).is_err());

    let mark = next_picture_mark(&[]).unwrap();
    let pictures = vec![picture(mark, "/bounded/path.png", 40, 20)];
    let source = format!("a{mark}b");
    assert_eq!(
        try_resolve_pictures_bounded(&source, &pictures, 64).unwrap(),
        "a/bounded/path.pngb"
    );
    assert!(try_resolve_pictures_bounded(&source, &pictures, 4).is_err());
}

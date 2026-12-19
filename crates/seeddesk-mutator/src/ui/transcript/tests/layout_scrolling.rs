use super::super::*;
use crate::tests_prelude::*;

#[test]
fn the_thinking_bubble_takes_the_bottom_of_the_band_behind_the_last_message() {
    let (_, band_bottom) = band();
    let message = ChatMessage {
        speaker: Speaker::Agent,
        text: "thinking about it".to_owned(),
        item_id: None,
        model: None,
        at_unix_ms: None,
    };
    let answered = layout_with_message(&message, 78, false);
    let working = layout_with_message(&message, 78, true);
    assert_eq!(
        working.flow_heights(),
        vec![78, thinking_block_height()],
        "the indicator is placed as a block of its own behind the messages"
    );
    assert_eq!(
        working.total_height,
        answered.total_height + thinking_block_height(),
        "the conversation is as much longer as the indicator is tall"
    );
    assert_eq!(
        visible_blocks(
            working.flow_heights(),
            working.band_top,
            working.band_bottom,
            working.offset_from_end(TranscriptScroll::Newest),
        ),
        vec![
            (0, band_bottom - thinking_block_height() - 78),
            (1, band_bottom - thinking_block_height()),
        ],
        "the indicator rests on the bottom of the band and lifts the message above it"
    );
}

#[test]
fn a_message_taller_than_the_conversation_is_clipped_rather_than_dropped() {
    let (content_top, chat_bottom) = band();
    let tall = chat_bottom - content_top + 200;

    assert_eq!(
        visible_blocks(&[tall], content_top, chat_bottom, 0),
        vec![(0, chat_bottom - tall)],
        "an answer longer than the conversation fits must keep its end on screen"
    );
}

#[test]
fn a_growing_answer_never_empties_the_conversation() {
    let (content_top, chat_bottom) = band();
    let question = 100;
    for answer in 1..(chat_bottom - content_top) * 3 {
        let visible = visible_blocks(&[question, answer], content_top, chat_bottom, 0);
        let (index, top) = *visible
            .last()
            .expect("a streaming answer is always on screen");
        assert_eq!(index, 1, "the newest message must be the one on screen");
        assert_eq!(
            top + answer,
            chat_bottom,
            "the conversation stays anchored to the bottom of its band"
        );
    }
}

#[test]
fn messages_that_scrolled_past_the_top_are_left_out() {
    let (content_top, chat_bottom) = band();
    let height = (chat_bottom - content_top) / 2 - 1;
    assert!(height * 3 > chat_bottom - content_top && height * 2 < chat_bottom - content_top);

    assert_eq!(
        visible_blocks(&[height; 4], content_top, chat_bottom, 0),
        vec![
            (1, chat_bottom - height * 3),
            (2, chat_bottom - height * 2),
            (3, chat_bottom - height),
        ],
        "only the blocks that reach into the band are drawn"
    );
}

#[test]
fn scrolling_back_reveals_the_earlier_messages_and_hides_the_newest_ones() {
    let (content_top, chat_bottom) = band();
    let height = (chat_bottom - content_top) / 2 - 1;
    let heights = [height; 4];
    let layout = layout_from(&heights);
    let offset_from_end = layout.offset_from_end(TranscriptEnd::Top.scroll());

    assert_eq!(
        offset_from_end,
        layout.maximum_scroll(),
        "the top of the transcript is a whole overflow away from its end"
    );
    assert_eq!(
        visible_blocks(&heights, content_top, chat_bottom, offset_from_end),
        vec![
            (0, content_top),
            (1, content_top + height),
            (2, content_top + height * 2),
        ],
        "the first message must reach the top of the band and the last must leave it"
    );
}

#[test]
fn a_message_scrolled_below_the_band_is_clipped_out_of_the_message_field() {
    let (content_top, chat_bottom) = band();
    let height = 200;
    let heights = [height; 4];
    let layout = layout_from(&heights);

    for (index, top) in visible_blocks(
        &heights,
        content_top,
        chat_bottom,
        layout.offset_from_end(TranscriptEnd::Top.scroll()),
    ) {
        assert!(
            top < chat_bottom && top + heights[index] > content_top,
            "block {index} at {top} is drawn wholly outside the band"
        );
    }
}

#[test]
fn a_held_position_stays_on_the_same_text_while_the_answer_grows() {
    let (content_top, chat_bottom) = band();
    let question = 300;
    let held = layout_from(&[question, 400]).scrolled(TranscriptScroll::Newest, -100);
    assert_ne!(held, TranscriptScroll::Newest);

    let mut tops = Vec::new();
    for answer in [400, 900, 4000] {
        let heights = [question, answer];
        let layout = layout_from(&heights);
        let visible = visible_blocks(
            &heights,
            content_top,
            chat_bottom,
            layout.offset_from_end(held),
        );
        tops.push(
            visible
                .first()
                .copied()
                .expect("the held position keeps the question on screen"),
        );
    }
    assert!(
        tops.windows(2).all(|pair| pair[0] == pair[1]),
        "streamed text must not drag the message being read out of the band: {tops:?}"
    );
}

#[test]
fn a_held_position_stays_on_the_same_text_while_the_oldest_messages_are_dropped() {
    let (content_top, chat_bottom) = band();
    let heights = [300, 400, 500, 600, 700];
    let whole = layout_from(&heights);
    let held = whole.held_at(300 + 400 + 120);
    assert_eq!(
        held,
        TranscriptScroll::Held {
            message: 2,
            pixels: 120
        },
        "a position is held as a message of the conversation and a place in it"
    );

    // Reading the rest of a long log drops the oldest retained messages
    // under the reader, exactly as the bounded rendering window does while
    // a chat that was just opened is still loading.
    let trimmed = layout_from_base(2, &heights[2..]);
    assert_eq!(
        trimmed.offset_from_top(held),
        120,
        "the anchored message must keep the reader the same distance into it"
    );

    let placed = |layout: &TranscriptLayout, heights: &[i32], block: usize| {
        visible_blocks(
            heights,
            content_top,
            chat_bottom,
            layout.offset_from_end(held),
        )
        .into_iter()
        .find(|(index, _)| *index == block)
        .expect("the anchored message stays on screen")
        .1
    };
    assert_eq!(
        placed(&whole, &heights, 2),
        placed(&trimmed, &heights[2..], 0),
        "a trim must leave the message being read exactly where it stood"
    );
}

#[test]
fn a_compact_diagnostic_at_140_pixels_handles_reversed_bubble_width_bounds() {
    let previous = seeddesk_ui::appearance::current();
    let mut appearance = previous.clone();
    appearance.preferences.text_size = seeddesk_ui::appearance::TextSize::LARGEST;
    seeddesk_ui::appearance::adopt(appearance);
    assert!(
        open_message_button_width() + bubble_text_inset() * 2 > 180,
        "the old clamp's minimum must exceed its 180-pixel maximum"
    );
    let font = test_font();
    let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
    chat.messages.push(ChatMessage {
        speaker: Speaker::Instruction,
        text: format!("Trusted shared diagnostic\n\n{}", "YWJj".repeat(500)),
        item_id: Some(crate::diagnostic_continuation_item(
            "8e2d6f81-92a3-4b4c-8d5e-6f708192a3b7",
        )),
        model: None,
        at_unix_ms: None,
    });
    let layout = layout_transcript(&font, &chat, 0, 140, 800, 72, false, None, 1, 1.0);
    let block = &layout.blocks[0];
    assert!(block.shortened);
    assert!(block.bubble_width >= open_message_button_width() + bubble_text_inset() * 2);
    assert_eq!(block.message.text, chat.messages[0].text);
    seeddesk_ui::appearance::adopt(previous);
}

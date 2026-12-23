use super::{layout::build::*, layout::model::*, style::*, support::*};

pub(crate) fn save_template_button_area(
    sidebar: i32,
    width: i32,
    block: &MessageBlock,
    bubble_y: i32,
) -> Area {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let button_width = save_template_button_width();
    let button_height = theme.metric(spacing.save_template_button_height);
    let x = bubble_left(sidebar, width, block);
    Area {
        x: x + block.bubble_width - bubble_text_inset() - button_width,
        y: bubble_y + block.bubble_height - button_height - 7,
        width: button_width,
        height: button_height,
    }
}

/// Hit area for the expand control under a folded long message; when stacked with the first-message
/// template, queued-message or prepared-message footer, this sits directly under the text and those stay last.
pub(crate) fn open_message_button_area(
    sidebar: i32,
    width: i32,
    block: &MessageBlock,
    bubble_y: i32,
) -> Area {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let button_width = open_message_button_width();
    let button_height = theme.metric(spacing.open_message_button_height);
    let x = bubble_left(sidebar, width, block);
    let later_footer = queued_later_footer(block, &theme);
    Area {
        x: x + block.bubble_width - bubble_text_inset() - button_width,
        y: bubble_y + block.bubble_height - later_footer - button_height - 7,
        width: button_width,
        height: button_height,
    }
}

/// The control that takes back a message the chat is still holding. It sits
/// above the reusable-topic footer when both are offered.
pub(crate) fn queued_delete_button_area(
    sidebar: i32,
    width: i32,
    block: &MessageBlock,
    bubble_y: i32,
) -> Area {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let button_width = theme.metric(spacing.delete_queued_button_width);
    let button_height = theme.metric(spacing.delete_queued_button_height);
    let x = bubble_left(sidebar, width, block);
    let later_footer = if block.offers_template {
        theme.metric(spacing.save_template_footer_height)
    } else {
        0
    };
    Area {
        x: x + block.bubble_width - bubble_text_inset() - button_width,
        y: bubble_y + block.bubble_height - later_footer - button_height - 7,
        width: button_width,
        height: button_height,
    }
}

/// The controls a prepared message carries until its opening is sent: Edit,
/// then Delete, where a held message has its own Delete.
pub(crate) fn prepared_message_button_areas(
    sidebar: i32,
    width: i32,
    block: &MessageBlock,
    bubble_y: i32,
) -> [Area; 2] {
    let delete = queued_delete_button_area(sidebar, width, block, bubble_y);
    let edit = Area {
        x: delete.x - PREPARED_MESSAGE_BUTTON_GAP - delete.width,
        ..delete
    };
    [edit, delete]
}

fn queued_later_footer(block: &MessageBlock, theme: &crate::MutatorTheme) -> i32 {
    let spacing = &theme.spacing().transcript;
    let mut later: i32 = 0;
    if block.offers_template {
        later = later.saturating_add(theme.metric(spacing.save_template_footer_height));
    }
    if matches!(
        block.standing,
        MessageStanding::Queued | MessageStanding::Prepared
    ) && !transcript_in_pane()
    {
        later = later.saturating_add(theme.metric(spacing.delete_queued_footer_height));
    }
    later
}

/// The centered control offered above an empty chat's draft. `None` keeps it
/// out of a window too short to give it a complete clickable row.
pub(crate) fn empty_chat_template_area(
    sidebar: i32,
    width: i32,
    band_top: i32,
    band_bottom: i32,
) -> Option<Area> {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let button_width = empty_chat_template_button_width();
    let button_height = theme.metric(spacing.empty_chat_template_button_height);
    let room = width.saturating_sub(sidebar);
    let height = band_bottom.saturating_sub(band_top);
    if room < button_width + 24 || height < button_height + 24 {
        return None;
    }
    Some(Area {
        x: sidebar + (room - button_width) / 2,
        y: band_top + (height - button_height) / 2,
        width: button_width,
        height: button_height,
    })
}

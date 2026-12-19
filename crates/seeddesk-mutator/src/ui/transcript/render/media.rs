use super::super::{style::*, support::*};

/// Draws a framed draft picture (framed to separate from the dark field), widget badge, or
/// linked-chat badge.
/// The field passes no clip bounds, so each item receives the full window.
pub(crate) fn draw_picture(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    y: i32,
    picture: &DraftPicture,
    (display_width, display_height): (i32, i32),
) {
    if let Some(selection) = &picture.widget {
        draw_widget_badge(
            canvas,
            font,
            x,
            y,
            display_width,
            display_height,
            &crate::widget_pointer_label(&selection.inspection.nodes[selection.selected].label),
            i32::MIN,
            i32::MAX,
        );
    } else if let Some(entry) = &picture.wishlist {
        draw_wishlist_badge(
            canvas,
            font,
            x,
            y,
            display_width,
            display_height,
            &entry.title,
            i32::MIN,
            i32::MAX,
        );
    } else if let Some(chat) = &picture.chat {
        draw_chat_badge(
            canvas,
            font,
            x,
            y,
            display_width,
            display_height,
            &chat.title,
            i32::MIN,
            i32::MAX,
        );
    } else if picture.video {
        draw_video_thumbnail(
            canvas,
            x,
            y,
            display_width,
            display_height,
            &picture.image,
            i32::MIN,
            i32::MAX,
        );
    } else {
        draw_picture_thumbnail(
            canvas,
            x,
            y,
            display_width,
            display_height,
            &picture.image,
            i32::MIN,
            i32::MAX,
        );
    }
}

/// The compact badge a dropped chat is drawn as. Two interlocking rounded
/// frames distinguish a durable chat link from the crosshair of Point at…
/// without relying on a font glyph that may be absent on a new installation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_chat_badge(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    title: &str,
    clip_top: i32,
    clip_bottom: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let fill = theme.color(palette.chat_badge_fill);
    let accent = theme.color(palette.chat_badge_accent);
    let mark_radius = theme.shape().transcript.chat_badge_mark;
    let text_size = theme.text(theme.typography().transcript.badge);
    let label_baseline = theme.metric(theme.spacing().transcript.widget_badge_label_baseline);
    rounded_rect_clipped(
        canvas,
        x,
        y,
        width,
        height,
        height / 2,
        fill,
        clip_top,
        clip_bottom,
    );
    let icon_left = x + WIDGET_BADGE_PADDING;
    let center_y = y + height / 2;
    for (offset_x, offset_y) in [(0, -4), (4, 0)] {
        rounded_rect_clipped(
            canvas,
            icon_left + offset_x,
            center_y + offset_y,
            7,
            6,
            mark_radius,
            accent,
            clip_top,
            clip_bottom,
        );
        rounded_rect_clipped(
            canvas,
            icon_left + offset_x + 2,
            center_y + offset_y + 2,
            3,
            2,
            mark_radius - 2,
            fill,
            clip_top,
            clip_bottom,
        );
    }
    let label = fit_text_prefix(
        font,
        title,
        width - CHAT_BADGE_LABEL_LEFT - WIDGET_BADGE_PADDING,
        text_size,
    );
    draw_text_clipped(
        canvas,
        font,
        x + CHAT_BADGE_LABEL_LEFT,
        center_y + label_baseline,
        &label,
        text_size,
        theme.color(palette.chat_badge_text),
        clip_top,
        clip_bottom,
    );
}

/// The compact badge a pasted harness-wishlist entry is drawn as: a short
/// list of lines, which says a standing request rather than the interlocking
/// frames of a conversation or the crosshair of Point at…
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_wishlist_badge(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    title: &str,
    clip_top: i32,
    clip_bottom: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let accent = theme.color(palette.wishlist_badge_accent);
    let mark_radius = theme.shape().transcript.wishlist_badge_mark;
    let text_size = theme.text(theme.typography().transcript.badge);
    let label_baseline = theme.metric(theme.spacing().transcript.widget_badge_label_baseline);
    rounded_rect_clipped(
        canvas,
        x,
        y,
        width,
        height,
        height / 2,
        theme.color(palette.wishlist_badge_fill),
        clip_top,
        clip_bottom,
    );
    let icon_left = x + WIDGET_BADGE_PADDING;
    let center_y = y + height / 2;
    for (row, bar) in [(-5, 10), (-1, 10), (3, 6)] {
        rounded_rect_clipped(
            canvas,
            icon_left,
            center_y + row,
            bar,
            2,
            mark_radius,
            accent,
            clip_top,
            clip_bottom,
        );
    }
    let label = fit_text_prefix(
        font,
        title,
        width - CHAT_BADGE_LABEL_LEFT - WIDGET_BADGE_PADDING,
        text_size,
    );
    draw_text_clipped(
        canvas,
        font,
        x + CHAT_BADGE_LABEL_LEFT,
        center_y + label_baseline,
        &label,
        text_size,
        theme.color(palette.wishlist_badge_text),
        clip_top,
        clip_bottom,
    );
}

/// The badge one pointed widget is drawn as: the crosshair that says what it
/// stands for, and the name of the level that was selected.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_widget_badge(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    label: &str,
    clip_top: i32,
    clip_bottom: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let accent = theme.color(palette.widget_badge_accent);
    let text_size = theme.text(theme.typography().transcript.badge);
    let label_baseline = theme.metric(theme.spacing().transcript.widget_badge_label_baseline);
    rounded_rect_clipped(
        canvas,
        x,
        y,
        width,
        height,
        height / 2,
        theme.color(palette.widget_badge_fill),
        clip_top,
        clip_bottom,
    );
    let arm = WIDGET_BADGE_MARK / 2;
    let center_x = x + WIDGET_BADGE_PADDING + arm;
    let center_y = y + height / 2;
    rounded_rect_clipped(
        canvas,
        center_x - arm,
        center_y - 1,
        WIDGET_BADGE_MARK,
        2,
        0,
        accent,
        clip_top,
        clip_bottom,
    );
    rounded_rect_clipped(
        canvas,
        center_x - 1,
        center_y - arm,
        2,
        WIDGET_BADGE_MARK,
        0,
        accent,
        clip_top,
        clip_bottom,
    );
    rounded_rect_clipped(
        canvas,
        center_x - 2,
        center_y - 2,
        4,
        4,
        theme.shape().transcript.widget_badge_dot,
        theme.color(palette.widget_badge_dot),
        clip_top,
        clip_bottom,
    );
    let label = fit_text_prefix(
        font,
        label,
        width - WIDGET_BADGE_LABEL_LEFT - WIDGET_BADGE_PADDING,
        text_size,
    );
    draw_text_clipped(
        canvas,
        font,
        x + WIDGET_BADGE_LABEL_LEFT,
        center_y + label_baseline,
        &label,
        text_size,
        theme.color(palette.widget_badge_text),
        clip_top,
        clip_bottom,
    );
}

pub(crate) use seeddesk_mutator_paint::draw_picture_thumbnail;

/// Draw a decoded video frame with the small play mark that distinguishes it
/// from a still picture. The mark is geometry rather than a font glyph, so it
/// has the same shape on every machine and at every output scale.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_video_thumbnail(
    canvas: &mut Canvas<'_>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    image: &Thumbnail,
    clip_top: i32,
    clip_bottom: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    draw_picture_thumbnail(canvas, x, y, width, height, image, clip_top, clip_bottom);
    let diameter = width
        .min(height)
        .saturating_mul(2)
        .saturating_div(5)
        .clamp(14, 34);
    let center_x = x.saturating_add(width / 2);
    let center_y = y.saturating_add(height / 2);
    rounded_rect_clipped(
        canvas,
        center_x.saturating_sub(diameter / 2),
        center_y.saturating_sub(diameter / 2),
        diameter,
        diameter,
        diameter / 2,
        theme.color(palette.video_play_disc),
        clip_top,
        clip_bottom,
    );
    let triangle_width = (diameter / 3).max(4);
    let triangle_half_height = (diameter / 4).max(3);
    let triangle_left = center_x.saturating_sub(triangle_width / 3);
    let sign = theme.color(palette.video_play_sign);
    for column in 0..triangle_width {
        let remaining = triangle_width.saturating_sub(column);
        let half = triangle_half_height
            .saturating_mul(remaining)
            .saturating_div(triangle_width)
            .max(1);
        rounded_rect_clipped(
            canvas,
            triangle_left.saturating_add(column),
            center_y.saturating_sub(half),
            1,
            half.saturating_mul(2).saturating_add(1),
            0,
            sign,
            clip_top,
            clip_bottom,
        );
    }
}

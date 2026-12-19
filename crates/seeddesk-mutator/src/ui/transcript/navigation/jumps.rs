use super::super::{style::*, support::*};
use crate::ui::skins::{self, looks};
use seeddesk_ui::appearance::skin::State;

/// Computes jump-to-end button areas directly from `bar` (`None` when already at that end) so
/// visibility, hit-testing, and drawing stay synchronized with the scrollbar.
pub(crate) fn transcript_jump_layout(
    sidebar: i32,
    width: i32,
    bar: Scrollbar,
) -> [(TranscriptEnd, Option<Area>); TranscriptEnd::ALL.len()] {
    TranscriptEnd::ALL.map(|end| {
        let reaches_further = match end {
            TranscriptEnd::Top => bar.held() > 0,
            TranscriptEnd::Bottom => bar.held() < bar.travel(),
        };
        let area = reaches_further
            .then(|| {
                transcript_jump_area(
                    sidebar,
                    width,
                    bar.track_top,
                    bar.track_top.saturating_add(bar.track_height),
                    end,
                )
            })
            .flatten();
        (end, area)
    })
}

/// Returns the centered jump-pill `Area` at the top or bottom of `band_top..band_bottom`, or `None`
/// if the band cannot fit both pills clear of the scrollbar grip.
pub(crate) fn transcript_jump_area(
    sidebar: i32,
    width: i32,
    band_top: i32,
    band_bottom: i32,
    end: TranscriptEnd,
) -> Option<Area> {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let jump_width = theme.metric(spacing.jump_width);
    let jump_height = theme.metric(spacing.jump_height);
    // Both may stand at once, so each is only ever placed where it leaves the
    // other the same room it takes itself and the messages between them stay
    // readable past both.
    if band_bottom.saturating_sub(band_top) < (jump_height + TRANSCRIPT_JUMP_INSET) * 2 {
        return None;
    }
    let left = sidebar;
    let right = width
        .saturating_sub(scrollbar_width() + SCROLLBAR_TRANSCRIPT_MARGIN)
        .saturating_sub(SCROLLBAR_GRIP);
    let room = right.saturating_sub(left);
    if room < jump_width + TRANSCRIPT_JUMP_INSET * 2 {
        return None;
    }
    Some(Area {
        x: left + (room - jump_width) / 2,
        y: match end {
            TranscriptEnd::Top => band_top.saturating_add(TRANSCRIPT_JUMP_INSET),
            TranscriptEnd::Bottom => band_bottom
                .saturating_sub(TRANSCRIPT_JUMP_INSET)
                .saturating_sub(jump_height),
        },
        width: jump_width,
        height: jump_height,
    })
}

pub(crate) fn draw_transcript_jump(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: Area,
    end: TranscriptEnd,
    hovered: bool,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let text_size = theme.text(theme.typography().transcript.jump);
    let baseline_drop = theme.metric(theme.spacing().transcript.jump_baseline_drop);
    let opacity = if hovered {
        u8::MAX
    } else {
        TRANSCRIPT_JUMP_RESTING_OPACITY
    };
    paint_area_with_opacity(canvas, area, opacity, |canvas| {
        skins::on(canvas).button(
            area,
            &looks::transcript::jump(
                theme.color(if hovered {
                    palette.jump_hover
                } else {
                    palette.jump
                }),
                theme.color(palette.jump_edge),
                area.height / 2,
            ),
            State::REST.hovered(hovered),
        );
        draw_centered_text(
            canvas,
            font,
            area.x + area.width / 2,
            area.y + area.height / 2 + baseline_drop,
            &fit_text_prefix(
                font,
                end.label(),
                area.width - TRANSCRIPT_JUMP_TEXT_INSET * 2,
                text_size,
            ),
            text_size,
            theme.color(palette.jump_text),
        );
    });
}

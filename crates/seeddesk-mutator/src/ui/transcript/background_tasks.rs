use super::support::*;
use crate::ui::skins::{self, looks};
use seeddesk_ui::appearance::skin::State;

/// Draw the background-tasks block at `y`: the heading, each described task
/// with how long it has been running, the count of any undescribed rest,
/// and the stop control while the block carries one.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui::transcript) fn draw_background_tasks_block(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    font: &Font,
    y: i32,
    chat: &Chat,
    now_unix_ms: u64,
    block: BackgroundTasksBlock,
    clip_top: i32,
    clip_bottom: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let spacing = &theme.spacing().transcript;
    let line_height = theme.metric(spacing.message_line_height);
    let text_size = theme.text(theme.typography().transcript.block_text);
    let time_color = theme.color(palette.message_time);
    let task_color = theme.color(palette.background_task);
    let age_width = theme.metric(spacing.background_tasks_age_width);
    let left = sidebar + 34;
    let right = width - 34;
    let baseline = |line: i32| y + BACKGROUND_TASKS_TOP_GAP + line_height.saturating_mul(line) + 16;
    draw_text_clipped(
        canvas,
        font,
        left,
        baseline(0),
        &background_tasks_block_heading(chat.background_tasks),
        text_size,
        time_color,
        clip_top,
        clip_bottom,
    );
    for (row, task) in chat
        .background_task_details
        .iter()
        .take(block.listed)
        .enumerate()
    {
        let line = i32::try_from(row).unwrap_or(i32::MAX).saturating_add(1);
        let age = quiet_age_label(now_unix_ms.saturating_sub(task.first_observed_unix_ms));
        let age_taken = text_width(font, &age, text_size).ceil() as i32;
        draw_text_clipped(
            canvas,
            font,
            right - age_taken,
            baseline(line),
            &age,
            text_size,
            time_color,
            clip_top,
            clip_bottom,
        );
        let description = fit_text_prefix(
            font,
            &task.description,
            (right - age_width - left).max(1),
            text_size,
        );
        draw_text_clipped(
            canvas,
            font,
            left,
            baseline(line),
            &description,
            text_size,
            task_color,
            clip_top,
            clip_bottom,
        );
    }
    if block.unlisted > 0 {
        draw_text_clipped(
            canvas,
            font,
            left,
            baseline(background_tasks_block_lines(block) - 1),
            &format!("…and {} more", block.unlisted),
            text_size,
            time_color,
            clip_top,
            clip_bottom,
        );
    }
    if block.control {
        let area = background_tasks_stop_area(width, y, block);
        skins::on(canvas).rows(clip_top, clip_bottom).button(
            area,
            &looks::transcript::small_control(theme.color(palette.small_control)),
            State::REST,
        );
        let centered = area.x
            + ((area.width as f32 - text_width(font, BACKGROUND_TASKS_STOP_LABEL, text_size)) / 2.0)
                .round() as i32;
        draw_text_clipped(
            canvas,
            font,
            centered,
            area.y + 15,
            BACKGROUND_TASKS_STOP_LABEL,
            text_size,
            theme.color(palette.small_control_text),
            clip_top,
            clip_bottom,
        );
    }
}
fn background_tasks_block_heading(count: usize) -> String {
    if count == 1 {
        "1 background task is still running".to_owned()
    } else {
        format!("{count} background tasks are still running")
    }
}

pub(crate) fn background_tasks_stop_area(
    width: i32,
    top: i32,
    block: BackgroundTasksBlock,
) -> Area {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let stop_width = theme.metric(spacing.background_tasks_stop_width);
    let stop_height = theme.metric(spacing.background_tasks_stop_height);
    let control_row_height = theme.metric(spacing.background_tasks_control_row_height);
    Area {
        x: width - 34 - stop_width,
        y: top
            + BACKGROUND_TASKS_TOP_GAP
            + theme
                .metric(spacing.message_line_height)
                .saturating_mul(background_tasks_block_lines(block))
            + (control_row_height - stop_height) / 2,
        width: stop_width,
        height: stop_height,
    }
}

pub(in crate::ui::transcript) fn background_tasks_block_height(block: BackgroundTasksBlock) -> i32 {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    BACKGROUND_TASKS_TOP_GAP
        .saturating_add(
            theme
                .metric(spacing.message_line_height)
                .saturating_mul(background_tasks_block_lines(block)),
        )
        .saturating_add(if block.control {
            theme.metric(spacing.background_tasks_control_row_height)
        } else {
            0
        })
        .saturating_add(BACKGROUND_TASKS_BOTTOM_GAP)
}

fn background_tasks_block_lines(block: BackgroundTasksBlock) -> i32 {
    i32::try_from(1 + block.listed + usize::from(block.unlisted > 0)).unwrap_or(i32::MAX)
}

pub(crate) const BACKGROUND_TASKS_STOP_LABEL: &str = "Stop background tasks";

const BACKGROUND_TASKS_BOTTOM_GAP: i32 = 8;

const BACKGROUND_TASKS_TOP_GAP: i32 = 4;

pub(crate) fn chat_background_tasks_block(entry: &ChatEntry) -> Option<BackgroundTasksBlock> {
    if entry.shared.host.is_none()
        || !matches!(entry.chat.status, ChatStatus::Ready)
        || entry.chat.background_tasks == 0
    {
        return None;
    }
    let listed = entry.chat.background_task_details.len();
    Some(BackgroundTasksBlock {
        listed,
        unlisted: entry.chat.background_tasks.saturating_sub(listed),
        control: entry.shared.background_tasks_overdue,
    })
}

/// End-of-conversation summary for still-running agent background tasks, showing listed tasks,
/// unlisted count, and stop control once quiet wait is overdue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BackgroundTasksBlock {
    listed: usize,
    unlisted: usize,
    /// Whether the block ends with the control that stops the tasks.
    pub(crate) control: bool,
}

use super::{style::*, support::*};
use crate::ui::skins::{self, looks};
use seeddesk_ui::appearance::skin::State;

/// Chronological run of provider calls anchored between two messages; when expanded, its full
/// wrapped height joins the main scrollbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProviderActivityBlockKey {
    pub(crate) after_transcript_ordinal: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ProviderActivityBlock {
    pub(crate) key: ProviderActivityBlockKey,
    pub(crate) first: usize,
    pub(crate) retained: usize,
    pub(crate) omitted: usize,
    pub(crate) expanded: bool,
    pub(crate) problem: bool,
    pub(in crate::ui::transcript) command_lines: Vec<Vec<String>>,
    /// The expanded rows, shared by painting, selection and find. The heading
    /// and Show/Hide control are outside this text.
    pub(crate) text_lines: Arc<[markdown::Line]>,
    /// Flow-line starts for every retained activity plus one end sentinel.
    /// This is what lets a viewport skip directly into one expanded run.
    activity_line_starts: Vec<i32>,
}

impl ProviderActivityBlock {
    pub(crate) fn text_line_top(&self, y: i32, index: usize) -> i32 {
        y.saturating_add(PROVIDER_ACTIVITY_TOP_GAP).saturating_add(
            message_line_height()
                .saturating_mul(i32::try_from(index).unwrap_or(i32::MAX).saturating_add(1)),
        )
    }
    fn total(&self) -> usize {
        self.retained.saturating_add(self.omitted)
    }

    fn command_line_count(&self) -> usize {
        self.command_lines.iter().map(Vec::len).sum()
    }

    pub(in crate::ui::transcript) fn rebuild_line_starts(&mut self) {
        let mut line = 1_i32;
        self.activity_line_starts.clear();
        self.activity_line_starts.push(line);
        for command in &self.command_lines {
            line = line.saturating_add(
                1_i32.saturating_add(i32::try_from(command.len()).unwrap_or(i32::MAX)),
            );
            self.activity_line_starts.push(line);
        }
    }

    pub(in crate::ui::transcript) fn activity_range_for_lines(
        &self,
        lines: Range<i32>,
    ) -> Range<usize> {
        if lines.is_empty() || self.activity_line_starts.len() < 2 {
            return 0..0;
        }
        let first = self
            .activity_line_starts
            .partition_point(|start| *start <= lines.start)
            .saturating_sub(1)
            .min(self.command_lines.len());
        let end = self
            .activity_line_starts
            .partition_point(|start| *start < lines.end)
            .min(self.command_lines.len());
        first.min(end)..end
    }

    pub(in crate::ui::transcript) fn retained_bytes(&self) -> usize {
        self.command_lines
            .capacity()
            .saturating_mul(mem::size_of::<Vec<String>>())
            .saturating_add(self.command_lines.iter().fold(0_usize, |bytes, lines| {
                bytes
                    .saturating_add(lines.capacity().saturating_mul(mem::size_of::<String>()))
                    .saturating_add(
                        lines
                            .iter()
                            .fold(0_usize, |bytes, line| bytes.saturating_add(line.capacity())),
                    )
            }))
            .saturating_add(
                self.activity_line_starts
                    .capacity()
                    .saturating_mul(mem::size_of::<i32>()),
            )
            .saturating_add(self.text_lines.iter().fold(0_usize, |bytes, line| {
                bytes
                    .saturating_add(mem::size_of::<markdown::Line>())
                    .saturating_add(line.text.capacity())
                    .saturating_add(line.runs.capacity() * mem::size_of::<markdown::Run>())
            }))
    }
}

pub(in crate::ui::transcript) fn provider_activity_block_lines(
    block: &ProviderActivityBlock,
) -> i32 {
    i32::try_from(
        1usize
            .saturating_add(usize::from(block.expanded).saturating_mul(block.retained))
            .saturating_add(usize::from(block.expanded).saturating_mul(block.command_line_count()))
            .saturating_add(usize::from(block.expanded && block.omitted > 0))
            .saturating_add(usize::from(block.expanded && block.problem)),
    )
    .unwrap_or(i32::MAX)
}

pub(in crate::ui::transcript) fn provider_activity_block_height(
    block: &ProviderActivityBlock,
) -> i32 {
    PROVIDER_ACTIVITY_TOP_GAP
        .saturating_add(message_line_height().saturating_mul(provider_activity_block_lines(block)))
        .saturating_add(PROVIDER_ACTIVITY_BOTTOM_GAP)
}

pub(in crate::ui::transcript) fn activity_insertion(
    chat: &Chat,
    activity: &crate::ChatActivity,
) -> usize {
    if let Some(after) = activity.after_transcript_ordinal {
        return after
            .saturating_sub(chat.reader_base())
            .min(chat.reader_messages().len());
    }
    // Journals written before transcript anchors were introduced still carry
    // both clocks. Put such a call after every message that had already begun
    // by then; undated legacy messages necessarily predate the new journal.
    chat.reader_messages()
        .iter()
        .position(|message| {
            message
                .at_unix_ms
                .is_some_and(|at| at > activity.started_unix_ms)
        })
        .unwrap_or(chat.reader_messages().len())
}

/// The collapsed runs containing the query, using the same chronological
/// anchors as layout. Searching is a reader action, so it may reveal them.
pub(crate) fn matching_provider_activity_blocks(
    chat: &Chat,
    query: &str,
) -> Vec<ProviderActivityBlockKey> {
    let Some(needle) = crate::chat_search::chat_search_needle(query) else {
        return Vec::new();
    };
    let mut matcher = crate::chat_search::Matcher::new(&needle);
    let mut found = Vec::new();
    let mut previous = 0;
    for activity in &chat.activity.retained {
        let insertion = activity_insertion(chat, activity).max(previous);
        previous = insertion;
        let key = provider_activity_block_key(chat, insertion);
        if !chat.expanded_activity_blocks.contains(&key)
            && !found.contains(&key)
            && matcher.matches(&activity.search_text()).0 > 0
        {
            found.push(key);
        }
    }
    found
}

fn provider_activity_command_lines(
    font: &Font,
    command: Option<&str>,
    sidebar: i32,
    width: i32,
) -> Vec<String> {
    let Some(command) = command else {
        return Vec::new();
    };
    let prefix = text_width(font, "$ ", prepared_hint_text_size()).ceil() as i32;
    let room = width
        .saturating_sub(sidebar)
        .saturating_sub(bubble_side_margin().saturating_mul(2))
        .saturating_sub(PROVIDER_ACTIVITY_COMMAND_INSET)
        .saturating_sub(prefix)
        .max(1);
    wrap_offsets(command, room as f32, |character| {
        font.metrics(character, prepared_hint_text_size())
            .advance_width
    })
    .into_iter()
    .map(|line| command.get(line).unwrap_or_default().to_owned())
    .collect()
}

#[allow(clippy::too_many_arguments)]
pub(in crate::ui::transcript) fn make_provider_activity_block(
    font: &Font,
    chat: &Chat,
    sidebar: i32,
    width: i32,
    key: ProviderActivityBlockKey,
    first: usize,
    retained: usize,
    omitted: usize,
    problem: bool,
) -> ProviderActivityBlock {
    // A pane shows each turn's activity as its one summary line, whatever
    // was expanded where the chat is open on its own: the toggle that would
    // expand it is not drawn there.
    let expanded = chat.expanded_activity_blocks.contains(&key) && !transcript_in_pane();
    let command_lines = if expanded {
        chat.activity
            .retained
            .get(first..first.saturating_add(retained))
            .unwrap_or_default()
            .iter()
            .map(|activity| {
                provider_activity_command_lines(
                    font,
                    activity
                        .commentary
                        .as_deref()
                        .or(activity.command.as_deref()),
                    sidebar,
                    width,
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut block = ProviderActivityBlock {
        key,
        first,
        retained,
        omitted,
        expanded,
        problem,
        command_lines,
        text_lines: Arc::from([]),
        activity_line_starts: Vec::new(),
    };
    block.rebuild_line_starts();
    block.rebuild_text_lines(font, chat, sidebar, width);
    block
}

impl ProviderActivityBlock {
    pub(in crate::ui::transcript) fn rebuild_text_lines(
        &mut self,
        font: &Font,
        chat: &Chat,
        sidebar: i32,
        width: i32,
    ) {
        let mut lines = Vec::new();
        let room = width - bubble_side_margin() * 2 - sidebar;
        let size = prepared_hint_text_size();
        let plain = |text: String, x: i32, continuation: bool| markdown::Line {
            shaped: None,
            runs: vec![markdown::Run {
                range: 0..text.len(),
                emphasis: markdown::Emphasis::default(),
                link: None,
                x,
            }],
            width: x + text_width(font, &text, size).ceil() as i32,
            text,
            size,
            height: message_line_height(),
            baseline: 16,
            decoration: None,
            code: None,
            diagram: None,
            fence: None,
            continuation,
            table: false,
        };
        for (activity, commands) in chat
            .activity
            .retained
            .iter()
            .skip(self.first)
            .take(self.retained)
            .zip(&self.command_lines)
        {
            let status = activity.status.label();
            let status_width = text_width(font, status, size).ceil() as i32;
            let label = fit_text_prefix(
                font,
                &format!("{} · {}", activity.model.full_label(), activity.summary),
                room - status_width - PROVIDER_ACTIVITY_STATUS_GAP,
                size,
            );
            let label_end = label.len();
            let mut summary = plain(format!("{label} · {status}"), 0, false);
            summary.runs[0].range = 0..label_end;
            summary.runs.push(markdown::Run {
                range: label_end + " · ".len()..summary.text.len(),
                emphasis: markdown::Emphasis::default(),
                link: None,
                x: room - status_width,
            });
            lines.push(summary);
            let source = activity
                .commentary
                .as_deref()
                .or(activity.command.as_deref())
                .unwrap_or_default();
            let mut end = 0_usize;
            for (index, text) in commands.iter().enumerate() {
                let prefix = if index == 0 && activity.commentary.is_none() {
                    "$ "
                } else {
                    "  "
                };
                let prefix_width = text_width(font, prefix, size).ceil() as i32;
                // wrap_offsets spends a written newline between visual rows,
                // while a soft wrap leaves the next byte exactly at end.
                let continuation = index > 0 && source.as_bytes().get(end) != Some(&b'\n');
                if index > 0 && !continuation {
                    end += 1;
                }
                end += text.len();
                lines.push(plain(
                    text.clone(),
                    PROVIDER_ACTIVITY_COMMAND_INSET + prefix_width,
                    continuation,
                ));
            }
        }
        self.text_lines = lines.into();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_activity_marks(
    canvas: &mut Canvas<'_>,
    font: &Font,
    chat: &Chat,
    find: Option<&TranscriptFind>,
    line: &markdown::Line,
    index: usize,
    left: i32,
    top: i32,
    clip_top: i32,
    clip_bottom: i32,
) {
    // Each mark carries an edge along its foot, which marks it wherever its
    // band cannot stand apart from what it is drawn over.
    let mark = |canvas: &mut Canvas<'_>, range: Range<usize>, color, (edge, tall): (Color, i32)| {
        let measure = |text: &str| text_width(font.for_line(line), text, line.size);
        let start = line.column_at(range.start, measure);
        let end = line.column_at(range.end, measure);
        let x = left + start.round() as i32;
        let width = (end - start).round() as i32;
        rounded_rect_clipped(
            canvas,
            x,
            top,
            width,
            line.height,
            0,
            color,
            clip_top,
            clip_bottom,
        );
        let tall = tall.min(line.height);
        rounded_rect_clipped(
            canvas,
            x,
            top + line.height - tall,
            width,
            tall,
            0,
            edge,
            clip_top,
            clip_bottom,
        );
    };
    if let Some(range) = chat
        .selection
        .and_then(|selection| selection.line_range(index, &line.text))
    {
        mark(
            canvas,
            range,
            selection_color(),
            (selection_edge_color(), SELECTION_EDGE),
        );
    }
    if let Some(find) = find {
        let theme = mutator_theme();
        let palette = &theme.palette().transcript;
        let match_color = theme.color(palette.find_match);
        let current_match_color = theme.color(palette.find_current_match);
        let match_edge_color = theme.color(palette.find_match_edge);
        for at in matches_in_line(&find.matches, index) {
            let found = &find.matches[at];
            let current = find.current() == Some(at);
            mark(
                canvas,
                found.start..found.end,
                if current {
                    current_match_color
                } else {
                    match_color
                },
                (match_edge_color, find_match_edge(current)),
            );
        }
    }
}

/// Absolute transcript boundary key for a block; merges pre-retained and first-message calls and
/// stays stable when older messages trim.
pub(in crate::ui::transcript) fn provider_activity_block_key(
    chat: &Chat,
    insertion: usize,
) -> ProviderActivityBlockKey {
    let after_transcript_ordinal = if chat.reader_messages().is_empty() {
        chat.reader_base()
    } else {
        chat.reader_base()
            .saturating_add(insertion.max(1).min(chat.reader_messages().len()))
    };
    ProviderActivityBlockKey {
        after_transcript_ordinal,
    }
}

pub(crate) fn provider_activity_toggle_area(_sidebar: i32, width: i32, top: i32) -> Area {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let toggle_width = theme.metric(spacing.provider_activity_toggle_width);
    Area {
        x: width - bubble_side_margin() - toggle_width,
        y: top + PROVIDER_ACTIVITY_TOP_GAP,
        width: toggle_width,
        height: theme.metric(spacing.provider_activity_toggle_height),
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::ui::transcript) fn draw_provider_activity_block(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    font: &Font,
    y: i32,
    chat: &Chat,
    block: &ProviderActivityBlock,
    line_start: usize,
    find: Option<&TranscriptFind>,
    clip_top: i32,
    clip_bottom: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let line_height = theme.metric(theme.spacing().transcript.message_line_height);
    let text_size = theme.text(theme.typography().transcript.block_text);
    let time_color = theme.color(palette.message_time);
    let left = sidebar + bubble_side_margin();
    let right = width - bubble_side_margin();
    let baseline =
        |line: i32| y + PROVIDER_ACTIVITY_TOP_GAP + line_height.saturating_mul(line) + 16;
    let visible_lines = provider_activity_visible_lines(
        y,
        clip_top,
        clip_bottom,
        provider_activity_block_lines(block),
    );
    if visible_lines.contains(&0) {
        let heading = if block.total() == 1 {
            "Provider activity · 1 tool call".to_owned()
        } else {
            format!("Provider activity · {} tool calls", block.total())
        };
        let toggle = provider_activity_toggle_area(sidebar, width, y);
        // A pane does not answer the toggle, so its heading takes the row.
        let in_pane = transcript_in_pane();
        let heading_room = if in_pane {
            right - left
        } else {
            toggle.x - left - 10
        }
        .max(0);
        let heading = fit_text_prefix(font, &heading, heading_room, text_size);
        draw_text_clipped(
            canvas,
            font,
            left,
            baseline(0),
            &heading,
            text_size,
            time_color,
            clip_top,
            clip_bottom,
        );
        if in_pane {
            return;
        }
        skins::on(canvas).rows(clip_top, clip_bottom).button(
            toggle,
            &looks::transcript::small_control(theme.color(palette.small_control)),
            State::REST,
        );
        let toggle_label = if block.expanded { "Hide" } else { "Show" };
        let toggle_x = toggle.x
            + ((toggle.width as f32 - text_width(font, toggle_label, text_size)) / 2.0).round()
                as i32;
        draw_text_clipped(
            canvas,
            font,
            toggle_x,
            toggle.y + 15,
            toggle_label,
            text_size,
            theme.color(palette.small_control_text),
            clip_top,
            clip_bottom,
        );
    }
    if !block.expanded {
        return;
    }
    for (index, text) in block
        .text_lines
        .iter()
        .enumerate()
        .skip(usize::try_from(visible_lines.start.saturating_sub(1).max(0)).unwrap_or(usize::MAX))
        .take(
            usize::try_from(visible_lines.end.saturating_sub(visible_lines.start.max(1)))
                .unwrap_or(0),
        )
    {
        draw_activity_marks(
            canvas,
            font,
            chat,
            find,
            text,
            line_start + index,
            left,
            baseline(index as i32 + 1) - text.baseline,
            clip_top,
            clip_bottom,
        );
    }
    let summary_color = theme.color(palette.provider_activity_summary);
    let command_color = theme.color(palette.provider_activity_command);
    let activities = chat
        .activity
        .retained
        .get(block.first..block.first.saturating_add(block.retained))
        .unwrap_or_default();
    for index in block.activity_range_for_lines(visible_lines.clone()) {
        let Some((activity, command_lines, line)) = activities
            .get(index)
            .zip(block.command_lines.get(index))
            .zip(block.activity_line_starts.get(index))
            .map(|((activity, command), line)| (activity, command, *line))
        else {
            continue;
        };
        let status = activity.status.label();
        if visible_lines.contains(&line) {
            let status_width = text_width(font, status, text_size).ceil() as i32;
            draw_text_clipped(
                canvas,
                font,
                right - status_width,
                baseline(line),
                status,
                text_size,
                if activity.status == ActivityStatus::Failed {
                    failure_accent_color()
                } else {
                    time_color
                },
                clip_top,
                clip_bottom,
            );
            let label = format!("{} · {}", activity.model.full_label(), activity.summary);
            let label = fit_text_prefix(
                font,
                &label,
                right
                    .saturating_sub(status_width)
                    .saturating_sub(PROVIDER_ACTIVITY_STATUS_GAP)
                    .saturating_sub(left),
                text_size,
            );
            draw_text_clipped(
                canvas,
                font,
                left,
                baseline(line),
                &label,
                text_size,
                summary_color,
                clip_top,
                clip_bottom,
            );
        }
        let command_start = visible_lines
            .start
            .saturating_sub(line.saturating_add(1))
            .max(0);
        let command_end = visible_lines
            .end
            .saturating_sub(line.saturating_add(1))
            .max(0);
        let command_start = usize::try_from(command_start)
            .unwrap_or(usize::MAX)
            .min(command_lines.len());
        let command_end = usize::try_from(command_end)
            .unwrap_or(usize::MAX)
            .min(command_lines.len());
        for (command_line, text) in command_lines
            .iter()
            .enumerate()
            .take(command_end)
            .skip(command_start)
        {
            let prefix = if command_line == 0 && activity.commentary.is_none() {
                "$ "
            } else {
                "  "
            };
            draw_text_clipped(
                canvas,
                font,
                left + PROVIDER_ACTIVITY_COMMAND_INSET,
                baseline(
                    line.saturating_add(1)
                        .saturating_add(i32::try_from(command_line).unwrap_or(i32::MAX)),
                ),
                &format!("{prefix}{text}"),
                text_size,
                command_color,
                clip_top,
                clip_bottom,
            );
        }
    }
    let mut line = block.activity_line_starts.last().copied().unwrap_or(1);
    if block.omitted > 0 {
        if visible_lines.contains(&line) {
            draw_text_clipped(
                canvas,
                font,
                left,
                baseline(line),
                &format!("…and {} earlier tool calls not retained", block.omitted),
                text_size,
                time_color,
                clip_top,
                clip_bottom,
            );
        }
        line = line.saturating_add(1);
    }
    if block.problem && visible_lines.contains(&line) {
        draw_text_clipped(
            canvas,
            font,
            left,
            baseline(line),
            "Some activity history could not be read.",
            text_size,
            failure_accent_color(),
            clip_top,
            clip_bottom,
        );
    }
}

pub(in crate::ui::transcript) fn provider_activity_visible_lines(
    y: i32,
    clip_top: i32,
    clip_bottom: i32,
    lines: i32,
) -> Range<i32> {
    if clip_top >= clip_bottom || lines <= 0 {
        return 0..0;
    }
    let origin = y.saturating_add(PROVIDER_ACTIVITY_TOP_GAP);
    let relative_top = clip_top.saturating_sub(origin).max(0);
    let relative_bottom = clip_bottom.saturating_sub(origin).max(0);
    let first = relative_top
        .div_euclid(message_line_height())
        .clamp(0, lines);
    let end = relative_bottom
        .saturating_add(message_line_height().saturating_sub(1))
        .div_euclid(message_line_height())
        .clamp(first, lines);
    first..end
}

const PROVIDER_ACTIVITY_TOP_GAP: i32 = 4;
const PROVIDER_ACTIVITY_BOTTOM_GAP: i32 = 8;
const PROVIDER_ACTIVITY_COMMAND_INSET: i32 = 18;
const PROVIDER_ACTIVITY_STATUS_GAP: i32 = 16;

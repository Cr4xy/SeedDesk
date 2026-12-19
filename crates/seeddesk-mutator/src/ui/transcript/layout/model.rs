use super::super::{activity::*, background_tasks::*, style::*, support::*};
use super::inlays::*;

/// How far along a block's message is between being written and being said,
/// which is what decides whether the transcript can name it and how it draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessageStanding {
    /// The conversation carries it, so a transcript ordinal names it.
    Recorded,
    /// The chat has been given it and has not yet put it to its agent. It is
    /// past everything recorded and belongs to no ordinal.
    Queued,
    /// It was written into the chat's opening and has not been sent at all.
    Prepared,
}

impl MessageStanding {
    /// Whether the conversation does not carry this message yet, which is both
    /// what keeps a transcript ordinal off it and what draws it faded: it is
    /// on screen because it was written, not because it was said.
    pub(crate) fn unsaid(self) -> bool {
        !matches!(self, Self::Recorded)
    }
}

/// One laid-out conversation message: the markdown lines its text draws as and
/// the space they need, including the gap that separates the message from the
/// one below it.
pub(crate) struct MessageBlock {
    pub(crate) message: Arc<ChatMessage>,
    pub(crate) standing: MessageStanding,
    pub(crate) lines: Arc<[markdown::Line]>,
    pub(crate) inlays: Arc<[MessageInlay]>,
    /// Cumulative heights from the first line's top, measured once with the
    /// cached markdown rather than rebuilt on every UI interaction.
    pub(crate) line_offsets: Arc<[i32]>,
    /// True when the bubble shows a compact stand-in (deferred offscreen row or human-facing
    /// projection of machine text) and offers a control to open the retained source.
    pub(crate) shortened: bool,
    pub(crate) bubble_width: i32,
    pub(crate) bubble_height: i32,
    pub(crate) block_height: i32,
    /// Grouped into this block so expanding/collapsing calls preserves durable scroll anchors.
    pub(crate) activity_after: Option<ProviderActivityBlock>,
    /// Whether this is the exact first user message and therefore carries the
    /// control that can retain it as a template.
    pub(crate) offers_template: bool,
}

impl MessageBlock {
    pub(crate) fn activity_height(&self) -> i32 {
        self.activity_after
            .as_ref()
            .map_or(0, provider_activity_block_height)
    }

    pub(crate) fn flow_height(&self) -> i32 {
        self.activity_height().saturating_add(self.block_height)
    }

    /// Returns line indices intersecting the clip via cached cumulative heights, avoiding
    /// rasterizing thousands of offscreen glyphs in long single-message answers.
    pub(crate) fn visible_line_range(
        &self,
        bubble_y: i32,
        clip_top: i32,
        clip_bottom: i32,
    ) -> Range<usize> {
        if self.lines.is_empty()
            || self.lines.len() != self.line_offsets.len()
            || clip_top >= clip_bottom
        {
            return 0..0;
        }
        let line_origin = bubble_y.saturating_add(bubble_text_top());
        let relative_top = clip_top.saturating_sub(line_origin);
        let relative_bottom = clip_bottom.saturating_sub(line_origin);
        let content_height = self
            .line_offsets
            .last()
            .copied()
            .unwrap_or(0)
            .saturating_add(self.lines.last().map_or(0, |line| line.height));
        if relative_bottom <= 0 || relative_top >= content_height {
            return 0..0;
        }
        let start = if relative_top < 0 {
            0
        } else {
            self.line_offsets
                .partition_point(|offset| *offset <= relative_top)
                .saturating_sub(1)
        };
        let end = self
            .line_offsets
            .partition_point(|offset| *offset < relative_bottom)
            .min(self.lines.len());
        start.min(end)..end
    }

    pub(in crate::ui::transcript) fn line_top(&self, bubble_y: i32, index: usize) -> i32 {
        bubble_y
            .saturating_add(bubble_text_top())
            .saturating_add(self.line_offsets.get(index).copied().unwrap_or(0))
    }
}

/// Laid-out conversation paired with its viewport band so scrolling bounds and drawing share
/// identical geometry.
pub(crate) struct TranscriptLayout {
    pub(crate) blocks: Vec<MessageBlock>,
    /// Attachment identities and admitted sources, scanned once when the
    /// layout is built. Pointer lookups and pixel scrolling never reread the
    /// messages just to discover that picture demand has not changed.
    pub(crate) picture_sources: TranscriptPictureSources,
    /// The absolute transcript ordinal of the first recorded block, which is
    /// what turns a held position's durable ordinal into a place in this
    /// layout's flow.
    pub(crate) base: usize,
    /// Model count shown in the prepared-messages hint block while unsent messages exist,
    /// increasing the block's height beyond the single keystroke line.
    pub(crate) prepared_hint: Option<usize>,
    /// Leading provider activity with no preceding message; subsequent runs live on MessageBlock.
    pub(crate) provider_activity: Option<ProviderActivityBlock>,
    pub(crate) background_tasks: Option<BackgroundTasksBlock>,
    pub(crate) thinking: bool,
    pub(crate) band_top: i32,
    pub(crate) band_bottom: i32,
    pub(crate) total_height: i32,
    pub(crate) flow: ViewportFlow,
    /// Transcript line number of every message's first laid-out line.
    pub(crate) line_starts: Box<[usize]>,
    /// True when deferred placeholders remain after spending this pass's layout budget near the
    /// viewport, prompting the window to schedule another pass after paint.
    pub(crate) loading: bool,
}

#[derive(Default)]
pub(crate) struct TranscriptPictureSources {
    /// Includes every picture/video source, even in a deferred block. Rich
    /// projection and thumbnail completion do not change this identity.
    pub(crate) fingerprint: u64,
    pub(crate) admitted: Vec<TranscriptPictureSource>,
}

pub(crate) struct TranscriptPictureSource {
    pub(crate) block: usize,
    pub(crate) span: Range<usize>,
    pub(crate) path: PathBuf,
}

impl TranscriptLayout {
    /// The heights of everything the conversation places, in order. A message
    /// height includes the provider-activity run immediately after it, so the
    /// next message begins only after those calls.
    #[cfg(test)]
    pub(crate) fn flow_heights(&self) -> &[i32] {
        self.flow.heights()
    }

    pub(crate) fn rebuild_flow(&mut self) {
        self.flow = ViewportFlow::new(
            self.blocks
                .iter()
                .map(MessageBlock::flow_height)
                .chain(self.prepared_hint.map(prepared_hint_block_height))
                .chain(
                    self.provider_activity
                        .as_ref()
                        .map(provider_activity_block_height),
                )
                .chain(self.background_tasks.map(background_tasks_block_height))
                .chain(self.thinking.then_some(thinking_block_height())),
        );
        self.total_height = self.flow.total();
        let mut total = 0_usize;
        self.line_starts = self
            .blocks
            .iter()
            .map(|block| {
                let start = total;
                total = total.saturating_add(block.lines.len()).saturating_add(
                    block
                        .activity_after
                        .as_ref()
                        .map_or(0, |activity| activity.text_lines.len()),
                );
                start
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
    }

    pub(crate) fn visible_blocks(
        &self,
        offset_from_end: i32,
    ) -> impl Iterator<Item = (usize, i32)> + '_ {
        self.flow
            .visible(self.band_top, self.band_bottom, offset_from_end)
    }

    pub(crate) fn line_groups(&self) -> impl Iterator<Item = &Arc<[markdown::Line]>> {
        self.blocks
            .iter()
            .flat_map(|block| {
                std::iter::once(&block.lines).chain(
                    block
                        .activity_after
                        .as_ref()
                        .map(|activity| &activity.text_lines),
                )
            })
            .chain(
                self.provider_activity
                    .as_ref()
                    .map(|activity| &activity.text_lines),
            )
    }

    pub(crate) fn text_lines(&self) -> impl Iterator<Item = &markdown::Line> {
        self.line_groups().flat_map(|lines| lines.iter())
    }

    pub(crate) fn trailing_activity_line_start(&self) -> usize {
        self.blocks.last().map_or(0, |block| {
            self.line_starts.last().copied().unwrap_or(0)
                + block.lines.len()
                + block
                    .activity_after
                    .as_ref()
                    .map_or(0, |activity| activity.text_lines.len())
        })
    }

    pub(crate) fn provider_activity_index(&self) -> Option<usize> {
        self.provider_activity
            .as_ref()
            .map(|_| self.blocks.len() + usize::from(self.prepared_hint.is_some()))
    }

    pub(crate) fn background_tasks_index(&self) -> Option<usize> {
        self.background_tasks.map(|_| {
            self.blocks.len()
                + usize::from(self.prepared_hint.is_some())
                + usize::from(self.provider_activity.is_some())
        })
    }

    pub(crate) fn thinking_index(&self) -> Option<usize> {
        self.thinking.then(|| {
            self.blocks.len()
                + usize::from(self.prepared_hint.is_some())
                + usize::from(self.provider_activity.is_some())
                + usize::from(self.background_tasks.is_some())
        })
    }

    pub(crate) fn maximum_scroll(&self) -> i32 {
        self.total_height
            .saturating_sub(self.band_bottom.saturating_sub(self.band_top))
            .max(0)
    }

    /// How many of the blocks stand for recorded messages, which are the ones
    /// an absolute transcript ordinal can name. Queued and prepared messages
    /// and the thinking indicator follow them and belong to no ordinal.
    pub(crate) fn recorded_blocks(&self) -> usize {
        self.blocks
            .iter()
            .take_while(|block| !block.standing.unsaid())
            .count()
    }

    pub(crate) fn height_above(&self, index: usize) -> i32 {
        self.flow.height_above(index)
    }

    pub(crate) fn offset_from_top(&self, scroll: TranscriptScroll) -> i32 {
        match scroll {
            TranscriptScroll::Newest => self.maximum_scroll(),
            // A message the bounded rendering window has since dropped leaves
            // the reader at the top of what it still holds rather than at a
            // distance measured from text that is no longer there.
            TranscriptScroll::Held { message, pixels } => match message.checked_sub(self.base) {
                None => 0,
                Some(index) => self
                    .height_above(index.min(self.recorded_blocks().saturating_sub(1)))
                    .saturating_add(pixels)
                    .clamp(0, self.maximum_scroll()),
            },
        }
    }

    /// Converts a top offset into a durable `TranscriptScroll`, clamping past the last recorded
    /// block so transient trailing blocks (prepared messages, thinking) anchor relative to it.
    pub(crate) fn held_at(&self, offset: i32) -> TranscriptScroll {
        let last = self.recorded_blocks().saturating_sub(1);
        let index = self.flow.index_at(offset).min(last);
        let above = self.flow.height_above(index);
        TranscriptScroll::Held {
            message: self.base.saturating_add(index),
            pixels: offset.saturating_sub(above),
        }
    }

    pub(crate) fn offset_from_end(&self, scroll: TranscriptScroll) -> i32 {
        self.maximum_scroll()
            .saturating_sub(self.offset_from_top(scroll))
    }

    pub(crate) fn scrollbar(&self, width: i32, scroll: TranscriptScroll) -> Scrollbar {
        let band_height = self.band_bottom.saturating_sub(self.band_top);
        Scrollbar {
            x: width - scrollbar_width() - SCROLLBAR_TRANSCRIPT_MARGIN,
            track_top: self.band_top,
            track_height: band_height,
            total: i64::from(self.total_height),
            visible: i64::from(band_height),
            offset: i64::from(self.offset_from_top(scroll)),
        }
    }

    /// Geometry belongs to the complete conversation; a text page owns only
    /// the part currently being drawn. Eviction never changes the thumb.
    pub(crate) fn scrollbar_for_chat(&self, _sidebar: i32, width: i32, chat: &Chat) -> Scrollbar {
        let mut bar = self.scrollbar(width, chat.scroll);
        let Some(navigation) = chat.history_navigation.as_ref() else {
            return bar;
        };
        let recorded = self.recorded_blocks();
        let trailing = self
            .total_height
            .saturating_sub(self.height_above(recorded));
        let unindexed = self
            .blocks
            .iter()
            .take(recorded)
            .enumerate()
            .filter(|(rank, _)| self.base.saturating_add(*rank) >= navigation.rows.len())
            .fold(0_i64, |height, (_, block)| {
                height.saturating_add(i64::from(block.block_height))
            });
        let activity = self
            .blocks
            .iter()
            .take(recorded)
            .fold(0_i64, |height, block| {
                height.saturating_add(i64::from(block.activity_height()))
            });
        bar.total = navigation
            .total()
            .saturating_add(unindexed)
            .saturating_add(i64::from(trailing))
            .saturating_add(activity)
            .max(bar.visible);
        if chat.scroll == TranscriptScroll::Newest {
            bar.offset = bar.travel();
        } else {
            let offset = self.offset_from_top(chat.scroll);
            let rank = self.flow.index_at(offset).min(recorded.saturating_sub(1));
            let byte = chat
                .history_window
                .as_ref()
                .filter(|_| chat.reading_history())
                .and_then(|window| window.portions.get(rank))
                .map_or(0, |portion| portion.start);
            bar.offset = navigation
                .offset(self.base.saturating_add(rank), byte)
                .saturating_add(i64::from(offset.saturating_sub(self.height_above(rank))))
                .clamp(0, bar.travel());
        }
        bar
    }

    pub(crate) fn history_position_at(
        &self,
        chat: &Chat,
        offset: i64,
    ) -> Option<(crate::HistoryAnchor, i32)> {
        chat.history_navigation
            .as_ref()
            .map(|navigation| navigation.position(offset))
    }

    /// Advances `scroll` by `pixels`, snapping to `TranscriptScroll::Newest` at the bottom so
    /// auto-following resumes instead of locking at the current end.
    pub(crate) fn scrolled(&self, scroll: TranscriptScroll, pixels: i32) -> TranscriptScroll {
        let maximum = self.maximum_scroll();
        let next = self
            .offset_from_top(scroll)
            .saturating_add(pixels)
            .clamp(0, maximum);
        if next >= maximum {
            TranscriptScroll::Newest
        } else {
            self.held_at(next)
        }
    }

    /// This viewport owns one source snapshot per block. Geometry rebuilds
    /// share those message Arcs; no second snapshot history is retained. Parsed
    /// lines belong to the historical cache or separately accounted active payloads.
    pub(crate) fn retained_bytes(&self) -> usize {
        let messages = self
            .blocks
            .capacity()
            .saturating_mul(mem::size_of::<MessageBlock>())
            .saturating_add(self.blocks.iter().fold(0_usize, |bytes, block| {
                bytes
                    .saturating_add(block.message.text.capacity())
                    .saturating_add(block.message.item_id.as_ref().map_or(0, String::capacity))
                    .saturating_add(
                        block
                            .activity_after
                            .as_ref()
                            .map_or(0, ProviderActivityBlock::retained_bytes),
                    )
            }));
        messages
            .saturating_add(
                self.picture_sources
                    .admitted
                    .capacity()
                    .saturating_mul(mem::size_of::<TranscriptPictureSource>()),
            )
            .saturating_add(
                self.picture_sources
                    .admitted
                    .iter()
                    .fold(0_usize, |bytes, source| {
                        bytes.saturating_add(source.path.capacity())
                    }),
            )
            .saturating_add(
                self.provider_activity
                    .as_ref()
                    .map_or(0, ProviderActivityBlock::retained_bytes),
            )
            .saturating_add(
                self.line_starts
                    .len()
                    .saturating_mul(std::mem::size_of::<usize>()),
            )
            .saturating_add(
                self.flow
                    .heights()
                    .len()
                    .saturating_mul(std::mem::size_of::<i32>() * 2),
            )
            .saturating_add(std::mem::size_of::<Self>())
    }

    /// Returns `(top_offset, height)` for laid-out `line` (or `None` out of bounds), using the
    /// shared line numbering addressed by [`LineSelection`] and [`FindMatch`].
    pub(crate) fn laid_out_line(&self, line: usize) -> Option<(i32, i32)> {
        let mut above = 0_i32;
        let mut first = 0_usize;
        for block in &self.blocks {
            let past = first.saturating_add(block.lines.len());
            if line < past {
                let index = line - first;
                let top = above
                    .saturating_add(bubble_block_drop())
                    .saturating_add(bubble_text_top())
                    .saturating_add(block.line_offsets.get(index).copied()?);
                return Some((top, block.lines.get(index).map_or(0, |line| line.height)));
            }
            if let Some(activity) = &block.activity_after {
                if line < past.saturating_add(activity.text_lines.len()) {
                    return Some((
                        activity
                            .text_line_top(above.saturating_add(block.block_height), line - past),
                        message_line_height(),
                    ));
                }
                first = past.saturating_add(activity.text_lines.len());
            } else {
                first = past;
            }
            above = above.saturating_add(block.flow_height());
        }
        if let Some(activity) = &self.provider_activity {
            if line < first.saturating_add(activity.text_lines.len()) {
                let above = self.height_above(self.provider_activity_index()?);
                return Some((
                    activity.text_line_top(above, line - first),
                    message_line_height(),
                ));
            }
        }
        None
    }

    pub(crate) fn first_visible_line(&self, scroll: TranscriptScroll) -> Option<usize> {
        let held = self.offset_from_top(scroll);
        let mut above = 0_i32;
        let mut first = 0_usize;
        for block in &self.blocks {
            let text_top = above
                .saturating_add(bubble_block_drop())
                .saturating_add(bubble_text_top());
            let reached = held.saturating_sub(text_top);
            for (index, line) in block.lines.iter().enumerate() {
                let bottom = block
                    .line_offsets
                    .get(index)
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(line.height);
                if bottom > reached {
                    return Some(first + index);
                }
            }
            first = first.saturating_add(block.lines.len());
            if let Some(activity) = &block.activity_after {
                for index in 0..activity.text_lines.len() {
                    if activity
                        .text_line_top(above.saturating_add(block.block_height), index)
                        .saturating_add(message_line_height())
                        > held
                    {
                        return Some(first + index);
                    }
                }
                first = first.saturating_add(activity.text_lines.len());
            }
            above = above.saturating_add(block.flow_height());
        }
        if let Some(activity) = &self.provider_activity {
            let above = self.height_above(self.provider_activity_index()?);
            for index in 0..activity.text_lines.len() {
                if activity
                    .text_line_top(above, index)
                    .saturating_add(message_line_height())
                    > held
                {
                    return Some(first + index);
                }
            }
        }
        None
    }

    /// Scrolls to reveal `line`, intentionally leaving `scroll` unchanged if already clear of both
    /// band edges so keystroke-by-keystroke search does not jump.
    pub(crate) fn revealing(&self, scroll: TranscriptScroll, line: usize) -> TranscriptScroll {
        let Some((top, height)) = self.laid_out_line(line) else {
            return scroll;
        };
        let band = self.band_bottom.saturating_sub(self.band_top);
        let margin = find_reveal_margin().min(band / 4);
        let held = self.offset_from_top(scroll);
        if top >= held.saturating_add(margin)
            && top.saturating_add(height) <= held.saturating_add(band).saturating_sub(margin)
        {
            return scroll;
        }
        // A revealed line is placed a third of the way down rather than
        // against the top edge, so the message it belongs to is read with
        // what was said before it still on screen.
        let wanted = top.saturating_sub((band / 3).max(margin));
        self.scrolled(scroll, wanted.saturating_sub(held))
    }
}
/// Computes y-tops for blocks intersecting `band_top..band_bottom` at `offset_from_end`, keeping
/// edge-crossing blocks so messages taller than the band stay visible.
#[cfg(test)]
pub(crate) fn visible_blocks(
    block_heights: &[i32],
    band_top: i32,
    band_bottom: i32,
    offset_from_end: i32,
) -> Vec<(usize, i32)> {
    ViewportFlow::new(block_heights.iter().copied())
        .visible(band_top, band_bottom, offset_from_end)
        .collect()
}

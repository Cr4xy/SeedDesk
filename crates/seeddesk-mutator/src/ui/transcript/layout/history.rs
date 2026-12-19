//! Whole-conversation navigation, independent of the bounded text window.
use super::super::{cache::markdown::*, cache::pictures::*, style::*, support::*};
use super::{build::*, inlays::*};

pub(crate) struct HistoryLayoutContext {
    pub(crate) sidebar: i32,
    pub(crate) width: i32,
    pub(crate) appearance: seeddesk_ui::appearance::Snapshot,
    pub(crate) font: Font,
    /// Whether the chat's messages are laid out as outside text, as a
    /// Quarantine chat's are: nothing they name is read, and none is folded.
    pub(crate) outside: bool,
}

impl std::fmt::Debug for HistoryLayoutContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryLayoutContext")
            .field("sidebar", &self.sidebar)
            .field("width", &self.width)
            .field("outside", &self.outside)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct HistoryGeometryPart {
    pub(crate) byte: usize,
    pub(crate) end: usize,
    pub(crate) top: i64,
    pub(crate) height: i32,
}

#[derive(Clone, Debug)]
pub(crate) struct HistoryGeometryRow {
    stamp: (u64, usize),
    pub(crate) parts: Vec<HistoryGeometryPart>,
    pub(crate) height: i64,
}

#[derive(Debug)]
pub(crate) struct HistoryNavigation {
    pub(crate) sidebar: i32,
    pub(crate) width: i32,
    appearance: seeddesk_ui::appearance::Snapshot,
    pub(crate) horizon: u64,
    pub(crate) rows: Vec<Arc<HistoryGeometryRow>>,
    pub(crate) offsets: Vec<i64>,
}

impl Drop for HistoryNavigation {
    fn drop(&mut self) {
        if std::thread::current().name() == Some("mutator-history-window") || self.rows.is_empty() {
            return;
        }
        let rows = std::mem::take(&mut self.rows);
        let offsets = std::mem::take(&mut self.offsets);
        // Free large history vectors off the UI/input thread to avoid blocking on chat close.
        let _ = std::thread::Builder::new()
            .name("mutator-history-release".to_owned())
            .spawn(move || drop((rows, offsets)));
    }
}

impl HistoryNavigation {
    pub(crate) fn matches(&self, sidebar: i32, width: i32) -> bool {
        self.sidebar == sidebar
            && self.width == width
            && self.appearance == seeddesk_ui::appearance::current()
    }

    pub(crate) fn total(&self) -> i64 {
        self.offsets.last().copied().unwrap_or(0)
    }

    pub(crate) fn position(&self, offset: i64) -> (crate::HistoryAnchor, i32) {
        let ordinal = self
            .offsets
            .partition_point(|top| *top <= offset)
            .saturating_sub(1)
            .min(self.rows.len().saturating_sub(1));
        let depth = offset
            .saturating_sub(self.offsets.get(ordinal).copied().unwrap_or(0))
            .max(0);
        let part = self
            .rows
            .get(ordinal)
            .and_then(|row| row.parts.iter().rev().find(|part| part.top <= depth));
        (
            crate::HistoryAnchor {
                message: ordinal,
                byte: part.map_or(0, |part| part.byte),
            },
            depth
                .saturating_sub(part.map_or(0, |part| part.top))
                .min(i64::from(i32::MAX)) as i32,
        )
    }

    pub(crate) fn offset(&self, message: usize, byte: usize) -> i64 {
        let top = self
            .offsets
            .get(message)
            .copied()
            .unwrap_or_else(|| self.total());
        let part = self
            .rows
            .get(message)
            .and_then(|row| row.parts.iter().rev().find(|part| part.byte <= byte));
        top.saturating_add(part.map_or(0, |part| {
            let fraction = byte.saturating_sub(part.byte) as f64
                / part.end.saturating_sub(part.byte).max(1) as f64;
            part.top
                .saturating_add((fraction * f64::from(part.height)) as i64)
        }))
    }
}

impl HistoryLayoutContext {
    /// Read bounded portions and retain only numeric measurements.
    /// Unchanged rows keep their measurement across streaming updates.
    pub(crate) fn measure(
        &self,
        path: &Path,
        identity: &str,
        mut index: crate::HistoryIndex,
        is_current: impl Fn() -> bool,
    ) -> Result<crate::HistoryIndex> {
        seeddesk_ui::appearance::adopt(self.appearance.clone());
        if index
            .navigation
            .as_ref()
            .and_then(|navigation| navigation.downcast_ref::<HistoryNavigation>())
            .is_some_and(|navigation| {
                navigation.horizon == index.source_len
                    && navigation.matches(self.sidebar, self.width)
            })
        {
            return Ok(index);
        }
        let first_user = index.first_user_ordinal();
        let old = index
            .navigation
            .take()
            .and_then(|nav| nav.downcast::<HistoryNavigation>().ok())
            .filter(|nav| nav.matches(self.sidebar, self.width));
        let mut rows = Vec::new();
        rows.try_reserve_exact(index.len())
            .context("reserve whole-chat geometry")?;
        let mut pictures = TranscriptPictureCache::default();
        let mut picture_generation = 0_u64;
        let content = self.width.saturating_sub(self.sidebar);
        let bubble = (content * bubble_width_share() / 100).max(180);
        let room = markdown::Room {
            text: bubble.saturating_sub(bubble_text_inset() * 2),
            table: content
                .saturating_sub(bubble_side_margin() * 2)
                .max(bubble)
                .saturating_sub(bubble_text_inset() * 2),
        };
        let mut page: Option<crate::HistoryWindow> = None;
        for ordinal in 0..index.len() {
            anyhow::ensure!(is_current(), "history reader closed");
            let stamp = index.geometry_stamp(ordinal);
            if let Some(row) = old
                .as_ref()
                .and_then(|nav| nav.rows.get(ordinal))
                .filter(|row| row.stamp == stamp)
            {
                rows.push(row.clone());
                continue;
            }
            let mut row = HistoryGeometryRow {
                stamp,
                parts: Vec::new(),
                height: 0,
            };
            let mut byte = 0;
            loop {
                let anchor = crate::HistoryAnchor {
                    message: ordinal,
                    byte,
                };
                if !page.as_ref().is_some_and(|page| {
                    page.contains(anchor) && page.portions[ordinal - page.base].start == byte
                }) {
                    // Later portions start at the requested source boundary,
                    // rather than retaining an overlap already measured here.
                    let requested = crate::HistoryAnchor {
                        message: ordinal,
                        byte: if byte == 0 {
                            0
                        } else {
                            byte.saturating_add(crate::HISTORY_PORTION_BYTES / 2)
                        },
                    };
                    let read = crate::read_indexed_history_window(
                        path,
                        identity,
                        index,
                        requested,
                        &is_current,
                    );
                    index = read
                        .index
                        .context("history measurement lost its source index")?;
                    page = Some(read.outcome?);
                }
                let page = page
                    .as_ref()
                    .context("history measurement has no text page")?;
                let rank = ordinal
                    .checked_sub(page.base)
                    .context("history measurement missed its message")?;
                let message = page
                    .messages
                    .get(rank)
                    .context("history measurement missed its source")?;
                let portion = &page.portions[rank];
                let (source, compact) = history_message_presentation(message);
                // Outside text names no picture, so none is read or decoded.
                if !self.outside {
                    picture_generation = picture_generation.wrapping_add(1);
                    pictures.demand(
                        picture_generation,
                        message_inlay_sources(source).into_iter().filter_map(
                            |(_, item)| match item {
                                MessageInlaySource::Picture(path)
                                | MessageInlaySource::Video(path) => Some(path.to_path_buf()),
                                MessageInlaySource::Widget { .. } => None,
                            },
                        ),
                    );
                    while let Some(path) = pictures.pending_video().map(Path::to_path_buf) {
                        anyhow::ensure!(is_current(), "history reader closed");
                        let drawn = crate::read_transcript_picture(&path);
                        pictures.complete_video(pictures.generation, &path, drawn);
                    }
                }
                let admission = if markdown::LayoutBudget::transcript().try_admit(source) {
                    MessageLayoutAdmission::Rich
                } else {
                    MessageLayoutAdmission::Literal
                };
                let (lines, inlays, shortened) = lay_out_message(
                    source,
                    room,
                    message_text_size(),
                    &self.font,
                    admission,
                    self.outside,
                    &mut pictures,
                );
                let mut layout =
                    MarkdownMessageLayout::from_lines(lines, inlays, shortened || compact);
                if transcript_folds() && !self.outside {
                    layout = layout.folded(FOLDED_MESSAGE_LINES);
                }
                let theme = mutator_theme();
                let spacing = &theme.spacing().transcript;
                let mut height = bubble_text_room()
                    .saturating_add(layout.content_height)
                    .saturating_add(if layout.shortened {
                        theme.metric(spacing.open_message_footer_height)
                    } else {
                        0
                    })
                    .saturating_add(spaced(28));
                if first_user == Some(ordinal)
                    && page.base == 0
                    && portion.start == 0
                    && portion.end == page.lengths[rank]
                    && !transcript_in_pane()
                {
                    height =
                        height.saturating_add(theme.metric(spacing.save_template_footer_height));
                }
                // Every portion of a compact message draws the same one
                // bubble, so the first stands for the whole message.
                let end = if compact {
                    page.lengths[rank]
                } else {
                    portion.end
                };
                row.parts.push(HistoryGeometryPart {
                    byte: portion.start,
                    end,
                    top: row.height,
                    height,
                });
                row.height = row.height.saturating_add(i64::from(height));
                byte = end;
                if byte >= page.lengths[rank] {
                    break;
                }
            }
            rows.push(Arc::new(row));
        }
        let mut offsets = Vec::new();
        offsets
            .try_reserve_exact(rows.len().saturating_add(1))
            .context("reserve whole-chat offsets")?;
        offsets.push(0_i64);
        for row in &rows {
            offsets.push(
                offsets
                    .last()
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(row.height),
            );
        }
        index.navigation = Some(Arc::new(HistoryNavigation {
            sidebar: self.sidebar,
            width: self.width,
            appearance: self.appearance.clone(),
            horizon: index.source_len,
            rows,
            offsets,
        }));
        Ok(index)
    }
}

use super::super::{
    layout::{inlays::*, model::*},
    support::*,
};

/// Cache key for markdown layout; keeps output_scale_bits in case raster/layout coupling differs,
/// font_identity for loaded faces, interface_font for face selection, and style_epoch for
/// typography changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MarkdownLayoutKey {
    pub(in crate::ui::transcript) text_width_limit: i32,
    /// The wider room the same window gives a table, which does not follow
    /// from the text's own limit at every window width.
    pub(in crate::ui::transcript) table_width_limit: i32,
    pub(in crate::ui::transcript) text_size_bits: u32,
    pub(in crate::ui::transcript) output_scale_bits: u32,
    pub(in crate::ui::transcript) font_identity: usize,
    pub(in crate::ui::transcript) interface_font: seeddesk_ui::appearance::theme::FaceKey,
    pub(in crate::ui::transcript) monospace_font: seeddesk_ui::appearance::theme::FaceKey,
    pub(in crate::ui::transcript) chinese_characters: seeddesk_locale::ChineseCharacters,
    /// The language a code block's Copy control is measured in and a chart's
    /// caption is written in.
    pub(in crate::ui::transcript) language: seeddesk_locale::Language,
    pub(in crate::ui::transcript) style_epoch: u32,
    /// Whether the conversation is laid out as outside text
    /// (`markdown::outside_text`), as a Quarantine chat's is: no links,
    /// diagrams or rich items, and hidden characters named.
    pub(in crate::ui::transcript) outside_text: bool,
}

pub(crate) const MARKDOWN_LAYOUT_STYLE_EPOCH: u32 = 3;

#[derive(Clone, Debug)]
pub(crate) struct MarkdownMessageLayout {
    pub(crate) ink_deferred: bool,
    pub(crate) lines: Arc<[markdown::Line]>,
    /// The rich items among those lines, in reading order. A message that
    /// attached no picture and pointed at no widget carries none. Agent
    /// picture bubbles use the same representation as user attachments.
    pub(crate) inlays: Arc<[MessageInlay]>,
    /// Cumulative line heights relative to the first line's top, enabling logarithmic visible-line
    /// lookup without walking giant messages per frame.
    pub(crate) line_offsets: Arc<[i32]>,
    /// Explicit cache state marking compact messages so fallback or projection text changes cannot
    /// silently drop the control to open full source.
    pub(crate) shortened: bool,
    pub(in crate::ui::transcript) content_height: i32,
    pub(in crate::ui::transcript) maximum_line_width: i32,
}

impl MarkdownMessageLayout {
    pub(crate) fn from_lines(
        lines: Vec<markdown::Line>,
        inlays: Vec<MessageInlay>,
        shortened: bool,
    ) -> Self {
        let mut line_offsets = Vec::with_capacity(lines.len());
        let mut content_height = 0_i32;
        let mut maximum_line_width = 0_i32;
        for line in &lines {
            line_offsets.push(content_height);
            content_height = content_height.saturating_add(line.height);
            maximum_line_width = maximum_line_width.max(line.width);
        }
        Self {
            ink_deferred: false,
            lines: lines.into(),
            inlays: inlays.into(),
            line_offsets: line_offsets.into(),
            shortened,
            content_height,
            maximum_line_width,
        }
    }
}

impl MarkdownMessageLayout {
    pub(in crate::ui::transcript) fn without_ink(mut self) -> Self {
        let lines = self
            .lines
            .iter()
            .cloned()
            .map(|mut line| {
                if line.shaped.is_some() {
                    line.shaped = Some(Arc::new(seeddesk_ui::text_layout::LineLayout {
                        source_len: line.text.len(),
                        width: line.width as f32,
                        ..Default::default()
                    }));
                }
                line
            })
            .collect::<Vec<_>>();
        self.lines = lines.into();
        self.ink_deferred = true;
        self
    }

    /// This message cut to its first `lines` lines, marked shortened so its
    /// bubble offers the whole of it through **Open message**. A message no
    /// longer than that is returned as it is.
    pub(crate) fn folded(self, lines: usize) -> Self {
        if self.lines.len() <= lines {
            return self;
        }
        let kept = self.lines[..lines].to_vec();
        let inlays = self
            .inlays
            .iter()
            .filter(|inlay| inlay.line < lines)
            .cloned()
            .collect();
        Self::from_lines(kept, inlays, true)
    }
}

#[derive(Debug)]
pub(crate) struct CachedMarkdownMessage {
    /// The ephemeral publication that supplied this ordinal. Layout-only
    /// progress never changes it, and no source hash or scan validates reuse.
    source_revision: u64,
    admission: MessageLayoutAdmission,
    /// Part of cache identity so ordinary messages matching a compact projection's text never show
    /// Open message.
    compact: bool,
    layout: MarkdownMessageLayout,
    retained_bytes: usize,
    last_used: u64,
}

/// What one cache has done since it was created, which a transcript rebuild
/// compares before and after itself to learn whether it laid out anything new
/// and whether keeping it cost the cache something it already held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MarkdownCacheActivity {
    pub(crate) laid_out: u64,
    pub(crate) evicted: u64,
    /// Constructed projections the cache could not keep at all.
    pub(crate) unretained: u64,
}

/// Keep inexpensive measurements after the rich projection is evicted. The
/// bounded geometry ledger is separate from the line/run/thumbnail cache:
/// giving memory to a different viewport must not shorten older messages.
#[derive(Debug)]
struct CachedMarkdownGeometry {
    source_revision: u64,
    compact: bool,
    content_height: i32,
    maximum_line_width: i32,
    shortened: bool,
    folded_height: i32,
    folded_width: i32,
    folded_shortened: bool,
    last_used: u64,
}

type PictureSources = Vec<(Range<usize>, PathBuf)>;

#[derive(Debug, Default)]
pub(crate) struct TranscriptMarkdownCache {
    key: Option<MarkdownLayoutKey>,
    pub(in crate::ui::transcript) source_revision: u64,
    pub(crate) active: super::active::ActiveMessages,
    costs: HashMap<(u8, usize), markdown::LayoutCost>,
    picture_sources: HashMap<(u8, usize), PictureSources>,
    /// Durable transcript ordinal of recorded[0]; realigns the lane by ordinal when window trimming
    /// or restore shifts message indices.
    recorded_base: usize,
    recorded: Vec<Option<CachedMarkdownMessage>>,
    /// Separate cache lane for unsent queued messages; prevents index misalignment against recorded
    /// on the frame a queued message is sent.
    queued: Vec<Option<CachedMarkdownMessage>>,
    prepared: Vec<Option<CachedMarkdownMessage>>,
    pub(crate) retained_bytes: usize,
    clock: u64,
    activity: MarkdownCacheActivity,
    geometry: HashMap<(u8, usize), CachedMarkdownGeometry>,
    #[cfg(test)]
    pub(crate) layout_misses: usize,
}

impl TranscriptMarkdownCache {
    /// Compare source snapshots only when a producer publishes a revision.
    /// Unchanged ordinals keep their projection; geometry-only builds do no
    /// source comparison at all.
    pub(in crate::ui::transcript) fn preserve_source_keys(
        &mut self,
        revision: u64,
        unchanged: &std::collections::HashSet<(u8, usize)>,
    ) {
        for (kind, base, entries) in [
            (0, self.recorded_base, &mut self.recorded),
            (1, 0, &mut self.queued),
            (2, 0, &mut self.prepared),
        ] {
            for (at, entry) in entries.iter_mut().enumerate() {
                if unchanged.contains(&(kind, base + at)) {
                    if let Some(entry) = entry {
                        entry.source_revision = revision;
                    }
                }
            }
        }
        for (key, geometry) in &mut self.geometry {
            if unchanged.contains(key) {
                geometry.source_revision = revision;
            }
        }
        self.costs.retain(|key, _| unchanged.contains(key));
        self.picture_sources
            .retain(|key, _| unchanged.contains(key));
        self.active.preserve_sources(revision, unchanged);
        self.source_revision = revision;
    }

    pub(crate) fn establish_source_revision(&mut self, revision: u64) {
        if self.source_revision != revision {
            self.costs.clear();
            self.picture_sources.clear();
        }
        self.source_revision = revision;
    }

    pub(crate) fn allocation_bytes(&self) -> usize {
        self.retained_bytes
            .saturating_add(self.structural_bytes())
            .saturating_add(self.active.bytes())
    }

    pub(crate) fn release_history(&mut self) -> usize {
        let active = std::mem::take(&mut self.active);
        let costs = std::mem::take(&mut self.costs);
        let pictures = std::mem::take(&mut self.picture_sources);
        let bytes = self.release();
        self.active = active;
        self.costs = costs;
        self.picture_sources = pictures;
        bytes
    }
    /// Forget how the messages naming the picture or video at `path` were
    /// laid out, once its thumbnail can be drawn or is known to be missing.
    /// Every other message keeps its layout and its measurements. Returns how
    /// many messages name it.
    pub(crate) fn release_picture(&mut self, path: &Path) -> usize {
        let naming: Vec<(u8, usize)> = self
            .picture_sources
            .iter()
            .filter(|(_, sources)| sources.iter().any(|(_, source)| source == path))
            .map(|(key, _)| *key)
            .collect();
        for &(kind, at) in &naming {
            self.geometry.remove(&(kind, at));
            self.active.forget((kind, at));
            let (standing, index) = match kind {
                0 => (
                    MessageStanding::Recorded,
                    at.checked_sub(self.recorded_base),
                ),
                1 => (MessageStanding::Queued, Some(at)),
                _ => (MessageStanding::Prepared, Some(at)),
            };
            if let Some(index) = index {
                self.remove(standing, index);
            }
        }
        naming.len()
    }

    pub(crate) fn release(&mut self) -> usize {
        let released = self.allocation_bytes();
        self.key = None;
        self.recorded_base = 0;
        self.recorded = Vec::new();
        self.queued = Vec::new();
        self.prepared = Vec::new();
        self.retained_bytes = 0;
        self.clock = 0;
        self.geometry = HashMap::new();
        self.active = Default::default();
        self.costs = HashMap::new();
        self.picture_sources = HashMap::new();
        released
    }

    pub(in crate::ui::transcript) fn establish_key(&mut self, key: MarkdownLayoutKey) {
        if self.key != Some(key) {
            self.release_history();
            self.key = Some(key);
        }
    }

    pub(in crate::ui::transcript) fn admit(
        &mut self,
        standing: MessageStanding,
        index: usize,
        source: &str,
        budget: &mut markdown::LayoutBudget,
    ) -> bool {
        let key = self.geometry_key(standing, index);
        let cost = self
            .costs
            .entry(key)
            .or_insert_with(|| markdown::LayoutBudget::cost(source));
        budget.try_admit_cost(*cost)
    }
    pub(in crate::ui::transcript) fn source_pictures(
        &mut self,
        standing: MessageStanding,
        index: usize,
        source: &str,
    ) -> &[(Range<usize>, PathBuf)] {
        // Outside text names no picture: nothing it names is read or decoded.
        if self.key.is_some_and(|key| key.outside_text) {
            return &[];
        }
        let key = self.geometry_key(standing, index);
        self.picture_sources.entry(key).or_insert_with(|| {
            message_inlay_sources(source)
                .into_iter()
                .filter_map(|(span, source)| match source {
                    MessageInlaySource::Picture(path) | MessageInlaySource::Video(path) => {
                        Some((span, path.to_path_buf()))
                    }
                    MessageInlaySource::Widget { .. } => None,
                })
                .collect()
        })
    }
    pub(in crate::ui::transcript) fn begin_active(&mut self) {
        self.active
            .begin(self.source_revision, self.key.expect("Markdown context"));
    }
    pub(in crate::ui::transcript) fn want_active(
        &mut self,
        standing: MessageStanding,
        index: usize,
    ) {
        let key = self.geometry_key(standing, index);
        self.active.want(key);
    }
    pub(in crate::ui::transcript) fn active_literal(
        &mut self,
        standing: MessageStanding,
        index: usize,
        source: &str,
        room: markdown::Room,
        font: &Font,
        deferred: &MarkdownMessageLayout,
    ) -> MarkdownMessageLayout {
        let key = self.geometry_key(standing, index);
        let layout = self.active.project(key, source, room, font, deferred);
        if !Arc::ptr_eq(&layout.lines, &deferred.lines) {
            self.remember_geometry(standing, index, source, false, &layout);
        }
        layout
    }
    pub(in crate::ui::transcript) fn prepare_active(
        &mut self,
        standing: MessageStanding,
        index: usize,
        layout: MarkdownMessageLayout,
        admission: MessageLayoutAdmission,
        font: &Font,
    ) -> MarkdownMessageLayout {
        let key = self.geometry_key(standing, index);
        self.active.prepare_layout(key, layout, admission, font)
    }
    pub(crate) fn active_pending(&self) -> bool {
        self.active.pending()
    }

    pub(in crate::ui::transcript) fn activity(&self) -> MarkdownCacheActivity {
        self.activity
    }

    /// Shifts recorded slots to match new leading ordinal base so dropped messages free space,
    /// prepended restores get empty slots, and retained items stay matched.
    pub(in crate::ui::transcript) fn align_recorded(&mut self, base: usize) {
        if base == self.recorded_base {
            return;
        }
        if base > self.recorded_base {
            let dropped = (base - self.recorded_base).min(self.recorded.len());
            for entry in self.recorded.drain(..dropped).flatten() {
                self.retained_bytes = self.retained_bytes.saturating_sub(entry.retained_bytes);
            }
        } else if !self.recorded.is_empty() {
            let added = self.recorded_base - base;
            let fits = added
                .checked_add(self.recorded.len())
                .is_some_and(|total| total <= crate::MAX_RETAINED_TRANSCRIPT_MESSAGES)
                && self.recorded.try_reserve_exact(added).is_ok();
            if fits {
                self.recorded
                    .splice(0..0, std::iter::repeat_with(|| None).take(added));
            } else {
                for entry in self.recorded.drain(..).flatten() {
                    self.retained_bytes = self.retained_bytes.saturating_sub(entry.retained_bytes);
                }
            }
        }
        self.recorded_base = base;
    }

    /// The admission a projection retained for exactly this message was made
    /// under, without bringing it forward in the eviction order: the rebuild
    /// asks this of every message before it knows which ones it will draw.
    pub(in crate::ui::transcript) fn retained_admission(
        &self,
        standing: MessageStanding,
        index: usize,
        _source: &str,
        compact: bool,
    ) -> Option<MessageLayoutAdmission> {
        if let Some((admission, _)) = self.active.retained(self.geometry_key(standing, index)) {
            return Some(admission);
        }
        self.entries(standing)
            .get(index)
            .and_then(Option::as_ref)
            .filter(|entry| {
                entry.source_revision == self.source_revision && entry.compact == compact
            })
            .map(|entry| entry.admission)
    }

    /// Reuse and touch a complete projection the current viewport asked for.
    pub(in crate::ui::transcript) fn retained_layout(
        &mut self,
        standing: MessageStanding,
        index: usize,
        source: &str,
        compact: bool,
    ) -> Option<MarkdownMessageLayout> {
        self.matching_layout(standing, index, source, compact, true)
    }

    /// Reuse geometry offscreen without bumping LRU order; deferred rows are never cached.
    pub(in crate::ui::transcript) fn offscreen_layout(
        &mut self,
        standing: MessageStanding,
        index: usize,
        source: &str,
        compact: bool,
    ) -> Option<MarkdownMessageLayout> {
        self.matching_layout(standing, index, source, compact, false)
    }

    fn matching_layout(
        &mut self,
        standing: MessageStanding,
        index: usize,
        _source: &str,
        compact: bool,
        touch: bool,
    ) -> Option<MarkdownMessageLayout> {
        if touch {
            if let Some((_, layout)) = self.active.retained(self.geometry_key(standing, index)) {
                return Some(layout);
            }
        }
        let matches = self
            .entries(standing)
            .get(index)
            .and_then(Option::as_ref)
            .is_some_and(|entry| {
                entry.source_revision == self.source_revision && entry.compact == compact
            });
        if !matches {
            self.remove(standing, index);
            return None;
        }
        if touch {
            self.clock = self.clock.saturating_add(1);
            let stamp = self.clock;
            let entry = self.entry_mut(standing, index)?;
            entry.last_used = stamp;
            return Some(entry.layout.clone());
        }
        Some(self.entries(standing).get(index)?.as_ref()?.layout.clone())
    }

    pub(in crate::ui::transcript) fn layout(
        &mut self,
        standing: MessageStanding,
        index: usize,
        source: &str,
        admission: MessageLayoutAdmission,
        compact: bool,
        layout: impl FnOnce() -> (Vec<markdown::Line>, Vec<MessageInlay>, bool),
    ) -> MarkdownMessageLayout {
        if let Some((retained, layout)) = self.active.retained(self.geometry_key(standing, index)) {
            if retained == admission {
                return layout;
            }
        }
        self.clock = self.clock.saturating_add(1);
        let stamp = self.clock;
        let revision = self.source_revision;
        if let Some(entry) = self.entry_mut(standing, index) {
            if entry.source_revision == revision
                && entry.admission == admission
                && entry.compact == compact
            {
                entry.last_used = stamp;
                return entry.layout.clone();
            }
        }
        self.remove(standing, index);

        #[cfg(test)]
        {
            self.layout_misses = self.layout_misses.saturating_add(1);
        }
        self.activity.laid_out = self.activity.laid_out.saturating_add(1);
        let (lines, inlays, shortened) = layout();
        let layout = MarkdownMessageLayout::from_lines(lines, inlays, shortened);
        let layout = if self.active.wants(self.geometry_key(standing, index)) {
            layout
        } else {
            layout.without_ink()
        };
        self.remember_geometry(standing, index, source, compact, &layout);
        let retained_bytes = cached_markdown_message_bytes(0, &layout);
        if retained_bytes > MAX_MARKDOWN_LAYOUT_CACHE_BYTES {
            return self.unretained(standing, index, admission, layout);
        }
        if retained_bytes > MAX_MARKDOWN_LAYOUT_CACHE_BYTES || !self.ensure_slot(standing, index) {
            return self.unretained(standing, index, admission, layout);
        }
        while self
            .retained_bytes
            .saturating_add(retained_bytes)
            .saturating_add(self.structural_bytes())
            > MAX_MARKDOWN_LAYOUT_CACHE_BYTES
        {
            if !self.evict_oldest() {
                return self.unretained(standing, index, admission, layout);
            }
            self.activity.evicted = self.activity.evicted.saturating_add(1);
        }
        let entry = CachedMarkdownMessage {
            source_revision: self.source_revision,
            admission,
            compact,
            layout: layout.clone(),
            retained_bytes,
            last_used: stamp,
        };
        *self.slot_mut(standing, index) = Some(entry);
        self.retained_bytes = self.retained_bytes.saturating_add(retained_bytes);
        layout
    }

    fn geometry_key(&self, standing: MessageStanding, index: usize) -> (u8, usize) {
        match standing {
            MessageStanding::Recorded => (0, self.recorded_base.saturating_add(index)),
            MessageStanding::Queued => (1, index),
            MessageStanding::Prepared => (2, index),
        }
    }

    fn remember_geometry(
        &mut self,
        standing: MessageStanding,
        index: usize,
        _source: &str,
        compact: bool,
        layout: &MarkdownMessageLayout,
    ) {
        use super::super::style::FOLDED_MESSAGE_LINES;
        let key = self.geometry_key(standing, index);
        if !self.geometry.contains_key(&key)
            && self.geometry.len() >= crate::MAX_RETAINED_TRANSCRIPT_MESSAGES
        {
            if let Some(oldest) = self
                .geometry
                .iter()
                .min_by_key(|(_, geometry)| geometry.last_used)
                .map(|(key, _)| *key)
            {
                self.geometry.remove(&oldest);
            }
        }
        if self.geometry.try_reserve(1).is_err() {
            return;
        }
        let folded = layout.lines.iter().take(FOLDED_MESSAGE_LINES);
        let (folded_height, folded_width) = folded.fold((0_i32, 0_i32), |(height, width), line| {
            (height.saturating_add(line.height), width.max(line.width))
        });
        self.geometry.insert(
            key,
            CachedMarkdownGeometry {
                source_revision: self.source_revision,
                compact,
                content_height: layout.content_height,
                maximum_line_width: layout.maximum_line_width,
                shortened: layout.shortened,
                folded_height,
                folded_width,
                folded_shortened: layout.shortened || layout.lines.len() > FOLDED_MESSAGE_LINES,
                last_used: self.clock,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::ui::transcript) fn measured_layout(
        &self,
        standing: MessageStanding,
        index: usize,
        _source: &str,
        compact: bool,
        deferred: &MarkdownMessageLayout,
    ) -> Option<MarkdownMessageLayout> {
        let geometry = self.geometry.get(&self.geometry_key(standing, index))?;
        if geometry.source_revision != self.source_revision || geometry.compact != compact {
            return None;
        }
        let mut layout = deferred.clone();
        let folded = super::super::style::transcript_folds();
        layout.content_height = if folded {
            geometry.folded_height
        } else {
            geometry.content_height
        };
        layout.maximum_line_width = if folded {
            geometry.folded_width
        } else {
            geometry.maximum_line_width
        };
        layout.shortened = if folded {
            geometry.folded_shortened
        } else {
            geometry.shortened
        };
        Some(layout)
    }

    fn unretained(
        &mut self,
        standing: MessageStanding,
        index: usize,
        admission: MessageLayoutAdmission,
        layout: MarkdownMessageLayout,
    ) -> MarkdownMessageLayout {
        let key = self.geometry_key(standing, index);
        if self.active.wants(key) {
            self.active.keep(key, layout.clone(), admission);
        }
        self.activity.unretained = self.activity.unretained.saturating_add(1);
        layout
    }

    fn entries(&self, standing: MessageStanding) -> &[Option<CachedMarkdownMessage>] {
        match standing {
            MessageStanding::Recorded => &self.recorded,
            MessageStanding::Queued => &self.queued,
            MessageStanding::Prepared => &self.prepared,
        }
    }

    fn entries_mut(
        &mut self,
        standing: MessageStanding,
    ) -> &mut Vec<Option<CachedMarkdownMessage>> {
        match standing {
            MessageStanding::Recorded => &mut self.recorded,
            MessageStanding::Queued => &mut self.queued,
            MessageStanding::Prepared => &mut self.prepared,
        }
    }

    fn entry_mut(
        &mut self,
        standing: MessageStanding,
        index: usize,
    ) -> Option<&mut CachedMarkdownMessage> {
        self.entries_mut(standing).get_mut(index)?.as_mut()
    }

    fn remove(&mut self, standing: MessageStanding, index: usize) {
        let removed = self
            .entries_mut(standing)
            .get_mut(index)
            .and_then(Option::take);
        if let Some(removed) = removed {
            self.retained_bytes = self.retained_bytes.saturating_sub(removed.retained_bytes);
        }
    }

    fn ensure_slot(&mut self, standing: MessageStanding, index: usize) -> bool {
        let entries = self.entries_mut(standing);
        if index < entries.len() {
            return true;
        }
        let additional = index.saturating_add(1).saturating_sub(entries.len());
        if entries.try_reserve_exact(additional).is_err() {
            return false;
        }
        entries.resize_with(index.saturating_add(1), || None);
        true
    }

    fn slot_mut(
        &mut self,
        standing: MessageStanding,
        index: usize,
    ) -> &mut Option<CachedMarkdownMessage> {
        &mut self.entries_mut(standing)[index]
    }

    fn structural_bytes(&self) -> usize {
        (self.costs.capacity() * (mem::size_of::<((u8, usize), markdown::LayoutCost)>() + 1))
            .saturating_add(
                self.picture_sources.capacity()
                    * (mem::size_of::<((u8, usize), Vec<(Range<usize>, PathBuf)>)>() + 1),
            )
            .saturating_add(
                self.picture_sources
                    .values()
                    .map(|sources| {
                        sources.capacity() * mem::size_of::<(Range<usize>, PathBuf)>()
                            + sources
                                .iter()
                                .map(|(_, path)| path.as_os_str().len())
                                .sum::<usize>()
                    })
                    .sum::<usize>(),
            )
            .saturating_add(
                self.geometry
                    .capacity()
                    .saturating_mul(mem::size_of::<((u8, usize), CachedMarkdownGeometry)>() + 1),
            )
            .saturating_add(
                mem::size_of::<Option<CachedMarkdownMessage>>().saturating_mul(
                    self.recorded
                        .capacity()
                        .saturating_add(self.queued.capacity())
                        .saturating_add(self.prepared.capacity()),
                ),
            )
    }

    fn evict_oldest(&mut self) -> bool {
        let oldest = [
            MessageStanding::Recorded,
            MessageStanding::Queued,
            MessageStanding::Prepared,
        ]
        .into_iter()
        .flat_map(|standing| {
            self.entries(standing)
                .iter()
                .enumerate()
                .filter_map(move |(index, entry)| {
                    entry
                        .as_ref()
                        .map(|entry| (entry.last_used, standing, index))
                })
        })
        .min_by_key(|(last_used, _, _)| *last_used);
        let Some((_, standing, index)) = oldest else {
            return false;
        };
        self.remove(standing, index);
        true
    }
}

pub(crate) fn cached_markdown_message_bytes(
    source_bytes: usize,
    layout: &MarkdownMessageLayout,
) -> usize {
    layout.lines.iter().fold(
        layout
            .inlays
            .iter()
            .fold(source_bytes, |bytes, inlay| {
                bytes.saturating_add(inlay.retained_bytes())
            })
            .saturating_add(mem::size_of::<markdown::Line>().saturating_mul(layout.lines.len()))
            .saturating_add(mem::size_of::<i32>().saturating_mul(layout.line_offsets.len())),
        |bytes, line| {
            line.runs.iter().fold(
                bytes
                    .saturating_add(
                        line.diagram
                            .as_ref()
                            .map_or(0, |diagram| diagram.retained_bytes()),
                    )
                    .saturating_add(line.text.capacity())
                    .saturating_add(line.shaped.as_ref().map_or(0, |l| {
                        l.glyphs.len() * mem::size_of::<seeddesk_ui::text_layout::PositionedGlyph>()
                            + l.clusters.len() * mem::size_of::<seeddesk_ui::text_layout::Cluster>()
                            + l.carets.len() * mem::size_of::<seeddesk_ui::text_layout::CaretStop>()
                    }))
                    .saturating_add(
                        mem::size_of::<markdown::Run>().saturating_mul(line.runs.capacity()),
                    ),
                |bytes, run| {
                    bytes.saturating_add(run.link.as_ref().map_or(0, |link| link.destination.len()))
                },
            )
        },
    )
}

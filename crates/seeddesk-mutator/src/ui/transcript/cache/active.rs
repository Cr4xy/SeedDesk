//! Active literal paragraphs outlive the historical Markdown cache's budget.
//! Source copying is metered on the window; parsing, shaping and ink indexing
//! use the same bounded paragraph worker as drafts, preedit and field lines.
use super::super::{
    layout::{inlays::*, shaping},
    style::*,
    support::*,
};
use super::markdown::*;
use crate::ui::paint::glyph_bounds;
use std::cell::Cell;

#[derive(Debug)]
pub(crate) struct Payload {
    pub layout: MarkdownMessageLayout,
    indices: HashMap<usize, Arc<glyph_bounds::GlyphBoundsIndex>>,
    pub bytes: usize,
    indexed: bool,
}
/// Rebuild only glyph ink; preserve measured row heights and baselines so picture-tall rows do not
/// shrink.
pub(in crate::ui::transcript) fn restore_ink(
    layout: MarkdownMessageLayout,
    font: &Font,
    room: i32,
) -> MarkdownMessageLayout {
    if !layout.ink_deferred {
        return layout;
    }
    let mut lines = layout.lines.to_vec();
    for line in &mut lines {
        line.shaped = None;
    }
    let shaped = shape_message_lines(font, lines.clone(), &layout.inlays, room, true);
    for (line, shaped) in lines.iter_mut().zip(shaped) {
        // The same paragraph at the same width wraps into the same rows. A
        // row that somehow did not keeps its measured text unshaped, which
        // draws through the plain run path rather than another row's glyphs.
        if line.text == shaped.text {
            line.runs = shaped.runs;
            line.width = shaped.width;
            line.shaped = shaped.shaped;
        }
    }
    MarkdownMessageLayout::from_lines(lines, layout.inlays.to_vec(), layout.shortened)
}
pub(crate) fn prepare(
    request: shaping::MessageRequest,
    cancelled: impl Fn() -> bool,
    report: impl Fn(usize),
) -> Result<Arc<Payload>, String> {
    if cancelled() {
        return Err("obsolete message".into());
    }
    #[cfg(test)]
    let phase = seeddesk_core::clock::measurement();
    let layout = if let Some(layout) = request.layout {
        restore_ink(layout, &request.font, request.room.text)
    } else {
        let (lines, inlays, shortened) = lay_out_message(
            &request.source,
            request.room,
            request.size,
            &request.font,
            MessageLayoutAdmission::Literal,
            request.outside,
            &mut Default::default(),
        );
        MarkdownMessageLayout::from_lines(lines, inlays, shortened)
    };
    #[cfg(test)]
    println!(
        "active projection bytes={} rows={} elapsed={:?}",
        request.source.len(),
        layout.lines.len(),
        seeddesk_core::clock::measured_since(phase)
    );
    #[cfg(test)]
    let phase = seeddesk_core::clock::measurement();
    let mut bytes = cached_markdown_message_bytes(0, &layout);
    report(request.source.capacity() + bytes);
    let mut indices = HashMap::new();
    let mut metrics = HashMap::new();
    for row in layout.lines.iter() {
        let Some(line) = row.shaped.as_ref() else {
            continue;
        };
        let size = row.size;
        if cancelled() {
            return Err("obsolete message".into());
        }
        if line.glyphs.len() <= 4096 {
            continue;
        }
        let mut builder = glyph_bounds::Builder::new(line.clone());
        loop {
            if cancelled() {
                return Err("obsolete message".into());
            }
            let pending = builder
                .advance(4096, |face, glyph| {
                    let m = *metrics
                        .entry((face, glyph, size.to_bits()))
                        .or_insert_with(|| request.font.indexed_metrics(face, glyph, size));
                    glyph_bounds::Rect {
                        left: m.xmin as f32,
                        top: -(m.height as f32) - m.ymin as f32,
                        width: m.width as f32,
                        height: m.height as f32,
                    }
                })
                .map_err(|e| e.to_string())?;
            report(request.source.capacity() + bytes + builder.retained_bytes());
            if !pending {
                break;
            }
        }
        let index = builder.finish().ok_or("unfinished message index")?;
        bytes += index.retained_bytes();
        indices.try_reserve(1).map_err(|e| e.to_string())?;
        indices.insert(Arc::as_ptr(line) as usize, index);
    }
    bytes += indices.capacity()
        * (std::mem::size_of::<(usize, Arc<glyph_bounds::GlyphBoundsIndex>)>() + 1);
    #[cfg(test)]
    println!(
        "active indices={} elapsed={:?}",
        indices.len(),
        seeddesk_core::clock::measured_since(phase)
    );
    Ok(Arc::new(Payload {
        layout,
        indices,
        bytes,
        indexed: true,
    }))
}

type Key = (u8, usize);
struct PaintState {
    key: (Area, u32),
    last: Option<Arc<seeddesk_ui::text_layout::LineLayout>>,
    failed: bool,
    pending: bool,
    visible: bool,
}
struct Entry {
    projection: Option<Arc<[crate::markdown::Line]>>,
    generation: (u64, MarkdownLayoutKey),
    admission: MessageLayoutAdmission,
    copying: String,
    original: Option<Arc<String>>,
    request: Option<shaping::MessageRequest>,
    ticket: Option<shaping::MessageTicket>,
    payload: Option<Arc<Payload>>,
    previous: Option<Arc<Payload>>,
    failed: bool,
}
#[derive(Default)]
pub(crate) struct ActiveMessages {
    entries: HashMap<Key, Entry>,
    wanted: std::collections::HashSet<Key>,
    generation: Option<(u64, MarkdownLayoutKey)>,
    worker: Option<shaping::Worker>,
    permit: usize,
    preparing: Cell<bool>,
    paints: HashMap<usize, PaintState>,
    #[cfg(test)]
    pub next_view_error: Option<String>,
    #[cfg(test)]
    pub view_attempts: usize,
    pub error: Option<String>,
    #[cfg(test)]
    pub submissions: usize,
    #[cfg(test)]
    pub copied: usize,
}
impl std::fmt::Debug for ActiveMessages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveMessages")
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}
impl ActiveMessages {
    pub fn preserve_sources(&mut self, revision: u64, unchanged: &std::collections::HashSet<Key>) {
        for (key, entry) in &mut self.entries {
            if unchanged.contains(key) {
                entry.generation.0 = revision;
            }
        }
    }

    pub fn begin(&mut self, revision: u64, key: MarkdownLayoutKey) {
        self.generation = Some((revision, key));
        self.wanted.clear();
        self.permit = 4096;
        self.preparing.set(false);
        for state in self.paints.values_mut() {
            state.visible = false;
        }
    }
    pub fn want(&mut self, key: Key) {
        self.wanted.insert(key);
    }
    pub fn wants(&self, key: Key) -> bool {
        self.wanted.contains(&key)
    }
    fn retire(&mut self, payload: &Payload) {
        self.paints
            .retain(|line, _| !payload.indices.contains_key(line));
        if let Some(worker) = &self.worker {
            for index in payload.indices.values() {
                worker.views.retire_index(index);
            }
        }
    }
    pub fn forget(&mut self, key: Key) {
        if let Some(entry) = self.entries.remove(&key) {
            for payload in entry.payload.iter().chain(entry.previous.iter()) {
                self.retire(payload);
            }
        }
    }
    pub fn end(&mut self) {
        let obsolete: Vec<_> = self
            .entries
            .keys()
            .filter(|key| !self.wanted.contains(key))
            .copied()
            .collect();
        for key in obsolete {
            if let Some(entry) = self.entries.remove(&key) {
                for payload in entry.payload.iter().chain(entry.previous.iter()) {
                    self.retire(payload);
                }
            }
        }
        if self.entries.is_empty() {
            self.worker = None;
        }
    }
    pub fn bytes(&self) -> usize {
        self.entries
            .values()
            .map(|entry| {
                entry.copying.capacity()
                    + entry.original.as_ref().map_or(0, |s| s.capacity())
                    + entry
                        .request
                        .as_ref()
                        .map_or(0, |request| request.source.capacity())
                    + entry.payload.as_ref().map_or(0, |p| p.bytes)
                    + entry.previous.as_ref().map_or(0, |p| p.bytes)
            })
            .sum::<usize>()
            + self
                .worker
                .as_ref()
                .map_or(0, |w| w.pending_bytes() + w.views.retained_bytes())
            + self.paints.capacity() * (std::mem::size_of::<(usize, PaintState)>() + 1)
            + self
                .paints
                .values()
                .filter_map(|state| state.last.as_ref())
                .map(|line| {
                    line.glyphs.capacity()
                        * std::mem::size_of::<seeddesk_ui::text_layout::PositionedGlyph>()
                })
                .sum::<usize>()
            + self.entries.capacity() * (std::mem::size_of::<(Key, Entry)>() + 1)
            + self.wanted.capacity() * (std::mem::size_of::<Key>() + 1)
    }
    pub fn retained(&self, key: Key) -> Option<(MessageLayoutAdmission, MarkdownMessageLayout)> {
        if !self.wants(key) {
            return None;
        }
        let entry = self.entries.get(&key)?;
        if Some(entry.generation) != self.generation {
            return None;
        }
        entry
            .payload
            .as_ref()
            .or(entry.previous.as_ref())
            .map(|payload| (entry.admission, payload.layout.clone()))
    }
    pub fn keep(
        &mut self,
        key: Key,
        layout: MarkdownMessageLayout,
        admission: MessageLayoutAdmission,
    ) {
        let bytes = cached_markdown_message_bytes(0, &layout);
        if let Some(old) = self.entries.remove(&key) {
            for payload in old.payload.iter().chain(old.previous.iter()) {
                self.retire(payload);
            }
        }
        self.entries.insert(
            key,
            Entry {
                projection: Some(layout.lines.clone()),
                generation: self.generation.expect("active context"),
                admission,
                copying: String::new(),
                original: None,
                request: None,
                ticket: None,
                payload: Some(Arc::new(Payload {
                    layout,
                    indices: HashMap::new(),
                    bytes,
                    indexed: false,
                })),
                previous: None,
                failed: false,
            },
        );
    }
    #[cfg(test)]
    pub(crate) fn wait_for_work(&self) -> Result<(), String> {
        for entry in self.entries.values() {
            if let Some(ticket) = &entry.ticket {
                ticket.wait_ready()?;
            }
        }
        Ok(())
    }
    pub fn project(
        &mut self,
        key: Key,
        source: &str,
        room: crate::markdown::Room,
        font: &Font,
        deferred: &MarkdownMessageLayout,
    ) -> MarkdownMessageLayout {
        let generation = self.generation.expect("active layout context");
        let mut entry = self.entries.remove(&key).unwrap_or_else(|| Entry {
            projection: None,
            generation,
            admission: MessageLayoutAdmission::Literal,
            copying: String::new(),
            original: None,
            request: None,
            ticket: None,
            payload: None,
            previous: None,
            failed: false,
        });
        if entry.generation != generation {
            if let Some(previous) = entry.previous.take() {
                self.retire(&previous);
            }
            let original = (entry.generation.0 == generation.0)
                .then(|| entry.original.take())
                .flatten();
            entry = Entry {
                projection: None,
                generation,
                admission: MessageLayoutAdmission::Literal,
                copying: String::new(),
                original,
                request: None,
                ticket: None,
                previous: entry.payload,
                payload: None,
                failed: false,
            };
        }
        self.poll_entry(&mut entry);
        if entry.payload.is_none() && entry.ticket.is_none() && !entry.failed {
            if entry.request.is_none() && entry.original.is_none() {
                let start = entry.copying.len();
                let mut end = start.saturating_add(self.permit).min(source.len());
                while !source.is_char_boundary(end) {
                    end -= 1;
                }
                match entry.copying.try_reserve(end - start) {
                    Ok(()) => {
                        entry.copying.push_str(&source[start..end]);
                        self.permit -= end - start;
                        #[cfg(test)]
                        {
                            self.copied += end - start;
                        }
                        if end == source.len() {
                            entry.original = Some(Arc::new(std::mem::take(&mut entry.copying)));
                        }
                    }
                    Err(error) => {
                        self.error = Some(error.to_string());
                        entry.failed = true;
                    }
                }
            }
            if entry.request.is_none() {
                if let Some(source) = &entry.original {
                    entry.request = Some(shaping::MessageRequest {
                        source: source.clone(),
                        layout: None,
                        room,
                        size: message_text_size(),
                        font: font.layout_worker_font(),
                        outside: generation.1.outside_text,
                    });
                }
            }
            self.submit_entry(&mut entry);
        }
        self.preparing
            .set(self.preparing.get() || (!entry.failed && entry.payload.is_none()));
        let layout = entry
            .payload
            .as_ref()
            .or(entry.previous.as_ref())
            .map_or_else(|| deferred.clone(), |payload| payload.layout.clone());
        self.entries.insert(key, entry);
        layout
    }
    fn poll_entry(&mut self, entry: &mut Entry) {
        if let Some(ticket) = &entry.ticket {
            if let Some(result) = ticket.poll() {
                entry.ticket = None;
                match result {
                    Ok(payload) => {
                        if let Some(previous) = entry.previous.take() {
                            self.retire(&previous);
                        }
                        entry.payload = Some(payload);
                    }
                    Err(shaping::OverlayError::Obsolete) => {
                        entry.copying = String::new();
                    }
                    Err(shaping::OverlayError::Failed(error)) => {
                        self.error = Some(error);
                        entry.failed = true;
                    }
                }
            }
        }
    }
    fn submit_entry(&mut self, entry: &mut Entry) {
        if let Some(request) = entry.request.take() {
            if self.worker.is_none() {
                match shaping::Worker::new() {
                    Ok(worker) => self.worker = Some(worker),
                    Err(error) => {
                        self.error = Some(error.to_string());
                        entry.failed = true;
                    }
                }
            }
            if let Some(worker) = &self.worker {
                match shaping::submit_message(&worker.views, request) {
                    Ok(ticket) => {
                        entry.ticket = Some(ticket);
                        #[cfg(test)]
                        {
                            self.submissions += 1;
                        }
                    }
                    Err(request) => entry.request = Some(*request),
                }
            }
        }
    }
    /// Rich parsing stays in the existing admitted path. Only ink indexing
    /// consumes these already shaped immutable lines on the paragraph owner.
    pub fn prepare_layout(
        &mut self,
        key: Key,
        layout: MarkdownMessageLayout,
        admission: MessageLayoutAdmission,
        font: &Font,
    ) -> MarkdownMessageLayout {
        if !self.wants(key)
            || (!layout.ink_deferred
                && !layout.lines.iter().any(|line| {
                    line.shaped
                        .as_ref()
                        .is_some_and(|line| line.glyphs.len() > 4096)
                }))
        {
            return layout;
        }
        let generation = self.generation.expect("active context");
        let matches = self.entries.get(&key).is_some_and(|entry| {
            entry.generation == generation
                && entry.admission == admission
                && entry
                    .projection
                    .as_ref()
                    .is_some_and(|lines| Arc::ptr_eq(lines, &layout.lines))
        });
        if !matches {
            self.keep(key, layout.clone(), admission);
        }
        let mut entry = self.entries.remove(&key).expect("active layout");
        self.poll_entry(&mut entry);
        if entry
            .payload
            .as_ref()
            .is_some_and(|p| p.layout.ink_deferred)
            && layout
                .lines
                .iter()
                .map(|line| line.text.len())
                .sum::<usize>()
                <= 4096
        {
            let restored = restore_ink(layout.clone(), font, generation.1.text_width_limit);
            entry.payload = Some(Arc::new(Payload {
                bytes: cached_markdown_message_bytes(0, &restored),
                layout: restored,
                indices: HashMap::new(),
                indexed: true,
            }));
        }
        if entry.payload.as_ref().is_some_and(|p| !p.indexed) && !entry.failed {
            entry.previous = entry.payload.take();
            entry.request = Some(shaping::MessageRequest {
                source: Arc::default(),
                layout: Some(layout.clone()),
                room: crate::markdown::Room {
                    text: generation.1.text_width_limit,
                    table: generation.1.table_width_limit,
                },
                size: message_text_size(),
                font: font.layout_worker_font(),
                outside: generation.1.outside_text,
            });
        }
        if !entry.failed {
            self.submit_entry(&mut entry);
        }
        self.preparing
            .set(self.preparing.get() || (!entry.failed && entry.payload.is_none()));
        let result = entry.payload.as_ref().map_or(layout, |p| p.layout.clone());
        self.entries.insert(key, entry);
        result
    }
    pub fn pending(&self) -> bool {
        self.preparing.get()
            || self
                .paints
                .values()
                .any(|state| state.visible && state.pending)
    }
    #[cfg(test)]
    pub(crate) fn wait_for_view(&self) -> Result<(), String> {
        self.worker
            .as_ref()
            .ok_or("missing active worker")?
            .views
            .wait_for_view()
    }
    #[cfg(test)]
    pub(crate) fn disconnect_worker(&mut self) {
        self.worker
            .as_mut()
            .expect("active owner")
            .disconnect_for_test();
    }
    pub fn paint(
        &mut self,
        line: &crate::markdown::Line,
        area: Area,
        scale: f32,
    ) -> Option<Arc<seeddesk_ui::text_layout::LineLayout>> {
        let line = line.shaped.as_ref()?;
        if line.glyphs.len() <= 4096 {
            return None;
        }
        let identity = Arc::as_ptr(line) as usize;
        let index = self
            .entries
            .values()
            .flat_map(|entry| entry.payload.iter().chain(entry.previous.iter()))
            .find_map(|payload| payload.indices.get(&identity));
        let Some(index) = index else {
            return Some(Arc::default());
        };
        let views = &self.worker.as_ref()?.views;
        let key = (area, scale.to_bits());
        let state = self.paints.entry(identity).or_insert(PaintState {
            key,
            last: None,
            failed: false,
            pending: false,
            visible: true,
        });
        state.visible = true;
        if state.key != key {
            state.key = key;
            state.failed = false;
        }
        if !state.failed {
            #[cfg(test)]
            {
                self.view_attempts += 1;
            }
            let result = {
                #[cfg(test)]
                if let Some(error) = self.next_view_error.take() {
                    Err(error)
                } else {
                    views.paint_view(index, area, 2.0 / scale)
                }
                #[cfg(not(test))]
                {
                    views.paint_view(index, area, 2.0 / scale)
                }
            };
            match result {
                Ok((view, pending)) => {
                    if let Some(view) = view {
                        state.last = Some(view.line.clone());
                    }
                    state.pending = pending;
                }
                Err(error) => {
                    state.failed = true;
                    state.pending = false;
                    self.error = Some(error);
                }
            }
        }
        // This fallback belongs to this immutable full line only. Selection
        // and caret consumers retain that full line, never this ink subset.
        Some(state.last.clone().unwrap_or_default())
    }
}

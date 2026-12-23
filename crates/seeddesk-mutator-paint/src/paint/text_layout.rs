//! Mutator adapter for shared shaping. Derived geometry and masks have bounded
//! working sets; source bytes belong to the editor or retained transcript.
use super::*;
use seeddesk_ui::appearance::theme::FaceKey;
use seeddesk_ui::text_layout::{self, fonts, FaceId, FontFace, LineLayout};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Layouts {
    entries: VecDeque<(FaceKey, u32, String, Arc<LineLayout>)>,
    bytes: usize,
    editors: VecDeque<EditorLayout>,
    frame: u64,
    painted: bool,
    scope: Option<(u64, u64)>,
    worker: Option<crate::shaping::Worker>,
    paint_pending: bool,
    error: Option<String>,
    preferred_han: Option<&'static str>,
}
impl Layouts {
    /// Drop every retained line and editor layout once the person chooses
    /// other forms for Chinese characters, as eviction would.
    fn follow_preferred_han(&mut self) -> Option<&'static str> {
        let preferred = preferred_han();
        if self.preferred_han != preferred {
            self.preferred_han = preferred;
            self.entries.clear();
            self.bytes = 0;
            self.editors.clear();
        }
        preferred
    }
}
fn preferred_han() -> Option<&'static str> {
    seeddesk_locale::presentation::chinese_characters().shaping_language()
}
fn shaping_language() -> text_layout::Language<'static> {
    text_layout::Language {
        declared: None,
        preferred_han: preferred_han(),
    }
}
struct EditorLayout {
    key: (u64, FaceKey, u32),
    owner: usize,
    frame: u64,
    stepped: u64,
    line: Arc<LineLayout>,
    payload: Option<Arc<crate::shaping::FieldLine>>,
    previous: Option<Arc<crate::shaping::FieldLine>>,
    copying: String,
    original: Option<Arc<String>>,
    ticket: Option<crate::shaping::LineTicket>,
    failed: bool,
    complete: bool,
    paint: Option<EditorPaint>,
}
#[derive(Clone)]
struct EditorPaint {
    index: usize,
    key: (Area, u32),
    last: Option<Arc<LineLayout>>,
    failed: bool,
    #[cfg(any(test, feature = "test-support"))]
    attempts: usize,
}
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_LINES: usize = 256;
static THEME_SHAPES: [OnceLock<Option<FontFace<'static>>>; Face::DRAWN.len()] =
    [const { OnceLock::new() }; Face::DRAWN.len()];
/// A face the theme or the person sets text in, parsed once for the process.
/// Monospace faces stand among them because the Mutator sets code
/// ([`Font::code`]); the theme sets only code in them.
pub(super) fn theme_shape(face: Face) -> Option<&'static FontFace<'static>> {
    let bytes = face
        .proportional_bytes()
        .or_else(|| face.monospace_bytes())?;
    THEME_SHAPES[face.drawn_index()?]
        .get_or_init(|| FontFace::from_bytes(fonts::identity(bytes, 0), bytes, 0))
        .as_ref()
}

static CODE_SHAPE: OnceLock<Option<text_layout::OwnedFace>> = OnceLock::new();
/// DejaVu Sans Mono, the face code is set in wherever neither the theme nor
/// the person chose another monospace face, shared by every [`Font::code`]
/// so any font can draw a glyph a code line was shaped with.
fn code_face() -> Option<&'static text_layout::OwnedFace> {
    CODE_SHAPE
        .get_or_init(|| {
            text_layout::OwnedFace::new(
                seeddesk_ui::appearance::MonospaceFont::Regular
                    .bytes()
                    .into(),
                0,
            )
        })
        .as_ref()
}
pub(super) fn code_shape() -> text_layout::OwnedFace {
    code_face().expect("the bundled monospace face").clone()
}

impl Font {
    #[cfg(any(test, feature = "test-support"))]
    pub fn disconnect_editor_worker_for_test(&self) {
        let mut cache = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        if cache.worker.is_none() {
            cache.worker = Some(crate::shaping::Worker::new().unwrap());
        }
        cache.worker.as_mut().unwrap().disconnect_for_test();
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn retains_editor(&self, editor: &seeddesk_ui::text_edit::Editor) -> bool {
        let cache = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .editors
            .iter()
            .any(|entry| entry.key.0 == editor.content_key())
            || cache.entries.iter().any(|entry| entry.2 == editor.text())
    }
    pub fn shape_identity(&self) -> FaceId {
        self.shape.id()
    }
    pub fn begin_editor_frame(&self, scope: Option<(u64, u64)>) {
        let mut cache = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        if cache.scope != scope {
            if let Some(worker) = &cache.worker {
                worker.cancel();
            }
            cache.error = None;
            cache.scope = scope;
        }
        cache.frame = cache.frame.wrapping_add(1);
        cache.painted = false;
        cache.paint_pending = false;
    }
    pub fn begin_editor_paint(&self) {
        self.layouts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .painted = true;
    }
    pub fn end_editor_frame(&self) {
        let mut cache = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        if cache.painted {
            let frame = cache.frame;
            if let Some(worker) = &cache.worker {
                for entry in cache.editors.iter().filter(|entry| entry.frame != frame) {
                    for payload in entry.payload.iter().chain(entry.previous.iter()) {
                        if let Some(index) = &payload.index {
                            worker.views.retire_index(index);
                        }
                    }
                }
            }
            cache.editors.retain(|entry| entry.frame == frame);
        }
    }
    pub fn editor_work_owner(&self) -> std::io::Result<Arc<crate::shaping::Views>> {
        let mut cache = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        if cache.worker.is_none() {
            cache.worker = Some(crate::shaping::Worker::new()?);
        }
        Ok(cache.worker.as_ref().expect("layout owner").views.clone())
    }
    pub fn editor_layout_pending(&self) -> bool {
        let cache = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        cache.paint_pending
            || cache
                .editors
                .iter()
                .any(|entry| !entry.failed && !entry.complete)
    }
    pub fn take_editor_error(&self) -> Option<String> {
        self.layouts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .error
            .take()
    }
    pub fn editor_snapshot(
        &self,
        editor: &seeddesk_ui::text_edit::Editor,
    ) -> Option<Option<Arc<String>>> {
        let cache = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .editors
            .iter()
            .find(|entry| entry.key.0 == editor.content_key() && editor.text().len() > 4096)
            .map(|entry| entry.original.clone())
    }
    pub fn editor_layout(
        &self,
        editor: &seeddesk_ui::text_edit::Editor,
        size: f32,
    ) -> Arc<LineLayout> {
        use crate::shaping;
        let key = (editor.content_key(), self.chosen_face_key(), size.to_bits());
        let mut cache = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        cache.follow_preferred_han();
        let frame = cache.frame;
        let index = if let Some(index) = cache.editors.iter().position(|entry| entry.key == key) {
            index
        } else {
            let owner = std::ptr::from_ref(editor) as usize;
            let (previous, previous_paint) = cache
                .editors
                .iter()
                .rev()
                .find(|entry| entry.owner == owner && entry.key.1 == key.1 && entry.key.2 == key.2)
                .map(|entry| {
                    (
                        entry.payload.as_ref().or(entry.previous.as_ref()).cloned(),
                        entry.paint.clone(),
                    )
                })
                .unwrap_or_default();
            while cache.editors.len() >= 4 {
                cache.editors.pop_front();
            }
            cache.editors.push_back(EditorLayout {
                key,
                owner,
                frame,
                stepped: u64::MAX,
                line: previous
                    .as_ref()
                    .map_or_else(Arc::default, |payload| payload.line.clone()),
                previous,
                payload: None,
                copying: String::new(),
                original: None,
                ticket: None,
                failed: false,
                complete: false,
                paint: previous_paint,
            });
            cache.editors.len() - 1
        };
        let mut entry = cache.editors.remove(index).expect("editor layout");
        entry.frame = frame;
        if entry.stepped != frame && !entry.failed && !entry.complete {
            entry.stepped = frame;
            if editor.text().len() <= 4096 {
                entry.line = Arc::new(self.shape_fixed(editor.text(), size, key.1.face));
                // Small source geometry is cheap, immutable and active too.
                entry.complete = true;
                entry.previous = None;
            } else {
                if let Some(ticket) = &entry.ticket {
                    if let Some(result) = ticket.poll() {
                        entry.ticket = None;
                        match result {
                            Ok(payload) => {
                                entry.line = payload.line.clone();
                                entry.payload = Some(payload);
                                entry.complete = true;
                                entry.previous = None;
                            }
                            Err(shaping::OverlayError::Obsolete) => {}
                            Err(shaping::OverlayError::Failed(error)) => {
                                entry.failed = true;
                                cache.error = Some(error);
                                entry.copying = String::new();
                                entry.original = None;
                            }
                        }
                    }
                }
                if entry.payload.is_none() && entry.ticket.is_none() && !entry.failed {
                    if entry.original.is_none() {
                        let start = entry.copying.len();
                        let mut end = (start + 4096).min(editor.text().len());
                        while !editor.text().is_char_boundary(end) {
                            end -= 1;
                        }
                        match entry.copying.try_reserve(end - start) {
                            Ok(()) => {
                                entry.copying.push_str(&editor.text()[start..end]);
                                if end == editor.text().len() {
                                    entry.original =
                                        Some(Arc::new(std::mem::take(&mut entry.copying)));
                                }
                            }
                            Err(error) => {
                                entry.failed = true;
                                entry.copying = String::new();
                                cache.error = Some(error.to_string());
                            }
                        }
                    }
                    if let Some(source) = &entry.original {
                        if cache.worker.is_none() {
                            match shaping::Worker::new() {
                                Ok(worker) => cache.worker = Some(worker),
                                Err(error) => {
                                    entry.failed = true;
                                    cache.error = Some(error.to_string());
                                }
                            }
                        }
                        if let Some(worker) = &cache.worker {
                            if let Ok(ticket) = worker.views.line(shaping::LineRequest {
                                source: source.clone(),
                                size,
                                face: key.1.face,
                                font: self.layout_worker_font(),
                            }) {
                                entry.ticket = Some(ticket);
                            }
                        }
                    }
                }
            }
        }
        let line = entry.line.clone();
        cache.editors.push_back(entry);
        line
    }
    pub fn editor_paint_line(
        &self,
        editor: &seeddesk_ui::text_edit::Editor,
        size: f32,
        area: Area,
        left: i32,
        baseline: i32,
        scale: f32,
    ) -> Arc<LineLayout> {
        let line = self.editor_layout(editor, size);
        let mut cache = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        let face_key = self.chosen_face_key();
        let Some(entry) = cache.editors.iter().position(|entry| {
            entry.key.0 == editor.content_key()
                && entry.key.1 == face_key
                && entry.key.2 == size.to_bits()
        }) else {
            return line;
        };
        let Some(index) = cache.editors[entry]
            .payload
            .as_ref()
            .or(cache.editors[entry].previous.as_ref())
            .and_then(|payload| payload.index.clone())
        else {
            return line;
        };
        let Some(views) = cache.worker.as_ref().map(|worker| worker.views.clone()) else {
            return line;
        };
        let area = Area {
            x: area.x - left,
            y: area.y - baseline,
            width: area.width,
            height: area.height,
        };
        let key = (area, scale.to_bits());
        let identity = Arc::as_ptr(&index) as usize;
        let mut state = cache.editors[entry]
            .paint
            .take()
            .filter(|state| state.index == identity)
            .unwrap_or(EditorPaint {
                index: identity,
                key,
                last: None,
                failed: false,
                #[cfg(any(test, feature = "test-support"))]
                attempts: 0,
            });
        if state.key != key {
            state.key = key;
            state.failed = false;
        }
        if !state.failed {
            #[cfg(any(test, feature = "test-support"))]
            {
                state.attempts += 1;
            }
            match views.paint_view(&index, area, 2.0 / scale) {
                Ok((view, pending)) => {
                    cache.paint_pending |= pending;
                    if let Some(view) = view {
                        state.last = Some(view.line.clone());
                    }
                }
                Err(error) => {
                    state.failed = true;
                    cache.error = Some(error);
                }
            }
        }
        let paint = state.last.clone().unwrap_or_default();
        cache.editors[entry].paint = Some(state);
        paint
    }
    pub fn shape_fixed(&self, text: &str, size: f32, chosen: Face) -> LineLayout {
        let bundled = self.active_bundle_face();
        let mut faces = Vec::new();
        if let Some(face) = bundled.as_ref().and_then(text_layout::OwnedFace::face) {
            faces.push(face);
        }
        if let Some(face) = theme_shape(chosen) {
            if faces.first().map(|f| f.id) != Some(face.id) {
                faces.push(face.clone());
            }
        }
        if let Some(face) = self.shape.face() {
            if !faces.iter().any(|f| f.id == face.id) {
                faces.push(face);
            }
        }
        faces.extend(fonts::fallbacks());
        text_layout::shape_line(
            text,
            &faces,
            size,
            text_layout::Direction::Auto,
            shaping_language(),
        )
    }
    /// A private work owner shares immutable face metadata, while its derived
    /// caches and captured theme choice stay independent of the UI thread.
    pub fn layout_worker_font(&self) -> Self {
        Self::of_worker(self.shape.clone(), self.role, self.active_bundle_face())
    }
    pub fn paragraph_line(
        &self,
        paragraph: &text_layout::Paragraph,
        source: Range<usize>,
        size: f32,
        chosen: Face,
        objects: &[(char, f32)],
    ) -> Option<LineLayout> {
        let bundled = self.active_bundle_face();
        let mut faces = Vec::new();
        if let Some(face) = bundled.as_ref().and_then(text_layout::OwnedFace::face) {
            faces.push(face);
        }
        if let Some(face) = theme_shape(chosen) {
            if faces.first().map(|f| f.id) != Some(face.id) {
                faces.push(face.clone());
            }
        }
        let own = self.shape.face()?;
        if !faces.iter().any(|f| f.id == own.id) {
            faces.push(own);
        }
        faces.extend(fonts::fallbacks());
        let mut line = paragraph.shape_range(source.clone(), &faces, size, shaping_language())?;
        // This adapter's row consumers address bytes relative to their retained
        // source range. Rebase once; the source bytes themselves remain exact.
        for glyph in &mut line.glyphs {
            glyph.source.start -= source.start;
            glyph.source.end -= source.start;
        }
        for cluster in &mut line.clusters {
            cluster.source.start -= source.start;
            cluster.source.end -= source.start;
        }
        for caret in &mut line.carets {
            caret.caret.byte -= source.start;
        }
        line.source_len = source.len();
        Some(place_objects(&paragraph.text()[source], line, objects))
    }
    pub fn layout_line(&self, text: &str, size: f32) -> Arc<LineLayout> {
        let bundled = self.active_bundle_face();
        let chosen = FaceKey {
            face: seeddesk_ui::appearance::face(self.role),
            bundle: bundled.as_ref().map(text_layout::OwnedFace::id),
        };
        let mut cache = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        let preferred_han = cache.follow_preferred_han();
        if let Some((_, _, _, line)) = cache.entries.iter().find(|(face, px, source, _)| {
            *face == chosen && *px == size.to_bits() && source == text
        }) {
            return line.clone();
        }
        let mut faces = Vec::new();
        if let Some(face) = bundled.as_ref().and_then(text_layout::OwnedFace::face) {
            faces.push(face);
        }
        if let Some(face) = theme_shape(chosen.face) {
            if faces.first().map(|f| f.id) != Some(face.id) {
                faces.push(face.clone());
            }
        }
        if let Some(face) = self.shape.face() {
            if !faces.iter().any(|f| f.id == face.id) {
                faces.push(face);
            }
        }
        faces.extend(fonts::fallbacks());
        let line = Arc::new(text_layout::shape_line(
            text,
            &faces,
            size,
            text_layout::Direction::Auto,
            text_layout::Language {
                declared: None,
                preferred_han,
            },
        ));
        let bytes = text.len()
            + line.glyphs.capacity() * std::mem::size_of::<text_layout::PositionedGlyph>()
            + line.clusters.capacity() * std::mem::size_of::<text_layout::Cluster>()
            + line.carets.capacity() * std::mem::size_of::<text_layout::CaretStop>();
        if bytes <= MAX_BYTES {
            while cache.entries.len() >= MAX_LINES || cache.bytes + bytes > MAX_BYTES {
                if let Some((_, _, source, removed)) = cache.entries.pop_front() {
                    cache.bytes -= source.len()
                        + removed.glyphs.capacity()
                            * std::mem::size_of::<text_layout::PositionedGlyph>()
                        + removed.clusters.capacity() * std::mem::size_of::<text_layout::Cluster>()
                        + removed.carets.capacity() * std::mem::size_of::<text_layout::CaretStop>();
                } else {
                    break;
                }
            }
            cache.bytes += bytes;
            cache
                .entries
                .push_back((chosen, size.to_bits(), text.into(), line.clone()));
        }
        line
    }
    /// Inline attachments occupy their source cluster's visual slot. Their
    /// actual payload is unchanged and never enters the font/glyph caches.
    pub fn layout_objects(
        &self,
        text: &str,
        size: f32,
        objects: &[(char, f32)],
    ) -> Arc<LineLayout> {
        let original = self.layout_line(text, size);
        if objects.is_empty() {
            return original;
        }
        let widths: std::collections::HashMap<_, _> = objects.iter().copied().collect();
        if !text.chars().any(|c| widths.contains_key(&c)) {
            return original;
        }
        Arc::new(place_objects(text, (*original).clone(), objects))
    }
    pub(super) fn resolve_bundled_face(&self, id: FaceId) -> Option<text_layout::OwnedFace> {
        if seeddesk_ui::appearance::TrustedSurface::active() {
            return None;
        }
        self.active_bundle_face()
            .filter(|bundled| bundled.id() == id)
            .or_else(|| seeddesk_ui::appearance::theme::cached_bundle_face_by_id(id))
    }

    fn with_builtin_indexed_face<T>(
        &self,
        id: FaceId,
        f: impl FnOnce(&FontFace<'_>) -> T,
    ) -> Option<T> {
        if id == self.shape.id() {
            return self.shape.face().map(|face| f(&face));
        }
        if let Some(face) = fonts::face(id) {
            return Some(f(face));
        }
        if let Some(code) = code_face().filter(|code| code.id() == id) {
            return code.face().map(|face| f(&face));
        }
        for chosen in Face::DRAWN {
            if let Some(face) = theme_shape(chosen).filter(|face| face.id == id) {
                return Some(f(face));
            }
        }
        None
    }

    pub fn indexed_metrics(&self, face: FaceId, glyph: u16, size: f32) -> GlyphMetrics {
        self.run(size).indexed(face, glyph)
    }

    #[cfg(test)]
    pub(super) fn measure_indexed(&self, face: FaceId, glyph: u16, size: f32) -> GlyphMetrics {
        let bundled = self.resolve_bundled_face(face);
        self.measure_indexed_resolved(face, bundled.as_ref(), glyph, size)
    }

    pub(super) fn measure_indexed_resolved(
        &self,
        face: FaceId,
        bundled: Option<&text_layout::OwnedFace>,
        glyph: u16,
        size: f32,
    ) -> GlyphMetrics {
        // Bounds are shared with indexed rasterization; no coverage allocation
        // is needed once the engine's metrics adapter is available.
        let measure = |face: &FontFace<'_>| {
            let Some(m) = face.glyph_metrics(glyph, size) else {
                return GlyphMetrics::default();
            };
            GlyphMetrics {
                xmin: m.left,
                ymin: -m.top - m.height,
                width: m.width as usize,
                height: m.height as usize,
                advance_width: m.advance,
            }
        };
        match bundled {
            Some(bundled) => bundled.face().map(|face| measure(&face)),
            None => self.with_builtin_indexed_face(face, measure),
        }
        .unwrap_or_default()
    }
    pub fn rasterize_indexed(
        &self,
        face: FaceId,
        glyph: u16,
        size: f32,
    ) -> (GlyphMetrics, Arc<[u8]>) {
        let (metrics, bitmap, _) = self.rasterize_indexed_colored(face, glyph, size);
        (metrics, bitmap)
    }
    /// Coverage and, for a colour glyph such as an emoji, its own
    /// premultiplied RGBA over the same box.
    pub fn rasterize_indexed_colored(
        &self,
        face: FaceId,
        glyph: u16,
        size: f32,
    ) -> (GlyphMetrics, Arc<[u8]>, super::glyph_cache::GlyphColor) {
        let bundled = self.resolve_bundled_face(face);
        let cache_face = if bundled.is_some() {
            GlyphFace::Bundled(face.0)
        } else {
            GlyphFace::BuiltIn(face.0)
        };
        self.rasters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_rasterize_colored((cache_face, glyph, size.to_bits()), || {
                let mask = match bundled.as_ref() {
                    Some(bundled) => bundled
                        .face()
                        .and_then(|f| text_layout::raster::rasterize(&f, glyph, size)),
                    None => self
                        .with_builtin_indexed_face(face, |f| {
                            text_layout::raster::rasterize(f, glyph, size)
                        })
                        .flatten(),
                };
                let Some(mask) = mask else {
                    return (GlyphMetrics::default(), Vec::new(), None);
                };
                let metrics = GlyphMetrics {
                    xmin: mask.left,
                    ymin: -mask.top - mask.height,
                    width: mask.width as usize,
                    height: mask.height as usize,
                    advance_width: mask.advance,
                };
                (metrics, mask.mask, mask.color)
            })
    }
}

fn place_objects(text: &str, mut line: LineLayout, objects: &[(char, f32)]) -> LineLayout {
    if objects.is_empty() {
        return line;
    }
    let mut order: Vec<_> = (0..line.clusters.len()).collect();
    order.sort_by(|a, b| line.clusters[*a].x.total_cmp(&line.clusters[*b].x));
    let widths: std::collections::HashMap<_, _> = objects.iter().copied().collect();
    let mut shifts = vec![0.0; line.clusters.len()];
    let mut object_clusters = vec![false; line.clusters.len()];
    let mut shift = 0.0;
    for index in order {
        let cluster = &mut line.clusters[index];
        shifts[index] = shift;
        cluster.x += shift;
        if let Some(width) = text
            .get(cluster.source.clone())
            .and_then(|s| s.chars().next())
            .and_then(|c| widths.get(&c))
        {
            object_clusters[index] = true;
            shift += *width - cluster.width;
            cluster.width = *width;
        }
    }
    let mut logical: Vec<_> = (0..line.clusters.len()).collect();
    logical.sort_unstable_by_key(|i| line.clusters[*i].source.start);
    let mut glyph_order: Vec<_> = (0..line.glyphs.len()).collect();
    glyph_order.sort_unstable_by_key(|i| line.glyphs[*i].source.start);
    let mut removed = vec![false; line.glyphs.len()];
    let mut cluster = 0;
    for glyph in glyph_order {
        let byte = line.glyphs[glyph].source.start;
        while cluster < logical.len() && line.clusters[logical[cluster]].source.end <= byte {
            cluster += 1;
        }
        if let Some(index) = logical.get(cluster) {
            line.glyphs[glyph].x += shifts[*index];
            removed[glyph] = object_clusters[*index];
        }
    }
    let mut at = 0;
    line.glyphs.retain(|_| {
        let keep = !removed[at];
        at += 1;
        keep
    });
    line.width += shift;
    line.rebuild_carets();
    line
}
/// Horizontal pan keeps a visual caret on screen while preserving the full
/// immutable line, including bidi paragraph direction and byte clusters.
pub fn editor_pan(
    font: &Font,
    editor: &seeddesk_ui::text_edit::Editor,
    size: f32,
    room: f32,
) -> f32 {
    let line = font.editor_layout(editor, size);
    line_pan(&line, editor, room)
}
fn line_pan(line: &LineLayout, editor: &seeddesk_ui::text_edit::Editor, room: f32) -> f32 {
    let x = line.caret_x(editor.caret_position()).unwrap_or(0.0);
    (x - room.max(1.0) + 2.0)
        .max(0.0)
        .min((line.width - room.max(1.0) + 2.0).max(0.0))
}
pub fn editor_hit(
    font: &Font,
    editor: &seeddesk_ui::text_edit::Editor,
    size: f32,
    room: f32,
    x: f32,
) -> seeddesk_ui::text_layout::Caret {
    font.editor_layout(editor, size)
        .hit_test(x + editor_pan(font, editor, size, room))
}
#[allow(clippy::too_many_arguments)]
pub fn paint_editor(
    canvas: &mut Canvas<'_>,
    font: &Font,
    editor: &seeddesk_ui::text_edit::Editor,
    area: Area,
    baseline: i32,
    size: f32,
    color: Color,
    caret_visible: bool,
) {
    crate::international::record_row(crate::international::RowPaint {
        source_ptr: editor.text().as_ptr() as usize,
        editor_id: std::ptr::from_ref(editor) as usize,
        source: 0..editor.text().len(),
        area,
        left: area.x,
        baseline,
        size,
        color,
        wrapped: false,
        line_height: area.height,
        layout: Some(font.editor_layout(editor, size)),
    });
    let line = font.editor_layout(editor, size);
    let pan = editor_pan(font, editor, size, area.width as f32);
    let left = area.x - pan.round() as i32;
    let paint = font.editor_paint_line(editor, size, area, left, baseline, canvas.scale);
    paint_editor_line(
        canvas,
        font,
        editor,
        area,
        baseline,
        size,
        color,
        caret_visible,
        &line,
        &paint,
        left,
    );
}
/// Credentials use the shared shaper temporarily, without retaining source,
/// an editor payload or a painted composition row.
#[allow(clippy::too_many_arguments)]
pub fn paint_editor_uncached(
    canvas: &mut Canvas<'_>,
    font: &Font,
    editor: &seeddesk_ui::text_edit::Editor,
    area: Area,
    baseline: i32,
    size: f32,
    color: Color,
    caret_visible: bool,
) {
    let line = font.shape_fixed(
        editor.text(),
        size,
        seeddesk_ui::appearance::face(font.role),
    );
    let left = area.x - line_pan(&line, editor, area.width as f32).round() as i32;
    paint_editor_line(
        canvas,
        font,
        editor,
        area,
        baseline,
        size,
        color,
        caret_visible,
        &line,
        &line,
        left,
    );
}
pub fn editor_hit_uncached(
    font: &Font,
    editor: &seeddesk_ui::text_edit::Editor,
    size: f32,
    room: f32,
    x: f32,
) -> seeddesk_ui::text_layout::Caret {
    let line = font.shape_fixed(
        editor.text(),
        size,
        seeddesk_ui::appearance::face(font.role),
    );
    line.hit_test(x + line_pan(&line, editor, room))
}
#[allow(clippy::too_many_arguments)]
fn paint_editor_line(
    canvas: &mut Canvas<'_>,
    font: &Font,
    editor: &seeddesk_ui::text_edit::Editor,
    area: Area,
    baseline: i32,
    size: f32,
    color: Color,
    caret_visible: bool,
    line: &LineLayout,
    paint: &LineLayout,
    left: i32,
) {
    let marks = crate::skins::looks::field_marks();
    canvas.clipped(area, |canvas| {
        if let Some(selection) = editor.selection() {
            for rectangle in line.selection_rectangles(selection) {
                crate::skins::on(canvas).field_selection(
                    Area {
                        x: left + rectangle.x.round() as i32,
                        y: area.y,
                        width: rectangle.width.ceil() as i32,
                        height: area.height,
                    },
                    &marks,
                );
            }
        }
        super::draw_layout(
            canvas,
            font,
            left,
            baseline,
            paint,
            0..line.source_len,
            size,
            color,
            Default::default(),
            area.y,
            area.y + area.height,
        );
        if caret_visible {
            let caret = Area {
                x: left + line.caret_x(editor.caret_position()).unwrap_or(0.0).round() as i32,
                y: area.y,
                width: crate::caret_width(),
                height: area.height,
            };
            crate::skins::on(canvas).field_caret(caret, &marks);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_ui::text_edit::Editor;

    #[test]
    fn international_field_view_failure_keeps_ink_and_retries_changed_view() {
        seeddesk_test_seal::seal_test!();
        let font = crate::test_support::test_font();
        let editor = Editor::with_text("a".repeat(4200));
        let area = Area {
            x: 0,
            y: 0,
            width: 200,
            height: 32,
        };
        // Two admission passes assemble the source. Wait on the actual reply,
        // leaving the ordinary editor_layout path to adopt its payload.
        for _ in 0..2 {
            font.begin_editor_frame(None);
            let _ = font.editor_layout(&editor, 16.0);
        }
        {
            let cache = font.layouts.lock().unwrap();
            cache.editors[0]
                .ticket
                .as_ref()
                .unwrap()
                .wait_ready()
                .unwrap();
        }
        font.begin_editor_frame(None);
        let _ = font.editor_paint_line(&editor, 16.0, area, 0, 24, 1.0);
        let views = font.editor_work_owner().unwrap();
        views.wait_for_view().unwrap();
        font.begin_editor_frame(None);
        let settled = font.editor_paint_line(&editor, 16.0, area, 0, 24, 1.0);
        assert!(!settled.glyphs.is_empty());
        assert!(settled.glyphs.len() < 4096);
        assert!(!font.editor_layout_pending());
        let (index, key) = {
            let cache = font.layouts.lock().unwrap();
            let entry = &cache.editors[0];
            (
                entry
                    .payload
                    .as_ref()
                    .unwrap()
                    .index
                    .as_ref()
                    .unwrap()
                    .clone(),
                entry.paint.as_ref().unwrap().key,
            )
        };
        views.fail_view_for_test(&index, key.0, 2.0, "field viewport failure".into());
        font.begin_editor_frame(None);
        let failed = font.editor_paint_line(&editor, 16.0, area, 0, 24, 1.0);
        assert!(Arc::ptr_eq(&settled, &failed));
        assert_eq!(
            font.take_editor_error().as_deref(),
            Some("field viewport failure")
        );
        assert!(!font.editor_layout_pending());
        let attempts = {
            let cache = font.layouts.lock().unwrap();
            let state = cache.editors[0].paint.as_ref().unwrap();
            assert!(state.failed);
            state.attempts
        };
        for _ in 0..3 {
            font.begin_editor_frame(None);
            let repeated = font.editor_paint_line(&editor, 16.0, area, 0, 24, 1.0);
            assert!(Arc::ptr_eq(&settled, &repeated));
            assert!(font.take_editor_error().is_none());
            assert!(!font.editor_layout_pending());
            assert_eq!(
                font.layouts.lock().unwrap().editors[0]
                    .paint
                    .as_ref()
                    .unwrap()
                    .attempts,
                attempts
            );
        }
        let changed = Area { width: 300, ..area };
        font.begin_editor_frame(None);
        let _ = font.editor_paint_line(&editor, 16.0, changed, 0, 24, 1.0);
        views.wait_for_view().unwrap();
        font.begin_editor_frame(None);
        let recovered = font.editor_paint_line(&editor, 16.0, changed, 0, 24, 1.0);
        assert!(recovered.glyphs.len() > settled.glyphs.len());
        assert!(!font.editor_layout_pending());
        assert!(font.take_editor_error().is_none());
        let cache = font.layouts.lock().unwrap();
        assert!(!cache.editors[0].paint.as_ref().unwrap().failed);
        assert!(Arc::ptr_eq(
            &index,
            cache.editors[0]
                .payload
                .as_ref()
                .unwrap()
                .index
                .as_ref()
                .unwrap()
        ));
    }

    #[test]
    fn mutator_font_uses_bundled_theme_font_and_keeps_trusted_surface_strictly_original() {
        use seeddesk_ui::appearance::theme::bundle::{
            BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA,
        };
        use seeddesk_ui::appearance::theme::{
            bundle_assets, repository, Published, Theme, ThemeName,
        };
        use seeddesk_ui::appearance::{self, Accent, Snapshot, TrustedSurface};

        let home = std::env::temp_dir().join(format!(
            "seeddesk-mutator-paint-font-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let mut custom_bytes = fonts::orbitron_bytes().to_vec();
        custom_bytes.extend_from_slice(b"MUTO");
        let sha = bundle_assets::sha256_hex(&custom_bytes);
        let bundle_root = repository::bundle_dir(&home, "demo", "mutfont", commit);
        std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        std::fs::write(bundle_root.join("assets/ui.ttf"), &custom_bytes).unwrap();

        let reference = repository::reference("demo", "mutfont").unwrap();
        let mut theme = Theme::original();
        theme.name = reference.clone();
        theme.label = "MutFont".into();
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: vec![BundleAsset {
                id: "ui-font".into(),
                kind: BundleAssetKind::Font,
                path: "assets/ui.ttf".into(),
                sha256: sha,
                max_bytes: custom_bytes.len() as u64,
            }],
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts {
                interface: Some("ui-font".into()),
                heading: None,
                display: None,
                monospace: None,
            },
        });
        let previous_available = repository::available();
        let previous_home = repository::bundle_home();
        let mut next = (*previous_available).clone();
        next.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(theme.clone()),
        });
        repository::adopt_available(Arc::new(next));
        repository::adopt_bundle_home(Some(home.clone()));

        let font = crate::test_support::test_font();
        let mut snap = Snapshot::default();
        snap.preferences.theme = ThemeName::new(&reference).unwrap();
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: theme.clone(),
        }));
        appearance::adopt(snap);

        let bundle_id = font
            .chosen_face_key()
            .bundle
            .expect("mutator font resolves bundled theme face");
        let line = font.layout_line("12345", 16.0);
        assert!(line.glyphs.iter().all(|g| g.face == bundle_id));
        let (metrics, bitmap) = font.rasterize_indexed(bundle_id, line.glyphs[0].glyph, 16.0);
        assert!(metrics.width > 0 && bitmap.iter().any(|&a| a != 0));

        // Detached layout worker captures the bundled face cleanly.
        let worker_font = font.layout_worker_font();
        let worker_line = worker_font.shape_fixed("12345", 16.0, Face::Original);
        assert!(worker_line.glyphs.iter().all(|g| g.face == bundle_id));

        // Protected surfaces (TrustedSurface / Mutator decision cards) MUST
        // stay strictly Original and never read bundled glyph rasters even if
        // a forged bundled entry shares the built-in face's exact FaceId.
        assert!(fonts::is_bundle_face_id(bundle_id));
        let builtin_id = font.shape.id();
        assert!(!fonts::is_bundle_face_id(builtin_id));
        let glyph_a = font.shape.glyph_index('A').expect("built-in 'A' glyph");
        let forged_metrics = GlyphMetrics {
            xmin: 77,
            ymin: 88,
            width: 1,
            height: 1,
            advance_width: 999.0,
        };
        let _ = font.rasters.lock().unwrap().get_or_rasterize_colored(
            (
                GlyphFace::Bundled(builtin_id.0),
                glyph_a,
                16.0_f32.to_bits(),
            ),
            || (forged_metrics, vec![0xaa], None),
        );
        {
            let _trusted = TrustedSurface::enter();
            let (trusted_metrics, trusted_bitmap) =
                font.rasterize_indexed(builtin_id, glyph_a, 16.0);
            assert_ne!(trusted_metrics.xmin, 77);
            assert_ne!(&*trusted_bitmap, &[0xaa]);
            assert!(font.chosen_face_key().bundle.is_none());
            let trusted_line = font.layout_line("12345", 16.0);
            assert!(trusted_line.glyphs.iter().all(|g| g.face != bundle_id));
            let trusted_worker = font.layout_worker_font();
            let trusted_worker_line = trusted_worker.shape_fixed("12345", 16.0, Face::Original);
            assert!(trusted_worker_line
                .glyphs
                .iter()
                .all(|g| g.face != bundle_id));
            // Even a pre-captured worker font cannot leak bundled fonts inside TrustedSurface.
            let guarded = worker_font.shape_fixed("12345", 16.0, Face::Original);
            assert!(guarded.glyphs.iter().all(|g| g.face != bundle_id));
        }

        appearance::adopt(Snapshot::default());
        repository::adopt_bundle_home(previous_home);
        repository::adopt_available(previous_available);
        let _ = std::fs::remove_dir_all(&home);
    }
}

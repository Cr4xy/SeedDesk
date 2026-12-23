//! Viewport preparation over the shared immutable layout. One window owns one
//! coalesced worker; painting never builds or searches a large glyph index.
use seeddesk_ui::text_layout::{
    visibility::{Builder, GlyphBoundsIndex, Rect},
    FaceId, LineLayout, OwnedFace,
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Condvar, Mutex},
    thread::JoinHandle,
};

const SMALL: usize = 128;
const SLICE: usize = 256;
const HISTORY_ROWS: usize = 32;
const HISTORY_BYTES: usize = 8 * 1024 * 1024;
const ZERO_RECT: Rect = Rect {
    left: 0.0,
    top: 0.0,
    width: 0.0,
    height: 0.0,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct Key {
    line: usize,
    size: i32,
    bold: bool,
    slanted: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct View {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}
impl View {
    fn rectangle(self) -> Rect {
        Rect {
            left: self.x as f32,
            top: self.y as f32,
            width: self.width as f32,
            height: self.height as f32,
        }
    }
}
struct Request {
    key: Key,
    id: u64,
    line: Arc<LineLayout>,
    view: View,
    faces: Vec<OwnedFace>,
}
struct Reply {
    key: Key,
    id: u64,
    indices: Result<Arc<[usize]>, Failure>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Failure {
    Cancelled,
    Allocation,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Stage {
    Bounds,
    Query,
}
fn allocated<T>(result: Result<T, std::collections::TryReserveError>) -> Result<T, Failure> {
    result.map_err(|_| Failure::Allocation)
}
struct Entry {
    key: Key,
    id: u64,
    line: Arc<LineLayout>,
    view: View,
    indices: Option<Arc<[usize]>>,
    small: Option<Arc<GlyphBoundsIndex>>,
    seen: u64,
}
impl Entry {
    /// Whether the worker prepares this row, and keeps an index of it.
    fn large(&self) -> bool {
        self.line.glyphs.len() > SMALL
    }
    fn bytes(&self) -> usize {
        line_bytes(&self.line)
            + self
                .indices
                .as_ref()
                .map_or(0, |v| v.len() * std::mem::size_of::<usize>())
            + self.small.as_ref().map_or(0, |v| v.retained_bytes())
    }
}
fn line_bytes(line: &LineLayout) -> usize {
    line.glyphs.capacity() * std::mem::size_of::<seeddesk_ui::text_layout::PositionedGlyph>()
        + line.clusters.capacity() * std::mem::size_of::<seeddesk_ui::text_layout::Cluster>()
        + line.carets.capacity() * std::mem::size_of::<seeddesk_ui::text_layout::CaretStop>()
}

#[derive(Default)]
struct Mailbox {
    stopped: bool,
    prune: bool,
    current: HashMap<Key, u64>,
    requests: VecDeque<Request>,
    replies: VecDeque<Reply>,
    wake: crate::wake::Wake,
}
impl Mailbox {
    fn prune_stale(&mut self) {
        let Self {
            current,
            requests,
            replies,
            ..
        } = self;
        requests.retain(|request| state_current(current, request));
        replies.retain(|reply| current.get(&reply.key) == Some(&reply.id));
    }
}
type Shared = Arc<(Mutex<Mailbox>, Condvar)>;

/// The same preparation engine is driven directly by deterministic tests and
/// by the window's worker. Its cache includes retained geometry and admits one
/// active oversized row without keeping oversized historical rows beside it.
#[derive(Default)]
struct Engine {
    rows: VecDeque<(Key, Arc<GlyphBoundsIndex>)>,
    #[cfg(test)]
    builds: usize,
    #[cfg(test)]
    examined: usize,
    #[cfg(test)]
    denied: Option<Stage>,
}
impl Engine {
    fn permit(&mut self, _stage: Stage) -> Result<(), Failure> {
        #[cfg(test)]
        if self.denied == Some(_stage) {
            self.denied = None;
            return allocated(Vec::<u8>::new().try_reserve(usize::MAX));
        }
        Ok(())
    }
    fn index(
        &mut self,
        request: &Request,
        current: &impl Fn() -> bool,
    ) -> Result<Arc<GlyphBoundsIndex>, Failure> {
        if let Some(at) = self.rows.iter().position(|(key, _)| *key == request.key) {
            let row = self.rows.remove(at).unwrap();
            let index = row.1.clone();
            self.rows.push_back(row);
            return Ok(index);
        }
        let faces: HashMap<FaceId, _> =
            request.faces.iter().map(|face| (face.id(), face)).collect();
        let mut metrics = HashMap::new();
        let mut builder = Builder::new(request.line.clone());
        let mut next = 0;
        loop {
            if !current() {
                return Err(Failure::Cancelled);
            }
            self.permit(Stage::Bounds)?;
            let remaining = allocated(builder.advance(SLICE, |face, glyph| {
                let positioned = &request.line.glyphs[next];
                next += 1;
                let base = *metrics.entry((face, glyph)).or_insert_with(|| {
                    faces
                        .get(&face)
                        .and_then(|face| face.glyph_metrics(glyph, request.key.size as f32))
                });
                // Match the mask's quantized device size and the painter's
                // rounding. Include antialias and synthetic style overhang.
                let bounds = base.map_or(ZERO_RECT, |m| {
                    if m.width == 0 || m.height == 0 {
                        return ZERO_RECT;
                    }
                    let (low, high) = if request.key.slanted {
                        let top = (positioned.y.round() as i32).saturating_add(m.top);
                        let first = top.saturating_neg() / 5;
                        let last = top.saturating_add(m.height - 1).saturating_neg() / 5;
                        (first.min(last) as f32, first.max(last) as f32)
                    } else {
                        (0.0, 0.0)
                    };
                    Rect {
                        left: m.left as f32 + low - 1.5,
                        top: m.top as f32 - 1.5,
                        width: m.width as f32 + high - low
                            + 3.0
                            + u8::from(request.key.bold) as f32,
                        height: m.height as f32 + 3.0,
                    }
                });
                if metrics.len() >= 4096 {
                    metrics.clear();
                }
                bounds
            }))?;
            if !remaining {
                break;
            }
        }
        if !current() {
            return Err(Failure::Cancelled);
        }
        let index = builder
            .finish()
            .expect("all immutable glyphs were admitted");
        #[cfg(test)]
        {
            self.builds += 1;
        }
        let bytes = index.retained_bytes() + line_bytes(&request.line);
        while !self.rows.is_empty()
            && (self.rows.len() >= HISTORY_ROWS
                || self
                    .rows
                    .iter()
                    .map(|(_, v)| v.retained_bytes() + line_bytes(v.line()))
                    .sum::<usize>()
                    .saturating_add(bytes)
                    > HISTORY_BYTES)
        {
            self.rows.pop_front();
        }
        self.rows.push_back((request.key, index.clone()));
        Ok(index)
    }
    fn prepare(&mut self, request: &Request, current: impl Fn() -> bool) -> Option<Reply> {
        let indices = self
            .index(request, &current)
            .and_then(|index| self.query(&index, request.view, &current));
        if indices.as_ref().err() == Some(&Failure::Cancelled) {
            return None;
        }
        Some(Reply {
            key: request.key,
            id: request.id,
            indices,
        })
    }
    fn query(
        &mut self,
        index: &Arc<GlyphBoundsIndex>,
        view: View,
        current: &impl Fn() -> bool,
    ) -> Result<Arc<[usize]>, Failure> {
        let mut query = index.query(view.rectangle(), 0.0);
        loop {
            if !current() {
                return Err(Failure::Cancelled);
            }
            self.permit(Stage::Query)?;
            if !allocated(query.advance(SLICE))? {
                break;
            }
        }
        #[cfg(test)]
        {
            self.examined += query.examined();
        }
        Ok(query
            .finish()
            .expect("the immutable viewport query finished")
            .into())
    }
}

/// Visible rows keep their Arcs and completed indices above historical count/byte budgets until
/// end_frame retires invisible rows.
/// The worker retains one oversized index, and completed visible results avoid rebuilding it on
/// idle paint.
pub(crate) struct Owner {
    shared: Shared,
    worker: Option<JoinHandle<()>>,
    entries: VecDeque<Entry>,
    next_id: u64,
    frame: u64,
    in_frame: bool,
    small: Engine,
    failed: bool,
    /// A row the worker keeps an index of left the window since it was last told.
    retired: bool,
    #[cfg(test)]
    manual: Engine,
    #[cfg(test)]
    prunes: usize,
}
impl Owner {
    pub fn new() -> Result<Self, String> {
        let shared: Shared = Arc::new((Mutex::new(Mailbox::default()), Condvar::new()));
        let worker = if cfg!(test) {
            None
        } else {
            let mailbox = shared.clone();
            Some(
                std::thread::Builder::new()
                    .name("notepad-paint".into())
                    .spawn(move || {
                        let mut engine = Engine::default();
                        loop {
                            let request = {
                                let (lock, wake) = &*mailbox;
                                let mut state = lock.lock().unwrap();
                                while !state.stopped && !state.prune && state.requests.is_empty() {
                                    state = wake.wait(state).unwrap();
                                }
                                if state.stopped {
                                    return;
                                }
                                if state.prune {
                                    engine
                                        .rows
                                        .retain(|(key, _)| state.current.contains_key(key));
                                    state.prune = false;
                                }
                                if state.requests.is_empty() {
                                    continue;
                                }
                                state.requests.pop_front().unwrap()
                            };
                            let current = || {
                                let state = mailbox.0.lock().unwrap();
                                !state.stopped
                                    && state.current.get(&request.key) == Some(&request.id)
                            };
                            if let Some(reply) = engine.prepare(&request, current) {
                                let mut state = mailbox.0.lock().unwrap();
                                if !state.stopped
                                    && state.current.get(&reply.key) == Some(&reply.id)
                                {
                                    state.replies.push_back(reply);
                                    let wake = state.wake.clone();
                                    drop(state);
                                    wake.ring();
                                }
                            }
                        }
                    })
                    .map_err(|error| error.to_string())?,
            )
        };
        Ok(Self {
            shared,
            worker,
            entries: VecDeque::new(),
            next_id: 0,
            frame: 0,
            in_frame: false,
            small: Engine::default(),
            failed: false,
            retired: false,
            #[cfg(test)]
            manual: Engine::default(),
            #[cfg(test)]
            prunes: 0,
        })
    }
    /// What the worker rings once a row it was asked for is ready.
    pub fn set_wake(&self, wake: crate::wake::Wake) {
        self.shared.0.lock().unwrap().wake = wake;
    }
    /// A frame that repaints only a part of the window says nothing about the rows elsewhere in
    /// it, so it belongs to the last whole frame and retires nothing.
    pub fn begin_frame(&mut self, whole: bool) {
        if whole {
            self.frame = self.frame.wrapping_add(1);
        }
        self.in_frame = true;
    }
    pub fn end_frame(&mut self, whole: bool) {
        self.in_frame = false;
        if !whole {
            return;
        }
        let (frame, mut retired) = (self.frame, self.retired);
        self.entries.retain(|entry| {
            let kept = entry.seen == frame;
            retired |= !kept && entry.large();
            kept
        });
        self.small
            .rows
            .retain(|(key, _)| self.entries.iter().any(|entry| entry.key == *key));
        // The worker holds nothing of the ordinary rows, so a window of those alone never
        // takes its lock or wakes it.
        if !std::mem::take(&mut self.retired) && !retired {
            return;
        }
        #[cfg(test)]
        {
            self.prunes += 1;
        }
        let mut state = self.shared.0.lock().unwrap();
        state
            .current
            .retain(|key, _| self.entries.iter().any(|entry| entry.key == *key));
        state.prune_stale();
        state.prune = true;
        self.shared.1.notify_one();
    }
    fn query_small(&mut self, index: &Arc<GlyphBoundsIndex>, view: View) -> Arc<[usize]> {
        self.small.query(index, view, &|| true).unwrap_or_else(|_| {
            self.failed = true;
            Arc::from([])
        })
    }
    /// A cache hit neither scans glyphs nor searches the spatial index. A
    /// changed large viewport only replaces the queued request for this row.
    pub fn visible(
        &mut self,
        line: &Arc<LineLayout>,
        size: i32,
        bold: bool,
        slanted: bool,
        view: View,
        faces: impl FnOnce() -> Vec<OwnedFace>,
    ) -> Option<Arc<[usize]>> {
        let key = Key {
            line: Arc::as_ptr(line) as usize,
            size,
            bold,
            slanted,
        };
        if let Some(at) = self.entries.iter().position(|entry| entry.key == key) {
            let mut entry = self.entries.remove(at).unwrap();
            entry.seen = self.frame;
            if entry.view == view {
                let answer = entry.indices.clone();
                self.entries.push_back(entry);
                return answer;
            }
            if let Some(index) = &entry.small {
                entry.indices = Some(self.query_small(index, view));
                entry.view = view;
                let answer = entry.indices.clone();
                self.entries.push_back(entry);
                return answer;
            }
            self.shared.0.lock().unwrap().current.remove(&key);
        }
        self.next_id = self.next_id.wrapping_add(1);
        let request = Request {
            key,
            id: self.next_id,
            line: line.clone(),
            view,
            faces: faces(),
        };
        let (indices, small) = if line.glyphs.len() <= SMALL {
            match self.small.index(&request, &|| true) {
                Ok(index) => (Some(self.query_small(&index, view)), Some(index)),
                Err(_) => {
                    self.failed = true;
                    (Some(Arc::from([])), None)
                }
            }
        } else {
            (None, None)
        };
        let entry = Entry {
            key,
            id: request.id,
            line: line.clone(),
            view,
            indices: indices.clone(),
            small,
            seen: self.frame,
        };
        let bytes = entry.bytes();
        let mut evicted = Vec::new();
        while !self.entries.is_empty()
            && (self.entries.len() >= HISTORY_ROWS
                || self
                    .entries
                    .iter()
                    .map(Entry::bytes)
                    .sum::<usize>()
                    .saturating_add(bytes)
                    > HISTORY_BYTES)
        {
            let Some(at) = self
                .entries
                .iter()
                .position(|entry| !self.in_frame || entry.seen != self.frame)
            else {
                break;
            };
            let old = self.entries.remove(at).unwrap();
            if old.large() {
                evicted.push(old.key);
            }
        }
        self.retired |= !evicted.is_empty();
        if entry.large() || !evicted.is_empty() {
            let mut state = self.shared.0.lock().unwrap();
            for old in evicted {
                state.current.remove(&old);
            }
            state.prune_stale();
            if entry.large() {
                state.current.insert(key, request.id);
                state.requests.retain(|old| old.key != key);
                state.requests.push_back(request);
                self.shared.1.notify_one();
            }
        }
        self.entries.push_back(entry);
        indices
    }
    pub fn pending(&self) -> bool {
        self.entries.iter().any(|entry| entry.indices.is_none())
    }
    pub fn poll(&mut self) -> bool {
        if !self.pending() {
            return false;
        }
        let replies: Vec<_> = self.shared.0.lock().unwrap().replies.drain(..).collect();
        let mut changed = false;
        for reply in replies {
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| entry.key == reply.key && entry.id == reply.id)
            {
                entry.indices = Some(reply.indices.unwrap_or_else(|_| {
                    self.failed = true;
                    Arc::from([])
                }));
                changed = true;
            }
        }
        changed
    }
    pub fn take_failure(&mut self) -> bool {
        std::mem::take(&mut self.failed)
    }
    #[cfg(test)]
    pub fn deny_next(&mut self, stage: Stage) {
        self.manual.denied = Some(stage);
    }
    #[cfg(test)]
    pub fn finish_pending(&mut self) {
        self.manual
            .rows
            .retain(|(key, _)| self.shared.0.lock().unwrap().current.contains_key(key));
        loop {
            let request = self.shared.0.lock().unwrap().requests.pop_front();
            let Some(request) = request else {
                break;
            };
            if self.shared.0.lock().unwrap().current.get(&request.key) != Some(&request.id) {
                continue;
            }
            if let Some(reply) = self.manual.prepare(&request, || true) {
                self.shared.0.lock().unwrap().replies.push_back(reply);
            }
        }
        self.poll();
    }
    /// How often the worker was told that rows it indexed are gone.
    #[cfg(test)]
    pub fn prunes(&self) -> usize {
        self.prunes
    }
    #[cfg(test)]
    pub fn counts(&self) -> (usize, usize) {
        (
            self.small.builds + self.manual.builds,
            self.small.examined + self.manual.examined,
        )
    }
}
fn state_current(current: &HashMap<Key, u64>, request: &Request) -> bool {
    current.get(&request.key) == Some(&request.id)
}
impl Drop for Owner {
    fn drop(&mut self) {
        {
            let mut state = self.shared.0.lock().unwrap();
            state.stopped = true;
            state.requests.clear();
            self.shared.1.notify_one();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

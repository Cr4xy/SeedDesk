//! Final paragraph shaping belongs to a cancellable work owner. The source
//! snapshot is assembled by bounded UI work; a worker never borrows an editor.
use crate::events::mpsc;
use crate::paint::{glyph_bounds, Area, Font};
use seeddesk_ui::appearance::theme::Face;
use seeddesk_ui::text_layout::{Direction, LineLayout, Paragraph};
use std::ops::Range;
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    Arc,
};

pub struct Request {
    pub source: String,
    pub origin: usize,
    pub size: f32,
    pub width: f32,
    pub face: Face,
    pub objects: Vec<(char, f32)>,
    pub heights: Vec<(char, i32)>,
    pub font: Font,
}

pub struct Analysis {
    source: Arc<str>,
    paragraphs: Vec<Arc<Paragraph>>,
    bytes: usize,
}
impl Analysis {
    pub fn retained_bytes(&self) -> usize {
        self.bytes
    }
    fn calculate_bytes(&self) -> usize {
        let source_shared = self.paragraphs.iter().any(|paragraph| {
            paragraph.text().as_ptr() == self.source.as_ptr()
                && paragraph.text().len() == self.source.len()
        });
        self.paragraphs
            .iter()
            .map(|paragraph| paragraph.retained_bytes())
            .sum::<usize>()
            + self.paragraphs.capacity() * std::mem::size_of::<Arc<Paragraph>>()
            + if source_shared { 0 } else { self.source.len() }
    }
}
impl std::fmt::Debug for Analysis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParagraphAnalysis")
            .field("bytes", &self.retained_bytes())
            .finish()
    }
}

#[derive(Debug)]
pub struct Rows {
    pub source: Arc<str>,
    pub origin: usize,
    pub lines: Vec<Range<usize>>,
    pub layouts: Vec<Arc<LineLayout>>,
    pub indices: Vec<Option<Arc<glyph_bounds::GlyphBoundsIndex>>>,
    pub analysis: Arc<Analysis>,
    pub paragraph_starts: Vec<usize>,
    pub heights: Vec<i32>,
    pub object_positions: Vec<Arc<[(char, f32)]>>,
    pub snapshot: Arc<Snapshot>,
    pub cheap: Vec<bool>,
    bytes: usize,
}
impl Rows {
    pub fn retained_bytes(&self) -> usize {
        self.bytes
    }
}
#[derive(Debug)]
pub struct Snapshot {
    pub source: Arc<str>,
    pub origin: usize,
    pub lines: Vec<Range<usize>>,
    pub layouts: Vec<Arc<LineLayout>>,
    pub indices: Vec<Option<Arc<glyph_bounds::GlyphBoundsIndex>>>,
    pub heights: Vec<i32>,
    pub object_positions: Vec<Arc<[(char, f32)]>>,
    metadata_bytes: usize,
    payload_bytes: usize,
}
impl Snapshot {
    pub fn retained_bytes(&self, payload: bool) -> usize {
        if payload {
            self.payload_bytes
        } else {
            self.metadata_bytes
        }
    }
    fn calculate_bytes(&self, payload: bool) -> usize {
        use std::mem::size_of;
        let metadata = size_of::<Self>()
            + self.lines.capacity() * size_of::<Range<usize>>()
            + self.layouts.capacity() * size_of::<Arc<LineLayout>>()
            + self.indices.capacity() * size_of::<Option<Arc<glyph_bounds::GlyphBoundsIndex>>>()
            + self.heights.capacity() * size_of::<i32>()
            + self.object_positions.capacity() * size_of::<Arc<[(char, f32)]>>();
        let _source_origin = self.origin;
        metadata
            + if payload {
                self.source.len()
                    + self
                        .object_positions
                        .iter()
                        .map(|p| p.len() * size_of::<(char, f32)>())
                        .sum::<usize>()
                    + self
                        .layouts
                        .iter()
                        .map(|line| {
                            line.glyphs.capacity()
                                * size_of::<seeddesk_ui::text_layout::PositionedGlyph>()
                                + line.clusters.capacity()
                                    * size_of::<seeddesk_ui::text_layout::Cluster>()
                                + line.carets.capacity()
                                    * size_of::<seeddesk_ui::text_layout::CaretStop>()
                        })
                        .sum::<usize>()
                    + self
                        .indices
                        .iter()
                        .flatten()
                        .map(|index| index.retained_bytes())
                        .sum::<usize>()
            } else {
                0
            }
    }
}

fn line_bytes(line: &LineLayout) -> usize {
    line.glyphs.capacity() * std::mem::size_of::<seeddesk_ui::text_layout::PositionedGlyph>()
        + line.clusters.capacity() * std::mem::size_of::<seeddesk_ui::text_layout::Cluster>()
        + line.carets.capacity() * std::mem::size_of::<seeddesk_ui::text_layout::CaretStop>()
}
fn rows_result_bytes(result: &Result<Rows, String>) -> usize {
    result.as_ref().map_or(0, Rows::retained_bytes)
}
fn view_result_bytes(result: &Result<Arc<PaintView>, String>) -> usize {
    result.as_ref().map_or(0, |view| {
        view.bytes() + view._index.retained_bytes() + line_bytes(view._index.line())
    })
}
struct ShapeJob {
    epoch: u64,
    request: Request,
    bytes: usize,
}
enum Job {
    Shape(ShapeJob),
    View(ViewJob),
    Overlay(OverlayJob),
    Line(LineJob),
    Custom(CustomJob),
}
/// A transient splice owns only immutable source and preedit bytes. It uses
/// the same bounded owner as final rows and viewport queries.
pub struct OverlayRequest {
    pub source: Arc<String>,
    pub selection: Range<usize>,
    pub preedit: Arc<seeddesk_ui::composition::Preedit>,
    pub size: f32,
    pub width: f32,
    pub face: Face,
    pub font: Font,
    pub objects: Vec<(char, f32)>,
    pub heights: Vec<(char, i32)>,
}
pub struct Overlay {
    pub rows: Rows,
    pub replaced: Range<usize>,
    pub preedit: Range<usize>,
    pub cursor: Option<usize>,
    pub row_tops: Vec<i64>,
}
struct OverlayJob {
    epoch: u64,
    request: OverlayRequest,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    reply: mpsc::Sender<ResultMessage<Overlay>>,
    bytes: usize,
}
struct ResultMessage<T> {
    value: Option<Result<T, String>>,
    bytes: usize,
    memory: Arc<Memory>,
}
impl<T> Drop for ResultMessage<T> {
    fn drop(&mut self) {
        self.memory
            .returned
            .fetch_sub(self.bytes, Ordering::Relaxed);
    }
}
pub enum OverlayError {
    Obsolete,
    Failed(String),
}
pub struct OverlayTicket {
    receiver: mpsc::Receiver<ResultMessage<Overlay>>,
    #[cfg(any(test, feature = "test-support"))]
    ready: std::cell::RefCell<Option<ResultMessage<Overlay>>>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    epoch: Arc<AtomicU64>,
    submitted: u64,
}
impl OverlayTicket {
    pub fn poll(&self) -> Option<Result<Overlay, OverlayError>> {
        if self.epoch.load(Ordering::Relaxed) != self.submitted {
            return Some(Err(OverlayError::Obsolete));
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(mut result) = self.ready.borrow_mut().take() {
            return result.value.take().map(|r| r.map_err(OverlayError::Failed));
        }
        match self.receiver.try_recv() {
            Ok(mut result) => result.value.take().map(|r| r.map_err(OverlayError::Failed)),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(
                if self.epoch.load(Ordering::Relaxed) != self.submitted {
                    OverlayError::Obsolete
                } else {
                    OverlayError::Failed(
                        "The text layout worker stopped. Try editing the text again.".into(),
                    )
                },
            )),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn wait_ready(&self) -> Result<(), String> {
        *self.ready.borrow_mut() = Some(
            self.receiver
                .recv()
                .map_err(|_| "overlay owner stopped".to_owned())?,
        );
        Ok(())
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn wait(&self) -> Result<Overlay, String> {
        self.ready
            .borrow_mut()
            .take()
            .map_or_else(
                || {
                    self.receiver
                        .recv()
                        .map_err(|_| "obsolete preedit".to_owned())
                },
                Ok,
            )?
            .value
            .take()
            .expect("overlay result")
    }
}
impl Drop for OverlayTicket {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct LineRequest {
    pub source: Arc<String>,
    pub size: f32,
    pub face: Face,
    pub font: Font,
}
pub struct FieldLine {
    pub line: Arc<LineLayout>,
    pub index: Option<Arc<glyph_bounds::GlyphBoundsIndex>>,
    bytes: usize,
}
impl FieldLine {
    pub fn retained_bytes(&self) -> usize {
        self.bytes
    }
}
struct LineJob {
    epoch: u64,
    request: LineRequest,
    bytes: usize,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    reply: mpsc::Sender<ResultMessage<Arc<FieldLine>>>,
}
pub struct LineTicket {
    receiver: mpsc::Receiver<ResultMessage<Arc<FieldLine>>>,
    #[cfg(any(test, feature = "test-support"))]
    ready: std::cell::RefCell<Option<ResultMessage<Arc<FieldLine>>>>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    epoch: Arc<AtomicU64>,
    submitted: u64,
}
impl LineTicket {
    pub fn poll(&self) -> Option<Result<Arc<FieldLine>, OverlayError>> {
        if self.epoch.load(Ordering::Relaxed) != self.submitted {
            return Some(Err(OverlayError::Obsolete));
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(mut result) = self.ready.borrow_mut().take() {
            return result.value.take().map(|r| r.map_err(OverlayError::Failed));
        }
        match self.receiver.try_recv() {
            Ok(mut result) => result.value.take().map(|r| r.map_err(OverlayError::Failed)),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(
                if self.epoch.load(Ordering::Relaxed) != self.submitted {
                    OverlayError::Obsolete
                } else {
                    OverlayError::Failed(
                        "The text layout worker stopped. Try editing the text again.".into(),
                    )
                },
            )),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn wait_ready(&self) -> Result<(), String> {
        *self.ready.borrow_mut() = Some(
            self.receiver
                .recv()
                .map_err(|_| "line owner stopped".to_owned())?,
        );
        Ok(())
    }
}
impl Drop for LineTicket {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub type CustomRunner<R, T> =
    fn(R, &dyn Fn() -> bool, &dyn Fn(usize)) -> Result<(T, usize), String>;
type ErasedPayload = Box<dyn std::any::Any + Send>;
type ErasedRunner =
    fn(ErasedPayload, &dyn Fn() -> bool, &dyn Fn(usize)) -> Result<(ErasedPayload, usize), String>;

struct CustomJob {
    epoch: u64,
    request: ErasedPayload,
    run: ErasedRunner,
    bytes: usize,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    reply: mpsc::Sender<ResultMessage<ErasedPayload>>,
}
pub struct CustomTicket<T> {
    receiver: mpsc::Receiver<ResultMessage<Box<dyn std::any::Any + Send>>>,
    #[cfg(any(test, feature = "test-support"))]
    ready: std::cell::RefCell<Option<ResultMessage<Box<dyn std::any::Any + Send>>>>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    epoch: Arc<AtomicU64>,
    submitted: u64,
    _marker: std::marker::PhantomData<T>,
}
impl<T: 'static> CustomTicket<T> {
    pub fn poll(&self) -> Option<Result<T, OverlayError>> {
        if self.epoch.load(Ordering::Relaxed) != self.submitted {
            return Some(Err(OverlayError::Obsolete));
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(mut result) = self.ready.borrow_mut().take() {
            return result.value.take().map(|r| {
                r.map(|boxed| *boxed.downcast::<T>().expect("custom shaping ticket type"))
                    .map_err(OverlayError::Failed)
            });
        }
        match self.receiver.try_recv() {
            Ok(mut result) => result.value.take().map(|r| {
                r.map(|boxed| *boxed.downcast::<T>().expect("custom shaping ticket type"))
                    .map_err(OverlayError::Failed)
            }),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(
                if self.epoch.load(Ordering::Relaxed) != self.submitted {
                    OverlayError::Obsolete
                } else {
                    OverlayError::Failed(
                        "The text layout worker stopped. Try editing the text again.".into(),
                    )
                },
            )),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn wait_ready(&self) -> Result<(), String> {
        *self.ready.borrow_mut() = Some(
            self.receiver
                .recv()
                .map_err(|_| "message owner stopped".to_owned())?,
        );
        Ok(())
    }
}
impl<T> Drop for CustomTicket<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct ViewJob {
    epoch: u64,
    key: ViewKey,
    index: Arc<glyph_bounds::GlyphBoundsIndex>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    bytes: usize,
}
impl Job {
    fn bytes(&self) -> usize {
        match self {
            Self::Shape(job) => job.bytes,
            Self::View(job) => job.bytes,
            Self::Overlay(job) => job.bytes,
            Self::Line(job) => job.bytes,
            Self::Custom(job) => job.bytes,
        }
    }
}
#[derive(Debug, Default)]
struct Memory {
    queued: AtomicUsize,
    active: AtomicUsize,
    returned: AtomicUsize,
    peak: AtomicUsize,
}
impl Memory {
    fn retained(&self) -> usize {
        self.queued
            .load(Ordering::Relaxed)
            .saturating_add(self.active.load(Ordering::Relaxed))
            .saturating_add(self.returned.load(Ordering::Relaxed))
    }
    fn active(&self, bytes: usize) {
        self.active.store(bytes, Ordering::Relaxed);
        self.peak.fetch_max(self.retained(), Ordering::Relaxed);
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewKey {
    index: usize,
    area: Area,
    margin: u32,
}
#[derive(Debug)]
pub struct PaintView {
    pub line: Arc<LineLayout>,
    // Keep the immutable index identity alive while this cache names it.
    _index: Arc<glyph_bounds::GlyphBoundsIndex>,
}
impl PaintView {
    fn bytes(&self) -> usize {
        self.line.glyphs.capacity()
            * std::mem::size_of::<seeddesk_ui::text_layout::PositionedGlyph>()
    }
}
struct ViewState {
    receiver: mpsc::Receiver<(u64, ViewKey, Result<Arc<PaintView>, String>)>,
    held: std::collections::VecDeque<(ViewKey, Arc<PaintView>)>,
    pending: Vec<(ViewKey, Arc<std::sync::atomic::AtomicBool>)>,
    bytes: usize,
    failed: std::collections::VecDeque<(ViewKey, String)>,
}
pub struct Views {
    sender: mpsc::SyncSender<Job>,
    epoch: Arc<AtomicU64>,
    state: std::sync::Mutex<ViewState>,
    memory: Arc<Memory>,
    #[cfg(any(test, feature = "test-support"))]
    test_results: mpsc::Sender<(u64, ViewKey, Result<Arc<PaintView>, String>)>,
}
impl std::fmt::Debug for Views {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParagraphViews").finish_non_exhaustive()
    }
}
impl Views {
    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_view_for_test(
        &self,
        index: &Arc<glyph_bounds::GlyphBoundsIndex>,
        area: Area,
        margin: f32,
        error: String,
    ) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .failed
            .push_back((
                ViewKey {
                    index: Arc::as_ptr(index) as usize,
                    area,
                    margin: margin.to_bits(),
                },
                error,
            ));
    }
    /// Wait for an actual worker publication while leaving adoption to the
    /// ordinary paint path. No clock or scheduling assumption enters tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn wait_for_view(&self) -> Result<(), String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.pending.is_empty() {
            // Planning and painting can already adopt the publication in the
            // same frame. There is then no outstanding query to wait for.
            return Ok(());
        }
        let result = state.receiver.recv().map_err(|e| e.to_string())?;
        self.test_results.send(result).map_err(|e| e.to_string())
    }

    pub fn submit_custom<R: Send + 'static, T: Send + 'static>(
        &self,
        request: R,
        bytes: usize,
        run: CustomRunner<R, T>,
    ) -> Result<CustomTicket<T>, Box<R>> {
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (reply, receiver) = mpsc::channel();
        let submitted = self.epoch.load(Ordering::Relaxed);
        let ticket = CustomTicket {
            receiver,
            cancel: cancel.clone(),
            epoch: self.epoch.clone(),
            submitted,
            #[cfg(any(test, feature = "test-support"))]
            ready: Default::default(),
            _marker: std::marker::PhantomData,
        };
        let run_erased: ErasedRunner = {
            // Pair the request and typed function inside the boxed payload so a
            // stateless fn pointer can execute without capturing `run`.
            fn invoke<R: Send + 'static, T: Send + 'static>(
                payload: ErasedPayload,
                cancelled: &dyn Fn() -> bool,
                report: &dyn Fn(usize),
            ) -> Result<(ErasedPayload, usize), String> {
                let (request, run) = *payload
                    .downcast::<(R, CustomRunner<R, T>)>()
                    .expect("custom shaping payload");
                let (value, bytes) = run(request, cancelled, report)?;
                Ok((Box::new(value), bytes))
            }
            invoke::<R, T>
        };
        self.memory.queued.fetch_add(bytes, Ordering::Relaxed);
        match self.sender.try_send(Job::Custom(CustomJob {
            epoch: submitted,
            request: Box::new((request, run)),
            run: run_erased,
            bytes,
            cancel: cancel.clone(),
            reply,
        })) {
            Ok(()) => Ok(ticket),
            Err(error) => {
                self.memory.queued.fetch_sub(bytes, Ordering::Relaxed);
                match error {
                    mpsc::TrySendError::Full(Job::Custom(job)) => {
                        let (request, _) = *job
                            .request
                            .downcast::<(R, CustomRunner<R, T>)>()
                            .expect("custom shaping request");
                        Err(Box::new(request))
                    }
                    mpsc::TrySendError::Disconnected(job) => {
                        // Closing the reply sender makes the live ticket fail
                        // through poll(), so its adapter latches the failure.
                        drop(job);
                        Ok(ticket)
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
    pub fn line(&self, request: LineRequest) -> Result<LineTicket, Box<LineRequest>> {
        let bytes = request.source.capacity();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (reply, receiver) = mpsc::channel();
        let submitted = self.epoch.load(Ordering::Relaxed);
        let ticket = LineTicket {
            receiver,
            #[cfg(any(test, feature = "test-support"))]
            ready: Default::default(),
            cancel: cancel.clone(),
            epoch: self.epoch.clone(),
            submitted,
        };
        self.memory.queued.fetch_add(bytes, Ordering::Relaxed);
        match self.sender.try_send(Job::Line(LineJob {
            epoch: submitted,
            request,
            bytes,
            cancel: cancel.clone(),
            reply,
        })) {
            Ok(()) => Ok(ticket),
            Err(mpsc::TrySendError::Full(Job::Line(job))) => {
                self.memory.queued.fetch_sub(bytes, Ordering::Relaxed);
                Err(Box::new(job.request))
            }
            Err(mpsc::TrySendError::Disconnected(job)) => {
                self.memory.queued.fetch_sub(bytes, Ordering::Relaxed);
                drop(job);
                Ok(ticket)
            }
            Err(_) => unreachable!(),
        }
    }
    pub fn overlay(&self, request: OverlayRequest) -> Result<OverlayTicket, Box<OverlayRequest>> {
        let bytes = request.source.capacity()
            + request.preedit.text.capacity()
            + request.objects.capacity() * std::mem::size_of::<(char, f32)>()
            + request.heights.capacity() * std::mem::size_of::<(char, i32)>();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (reply, receiver) = mpsc::channel();
        let submitted = self.epoch.load(Ordering::Relaxed);
        let ticket = OverlayTicket {
            receiver,
            #[cfg(any(test, feature = "test-support"))]
            ready: Default::default(),
            cancel: cancel.clone(),
            epoch: self.epoch.clone(),
            submitted,
        };
        self.memory.queued.fetch_add(bytes, Ordering::Relaxed);
        match self.sender.try_send(Job::Overlay(OverlayJob {
            epoch: submitted,
            request,
            cancel: cancel.clone(),
            reply,
            bytes,
        })) {
            Ok(()) => Ok(ticket),
            Err(mpsc::TrySendError::Full(Job::Overlay(job))) => {
                self.memory.queued.fetch_sub(bytes, Ordering::Relaxed);
                Err(Box::new(job.request))
            }
            Err(mpsc::TrySendError::Disconnected(job)) => {
                self.memory.queued.fetch_sub(bytes, Ordering::Relaxed);
                drop(job);
                Ok(ticket)
            }
            Err(_) => unreachable!(),
        }
    }
    pub fn paint_view(
        &self,
        index: &Arc<glyph_bounds::GlyphBoundsIndex>,
        area: Area,
        margin: f32,
    ) -> Result<(Option<Arc<PaintView>>, bool), String> {
        let key = ViewKey {
            index: Arc::as_ptr(index) as usize,
            area,
            margin: margin.to_bits(),
        };
        let epoch = self.epoch.load(Ordering::Relaxed);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while let Ok((received, ready_key, result)) = state.receiver.try_recv() {
            self.memory
                .returned
                .fetch_sub(view_result_bytes(&result), Ordering::Relaxed);
            let wanted = state
                .pending
                .iter()
                .any(|(pending, cancel)| *pending == ready_key && !cancel.load(Ordering::Relaxed));
            state.pending.retain(|(pending, _)| *pending != ready_key);
            if received != epoch || !wanted {
                continue;
            }
            let view = match result {
                Ok(view) => view,
                Err(error) => {
                    if state.failed.len() == 64 {
                        state.failed.pop_front();
                    }
                    state.failed.push_back((ready_key, error));
                    continue;
                }
            };
            while !state.held.is_empty()
                && (state.held.len() >= 64 || state.bytes + view.bytes() > 4 * 1024 * 1024)
            {
                let (_, old) = state.held.pop_front().expect("held view");
                state.bytes -= old.bytes();
            }
            state.bytes += view.bytes();
            state.held.push_back((ready_key, view));
        }
        state
            .failed
            .retain(|(failed, _)| failed.index != key.index || *failed == key);
        if let Some(at) = state.failed.iter().position(|(failed, _)| *failed == key) {
            return Err(state.failed.remove(at).expect("failed query").1);
        }
        if let Some((_, view)) = state.held.iter().find(|(held, _)| *held == key) {
            return Ok((Some(view.clone()), false));
        }
        for (pending, cancel) in &state.pending {
            if pending.index == key.index && *pending != key {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        state
            .pending
            .retain(|(_, cancel)| !cancel.load(Ordering::Relaxed));
        if !state.pending.iter().any(|(pending, _)| *pending == key) && state.pending.len() < 2 {
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let bytes = index
                .retained_bytes()
                .saturating_add(line_bytes(index.line()));
            self.memory.queued.fetch_add(bytes, Ordering::Relaxed);
            match self.sender.try_send(Job::View(ViewJob {
                epoch,
                key,
                index: index.clone(),
                cancel: cancel.clone(),
                bytes,
            })) {
                Ok(()) => state.pending.push((key, cancel)),
                Err(error) => {
                    self.memory.queued.fetch_sub(bytes, Ordering::Relaxed);
                    if matches!(error, mpsc::TrySendError::Disconnected(_)) {
                        return Err(
                            "The text layout worker stopped. Try changing the view again.".into(),
                        );
                    }
                }
            }
        }
        // A changed view consumes the previous settled subset until this same
        // layout owner publishes the new one. Caret/selection use the full line.
        let previous = state
            .held
            .iter()
            .rev()
            .find(|(held, _)| held.index == key.index)
            .map(|(_, view)| view.clone());
        Ok((previous, true))
    }
    pub fn retire_index(&self, index: &Arc<glyph_bounds::GlyphBoundsIndex>) {
        let id = Arc::as_ptr(index) as usize;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for (key, cancel) in &state.pending {
            if key.index == id {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        state.pending.retain(|(key, _)| key.index != id);
        state.held.retain(|(key, _)| key.index != id);
        state.failed.retain(|(key, _)| key.index != id);
        state.bytes = state.held.iter().map(|(_, view)| view.bytes()).sum();
    }
    pub fn cancel(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for (_, cancel) in &state.pending {
            cancel.store(true, Ordering::Relaxed);
        }
        state.pending.clear();
        state.failed.clear();
        state.held.clear();
        state.bytes = 0;
        while let Ok((_, _, result)) = state.receiver.try_recv() {
            self.memory
                .returned
                .fetch_sub(view_result_bytes(&result), Ordering::Relaxed);
        }
    }
    pub fn retained_bytes(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).bytes
    }
}

pub struct Worker {
    sender: mpsc::SyncSender<Job>,
    receiver: mpsc::Receiver<(u64, Result<Rows, String>)>,
    epoch: Arc<AtomicU64>,
    pub views: Arc<Views>,
    _thread: Option<std::thread::JoinHandle<()>>,
    memory: Arc<Memory>,
    publication: Arc<std::sync::Mutex<()>>,
}
impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParagraphWorker").finish_non_exhaustive()
    }
}
impl Worker {
    pub fn new() -> std::io::Result<Self> {
        let (sender, jobs) = mpsc::sync_channel::<Job>(1);
        let (results, receiver) = mpsc::channel();
        let (view_results, view_receiver) = mpsc::channel();
        #[cfg(any(test, feature = "test-support"))]
        let test_results = view_results.clone();
        let epoch = Arc::new(AtomicU64::new(0));
        let fence = epoch.clone();
        let memory = Arc::new(Memory::default());
        let work_memory = memory.clone();
        let publication = Arc::new(std::sync::Mutex::new(()));
        let work_publication = publication.clone();
        let thread = std::thread::Builder::new()
            .name("mutator-paragraph".into())
            .spawn(move || {
                while let Ok(job) = jobs.recv() {
                    let bytes = job.bytes();
                    work_memory.queued.fetch_sub(bytes, Ordering::Relaxed);
                    work_memory.active(bytes);
                    match job {
                        Job::Shape(job) => {
                            let cancelled = || fence.load(Ordering::Relaxed) != job.epoch;
                            if !cancelled() {
                                let result = shape_report(job.request, cancelled, |bytes| {
                                    work_memory.active(bytes)
                                });
                                let bytes = rows_result_bytes(&result);
                                let _publish =
                                    work_publication.lock().unwrap_or_else(|e| e.into_inner());
                                if !cancelled() {
                                    work_memory.returned.fetch_add(bytes, Ordering::Relaxed);
                                    if results.send((job.epoch, result)).is_err() {
                                        work_memory.returned.fetch_sub(bytes, Ordering::Relaxed);
                                        break;
                                    }
                                }
                            }
                        }
                        Job::Custom(job) => {
                            let cancelled = || {
                                fence.load(Ordering::Relaxed) != job.epoch
                                    || job.cancel.load(Ordering::Relaxed)
                            };
                            if !cancelled() {
                                let report = |bytes| work_memory.active(bytes);
                                let outcome = (job.run)(job.request, &cancelled, &report);
                                let (value, bytes) = match outcome {
                                    Ok((value, bytes)) => (Ok(value), bytes),
                                    Err(err) => (Err(err), 0),
                                };
                                let publish = {
                                    let _publish =
                                        work_publication.lock().unwrap_or_else(|e| e.into_inner());
                                    if cancelled() {
                                        false
                                    } else {
                                        work_memory.returned.fetch_add(bytes, Ordering::Relaxed);
                                        true
                                    }
                                };
                                if publish {
                                    let _ = job.reply.send(ResultMessage {
                                        value: Some(value),
                                        bytes,
                                        memory: work_memory.clone(),
                                    });
                                }
                            }
                        }
                        Job::Line(job) => {
                            let cancelled = || {
                                fence.load(Ordering::Relaxed) != job.epoch
                                    || job.cancel.load(Ordering::Relaxed)
                            };
                            if !cancelled() {
                                let value = prepare_line(job.request, cancelled, |bytes| {
                                    work_memory.active(bytes)
                                });
                                let bytes = value.as_ref().map_or(0, |line| line.retained_bytes());
                                let publish = {
                                    let _publish =
                                        work_publication.lock().unwrap_or_else(|e| e.into_inner());
                                    if cancelled() {
                                        false
                                    } else {
                                        work_memory.returned.fetch_add(bytes, Ordering::Relaxed);
                                        true
                                    }
                                };
                                if publish {
                                    let _ = job.reply.send(ResultMessage {
                                        value: Some(value),
                                        bytes,
                                        memory: work_memory.clone(),
                                    });
                                }
                            }
                        }
                        Job::Overlay(job) => {
                            let cancelled = || {
                                fence.load(Ordering::Relaxed) != job.epoch
                                    || job.cancel.load(Ordering::Relaxed)
                            };
                            if !cancelled() {
                                let value = prepare_overlay(job.request, cancelled, |bytes| {
                                    work_memory.active(bytes)
                                });
                                let bytes = value.as_ref().map_or(0, |overlay| {
                                    overlay.rows.retained_bytes()
                                        + overlay.row_tops.capacity() * std::mem::size_of::<i64>()
                                });
                                let publish = {
                                    let _publish =
                                        work_publication.lock().unwrap_or_else(|e| e.into_inner());
                                    if cancelled() {
                                        false
                                    } else {
                                        work_memory.returned.fetch_add(bytes, Ordering::Relaxed);
                                        true
                                    }
                                };
                                if publish {
                                    // A withdrawn receiver can destroy a large payload;
                                    // none of that destruction holds the publication fence.
                                    let _ = job.reply.send(ResultMessage {
                                        value: Some(value),
                                        bytes,
                                        memory: work_memory.clone(),
                                    });
                                }
                            }
                        }
                        Job::View(job) => {
                            let cancelled = || {
                                fence.load(Ordering::Relaxed) != job.epoch
                                    || job.cancel.load(Ordering::Relaxed)
                            };
                            if !cancelled() {
                                let result = prepare_view(&job, cancelled, |bytes| {
                                    work_memory.active(bytes)
                                });
                                let bytes = view_result_bytes(&result);
                                let _publish =
                                    work_publication.lock().unwrap_or_else(|e| e.into_inner());
                                if !cancelled() {
                                    work_memory.returned.fetch_add(bytes, Ordering::Relaxed);
                                    if view_results.send((job.epoch, job.key, result)).is_err() {
                                        work_memory.returned.fetch_sub(bytes, Ordering::Relaxed);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    work_memory.active(0);
                }
                work_memory.active(0);
            })?;
        let views = Arc::new(Views {
            sender: sender.clone(),
            epoch: epoch.clone(),
            memory: memory.clone(),
            #[cfg(any(test, feature = "test-support"))]
            test_results,
            state: std::sync::Mutex::new(ViewState {
                failed: Default::default(),
                receiver: view_receiver,
                held: std::collections::VecDeque::new(),
                pending: Vec::new(),
                bytes: 0,
            }),
        });
        Ok(Self {
            sender,
            receiver,
            epoch,
            views,
            _thread: Some(thread),
            memory,
            publication,
        })
    }
    pub fn cancel(&self) {
        let mut discarded = Vec::new();
        {
            let _publish = self.publication.lock().unwrap_or_else(|e| e.into_inner());
            self.epoch.fetch_add(1, Ordering::Relaxed);
            while let Ok((_, result)) = self.receiver.try_recv() {
                self.memory
                    .returned
                    .fetch_sub(rows_result_bytes(&result), Ordering::Relaxed);
                discarded.push(result);
            }
        }
        // Releasing obsolete layouts can destroy many retained rows. None of
        // that work holds the small publication fence needed by the worker.
        self.views.cancel();
        drop(discarded);
    }
    /// A closed worker channel, with already published geometry still alive.
    #[cfg(any(test, feature = "test-support"))]
    pub fn disconnect_for_test(&mut self) {
        let (sender, receiver) = mpsc::sync_channel(1);
        drop(receiver);
        self.sender = sender.clone();
        Arc::get_mut(&mut self.views)
            .expect("sole test owner")
            .sender = sender;
    }
    pub fn pending_bytes(&self) -> usize {
        self.memory.retained()
    }
    pub fn submit(&self, request: Request) -> Result<(), Box<Request>> {
        let bytes = request.source.capacity()
            + request.objects.capacity() * std::mem::size_of::<(char, f32)>()
            + request.heights.capacity() * std::mem::size_of::<(char, i32)>();
        self.memory.queued.fetch_add(bytes, Ordering::Relaxed);
        self.sender
            .try_send(Job::Shape(ShapeJob {
                epoch: self.epoch.load(Ordering::Relaxed),
                request,
                bytes,
            }))
            .map_err(|error| {
                self.memory.queued.fetch_sub(bytes, Ordering::Relaxed);
                let job = match error {
                    mpsc::TrySendError::Full(job) | mpsc::TrySendError::Disconnected(job) => job,
                };
                match job {
                    Job::Shape(job) => Box::new(job.request),
                    Job::View(_) | Job::Overlay(_) | Job::Line(_) | Job::Custom(_) => {
                        unreachable!()
                    }
                }
            })
    }
    pub fn poll(&self) -> Option<Result<Rows, String>> {
        while let Ok((epoch, rows)) = self.receiver.try_recv() {
            self.memory
                .returned
                .fetch_sub(rows_result_bytes(&rows), Ordering::Relaxed);
            if epoch == self.epoch.load(Ordering::Relaxed) {
                return Some(rows);
            }
        }
        None
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn prepare_view(
    job: &ViewJob,
    cancelled: impl Fn() -> bool,
    report: impl Fn(usize),
) -> Result<Arc<PaintView>, String> {
    let key = job.key;
    let mut query = job.index.query(
        glyph_bounds::Rect {
            left: key.area.x as f32,
            top: key.area.y as f32,
            width: key.area.width as f32,
            height: key.area.height as f32,
        },
        f32::from_bits(key.margin),
    );
    loop {
        if cancelled() {
            return Err("obsolete viewport".into());
        }
        let pending = query.advance(4096).map_err(|e| e.to_string())?;
        report(job.bytes.saturating_add(query.retained_bytes()));
        if !pending {
            break;
        }
    }
    let indices = query.finish().ok_or("unfinished glyph query")?;
    let original = job.index.line();
    let mut glyphs = Vec::new();
    glyphs
        .try_reserve(indices.len())
        .map_err(|e| e.to_string())?;
    report(
        job.bytes
            .saturating_add(indices.capacity() * std::mem::size_of::<usize>())
            .saturating_add(
                glyphs.capacity()
                    * std::mem::size_of::<seeddesk_ui::text_layout::PositionedGlyph>(),
            ),
    );
    glyphs.extend(indices.into_iter().map(|i| original.glyphs[i].clone()));
    let line = Arc::new(LineLayout {
        glyphs,
        width: original.width,
        source_len: original.source_len,
        ascent: original.ascent,
        descent: original.descent,
        ..Default::default()
    });
    Ok(Arc::new(PaintView {
        line,
        _index: job.index.clone(),
    }))
}

fn prepare_line(
    request: LineRequest,
    cancelled: impl Fn() -> bool,
    report: impl Fn(usize),
) -> Result<Arc<FieldLine>, String> {
    if cancelled() {
        return Err("obsolete line".into());
    }
    let source = request.source.as_str();
    let line = Arc::new(request.font.shape_fixed(source, request.size, request.face));
    if line.source_len != source.len() || !line.width.is_finite() {
        return Err("The text layout could not be prepared.".into());
    }
    let bytes = line_bytes(&line);
    report(bytes + request.source.capacity());
    let index = if line.glyphs.len() > 4096 {
        let mut builder = glyph_bounds::Builder::new(line.clone());
        let mut metrics = std::collections::HashMap::new();
        loop {
            if cancelled() {
                return Err("obsolete line".into());
            }
            let pending = builder
                .advance(4096, |face, glyph| {
                    let m = *metrics
                        .entry((face, glyph))
                        .or_insert_with(|| request.font.indexed_metrics(face, glyph, request.size));
                    glyph_bounds::Rect {
                        left: m.xmin as f32,
                        top: -(m.height as f32) - m.ymin as f32,
                        width: m.width as f32,
                        height: m.height as f32,
                    }
                })
                .map_err(|e| e.to_string())?;
            report(bytes + request.source.capacity() + builder.retained_bytes());
            if !pending {
                break;
            }
        }
        builder.finish()
    } else {
        None
    };
    let bytes = bytes + index.as_ref().map_or(0, |index| index.retained_bytes());
    Ok(Arc::new(FieldLine { line, index, bytes }))
}

pub fn prepare_overlay(
    request: OverlayRequest,
    cancelled: impl Fn() -> bool,
    report: impl Fn(usize),
) -> Result<Overlay, String> {
    let selection = request.selection;
    // A selection joining several paragraphs is one transient paragraph span.
    // Keep upstream embeddings/isolates and all surrounding joining context.
    let mut start = 0;
    let mut end = request.source.len();
    for range in seeddesk_ui::text_layout::paragraph_ranges(&request.source) {
        if cancelled() {
            return Err("obsolete preedit".into());
        }
        if range.start <= selection.start {
            start = range.start;
        }
        if range.end >= selection.end {
            end = range.end;
            break;
        }
    }
    if selection.start < start
        || selection.end > end
        || request.source.get(selection.clone()).is_none()
    {
        return Err("invalid transient selection".into());
    }
    let mut source = String::new();
    source
        .try_reserve(end - start - selection.len() + request.preedit.text.len())
        .map_err(|e| e.to_string())?;
    for text in [
        &request.source[start..selection.start],
        request.preedit.text.as_str(),
        &request.source[selection.end..end],
    ] {
        let mut copied = 0;
        while copied < text.len() {
            if cancelled() {
                return Err("obsolete preedit".into());
            }
            let mut end = (copied + 4096).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            source.push_str(&text[copied..end]);
            copied = end;
            report(request.source.len() + request.preedit.text.len() + source.capacity());
        }
    }
    let preedit = selection.start - start..selection.start - start + request.preedit.text.len();
    let cursor = usize::try_from(request.preedit.cursor_begin)
        .ok()
        .map(|byte| preedit.start + byte);
    let rows = shape_report(
        Request {
            source,
            origin: 0,
            size: request.size,
            width: request.width,
            face: request.face,
            font: request.font,
            objects: request.objects,
            heights: request.heights,
        },
        &cancelled,
        |bytes| report(bytes + request.source.len() + request.preedit.text.len()),
    )?;
    let mut row_tops = Vec::new();
    row_tops
        .try_reserve(rows.heights.len() + 1)
        .map_err(|e| e.to_string())?;
    row_tops.push(0i64);
    for (index, height) in rows.heights.iter().enumerate() {
        if index % 4096 == 0 && cancelled() {
            return Err("obsolete preedit".into());
        }
        row_tops.push(row_tops.last().unwrap().saturating_add(i64::from(*height)));
    }
    report(rows.retained_bytes() + row_tops.capacity() * std::mem::size_of::<i64>());
    Ok(Overlay {
        rows,
        row_tops,
        replaced: start..end,
        preedit,
        cursor,
    })
}

pub fn shape(request: Request, cancelled: impl Fn() -> bool) -> Result<Rows, String> {
    shape_report(request, cancelled, |_| {})
}
fn shape_report(
    mut request: Request,
    cancelled: impl Fn() -> bool,
    report: impl Fn(usize),
) -> Result<Rows, String> {
    let source: Arc<str> = std::mem::take(&mut request.source).into();
    let mut analysis = Analysis {
        source: source.clone(),
        paragraphs: Vec::new(),
        bytes: 0,
    };
    let empty_snapshot = Arc::new(Snapshot {
        source: source.clone(),
        origin: request.origin,
        lines: Vec::new(),
        layouts: Vec::new(),
        indices: Vec::new(),
        heights: Vec::new(),
        object_positions: Vec::new(),
        metadata_bytes: 0,
        payload_bytes: 0,
    });
    let mut rows = Rows {
        source: source.clone(),
        origin: request.origin,
        lines: Vec::new(),
        layouts: Vec::new(),
        indices: Vec::new(),
        analysis: Arc::new(Analysis {
            source: source.clone(),
            paragraphs: Vec::new(),
            bytes: 0,
        }),
        paragraph_starts: Vec::new(),
        heights: Vec::new(),
        object_positions: Vec::new(),
        snapshot: empty_snapshot,
        cheap: Vec::new(),
        bytes: 0,
    };
    report(source.len());
    let mut retained_analysis = source.len();
    let mut retained_rows = 0usize;
    let heights: std::collections::HashMap<_, _> = request.heights.iter().copied().collect();
    let objects: std::collections::HashSet<_> =
        request.objects.iter().map(|(mark, _)| *mark).collect();
    let mut metrics = std::collections::HashMap::new();
    let sample = Paragraph::new(
        Arc::from("                                                                "),
        Direction::LeftToRight,
    );
    let spaces = request
        .font
        .paragraph_line(&sample, 0..64, request.size, request.face, &[])
        .ok_or("space sample")?;
    let single = Paragraph::new(Arc::from(" "), Direction::LeftToRight);
    let space = request
        .font
        .paragraph_line(&single, 0..1, request.size, request.face, &[])
        .ok_or("space advance")?;
    let compressed = spaces.glyphs.len() == 64
        && (spaces.width - space.width * 64.0).abs() < 0.01
        && spaces.glyphs.iter().enumerate().all(|(i, glyph)| {
            let ink = request
                .font
                .indexed_metrics(glyph.face, glyph.glyph, request.size);
            ink.width == 0
                && ink.height == 0
                && glyph.y == 0.0
                && (glyph.x - i as f32 * space.width).abs() < 0.01
        });
    for content in seeddesk_ui::text_layout::paragraph_ranges(&source) {
        if cancelled() {
            return Err("obsolete paragraph".into());
        }
        rows.paragraph_starts.push(request.origin + content.start);
        let text = &source[content.clone()];
        if compressed && text.bytes().all(|byte| byte == b' ') && !text.is_empty() {
            rows.lines
                .push(request.origin + content.start..request.origin + content.end);
            rows.layouts.push(Arc::new(LineLayout {
                width: (f64::from(space.width) * text.len() as f64) as f32,
                source_len: text.len(),
                ..Default::default()
            }));
            rows.indices.push(None);
            rows.heights.push(1);
            rows.cheap.push(true);
            rows.object_positions.push(Arc::from([]));
            continue;
        }
        let text: Arc<str> = if content.start == 0 && content.end == source.len() {
            source.clone()
        } else {
            Arc::from(text)
        };
        let paragraph = Arc::new(Paragraph::new(text, Direction::Auto));
        retained_analysis = retained_analysis.saturating_add(paragraph.retained_bytes());
        report(retained_analysis + retained_rows);
        let mut probe: Option<(Range<usize>, Arc<LineLayout>)> = None;
        let mut failure = false;
        let ranges = paragraph.wrap_ranges(request.width, |range| {
            if cancelled() {
                return 0.0;
            }
            if let Some((held, line)) = &probe {
                if *held == range {
                    return line.width;
                }
            }
            // A new candidate replaces the previous measurement. Retiring it
            // before shaping avoids holding two complete oversized row layouts
            // while the shaper builds the replacement.
            probe = None;
            let Some(line) = request.font.paragraph_line(
                &paragraph,
                range.clone(),
                request.size,
                request.face,
                &request.objects,
            ) else {
                failure = true;
                return f32::INFINITY;
            };
            let width = line.width;
            report(retained_analysis + retained_rows + line_bytes(&line));
            probe = Some((range, Arc::new(line)));
            width
        });
        if failure {
            return Err("invalid paragraph row".into());
        }
        for range in ranges {
            if cancelled() {
                return Err("obsolete paragraph".into());
            }
            let layout = probe
                .take()
                .filter(|(held, _)| *held == range)
                .map(|(_, line)| line)
                .or_else(|| {
                    request
                        .font
                        .paragraph_line(
                            &paragraph,
                            range.clone(),
                            request.size,
                            request.face,
                            &request.objects,
                        )
                        .map(Arc::new)
                })
                .ok_or("invalid final paragraph row")?;
            let index = if layout.glyphs.len() > 4096 {
                let mut index = glyph_bounds::Builder::new(layout.clone());
                loop {
                    if cancelled() {
                        return Err("obsolete paragraph".into());
                    }
                    let pending = index
                        .advance(4096, |face, glyph| {
                            let m = *metrics.entry((face, glyph)).or_insert_with(|| {
                                request.font.indexed_metrics(face, glyph, request.size)
                            });
                            glyph_bounds::Rect {
                                left: m.xmin as f32,
                                top: -(m.height as f32) - m.ymin as f32,
                                width: m.width as f32,
                                height: m.height as f32,
                            }
                        })
                        .map_err(|e| e.to_string())?;
                    report(
                        retained_analysis
                            .saturating_add(retained_rows)
                            .saturating_add(line_bytes(&layout))
                            .saturating_add(index.retained_bytes()),
                    );
                    if !pending {
                        break;
                    }
                }
                index.finish()
            } else {
                None
            };
            let mut positions = Vec::new();
            if !objects.is_empty() {
                for (count, cluster) in layout.clusters.iter().enumerate() {
                    if count % 4096 == 0 && cancelled() {
                        return Err("obsolete paragraph".into());
                    }
                    if let Some(mark) = paragraph.text()[range.start + cluster.source.start..]
                        .chars()
                        .next()
                        .filter(|mark| objects.contains(mark))
                    {
                        positions.push((mark, cluster.x));
                    }
                }
            }
            retained_rows += positions.capacity() * std::mem::size_of::<(char, f32)>();
            rows.object_positions.push(positions.into());
            rows.heights.push(
                paragraph.text()[range.clone()]
                    .chars()
                    .filter_map(|c| heights.get(&c))
                    .copied()
                    .max()
                    .unwrap_or(1),
            );
            rows.lines.push(
                request.origin + content.start + range.start
                    ..request.origin + content.start + range.end,
            );
            retained_rows = retained_rows
                .saturating_add(line_bytes(&layout))
                .saturating_add(index.as_ref().map_or(0, |index| index.retained_bytes()));
            report(retained_analysis + retained_rows);
            rows.layouts.push(layout);
            rows.indices.push(index);
            rows.cheap.push(false);
        }
        analysis.paragraphs.push(paragraph);
    }
    analysis.bytes = analysis.calculate_bytes();
    rows.analysis = Arc::new(analysis);
    let mut snapshot = Snapshot {
        source: rows.source.clone(),
        origin: rows.origin,
        lines: rows.lines.clone(),
        layouts: rows.layouts.clone(),
        indices: rows.indices.clone(),
        heights: rows.heights.clone(),
        object_positions: rows.object_positions.clone(),
        metadata_bytes: 0,
        payload_bytes: 0,
    };
    snapshot.metadata_bytes = snapshot.calculate_bytes(false);
    snapshot.payload_bytes = snapshot.calculate_bytes(true);
    rows.snapshot = Arc::new(snapshot);
    rows.bytes = rows.analysis.retained_bytes()
        + retained_rows
        + rows.snapshot.retained_bytes(false)
        + rows.lines.capacity() * std::mem::size_of::<Range<usize>>()
        + rows.layouts.capacity() * std::mem::size_of::<Arc<LineLayout>>()
        + rows.indices.capacity()
            * std::mem::size_of::<Option<Arc<glyph_bounds::GlyphBoundsIndex>>>()
        + rows.paragraph_starts.capacity() * std::mem::size_of::<usize>()
        + rows.heights.capacity() * std::mem::size_of::<i32>()
        + rows.object_positions.capacity() * std::mem::size_of::<Arc<[(char, f32)]>>()
        + rows.cheap.capacity();
    report(rows.bytes);
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn international_initial_submissions_retry_full_queues_but_fail_closed_workers() {
        seeddesk_test_seal::seal_test!();
        let mut worker = Worker::new().unwrap();
        // With no receiver waiting, this zero-capacity channel is always full.
        // Dropping its receiver then proves the distinct disconnected path.
        let (sender, receiver) = mpsc::sync_channel(0);
        worker.sender = sender.clone();
        Arc::get_mut(&mut worker.views).unwrap().sender = sender;
        let font = crate::test_support::test_font();
        let source = Arc::new("prefix العربية suffix".to_owned());
        let weak = Arc::downgrade(&source);
        let face =
            seeddesk_ui::appearance::face(seeddesk_ui::appearance::theme::FaceRole::Interface);
        let message = worker
            .views
            .submit_custom(source.clone(), source.capacity(), |src, _, _| {
                let len = src.len();
                Ok((src, len))
            })
            .err()
            .expect("a full queue returns the message for retry");
        let line = worker
            .views
            .line(LineRequest {
                source: source.clone(),
                size: 16.0,
                face,
                font: font.layout_worker_font(),
            })
            .err()
            .expect("a full queue returns the line for retry");
        let overlay = worker
            .views
            .overlay(OverlayRequest {
                source: source.clone(),
                selection: 7..7,
                preedit: Arc::new(seeddesk_ui::composition::Preedit {
                    text: "日本".into(),
                    cursor_begin: 6,
                    cursor_end: 6,
                }),
                size: 16.0,
                width: 200.0,
                face,
                font: font.layout_worker_font(),
                objects: Vec::new(),
                heights: Vec::new(),
            })
            .err()
            .expect("a full queue returns the overlay for retry");
        assert!(Arc::ptr_eq(&source, &message));
        assert!(Arc::ptr_eq(&source, &line.source));
        assert!(Arc::ptr_eq(&source, &overlay.source));
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        assert_eq!(worker.pending_bytes(), 0);
        drop(source);
        drop(receiver);

        let message = worker
            .views
            .submit_custom(*message, 0, |src, _, _| {
                let len = src.len();
                Ok((src, len))
            })
            .expect("failed message ticket");
        let line = worker.views.line(*line).ok().expect("failed line ticket");
        let overlay = worker
            .views
            .overlay(*overlay)
            .ok()
            .expect("failed overlay ticket");
        assert!(matches!(message.poll(), Some(Err(OverlayError::Failed(_)))));
        assert!(matches!(line.poll(), Some(Err(OverlayError::Failed(_)))));
        assert!(matches!(overlay.poll(), Some(Err(OverlayError::Failed(_)))));
        assert_eq!(worker.pending_bytes(), 0);
        assert!(
            weak.upgrade().is_none(),
            "disconnected requests release their source"
        );
        let thread = worker._thread.take().unwrap();
        drop((message, line, overlay, worker));
        thread.join().unwrap();
    }

    #[test]
    fn international_transient_result_retirement_releases_source_and_worker() {
        seeddesk_test_seal::seal_test!();
        let mut worker = Worker::new().unwrap();
        let original = Arc::new("prefix العربية suffix".to_owned());
        let weak = Arc::downgrade(&original);
        let font = crate::test_support::test_font();
        let ticket = worker
            .views
            .overlay(OverlayRequest {
                source: original.clone(),
                selection: 7..7,
                preedit: Arc::new(seeddesk_ui::composition::Preedit {
                    text: "日本".into(),
                    cursor_begin: 6,
                    cursor_end: 6,
                }),
                size: 16.0,
                width: 200.0,
                face: seeddesk_ui::appearance::face(
                    seeddesk_ui::appearance::theme::FaceRole::Interface,
                ),
                font: font.layout_worker_font(),
                objects: Vec::new(),
                heights: Vec::new(),
            })
            .ok()
            .unwrap();
        let result = ticket.wait().unwrap();
        assert_eq!(result.rows.source.as_ref(), "prefix 日本العربية suffix");
        drop(original);
        drop(ticket);
        drop(result);
        worker.cancel();
        assert_eq!(worker.memory.returned.load(Ordering::Relaxed), 0);
        assert!(weak.upgrade().is_none());
        let thread = worker._thread.take().unwrap();
        drop(worker);
        thread.join().unwrap();
    }
    #[test]
    fn international_source_epoch_retirement_releases_original_geometry() {
        seeddesk_test_seal::seal_test!();
        let mut worker = Worker::new().unwrap();
        let line = Arc::new(LineLayout {
            glyphs: vec![seeddesk_ui::text_layout::PositionedGlyph {
                face: seeddesk_ui::text_layout::FaceId(1),
                glyph: 1,
                source: 0..1,
                x: 0.0,
                y: 0.0,
                advance: 1.0,
            }],
            source_len: 1,
            ..Default::default()
        });
        let weak = Arc::downgrade(&line);
        let mut builder = glyph_bounds::Builder::new(line.clone());
        assert!(!builder
            .advance(1, |_, _| glyph_bounds::Rect {
                left: 0.0,
                top: 0.0,
                width: 1.0,
                height: 1.0,
            })
            .unwrap());
        let index = builder.finish().unwrap();
        let key = ViewKey {
            index: Arc::as_ptr(&index) as usize,
            area: Area::default(),
            margin: 0,
        };
        let view = Arc::new(PaintView {
            line: Arc::new(LineLayout::default()),
            _index: index,
        });
        let mut state = worker.views.state.lock().unwrap();
        state.bytes = view.bytes();
        state.held.push_back((key, view));
        drop(state);
        drop(line);
        assert!(
            weak.upgrade().is_some(),
            "a visible subset owns its original identity"
        );
        worker.cancel();
        assert!(
            weak.upgrade().is_none(),
            "obsolete source geometry must leave the view cache"
        );
        assert_eq!(worker.views.retained_bytes(), 0);
        // Closing both owner endpoints lets the one idle worker terminate. This
        // joins only in the regression; production withdrawal never blocks UI.
        let thread = worker._thread.take().unwrap();
        drop(worker);
        thread.join().unwrap();
    }
}

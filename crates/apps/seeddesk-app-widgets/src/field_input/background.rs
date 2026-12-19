//! Lines over [`BACKGROUND_BYTES`] go to one lazy worker; dropping a field's single [`Ticket`] (on
//! edit, replacement, mask toggle, or drop) cancels queued work and discards in-flight results so
//! no obsolete source copy or layout is kept.
//! Until the exact answer arrives, the window keeps its last paint and never falls back to inline
//! shaping even without a wake callback.

use crate::text::LineShaper;
use seeddesk_ui::text_layout::{
    visibility::{Builder, HorizontalIndex, Rect},
    FaceId, LineLayout,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, PoisonError,
};

/// Lines up to this many bytes are shaped at once: a few milliseconds even
/// for complex scripts, and no glyph index is worth building for them.
pub(super) const BACKGROUND_BYTES: usize = 4096;

/// Glyphs measured between two looks at whether the work is still wanted.
const SLICE: usize = 4096;

/// Margin for rounding differences between logical outline bounds and device-size rasterizer masks.
const INK_MARGIN: f32 = 3.0;

#[derive(Debug)]
pub(super) struct Prepared {
    pub geometry: Arc<LineLayout>,
    pub measured_width: i32,
    /// A successful background preparation includes its visible-glyph index.
    /// Allocation failure is reported as Failed, without a whole-line paint.
    pub index: Option<Arc<HorizontalIndex>>,
}

/// The request could not be prepared. Its owner reports the failure and
/// releases waiting input without shaping the whole line on the window.
#[derive(Debug)]
pub(super) struct Failed;

#[derive(Default)]
pub(super) struct Slot {
    cancelled: AtomicBool,
    ready: Mutex<Option<Result<Prepared, Failed>>>,
}

struct Request {
    slot: Arc<Slot>,
    shown: Arc<str>,
    shaper: LineShaper,
}

/// A field's claim on one request. Dropping it cancels the request.
pub(super) struct Ticket {
    slot: Arc<Slot>,
}
impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticket")
            .field("cancelled", &self.slot.cancelled.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}
impl Ticket {
    pub fn take(&self) -> Option<Result<Prepared, Failed>> {
        lock(&self.slot.ready).take()
    }
    #[cfg(test)]
    pub fn answer_box(&self) -> std::sync::Weak<Slot> {
        Arc::downgrade(&self.slot)
    }
}
impl Drop for Ticket {
    fn drop(&mut self) {
        {
            let mut ready = lock(&self.slot.ready);
            self.slot.cancelled.store(true, Ordering::Relaxed);
            *ready = None;
        }
        queue::forget(&self.slot);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns None when the worker could not start; the owner records Failed preparation.
pub(super) fn submit(shown: Arc<str>, shaper: LineShaper) -> Option<Ticket> {
    let slot = Arc::new(Slot::default());
    queue::push(Request {
        slot: slot.clone(),
        shown,
        shaper,
    })?;
    Some(Ticket { slot })
}

fn prepare(request: &Request) -> Result<Prepared, Failed> {
    let live = || !request.slot.cancelled.load(Ordering::Relaxed);
    if !live() {
        return Err(Failed);
    }
    #[cfg(any(test, feature = "test-support"))]
    queue::shaped();
    let (geometry, measured_width) = request.shaper.shape_with_width(&request.shown);
    let geometry = Arc::new(geometry);
    let mut builder = Builder::new(geometry.clone());
    loop {
        if !live() {
            return Err(Failed);
        }
        match builder.advance(SLICE, |face, glyph| ink(&request.shaper, face, glyph)) {
            Ok(true) => {}
            Ok(false) => break,
            Err(_) => return Err(Failed),
        }
    }
    Ok(Prepared {
        index: Some(builder.finish_horizontal().ok_or(Failed)?),
        geometry,
        measured_width,
    })
}

fn deliver(request: &Request, prepared: Result<Prepared, Failed>) -> bool {
    let mut ready = lock(&request.slot.ready);
    if request.slot.cancelled.load(Ordering::Relaxed) {
        return false;
    }
    *ready = Some(prepared);
    true
}

fn ink(shaper: &LineShaper, face: FaceId, glyph: u16) -> Rect {
    let pixels = shaper.pixels();
    match shaper.glyph_metrics(face, glyph) {
        Some(m) if m.width == 0 || m.height == 0 => Rect {
            left: 0.0,
            top: 0.0,
            width: 0.0,
            height: 0.0,
        },
        Some(m) => Rect {
            left: m.left as f32 - INK_MARGIN,
            top: m.top as f32 - INK_MARGIN,
            width: m.width as f32 + 2.0 * INK_MARGIN,
            height: m.height as f32 + 2.0 * INK_MARGIN,
        },
        // A face the shaper did not shape with cannot occur; were it to, the
        // glyph is assumed to reach well beyond any ordinary glyph.
        None => Rect {
            left: -2.0 * pixels - INK_MARGIN,
            top: -2.0 * pixels - INK_MARGIN,
            width: 6.0 * pixels + 2.0 * INK_MARGIN,
            height: 4.0 * pixels + 2.0 * INK_MARGIN,
        },
    }
}

/// Wake the window loop when an answer arrives, until the returned guard is
/// dropped. Without a wake, a host adopts the answer on its next poll.
#[must_use]
pub fn wake_with(wake: impl Fn() + Send + Sync + 'static) -> WakeGuard {
    queue::set_wake(Some(Arc::new(wake)));
    WakeGuard(())
}

pub struct WakeGuard(());
impl Drop for WakeGuard {
    fn drop(&mut self) {
        queue::set_wake(None);
    }
}

#[cfg(not(any(test, feature = "test-support")))]
mod queue {
    use super::{deliver, lock, prepare, Failed, Request, Slot};
    use std::collections::VecDeque;
    use std::sync::{Arc, Condvar, Mutex, Once};

    type Wake = Arc<dyn Fn() + Send + Sync>;

    #[derive(Default)]
    struct Mailbox {
        requests: Mutex<VecDeque<Request>>,
        arrived: Condvar,
    }

    static MAILBOX: Mutex<Option<Arc<Mailbox>>> = Mutex::new(None);
    static WAKE: Mutex<Option<Wake>> = Mutex::new(None);
    static UNAVAILABLE: Once = Once::new();

    pub(super) fn set_wake(wake: Option<Wake>) {
        *lock(&WAKE) = wake;
    }

    fn mailbox() -> Option<Arc<Mailbox>> {
        let mut current = lock(&MAILBOX);
        if let Some(mailbox) = current.as_ref() {
            return Some(mailbox.clone());
        }
        let mailbox = Arc::new(Mailbox::default());
        let worker = mailbox.clone();
        if std::thread::Builder::new()
            .name("field-layout".into())
            .spawn(move || run(&worker))
            .is_err()
        {
            UNAVAILABLE.call_once(|| {
                eprintln!("Long text could not be prepared in the background.");
            });
            // The field records Failed. Only a later request for a new
            // display revision can try starting the worker again.
            return None;
        }
        *current = Some(mailbox.clone());
        Some(mailbox)
    }

    pub(super) fn push(request: Request) -> Option<()> {
        let mailbox = mailbox()?;
        lock(&mailbox.requests).push_back(request);
        mailbox.arrived.notify_one();
        Some(())
    }

    pub(super) fn forget(slot: &Arc<Slot>) {
        if let Some(mailbox) = lock(&MAILBOX).clone() {
            lock(&mailbox.requests).retain(|request| !Arc::ptr_eq(&request.slot, slot));
        }
    }

    fn run(mailbox: &Mailbox) {
        loop {
            let request = {
                let mut requests = lock(&mailbox.requests);
                loop {
                    if let Some(request) = requests.pop_front() {
                        break request;
                    }
                    requests = mailbox
                        .arrived
                        .wait(requests)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            };
            // A panic while shaping one line must not end layout for every
            // later one, nor leave anything waiting for that line for good.
            let prepared =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| prepare(&request)))
                    .unwrap_or(Err(Failed));
            if deliver(&request, prepared) {
                let wake = lock(&WAKE).clone();
                if let Some(wake) = wake {
                    wake();
                }
            }
        }
    }
}

/// Tests have no worker thread. By default a request is answered the moment
/// it is made, so a test that paints sees what it always saw; a toolkit test
/// can instead hold requests on its own thread and answer them one by one.
#[cfg(any(test, feature = "test-support"))]
mod queue {
    use super::{deliver, prepare, Request, Slot};
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::sync::Arc;

    type Wake = Arc<dyn Fn() + Send + Sync>;

    thread_local! {
        static HELD: Cell<bool> = const { Cell::new(false) };
        static REQUESTS: RefCell<VecDeque<Request>> = const { RefCell::new(VecDeque::new()) };
        static SHAPED: Cell<usize> = const { Cell::new(0) };
        static WAKES: Cell<usize> = const { Cell::new(0) };
        static FAIL: Cell<bool> = const { Cell::new(false) };
        static FAIL_SUBMIT: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn set_wake(_wake: Option<Wake>) {}

    pub(super) fn push(request: Request) -> Option<()> {
        if FAIL_SUBMIT.replace(false) {
            return None;
        }
        if HELD.get() {
            REQUESTS.with_borrow_mut(|requests| requests.push_back(request));
        } else {
            answer(&request);
        }
        Some(())
    }

    pub(super) fn forget(slot: &Arc<Slot>) {
        // A ticket dropped while this thread's queue is being answered is
        // forgotten by the answer itself: its slot is already cancelled.
        let _ = REQUESTS.try_with(|requests| {
            if let Ok(mut requests) = requests.try_borrow_mut() {
                requests.retain(|request| !Arc::ptr_eq(&request.slot, slot));
            }
        });
    }

    pub(super) fn shaped() {
        SHAPED.set(SHAPED.get() + 1);
    }

    fn answer(request: &Request) {
        let prepared = if FAIL.replace(false) {
            Err(super::Failed)
        } else {
            prepare(request)
        };
        if deliver(request, prepared) {
            WAKES.set(WAKES.get() + 1);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_next() {
        FAIL.set(true);
    }

    #[cfg(test)]
    pub fn fail_submission() {
        FAIL_SUBMIT.set(true);
    }

    pub fn hold(held: bool) {
        HELD.set(held);
        if !held {
            FAIL.set(false);
            FAIL_SUBMIT.set(false);
        }
    }

    pub fn step() -> bool {
        let Some(request) = REQUESTS.with_borrow_mut(VecDeque::pop_front) else {
            return false;
        };
        answer(&request);
        true
    }

    #[cfg(test)]
    pub fn held() -> usize {
        REQUESTS.with_borrow(VecDeque::len)
    }

    #[cfg(test)]
    /// The source copies held requests still keep, for proving custody ended.
    pub fn held_sources() -> Vec<std::sync::Weak<str>> {
        REQUESTS.with_borrow(|requests| {
            requests
                .iter()
                .map(|request| Arc::downgrade(&request.shown))
                .collect()
        })
    }

    #[cfg(test)]
    pub fn counts() -> (usize, usize) {
        (SHAPED.get(), WAKES.get())
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use queue::fail_next;
#[cfg(test)]
pub use queue::{counts, fail_submission, held, held_sources};
#[cfg(any(test, feature = "test-support"))]
pub use queue::{hold, step};

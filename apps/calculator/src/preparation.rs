//! Uninterruptible GPU calls (open, surface, pipeline build) run on one worker thread; the window
//! never blocks on custody and falls back to CPU if busy, not ready for [`App::analysis_revision`],
//! or poisoned.
//! Unstarted asks are replaced while in-flight builds finish on the same card; closing never waits,
//! and the worker drops the renderer and window hold on its own thread even on panic.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError};

use crate::analysis::Drawing;
use crate::app::App;
use crate::shader::Program;

/// The programs one analysis is drawn by, single precision first.
pub type Programs = [Option<Arc<Program>>; 2];

pub trait Prepares: Send + 'static {
    fn prepare(&mut self, revision: u64, programs: &Programs) -> bool;
}

pub type Setup<R> = Box<dyn FnOnce() -> Option<R> + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Preparing,
    Ready(u64),
    /// The card cannot draw this analysis, which is not asked about again.
    Refused(u64),
    /// There is no card for this window: none could be opened, or its
    /// worker stopped. The processor draws everything.
    Unavailable,
}

struct Ask {
    revision: u64,
    programs: Programs,
    epoch: u64,
}

/// What the window and the worker say to each other. Held only for a few
/// instructions at a time, never across a call into the driver.
struct Control<R> {
    /// The ask the worker has not taken yet; a newer one replaces it.
    latest: Option<Ask>,
    /// How to open the card, taken with the first ask.
    setup: Option<Setup<R>>,
    status: Status,
    closed: bool,
    /// A new number every time the window's demand changes — a new ask, or
    /// none at all while a line is being changed. An ask the worker took
    /// under an earlier epoch is never built, nor said to be ready.
    epoch: u64,
}

struct Shared<R> {
    /// The renderer: filled and emptied only by the worker, borrowed by the
    /// window without ever waiting for it.
    custody: Mutex<Option<R>>,
    control: Mutex<Control<R>>,
    asked: Condvar,
    answered: Condvar,
    wake: Wake,
}

impl<R> Shared<R> {
    fn control(&self) -> MutexGuard<'_, Control<R>> {
        self.control.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, change: impl FnOnce(&mut Control<R>)) {
        change(&mut self.control());
        self.answered.notify_all();
        (self.wake)();
    }
}

pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Process exit runs graphics driver cleanup, which crashes if a worker is still dropping a device.
#[derive(Debug, Default)]
pub struct Gone {
    holding: seeddesk_wait::Shared<bool>,
}

impl Gone {
    fn hold(&self) {
        self.holding.update(|holding| *holding = true);
    }

    fn let_go(&self) {
        self.holding.update(|holding| *holding = false);
    }

    pub fn wait(&self, within: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + within;
        self.holding
            .wait_until(
                &|| {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    (!remaining.is_zero()).then_some(remaining)
                },
                |holding| !*holding,
            )
            .is_some()
    }
}

/// Lets go of a [`Gone`] however the worker ends, a panic included.
struct Letting(Arc<Gone>);

impl Drop for Letting {
    fn drop(&mut self) {
        self.0.let_go();
    }
}

pub struct Card<R: Prepares> {
    shared: Option<Arc<Shared<R>>>,
    wake: Wake,
    asked: Option<u64>,
    seen: Status,
    unavailable: bool,
    #[cfg(test)]
    manual: bool,
    gone: Arc<Gone>,
}

pub struct Borrowed<'a, R>(MutexGuard<'a, Option<R>>);

impl<R> std::ops::Deref for Borrowed<'_, R> {
    type Target = R;
    fn deref(&self) -> &R {
        self.0.as_ref().expect("a borrowed card holds its renderer")
    }
}

impl<R> std::ops::DerefMut for Borrowed<'_, R> {
    fn deref_mut(&mut self) -> &mut R {
        self.0.as_mut().expect("a borrowed card holds its renderer")
    }
}

/// The analysis on show, when it is a picture of the plane the card draws
/// and no newer line is being worked out.
pub fn wanted(app: &App) -> Option<u64> {
    let picture = matches!(
        app.analysis.drawing(),
        Some(
            Drawing::Field
                | Drawing::Domain
                | Drawing::Escape
                | Drawing::Phase
                | Drawing::Space
                | Drawing::Solid
        )
    );
    (picture && app.pending.is_none()).then_some(app.analysis_revision)
}

impl<R: Prepares> Card<R> {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            shared: None,
            wake: Arc::new(wake),
            asked: None,
            seen: Status::Preparing,
            unavailable: false,
            #[cfg(test)]
            manual: false,
            gone: Arc::default(),
        }
    }

    /// What says when this card's worker has put down everything it held,
    /// which the process waits on before it ends.
    pub fn gone(&self) -> Arc<Gone> {
        Arc::clone(&self.gone)
    }

    #[cfg(test)]
    pub fn unavailable() -> Self {
        let mut card = Self::new(|| {});
        card.unavailable = true;
        card
    }

    /// Ask for `revision` with `programs` (or `None` to withdraw), lazily calling `setup` on the
    /// worker at the first ask and replacing any unstarted ask.
    /// Asking the same `revision` again is a no-op so card-refused revisions are never retried.
    pub fn ask(
        &mut self,
        revision: Option<u64>,
        programs: &Programs,
        setup: impl FnOnce() -> Option<Setup<R>>,
    ) {
        if self.unavailable || revision == self.asked {
            return;
        }
        self.asked = revision;
        let Some(revision) = revision else {
            // A line being changed drops what was not started for the line
            // before it, and what was started is not built once it returns;
            // what is ready stays on show meanwhile.
            if let Some(shared) = &self.shared {
                let mut control = shared.control();
                control.latest = None;
                control.epoch += 1;
            }
            return;
        };
        if self.shared.is_none() && !self.start(setup) {
            return;
        }
        let Some(shared) = &self.shared else {
            return;
        };
        {
            let mut control = shared.control();
            if control.status == Status::Unavailable {
                return;
            }
            control.epoch += 1;
            control.latest = Some(Ask {
                revision,
                programs: programs.clone(),
                epoch: control.epoch,
            });
            control.status = Status::Preparing;
        }
        shared.asked.notify_one();
    }

    /// The window's demand is now `revision`: anything else asked before is
    /// withdrawn at once, without a frame and without opening anything. A new
    /// ask is made when the window next draws through [`Card::ask`].
    pub fn withdraw_unless(&mut self, revision: Option<u64>) {
        if self.asked.is_some() && self.asked != revision {
            self.ask(None, &[None, None], || None);
        }
    }

    fn start(&mut self, setup: impl FnOnce() -> Option<Setup<R>>) -> bool {
        let Some(setup) = setup() else {
            // A window with no surface, such as a test's, has no card.
            self.unavailable = true;
            return false;
        };
        let wake = Arc::clone(&self.wake);
        let shared = Arc::new(Shared {
            custody: Mutex::new(None),
            control: Mutex::new(Control {
                latest: None,
                setup: Some(setup),
                status: Status::Preparing,
                closed: false,
                epoch: 0,
            }),
            asked: Condvar::new(),
            answered: Condvar::new(),
            wake,
        });
        #[cfg(test)]
        if self.manual {
            self.shared = Some(shared);
            return true;
        }
        let worker = Arc::clone(&shared);
        self.gone.hold();
        let letting = Letting(Arc::clone(&self.gone));
        let started = std::thread::Builder::new()
            .name("calculator-card".to_owned())
            .spawn(move || {
                let _letting = letting;
                work(&worker);
            });
        match started {
            // The worker is never joined: it ends on its own once told.
            Ok(_) => {
                self.shared = Some(shared);
                true
            }
            Err(trouble) => {
                eprintln!(
                    "calculator: pictures of the plane are drawn by the processor: the graphics card's worker could not start: {trouble}"
                );
                self.unavailable = true;
                false
            }
        }
    }

    pub fn status(&self) -> Status {
        if self.unavailable {
            return Status::Unavailable;
        }
        self.shared
            .as_ref()
            .map_or(Status::Preparing, |shared| shared.control().status)
    }

    /// Block until the last-asked revision is ready, refused, or unavailable (no-op if nothing is
    /// asked).
    /// Used only by the footage recorder build whose clock pauses while drawing; live windows never
    /// wait for the card.
    pub fn await_answer(&self) {
        let (Some(shared), Some(_)) = (&self.shared, self.asked) else {
            return;
        };
        let mut control = shared.control();
        while control.status == Status::Preparing && !control.closed {
            control = shared
                .answered
                .wait(control)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub fn changed(&mut self) -> bool {
        let status = self.status();
        if status == Status::Unavailable {
            self.unavailable = true;
        }
        std::mem::replace(&mut self.seen, status) != status
    }

    /// What wakes the window, for the renderer's own frame worker as well.
    pub fn wake(&self) -> Wake {
        Arc::clone(&self.wake)
    }

    pub fn borrow(&self, revision: u64) -> Option<Borrowed<'_, R>> {
        if self.unavailable {
            return None;
        }
        let shared = self.shared.as_ref()?;
        let ready = || {
            let control = shared.control();
            !control.closed && control.status == Status::Ready(revision)
        };
        if !ready() {
            return None;
        }
        let custody = match shared.custody.try_lock() {
            Ok(custody) => custody,
            // Busy, or left broken by a worker's panic: the processor draws.
            Err(TryLockError::WouldBlock | TryLockError::Poisoned(_)) => return None,
        };
        // The worker cannot have changed the renderer without custody, but
        // the status may have moved on while it was taken.
        (custody.is_some() && ready()).then_some(Borrowed(custody))
    }

    pub fn give_up(&mut self) {
        self.unavailable = true;
        self.close();
    }

    pub fn close(&mut self) {
        if let Some(shared) = &self.shared {
            {
                let mut control = shared.control();
                control.closed = true;
                control.latest = None;
                control.epoch += 1;
            }
            shared.asked.notify_one();
        }
    }
}

impl<R: Prepares> Drop for Card<R> {
    fn drop(&mut self) {
        self.close();
    }
}

fn work<R: Prepares>(shared: &Arc<Shared<R>>) {
    let served = catch_unwind(AssertUnwindSafe(|| while serve_one(shared, true) {}));
    if served.is_err() {
        eprintln!(
            "calculator: the graphics card's worker stopped, so the processor draws every picture"
        );
    }
    put_down(shared);
}

fn serve_one<R: Prepares>(shared: &Shared<R>, wait: bool) -> bool {
    let (ask, setup) = {
        let mut control = shared.control();
        loop {
            if control.closed {
                return false;
            }
            if let Some(ask) = control.latest.take() {
                break (ask, control.setup.take());
            }
            if !wait {
                return true;
            }
            control = shared
                .asked
                .wait(control)
                .unwrap_or_else(PoisonError::into_inner);
        }
    };
    let mut custody = shared
        .custody
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if custody.is_none() {
        // Opened at the first ask; a setup the window handed over and the
        // worker never needed is dropped with it.
        match setup.and_then(|setup| setup()) {
            Some(renderer) => *custody = Some(renderer),
            None => {
                drop(custody);
                shared.publish(|control| control.status = Status::Unavailable);
                return false;
            }
        }
    }
    {
        let control = shared.control();
        if control.closed {
            return false;
        }
        // The window's demand moved on while the card was opened: the
        // opened card is kept, and only the newest demand is built.
        if control.epoch != ask.epoch {
            return true;
        }
    }
    let ready = custody
        .as_mut()
        .is_some_and(|renderer| renderer.prepare(ask.revision, &ask.programs));
    drop(custody);
    shared.publish(|control| {
        // Demand that moved on while it was built keeps the window's status
        // where the newer demand put it.
        if control.epoch == ask.epoch && !control.closed && control.status != Status::Unavailable {
            control.status = if ready {
                Status::Ready(ask.revision)
            } else {
                Status::Refused(ask.revision)
            };
        }
    });
    true
}

/// The last thing the worker does: say there is no card any more and drop
/// the renderer here, after every call into the driver, so the window's own
/// thread never pays for it.
fn put_down<R>(shared: &Shared<R>) {
    // What the window handed over is taken out under the lock and let go
    // after it: a setup holds the card's hold on the native window, whose
    // release must never keep the window's own status and close waiting.
    let (setup, latest) = {
        let mut control = shared.control();
        control.status = Status::Unavailable;
        control.closed = true;
        (control.setup.take(), control.latest.take())
    };
    drop(setup);
    drop(latest);
    let renderer = shared
        .custody
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    drop(renderer);
    shared.answered.notify_all();
    (shared.wake)();
}

#[cfg(test)]
impl<R: Prepares> Card<R> {
    fn manual(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let mut card = Self::new(wake);
        card.manual = true;
        card
    }

    fn step(&self) -> bool {
        self.shared
            .as_ref()
            .is_some_and(|shared| serve_one(shared, false))
    }

    fn end_worker(&self) {
        if let Some(shared) = &self.shared {
            put_down(shared);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic::AssertUnwindSafe;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread::ThreadId;

    use super::{Card, Prepares, Programs, Setup, Status};
    use crate::app::type_in;
    use crate::test_support::{plain_app, wake_channel};

    #[derive(Default)]
    struct Log {
        prepared: Vec<u64>,
        dropped_on: Option<ThreadId>,
    }

    struct Fake {
        log: Arc<Mutex<Log>>,
        refuse: Vec<u64>,
        panic_on: Option<u64>,
        /// Says it is building, then holds every build until let go.
        held: Option<(mpsc::Sender<u64>, mpsc::Receiver<()>)>,
    }

    impl Prepares for Fake {
        fn prepare(&mut self, revision: u64, _: &Programs) -> bool {
            if let Some((building, release)) = &self.held {
                building.send(revision).unwrap();
                let _ = release.recv();
            }
            assert_ne!(self.panic_on, Some(revision), "the driver broke");
            self.log.lock().unwrap().prepared.push(revision);
            !self.refuse.contains(&revision)
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.log.lock().unwrap().dropped_on = Some(std::thread::current().id());
        }
    }

    fn fake(log: &Arc<Mutex<Log>>) -> Fake {
        Fake {
            log: Arc::clone(log),
            refuse: Vec::new(),
            panic_on: None,
            held: None,
        }
    }

    fn opening(renderer: Fake) -> impl FnOnce() -> Option<Setup<Fake>> {
        move || Some(Box::new(move || Some(renderer)) as Setup<Fake>)
    }

    fn reopened() -> Option<Setup<Fake>> {
        unreachable!("opened once")
    }

    type GatedCard = (Card<Fake>, mpsc::Receiver<ThreadId>, mpsc::Sender<()>);
    type HeldCard = (
        Card<Fake>,
        mpsc::Receiver<u64>,
        mpsc::Sender<()>,
        mpsc::Receiver<()>,
    );

    fn gated_card(log: &Arc<Mutex<Log>>, wake: impl Fn() + Send + Sync + 'static) -> GatedCard {
        let (entered, inside) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let renderer = fake(log);
        let mut card = Card::new(wake);
        card.ask(Some(1), &NONE, move || {
            Some(Box::new(move || {
                entered.send(std::thread::current().id()).unwrap();
                let _ = gate.recv();
                Some(renderer)
            }) as Setup<Fake>)
        });
        (card, inside, release)
    }

    fn held_card(log: &Arc<Mutex<Log>>) -> HeldCard {
        let (building, started) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let (wake, wakes) = wake_channel();
        let mut renderer = fake(log);
        renderer.held = Some((building, held));
        let mut card = Card::new(wake);
        card.ask(Some(1), &NONE, opening(renderer));
        assert_eq!(started.recv().unwrap(), 1);
        (card, started, release, wakes)
    }

    fn wait_dropped(log: &Arc<Mutex<Log>>, wakes: &mpsc::Receiver<()>, mut on_wake: impl FnMut()) {
        while log.lock().unwrap().dropped_on.is_none() {
            wakes.recv().expect("the worker's last wake");
            on_wake();
        }
    }

    const NONE: Programs = [None, None];

    fn counting() -> (Arc<AtomicUsize>, impl Fn() + Send + Sync + 'static) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&wakes);
        (wakes, move || {
            counted.fetch_add(1, Ordering::SeqCst);
        })
    }

    /// Guards `await_answer` for the footage recorder build: blocks until the active build is ready
    /// or refused, and returns immediately when nothing is asked.
    #[test]
    fn a_window_that_waits_for_its_card_draws_the_line_on_it_once_answered() {
        let log = Arc::default();
        let (mut card, started, release, _wakes) = held_card(&log);
        assert_eq!(card.status(), Status::Preparing);
        assert!(card.borrow(1).is_none(), "the worker still builds");
        let releasing = std::thread::spawn({
            let release = release.clone();
            move || release.send(()).unwrap()
        });
        card.await_answer();
        releasing.join().unwrap();
        assert_eq!(card.status(), Status::Ready(1));
        assert!(
            card.borrow(1).is_some(),
            "the card is free once it answered"
        );
        card.ask(Some(2), &NONE, reopened);
        assert_eq!(started.recv().unwrap(), 2);
        let releasing = std::thread::spawn(move || release.send(()).unwrap());
        card.await_answer();
        releasing.join().unwrap();
        assert_eq!(card.status(), Status::Ready(2));
        card.ask(None, &NONE, reopened);
        card.await_answer();
        let mut empty = Card::<Fake>::new(|| {});
        empty.await_answer();
        empty.ask(None, &NONE, reopened);
        empty.await_answer();
    }

    #[test]
    fn the_window_draws_with_the_processor_until_the_worker_has_prepared_the_card() {
        let log = Arc::default();
        let (wakes, wake) = counting();
        let mut card = Card::manual(wake);
        card.ask(Some(7), &NONE, opening(fake(&log)));
        assert_eq!(card.status(), Status::Preparing);
        assert!(card.borrow(7).is_none(), "nothing is opened on the window");
        assert!(log.lock().unwrap().prepared.is_empty());
        assert!(card.step());
        assert_eq!(card.status(), Status::Ready(7));
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "the window is woken");
        assert!(card.changed());
        assert!(!card.changed(), "once");
        assert!(card.borrow(7).is_some());
        assert!(
            card.borrow(8).is_none(),
            "only for the analysis it was made for"
        );
    }

    #[test]
    fn a_newer_ask_replaces_one_not_started_and_a_refusal_is_not_tried_again() {
        let log = Arc::default();
        let mut card = Card::manual(|| {});
        let mut renderer = fake(&log);
        renderer.refuse.push(3);
        card.ask(Some(1), &NONE, opening(renderer));
        card.ask(Some(2), &NONE, reopened);
        card.ask(Some(3), &NONE, reopened);
        assert!(card.step());
        assert_eq!(log.lock().unwrap().prepared, [3], "only the latest");
        assert_eq!(card.status(), Status::Refused(3));
        card.ask(Some(3), &NONE, reopened);
        assert!(card.step());
        assert_eq!(log.lock().unwrap().prepared, [3], "never retried");
        card.ask(Some(4), &NONE, reopened);
        card.ask(None, &NONE, reopened);
        assert!(card.step());
        assert_eq!(log.lock().unwrap().prepared, [3]);
        card.ask(Some(5), &NONE, reopened);
        assert!(card.step());
        assert_eq!(card.status(), Status::Ready(5));
        card.ask(None, &NONE, reopened);
        assert!(
            card.borrow(5).is_some(),
            "the picture stays while a line is typed"
        );
    }

    #[test]
    fn a_card_that_cannot_be_opened_leaves_everything_to_the_processor() {
        let mut card: Card<Fake> = Card::manual(|| {});
        card.ask(Some(1), &NONE, || Some(Box::new(|| None) as Setup<Fake>));
        assert!(!card.step(), "the worker ends");
        card.end_worker();
        assert!(card.changed());
        assert_eq!(card.status(), Status::Unavailable);
        card.ask(Some(2), &NONE, reopened);
        assert!(card.borrow(2).is_none());
        let mut bare: Card<Fake> = Card::manual(|| {});
        bare.ask(Some(1), &NONE, || None);
        assert_eq!(bare.status(), Status::Unavailable);
    }

    #[test]
    fn a_renderer_left_broken_by_a_panic_is_never_borrowed_and_is_put_down_by_the_worker() {
        let log = Arc::default();
        let mut card = Card::manual(|| {});
        let mut renderer = fake(&log);
        renderer.panic_on = Some(2);
        card.ask(Some(1), &NONE, opening(renderer));
        assert!(card.step());
        card.ask(Some(2), &NONE, reopened);
        let shared = Arc::clone(card.shared.as_ref().unwrap());
        let panicked =
            std::panic::catch_unwind(AssertUnwindSafe(|| super::serve_one(&shared, false)));
        assert!(panicked.is_err());
        assert!(shared.custody.is_poisoned());
        assert!(card.borrow(1).is_none());
        assert!(card.borrow(2).is_none());
        card.end_worker();
        assert_eq!(card.status(), Status::Unavailable);
        assert!(log.lock().unwrap().dropped_on.is_some(), "put down");
    }

    #[test]
    fn closing_while_the_card_opens_waits_for_nothing_and_the_worker_puts_it_down() {
        let log = Arc::default();
        let (wake, wakes) = wake_channel();
        let (mut card, inside, release) = gated_card(&log, wake);
        let worker = inside.recv().expect("the worker opens the card");
        assert_ne!(worker, std::thread::current().id());
        card.close();
        assert!(card.borrow(1).is_none());
        drop(card);
        assert!(log.lock().unwrap().dropped_on.is_none(), "still opening");
        release.send(()).unwrap();
        // The worker wakes the window once more, as its last act, after the
        // renderer is down.
        wait_dropped(&log, &wakes, || {});
        let log = log.lock().unwrap();
        assert_eq!(log.dropped_on, Some(worker), "put down on the worker");
        assert!(
            log.prepared.is_empty(),
            "nothing prepared for a closed window"
        );
    }

    /// Process shutdown must wait on `Gone` before exiting because tearing down while a GPU device
    /// is still dropping crashes the driver; verifies `Gone` stays held until drop finishes and is
    /// immediately ready if never opened.
    #[test]
    fn the_process_can_wait_for_the_worker_to_put_the_card_down() {
        let never = Card::<Fake>::new(|| {});
        assert!(never.gone().wait(std::time::Duration::ZERO), "nothing held");
        let log = Arc::default();
        let (card, inside, release) = gated_card(&log, || {});
        let gone = card.gone();
        inside.recv().expect("the worker opens the card");
        drop(card);
        assert!(
            !gone.wait(std::time::Duration::from_millis(20)),
            "still held while the worker is busy with it"
        );
        release.send(()).unwrap();
        assert!(
            gone.wait(std::time::Duration::from_secs(600)),
            "let go once down"
        );
        assert!(
            log.lock().unwrap().dropped_on.is_some(),
            "and the card is down by then"
        );
    }

    #[test]
    fn a_card_opened_after_its_demand_was_withdrawn_builds_nothing_for_it() {
        let log = Arc::default();
        let mut card = Card::manual(|| {});
        let reach: Arc<Mutex<Option<Arc<super::Shared<Fake>>>>> = Arc::default();
        let inside = Arc::clone(&reach);
        let renderer = fake(&log);
        card.ask(Some(1), &NONE, move || {
            Some(Box::new(move || {
                let shared = inside.lock().unwrap().clone().unwrap();
                let mut control = shared.control();
                control.epoch += 1;
                control.latest = None;
                drop(control);
                Some(renderer)
            }) as Setup<Fake>)
        });
        *reach.lock().unwrap() = card.shared.clone();
        assert!(card.step());
        assert!(log.lock().unwrap().prepared.is_empty(), "nothing built");
        assert_eq!(card.status(), Status::Preparing);
        card.ask(Some(2), &NONE, reopened);
        assert!(card.step());
        assert_eq!(log.lock().unwrap().prepared, [2]);
        assert_eq!(card.status(), Status::Ready(2));
    }

    #[test]
    fn a_build_whose_demand_moved_on_is_never_ready_and_the_newest_is_built() {
        let log = Arc::default();
        let (mut card, started, release, wakes) = held_card(&log);
        card.withdraw_unless(None);
        release.send(()).unwrap();
        wakes.recv().expect("the build finishes");
        assert_ne!(card.status(), Status::Ready(1));
        assert!(card.borrow(1).is_none());
        card.ask(Some(2), &NONE, reopened);
        assert_eq!(started.recv().unwrap(), 2);
        card.ask(Some(3), &NONE, reopened);
        release.send(()).unwrap();
        assert_eq!(started.recv().unwrap(), 3);
        release.send(()).unwrap();
        while card.status() != Status::Ready(3) {
            wakes.recv().expect("the newest is built");
        }
        assert_eq!(log.lock().unwrap().prepared, [1, 2, 3]);
        drop(release);
        card.close();
    }

    #[test]
    fn a_worker_that_panics_puts_the_card_down_on_its_own_thread() {
        let log = Arc::default();
        let (opened, on) = mpsc::channel();
        let (wake, wakes) = wake_channel();
        let mut renderer = fake(&log);
        renderer.panic_on = Some(1);
        let mut card = Card::new(wake);
        card.ask(Some(1), &NONE, move || {
            Some(Box::new(move || {
                opened.send(std::thread::current().id()).unwrap();
                Some(renderer)
            }) as Setup<Fake>)
        });
        let worker = on.recv().expect("the worker opens the card");
        wait_dropped(&log, &wakes, || {});
        assert_eq!(log.lock().unwrap().dropped_on, Some(worker));
        assert!(card.changed());
        assert_eq!(card.status(), Status::Unavailable);
        assert!(card.borrow(1).is_none());
        card.ask(Some(2), &NONE, reopened);
    }

    #[test]
    fn a_build_finished_after_the_window_closed_is_never_ready() {
        let log = Arc::default();
        let (mut card, _started, release, wakes) = held_card(&log);
        card.close();
        release.send(()).unwrap();
        wait_dropped(&log, &wakes, || assert!(card.borrow(1).is_none()));
        assert_eq!(card.status(), Status::Unavailable);
    }

    #[test]
    fn only_the_accepted_picture_of_the_plane_is_asked_for() {
        let mut app = plain_app("sin(z)");
        assert_eq!(super::wanted(&app), Some(app.analysis_revision));
        app.hold_work();
        type_in(&mut app, "+1");
        assert!(app.pending.is_some());
        assert_eq!(super::wanted(&app), None, "a line still being worked out");
        app.complete_work();
        assert_eq!(super::wanted(&app), Some(app.analysis_revision));
        assert_eq!(super::wanted(&plain_app("2+2")), None);
    }
}

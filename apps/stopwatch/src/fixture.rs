//! Test fixtures starting at epoch 0 so moments are plain ms offsets, with per-test dirs under
//! build output (parallel-safe, cleaned by `cargo clean`).
//! Alarms are driven deterministically and never reach a sound server.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_services::localtime::TimeZone;
use seeddesk_app_services::regional::{Language, Preferences, Region};
use seeddesk_app_window::shell::test::TestWindow;
use seeddesk_ui::appearance::{self, Snapshot};

use crate::app::{Action, App, Tab, TickDamage};
use crate::clock::{Clock, Operation, Receipt, Request, PROTOCOL};
use crate::format::Millis;
use crate::model::{Countdown, Missed, Moment, RanOut, Session};
use crate::owner::{Event, Reply};
use crate::store::{scratch, Store};
use crate::Stopwatch;

/// Restores the thread-local appearance snapshot on drop, even when a test panics.
pub struct AppearanceGuard(Snapshot);

impl AppearanceGuard {
    pub fn adopt(snapshot: Snapshot) -> Self {
        let saved = appearance::current();
        appearance::adopt(snapshot);
        Self(saved)
    }

    pub fn with(change: impl FnOnce(&mut Snapshot)) -> Self {
        let saved = appearance::current();
        let mut next = saved.clone();
        change(&mut next);
        appearance::adopt(next);
        Self(saved)
    }
}

impl Drop for AppearanceGuard {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

pub fn german() -> Preferences {
    Preferences {
        language: Language::German,
        language_selected: true,
        region: Some(Region::Germany),
        ..Preferences::default()
    }
}

pub(crate) fn request(epoch: u64, identity: u64, moment: u64, operation: Operation) -> Request {
    Request {
        protocol: PROTOCOL,
        epoch,
        identity,
        moment,
        operation,
    }
}

pub(crate) fn clock_apply(
    clock: &mut Clock,
    view: u64,
    identity: u64,
    moment: u64,
    operation: Operation,
) -> Receipt {
    let epoch = clock.epoch;
    clock.apply(view, request(epoch, identity, moment, operation))
}

fn deliver_snapshot(app: &mut App, snapshot: crate::clock::Snapshot) {
    app.clock_event(Event::State(Box::new(Reply {
        snapshot,
        receipt: None,
    })));
}

pub(crate) fn refresh(app: &mut App, clock: &Clock) {
    deliver_snapshot(app, clock.snapshot());
}

#[track_caller]
pub(crate) fn connected(name: &str, clock: &Clock) -> (App, Rc<RefCell<Vec<Request>>>) {
    let mut app = app(name);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let sent = requests.clone();
    app.connect_with(
        move |request| {
            sent.borrow_mut().push(request);
            Ok(())
        },
        || Ok(()),
    );
    refresh(&mut app, clock);
    (app, requests)
}

#[track_caller]
pub(crate) fn deliver(
    clock: &mut Clock,
    view_id: u64,
    app: &mut App,
    requests: &Rc<RefCell<Vec<Request>>>,
) {
    let request = requests.borrow_mut().remove(0);
    let receipt = clock.apply(view_id, request);
    app.clock_event(Event::State(Box::new(Reply {
        snapshot: clock.snapshot(),
        receipt: Some(receipt),
    })));
}

#[track_caller]
pub(crate) fn finish_save(app: &mut App, clock: &mut Clock, result: Result<(), &str>) {
    let save = clock.begin_save().expect("a pending save");
    clock.saved(save.revision, result.map_err(str::to_owned));
    refresh(app, clock);
}

pub(crate) fn point_at(app: &mut App, area: Rect) {
    let (x, y) = area.middle();
    app.pointer_moved(x, y);
}

pub(crate) fn click(app: &mut App, area: Rect) -> bool {
    point_at(app, area);
    app.press();
    app.release()
}

#[track_caller]
pub(crate) fn control_area(app: &App, action: Action) -> Rect {
    crate::layout::compute(app)
        .controls
        .iter()
        .find(|button| button.control.action == action)
        .expect("requested control button")
        .area
}

#[track_caller]
pub(crate) fn click_control(app: &mut App, action: Action) -> bool {
    let area = control_area(app, action);
    click(app, area)
}

pub(crate) fn control_states(app: &App) -> Vec<(&'static str, bool)> {
    app.controls()
        .iter()
        .map(|control| (control.label, control.enabled))
        .collect()
}

#[track_caller]
pub(crate) fn quiet_watch(name: &str) -> (crate::background::Watch, Store) {
    let store = Store::open(scratch(name)).expect("a store");
    let home = store.path().parent().unwrap().to_owned();
    let mut watch = crate::background::Watch::new(store.clone(), home, TimeZone::utc());
    watch.quiet_for_test();
    (watch, store)
}

#[track_caller]
pub(crate) fn countdowns(name: &str, specs: &[(&str, Option<Millis>)]) -> App {
    let mut app = app(name);
    app.tab = Tab::Countdown;
    for (index, (label, duration)) in specs.iter().enumerate() {
        if index > 0 {
            app.add_countdown();
        }
        if !label.is_empty() {
            rename(&mut app, index, (*label).to_owned());
        }
        if let Some(total) = duration {
            app.run_countdown(*total);
        }
    }
    app
}

pub type Window = TestWindow<Stopwatch>;

/// Opens `app` in `seeddesk_app_window::shell::test` at its default size, pinning the shell wall
/// clock to `app.now` until moved
/// so key and pointer events arrive at that exact timestamp.
#[must_use]
#[track_caller]
pub fn window(app: App) -> Window {
    let at = UNIX_EPOCH + Duration::from_millis(app.now);
    let mut window = TestWindow::open(
        seeddesk_app_ui::this_application!(),
        crate::window(),
        |_, window| Stopwatch::new(app, window),
    );
    window.set_wall(at);
    window
}

#[must_use]
#[track_caller]
pub fn app(name: &str) -> App {
    with(name, Session::default())
}

#[must_use]
#[track_caller]
pub fn with(name: &str, session: Session) -> App {
    let store = Store::open(scratch(name)).expect("a store");
    store.save(&session).expect("a written clock");
    let mut app = App::new(
        Text::new().expect("the compiled-in font"),
        store,
        session,
        // A clock with nothing behind it, so a written time of day is the same
        // time of day on every machine this suite runs on.
        TimeZone::utc(),
        0,
    );
    if !app.session.missed.is_empty() {
        connect(&mut app);
    }
    app
}

#[must_use]
#[track_caller]
pub fn lapped(name: &str, count: usize) -> App {
    let mut app = app(name);
    app.act(Action::StartStop);
    for index in 0..count {
        app.now = (index as Moment + 1) * 4_250;
        app.act(Action::Lap);
    }
    app.said.clear();
    app
}

/// A window opened onto a clock whose one countdown ran out while it was
/// closed.
#[must_use]
#[track_caller]
pub fn reopened(name: &str, total: Millis, at: Moment) -> App {
    let mut session = Session::default();
    session.countdowns[0].set = total;
    session.countdowns[0].countdown = Countdown::Ringing(RanOut {
        total,
        at,
        started: at.saturating_sub(total),
    });
    session.missed = vec![Missed {
        name: String::new(),
        total,
        at,
    }];
    let mut app = with(name, session);
    app.tab = Tab::Countdown;
    app
}

/// A synchronous executor for the real owner reducer and notification sink.
/// It supplies replies only after the view records its pending request.
pub(crate) struct Owner {
    pub clock: crate::clock::Clock,
    store: Store,
    watch: crate::background::Watch,
    replies: std::collections::VecDeque<crate::owner::Reply>,
}
impl Owner {
    fn save(&mut self) {
        while let Some(save) = self.clock.begin_save() {
            let result = self
                .store
                .save(&save.session)
                .map_err(|reason| reason.to_string());
            let failed = result.is_err();
            self.clock.saved(save.revision, result);
            if failed {
                break;
            }
        }
    }
    fn follow(&mut self) {
        self.watch
            .owner_follow(&self.clock.session, self.clock.ringing);
    }
}
#[track_caller]
pub(crate) fn connect(app: &mut App) {
    if app.view.is_some() {
        return;
    }
    let mut clock = crate::clock::Clock::new(app.session.clone(), 1);
    clock.views = 1;
    let mut watch = crate::background::Watch::new(
        app.store.clone(),
        app.store.path().parent().unwrap().to_owned(),
        TimeZone::utc(),
    );
    watch.quiet_for_test();
    let owner = std::rc::Rc::new(std::cell::RefCell::new(Owner {
        clock,
        watch,
        store: app.store.clone(),
        replies: Default::default(),
    }));
    let sent = owner.clone();
    app.connect_with(
        move |request| {
            let mut owner = sent.borrow_mut();
            let receipt = owner.clock.apply(1, request);
            owner.follow();
            owner.save();
            let snapshot = owner.clock.snapshot();
            owner.replies.push_back(crate::owner::Reply {
                snapshot,
                receipt: Some(receipt),
            });
            Ok(())
        },
        || Ok(()),
    );
    app.test_owner = Some(owner.clone());
    // Release the owner borrow before delivering: clock_event may send back into it.
    let snapshot = owner.borrow().clock.snapshot();
    deliver_snapshot(app, snapshot);
}
pub(crate) fn pump(app: &mut App) {
    let Some(owner) = app.test_owner.clone() else {
        return;
    };
    loop {
        let next = owner.borrow_mut().replies.pop_front();
        let Some(reply) = next else {
            break;
        };
        app.clock_event(Event::State(Box::new(reply)));
    }
}
/// Move the owner and the display on the same manual wall clock.
#[track_caller]
pub fn advance(app: &mut App, now: Moment) -> TickDamage {
    connect(app);
    let mut damage = app.tick(now);
    let Some(owner) = app.test_owner.clone() else {
        return damage;
    };
    let snapshot = {
        let mut owner = owner.borrow_mut();
        let finished = owner.clock.settle(now);
        if !finished.is_empty() {
            damage = TickDamage::Full;
        }
        let session = owner.clock.session.clone();
        let timers = owner.clock.timers.clone();
        owner.watch.owner_finished(&session, &timers, &finished);
        owner.follow();
        owner.save();
        owner.clock.snapshot()
    };
    deliver_snapshot(app, snapshot);
    damage
}
#[track_caller]
pub fn ring(app: &mut App) {
    connect(app);
    let owner = app.test_owner.clone().expect("a fixture owner");
    let snapshot = {
        let mut owner = owner.borrow_mut();
        owner.clock.ringing = true;
        owner.watch.ring_for_test();
        owner.clock.snapshot()
    };
    deliver_snapshot(app, snapshot);
}
pub fn ringing(app: &mut App) -> bool {
    app.test_owner
        .as_ref()
        .is_some_and(|owner| owner.borrow_mut().watch.ringing_for_test())
}
pub fn notes(app: &mut App) -> Vec<(String, seeddesk_app_window::notifications::Notification)> {
    app.test_owner.as_ref().map_or_else(Vec::new, |owner| {
        owner.borrow_mut().watch.take_notes_for_test()
    })
}

/// Set up a timer name through the owner once this fixture has connected.
#[track_caller]
pub fn rename(app: &mut App, index: usize, name: String) {
    if app.view.is_none() {
        app.session.countdowns[index].name = name.clone();
        if app.picked == index {
            app.name_field.set(name);
        }
        return;
    }
    let owner = app.test_owner.clone().expect("the fixture owner");
    let snapshot = {
        let mut owner = owner.borrow_mut();
        let timer = owner.clock.timers[index];
        assert!(clock_apply(
            &mut owner.clock,
            2,
            0,
            app.now,
            Operation::Rename { timer, name },
        )
        .refusal
        .is_none());
        owner.save();
        owner.clock.snapshot()
    };
    deliver_snapshot(app, snapshot);
}

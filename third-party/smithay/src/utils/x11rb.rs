//! Helper utilities for using x11rb as an event source in calloop.
//!
//! The primary use for this module is XWayland integration but is also widely useful for an X11
//! backend in a compositor.

use std::{
    collections::{HashSet, VecDeque},
    fmt, io,
    sync::{Arc, Mutex, PoisonError},
    thread::JoinHandle,
};

use tracing::{error, warn};
use x11rb::{
    connection::Connection as _,
    protocol::{
        xproto::{Atom, ClientMessageEvent, ConnectionExt as _, EventMask, Window, CLIENT_MESSAGE_EVENT},
        Event,
    },
    rust_connection::RustConnection,
};

use calloop::{
    channel::Event as ChannelEvent,
    ping::{make_ping, Ping, PingError, PingSource},
    EventSource, Poll, PostAction, Readiness, Token, TokenFactory,
};

/// SeedDesk patch: maximum number of unhandled X11 events held per X server.
///
/// Each held event takes 72 bytes in the queue (56 bytes for [`Event`], whose
/// largest variant is `Error(X11Error)`, plus its optional repeat key), plus at
/// most 48 bytes of heap for an `Unknown` event's 32-byte payload. This caps
/// one X server's held events at roughly 8 MiB (about 11.5 MiB during the
/// queue's final growth).
///
/// The limit is 16 times the burst of the largest window storm the window
/// manager admits (4,096 tracked windows, one `CreateNotify` each), and covers
/// the broker's loop standing still for the supervisor's whole 30 s watchdog
/// while a program sends its window manager 2,000 events per second, far above
/// ordinary traffic.
pub const MAX_HELD_X_EVENTS: usize = 65_536;

/// SeedDesk patch: events dispatched per event-loop turn, matching the former
/// 5-slot calloop channel's `capacity + 1` per-turn dispatch bound.
const MAX_EVENTS_PER_TURN: usize = 6;

/// SeedDesk patch: bounding and repeat-coalescing rules for an [`X11Source`].
pub struct HeldEventRules {
    /// Maximum number of unhandled events kept in memory before ending the
    /// connection.
    pub limit: usize,
    /// Returns `Some((window, property))` for an event that only announces that
    /// a property has a new value to a reader that always reads the present
    /// value, or `None` for any event that must be kept individually.
    pub repeats: Box<dyn Fn(&Event) -> Option<(Window, Atom)> + Send>,
    /// Called once on the event thread when the queue exceeds `limit`, after
    /// the held events are dropped and before the connection is shut down and
    /// reported closed.
    pub on_overflow: Option<Box<dyn FnOnce() + Send>>,
}

impl fmt::Debug for HeldEventRules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeldEventRules")
            .field("limit", &self.limit)
            .field("has_on_overflow", &self.on_overflow.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Pushed {
    Held { first: bool },
    Repeated,
    Overflowed,
    Refused,
}

#[derive(Debug, PartialEq, Eq)]
enum Taken<T> {
    Event(T),
    Closed,
    Empty,
}

/// SeedDesk patch: bounded queue of unhandled X11 events that coalesces
/// repeated trailing property notifications without losing order across any
/// other event.
#[derive(Debug)]
struct HeldEvents<T> {
    events: VecDeque<(T, Option<(Window, Atom)>)>,
    /// Keys of the unbroken trailing run of keyed events at the back of
    /// `events`. Because duplicate keys within the run are dropped on push,
    /// `run.len() <= events.len()` always holds and `run.len()` equals the
    /// exact length of that trailing run.
    run: HashSet<(Window, Atom)>,
    refusing: bool,
    ended: bool,
}

impl<T> HeldEvents<T> {
    fn new() -> Self {
        Self {
            events: VecDeque::new(),
            run: HashSet::new(),
            refusing: false,
            ended: false,
        }
    }

    fn push(&mut self, item: T, key: Option<(Window, Atom)>, limit: usize) -> Pushed {
        if self.refusing {
            return Pushed::Refused;
        }
        if let Some(key) = key {
            if self.run.contains(&key) {
                return Pushed::Repeated;
            }
        }
        if self.events.len() >= limit {
            self.refusing = true;
            self.events = VecDeque::new();
            self.run = HashSet::new();
            return Pushed::Overflowed;
        }
        let first = self.events.is_empty();
        match key {
            Some(key) => {
                self.run.insert(key);
            }
            None => self.run.clear(),
        }
        self.events.push_back((item, key));
        Pushed::Held { first }
    }

    fn take(&mut self) -> Taken<T> {
        let Some((item, key)) = self.events.pop_front() else {
            return if self.ended {
                Taken::Closed
            } else {
                Taken::Empty
            };
        };
        if self.run.len() > self.events.len() {
            if let Some(key) = key {
                self.run.remove(&key);
            }
        }
        Taken::Event(item)
    }

    fn end(&mut self) {
        self.refusing = true;
        self.ended = true;
    }

    fn stop_accepting(&mut self) {
        self.refusing = true;
        self.events = VecDeque::new();
        self.run = HashSet::new();
    }

    fn wants_another_turn(&self) -> bool {
        !self.events.is_empty() || self.ended
    }
}

/// Integration of an x11rb X11 connection with calloop.
///
/// SeedDesk patch: an event thread drains x11rb's internal queue immediately
/// into a bounded queue owned by this source and wakes the calloop loop via a
/// [`PingSource`].
///
/// See [1] for why this extra thread is necessary. The single-thread solution proposed on that
/// page does not work with calloop, since it requires checking something on every main loop
/// iteration. Calloop only allows "when an FD becomes readable".
///
/// [1]: https://docs.rs/x11rb/0.8.1/x11rb/event_loop_integration/index.html#threads-and-races
#[derive(Debug)]
pub struct X11Source {
    connection: Arc<RustConnection>,
    held: Arc<Mutex<HeldEvents<Event>>>,
    ping: Ping,
    ping_source: PingSource,
    event_thread: Option<JoinHandle<()>>,
    close_window: Window,
    close_type: Atom,
}

impl X11Source {
    /// Create a new X11 source with [`MAX_HELD_X_EVENTS`] and no repeat
    /// coalescing or overflow callback.
    ///
    /// The returned instance will use `SendEvent` to cause a `ClientMessageEvent` to be sent to
    /// the given window with the given type. The expectation is that this is a window that was
    /// created by us. Thus, the event reading thread will wake up and check an internal exit flag,
    /// then exit.
    pub fn new(connection: Arc<RustConnection>, close_window: Window, close_type: Atom) -> Self {
        Self::with_rules(
            connection,
            close_window,
            close_type,
            HeldEventRules {
                limit: MAX_HELD_X_EVENTS,
                repeats: Box::new(|_| None),
                on_overflow: None,
            },
        )
        .expect("failed to create X11Source")
    }

    /// SeedDesk patch: create a new X11 source with explicit held-event
    /// bounding and repeat-coalescing rules, returning an I/O error instead of
    /// panicking if the wake-up descriptor or event thread cannot be created.
    pub fn with_rules(
        connection: Arc<RustConnection>,
        close_window: Window,
        close_type: Atom,
        rules: HeldEventRules,
    ) -> io::Result<Self> {
        let (ping, ping_source) = make_ping()?;
        let held = Arc::new(Mutex::new(HeldEvents::new()));
        let conn = Arc::clone(&connection);
        let thread_held = Arc::clone(&held);
        let thread_ping = ping.clone();
        let event_thread = std::thread::Builder::new()
            .name("x11-events".into())
            .spawn(move || {
                run_event_thread(conn, thread_held, thread_ping, rules);
            })?;

        Ok(Self {
            connection,
            held,
            ping,
            ping_source,
            event_thread: Some(event_thread),
            close_window,
            close_type,
        })
    }
}

impl Drop for X11Source {
    fn drop(&mut self) {
        // Signal the worker thread to exit by refusing any further events.
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stop_accepting();

        // Send an event to wake up the worker so that it actually exits
        let event = ClientMessageEvent {
            response_type: CLIENT_MESSAGE_EVENT,
            format: 8,
            sequence: 0,
            window: self.close_window,
            type_: self.close_type,
            data: [0; 20].into(),
        };

        let _ = self
            .connection
            .send_event(false, self.close_window, EventMask::NO_EVENT, event);
        let _ = self.connection.flush();

        // Wait for the worker thread to exit
        self.event_thread.take().map(|handle| handle.join());
    }
}

impl EventSource for X11Source {
    type Event = ChannelEvent<Event>;
    type Metadata = ();
    type Ret = ();
    type Error = PingError;

    #[profiling::function]
    fn process_events<C>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: C,
    ) -> Result<PostAction, PingError>
    where
        C: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        let mut remove = false;
        let held = &self.held;
        let ping = &self.ping;
        let action = self.ping_source.process_events(readiness, token, |(), &mut ()| {
            let mut taken = 0;
            while taken < MAX_EVENTS_PER_TURN {
                let next = held.lock().unwrap_or_else(PoisonError::into_inner).take();
                match next {
                    Taken::Event(event) => {
                        taken += 1;
                        callback(ChannelEvent::Msg(event), &mut ());
                    }
                    Taken::Closed => {
                        warn!("Event thread exited");
                        callback(ChannelEvent::Closed, &mut ());
                        remove = true;
                        return;
                    }
                    Taken::Empty => return,
                }
            }
            if held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .wants_another_turn()
            {
                ping.ping();
            }
        })?;
        if remove {
            Ok(PostAction::Remove)
        } else {
            Ok(action)
        }
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.ping_source.register(poll, factory)
    }

    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.ping_source.reregister(poll, factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.ping_source.unregister(poll)
    }
}

/// This thread reads X11 events from the connection and places them into the
/// bounded [`HeldEvents`] queue.
///
/// This is run in an extra thread since sending an X11 request or waiting for the reply to an X11
/// request can both read X11 events from the underlying socket which are then saved in the
/// RustConnection. Thus, readability of the underlying socket is not enough to guarantee we do not
/// miss wakeups.
///
/// This thread will call wait_for_event(). RustConnection then ensures internally to wake us up
/// when an event arrives. So far, this seems to be the only safe way to integrate x11rb with
/// calloop.
fn run_event_thread(
    connection: Arc<RustConnection>,
    held: Arc<Mutex<HeldEvents<Event>>>,
    ping: Ping,
    mut rules: HeldEventRules,
) {
    loop {
        let event = match connection.wait_for_event() {
            Ok(event) => event,
            Err(err) => {
                // Connection errors are most likely permanent. Thus, exit the thread.
                error!("Event thread exiting due to connection error {}", err);
                held.lock().unwrap_or_else(PoisonError::into_inner).end();
                ping.ping();
                break;
            }
        };
        let key = (rules.repeats)(&event);
        let pushed = held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event, key, rules.limit);
        match pushed {
            Pushed::Held { first: true } => ping.ping(),
            Pushed::Held { first: false } | Pushed::Repeated => {}
            Pushed::Refused => break,
            Pushed::Overflowed => {
                // SeedDesk patch: report the overflow before shutting down the
                // socket and ending the source so the compositor records why
                // the server ends before the closed-connection report arrives.
                if let Some(on_overflow) = rules.on_overflow.take() {
                    on_overflow();
                } else {
                    warn!(
                        limit = rules.limit,
                        "X11 event thread dropped events and closed connection after exceeding held-event limit"
                    );
                }
                let _ = rustix::net::shutdown(connection.stream(), rustix::net::Shutdown::Both);
                held.lock().unwrap_or_else(PoisonError::into_inner).end();
                ping.ping();
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_events_overflow_drops_queue_once_and_refuses_later_pushes() {
        let mut queue = HeldEvents::new();
        assert_eq!(queue.push(1, None, 3), Pushed::Held { first: true });
        assert_eq!(queue.push(2, None, 3), Pushed::Held { first: false });
        assert_eq!(queue.push(3, None, 3), Pushed::Held { first: false });
        assert_eq!(queue.push(4, None, 3), Pushed::Overflowed);
        assert_eq!(queue.take(), Taken::Empty);
        assert_eq!(queue.push(5, None, 3), Pushed::Refused);
        assert_eq!(queue.take(), Taken::Empty);
        queue.end();
        assert_eq!(queue.take(), Taken::Closed);
    }

    #[test]
    fn held_events_end_without_overflow_drains_remaining_in_order_then_closes() {
        let mut queue = HeldEvents::new();
        assert_eq!(queue.push("a", None, 4), Pushed::Held { first: true });
        assert_eq!(queue.push("b", None, 4), Pushed::Held { first: false });
        queue.end();
        assert_eq!(queue.push("c", None, 4), Pushed::Refused);
        assert_eq!(queue.take(), Taken::Event("a"));
        assert_eq!(queue.take(), Taken::Event("b"));
        assert_eq!(queue.take(), Taken::Closed);
    }

    #[test]
    fn held_events_wants_another_turn_after_six_events_when_ended_or_more_remain() {
        // Six events with end set: after six takes, another turn is needed for Closed.
        let mut ended_after_six = HeldEvents::new();
        for i in 0..MAX_EVENTS_PER_TURN {
            assert_eq!(
                ended_after_six.push(i, None, 16),
                Pushed::Held { first: i == 0 }
            );
        }
        ended_after_six.end();
        for i in 0..MAX_EVENTS_PER_TURN {
            assert_eq!(ended_after_six.take(), Taken::Event(i));
        }
        assert!(ended_after_six.wants_another_turn());
        assert_eq!(ended_after_six.take(), Taken::Closed);

        // Six events with no end: after six takes, no further turn is needed.
        let mut six_live = HeldEvents::new();
        for i in 0..MAX_EVENTS_PER_TURN {
            assert_eq!(six_live.push(i, None, 16), Pushed::Held { first: i == 0 });
        }
        for i in 0..MAX_EVENTS_PER_TURN {
            assert_eq!(six_live.take(), Taken::Event(i));
        }
        assert!(!six_live.wants_another_turn());

        // Seven events: after six takes, one event remains so another turn is needed.
        let mut seven_live = HeldEvents::new();
        for i in 0..=MAX_EVENTS_PER_TURN {
            assert_eq!(seven_live.push(i, None, 16), Pushed::Held { first: i == 0 });
        }
        for i in 0..MAX_EVENTS_PER_TURN {
            assert_eq!(seven_live.take(), Taken::Event(i));
        }
        assert!(seven_live.wants_another_turn());
        assert_eq!(seven_live.take(), Taken::Event(MAX_EVENTS_PER_TURN));
    }

    #[test]
    fn held_events_coalesces_only_unbroken_trailing_repeat_runs() {
        const A: (Window, Atom) = (1, 10);
        const B: (Window, Atom) = (1, 11);

        let mut queue = HeldEvents::new();
        assert_eq!(queue.push("a1", Some(A), 2), Pushed::Held { first: true });
        assert_eq!(queue.push("b1", Some(B), 2), Pushed::Held { first: false });
        // Further A and B repeats at a limit of 2 do not overflow or grow the queue.
        for _ in 0..10 {
            assert_eq!(queue.push("a_rep", Some(A), 2), Pushed::Repeated);
            assert_eq!(queue.push("b_rep", Some(B), 2), Pushed::Repeated);
        }
        assert_eq!(queue.events.len(), 2);

        // Once A is taken, the next A is held again.
        assert_eq!(queue.take(), Taken::Event("a1"));
        assert_eq!(queue.push("a2", Some(A), 2), Pushed::Held { first: false });
        assert_eq!(queue.take(), Taken::Event("b1"));
        assert_eq!(queue.take(), Taken::Event("a2"));
        assert_eq!(queue.take(), Taken::Empty);

        // After an unkeyed event, A is held again although an earlier A still
        // waits, and taking that earlier A must not make the later A forgotten.
        assert_eq!(queue.push("a_before", Some(A), 4), Pushed::Held { first: true });
        assert_eq!(queue.push("barrier", None, 4), Pushed::Held { first: false });
        assert_eq!(queue.push("a_after", Some(A), 4), Pushed::Held { first: false });
        assert_eq!(queue.take(), Taken::Event("a_before"));
        assert_eq!(queue.push("a_after_rep", Some(A), 4), Pushed::Repeated);
        assert_eq!(queue.take(), Taken::Event("barrier"));
        assert_eq!(queue.push("a_after_rep2", Some(A), 4), Pushed::Repeated);
        assert_eq!(queue.take(), Taken::Event("a_after"));
        assert_eq!(queue.push("a_fresh", Some(A), 4), Pushed::Held { first: true });
    }
}

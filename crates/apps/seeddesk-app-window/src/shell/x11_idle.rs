//! Best-effort desktop idle inhibition, kept off the application event loop.
use super::WindowId;
use crate::dbus::{Connection, Message, NoCalls, Value};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
const IO_BUDGET: Duration = Duration::from_secs(1);

pub(super) struct Idle {
    windows: HashSet<WindowId>,
    desired: Arc<AtomicBool>,
    notify: Option<SyncSender<()>>,
    worker: Option<JoinHandle<()>>,
}
impl Idle {
    pub fn new() -> Self {
        Self::start(
            || {
                std::env::var(crate::dbus::SESSION_BUS_ADDRESS)
                    .ok()
                    .and_then(|address| crate::dbus::socket_of(&address))
                    .and_then(|socket| Connection::connect_with_timeout(&socket, IO_BUDGET).ok())
            },
            |connection: &mut Connection, member, body| {
                connection
                    .call_with_timeout(
                        Message::call(
                            "org.freedesktop.ScreenSaver",
                            "/org/freedesktop/ScreenSaver",
                            "org.freedesktop.ScreenSaver",
                            member,
                            body,
                        ),
                        &mut NoCalls,
                        IO_BUDGET,
                    )
                    .ok()
                    .map(|reply| reply.body)
            },
        )
    }

    fn start<C: Send + 'static>(
        mut connect: impl FnMut() -> Option<C> + Send + 'static,
        mut call: impl FnMut(&mut C, &str, Vec<Value>) -> Option<Vec<Value>> + Send + 'static,
    ) -> Self {
        let desired = Arc::new(AtomicBool::new(false));
        let wanted = desired.clone();
        let (notify, events) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("x11-idle".to_owned())
            .spawn(move || {
                let mut bus = None;
                let mut cookie = None;
                while events.recv().is_ok() {
                    reconcile(
                        &mut bus,
                        &mut cookie,
                        wanted.load(Ordering::Acquire),
                        &mut connect,
                        &mut call,
                    );
                }
                // Closing the owning bus connection also releases its inhibitor,
                // including when the desktop no longer answers UnInhibit.
            })
            .ok();
        Self {
            windows: HashSet::new(),
            desired,
            notify: Some(notify),
            worker,
        }
    }
    pub fn set(&mut self, window: WindowId, inhibit: bool) -> bool {
        if inhibit {
            self.windows.insert(window);
        } else {
            self.windows.remove(&window);
        }
        let desired = !self.windows.is_empty();
        if self.desired.swap(desired, Ordering::AcqRel) != desired {
            if let Some(notify) = &self.notify {
                let _ = notify.try_send(());
            }
        }
        desired
    }
}
impl Drop for Idle {
    /// Return without waiting for the service. A wakeup still queued asks for
    /// nothing new, and the worker finishes its bounded call, closes its
    /// connection and with it any inhibitor on the shared cleanup worker.
    fn drop(&mut self) {
        self.desired.store(false, Ordering::Release);
        self.notify = None;
        if let Some(worker) = self.worker.take() {
            crate::owned_work::retire_join(worker);
        }
    }
}

/// Reconcile the desired state while retaining only connections whose outcome is known.
fn reconcile<C>(
    bus: &mut Option<C>,
    cookie: &mut Option<u32>,
    inhibit: bool,
    connect: impl FnOnce() -> Option<C>,
    call: impl FnOnce(&mut C, &str, Vec<Value>) -> Option<Vec<Value>>,
) {
    if inhibit == cookie.is_some() {
        return;
    }
    if bus.is_none() {
        *bus = connect();
    }
    let Some(connection) = bus.as_mut() else {
        return;
    };
    let (member, body) = if inhibit {
        (
            "Inhibit",
            vec![
                Value::Str("SeedDesk application".to_owned()),
                Value::Str("Playing media".to_owned()),
            ],
        )
    } else {
        ("UnInhibit", vec![Value::U32(cookie.take().unwrap_or(0))])
    };
    let result = call(connection, member, body);
    if inhibit {
        *cookie = result.and_then(|body| match body.first() {
            Some(Value::U32(cookie)) => Some(*cookie),
            _ => None,
        });
        if cookie.is_none() {
            *bus = None;
        }
    } else if result.is_none() {
        *bus = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct Owner(Rc<Cell<bool>>);
    impl Drop for Owner {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    #[test]
    fn closing_does_not_wait_for_the_service_and_still_releases_the_inhibitor() {
        struct Bus(Arc<AtomicBool>);
        impl Drop for Bus {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let active = Arc::new(AtomicBool::new(false));
        let owned = Arc::clone(&active);
        let (entered, entering) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let mut idle = Idle::start(
            move || Some(Bus(Arc::clone(&owned))),
            move |bus: &mut Bus, member, _| {
                assert_eq!(member, "Inhibit", "a closed owner asked for nothing new");
                bus.0.store(true, Ordering::SeqCst);
                entered.send(()).unwrap();
                let _ = held.recv();
                Some(vec![Value::U32(7)])
            },
        );
        assert!(idle.set(WindowId::from_serial(1), true));
        entering.recv().unwrap();
        // The service has not answered; closing must not wait for it.
        drop(idle);
        release.send(()).unwrap();
        crate::owned_work::finish_retirements_for_test();
        assert!(
            !active.load(Ordering::SeqCst),
            "the inhibitor outlived its owner"
        );
    }

    #[test]
    fn an_unknown_inhibit_outcome_drops_its_owner_and_release_leaves_nothing() {
        for reply in [
            None,
            Some(vec![]),
            Some(vec![Value::Str("not a cookie".into())]),
        ] {
            let active = Rc::new(Cell::new(false));
            let mut bus = None;
            let mut cookie = None;
            reconcile(
                &mut bus,
                &mut cookie,
                true,
                || Some(Owner(active.clone())),
                |owner, member, _| {
                    assert_eq!(member, "Inhibit");
                    owner.0.set(true); // The service installs before the delayed/malformed reply.
                    reply
                },
            );
            assert!(bus.is_none());
            assert!(cookie.is_none());
            assert!(!active.get());
            reconcile(
                &mut bus,
                &mut cookie,
                false,
                || panic!("release reconnected"),
                |_, _, _| panic!("release called without a cookie"),
            );
            assert!(!active.get());
            // A subsequent enable reconnects and can own a known inhibitor.
            reconcile(
                &mut bus,
                &mut cookie,
                true,
                || Some(Owner(active.clone())),
                |owner, _, _| {
                    owner.0.set(true);
                    Some(vec![Value::U32(7)])
                },
            );
            assert_eq!(cookie, Some(7));
            assert!(active.get());
            reconcile(
                &mut bus,
                &mut cookie,
                false,
                || panic!("known owner reconnected"),
                |_, member, body| {
                    assert_eq!(member, "UnInhibit");
                    assert!(matches!(body.as_slice(), [Value::U32(7)]));
                    None // A release timeout must also end ownership.
                },
            );
            assert!(bus.is_none());
            assert!(cookie.is_none());
            assert!(!active.get());
        }
    }
}

//! When Application::keeps_startup_state is true, exports each window (wayland:<xdg-foreign> or
//! x11:<XID>) and maintains a standing startup_state request per window to capture/restore opaque
//! state up to MAX_STATE_BYTES.

use super::{Application, Shell, Shown, WindowId};
use seeddesk_app_services::desktop_service::{self, SubscriptionCancel};
use serde_json::{json, Value};
use smithay_client_toolkit::reexports::protocols::xdg::foreign::zv2::client::zxdg_exported_v2::ZxdgExportedV2;
use smithay_client_toolkit::shell::WaylandSurface;

const SERVICE: &str = "startup_state";
const VERSION: u32 = 1;
/// The most data one window keeps, as compact JSON.
pub const MAX_STATE_BYTES: usize = 4096;

pub(super) enum Message {
    Restored { window: WindowId, state: Value },
    Capture { window: WindowId, capture: u64 },
}

struct Watch {
    window: WindowId,
    exported: Option<ZxdgExportedV2>,
    /// Dropping it hangs up the window's standing request.
    cancel: Option<SubscriptionCancel>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(exported) = self.exported.take() {
            exported.destroy();
        }
    }
}

#[derive(Default)]
pub(super) struct Watches {
    /// Whether this session runs SeedDesk and the app keeps data at all,
    /// once known.
    enabled: Option<bool>,
    sender: Option<calloop::channel::Sender<Message>>,
    restore_asked: bool,
    windows: Vec<Watch>,
}

pub(super) fn restore_body() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "service": SERVICE, "version": VERSION, "operation": "restore",
    }))
    .expect("a restore request encodes")
}

pub(super) fn watch_body(handle: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "service": SERVICE, "version": VERSION, "operation": "watch", "window": handle,
    }))
    .expect("a watch request encodes")
}

pub(super) fn store_body(capture: u64, state: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "service": SERVICE, "version": VERSION, "operation": "store",
        "capture": capture, "state": state,
    }))
    .expect("a store request encodes")
}

pub(super) fn restored_state(answer: &[u8]) -> Option<Value> {
    let answer: Value = serde_json::from_slice(answer).ok()?;
    (answer["result"] == "restored" && answer["version"] == VERSION)
        .then(|| answer["state"].clone())
        .filter(|state| !state.is_null())
}

pub(super) fn capture_of(message: &[u8]) -> Option<u64> {
    let message: Value = serde_json::from_slice(message).ok()?;
    (message["event"] == "capture" && message["version"] == VERSION)
        .then(|| message["capture"].as_u64())
        .flatten()
}

/// What the app gave for one window, as the desktop is sent it: nothing
/// when the app gave nothing or more than one window keeps.
pub(super) fn bounded_state(state: Option<Value>) -> Value {
    state
        .filter(|state| {
            serde_json::to_vec(state).is_ok_and(|encoded| encoded.len() <= MAX_STATE_BYTES)
        })
        .unwrap_or(Value::Null)
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    // A worker that cannot start leaves the window as it would be without
    // the feature: it simply keeps no data this time.
    let _ = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(work);
}

impl<A: Application> Shell<A> {
    /// Keeps every window of an app that keeps data exported and watched,
    /// asks once for the data of the window this launch was started for,
    /// and lets the windows that closed go. Runs every turn of the loop.
    pub(super) fn settle_startup_state(&mut self) {
        let enabled =
            *self.desk.startup.enabled.get_or_insert_with(|| {
                self.app.keeps_startup_state() && desktop_service::advertised()
            });
        if !enabled || self.desk.terminal {
            return;
        }
        if self.desk.startup.sender.is_none() {
            let (sender, receiver) = calloop::channel::channel();
            let inserted =
                self.desk
                    .handle
                    .insert_source(receiver, |event, _, shell: &mut Shell<A>| {
                        if let calloop::channel::Event::Msg(message) = event {
                            shell.startup_message(message);
                        }
                    });
            if inserted.is_err() {
                self.desk.startup.enabled = Some(false);
                return;
            }
            self.desk.startup.sender = Some(sender);
        }
        // Never clone `self.desk.startup.sender` unless moving the clone into a newly spawned
        // worker: `calloop::channel::Sender` pings its `eventfd` unconditionally on `Drop`, so a
        // per-turn clone dropped on return wakes `event_loop.dispatch` on every turn.
        if !self.desk.startup.restore_asked {
            self.desk.startup.restore_asked = true;
            if let (Some(window), Some(sender)) = (
                self.desk.windows.first().map(|state| state.id),
                self.desk.startup.sender.as_ref(),
            ) {
                let sender = sender.clone();
                spawn("startup-state-restore", move || {
                    if let Some(state) = desktop_service::call(&restore_body())
                        .ok()
                        .and_then(|answer| restored_state(&answer))
                    {
                        let _ = sender.send(Message::Restored { window, state });
                    }
                });
            }
        }
        self.desk.startup.windows.retain(|watch| {
            self.desk
                .windows
                .iter()
                .any(|state| state.id == watch.window)
        });
        for index in 0..self.desk.windows.len() {
            let window = self.desk.windows[index].id;
            if self
                .desk
                .startup
                .windows
                .iter()
                .any(|watch| watch.window == window)
            {
                continue;
            }
            let mut watch = Watch {
                window,
                exported: None,
                cancel: None,
            };
            match &self.desk.windows[index].shown {
                Shown::Surface(surface) => {
                    if let Some(wire) = self.desk.wire.as_deref() {
                        if let Some(exporter) = wire.exporter.as_ref() {
                            watch.exported = Some(exporter.export_toplevel(
                                surface.window.wl_surface(),
                                &wire.queue,
                                super::wayland::ExportedData(window),
                            ));
                        }
                    }
                }
                Shown::X11(surface) => {
                    if let Some(sender) = self.desk.startup.sender.as_ref() {
                        watch.cancel = Some(start_watch(
                            window,
                            format!("x11:{:x}", surface.window.id),
                            sender.clone(),
                        ));
                    }
                }
                Shown::Kept(_) => {}
            }
            self.desk.startup.windows.push(watch);
        }
    }

    pub(super) fn startup_window_exported(&mut self, window: WindowId, handle: &str) {
        let Watches {
            sender, windows, ..
        } = &mut self.desk.startup;
        if let (Some(sender), Some(watch)) = (
            sender.as_ref(),
            windows
                .iter_mut()
                .find(|watch| watch.window == window && watch.cancel.is_none()),
        ) {
            watch.cancel = Some(start_watch(
                window,
                format!("wayland:{handle}"),
                sender.clone(),
            ));
        }
    }

    pub(super) fn startup_message(&mut self, message: Message) {
        match message {
            Message::Restored { window, state } => {
                if self.desk.windows.iter().any(|open| open.id == window) {
                    self.app
                        .restore_startup_state(&mut self.desk, window, state);
                }
            }
            Message::Capture { window, capture } => {
                if !self.desk.windows.iter().any(|open| open.id == window) {
                    return;
                }
                let body = store_body(capture, &bounded_state(self.app.startup_state(window)));
                spawn("startup-state-store", move || {
                    let _ = desktop_service::call(&body);
                });
            }
        }
    }
}

fn start_watch(
    window: WindowId,
    handle: String,
    sender: calloop::channel::Sender<Message>,
) -> SubscriptionCancel {
    let (cancel, token) = desktop_service::subscription_pair();
    spawn("startup-state-watch", move || {
        let Ok(mut subscription) = token.subscribe(&watch_body(&handle)) else {
            return;
        };
        while let Ok(message) = subscription.next_message() {
            if let Some(capture) = capture_of(message) {
                if sender.send(Message::Capture { window, capture }).is_err() {
                    return;
                }
            }
        }
    });
    cancel
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_answers_speak_the_desktops_startup_state_service() {
        let watch: Value = serde_json::from_slice(&watch_body("wayland:abc")).unwrap();
        assert_eq!(
            watch,
            json!({"service": "startup_state", "version": 1, "operation": "watch", "window": "wayland:abc"})
        );
        let store: Value = serde_json::from_slice(&store_body(7, &json!({"tab": 2}))).unwrap();
        assert_eq!(store["operation"], "store");
        assert_eq!(store["capture"], 7);
        assert_eq!(store["state"], json!({"tab": 2}));
        let restore: Value = serde_json::from_slice(&restore_body()).unwrap();
        assert_eq!(restore["operation"], "restore");

        assert_eq!(
            restored_state(br#"{"result":"restored","version":1,"state":{"tab":2}}"#),
            Some(json!({"tab": 2}))
        );
        assert_eq!(
            restored_state(br#"{"result":"restored","version":1,"state":null}"#),
            None,
            "a launch nobody saved has no data"
        );
        assert_eq!(
            restored_state(br#"{"result":"unavailable","version":1,"reason":"no"}"#),
            None
        );
        assert_eq!(
            capture_of(br#"{"event":"capture","version":1,"capture":9}"#),
            Some(9)
        );
        assert_eq!(
            capture_of(br#"{"event":"watching","version":1}"#),
            None,
            "the first message only says the watch stands"
        );
    }

    #[test]
    fn data_larger_than_one_window_keeps_is_not_sent() {
        assert_eq!(bounded_state(Some(json!({"tab": 1}))), json!({"tab": 1}));
        assert_eq!(bounded_state(None), Value::Null);
        assert_eq!(
            bounded_state(Some(json!({"text": "x".repeat(MAX_STATE_BYTES)}))),
            Value::Null
        );
    }

    struct StartupProbe {
        restored: Vec<(WindowId, Value)>,
    }

    impl Application for StartupProbe {
        type Fields<'a> = super::super::NoFields;

        fn fields(&mut self, _: WindowId) -> super::super::NoFields {
            super::super::NoFields
        }

        fn paint(&mut self, _: WindowId, frame: &mut super::super::Frame<'_>) {
            frame.pixels().fill(0x40);
        }

        fn keeps_startup_state(&self) -> bool {
            true
        }

        fn restore_startup_state(
            &mut self,
            _: &mut super::super::Desk<Self>,
            window: WindowId,
            state: Value,
        ) {
            self.restored.push((window, state));
        }
    }

    fn event_loop_is_ready<D>(event_loop: &calloop::EventLoop<'static, D>) -> bool {
        use std::os::fd::AsFd;
        let mut observer = calloop::EventLoop::<bool>::try_new().expect("observer loop");
        observer
            .handle()
            .insert_source(
                calloop::generic::Generic::new(
                    event_loop.as_fd(),
                    calloop::Interest::READ,
                    calloop::Mode::Level,
                ),
                |_, _, ready| {
                    *ready = true;
                    Ok(calloop::PostAction::Continue)
                },
            )
            .expect("register event loop fd");
        let mut ready = false;
        observer
            .dispatch(Some(std::time::Duration::ZERO), &mut ready)
            .expect("poll observer loop");
        ready
    }

    #[test]
    fn settling_an_already_watched_startup_state_window_does_not_wake_the_event_loop() {
        let mut window = crate::test_harness::open_app(
            "startup-state-probe",
            super::super::Window::new("Startup probe", 64, 48),
            StartupProbe {
                restored: Vec::new(),
            },
        );
        let id = window.window();
        assert!(window.app().keeps_startup_state());
        // Enable startup_state without depending on XDG_CURRENT_DESKTOP and skip the one-shot
        // restore worker so the test stays independent of host sockets and thread scheduling.
        window.shell.desk.startup.enabled = Some(true);
        window.shell.desk.startup.restore_asked = true;

        window.shell.settle_startup_state();
        assert!(window.shell.desk.startup.sender.is_some());
        assert_eq!(window.shell.desk.startup.windows.len(), 1);
        assert!(
            !event_loop_is_ready(&window.sources),
            "initial settle must not arm the startup_state channel"
        );

        for _ in 0..8 {
            window.shell.settle_startup_state();
            assert!(
                !event_loop_is_ready(&window.sources),
                "idle settle_startup_state() turn must not wake the event loop"
            );
        }

        let second = window.with(|_, desk| {
            desk.open(super::super::Window::new("Second", 64, 48))
                .expect("open second window")
        });
        window.shell.settle_startup_state();
        assert_eq!(window.shell.desk.startup.windows.len(), 2);
        assert!(
            !event_loop_is_ready(&window.sources),
            "adding a kept window watch must not wake the event loop"
        );
        window.with(|_, desk| desk.close(second));
        window.shell.settle_startup_state();
        assert_eq!(window.shell.desk.startup.windows.len(), 1);
        assert!(
            !event_loop_is_ready(&window.sources),
            "dropping a closed window watch must not wake the event loop"
        );

        window
            .shell
            .startup_window_exported(WindowId::from_serial(999), "missing-window");
        assert!(
            !event_loop_is_ready(&window.sources),
            "exporting an unknown window must not wake the event loop"
        );
        let (cancel, _token) = desktop_service::subscription_pair();
        window.shell.desk.startup.windows[0].cancel = Some(cancel);
        window.shell.startup_window_exported(id, "already-watched");
        assert!(
            !event_loop_is_ready(&window.sources),
            "re-exporting an already-watched window must not wake the event loop"
        );

        let expected = json!({"tab": 3});
        window
            .shell
            .desk
            .startup
            .sender
            .as_ref()
            .expect("startup sender")
            .send(Message::Restored {
                window: id,
                state: expected.clone(),
            })
            .expect("send restored message");
        assert!(
            event_loop_is_ready(&window.sources),
            "a real startup_state message must wake the event loop"
        );
        window.dispatch();
        assert_eq!(window.app().restored, [(id, expected)]);
        assert!(
            !event_loop_is_ready(&window.sources),
            "dispatch must drain the startup_state channel back to idle"
        );
    }
}

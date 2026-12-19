//! The broker's own observation of every client's frames.
//!
//! `crate::application_frames` holds the rules; this is only where the three
//! facts they are applied to come from — a commit that shows new content, a
//! selected output, and input handed to a client — and where
//! the one clock the broker has to go and read lives.

use std::os::unix::fs::FileExt;

use super::*;
use crate::application_frames::{
    ClientMark, FrameTracker, InputKind, InputTracker, UNREGISTERED_APPLICATION,
};

/// Opened once from peer-verified PID so an open fd avoids PID-reuse races; schedstat gives ns
/// resolution.
#[derive(Debug, Default)]
enum MainThreadClock {
    #[default]
    Unopened,
    Open(fs::File),
    Unavailable,
}

impl MainThreadClock {
    fn read(&mut self, peer: Option<&Arc<SocketPeerProcess>>) -> Option<u64> {
        if matches!(self, Self::Unopened) {
            *self = peer
                .and_then(|peer| {
                    peer.inspect_while_live(|identity| {
                        fs::File::open(format!("/proc/{}/schedstat", identity.pid)).ok()
                    })
                })
                .flatten()
                .map_or(Self::Unavailable, Self::Open);
        }
        let Self::Open(file) = self else {
            return None;
        };
        let mut text = [0_u8; 64];
        let length = file.read_at(&mut text, 0).ok()?;
        main_thread_run_nanoseconds(&text[..length])
    }
}

/// Kernels without CONFIG_SCHEDSTATS write zeros; treat 0 as unavailable since a presenting thread
/// has run.
fn main_thread_run_nanoseconds(schedstat: &[u8]) -> Option<u64> {
    std::str::from_utf8(schedstat)
        .ok()?
        .split_ascii_whitespace()
        .next()?
        .parse::<u64>()
        .ok()
        .filter(|nanoseconds| *nanoseconds != 0)
}

#[derive(Debug, Default)]
pub(super) struct ClientFrameClocks {
    input: InputTracker,
    main_thread: MainThreadClock,
}

/// X11 surfaces share their server's input stream, but the server's CPU is
/// not application CPU. Never open or use a scheduler clock for this record.
pub(super) fn initialize_x11_frame_clocks(data: &smithay::utils::user_data::UserDataMap) {
    data.insert_if_missing_threadsafe(|| {
        Mutex::new(ClientFrameClocks {
            input: InputTracker::default(),
            main_thread: MainThreadClock::Unavailable,
        })
    });
}

fn connection_frame_clocks(
    client: &smithay::reexports::wayland_server::Client,
) -> Option<&Mutex<ClientFrameClocks>> {
    if let Some(state) = client.get_data::<ClientState>() {
        return Some(&state.frame_clocks);
    }
    client
        .get_data::<XWaylandClientData>()?
        .user_data()
        .get::<Mutex<ClientFrameClocks>>()
}

fn frame_clock_now() -> Duration {
    crate::clock::measurement_monotonic()
}

#[derive(Debug, Default)]
struct SurfaceFrameTracker {
    output: Option<Output>,
    frames: FrameTracker,
}

impl SurfaceFrameTracker {
    fn assign(&mut self, output: Option<&Output>) {
        if self.output.as_ref() != output {
            self.frames.reset();
            self.output = output.cloned();
        }
        // Read the live mode even when the output handle did not change.
        let period = output.and_then(Output::current_mode).and_then(|mode| {
            (mode.refresh > 0)
                .then(|| Duration::from_nanos(1_000_000_000_000 / mode.refresh as u64))
        });
        self.frames.set_deadline(period);
    }
}

fn with_frame_tracker<T>(
    root: &WlSurface,
    inspect: impl FnOnce(&mut SurfaceFrameTracker) -> T,
) -> T {
    compositor::with_states(root, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(|| Mutex::new(SurfaceFrameTracker::default()));
        let tracker = states
            .data_map
            .get::<Mutex<SurfaceFrameTracker>>()
            .expect("the tracker was inserted above");
        let mut tracker = tracker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inspect(&mut tracker)
    })
}

/// Must run before Smithay's buffer handler consumes the pending buffer assignment.
pub(super) fn commit_shows_new_content(surface: &WlSurface) -> bool {
    compositor::with_states(surface, |states| {
        matches!(
            states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .buffer,
            Some(BufferAssignment::NewBuffer(_))
        )
    })
}

pub(super) fn note_input_delivered(surface: &WlSurface, kind: InputKind) {
    let Some(client) = surface.client() else {
        return;
    };
    let Some(clocks) = connection_frame_clocks(&client) else {
        return;
    };
    let state = client.get_data::<ClientState>();
    let mut clocks = clocks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ClientFrameClocks { input, main_thread } = &mut *clocks;
    input.delivered(kind, frame_clock_now(), || {
        state.and_then(|state| main_thread.read(state.peer_process.as_ref()))
    });
}

impl WaylandState {
    /// Unlike focus routing, observation also recognizes hidden windows, so a
    /// withheld surface is counted with no deadline instead of retaining one.
    pub(super) fn application_frame_window(&self, surface: &WlSurface) -> Option<&WindowRecord> {
        let root = root_surface(surface);
        let window_root = self
            .popups
            .find_popup(&root)
            .and_then(|popup| find_popup_root_surface(&popup).ok())
            .unwrap_or_else(|| root.clone());
        self.windows
            .iter()
            .find(|window| window.shell.alive() && window.draws(&window_root))
            .or_else(|| {
                let owner = self.override_redirect_owner(&root)?;
                self.windows
                    .iter()
                    .find(|window| window.id == owner && window.shell.alive())
            })
    }

    /// Use precisely the callback router's single output, including its
    /// off-output liveness fallback and controlled hidden-window eligibility.
    /// A popup or subsurface inherits its window's choice, not its own bounds.
    pub(super) fn application_frame_output(&self, surface: &WlSurface) -> Option<&Output> {
        let rectangle = if let Some(window) = self.application_frame_window(surface) {
            let clocked =
                window.presented() || window.mapped && self.window_is_controlled(window.id);
            if !clocked {
                return None;
            }
            window.rectangle
        } else {
            self.inlay_of(&root_surface(surface))?.presented()?
        };
        let index = callback_output_index(rectangle, &self.desktop_outputs)?;
        self.desktop_output_globals.get(index)
    }

    /// Called on routing changes as well as commits. A hidden interval with
    /// no commits still invalidates the baseline before the window returns.
    pub(super) fn synchronize_application_frame_output(&self, surface: &WlSurface) {
        // Resolve routing before locking surface state: walking to the role
        // root takes Smithay's same non-reentrant surface lock.
        let output = self.application_frame_output(surface);
        with_frame_tracker(&root_surface(surface), |tracker| {
            tracker.assign(output);
        });
    }

    fn observe_application_frame(
        &self,
        surface: &WlSurface,
        frame: ClientMark,
        input: &mut InputTracker,
    ) -> crate::application_frames::FrameObservation {
        let output = self.application_frame_output(surface);
        with_frame_tracker(&root_surface(surface), |tracker| {
            tracker.assign(output);
            tracker.frames.frame(frame, input)
        })
    }

    /// Measures only window, menu, or inlay frames under the broker-known application.
    /// Other commits are not user-visible frames: a cursor image attached before role assignment
    /// would otherwise look like the response to the click that changed it.
    pub(super) fn note_application_frame(&self, surface: &WlSurface) {
        let window = self.application_frame_window(surface);
        if window.is_none() && self.inlay_of(&root_surface(surface)).is_none() {
            return;
        }
        let Some(client) = surface.client() else {
            return;
        };
        let Some(clocks) = connection_frame_clocks(&client) else {
            return;
        };
        let state = client.get_data::<ClientState>();
        let observation = {
            let mut clocks = clocks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ClientFrameClocks { input, main_thread } = &mut *clocks;
            let frame = ClientMark {
                at: frame_clock_now(),
                cpu_ns: state.and_then(|state| main_thread.read(state.peer_process.as_ref())),
            };
            self.observe_application_frame(surface, frame, input)
        };
        // A window names its application even where its connection cannot: an
        // X11 window shares Xwayland's one connection with every other.
        let application = window
            .and_then(|window| window.application.as_deref())
            .or_else(|| {
                state
                    .and_then(|state| state.application.as_ref())
                    .map(|identity| identity.application_id.as_str())
            })
            .unwrap_or(UNREGISTERED_APPLICATION);
        performance::recorder().record_application_frame(application, &observation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_main_thread_clock_is_the_first_schedstat_field() {
        assert_eq!(
            main_thread_run_nanoseconds(b"19606972 4410 27\n"),
            Some(19_606_972)
        );
        assert_eq!(main_thread_run_nanoseconds(b"0 0 0\n"), None);
        assert_eq!(main_thread_run_nanoseconds(b""), None);
        assert_eq!(main_thread_run_nanoseconds(b"running 1 2\n"), None);
    }

    #[test]
    fn a_client_without_a_proven_peer_has_no_clock_and_is_asked_once() {
        let mut clock = MainThreadClock::default();
        assert_eq!(clock.read(None), None);
        assert!(matches!(clock, MainThreadClock::Unavailable));
    }

    #[test]
    fn an_open_clock_reads_updated_schedstat_fixture_bytes() {
        use std::io::{Seek, SeekFrom, Write};
        let mut fixture = tempfile::tempfile().unwrap();
        fixture.write_all(b"100 0 1\n").unwrap();
        let mut clock = MainThreadClock::Open(fixture.try_clone().unwrap());
        assert_eq!(clock.read(None), Some(100));
        fixture.seek(SeekFrom::Start(0)).unwrap();
        fixture.write_all(b"200 0 2\n").unwrap();
        assert_eq!(clock.read(None), Some(200));
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod routing_tests;

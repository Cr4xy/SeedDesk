//! The compositor half of `seeddesk-footage-clock-v1`: the recorder's clock,
//! handed to every application built for footage, and their answers that
//! they have drawn what a time asked of them. Only the recorder's headless
//! session offers it; the broker a person runs has no such global.

use crate::clock::harness::HarnessClock;
use crate::compositor::WaylandState;
use protocol::seeddesk_footage_clock_v1::{self, SeeddeskFootageClockV1};
use smithay::reexports::wayland_server::{
    backend::ClientId, Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New,
};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

pub(super) mod protocol {
    #![allow(
        dead_code,
        clippy::all,
        clippy::pedantic,
        missing_docs,
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        unused_imports,
        unused_unsafe,
        unused_variables
    )]

    use smithay::reexports::wayland_server;
    use smithay::reexports::wayland_server::protocol::*;

    pub mod __interfaces {
        use smithay::reexports::wayland_server::backend as wayland_backend;
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/seeddesk-footage-clock-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("protocols/seeddesk-footage-clock-v1.xml");
}

/// Every application holding the recorder's clock, shared between the
/// global and the recorder.
#[derive(Clone)]
pub(super) struct FootageClock {
    shared: Arc<Mutex<Shared>>,
}

struct Shared {
    clock: &'static HarnessClock,
    serial: u32,
    bound: Vec<Bound>,
}

struct Bound {
    resource: SeeddeskFootageClockV1,
    sent: u32,
    settled: Option<u32>,
}

impl FootageClock {
    pub(super) fn offer(display: &DisplayHandle, clock: &'static HarnessClock) -> Self {
        let footage = Self {
            shared: Arc::new(Mutex::new(Shared {
                clock,
                serial: 0,
                bound: Vec::new(),
            })),
        };
        display.create_global::<WaylandState, SeeddeskFootageClockV1, _>(1, footage.clone());
        footage
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells every application the clock's time, asking each to answer
    /// once it has caught up.
    pub(super) fn tell_the_time(&self) {
        let mut shared = self.shared();
        let shared = &mut *shared;
        for bound in &mut shared.bound {
            shared.serial = shared.serial.wrapping_add(1);
            send_time(shared.clock, &bound.resource, shared.serial);
            bound.sent = shared.serial;
        }
    }

    /// Hands every application a line of the script only an application
    /// plays; one that knows no such cue ignores it.
    pub(super) fn cue(&self, text: &str) {
        for bound in &self.shared().bound {
            bound.resource.cue(text.to_owned());
        }
    }

    pub(super) fn settled(&self) -> bool {
        self.shared()
            .bound
            .iter()
            .all(|bound| bound.settled == Some(bound.sent))
    }

    /// How many applications hold the clock, and how many have not answered.
    pub(super) fn waiting(&self) -> (usize, usize) {
        let shared = self.shared();
        (
            shared.bound.len(),
            shared
                .bound
                .iter()
                .filter(|bound| bound.settled != Some(bound.sent))
                .count(),
        )
    }
}

fn send_time(clock: &HarnessClock, resource: &SeeddeskFootageClockV1, serial: u32) {
    let elapsed = clock.elapsed();
    let wall = crate::clock::wall()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    let split = |time: Duration| {
        let seconds = time.as_secs();
        ((seconds >> 32) as u32, seconds as u32, time.subsec_nanos())
    };
    let (elapsed_hi, elapsed_lo, elapsed_nsec) = split(elapsed);
    let (wall_hi, wall_lo, wall_nsec) = split(wall);
    resource.time(
        serial,
        elapsed_hi,
        elapsed_lo,
        elapsed_nsec,
        wall_hi,
        wall_lo,
        wall_nsec,
    );
}

/// The starting time an application built for footage reads at launch,
/// before it has bound the clock: the same two numbers a `time` carries.
pub(super) fn starting_time(clock: &HarnessClock) -> String {
    let wall = crate::clock::wall()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    format!("{} {}", clock.elapsed().as_nanos(), wall.as_nanos())
}

impl GlobalDispatch<SeeddeskFootageClockV1, FootageClock> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<SeeddeskFootageClockV1>,
        footage: &FootageClock,
        data_init: &mut DataInit<'_, Self>,
    ) {
        // Nothing is asked of a new client until the recorder tells the time
        // at a point where the compositor has settled: it starts at the time
        // it was launched with and draws nothing before then.
        let resource = data_init.init(resource, footage.clone());
        footage.shared().bound.push(Bound {
            resource,
            sent: 0,
            settled: Some(0),
        });
    }
}

impl Dispatch<SeeddeskFootageClockV1, FootageClock> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &SeeddeskFootageClockV1,
        request: seeddesk_footage_clock_v1::Request,
        footage: &FootageClock,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut shared = footage.shared();
        match request {
            seeddesk_footage_clock_v1::Request::Settled { serial } => {
                if let Some(bound) = shared
                    .bound
                    .iter_mut()
                    .find(|bound| bound.resource == *resource)
                {
                    bound.settled = Some(serial);
                }
            }
            seeddesk_footage_clock_v1::Request::Destroy => {
                shared.bound.retain(|bound| bound.resource != *resource);
            }
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        resource: &SeeddeskFootageClockV1,
        footage: &FootageClock,
    ) {
        footage
            .shared()
            .bound
            .retain(|bound| bound.resource != *resource);
    }
}

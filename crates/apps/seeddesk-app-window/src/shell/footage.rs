//! Footage-clock loop protocol: advances the toolkit clock from compositor time events (sent only
//! once the compositor settles, never sleeping on a real timer), draws once per time in the turn
//! received, and replies settled after all commits.

use super::{Application, Shell};
use seeddesk_app_ui::footage_clock_protocol::seeddesk_footage_clock_v1::{
    self, SeeddeskFootageClockV1,
};
use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, QueueHandle};
use std::time::Duration;

pub(super) struct Footage {
    clock: SeeddeskFootageClockV1,
    /// The newest time not answered yet.
    pending: Option<u32>,
    drew: bool,
    /// Tracks whether the loop ran one extra non-waiting check for work queued by background
    /// workers during the previous busy turn so it is drawn before settled is sent.
    drained: bool,
    /// A script change to read on the next time event, after the clock
    /// advances and before any of the new layout is drawn.
    appearance_cued: bool,
}

pub(super) struct ClockData;

/// The recorder's clock, when the recorder started this app; an app started
/// with a footage time on a compositor without the clock cannot keep it.
pub(super) fn bind<A: Application>(
    globals: &GlobalList,
    handle: &QueueHandle<Shell<A>>,
) -> Result<Option<Footage>, Box<dyn std::error::Error>> {
    if !crate::footage::start_from_environment() {
        return Ok(None);
    }
    let clock = globals
        .bind::<SeeddeskFootageClockV1, _, _>(handle, 1..=1, ClockData)
        .map_err(|error| format!("the footage recorder's clock is not offered: {error}"))?;
    Ok(Some(Footage {
        clock,
        pending: None,
        drew: false,
        drained: false,
        appearance_cued: false,
    }))
}

impl<A: Application> Dispatch<SeeddeskFootageClockV1, ClockData> for Shell<A> {
    fn event(
        state: &mut Self,
        _: &SeeddeskFootageClockV1,
        event: seeddesk_footage_clock_v1::Event,
        _: &ClockData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let (
            serial,
            elapsed_sec_hi,
            elapsed_sec_lo,
            elapsed_nsec,
            wall_sec_hi,
            wall_sec_lo,
            wall_nsec,
        ) = match event {
            seeddesk_footage_clock_v1::Event::Time {
                serial,
                elapsed_sec_hi,
                elapsed_sec_lo,
                elapsed_nsec,
                wall_sec_hi,
                wall_sec_lo,
                wall_nsec,
            } => (
                serial,
                elapsed_sec_hi,
                elapsed_sec_lo,
                elapsed_nsec,
                wall_sec_hi,
                wall_sec_lo,
                wall_nsec,
            ),
            seeddesk_footage_clock_v1::Event::Cue { text } => {
                if let Some(footage) = state
                    .desk
                    .wire
                    .as_mut()
                    .and_then(|wire| wire.footage.as_mut())
                {
                    footage.appearance_cued |= serde_json::from_str::<serde_json::Value>(&text)
                        .is_ok_and(|cue| cue.get("appearance").is_some());
                }
                return;
            }
            _ => return,
        };
        let nanos = |hi: u32, lo: u32, nsec: u32| {
            ((u64::from(hi) << 32) | u64::from(lo))
                .saturating_mul(1_000_000_000)
                .saturating_add(u64::from(nsec))
        };
        crate::footage::set(
            nanos(elapsed_sec_hi, elapsed_sec_lo, elapsed_nsec),
            nanos(wall_sec_hi, wall_sec_lo, wall_nsec),
        );
        if let Some(footage) = state
            .desk
            .wire
            .as_mut()
            .and_then(|wire| wire.footage.as_mut())
        {
            footage.pending = Some(serial);
            footage.drew = false;
            // A cue and its time can arrive in separate dispatches. Read
            // synchronously at the time even if the reader is still busy.
            // Ordinary ticks also release the typography hold when due.
            if std::mem::take(&mut footage.appearance_cued) {
                state.read_appearance(seeddesk_ui::appearance::Client::reread);
            } else {
                state.follow_appearance(state.may_draw());
            }
        }
    }
}

impl<A: Application> Shell<A> {
    /// Whether the windows may be drawn now: always, unless the app runs on
    /// the recorder's clock and has no new time to draw at.
    pub(super) fn footage_may_draw(&self) -> bool {
        self.desk
            .wire
            .as_ref()
            .and_then(|wire| wire.footage.as_ref())
            .is_none_or(|footage| footage.pending.is_some() && !footage.drew)
    }

    pub(super) fn footage_drew(&mut self) {
        if let Some(footage) = self
            .desk
            .wire
            .as_mut()
            .and_then(|wire| wire.footage.as_mut())
        {
            footage.drew = true;
        }
    }

    /// Returns None on the recorder's clock (no real time passes while waiting) and sends settled
    /// for pending work before sleeping, unless crate::footage::held() still holds drawable work
    /// off the loop.
    pub(super) fn footage_wait(&mut self, wait: Option<Duration>) -> Option<Duration> {
        let Some(wire) = self.desk.wire.as_mut() else {
            return wait;
        };
        let Some(footage) = wire.footage.as_mut() else {
            return wait;
        };
        if wait == Some(Duration::ZERO) {
            footage.drained = false;
            return wait;
        }
        if footage.pending.is_none() {
            footage.drained = false;
            return None;
        }
        if crate::footage::held() {
            // What ends the hold wakes the loop, or the app looks in on its
            // worker when it says it wants to.
            footage.drained = false;
            return wait;
        }
        if !footage.drained {
            footage.drained = true;
            return Some(Duration::ZERO);
        }
        footage.drained = false;
        if let Some(serial) = footage.pending.take() {
            footage.clock.settled(serial);
            // The answer leaves now, behind every commit before it.
            let _ = wire.connection.flush();
        }
        None
    }
}

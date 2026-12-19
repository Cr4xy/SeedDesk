//! Refresh-aware missed-frame reporting wrapper for native apps: shares wire, aggregation, rate
//! limit, and worker with Desktop and Mutator, adding only Wayland output refresh tracking.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::Duration;

use rustix::time::{clock_gettime, ClockId};
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::reexports::client::{
    protocol::{wl_output, wl_surface},
    Proxy,
};

pub use seeddesk_stall_client::*;

const DEFAULT_REFRESH_MILLIHERTZ: u32 = 60_000;

/// What the section [`FRAME_STALL_RECORDING`] holds, by which an app's
/// release payload says it records its frame stalls.
pub const FRAME_STALL_RECORDING_MARKER: &[u8; 32] = b"SEEDDESK_FRAME_STALL_RECORDING_1";

/// The mark a release payload carries when it constructs a [`FrameMonitor`].
///
/// Every SeedDesk app that draws a window records its frame stalls, and the
/// acceptance of its payload (`scripts/test_job_apps.py probe`) asks the
/// built executable rather than the app's sources: this static sits in a
/// section of its own and only [`FrameMonitor::new`] refers to it. Nothing
/// keeps it for its own sake (it is deliberately not `#[used]`), so the
/// release build drops it from an executable that never constructs a monitor,
/// and finds it exactly in one that does. A static placed in a section counts
/// as unsafe code to the lint; nothing here dereferences anything.
#[allow(unsafe_code)]
#[link_section = ".seeddesk_frame_stalls"]
static FRAME_STALL_RECORDING: [u8; 32] = *FRAME_STALL_RECORDING_MARKER;

/// Reads the app's catalog id at compile time from seeddesk-app.toml beside Cargo.toml; disallowed
/// manifest IDs fail the build so an app cannot run under an undeclared identity.
#[macro_export]
macro_rules! this_application_id {
    () => {{
        const ID: &str = $crate::stall::manifest_id(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/seeddesk-app.toml"
        )));
        const _: $crate::stall::ApplicationId = $crate::stall::ApplicationId::declared(ID);
        ID
    }};
}

/// Returns the app's stall-reporting SeedDeskComponent from its manifest id; every
/// SeedDesk-compatible app records frames with no allowlist.
#[macro_export]
macro_rules! this_application {
    () => {{
        const COMPONENT: $crate::stall::SeedDeskComponent =
            $crate::stall::SeedDeskComponent::Application($crate::stall::ApplicationId::declared(
                $crate::this_application_id!(),
            ));
        COMPONENT
    }};
}

pub struct FrameMonitor {
    reporter: Reporter,
    /// Refresh rates for outputs this surface currently occupies, keyed by
    /// the live Wayland object ID, or nothing for one whose current mode is
    /// not known yet. A spanning window must meet the fastest.
    entered_outputs: BTreeMap<u32, Option<u32>>,
    pending_trigger: Cell<Option<FrameTrigger>>,
}

impl FrameMonitor {
    #[must_use]
    pub fn new(component: SeedDeskComponent, build_id: &'static str) -> Self {
        // The one reference that keeps the mark in an executable that
        // constructs a monitor; the optimizer cannot see through it.
        std::hint::black_box(&FRAME_STALL_RECORDING);
        Self {
            reporter: Reporter::new(component, build_id, thread_cpu_nanoseconds),
            entered_outputs: BTreeMap::new(),
            pending_trigger: Cell::new(None),
        }
    }

    /// Attribute a later coalesced draw to a fixed class of work without
    /// retaining any event content. Distinct classes before one draw become a
    /// truthful `Coalesced` trigger instead of whichever happened last.
    pub fn note_trigger(&self, trigger: FrameTrigger) {
        self.pending_trigger.set(Some(FrameTrigger::coalesce(
            self.pending_trigger.get(),
            trigger,
        )));
    }

    #[must_use]
    pub fn frame(
        &self,
        site: FrameSite,
        logical_width: i32,
        logical_height: i32,
        scale: i32,
    ) -> FrameGuard {
        self.frame_with_context(
            site,
            self.pending_trigger
                .replace(None)
                .unwrap_or(FrameTrigger::Update),
            FrameView::Primary,
            logical_width,
            logical_height,
            scale,
        )
    }

    #[must_use]
    pub fn frame_with_context(
        &self,
        site: FrameSite,
        trigger: FrameTrigger,
        view: FrameView,
        logical_width: i32,
        logical_height: i32,
        scale: i32,
    ) -> FrameGuard {
        self.pending_trigger.set(None);
        let refresh_millihertz = self
            .entered_outputs
            .values()
            .map(|rate| rate.unwrap_or(DEFAULT_REFRESH_MILLIHERTZ))
            .max()
            .unwrap_or(DEFAULT_REFRESH_MILLIHERTZ);
        self.reporter.frame(FrameContext {
            site,
            trigger,
            view,
            refresh_millihertz,
            logical_width,
            logical_height,
            scale_percent: u16::try_from(scale.clamp(1, 8) * 100).unwrap_or(100),
            monitored: !self.entered_outputs.is_empty(),
        })
    }

    /// Frame period of the fastest known output this window occupies; returns None rather than
    /// guessing when no mode is known so callers never size work for a refresh the display lacks.
    #[must_use]
    pub fn refresh(&self) -> Option<Duration> {
        fastest_refresh(self.entered_outputs.values().copied())
    }

    /// [`Self::refresh`] as the display reports it, in millihertz: what
    /// `seeddesk_ui::appearance::motion::adopt_refresh` takes.
    #[must_use]
    pub fn refresh_millihertz(&self) -> Option<u32> {
        self.entered_outputs.values().copied().flatten().max()
    }

    pub fn surface_entered(
        &mut self,
        outputs: &OutputState,
        surface: &wl_surface::WlSurface,
        monitored_surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        if surface.id() != monitored_surface.id() {
            return;
        }
        self.note_trigger(FrameTrigger::Window);
        self.entered_outputs
            .insert(output_key(output), output_refresh(outputs, output));
    }

    pub fn surface_left(
        &mut self,
        _outputs: &OutputState,
        surface: &wl_surface::WlSurface,
        monitored_surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        if surface.id() != monitored_surface.id() {
            return;
        }
        self.note_trigger(FrameTrigger::Window);
        self.entered_outputs.remove(&output_key(output));
    }

    pub fn output_changed(&mut self, outputs: &OutputState, output: &wl_output::WlOutput) {
        let key = output_key(output);
        if self.entered_outputs.contains_key(&key) {
            self.note_trigger(FrameTrigger::Window);
            self.entered_outputs
                .insert(key, output_refresh(outputs, output));
        }
    }

    pub fn output_destroyed(&mut self, _outputs: &OutputState, output: &wl_output::WlOutput) {
        if self.entered_outputs.remove(&output_key(output)).is_some() {
            self.note_trigger(FrameTrigger::Window);
        }
    }
}

fn thread_cpu_nanoseconds() -> Option<u64> {
    let reading = clock_gettime(ClockId::ThreadCPUTime);
    u64::try_from(reading.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(reading.tv_nsec).ok()?)
}

fn output_key(output: &wl_output::WlOutput) -> u32 {
    output.id().protocol_id()
}

fn output_refresh(outputs: &OutputState, output: &wl_output::WlOutput) -> Option<u32> {
    outputs.info(output).and_then(|info| {
        info.modes
            .iter()
            .filter(|mode| mode.current)
            .filter_map(|mode| u32::try_from(mode.refresh_rate).ok())
            .filter(|rate| *rate > 0)
            .max()
    })
}

fn fastest_refresh(rates: impl IntoIterator<Item = Option<u32>>) -> Option<Duration> {
    let fastest = rates.into_iter().flatten().max()?;
    Some(Duration::from_nanos(
        1_000_000_000_000 / u64::from(fastest.max(1)),
    ))
}

#[cfg(test)]
mod tests {
    use super::fastest_refresh;
    use std::time::Duration;

    #[test]
    fn a_window_s_refresh_is_that_of_the_fastest_display_it_is_on() {
        assert_eq!(
            fastest_refresh([Some(60_000), Some(144_000)]),
            Some(Duration::from_nanos(6_944_444))
        );
        assert_eq!(
            fastest_refresh([None, Some(60_000)]),
            Some(Duration::from_nanos(16_666_666))
        );
        assert_eq!(fastest_refresh([None]), None);
        assert_eq!(fastest_refresh([]), None);
    }
}

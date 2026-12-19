//! Refresh-aware frame monitoring for Mutator's Wayland surfaces.

use std::cell::Cell;
use std::collections::BTreeMap;

use smithay_client_toolkit::output::OutputState;
use wayland_client::{
    protocol::{wl_output, wl_surface},
    Proxy,
};

use crate::build_id;
use crate::stall_client::{
    FrameContext, FrameGuard, FrameSite, FrameTrigger, FrameView, Reporter, SeedDeskComponent,
};

const DEFAULT_REFRESH_MILLIHERTZ: u32 = 60_000;

pub(crate) struct FrameMonitor {
    reporter: Reporter,
    entered_outputs: BTreeMap<FrameSite, BTreeMap<u32, u32>>,
    pending_window_trigger: Cell<Option<FrameTrigger>>,
}

impl FrameMonitor {
    pub(crate) fn window_refresh_millihertz(&self) -> u32 {
        self.entered_outputs
            .get(&FrameSite::WindowFrame)
            .and_then(fastest_refresh)
            .unwrap_or(0)
    }

    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            reporter: Reporter::new(
                SeedDeskComponent::Mutator,
                build_id(),
                thread_cpu_nanoseconds,
            ),
            entered_outputs: BTreeMap::new(),
            pending_window_trigger: Cell::new(None),
        }
    }

    pub(crate) fn note_window_trigger(&self, trigger: FrameTrigger) {
        self.pending_window_trigger.set(Some(FrameTrigger::coalesce(
            self.pending_window_trigger.get(),
            trigger,
        )));
    }

    #[must_use]
    pub(crate) fn frame(
        &self,
        site: FrameSite,
        trigger: FrameTrigger,
        view: FrameView,
        logical_width: u32,
        logical_height: u32,
        scale: f32,
    ) -> FrameGuard {
        let trigger = if site == FrameSite::WindowFrame {
            match (trigger, self.pending_window_trigger.replace(None)) {
                (FrameTrigger::Update, Some(pending)) => pending,
                (explicit, Some(pending)) if explicit != pending => FrameTrigger::Coalesced,
                (explicit, _) => explicit,
            }
        } else {
            trigger
        };
        let entered = self.entered_outputs.get(&site);
        let refresh_millihertz = entered
            .and_then(fastest_refresh)
            .unwrap_or(DEFAULT_REFRESH_MILLIHERTZ);
        self.reporter.frame(FrameContext {
            site,
            trigger,
            view,
            refresh_millihertz,
            logical_width: i32::try_from(logical_width).unwrap_or(i32::MAX),
            logical_height: i32::try_from(logical_height).unwrap_or(i32::MAX),
            scale_percent: render_scale_percent(scale),
            monitored: entered.is_some_and(|outputs| !outputs.is_empty()),
        })
    }

    pub(crate) fn surface_entered(
        &mut self,
        outputs: &OutputState,
        surface: &wl_surface::WlSurface,
        window_surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        let Some(site) = surface_site(surface, window_surface) else {
            return;
        };
        if site == FrameSite::WindowFrame {
            self.note_window_trigger(FrameTrigger::Window);
        }
        self.entered_outputs
            .entry(site)
            .or_default()
            .insert(output_key(output), output_refresh(outputs, output));
        self.adopt_window_refresh();
    }

    pub(crate) fn surface_left(
        &mut self,
        surface: &wl_surface::WlSurface,
        window_surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        let Some(site) = surface_site(surface, window_surface) else {
            return;
        };
        if site == FrameSite::WindowFrame {
            self.note_window_trigger(FrameTrigger::Window);
        }
        if let Some(entered) = self.entered_outputs.get_mut(&site) {
            entered.remove(&output_key(output));
        }
        self.adopt_window_refresh();
    }

    pub(crate) fn output_changed(&mut self, outputs: &OutputState, output: &wl_output::WlOutput) {
        let key = output_key(output);
        let refresh = output_refresh(outputs, output);
        for entered in self.entered_outputs.values_mut() {
            if entered.contains_key(&key) {
                entered.insert(key, refresh);
            }
        }
        if self
            .entered_outputs
            .get(&FrameSite::WindowFrame)
            .is_some_and(|entered| entered.contains_key(&key))
        {
            self.note_window_trigger(FrameTrigger::Window);
        }
        self.adopt_window_refresh();
    }

    pub(crate) fn output_destroyed(&mut self, output: &wl_output::WlOutput) {
        let key = output_key(output);
        let window_changed = self
            .entered_outputs
            .get(&FrameSite::WindowFrame)
            .is_some_and(|entered| entered.contains_key(&key));
        for entered in self.entered_outputs.values_mut() {
            entered.remove(&key);
        }
        if window_changed {
            self.note_window_trigger(FrameTrigger::Window);
        }
        self.adopt_window_refresh();
    }

    /// Whatever moves by the window drawing again steps at the fastest
    /// display the window is on, from the moment the displays it is on, or
    /// their modes, change.
    fn adopt_window_refresh(&self) {
        seeddesk_ui::appearance::motion::adopt_refresh(
            self.entered_outputs
                .get(&FrameSite::WindowFrame)
                .and_then(fastest_refresh),
        );
    }
}

fn thread_cpu_nanoseconds() -> Option<u64> {
    let reading = seeddesk_core::clock::measurement_cpu(seeddesk_core::clock::CpuClock::Thread)?;
    u64::try_from(reading.as_nanos()).ok()
}

fn surface_site(
    surface: &wl_surface::WlSurface,
    window_surface: &wl_surface::WlSurface,
) -> Option<FrameSite> {
    (surface.id() == window_surface.id()).then_some(FrameSite::WindowFrame)
}

fn fastest_refresh(outputs: &BTreeMap<u32, u32>) -> Option<u32> {
    outputs.values().copied().max()
}

fn output_key(output: &wl_output::WlOutput) -> u32 {
    output.id().protocol_id()
}

fn output_refresh(outputs: &OutputState, output: &wl_output::WlOutput) -> u32 {
    outputs
        .info(output)
        .and_then(|info| {
            info.modes
                .iter()
                .filter(|mode| mode.current)
                .filter_map(|mode| u32::try_from(mode.refresh_rate).ok())
                .filter(|rate| *rate > 0)
                .max()
        })
        .unwrap_or(DEFAULT_REFRESH_MILLIHERTZ)
}

fn render_scale_percent(scale: f32) -> u16 {
    if !scale.is_finite() {
        return 100;
    }
    (scale * 100.0).round().clamp(25.0, 800.0) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spanning_mutator_surface_uses_its_fastest_display() {
        let outputs = BTreeMap::from([(7, 60_000), (11, 165_000), (19, 144_000)]);
        assert_eq!(fastest_refresh(&outputs), Some(165_000));
        assert_eq!(fastest_refresh(&BTreeMap::new()), None);
    }

    #[test]
    fn the_window_s_motion_adopts_the_fastest_display_it_is_on() {
        use seeddesk_ui::appearance::motion::{frame_micros, UNREPORTED_FRAME_MICROS};
        let mut monitor = FrameMonitor::new();
        monitor.entered_outputs.insert(
            FrameSite::WindowFrame,
            BTreeMap::from([(7, 60_000), (11, 144_000)]),
        );
        monitor.adopt_window_refresh();
        assert_eq!(frame_micros(), 6_945);
        monitor.entered_outputs.clear();
        monitor.adopt_window_refresh();
        assert_eq!(frame_micros(), UNREPORTED_FRAME_MICROS);
    }

    #[test]
    fn fractional_render_scale_is_kept_exactly_as_percent() {
        assert_eq!(render_scale_percent(1.0), 100);
        assert_eq!(render_scale_percent(1.75), 175);
        assert_eq!(render_scale_percent(f32::NAN), 100);
        assert_eq!(render_scale_percent(50.0), 800);
    }
}

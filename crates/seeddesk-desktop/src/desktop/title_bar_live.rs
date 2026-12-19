//! Title-bar traces piggyback on the broker's 1Hz DesktopEvent::Frames (screen rate, not per-app
//! FPS, zero extra idle wakeups); focus sweeps run SWEEP_MICROS on focus gain unless reduced-motion
//! or high-contrast is on. Nothing persists across generation reloads (no sweep on initial focus).

use super::*;
use seeddesk_ui::appearance::motion::frame_micros;
use seeddesk_ui::appearance::skin::{self, MAX_TITLE_ACTIVITY};
use std::collections::VecDeque;

pub(super) const SWEEP_MICROS: u64 = 900_000;

/// The frame rate a trace's tallest bar stands for on a screen reporting no
/// refresh rate; every other screen's tallest bar is its own refresh.
const UNREPORTED_FULL_RATE: u32 = 60;

#[derive(Default)]
struct TitleLiveState {
    /// The passes' clock: every wake-up's elapsed time, summed.
    now: u64,
    /// The pass running now: the window it crosses and when it began.
    sweeping: Option<(u64, u64)>,
    /// The window holding the keyboard when last looked at; nothing before
    /// the first look, so a reload passes no light.
    focus: Option<Option<u64>>,
    /// Each screen's recent frame rates, oldest first, by its name.
    traces: BTreeMap<String, VecDeque<u8>>,
}

thread_local! {
    static LIVE: RefCell<TitleLiveState> = RefCell::new(TitleLiveState::default());
}

pub(super) fn record_display_activity(rates: &BTreeMap<String, u32>, displays: &[DesktopDisplay]) {
    LIVE.with(|live| {
        let live = &mut *live.borrow_mut();
        live.traces.retain(|name, _| rates.contains_key(name));
        for (name, rate) in rates {
            let full = displays
                .iter()
                .find(|display| display.name == *name)
                .and_then(|display| u32::try_from(display.mode.refresh_mhz).ok())
                .map(|millihertz| millihertz.div_ceil(1_000))
                .filter(|full| *full > 0)
                .unwrap_or(UNREPORTED_FULL_RATE);
            let trace = live.traces.entry(name.clone()).or_default();
            let sample = (u64::from((*rate).min(full)) * 255 / u64::from(full)) as u8;
            trace.push_back(sample);
            while trace.len() > MAX_TITLE_ACTIVITY {
                trace.pop_front();
            }
        }
    });
}

pub(super) fn advance_title_sweep(elapsed_micros: u64) {
    LIVE.with(|live| {
        let live = &mut *live.borrow_mut();
        live.now = live.now.saturating_add(elapsed_micros);
    });
}

fn sweeps_drawn() -> bool {
    !seeddesk_ui::appearance::reduced_motion()
        && !seeddesk_ui::appearance::high_contrast()
        && skin::title_readout_width(&shell_theme(), &title_bar_look()) > 0
}

pub(super) fn settle_title_sweep(state: &mut DesktopState) {
    // Only a window wearing the desktop's title bar has a bar to cross; one
    // that draws its own chrome costs no frames for it.
    let focused = state
        .focused_window
        .filter(|_| !generation_state(state).locked())
        .filter(|focused| {
            state.windows.iter().any(|window| {
                window.id == *focused
                    && window.mapped
                    && window.presentation.shown
                    && window_title_bar(window).is_some()
            })
        });
    let drawn = sweeps_drawn();
    let running = LIVE.with(|live| {
        let live = &mut *live.borrow_mut();
        let now = live.now;
        let previous = live.focus.replace(focused);
        if !drawn {
            live.sweeping = None;
            return false;
        }
        if let (Some(previous), Some(window)) = (previous, focused) {
            if previous != Some(window) {
                live.sweeping = Some((window, now));
            }
        }
        live.sweeping = live.sweeping.filter(|(window, since)| {
            Some(*window) == focused && now.saturating_sub(*since) < SWEEP_MICROS
        });
        live.sweeping.is_some()
    });
    if running {
        request_wake(state, frame_micros());
    }
}

pub(super) fn title_sweep(window: u64) -> Option<f32> {
    LIVE.with(|live| {
        let live = &*live.borrow();
        let (crossing, since) = live.sweeping?;
        (crossing == window)
            .then(|| (live.now.saturating_sub(since) as f32 / SWEEP_MICROS as f32).clamp(0.0, 1.0))
    })
}

pub(super) fn title_trace(state: &DesktopState, window: &DesktopWindow) -> Vec<u8> {
    let centre = Point {
        x: f64::from(window.rectangle.x) + f64::from(window.rectangle.width) / 2.0,
        y: f64::from(window.rectangle.y) + f64::from(window.rectangle.height) / 2.0,
    };
    let Some(index) = state
        .outputs
        .iter()
        .position(|output| output.contains(centre))
    else {
        return Vec::new();
    };
    let Some(display) = state.displays.get(index) else {
        return Vec::new();
    };
    LIVE.with(|live| {
        live.borrow()
            .traces
            .get(&display.name)
            .map(|trace| trace.iter().copied().collect())
            .unwrap_or_default()
    })
}

/// Read-only snapshot of an active title-bar focus light sweep for engine-evaluated
/// retained scene motion emission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TitleSweepSnapshot {
    pub(super) window: u64,
    pub(super) since_micros: u64,
    pub(super) duration_micros: u64,
    pub(super) now_micros: u64,
}

pub(super) fn title_live_enabled() -> bool {
    sweeps_drawn()
}

pub(super) fn active_sweep_snapshot() -> Option<TitleSweepSnapshot> {
    if !sweeps_drawn() {
        return None;
    }
    LIVE.with(|live| {
        let live = live.borrow();
        let (window, since_micros) = live.sweeping?;
        (live.now.saturating_sub(since_micros) < SWEEP_MICROS).then_some(TitleSweepSnapshot {
            window,
            since_micros,
            duration_micros: SWEEP_MICROS,
            now_micros: live.now,
        })
    })
}

#[cfg(test)]
pub(super) fn forget_title_live() {
    LIVE.with(|live| *live.borrow_mut() = TitleLiveState::default());
}

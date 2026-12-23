//! Compiled `#![no_std]` WebAssembly world module for Paper.
//!
//! Implements Paper's top-pole flag open (`Open`), folded paper-plane minimise
//! & unminimise (`Minimise`, `Unminimise`), two-panel crease fold maximise &
//! restore (`Maximise`, `Unmaximise`), and spring-wobble drag (`Drag`) through
//! `eval_window_lattice`, using `seeddesk-theme-kit`.

#![no_std]

use seeddesk_theme_kit::deform_curves::{
    folded_plane, panel_fold, panels_on, pole_flag, Edge, FoldedPlane, PanelFold, Waves,
};
use seeddesk_theme_kit::hand::Swings;
use seeddesk_theme_kit::lattice_curves::bend;
use seeddesk_theme_kit::math::{clamp01, smoothstep};
use seeddesk_theme_kit::motion::SpringTuning;
use seeddesk_theme_kit::wobble::WobbleTuning;
use seeddesk_theme_sdk::{
    accessibility, lattice_target, set_idle, set_next_wake_ms, LatticeAnswer, LatticeSlot,
    WindowLatticeMode, WindowLatticeRequest, WorldCell,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Cubic-bezier `[0.25, 0.1, 0.25, 1.0]` used by `window_open` and `window_unminimise`.
const EASE_STANDARD: [f32; 4] = [0.25, 0.1, 0.25, 1.0];
/// Cubic-bezier `[0.5, 0.0, 0.85, 0.55]` used by `window_minimise`.
const EASE_MINIMISE: [f32; 4] = [0.5, 0.0, 0.85, 0.55];
/// Cubic-bezier `[0.3, 0.0, 0.2, 1.0]` used by `window_maximise` and `window_restore`.
const EASE_MORPH: [f32; 4] = [0.3, 0.0, 0.2, 1.0];

/// Hold share `hold_ms / (hold_ms + duration_ms)` for `window_maximise` (130 / 530).
const MAXIMISE_HOLD_SHARE: f32 = 130.0 / 530.0;
/// Hold share `hold_ms / (hold_ms + duration_ms)` for `window_restore` (120 / 500).
const UNMAXIMISE_HOLD_SHARE: f32 = 120.0 / 500.0;

/// Spring wobble parameters matching `window_drag` (`stiffness: 0.7, damping: 0.55, reach: 18`).
const DRAG_WOBBLE: WobbleTuning = WobbleTuning {
    spring: SpringTuning {
        frequency_hz: 1.2 + 3.3 * 0.7,
        damping_ratio: 0.06 + 0.6 * 0.55,
    },
    reach: 18.0,
};

/// The most windows that swing at once.
const MAX_WOBBLES: usize = 8;
const WOBBLE_STILL: f32 = 0.3;

/// The windows the person dragged, each swinging until it rests.
static WORLD: WorldCell<Swings<MAX_WOBBLES>> = WorldCell::new(Swings::new());
static LATTICE: LatticeSlot = LatticeSlot::new();

fn cubic_bezier([x1, y1, x2, y2]: [f32; 4], t: f32) -> f32 {
    let t = clamp01(t);
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let at = |s: f32, p1: f32, p2: f32| {
        let r = 1.0 - s;
        3.0 * r * r * s * p1 + 3.0 * r * s * s * p2 + s * s * s
    };
    let slope = |s: f32, p1: f32, p2: f32| {
        let r = 1.0 - s;
        3.0 * r * r * p1 + 6.0 * r * s * (p2 - p1) + 3.0 * s * s * (1.0 - p2)
    };
    let mut s = t;
    for _ in 0..8 {
        let err = at(s, x1, x2) - t;
        if err.abs() < 1e-5 {
            return at(s, y1, y2);
        }
        let rate = slope(s, x1, x2);
        if rate.abs() < 1e-5 {
            break;
        }
        s = clamp01(s - err / rate);
    }
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    s = t;
    for _ in 0..24 {
        let x = at(s, x1, x2);
        if (x - t).abs() < 1e-5 {
            break;
        }
        if x < t {
            lo = s;
        } else {
            hi = s;
        }
        s = (lo + hi) * 0.5;
    }
    at(s, y1, y2)
}

fn morph_shown(progress: f32, hold_share: f32, easing: [f32; 4]) -> f32 {
    let p = clamp01(progress);
    if p < hold_share {
        1.0 - smoothstep(0.0, 1.0, p / hold_share)
    } else {
        cubic_bezier(easing, (p - hold_share) / (1.0 - hold_share))
    }
}

fn step() {
    let a11y = accessibility();
    let active = WORLD
        .with(|swings| {
            // The hand follows every step, so a drag that begins while screen
            // effects are off is known once they come back.
            let swinging = swings.step(DRAG_WOBBLE, WOBBLE_STILL);
            if a11y.screen_effects_off {
                swings.clear();
            }
            swinging && !a11y.screen_effects_off
        })
        .unwrap_or(false);
    if active {
        set_next_wake_ms(0);
    } else {
        set_idle();
    }
}

fn render(_output_id: u32) {}

fn bend_window(request: &WindowLatticeRequest) -> LatticeAnswer {
    let size = [request.width, request.height];
    let p = clamp01(request.progress);
    match request.mode {
        WindowLatticeMode::Open => {
            let away = 1.0 - cubic_bezier(EASE_STANDARD, p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    pole_flag(
                        size,
                        Edge::Top,
                        away,
                        Waves {
                            waves: 1.2,
                            amplitude: 22.0,
                            shade: 0.3,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Minimise => {
            let away = cubic_bezier(EASE_MINIMISE, p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            let toward = lattice_target().unwrap_or([0.8 * size[0], -1.2 * size[1]]);
            LATTICE.answer(request, |lattice| {
                lattice.set_smooth(false);
                bend(
                    lattice,
                    folded_plane(
                        size,
                        toward,
                        away,
                        FoldedPlane {
                            flight: 0.0,
                            lift: 0.0,
                            arrive: 1.0,
                            shade: 0.35,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Unminimise => {
            let away = 1.0 - cubic_bezier(EASE_STANDARD, p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            let toward = lattice_target().unwrap_or([0.8 * size[0], -1.2 * size[1]]);
            LATTICE.answer(request, |lattice| {
                lattice.set_smooth(false);
                bend(
                    lattice,
                    folded_plane(
                        size,
                        toward,
                        away,
                        FoldedPlane {
                            flight: 0.0,
                            lift: 0.0,
                            arrive: 1.0,
                            shade: 0.35,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Maximise => {
            let away = 1.0 - morph_shown(p, MAXIMISE_HOLD_SHARE, EASE_MORPH);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            let panels = panels_on(request.rows, 2).max(2);
            LATTICE.answer(request, |lattice| {
                lattice.set_smooth(false);
                bend(
                    lattice,
                    panel_fold(
                        size,
                        away,
                        PanelFold {
                            panels,
                            onto: Edge::Top,
                            depth: 2.5,
                            shade: 0.25,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Unmaximise => {
            let away = 1.0 - morph_shown(p, UNMAXIMISE_HOLD_SHARE, EASE_MORPH);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            let panels = panels_on(request.rows, 2).max(2);
            LATTICE.answer(request, |lattice| {
                lattice.set_smooth(false);
                bend(
                    lattice,
                    panel_fold(
                        size,
                        away,
                        PanelFold {
                            panels,
                            onto: Edge::Top,
                            depth: 2.5,
                            shade: 0.25,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Drag => WORLD
            .with(|world| match world.wobble(request.window_id()) {
                Some(wobble) => LATTICE.answer(request, |lattice| {
                    bend(lattice, wobble.warp());
                }),
                None => LatticeAnswer::FLAT,
            })
            .unwrap_or(LatticeAnswer::FLAT),
        WindowLatticeMode::Close | WindowLatticeMode::Resize => LatticeAnswer::FLAT,
    }
}

seeddesk_theme_sdk::export_world!(step: step, render: render, bend: bend_window);

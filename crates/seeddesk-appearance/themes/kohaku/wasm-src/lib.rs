//! Compiled `#![no_std]` WebAssembly world module for Kōhaku.
//!
//! Implements Kōhaku's radial-ripple open (`Open`), swirl-twist close (`Close`),
//! top-pole flag minimise & unminimise (`Minimise`, `Unminimise`), and
//! spring-wobble drag (`Drag`) through `eval_window_lattice`, using
//! `seeddesk-theme-kit`.

#![no_std]

use seeddesk_theme_kit::deform_curves::{
    pole_flag, radial_ripple, swirl_twist, Edge, Swirl, Waves,
};
use seeddesk_theme_kit::hand::Swings;
use seeddesk_theme_kit::lattice_curves::bend;
use seeddesk_theme_kit::math::{clamp01, smoothstep};
use seeddesk_theme_kit::motion::SpringTuning;
use seeddesk_theme_kit::wobble::WobbleTuning;
use seeddesk_theme_sdk::{
    accessibility, set_idle, set_next_wake_ms, LatticeAnswer, LatticeSlot, WindowLatticeMode,
    WindowLatticeRequest, WorldCell,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Cubic-bezier `[0.22, 0.62, 0.21, 1.0]` used by `window_open`.
const EASE_OPEN: [f32; 4] = [0.22, 0.62, 0.21, 1.0];
/// Cubic-bezier `[0.08, 0.34, 0.42, 0.92]` used by `window_close`.
const EASE_CLOSE: [f32; 4] = [0.08, 0.34, 0.42, 0.92];

/// Spring wobble parameters matching `window_drag` (`stiffness: 0.64, damping: 0.56, reach: 12`).
const DRAG_WOBBLE: WobbleTuning = WobbleTuning {
    spring: SpringTuning {
        frequency_hz: 1.2 + 3.3 * 0.64,
        damping_ratio: 0.06 + 0.6 * 0.56,
    },
    reach: 12.0,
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
            let away = 1.0 - cubic_bezier(EASE_OPEN, p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    radial_ripple(
                        size,
                        away,
                        Waves {
                            waves: 2.3,
                            amplitude: 23.0,
                            shade: 0.28,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Close => {
            let away = cubic_bezier(EASE_CLOSE, p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    swirl_twist(
                        size,
                        away,
                        Swirl {
                            turns: 0.34,
                            shrink: 0.92,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Minimise => {
            let away = smoothstep(0.0, 1.0, p);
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
                            waves: 1.45,
                            amplitude: 46.0,
                            shade: 0.32,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Unminimise => {
            let away = 1.0 - smoothstep(0.0, 1.0, p);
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
                            waves: 1.45,
                            amplitude: 46.0,
                            shade: 0.32,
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
        WindowLatticeMode::Maximise | WindowLatticeMode::Unmaximise | WindowLatticeMode::Resize => {
            LatticeAnswer::FLAT
        }
    }
}

seeddesk_theme_sdk::export_world!(step: step, render: render, bend: bend_window);

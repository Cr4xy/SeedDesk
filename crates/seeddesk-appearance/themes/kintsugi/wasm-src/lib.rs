//! Compiled `#![no_std]` WebAssembly world module for Kintsugi.
//!
//! Implements Kintsugi's page-peel close (`Close`), genie-funnel minimise &
//! unminimise (`Minimise`, `Unminimise`), and spring-wobble drag (`Drag`)
//! through `eval_window_lattice`, using `seeddesk-theme-kit`.

#![no_std]

use seeddesk_theme_kit::deform_curves::{funnel, peel, Funnel, Peel, PeelFrom};
use seeddesk_theme_kit::hand::Swings;
use seeddesk_theme_kit::lattice_curves::bend;
use seeddesk_theme_kit::math::clamp01;
use seeddesk_theme_kit::motion::{ease_out_cubic, SpringTuning};
use seeddesk_theme_kit::wobble::WobbleTuning;
use seeddesk_theme_sdk::{
    accessibility, lattice_target, set_idle, set_next_wake_ms, LatticeAnswer, LatticeSlot,
    WindowLatticeMode, WindowLatticeRequest, WorldCell,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Cubic-bezier `[0.65, 0.0, 0.35, 1.0]` used by `window_minimise`.
const EASE_IN_OUT_CUBIC_LIKE: [f32; 4] = [0.65, 0.0, 0.35, 1.0];

/// Spring wobble parameters matching `window_drag` (`stiffness: 0.58, damping: 0.34, reach: 24.0`).
const DRAG_WOBBLE: WobbleTuning = WobbleTuning {
    spring: SpringTuning {
        frequency_hz: 1.2 + 3.3 * 0.58,
        damping_ratio: 0.06 + 0.6 * 0.34,
    },
    reach: 24.0,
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
        WindowLatticeMode::Close => {
            let away = ease_out_cubic(p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    peel(
                        size,
                        away,
                        Peel {
                            from: PeelFrom::BottomRight,
                            radius: 0.1, // theme-ratchet: content; page-peel roll radius, not a corner radius.
                            depth: 2.4,
                            shade: 0.25,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Minimise => {
            let away = cubic_bezier(EASE_IN_OUT_CUBIC_LIKE, p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            let toward = lattice_target().unwrap_or([0.0, size[1]]);
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    funnel(
                        size,
                        toward,
                        away,
                        Funnel {
                            lag: 0.72,
                            pinch: 0.1,
                            shade: 0.15,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Unminimise => {
            let away = 1.0 - ease_out_cubic(p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            let toward = lattice_target().unwrap_or([0.0, size[1]]);
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    funnel(
                        size,
                        toward,
                        away,
                        Funnel {
                            lag: 0.72,
                            pinch: 0.1,
                            shade: 0.15,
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
        WindowLatticeMode::Open
        | WindowLatticeMode::Maximise
        | WindowLatticeMode::Unmaximise
        | WindowLatticeMode::Resize => LatticeAnswer::FLAT,
    }
}

seeddesk_theme_sdk::export_world!(step: step, render: render, bend: bend_window);

//! Compiled `#![no_std]` WebAssembly world module for Conversation Pit.
//!
//! Implements all six transition jelly warps (`Open`, `Close`, `Minimise`,
//! `Unminimise`, `Maximise`, `Unmaximise`) and spring-wobble window dragging
//! (`Drag`) through `eval_window_lattice`, using `seeddesk-theme-kit`.

#![no_std]

use seeddesk_theme_kit::deform_curves::{squash_jelly, Anchor, Squash};
use seeddesk_theme_kit::hand::Swings;
use seeddesk_theme_kit::lattice_curves::bend;
use seeddesk_theme_kit::math::{clamp01, smoothstep};
use seeddesk_theme_kit::motion::{ease_out_quad, SpringTuning};
use seeddesk_theme_kit::wobble::WobbleTuning;
use seeddesk_theme_sdk::{
    accessibility, set_idle, set_next_wake_ms, LatticeAnswer, LatticeSlot, WindowLatticeMode,
    WindowLatticeRequest, WorldCell,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Cubic-bezier `[0.34, 1.56, 0.64, 1.0]` used by Conversation Pit's bouncy reveals & morphs.
const EASE_OVERSHOOT: [f32; 4] = [0.34, 1.56, 0.64, 1.0];
/// Cubic-bezier `[0.6, -0.28, 0.735, 0.045]` used by `window_minimise`.
const EASE_ANTICIPATE: [f32; 4] = [0.6, -0.28, 0.735, 0.045];

/// Hold share `hold_ms / (hold_ms + duration_ms)` for `window_maximise` (110 / 510).
const MAXIMISE_HOLD_SHARE: f32 = 110.0 / 510.0;
/// Hold share `hold_ms / (hold_ms + duration_ms)` for `window_restore` (100 / 480).
const UNMAXIMISE_HOLD_SHARE: f32 = 100.0 / 480.0;

/// Spring wobble parameters matching `window_drag` (`stiffness: 0.4, damping: 0.22, reach: 44`).
const DRAG_WOBBLE: WobbleTuning = WobbleTuning {
    spring: SpringTuning {
        frequency_hz: 1.2 + 3.3 * 0.4,
        damping_ratio: 0.06 + 0.6 * 0.22,
    },
    reach: 44.0,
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
    let (away, shape) = match request.mode {
        WindowLatticeMode::Open => (
            1.0 - cubic_bezier(EASE_OVERSHOOT, p),
            Squash {
                squash: 0.3,
                bulge: 0.25,
                wobbles: 2.5,
                anchor: Anchor::Bottom,
            },
        ),
        WindowLatticeMode::Close => (
            ease_out_quad(p),
            Squash {
                squash: 0.45,
                bulge: 0.35,
                wobbles: 1.0,
                anchor: Anchor::Bottom,
            },
        ),
        WindowLatticeMode::Minimise => (
            cubic_bezier(EASE_ANTICIPATE, p),
            Squash {
                squash: 0.25,
                bulge: 0.3,
                wobbles: 3.0,
                anchor: Anchor::Middle,
            },
        ),
        WindowLatticeMode::Unminimise => (
            1.0 - cubic_bezier(EASE_OVERSHOOT, p),
            Squash {
                squash: 0.25,
                bulge: 0.3,
                wobbles: 3.0,
                anchor: Anchor::Middle,
            },
        ),
        WindowLatticeMode::Maximise => (
            1.0 - morph_shown(p, MAXIMISE_HOLD_SHARE, EASE_OVERSHOOT),
            Squash {
                squash: 0.12,
                bulge: 0.1,
                wobbles: 2.0,
                anchor: Anchor::Bottom,
            },
        ),
        WindowLatticeMode::Unmaximise => (
            1.0 - morph_shown(p, UNMAXIMISE_HOLD_SHARE, EASE_OVERSHOOT),
            Squash {
                squash: 0.12,
                bulge: 0.1,
                wobbles: 2.0,
                anchor: Anchor::Bottom,
            },
        ),
        WindowLatticeMode::Drag => {
            return WORLD
                .with(|world| match world.wobble(request.window_id()) {
                    Some(wobble) => LATTICE.answer(request, |lattice| {
                        bend(lattice, wobble.warp());
                    }),
                    None => LatticeAnswer::FLAT,
                })
                .unwrap_or(LatticeAnswer::FLAT);
        }
        WindowLatticeMode::Resize => return LatticeAnswer::FLAT,
    };

    if away == 0.0 {
        return LatticeAnswer::FLAT;
    }
    LATTICE.answer(request, |lattice| {
        bend(lattice, squash_jelly(size, away, shape));
    })
}

seeddesk_theme_sdk::export_world!(step: step, render: render, bend: bend_window);

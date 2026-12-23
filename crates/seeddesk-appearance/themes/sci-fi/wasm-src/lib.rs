//! Compiled `#![no_std]` WebAssembly world module for Sci-Fi.
//!
//! Implements Sci-Fi's holographic flip transitions (`Open`, `Close`,
//! `Maximise`, `Unmaximise`) and vortex twist minimise & unminimise
//! (`Minimise`, `Unminimise`) through `eval_window_lattice`, using
//! `seeddesk-theme-kit`.

#![no_std]

use seeddesk_theme_kit::deform_curves::{flip, swirl_twist, Swirl, Turn};
use seeddesk_theme_kit::lattice_curves::{bend, Axis};
use seeddesk_theme_kit::math::{clamp01, smoothstep, PI};
use seeddesk_theme_kit::motion::ease_out_cubic;
use seeddesk_theme_sdk::{
    set_idle, LatticeAnswer, LatticeSlot, WindowLatticeMode, WindowLatticeRequest,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Cubic-bezier `[0.55, 0.0, 0.85, 0.35]` used by `window_minimise`.
const EASE_MINIMISE: [f32; 4] = [0.55, 0.0, 0.85, 0.35];

/// Hold share `hold_ms / (hold_ms + duration_ms)` for `window_maximise` (150 / 470).
const MAXIMISE_HOLD_SHARE: f32 = 150.0 / 470.0;
/// Hold share `hold_ms / (hold_ms + duration_ms)` for `window_restore` (130 / 430).
const UNMAXIMISE_HOLD_SHARE: f32 = 130.0 / 430.0;

const DEG_TO_RAD: f32 = PI / 180.0;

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

fn morph_shown_cubic(progress: f32, hold_share: f32) -> f32 {
    let p = clamp01(progress);
    if p < hold_share {
        1.0 - smoothstep(0.0, 1.0, p / hold_share)
    } else {
        ease_out_cubic((p - hold_share) / (1.0 - hold_share))
    }
}

fn step() {
    set_idle();
}

fn render(_output_id: u32) {}

fn bend_window(request: &WindowLatticeRequest) -> LatticeAnswer {
    let size = [request.width, request.height];
    let p = clamp01(request.progress);
    match request.mode {
        WindowLatticeMode::Open => {
            let away = 1.0 - ease_out_cubic(p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    flip(
                        size,
                        Axis::Down,
                        away,
                        Turn {
                            angle: 70.0 * DEG_TO_RAD,
                            depth: 2.0,
                            shade: -0.45,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Close => {
            let away = ease_out_cubic(p);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    flip(
                        size,
                        Axis::Across,
                        away,
                        Turn {
                            angle: -65.0 * DEG_TO_RAD,
                            depth: 2.0,
                            shade: -0.45,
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
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    swirl_twist(
                        size,
                        away,
                        Swirl {
                            turns: 0.35,
                            shrink: 0.0,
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
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    swirl_twist(
                        size,
                        away,
                        Swirl {
                            turns: -0.35,
                            shrink: 0.0,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Maximise => {
            let away = 1.0 - morph_shown_cubic(p, MAXIMISE_HOLD_SHARE);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    flip(
                        size,
                        Axis::Down,
                        away,
                        Turn {
                            angle: 18.0 * DEG_TO_RAD,
                            depth: 2.0,
                            shade: -0.3,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Unmaximise => {
            let away = 1.0 - morph_shown_cubic(p, UNMAXIMISE_HOLD_SHARE);
            if away == 0.0 {
                return LatticeAnswer::FLAT;
            }
            LATTICE.answer(request, |lattice| {
                bend(
                    lattice,
                    flip(
                        size,
                        Axis::Down,
                        away,
                        Turn {
                            angle: -18.0 * DEG_TO_RAD,
                            depth: 2.0,
                            shade: -0.3,
                        },
                    ),
                );
            })
        }
        WindowLatticeMode::Drag | WindowLatticeMode::Resize => LatticeAnswer::FLAT,
    }
}

seeddesk_theme_sdk::export_world!(step: step, render: render, bend: bend_window);

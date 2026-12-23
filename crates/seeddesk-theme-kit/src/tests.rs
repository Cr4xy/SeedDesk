//! Numbers, noise, motion and colour.

use std::vec::Vec;

use crate::color::{linear_to_srgb, srgb_to_linear, Rgba};
use crate::math::{
    atan2, cbrt, clamp01, exp, floor, length2, ln, powf, remap, sin_cos, smootherstep, smoothstep,
    sqrt,
};
use crate::motion::*;
use crate::noise::*;
use crate::rand::{hash_f32, hash_u32, SplitMix64, XorShift64};

/// What a broken theme might pass.
pub(crate) const EXTREMES: [f32; 14] = [
    0.0,
    -0.0,
    1.0,
    -1.0,
    0.5,
    1.0e-30,
    -1.0e-30,
    1.0e9,
    -1.0e9,
    f32::MAX,
    f32::MIN,
    f32::INFINITY,
    f32::NEG_INFINITY,
    f32::NAN,
];

fn close(a: f32, b: f32, tolerance: f32) -> bool {
    (a - b).abs() <= tolerance
}

#[test]
fn interpolation_holds_its_ends() {
    assert_eq!(remap(5.0, [0.0, 10.0], [100.0, 200.0]), 150.0);
    assert_eq!(remap(-5.0, [0.0, 10.0], [100.0, 200.0]), 100.0);
    assert_eq!(remap(5.0, [10.0, 0.0], [0.0, 1.0]), 0.5);
    assert_eq!(remap(5.0, [3.0, 3.0], [7.0, 9.0]), 7.0);
    for step in [smoothstep, smootherstep] {
        assert_eq!(step(2.0, 4.0, 1.0), 0.0);
        assert_eq!(step(2.0, 4.0, 3.0), 0.5);
        assert_eq!(step(2.0, 4.0, 5.0), 1.0);
    }
    for value in EXTREMES {
        assert!((0.0..=1.0).contains(&clamp01(value)));
        assert!((0.0..=1.0).contains(&smoothstep(0.0, 1.0, value)));
        assert!(sin_cos(value).0.abs() <= 1.0);
        assert!(sqrt(value).is_finite() && powf(value, value).is_finite());
        assert!(remap(value, [value, 1.0], [0.0, value]).is_finite());
        assert!(remap(1.0, [3.0, 3.0], [value, 1.0]).is_finite());
    }
}

#[test]
fn sine_and_cosine_are_right_everywhere() {
    let mut random = SplitMix64::new(11);
    let (mut worst, mut furthest) = (0.0f64, 0.0f64);
    for step in 0..400_000 {
        let reach = if step % 2 == 0 { 10.0 } else { 1.0e6 };
        let angle = random.range(-reach, reach);
        let (exact_sin, exact_cos) = f64::from(angle).sin_cos();
        let (sin, cos) = sin_cos(angle);
        assert_eq!(crate::math::sin(angle), sin);
        worst = worst.max((f64::from(sin) - exact_sin).abs());
        worst = worst.max((f64::from(cos) - exact_cos).abs());
        furthest = furthest.max(f64::from(sin * sin + cos * cos) - 1.0);
    }
    assert!(worst < 2.0e-7, "{worst}");
    assert!(furthest < 5.0e-7, "{furthest}");
    assert_eq!(sin_cos(0.0), (0.0, 1.0));
}

/// Every kind of `f32` that is not negative: 0, subnormal, whole powers of two
/// and what lies around them, and `count` drawn evenly over the bits.
fn magnitudes(count: usize) -> impl Iterator<Item = f32> {
    let mut random = SplitMix64::new(29);
    let edges = (0..=254u32).flat_map(|exponent| {
        [0, 1, 0x3f_ffff, 0x7f_ffff].map(|m| f32::from_bits(exponent << 23 | m))
    });
    edges.chain((0..count).map(move |_| {
        f32::from_bits((random.next_u64() % u64::from(f32::INFINITY.to_bits())) as u32)
    }))
}

/// How many `f32`s lie between two of the same sign.
fn ulps(a: f32, b: f32) -> u32 {
    assert!(a.is_sign_negative() == b.is_sign_negative(), "{a} {b}");
    a.to_bits().abs_diff(b.to_bits())
}

/// How far off `got` is from `exact` as a share of it. Below the smallest
/// ordinary `f32` the last bit is worth more, so there it counts instead.
fn off(got: f32, exact: f64) -> f64 {
    let least = f64::from(f32::MIN_POSITIVE);
    (f64::from(got) - exact).abs() / exact.abs().max(least)
}

#[test]
fn roots_floors_and_lengths_match_the_standard_library() {
    let mut random = SplitMix64::new(3);
    for value in magnitudes(1_000_000) {
        assert_eq!(sqrt(value).to_bits(), value.sqrt().to_bits(), "{value:e}");
        for signed in [value, -value] {
            assert_eq!(floor(signed).to_bits(), signed.floor().to_bits());
            // The standard library's cube root is itself not always the nearest.
            let exact = f64::from(signed).cbrt() as f32;
            assert!(ulps(cbrt(signed), exact) <= 1, "{signed:e}");
        }
        let other = value * random.range(-2.0, 2.0);
        if other.is_finite() {
            let exact = f64::from(value).hypot(f64::from(other)) as f32;
            let length = length2([value, other]);
            assert!(
                ulps(length, exact.min(f32::MAX)) <= 1,
                "{value:e} {other:e}"
            );
            assert_eq!(length2([other, -value]), length);
        }
    }
    // Around every whole number, where rounding the wrong way would show.
    for whole in -70_000i32..=70_000 {
        let whole = whole as f32;
        for value in [whole.next_down(), whole, whole.next_up(), whole + 0.5] {
            assert_eq!(floor(value).to_bits(), value.floor().to_bits(), "{value}");
        }
    }
}

#[test]
fn powers_and_logarithms_match_the_standard_library() {
    let mut random = SplitMix64::new(31);
    let mut worst = [0.0f64; 3];
    for value in magnitudes(400_000).filter(|value| *value > 0.0) {
        let exact = f64::from(value).ln();
        worst[0] = worst[0].max(off(ln(value), exact));
        assert!(ulps(ln(value), exact as f32) <= 1, "{value:e}");

        // Exponents that keep the answer within an `f32`, and those beyond.
        let reach = (100.0 / exact.abs()).min(1.0e30) as f32;
        let exponent = random.range(-reach, reach);
        let exact = f64::from(value).powf(f64::from(exponent));
        if exact < f64::from(f32::MAX) {
            worst[1] = worst[1].max(off(powf(value, exponent), exact));
        } else {
            assert_eq!(powf(value, exponent), f32::MAX);
        }
    }
    for _ in 0..1_000_000 {
        let value = random.range(-110.0, 88.72);
        worst[2] = worst[2].max(off(exp(value), f64::from(value).exp()));
    }
    assert!(worst.iter().all(|worst| *worst < 1.0e-7), "{worst:?}");
    // What colours and easing ask for.
    for step in 0..=u16::MAX {
        let share = f32::from(step) / 65_535.0;
        for exponent in [2.4, 1.0 / 2.4, 2.0, 0.5, 1.0] {
            assert!(ulps(powf(share, exponent), share.powf(exponent)) <= 1);
        }
        let falling = -10.0 * share;
        assert!(ulps(powf(2.0, falling), 2.0f32.powf(falling)) <= 1);
    }
}

#[test]
fn angles_match_the_standard_library() {
    let mut random = SplitMix64::new(37);
    for value in magnitudes(1_000_000) {
        let share = random.range(-1.5, 1.5);
        for (y, x) in [
            (value, value * share),
            (value * share, value),
            (value, -share),
        ] {
            for (y, x) in [(y, x), (-y, x), (y, -x), (-y, -x)] {
                if y.is_finite() && x.is_finite() {
                    let exact = f64::from(y).atan2(f64::from(x)) as f32;
                    assert!(ulps(atan2(y, x), exact) <= 1, "{y:e} {x:e}");
                }
            }
        }
    }
    for y in [0.0, -0.0, 1.0, -1.0, f32::MAX, f32::from_bits(1)] {
        for x in [0.0, -0.0, 1.0, -1.0, f32::MIN, f32::from_bits(1)] {
            assert!(ulps(atan2(y, x), y.atan2(x)) <= 1, "{y:e} {x:e}");
        }
    }
}

#[test]
fn float_functions_answer_a_number_whatever_they_are_given() {
    let below = ln(0.0);
    assert!((-103.3..-103.2).contains(&below));
    for broken in [f32::NAN, f32::NEG_INFINITY, -1.0, -0.0, f32::MIN] {
        assert_eq!(sqrt(broken), 0.0);
        assert_eq!(powf(broken, 2.0), 0.0);
        assert_eq!(ln(broken), below);
    }
    assert_eq!(sqrt(-0.0).to_bits(), (-0.0f32).to_bits());
    assert_eq!(cbrt(-0.0).to_bits(), (-0.0f32).to_bits());
    assert_eq!(floor(-0.0).to_bits(), (-0.0f32).to_bits());
    assert_eq!(cbrt(-27.0), -3.0);
    for (nothing, answer) in [
        (f32::NAN, 0.0),
        (f32::INFINITY, 0.0),
        (f32::NEG_INFINITY, 0.0),
    ] {
        assert_eq!(floor(nothing), answer);
        assert_eq!(cbrt(nothing), answer);
        assert_eq!(length2([nothing, 3.0]), 3.0);
        assert_eq!(atan2(nothing, 1.0), answer);
    }
    assert_eq!(sqrt(f32::INFINITY), f32::MAX.sqrt());
    assert_eq!(length2([f32::MAX, f32::MAX]), f32::MAX);
    assert_eq!(exp(0.0), 1.0);
    assert_eq!(exp(f32::NAN), 1.0);
    assert_eq!((exp(89.0), exp(f32::INFINITY)), (f32::MAX, f32::MAX));
    assert_eq!((exp(-105.0), exp(f32::NEG_INFINITY)), (0.0, 0.0));
    assert_eq!(exp(-103.0), (-103.0f32).exp());
    for base in [f32::from_bits(1), 0.3, 1.0, 7.0, f32::MAX, f32::INFINITY] {
        assert_eq!(powf(base, 0.0), 1.0);
        assert_eq!(powf(base, f32::NAN), 1.0);
        for exponent in EXTREMES.into_iter().filter(|exponent| exponent.is_finite()) {
            let exact = base.powf(exponent).min(f32::MAX);
            assert!(
                ulps(powf(base, exponent), exact) <= 1,
                "{base:e}^{exponent:e}"
            );
        }
    }
    for y in EXTREMES {
        assert!(ln(y).is_finite() && exp(y).is_finite() && cbrt(y).is_finite());
        for x in EXTREMES {
            assert!(atan2(y, x).abs() <= crate::math::PI);
            assert!(length2([x, y]).is_finite() && powf(x, y).is_finite());
        }
    }
}

#[test]
fn generators_give_their_published_numbers() {
    // The first outputs of the reference implementation for seed 1234567.
    let mut split = SplitMix64::new(1_234_567);
    let first = [(); 3].map(|()| split.next_u64());
    assert_eq!(
        first,
        [
            6_457_827_717_110_365_317,
            3_203_168_211_198_807_973,
            9_817_491_932_198_370_423
        ]
    );
    let (mut a, mut b) = (XorShift64::new(9), XorShift64::new(9));
    let numbers: Vec<u64> = (0..64).map(|_| a.next_u64()).collect();
    assert!(numbers.iter().all(|number| *number == b.next_u64()));
    assert_ne!(XorShift64::new(10).next_u64(), numbers[0]);
}

#[test]
fn drawn_numbers_fill_their_range_evenly() {
    let mut split = SplitMix64::new(0);
    let mut shift = XorShift64::new(0);
    let mut faces = [0u32; 6];
    let (mut split_sum, mut shift_sum) = (0.0f64, 0.0f64);
    for _ in 0..60_000 {
        faces[split.below(6) as usize] += 1;
        let (a, b) = (split.next_f32(), shift.range(-2.0, 2.0));
        assert!((0.0..1.0).contains(&a) && (-2.0..=2.0).contains(&b));
        split_sum += f64::from(a);
        shift_sum += f64::from(b);
    }
    assert!(faces.iter().all(|count| (9_500..10_500).contains(count)));
    assert!((split_sum / 60_000.0 - 0.5).abs() < 0.01);
    assert!((shift_sum / 60_000.0).abs() < 0.03);
    assert_eq!(split.below(0), 0);
}

#[test]
fn hashes_spread_neighbours_apart() {
    let mut changed = 0;
    for value in 0..1_000u32 {
        assert!((0.0..1.0).contains(&hash_f32(value)));
        changed += (hash_u32(value) ^ hash_u32(value + 1)).count_ones();
    }
    let average = f64::from(changed) / 1_000.0;
    assert!((15.0..17.0).contains(&average), "{average} of 32 bits");
}

type Noise = fn(u32, f32) -> f32;
type Easing = fn(f32) -> f32;

/// Each noise as a function of one coordinate, the others fixed off the grid.
const NOISES: [Noise; 6] = [
    value_noise_1d,
    gradient_noise_1d,
    |seed, x| value_noise_2d(seed, [x, 0.37]),
    |seed, x| gradient_noise_2d(seed, [x, 0.37]),
    |seed, x| value_noise_3d(seed, [x, 0.37, -4.6]),
    |seed, x| gradient_noise_3d(seed, [x, 0.37, -4.6]),
];

#[test]
fn noise_is_smooth_bounded_and_the_same_every_time() {
    for (which, noise) in NOISES.into_iter().enumerate() {
        let (mut low, mut high) = (0.0f32, 0.0f32);
        let mut before = noise(5, -20.0);
        for step in 1..40_000 {
            let here = noise(5, -20.0 + step as f32 * 0.001);
            assert!(here.abs() <= 1.0);
            assert!(close(here, before, 0.01), "noise {which} jumps at {step}");
            (low, high, before) = (low.min(here), high.max(here), here);
        }
        assert!(low < -0.3 && high > 0.3, "noise {which}: {low}..{high}");
        assert_eq!(noise(5, 1.234), noise(5, 1.234));
        assert_ne!(noise(5, 1.234), noise(6, 1.234));
        for value in EXTREMES {
            assert!(noise(5, value).abs() <= 1.0);
        }
    }
    assert_eq!(gradient_noise_2d(3, [4.0, -7.0]), 0.0);
}

#[test]
fn layered_noise_stays_bounded_whatever_its_settings() {
    let fbm = Fbm::default();
    let one_layer = Fbm { octaves: 1, ..fbm };
    let place = [0.3, 8.9];
    assert_eq!(
        one_layer.sum(1, place, value_noise_2d),
        value_noise_2d(1, place)
    );
    assert_ne!(fbm.sum(1, place, value_noise_2d), value_noise_2d(1, place));
    for lacunarity in EXTREMES {
        for gain in EXTREMES {
            let fbm = Fbm {
                octaves: u32::MAX,
                lacunarity,
                gain,
            };
            assert!(fbm.sum(1, [0.3, gain], gradient_noise_2d).abs() <= 1.0);
        }
    }
}

const EASINGS: [(&str, Easing); 17] = [
    ("in quad", ease_in_quad),
    ("out quad", ease_out_quad),
    ("in out quad", ease_in_out_quad),
    ("in cubic", ease_in_cubic),
    ("out cubic", ease_out_cubic),
    ("in out cubic", ease_in_out_cubic),
    ("in sine", ease_in_sine),
    ("out sine", ease_out_sine),
    ("in out sine", ease_in_out_sine),
    ("in expo", ease_in_expo),
    ("out expo", ease_out_expo),
    ("in out expo", ease_in_out_expo),
    ("in back", ease_in_back),
    ("out back", ease_out_back),
    ("in out back", ease_in_out_back),
    ("out elastic", ease_out_elastic),
    ("out bounce", ease_out_bounce),
];

#[test]
fn easings_go_from_0_to_1_without_a_jump() {
    for (name, ease) in EASINGS {
        assert_eq!((ease(0.0), ease(1.0)), (0.0, 1.0), "{name}");
        assert_eq!((ease(-3.0), ease(3.0)), (0.0, 1.0), "{name}");
        let mut before = 0.0;
        for step in 1..=10_000 {
            let here = ease(step as f32 / 10_000.0);
            assert!((-0.2..=1.4).contains(&here), "{name} at {step}: {here}");
            assert!(close(here, before, 0.004), "{name} jumps at {step}");
            before = here;
        }
        for value in EXTREMES {
            assert!(ease(value).is_finite(), "{name}");
        }
    }
    let symmetric = [ease_in_out_quad, ease_in_out_cubic, ease_in_out_sine];
    for ease in symmetric {
        assert!(close(ease(0.3) + ease(0.7), 1.0, 1.0e-6));
    }
    assert!((1..100).any(|step| ease_out_back(step as f32 / 100.0) > 1.05));
}

const BOUNCY: SpringTuning = SpringTuning {
    frequency_hz: 2.0,
    damping_ratio: 0.3,
};

#[test]
fn springs_come_to_rest_at_their_target() {
    for tuning in [BOUNCY, SpringTuning::critical(2.0)] {
        let mut spring = Spring1D::at(0.0);
        spring.target = 100.0;
        let mut highest = 0.0f32;
        let mut frames = 0;
        while !spring.settle(0.01) {
            highest = highest.max(spring.step(tuning, 1000.0 / 144.0));
            frames += 1;
            assert!(frames < 2_000, "{spring:?} never settles");
        }
        assert_eq!(spring, Spring1D::at(100.0));
        let overshoots = highest > 100.01;
        assert_eq!(overshoots, tuning.damping_ratio < 1.0, "{highest}");
    }
}

#[test]
fn springs_move_alike_at_every_refresh_rate() {
    for tuning in [BOUNCY, SpringTuning::critical(3.0)] {
        let start = Spring1D {
            value: 0.0,
            velocity: 300.0,
            target: 50.0,
        };
        let after = |steps: u32| {
            let mut spring = start;
            for _ in 0..steps {
                spring.step(tuning, 200.0 / steps as f32);
            }
            spring
        };
        let once = after(1);
        for steps in [6, 12, 33, 48, 100] {
            let many = after(steps);
            assert!(close(many.value, once.value, 0.01), "{many:?} {once:?}");
            assert!(
                close(many.velocity, once.velocity, 0.1),
                "{many:?} {once:?}"
            );
        }
    }
}

#[test]
fn near_critical_springs_agree_with_critical_ones() {
    // The two formulas have to meet where one takes over from the other.
    let run = |damping_ratio| {
        let mut spring = Spring1D::at(1.0);
        spring.target = 0.0;
        let tuning = SpringTuning {
            frequency_hz: 1.0,
            damping_ratio,
        };
        spring.step(tuning, 150.0)
    };
    assert!(close(run(0.9989), run(1.0), 1.0e-3));
}

#[test]
fn springs_survive_anything() {
    for value in EXTREMES {
        for other in EXTREMES {
            let mut spring = Spring1D {
                value,
                velocity: other,
                target: value,
            };
            let tuning = SpringTuning {
                frequency_hz: other,
                damping_ratio: value,
            };
            for dt in EXTREMES {
                spring.step(tuning, dt);
                assert!(spring.value.abs() <= MAX_SPRING_VALUE);
                assert!(spring.velocity.is_finite() && spring.target.is_finite());
            }
        }
    }
    let mut still = Spring1D::at(3.0);
    still.target = 9.0;
    assert_eq!(still.step(BOUNCY, 0.0), 3.0, "no time, no motion");
}

#[test]
fn a_plane_spring_settles_as_one() {
    let mut spring = Spring2D::at([0.0, 5.0]);
    spring.set_target([10.0, 5.0]);
    assert!(!spring.settle(0.5), "x still has to move");
    assert_eq!(spring.value(), [0.0, 5.0]);
    for _ in 0..500 {
        spring.step(BOUNCY, 16.0);
    }
    assert!(spring.settle(0.5));
    assert_eq!((spring.value(), spring.velocity()), ([10.0, 5.0], [0.0; 2]));
}

fn all_close(a: Rgba, b: Rgba, tolerance: f32) -> bool {
    let (a, b) = (a.to_array(), b.to_array());
    a.iter().zip(b).all(|(a, b)| close(*a, b, tolerance))
}

#[test]
fn contrast_is_what_wcag_says() {
    let grey = Rgba::from_u32(0x7676_76FF);
    assert!(close(Rgba::WHITE.contrast_ratio(Rgba::BLACK), 21.0, 1.0e-3));
    assert_eq!(grey.contrast_ratio(grey), 1.0);
    // The lightest grey that passes AA on white, and the next that fails.
    assert!(close(grey.contrast_ratio(Rgba::WHITE), 4.542, 1.0e-3));
    let lighter = Rgba::from_u32(0x7777_77FF);
    assert!(close(Rgba::WHITE.contrast_ratio(lighter), 4.478, 1.0e-3));
    let red = Rgba::from_u32(0xFF00_00FF);
    assert!(close(red.luminance(), 0.2126, 1.0e-6));
    assert!(close(red.contrast_ratio(Rgba::WHITE), 3.998, 1.0e-3));
    let glass = Rgba::BLACK.with_alpha(0.5).over(Rgba::WHITE);
    assert_eq!(glass, Rgba::new(0.5, 0.5, 0.5, 1.0));
}

#[test]
fn light_and_srgb_undo_each_other() {
    for step in 0..=255 {
        let channel = step as f32 / 255.0;
        assert!(close(
            linear_to_srgb(srgb_to_linear(channel)),
            channel,
            1.0e-6
        ));
    }
    assert!(close(srgb_to_linear(0.5), 0.214_041, 1.0e-6));
    // Both pieces of the curve meet.
    assert!(close(
        srgb_to_linear(0.040_45),
        srgb_to_linear(0.040_46),
        1.0e-5
    ));
}

#[test]
fn colours_survive_every_model_and_mix() {
    let mut random = SplitMix64::new(4);
    for _ in 0..2_000 {
        let color = Rgba::from_u32(random.next_u32());
        let other = Rgba::from_u32(random.next_u32());
        assert_eq!(Rgba::from_u32(color.to_u32()), color);
        let [h, s, l] = color.to_hsl();
        assert!(all_close(Rgba::from_hsl(h, s, l, color.a), color, 1.0e-4));
        let [h, s, v] = color.to_hsv();
        assert!(all_close(Rgba::from_hsv(h, s, v, color.a), color, 1.0e-4));
        for mix in [Rgba::mix, Rgba::mix_light] {
            assert_eq!(mix(color, other, 0.0).to_u32(), color.to_u32());
            assert_eq!(mix(color, other, 1.0).to_u32(), other.to_u32());
        }
        assert!(color.tint(0.3).luminance() >= color.luminance() - 1.0e-4);
        assert!(color.shade(0.3).luminance() <= color.luminance() + 1.0e-4);
        assert!(close(color.tint(0.3).a, color.a, 1.0e-6));
    }
    assert_eq!(
        Rgba::from_hsv(1.0 / 3.0, 1.0, 1.0, 1.0).to_u32(),
        0x00FF_00FF
    );
    assert_eq!(
        Rgba::from_hsl(-1.0 / 3.0, 1.0, 0.5, 1.0).to_u32(),
        0x0000_FFFF
    );
    // Half way between black and white looks half as light, not half as bright.
    let middle = Rgba::BLACK.mix(Rgba::WHITE, 0.5);
    assert!(close(middle.luminance(), 0.125, 1.0e-3));
}

#[test]
fn colours_are_finite_whatever_they_are_made_of() {
    for a in EXTREMES {
        for b in EXTREMES {
            let raw = Rgba {
                r: a,
                g: b,
                b: a,
                a: b,
            };
            let made = [
                Rgba::new(a, b, a, b),
                Rgba::from_hsl(a, b, a, b),
                Rgba::from_hsv(a, b, a, b),
                raw.mix(Rgba::WHITE, a),
                raw.mix_light(raw, b),
                raw.over(raw),
            ];
            for color in made {
                let channels = color.to_array();
                assert!(
                    channels.iter().all(|c| (0.0..=1.0).contains(c)),
                    "{color:?}"
                );
            }
            let models = [raw.to_hsl(), raw.to_hsv()];
            assert!(models.as_flattened().iter().all(|part| part.is_finite()));
            assert!(raw.contrast_ratio(Rgba::BLACK).is_finite());
        }
    }
}

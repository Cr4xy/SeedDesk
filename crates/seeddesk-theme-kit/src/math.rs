//! Interpolation and the float functions `core` lacks.
//!
//! They are written here rather than taken from a crate so that a theme's
//! module compiles from this crate and the SDK alone, and so that they cost
//! few instructions, which a module pays for one by one. Powers, logarithms
//! and roots are worked out in `f64` and rounded once at the end.

pub use core::f32::consts::{PI, TAU};

/// `value`, or 0 when it is not finite.
#[inline]
#[must_use]
pub const fn finite(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// `value` held between `low` and `high`; one that is not a number counts as
/// 0 first.
///
/// # Panics
///
/// When `low` is above `high`, or either is not a number.
#[inline]
#[must_use]
pub const fn clamp(value: f32, low: f32, high: f32) -> f32 {
    let value = if value.is_nan() { 0.0 } else { value };
    value.clamp(low, high)
}

/// `value` held between 0 and 1.
#[inline]
#[must_use]
pub const fn clamp01(value: f32) -> f32 {
    clamp(value, 0.0, 1.0)
}

/// From `a` at 0 to `b` at 1, and straight on beyond.
#[inline]
#[must_use]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// [`lerp`] for points.
#[inline]
#[must_use]
pub fn lerp2(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [lerp(a[0], b[0], t), lerp(a[1], b[1], t)]
}

/// Where `value` lies on the way from `from[0]` to `from[1]`, carried over to
/// `to` and held within it. An empty `from` gives `to[0]`.
#[inline]
#[must_use]
pub fn remap(value: f32, from: [f32; 2], to: [f32; 2]) -> f32 {
    let span = from[1] - from[0];
    if span == 0.0 {
        return finite(to[0]);
    }
    finite(lerp(to[0], to[1], clamp01((value - from[0]) / span)))
}

/// 0 below `low`, 1 above `high` and an S-curve between, level at both ends.
#[inline]
#[must_use]
pub fn smoothstep(low: f32, high: f32, value: f32) -> f32 {
    let t = remap(value, [low, high], [0.0, 1.0]);
    t * t * (3.0 - 2.0 * t)
}

/// [`smoothstep`] whose bend is level at both ends too.
#[inline]
#[must_use]
pub fn smootherstep(low: f32, high: f32, value: f32) -> f32 {
    smoother(remap(value, [low, high], [0.0, 1.0]))
}

pub(crate) fn smoother(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// The largest angle, in radians, worth telling apart from the next.
const MAX_ANGLE: f32 = 1.0e6;

/// Sine and cosine of an angle in radians, each right to within 2.0e-7.
///
/// A theme's module pays for every instruction, and this takes a small part of
/// what a sine right to the last bit would.
#[inline]
#[must_use]
pub fn sin_cos(angle: f32) -> (f32, f32) {
    let (quarter, r) = reduced(angle);
    let (sin, cos) = (near_sin(r), near_cos(r));
    match quarter & 3 {
        0 => (sin, cos),
        1 => (cos, -sin),
        2 => (-sin, -cos),
        _ => (-cos, sin),
    }
}

/// [`sin_cos`] without the cosine.
#[inline]
#[must_use]
pub fn sin(angle: f32) -> f32 {
    let (quarter, r) = reduced(angle);
    let near = if quarter & 1 == 0 {
        near_sin(r)
    } else {
        near_cos(r)
    };
    if quarter & 2 == 0 {
        near
    } else {
        -near
    }
}

/// The nearest quarter turn, and how far `angle` lies from it.
#[inline]
fn reduced(angle: f32) -> (i32, f32) {
    let angle = f64::from(clamp(angle, -MAX_ANGLE, MAX_ANGLE));
    // The cast rounds towards 0, and halves away from it.
    let quarter = (angle * core::f64::consts::FRAC_2_PI + 0.5f64.copysign(angle)) as i32;
    let from_quarter = angle - f64::from(quarter) * core::f64::consts::FRAC_PI_2;
    (quarter, from_quarter as f32)
}

/// The sine within an eighth turn of 0, by the polynomial of the Cephes
/// library.
#[inline]
fn near_sin(r: f32) -> f32 {
    let s = r * r;
    r + r * s * (-0.166_666_55 + s * (0.008_332_161 - s * 0.000_195_152_96))
}

/// The cosine within an eighth turn of 0, likewise.
#[inline]
fn near_cos(r: f32) -> f32 {
    let s = r * r;
    1.0 - s * 0.5 + s * s * (0.041_666_646 + s * (-0.001_388_731_6 + s * 0.000_024_433_157))
}

const MANTISSA_BITS: u32 = 52;
const EXPONENT_BIAS: i64 = 1023;

/// The square root of a number that is 0 or an ordinary positive `f64`.
///
/// Halving the bits halves the exponent, which lands within 4 % of the root;
/// each of Newton's steps then squares the error.
#[inline]
fn root(value: f64) -> f64 {
    if value == 0.0 {
        return value;
    }
    let mut near = f64::from_bits((value.to_bits() >> 1) + 0x1ff7_a3be_a91d_9b1b);
    near = 0.5 * (near + value / near);
    near = 0.5 * (near + value / near);
    near = 0.5 * (near + value / near);
    0.5 * (near + value / near)
}

/// The square root, right to the last bit; 0 for a negative number.
#[inline]
#[must_use]
pub fn sqrt(value: f32) -> f32 {
    root(f64::from(clamp(value, 0.0, f32::MAX))) as f32
}

/// The cube root, which a negative number has too.
#[inline]
#[must_use]
pub fn cbrt(value: f32) -> f32 {
    let value = finite(value);
    if value == 0.0 {
        return value;
    }
    let size = f64::from(value.abs());
    // A third of the bits lands within 5 % of the root, and each of Halley's
    // steps cubes the error.
    let mut near = f64::from_bits(size.to_bits() / 3 + CBRT_START);
    for _ in 0..2 {
        let cube = near * near * near;
        near = near * (cube + size + size) / (cube + cube + size);
    }
    (near as f32).copysign(value)
}

/// Two thirds of the exponent's bias, less what makes the first guess's error
/// the same on both sides.
const CBRT_START: u64 = 0x2a9f_7893_9b40_fa00;

/// The logarithm to base 2 of a positive ordinary `f64`, to within 5 parts in
/// 10^12.
#[inline]
fn log2(value: f64) -> f64 {
    const ONE: u64 = 1.0f64.to_bits();
    const LEAST: u64 = core::f64::consts::FRAC_1_SQRT_2.to_bits();
    const MANTISSA: u64 = (1 << MANTISSA_BITS) - 1;
    // `value` as `mantissa * 2^exponent`, the mantissa between the square
    // roots of 1/2 and 2.
    let shifted = value.to_bits() + (ONE - LEAST);
    let exponent = (shifted >> MANTISSA_BITS) as i64 - EXPONENT_BIAS;
    let mantissa = f64::from_bits((shifted & MANTISSA) + LEAST);
    let s = (mantissa - 1.0) / (mantissa + 1.0);
    let z = s * s;
    let series = 2.885_390_081_789_987
        + z * (0.961_796_673_451_459_6
            + z * (0.577_083_566_025_295_4
                + z * (0.411_673_765_033_094_8 + z * 0.340_712_062_194_014_2)));
    exponent as f64 + s * series
}

/// 2 to the power of `power`, held within what an `f32` holds.
#[inline]
fn exp2(power: f64) -> f32 {
    if power >= 128.0 {
        return f32::MAX;
    }
    if power < -151.0 {
        return 0.0;
    }
    // The cast rounds towards 0, and halves away from it.
    let whole = (power + 0.5f64.copysign(power)) as i64;
    let rest = power - whole as f64;
    let series = 1.0
        + rest
            * (0.693_147_188_026_228_8
                + rest
                    * (0.240_226_507_605_680_87
                        + rest
                            * (0.055_503_571_142_191_24
                                + rest
                                    * (0.009_618_082_557_285_924
                                        + rest
                                            * (0.001_339_086_336_464_892
                                                + rest * 0.000_154_531_629_421_485_3)))));
    let scale = f64::from_bits(((whole + EXPONENT_BIAS) as u64) << MANTISSA_BITS);
    ((series * scale) as f32).min(f32::MAX)
}

/// `base` to the power of `exponent`, held within what an `f32` holds; 0 for a
/// base that is not above 0.
#[inline]
#[must_use]
pub fn powf(base: f32, exponent: f32) -> f32 {
    let exponent = f64::from(finite(exponent));
    if base > f32::MAX {
        // Beyond every power's reach but the 0th.
        exp2(exponent * f64::MAX)
    } else if base > 0.0 {
        exp2(exponent * log2(f64::from(base)))
    } else {
        0.0
    }
}

/// e to the power of `value`, held within what an `f32` holds.
#[inline]
#[must_use]
pub fn exp(value: f32) -> f32 {
    let value = f64::from(clamp(value, f32::MIN, f32::MAX));
    exp2(value * core::f64::consts::LOG2_E)
}

/// The natural logarithm; a number that is not above 0 counts as the smallest
/// that is, whose logarithm is about -103.3.
#[inline]
#[must_use]
pub fn ln(value: f32) -> f32 {
    const SMALLEST: f32 = f32::from_bits(1);
    let value = f64::from(clamp(value, SMALLEST, f32::MAX));
    (log2(value) * core::f64::consts::LN_2) as f32
}

/// The angle of the point `[x, y]` as seen from the origin, in radians between
/// -[`PI`] and [`PI`], clockwise from the right where `y` points down. The
/// origin's own angle is 0, or half a turn where `x` is -0.0.
#[inline]
#[must_use]
pub fn atan2(y: f32, x: f32) -> f32 {
    use core::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
    let (y, x) = (finite(y), finite(x));
    let (tall, wide) = (f64::from(y.abs()), f64::from(x.abs()));
    let (short, long) = if tall > wide {
        (wide, tall)
    } else {
        (tall, wide)
    };
    // The angle from the nearer axis, first turned by an eighth of a circle
    // where that brings it closer to 0.
    let angle = if short == 0.0 {
        0.0
    } else if short > long * (core::f64::consts::SQRT_2 - 1.0) {
        FRAC_PI_4 + small_atan((short - long) / (short + long))
    } else {
        small_atan(short / long)
    };
    let angle = if tall > wide {
        FRAC_PI_2 - angle
    } else {
        angle
    };
    let angle = if x.is_sign_negative() {
        PI - angle
    } else {
        angle
    };
    (angle as f32).copysign(y)
}

/// The arc tangent within a sixteenth of a turn of 0.
#[inline]
fn small_atan(t: f64) -> f64 {
    let z = t * t;
    t * (0.999_999_999_371_228_3
        + z * (-0.333_333_068_930_511_7
            + z * (0.199_981_830_411_858_3
                + z * (-0.142_395_326_711_555_83
                    + z * (0.105_698_288_158_945_97 - z * 0.060_263_052_490_809_69)))))
}

/// The next whole number at or below `value`.
#[inline]
#[must_use]
pub fn floor(value: f32) -> f32 {
    /// From here on every `f32` is whole.
    const ALL_WHOLE: f32 = 8_388_608.0;
    let value = finite(value);
    if value.abs() >= ALL_WHOLE {
        return value;
    }
    let towards_zero = value as i32 as f32;
    if towards_zero > value {
        towards_zero - 1.0
    } else {
        // -0.0 stays itself.
        towards_zero.copysign(value)
    }
}

/// The length of a vector.
#[inline]
#[must_use]
pub fn length2([x, y]: [f32; 2]) -> f32 {
    let (x, y) = (f64::from(finite(x)), f64::from(finite(y)));
    (root(x * x + y * y) as f32).min(f32::MAX)
}

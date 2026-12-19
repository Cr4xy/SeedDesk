// The picture of a typed line's value over the plane, worked out on the card.
//
// This is the part every picture shares. `crate::shader` writes the rest in
// front of it — which number type `R` is, the angle unit, the plot's colours —
// and after it: the typed line itself, as `fn sample`, and `fn colour_at`,
// which colours one point of the plane the way the drawing on show does.
//
// Everything here says what `crate::eval` and `crate::complex` say, in the
// same order, so that a picture worked out here is the picture the processor
// would have worked out. `R` is f64 wherever the card has it, and then the
// arithmetic is the processor's to the last digit or so. The card has no
// double-precision sine, exponential or logarithm, so those are worked out in
// single precision on either kind of card, from arguments brought into the
// range single precision holds; a line that needs one of them is drawn here
// only while the view is wide enough for that not to show.
//
// A card may assume that no value is ever a NaN or an infinity, so neither is
// ever asked about by comparing a value with itself. A NaN is found by its
// bits, and both are made at run time out of a nought the compiler cannot see.

alias C = vec2<R>;

// The natural logarithm of two in single precision, where the colours are
// worked out. It is written out again rather than narrowed from `LN_2`,
// because a double-precision constant cannot be narrowed while the shader is
// being read.
const LN_2_F32: f32 = 0.6931471805599453;

// The plot's view, as `zoom_pan::Placed` holds it: the window point the
// plane is anchored to and the point of the plane there; the logical pixels
// one unit is drawn as across and — signed as the view divides by it — down;
// the buffer pixels of one logical pixel and the typical size of a field's
// values; the picture's top left corner in the window's own pixels, a
// nought, and how many samples one pixel is worked out from; how much of
// its time every flow in the line runs for, which the time slider sets, and
// how far the box a shape in space is looked for in reaches; and for a shape
// in space, the camera: its right, up and forward directions and where it
// stands, with the middle of the picture across and down and how many
// pixels across and down one unit is worth one unit in front of it, all in
// the picture's own pixels.
struct View {
    anchor_at: vec4<R>,
    scales_pixels_magnitude: vec4<R>,
    corner_nought_samples: vec4<R>,
    along_reach: vec4<R>,
    right_middle_across: vec4<R>,
    up_middle_down: vec4<R>,
    forward_focal_down: vec4<R>,
    eye_focal_across: vec4<R>,
};

@group(0) @binding(0) var<uniform> view: View;

// What the series of one side of the line may still count, as the
// processor's `Scope::terms` is.
var<private> terms: R;

// ------------------------------------------------------- nothing and forever

fn nought() -> R {
    return view.corner_nought_samples.z;
}

// Infinity and NaN are made from their bits rather than by dividing by
// nought: a card that is not asked to keep infinities and NaNs may fold that
// arithmetic away, and some do — `x / x` becomes one. The bits are offset by
// nought, read from the view, so nothing is left to work out before the
// shader runs.
fn infinity() -> R {
    return R(bitcast<f32>(0x7f800000u + u32(f32(nought()))));
}

fn nan_r() -> R {
    return R(bitcast<f32>(0x7fc00000u + u32(f32(nought()))));
}

// How much of its time a flow runs for: `eval::Point::along`.
fn along() -> R {
    return view.along_reach.x;
}

fn nan32(value: f32) -> bool {
    return (bitcast<u32>(value) & 0x7fffffffu) > 0x7f800000u;
}

fn is_nan(value: R) -> bool {
    // Narrowing keeps a NaN a NaN, and its bits cannot be reasoned away.
    return nan32(f32(value));
}

fn is_infinite(value: R) -> bool {
    return abs(value) > LARGEST;
}

fn is_finite(value: R) -> bool {
    return !is_nan(value) && !is_infinite(value);
}

// ------------------------------------------------------------ whole numbers

// `f64::fract`: the part after the point, with the value's own sign.
fn fraction(value: R) -> R {
    return value - trunc(value);
}

// `f64::round`: halves go away from nought, which the card's own rounding
// does not do.
fn round_r(value: R) -> R {
    let whole = trunc(value);
    if (abs(value - whole) >= R(0.5)) {
        return whole + sign(value);
    }
    return whole;
}

// `f64::rem_euclid`: the remainder that is never negative.
fn rem_euclid(value: R, by: R) -> R {
    let remainder = value - by * trunc(value / by);
    if (remainder < R(0.0)) {
        return remainder + abs(by);
    }
    return remainder;
}

// -------------------------------------- what single precision works out

// `log2` of any value R holds, in single precision: the value is brought
// within reach of an f32 by whole powers of two first.
fn log2_r(value: R) -> f32 {
    if (is_nan(value) || value < R(0.0)) {
        return f32(nan_r());
    }
    if (value == R(0.0)) {
        return -f32(infinity());
    }
    if (is_infinite(value)) {
        return f32(infinity());
    }
    var scaled = value;
    var exponent = 0.0;
    let up = R(65536.0);
    let down = R(1.0) / up;
    loop {
        if (scaled <= R(256.0)) {
            break;
        }
        scaled = scaled * down;
        exponent = exponent + 16.0;
    }
    loop {
        if (scaled >= R(1.0) / R(256.0)) {
            break;
        }
        scaled = scaled * up;
        exponent = exponent - 16.0;
    }
    return exponent + log2(f32(scaled));
}

// Two to a whole power, as R holds it.
fn two_to(power: f32) -> R {
    var result = R(1.0);
    var base = select(R(2.0), R(0.5), power < 0.0);
    var count = u32(min(abs(power), 2048.0));
    loop {
        if (count == 0u) {
            break;
        }
        if ((count & 1u) == 1u) {
            result = result * base;
        }
        base = base * base;
        count = count >> 1u;
    }
    return result;
}

// `exp2` over the whole range R holds: the whole part as an exact power of
// two, the rest in single precision.
fn exp2_r(power: R) -> R {
    if (is_nan(power)) {
        return power;
    }
    if (power > R(2048.0)) {
        return infinity();
    }
    if (power < R(-2048.0)) {
        return R(0.0);
    }
    let whole = floor(power);
    return two_to(f32(whole)) * R(exp2(f32(power - whole)));
}

fn exp_r(value: R) -> R {
    return exp2_r(value * LOG2_E);
}

fn ln_r(value: R) -> R {
    return R(log2_r(value)) * LN_2;
}

fn sin_r(value: R) -> R {
    if (!is_finite(value)) {
        return nan_r();
    }
    return R(sin(f32(rem_euclid(value, TAU_R))));
}

fn cos_r(value: R) -> R {
    if (!is_finite(value)) {
        return nan_r();
    }
    return R(cos(f32(rem_euclid(value, TAU_R))));
}

fn sinh_r(value: R) -> R {
    if (abs(value) < R(20.0)) {
        return R(sinh(f32(value)));
    }
    let halved = exp_r(abs(value)) * R(0.5);
    return select(halved, -halved, value < R(0.0));
}

fn cosh_r(value: R) -> R {
    if (abs(value) < R(20.0)) {
        return R(cosh(f32(value)));
    }
    return exp_r(abs(value)) * R(0.5);
}

// Past twenty a single-precision hyperbolic tangent is one, and an infinity
// must not reach the card's own, which may divide one by the other.
fn tanh32(value: R) -> f32 {
    if (is_nan(value)) {
        return f32(nan_r());
    }
    return tanh(f32(clamp(value, R(-20.0), R(20.0))));
}

fn atan2_r(y: R, x: R) -> R {
    if (is_nan(y) || is_nan(x)) {
        return nan_r();
    }
    // Brought to the unit circle first, which says the same direction in a
    // range an f32 holds.
    let size = max(abs(y), abs(x));
    if (size == R(0.0)) {
        return select(R(0.0), PI_R, x < R(0.0) || (x == R(0.0) && sign(x) < R(0.0)));
    }
    if (is_infinite(size)) {
        let unit_y = select(R(0.0), sign(y), is_infinite(y));
        let unit_x = select(R(0.0), sign(x), is_infinite(x));
        return R(atan2(f32(unit_y), f32(unit_x)));
    }
    return R(atan2(f32(y / size), f32(x / size)));
}

// `f64::hypot`, without squaring a large value into an infinity.
fn hypot_r(a: R, b: R) -> R {
    if (is_infinite(a) || is_infinite(b)) {
        return infinity();
    }
    if (is_nan(a) || is_nan(b)) {
        return nan_r();
    }
    let big = max(abs(a), abs(b));
    let small = min(abs(a), abs(b));
    if (big == R(0.0)) {
        return R(0.0);
    }
    let ratio = small / big;
    return big * sqrt(R(1.0) + ratio * ratio);
}

// --------------------------------------------------- the real line's answers

// `eval::power`'s `powf`, for a whole power: multiplied out.
fn r_powi(base: R, power: i32) -> R {
    if (power == 0) {
        return R(1.0);
    }
    // Keep the old complete exceptional path, including zero/infinity
    // parity. Finite negative powers invert before multiplying out.
    let reciprocal_first = power < 0 && base != R(0.0) && is_finite(base);
    var count = u32(abs(power));
    var result = R(1.0);
    var squared = base;
    if (reciprocal_first) {
        squared = R(1.0) / base;
    }
    loop {
        if (count == 0u) {
            break;
        }
        if ((count & 1u) == 1u) {
            result = result * squared;
        }
        count = count >> 1u;
        if (count != 0u) {
            squared = squared * squared;
        }
    }
    if (power < 0 && !reciprocal_first) {
        return R(1.0) / result;
    }
    return result;
}

// `f64::powf`.
fn r_powf(base: R, power: R) -> R {
    if (power == R(0.0) || base == R(1.0)) {
        return R(1.0);
    }
    if (is_nan(base) || is_nan(power)) {
        return nan_r();
    }
    let whole = fraction(power) == R(0.0);
    if (whole && abs(power) <= R(1024.0)) {
        return r_powi(base, i32(power));
    }
    if (base == R(0.0)) {
        return select(infinity(), R(0.0), power > R(0.0));
    }
    if (base < R(0.0)) {
        if (!whole) {
            return nan_r();
        }
        let magnitude = exp2_r(power * R(log2_r(-base)));
        let odd = rem_euclid(power, R(2.0)) == R(1.0);
        return select(magnitude, -magnitude, odd);
    }
    return exp2_r(power * R(log2_r(base)));
}

// `eval::power`: the real root a negative base has under an odd root.
fn r_power(base: R, power: R) -> R {
    if (base >= R(0.0) || fraction(power) == R(0.0)) {
        return r_powf(base, power);
    }
    let reciprocal = R(1.0) / power;
    let rounded = round_r(reciprocal);
    if (abs(reciprocal - rounded) < R(1e-9) && rem_euclid(abs(rounded), R(2.0)) == R(1.0)) {
        return -r_powf(-base, power);
    }
    return nan_r();
}

// The reduced numerator's parity is carried from the expression tree.
fn r_odd_root_power(base: R, power: R, odd_numerator: bool) -> R {
    if (base < R(0.0)) {
        let magnitude = r_powf(-base, power);
        return select(magnitude, -magnitude, odd_numerator);
    }
    return r_powf(base, power);
}

fn r_rem(value: R, by: R) -> R {
    if (by == R(0.0)) {
        return nan_r();
    }
    return rem_euclid(value, by);
}

fn r_sin(value: R) -> R {
    return sin_r(value * ANGLE_IN);
}

fn r_cos(value: R) -> R {
    return cos_r(value * ANGLE_IN);
}

fn r_tan(value: R) -> R {
    let angle = value * ANGLE_IN;
    return sin_r(angle) / cos_r(angle);
}

fn r_asin(value: R) -> R {
    if (!(abs(value) <= R(1.0))) {
        return nan_r();
    }
    return R(asin(f32(value))) * ANGLE_OUT;
}

fn r_acos(value: R) -> R {
    if (!(abs(value) <= R(1.0))) {
        return nan_r();
    }
    return R(acos(f32(value))) * ANGLE_OUT;
}

fn r_atan(value: R) -> R {
    return atan2_r(value, R(1.0)) * ANGLE_OUT;
}

fn r_atan2(y: R, x: R) -> R {
    return atan2_r(y, x) * ANGLE_OUT;
}

fn r_sinh(value: R) -> R {
    return sinh_r(value);
}

fn r_cosh(value: R) -> R {
    return cosh_r(value);
}

fn r_tanh(value: R) -> R {
    return R(tanh32(value));
}

fn r_exp(value: R) -> R {
    return exp_r(value);
}

fn r_ln(value: R) -> R {
    return ln_r(value);
}

fn r_log10(value: R) -> R {
    return R(log2_r(value)) * LOG10_2;
}

fn r_log2(value: R) -> R {
    return R(log2_r(value));
}

// `log(b, x)`: `x.log(b)`, which is `ln x / ln b`.
fn r_log(base: R, value: R) -> R {
    return ln_r(value) / ln_r(base);
}

fn r_sqrt(value: R) -> R {
    if (value < R(0.0) || is_nan(value)) {
        return nan_r();
    }
    return sqrt(value);
}

fn r_cbrt(value: R) -> R {
    if (value == R(0.0) || !is_finite(value)) {
        return value;
    }
    let magnitude = exp2_r(R(log2_r(abs(value))) / R(3.0));
    return select(magnitude, -magnitude, value < R(0.0));
}

fn r_abs(value: R) -> R {
    return abs(value);
}

fn r_im(value: R) -> R {
    return value * R(0.0);
}

fn r_arg(value: R) -> R {
    if (value == R(0.0) || is_nan(value)) {
        return nan_r();
    }
    return select(R(0.0), PI_R, value < R(0.0)) * ANGLE_OUT;
}

fn r_sign(value: R) -> R {
    if (is_nan(value) || value == R(0.0)) {
        return value;
    }
    return sign(value);
}

fn r_floor(value: R) -> R {
    return floor(value);
}

fn r_ceil(value: R) -> R {
    return ceil(value);
}

fn r_round(value: R) -> R {
    return round_r(value);
}

// `f64::min`: a NaN gives way to the other value.
fn r_min(a: R, b: R) -> R {
    if (is_nan(a)) {
        return b;
    }
    if (is_nan(b)) {
        return a;
    }
    return select(b, a, a < b);
}

fn r_max(a: R, b: R) -> R {
    if (is_nan(a)) {
        return b;
    }
    if (is_nan(b)) {
        return a;
    }
    return select(b, a, a > b);
}

fn r_modulo(value: R, by: R) -> R {
    return r_rem(value, by);
}

fn r_hypot(a: R, b: R) -> R {
    return hypot_r(a, b);
}

// Lanczos' approximation, with the g = 7, n = 9 coefficients
// `eval::gamma` uses. The direct and logarithmic forms share the series.
fn lanczos_series(value: R) -> R {
    let shifted = value - R(1.0);
    var series = R(0.9999999999998099);
    series = series + R(676.5203681218851) / (shifted + R(1.0));
    series = series + R(-1259.1392167224028) / (shifted + R(2.0));
    series = series + R(771.3234287776531) / (shifted + R(3.0));
    series = series + R(-176.6150291621406) / (shifted + R(4.0));
    series = series + R(12.507343278686905) / (shifted + R(5.0));
    series = series + R(-0.13857109526572012) / (shifted + R(6.0));
    series = series + R(9.984369578019572e-6) / (shifted + R(7.0));
    series = series + R(1.5056327351493116e-7) / (shifted + R(8.0));
    return series;
}

fn lanczos(value: R) -> R {
    let shifted = value - R(1.0);
    let t = shifted + R(7.5);
    // Keep the established finite positive branch's arithmetic ordering.
    let half_power = r_powf(t, (shifted + R(0.5)) / R(2.0));
    return SQRT_TAU * half_power * exp_r(-t) * half_power * lanczos_series(value);
}

fn log_lanczos_positive(value: R) -> R {
    let t = value + R(6.5);
    return ln_r(SQRT_TAU) + (value - R(0.5)) * ln_r(t) - t
        + ln_r(lanczos_series(value));
}

// Reduce before multiplying by pi, so a large argument's integer part cannot
// erase its side of a pole. Integer poles are handled before this helper.
fn gamma_sin_pi(value: R) -> R {
    let nearest = round_r(value);
    let remainder = value - nearest;
    let residual = abs(remainder);
    var sine = PI_R * residual;
    // sin(t)/t differs from one by less than 1e-7 here. Keep a tiny
    // Double residual in R rather than narrow it away in the wrapper.
    if (residual >= R(0.000244140625)) {
        sine = sin_r(sine);
    }
    let negative = (remainder < R(0.0)) != (rem_euclid(nearest, R(2.0)) == R(1.0));
    return select(sine, -sine, negative);
}

fn r_gamma(value: R) -> R {
    if (is_nan(value) || (is_infinite(value) && value < R(0.0))) {
        return nan_r();
    }
    if (is_finite(value) && value <= R(0.0) && fraction(value) == R(0.0)) {
        return infinity();
    }
    if (value >= REAL_GAMMA_OVERFLOW_START) {
        return infinity();
    }
    if (value < R(0.5)) {
        let sine = gamma_sin_pi(value);
        let magnitude = exp_r(ln_r(PI_R) - ln_r(abs(sine))
            - log_lanczos_positive(R(1.0) - value));
        return select(magnitude, -magnitude, sine < R(0.0));
    }
    return lanczos(value);
}

fn r_factorial(value: R) -> R {
    if (is_nan(value)) {
        return nan_r();
    }
    if (fraction(value) == R(0.0) && value >= R(0.0) && value <= R(170.0)) {
        var product = R(1.0);
        var factor = R(2.0);
        loop {
            if (factor > value) {
                break;
            }
            product = product * factor;
            factor = factor + R(1.0);
        }
        return product;
    }
    return r_gamma(value + R(1.0));
}

// ----------------------------------------------------- the complex numbers

// `Complex::new`, which keeps a negative nought out of a real number.
fn c_new(re: R, im: R) -> C {
    return C(re + R(0.0), im + R(0.0));
}

fn c_real(re: R) -> C {
    return c_new(re, R(0.0));
}

fn c_nan() -> C {
    return c_real(nan_r());
}

fn c_is_real(value: C) -> bool {
    return value.y == R(0.0);
}

fn c_is_nan(value: C) -> bool {
    return is_nan(value.x) || is_nan(value.y);
}

fn c_add(a: C, b: C) -> C {
    return c_new(a.x + b.x, a.y + b.y);
}

fn c_sub(a: C, b: C) -> C {
    return c_new(a.x - b.x, a.y - b.y);
}

fn c_mul(a: C, b: C) -> C {
    if (c_is_real(a) && c_is_real(b)) {
        return c_real(a.x * b.x);
    }
    // Exact finite conjugates have no imaginary cross term in either order.
    if (a.x == b.x && a.y == -b.y
        && is_finite(a.x) && is_finite(a.y) && is_finite(b.x) && is_finite(b.y)) {
        return c_real(fma(a.x, b.x, -a.y * b.y));
    }
    return c_new(fma(a.x, b.x, -a.y * b.y), fma(a.x, b.y, a.y * b.x));
}

fn c_scaled(value: C, by: R) -> C {
    return c_new(value.x * by, value.y * by);
}

// Smith division with the same finite overflow rescue as Complex::divided_by.
// Halve only overflowing sums, keeping ordinary subnormal components intact.
fn smith_component(first: R, ratio: R, second: R, below: R, finite: bool) -> R {
    let above = fma(first, ratio, second);
    if (finite && !is_finite(above)) {
        return (fma(first * R(0.5), ratio, second * R(0.5)) / below) * R(2.0);
    }
    return above / below;
}

fn c_div(a: C, b: C) -> C {
    if (c_is_real(a) && c_is_real(b)) {
        return c_real(a.x / b.x);
    }
    let finite = is_finite(a.x) && is_finite(a.y) && is_finite(b.x) && is_finite(b.y);
    if (abs(b.x) >= abs(b.y)) {
        let ratio = b.y / b.x;
        let below = fma(b.y, ratio, b.x);
        if (finite && !is_finite(below)) {
            let half_below = fma(b.y * R(0.5), ratio, b.x * R(0.5));
            return c_new(fma(a.y * R(0.5), ratio, a.x * R(0.5)) / half_below,
                         fma(-a.x * R(0.5), ratio, a.y * R(0.5)) / half_below);
        }
        return c_new(smith_component(a.y, ratio, a.x, below, finite),
                     smith_component(-a.x, ratio, a.y, below, finite));
    }
    let ratio = b.x / b.y;
    let below = fma(b.x, ratio, b.y);
    if (finite && !is_finite(below)) {
        let half_below = fma(b.x * R(0.5), ratio, b.y * R(0.5));
        return c_new(fma(a.x * R(0.5), ratio, a.y * R(0.5)) / half_below,
                     fma(a.y * R(0.5), ratio, -a.x * R(0.5)) / half_below);
    }
    return c_new(smith_component(a.x, ratio, a.y, below, finite),
                 smith_component(a.y, ratio, -a.x, below, finite));
}

fn c_neg(value: C) -> C {
    return c_new(-value.x, -value.y);
}

fn c_norm(value: C) -> R {
    return hypot_r(value.x, value.y);
}

fn c_arg(value: C) -> R {
    return atan2_r(value.y, value.x);
}

fn c_polar(size: R, angle: R) -> C {
    return c_new(size * cos_r(angle), size * sin_r(angle));
}

fn c_exp(value: C) -> C {
    if (c_is_real(value)) {
        return c_real(exp_r(value.x));
    }
    return c_polar(exp_r(value.x), value.y);
}

fn c_ln(value: C) -> C {
    if (c_is_real(value) && value.x >= R(0.0)) {
        return c_real(ln_r(value.x));
    }
    return c_new(ln_r(c_norm(value)), c_arg(value));
}

fn c_sqrt(value: C) -> C {
    if (c_is_real(value) && value.x >= R(0.0)) {
        return c_real(sqrt(value.x));
    }
    let size = c_norm(value);
    if (size > LARGEST * R(0.5) && is_finite(value.x) && is_finite(value.y)) {
        // Quarter scaling bounds both the norm and its following sums.
        // Use it for finite extreme norms too: a native optimizer can
        // reassociate half sums back into an overflowing unhalved sum.
        let scaled = value * R(0.25);
        let magnitude = c_norm(scaled);
        let re = R(2.0) * sqrt((magnitude + scaled.x) * R(0.5));
        let im = R(2.0) * sqrt((magnitude - scaled.x) * R(0.5));
        return c_new(re, select(im, -im, value.y < R(0.0)));
    }
    let re = sqrt((size + value.x) / R(2.0));
    let im = sqrt((size - value.x) / R(2.0));
    return c_new(re, select(im, -im, value.y < R(0.0)));
}

// `Complex::power` for a whole power the line wrote down: a real base keeps
// the real line's answer, and anything else is multiplied out.
fn c_powi(base: C, power: i32) -> C {
    if (c_is_real(base)) {
        let real = r_powi(base.x, power);
        if (!is_nan(real) || is_nan(base.x)) {
            return c_real(real);
        }
    }
    var count = u32(abs(power));
    var product = c_real(R(1.0));
    var squared = base;
    loop {
        if (count == 0u) {
            break;
        }
        if ((count & 1u) == 1u) {
            product = c_mul(product, squared);
        }
        squared = c_mul(squared, squared);
        count = count >> 1u;
    }
    if (power < 0) {
        return c_div(c_real(R(1.0)), product);
    }
    return product;
}

// `Complex::power`.
fn c_power(base: C, power: C) -> C {
    if (c_is_real(base) && c_is_real(power)) {
        let real = r_power(base.x, power.x);
        if (!is_nan(real) || is_nan(base.x) || is_nan(power.x)) {
            return c_real(real);
        }
    }
    if (c_is_real(power) && fraction(power.x) == R(0.0) && abs(power.x) <= R(1024.0)) {
        return c_powi(base, i32(power.x));
    }
    if (base.x == R(0.0) && base.y == R(0.0)) {
        return select(c_nan(), c_real(R(0.0)), power.x > R(0.0));
    }
    return c_exp(c_mul(power, c_ln(base)));
}

fn c_odd_root_power(base: C, power: C, odd_numerator: bool) -> C {
    if (c_is_real(base) && c_is_real(power)) {
        return c_real(r_odd_root_power(base.x, power.x, odd_numerator));
    }
    return c_power(base, power);
}

// Only a finite original argument can turn an overflowing hyperbolic factor
// into an exact zero component. Invalid inputs keep ordinary multiplication.
fn hyperbolic_product(coefficient: R, factor: R, finite: bool) -> R {
    if (finite && coefficient == R(0.0) && is_infinite(factor)) {
        return R(0.0);
    }
    return coefficient * factor;
}

fn c_sin(value: C) -> C {
    let finite = is_finite(value.x) && is_finite(value.y);
    return c_new(hyperbolic_product(sin_r(value.x), cosh_r(value.y), finite),
                 hyperbolic_product(cos_r(value.x), sinh_r(value.y), finite));
}

fn c_cos(value: C) -> C {
    let finite = is_finite(value.x) && is_finite(value.y);
    return c_new(hyperbolic_product(cos_r(value.x), cosh_r(value.y), finite),
                 hyperbolic_product(-sin_r(value.x), sinh_r(value.y), finite));
}

fn c_sinh(value: C) -> C {
    let finite = is_finite(value.x) && is_finite(value.y);
    return c_new(hyperbolic_product(cos_r(value.y), sinh_r(value.x), finite),
                 hyperbolic_product(sin_r(value.y), cosh_r(value.x), finite));
}

fn c_cosh(value: C) -> C {
    let finite = is_finite(value.x) && is_finite(value.y);
    return c_new(hyperbolic_product(cos_r(value.y), cosh_r(value.x), finite),
                 hyperbolic_product(sin_r(value.y), sinh_r(value.x), finite));
}

fn c_asin(value: C) -> C {
    if (is_finite(value.x) && is_finite(value.y) && value.y != R(0.0)) {
        // In the lower half-plane the root and i*w add. Retain w.x's
        // original side: normalization can erase the radicand's small part.
        let reflected = value.y > R(0.0);
        let w = C(value.x, -abs(value.y));
        let magnitude = max(abs(w.x), abs(w.y));
        if (magnitude >= R(2.0)) {
            let u = w / magnitude;
            let inverse = R(1.0) / magnitude;
            let q = c_sub(c_real(inverse * inverse), c_mul(u, u));
            // |q| >= 3/4. Form the smaller root coordinate by division,
            // without subtracting nearly equal bounded magnitudes.
            let h = sqrt((hypot_r(q.x, q.y) + abs(q.x)) * R(0.5));
            var root = C(h, abs(q.y) / (R(2.0) * h));
            if (q.x < R(0.0)) {
                root = C(abs(q.y) / (R(2.0) * h), h);
            }
            root.y = select(root.y, -root.y, w.x < R(0.0));
            let v = c_add(C(-u.y, u.x), root);
            var phase = R(0.0);
            if (v.x > R(0.0)) {
                let ratio = v.y / v.x;
                // atan(r)/r differs from 1 by at most r*r/3 here.
                // Keeping this in R avoids narrowing a tiny Double phase.
                if (abs(ratio) <= R(0.000244140625)) {
                    phase = ratio;
                } else {
                    phase = atan2_r(v.y, v.x);
                }
            } else {
                phase = atan2_r(v.y, v.x);
            }
            let logarithm = ln_r(hypot_r(v.x, v.y)) + ln_r(magnitude);
            return c_new(phase, select(-logarithm, logarithm, reflected));
        }
        let root = c_sqrt(c_sub(c_real(R(1.0)), c_mul(w, w)));
        let logarithm = c_ln(c_add(C(-w.y, w.x), root));
        return c_new(logarithm.y, select(-logarithm.x, logarithm.x, reflected));
    }
    let i = C(R(0.0), R(1.0));
    let root = c_sqrt(c_sub(c_real(R(1.0)), c_mul(value, value)));
    return c_mul(c_ln(c_add(c_mul(i, value), root)), c_neg(i));
}

// log1p(4*b)/4 for atan's positive normalized magnitude. Keep the
// small argument in R: forming 1+4*b would erase the very component rescued.
fn c_atan_log1p_quarter(b: R) -> R {
    if (b <= R(0.0000000298023223876953125)) {
        // The relative omitted term is at most 2*b <= 2^-24.
        return b;
    }
    if (b <= R(0.03125)) {
        let q = R(4.0) * b;
        let t = q / (R(2.0) + q);
        let w = t * t;
        // t <= 1/17; the relative omitted tail is below 6e-9.
        return t * R(0.5) * (R(1.0) + w * (R(0.3333333333333333) + w * R(0.2)));
    }
    return ln_r(R(1.0) + R(4.0) * b) * R(0.25);
}

fn c_atan(value: C) -> C {
    let iz = c_mul(C(R(0.0), R(1.0)), value);
    let one = c_real(R(1.0));
    let result = c_mul(c_sub(c_ln(c_sub(one, iz)), c_ln(c_add(one, iz))), C(R(0.0), R(0.5)));
    if (result.y != R(0.0) || !is_finite(value.x) || !is_finite(value.y)
        || value.y == R(0.0) || (value.x == R(0.0) && abs(value.y) == R(1.0))) {
        return result;
    }
    // Rescue only a component erased by separately rounded logarithms.
    // Keep the legacy real component, axis/cut convention and exceptions.
    let a = abs(value.y);
    let d = a - R(1.0);
    let scale = max(abs(value.x), abs(d));
    var magnitude: R;
    if (scale >= R(0.5)) {
        let u = value.x / scale;
        let v = d / scale;
        let b = ((a / scale) / scale) / (u * u + v * v);
        magnitude = c_atan_log1p_quarter(b);
    } else {
        magnitude = (ln_r(hypot_r(value.x, R(1.0) + a))
            - ln_r(hypot_r(value.x, R(1.0) - a))) * R(0.5);
    }
    return c_new(result.x, select(magnitude, -magnitude, value.y < R(0.0)));
}

// These log/exp accommodations are local to gamma's combined product. The
// public complex helpers keep their existing approximate admission contract.
fn c_gamma_ln(value: C) -> C {
    let magnitude = c_norm(value);
    if (is_infinite(magnitude) && is_finite(value.x) && is_finite(value.y)) {
        let high = max(abs(value.x), abs(value.y));
        let low = min(abs(value.x), abs(value.y));
        let ratio = low / high;
        return c_new(ln_r(high) + R(0.5) * ln_r(R(1.0) + ratio * ratio), c_arg(value));
    }
    return c_ln(value);
}

fn c_gamma_exp_component(log_radius: R, coefficient: R) -> R {
    if (coefficient == R(0.0)) {
        return R(0.0);
    }
    let magnitude = exp_r(log_radius + ln_r(abs(coefficient)));
    return select(magnitude, -magnitude, coefficient < R(0.0));
}

fn c_gamma_exp(value: C) -> C {
    if (c_is_real(value)) {
        return c_real(exp_r(value.x));
    }
    let radius = exp_r(value.x);
    if (is_infinite(radius) && is_finite(value.x) && is_finite(value.y)) {
        return c_new(c_gamma_exp_component(value.x, cos_r(value.y)),
                     c_gamma_exp_component(value.x, sin_r(value.y)));
    }
    return c_polar(radius, value.y);
}

fn c_gamma_lanczos(value: C) -> C {
    let shifted = c_sub(value, c_real(R(1.0)));
    var series = c_real(R(0.9999999999998099));
    series = c_add(series, c_div(c_real(R(676.5203681218851)), c_add(shifted, c_real(R(1.0)))));
    series = c_add(series, c_div(c_real(R(-1259.1392167224028)), c_add(shifted, c_real(R(2.0)))));
    series = c_add(series, c_div(c_real(R(771.3234287776531)), c_add(shifted, c_real(R(3.0)))));
    series = c_add(series, c_div(c_real(R(-176.6150291621406)), c_add(shifted, c_real(R(4.0)))));
    series = c_add(series, c_div(c_real(R(12.507343278686905)), c_add(shifted, c_real(R(5.0)))));
    series = c_add(series, c_div(c_real(R(-0.13857109526572012)), c_add(shifted, c_real(R(6.0)))));
    series = c_add(series, c_div(c_real(R(9.984369578019572e-6)), c_add(shifted, c_real(R(7.0)))));
    series = c_add(series, c_div(c_real(R(1.5056327351493116e-7)), c_add(shifted, c_real(R(8.0)))));
    let t = c_add(shifted, c_real(R(7.5)));
    // Combine every scale before exponentiating; neither the growing power
    // nor the shrinking exponential is materialized on its own.
    let logarithm = c_add(
        c_add(c_sub(c_mul(c_add(shifted, c_real(R(0.5))), c_gamma_ln(t)), t),
              c_gamma_ln(series)),
        c_real(ln_r(SQRT_TAU)));
    return c_gamma_exp(logarithm);
}

// `complex::gamma`: the reflection formula reaches across once, which is
// all the recursion it ever needs.
fn c_gamma(value: C) -> C {
    if (value.x < R(0.5)) {
        let pi = c_real(PI_R);
        let reflected = c_gamma_lanczos(c_sub(c_real(R(1.0)), value));
        return c_div(pi, c_mul(c_sin(c_mul(pi, value)), reflected));
    }
    return c_gamma_lanczos(value);
}

// ----------------------------------- functions over the complex numbers

// `complex::call`: wherever every value is real, the real functions answer,
// unless they have no answer for a value that is a number.

fn c_into(value: C) -> C {
    return c_scaled(value, ANGLE_IN);
}

fn c_out_of(value: C) -> C {
    return c_scaled(value, R(1.0) / ANGLE_IN);
}

fn real_answers(value: C, real: R) -> bool {
    return c_is_real(value) && (!is_nan(real) || is_nan(value.x));
}

fn cf_sin(a: C) -> C {
    let real = r_sin(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_sin(c_into(a));
}

fn cf_cos(a: C) -> C {
    let real = r_cos(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_cos(c_into(a));
}

fn cf_tan(a: C) -> C {
    let real = r_tan(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    let z = c_into(a);
    return c_div(c_sin(z), c_cos(z));
}

fn cf_asin(a: C) -> C {
    let real = r_asin(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_out_of(c_asin(a));
}

fn cf_acos(a: C) -> C {
    let real = r_acos(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_out_of(c_sub(c_real(PI_R / R(2.0)), c_asin(a)));
}

fn cf_atan(a: C) -> C {
    let real = r_atan(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_out_of(c_atan(a));
}

fn cf_sinh(a: C) -> C {
    let real = r_sinh(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_sinh(a);
}

fn cf_cosh(a: C) -> C {
    let real = r_cosh(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_cosh(a);
}

fn cf_tanh(a: C) -> C {
    let real = r_tanh(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_div(c_sinh(a), c_cosh(a));
}

fn cf_exp(a: C) -> C {
    let real = r_exp(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_exp(a);
}

fn cf_ln(a: C) -> C {
    let real = r_ln(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_ln(a);
}

fn cf_log10(a: C) -> C {
    let real = r_log10(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_scaled(c_ln(a), LOG10_E);
}

fn cf_log2(a: C) -> C {
    let real = r_log2(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_scaled(c_ln(a), LOG2_E);
}

fn cf_log(base: C, value: C) -> C {
    let real = r_log(base.x, value.x);
    if (c_is_real(base) && c_is_real(value) && (!is_nan(real) || is_nan(base.x) || is_nan(value.x))) {
        return c_real(real);
    }
    return c_div(c_ln(value), c_ln(base));
}

fn cf_sqrt(a: C) -> C {
    let real = r_sqrt(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_sqrt(a);
}

fn cf_cbrt(a: C) -> C {
    let real = r_cbrt(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_power(a, c_real(R(1.0) / R(3.0)));
}

fn cf_abs(a: C) -> C {
    if (c_is_real(a)) {
        return c_real(abs(a.x));
    }
    return c_real(c_norm(a));
}

fn cf_re(a: C) -> C {
    return c_real(a.x);
}

fn cf_im(a: C) -> C {
    if (c_is_real(a)) {
        return c_real(r_im(a.x));
    }
    return c_real(a.y);
}

fn cf_arg(a: C) -> C {
    let real = r_arg(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    if (a.x == R(0.0) && a.y == R(0.0)) {
        return c_nan();
    }
    return c_real(c_arg(a) * ANGLE_OUT);
}

fn cf_conj(a: C) -> C {
    return c_new(a.x, -a.y);
}

fn cf_sign(a: C) -> C {
    if (c_is_real(a)) {
        return c_real(r_sign(a.x));
    }
    let size = c_norm(a);
    if (size == R(0.0)) {
        return c_real(R(0.0));
    }
    return c_scaled(a, R(1.0) / size);
}

fn cf_floor(a: C) -> C {
    return c_new(floor(a.x), floor(a.y));
}

fn cf_ceil(a: C) -> C {
    return c_new(ceil(a.x), ceil(a.y));
}

fn cf_round(a: C) -> C {
    return c_new(round_r(a.x), round_r(a.y));
}

// COMPLEX_HYPOT_BEGIN
// This fragment is included only when an emitted expression needs the
// exact short-product kernel. Its coordinates keep independent exponents
// until the final answer, including after cancellation of large squares.
struct HScaled {
    mantissa: R,
    exponent: i32,
};

struct HComplex {
    re: HScaled,
    im: HScaled,
};

struct HInput {
    lo: u32,
    hi: u32,
    exponent: i32,
    negative: bool,
};

// HYPOT_SINGLE_BEGIN
const HYPOT_PRECISION: i32 = 24;
const HYPOT_LIMBS: u32 = 2u;
const HYPOT_INPUT_LIMBS: u32 = 1u;
const HYPOT_MIN_NORMAL_EXP: i32 = -126;
const HYPOT_MIN_SUB_EXP: i32 = -149;
const HYPOT_MAX_EXP: i32 = 127;
const HYPOT_MIN_NORMAL: R = R(1.1754943508222875e-38);
const HYPOT_SUBNORMAL_UP: R = R(16777216.0);
const HYPOT_SUBNORMAL_SHIFT: i32 = 24;
const HYPOT_ROUND_CARRY: u32 = 0x1000000u;

struct HProduct {
    words: array<u32, 2>,
    exponent: i32,
    negative: bool,
};

fn h_decode(value: R) -> HInput {
    let bits = bitcast<u32>(value);
    let exponent = (bits >> 23u) & 255u;
    var significand = bits & 0x7fffffu;
    var power = -149;
    if (exponent != 0u) {
        significand = significand | 0x800000u;
        power = i32(exponent) - 150;
    }
    return HInput(significand, 0u, power, (bits >> 31u) != 0u);
}

fn h_frexp(value: R) -> HScaled {
    let split = frexp(value);
    return HScaled(split.fract, split.exp);
}
// HYPOT_SINGLE_END

// HYPOT_DOUBLE_BEGIN
const HYPOT_PRECISION: i32 = 53;
const HYPOT_LIMBS: u32 = 4u;
const HYPOT_INPUT_LIMBS: u32 = 2u;
const HYPOT_MIN_NORMAL_EXP: i32 = -1022;
const HYPOT_MIN_SUB_EXP: i32 = -1074;
const HYPOT_MAX_EXP: i32 = 1023;
const HYPOT_MIN_NORMAL: R = R(2.2250738585072014e-308);
const HYPOT_SUBNORMAL_UP: R = R(18014398509481984.0);
const HYPOT_SUBNORMAL_SHIFT: i32 = 54;
const HYPOT_ROUND_CARRY: u32 = 0x200000u;

struct HProduct {
    words: array<u32, 4>,
    exponent: i32,
    negative: bool,
};

// Naga's native frexp(f64) result contains an i64 exponent. Keep this
// arithmetic decoder within the existing F64-only device contract instead:
// exact powers of two bring the normal input into f32's normal range, whose
// exponent is only an estimate; exact f64 scaling corrects its boundary bit.
fn h_frexp(value: R) -> HScaled {
    var scaled = value;
    var adjustment = 0;
    let chunk = R(3.4028236692093846e38); // 2^128, the target interval's width
    let bound = R(18446744073709551616.0); // 2^64
    loop {
        if (scaled <= bound) {
            break;
        }
        scaled = scaled / chunk;
        adjustment = adjustment + 128;
    }
    loop {
        if (scaled >= R(1.0) / bound) {
            break;
        }
        scaled = scaled * chunk;
        adjustment = adjustment - 128;
    }
    let estimate = frexp(f32(scaled));
    var fraction = scaled * two_to(-f32(estimate.exp));
    var exponent = estimate.exp + adjustment;
    if (fraction < R(0.5)) {
        fraction = fraction * R(2.0);
        exponent = exponent - 1;
    }
    if (fraction >= R(1.0)) {
        fraction = fraction * R(0.5);
        exponent = exponent + 1;
    }
    return HScaled(fraction, exponent);
}

fn h_decode(value: R) -> HInput {
    var magnitude = abs(value);
    if (magnitude == R(0.0)) {
        return HInput(0u, 0u, 0, false);
    }
    var adjustment = 0;
    if (magnitude < HYPOT_MIN_NORMAL) {
        magnitude = magnitude * HYPOT_SUBNORMAL_UP;
        adjustment = -HYPOT_SUBNORMAL_SHIFT;
    }
    let split = h_frexp(magnitude);
    let q = split.mantissa * R(2097152.0);
    let hi = u32(floor(q));
    let lo = u32((q - R(hi)) * R(4294967296.0));
    return HInput(lo, hi, split.exponent - 53 + adjustment, value < R(0.0));
}
// HYPOT_DOUBLE_END

fn h_normalize(mantissa: R, exponent: i32) -> HScaled {
    if (mantissa == R(0.0) || !is_finite(mantissa)) {
        return HScaled(mantissa, exponent);
    }
    var magnitude = abs(mantissa);
    var adjustment = 0;
    if (magnitude < HYPOT_MIN_NORMAL) {
        magnitude = magnitude * HYPOT_SUBNORMAL_UP;
        adjustment = -HYPOT_SUBNORMAL_SHIFT;
    }
    let split = h_frexp(magnitude);
    let normalized = split.mantissa * R(2.0);
    return HScaled(select(normalized, -normalized, mantissa < R(0.0)),
                   exponent + split.exponent - 1 + adjustment);
}

fn h_decompose(value: R) -> HScaled {
    return h_normalize(value, 0);
}

fn h_pack(value: HScaled) -> R {
    let scaled = h_normalize(value.mantissa, value.exponent);
    if (scaled.mantissa == R(0.0) || !is_finite(scaled.mantissa)) {
        return scaled.mantissa;
    }
    if (scaled.exponent > HYPOT_MAX_EXP) {
        return select(infinity(), -infinity(), scaled.mantissa < R(0.0));
    }
    if (scaled.exponent < HYPOT_MIN_SUB_EXP - 1) {
        return R(0.0);
    }
    if (scaled.exponent < HYPOT_MIN_NORMAL_EXP) {
        // Keep all intermediates normal until the final subnormal result.
        // Preservation of that result follows the existing native contract.
        return (scaled.mantissa * two_to(f32(scaled.exponent - HYPOT_MIN_NORMAL_EXP)))
            * HYPOT_MIN_NORMAL;
    }
    return scaled.mantissa * two_to(f32(scaled.exponent));
}

fn h_mul32(a: u32, b: u32) -> vec2<u32> {
    let a0 = a & 65535u;
    let a1 = a >> 16u;
    let b0 = b & 65535u;
    let b1 = b >> 16u;
    let w0 = a0 * b0;
    let t = a1 * b0 + (w0 >> 16u);
    let w1 = (t & 65535u) + a0 * b1;
    let hi = a1 * b1 + (t >> 16u) + (w1 >> 16u);
    return vec2<u32>((w1 << 16u) | (w0 & 65535u), hi);
}

fn h_product(a: R, b: R, negate: bool, doubled: bool) -> HProduct {
    let left = h_decode(a);
    let right = h_decode(b);
    var product: HProduct;
    product.exponent = left.exponent + right.exponent + select(0, 1, doubled);
    product.negative = (left.negative != right.negative) != negate;
    for (var i = 0u; i < HYPOT_INPUT_LIMBS; i = i + 1u) {
        for (var j = 0u; j < HYPOT_INPUT_LIMBS; j = j + 1u) {
            let pair = h_mul32(select(left.lo, left.hi, i != 0u),
                               select(right.lo, right.hi, j != 0u));
            let at = i + j;
            let low = product.words[at] + pair.x;
            let carry_low = select(0u, 1u, low < product.words[at]);
            product.words[at] = low;
            let high = product.words[at + 1u] + pair.y;
            let carry_high = high < product.words[at + 1u];
            let total = high + carry_low;
            product.words[at + 1u] = total;
            var carry = select(0u, 1u, carry_high || total < high);
            var next = at + 2u;
            loop {
                if (carry == 0u || next >= HYPOT_LIMBS) {
                    break;
                }
                let old = product.words[next];
                product.words[next] = old + carry;
                carry = select(0u, 1u, product.words[next] < old);
                next = next + 1u;
            }
        }
    }
    return product;
}

fn h_scaled_product(a: HScaled, b: HScaled, negate: bool) -> HProduct {
    var product = h_product(a.mantissa, b.mantissa, negate, false);
    product.exponent = product.exponent + a.exponent + b.exponent;
    return product;
}

fn h_word(product: HProduct, index: i32) -> u32 {
    if (index < 0 || index >= i32(HYPOT_LIMBS)) {
        return 0u;
    }
    return product.words[u32(index)];
}

fn h_nonzero(product: HProduct) -> bool {
    var bits = 0u;
    for (var i = 0u; i < HYPOT_LIMBS; i = i + 1u) {
        bits = bits | product.words[i];
    }
    return bits != 0u;
}

fn h_digit(product: HProduct, anchor: i32, index: i32) -> u32 {
    if (!h_nonzero(product)) {
        return 0u;
    }
    let offset = product.exponent - anchor;
    let word = index - offset / 32;
    let shift = u32(offset % 32);
    if (shift == 0u) {
        return h_word(product, word);
    }
    return (h_word(product, word) << shift)
        | (h_word(product, word - 1) >> (32u - shift));
}

struct HExtract {
    live0: u32,
    live1: u32,
    live2: u32,
    sticky: u32,
    saved0: u32,
    saved1: u32,
    saved2: u32,
    saved_sticky: u32,
    saved_index: i32,
};

fn h_extract_one(extract: ptr<function, HExtract>, digit: u32, index: i32) {
    (*extract).sticky = (*extract).sticky | (*extract).live0;
    (*extract).live0 = (*extract).live1;
    (*extract).live1 = (*extract).live2;
    (*extract).live2 = digit;
    if (digit != 0u) {
        (*extract).saved0 = (*extract).live0;
        (*extract).saved1 = (*extract).live1;
        (*extract).saved2 = digit;
        (*extract).saved_sticky = (*extract).sticky;
        (*extract).saved_index = index;
    }
}

fn h_extract_run(extract: ptr<function, HExtract>, digit: u32, index: i32, count: i32) {
    if (count < 3) {
        for (var i = 0; i < count; i = i + 1) {
            h_extract_one(extract, digit, index + i);
        }
        return;
    }
    (*extract).sticky = (*extract).sticky | (*extract).live0
        | (*extract).live1 | (*extract).live2;
    if (digit != 0u && count > 3) {
        (*extract).sticky = (*extract).sticky | digit;
    }
    (*extract).live0 = digit;
    (*extract).live1 = digit;
    (*extract).live2 = digit;
    if (digit != 0u) {
        (*extract).saved0 = digit;
        (*extract).saved1 = digit;
        (*extract).saved2 = digit;
        (*extract).saved_sticky = (*extract).sticky;
        (*extract).saved_index = index + count - 1;
    }
}

// Each emitted digit plus a signed carry represents the exact sum. Empty
// spans collapse to a zero/all-ones run after one carry normalization.
fn h_stream(products: array<HProduct, 4>, anchor: i32, bins: i32, negate: bool,
            extracting: bool, extract: ptr<function, HExtract>) -> vec2<i32> {
    var carry = 0;
    var nonzero = false;
    var index = 0;
    loop {
        if (index >= bins) {
            break;
        }
        var covered = false;
        var following = bins;
        for (var i = 0u; i < 4u; i = i + 1u) {
            let product = products[i];
            if (h_nonzero(product)) {
                let offset = product.exponent - anchor;
                let start = offset / 32;
                let end = start + i32(HYPOT_LIMBS) + select(0, 1, offset % 32 != 0);
                covered = covered || (start <= index && index < end);
                if (start > index) {
                    following = min(following, start);
                }
            }
        }
        var digit = u32(abs(carry));
        var next_carry = 0;
        if (carry < 0) {
            digit = 0xffffffffu - (u32(-carry) - 1u);
            next_carry = -1;
        }
        if (covered) {
            for (var i = 0u; i < 4u; i = i + 1u) {
                let product = products[i];
                let part = h_digit(product, anchor, index);
                let old = digit;
                if (product.negative != negate) {
                    digit = digit - part;
                    next_carry = next_carry - select(0, 1, old < part);
                } else {
                    digit = digit + part;
                    next_carry = next_carry + select(0, 1, digit < old);
                }
            }
        }
        carry = next_carry;
        nonzero = nonzero || digit != 0u;
        if (extracting) {
            h_extract_one(extract, digit, index);
        }
        index = index + 1;
        if (!covered && index < following) {
            let fill = select(0u, 0xffffffffu, carry < 0);
            nonzero = nonzero || fill != 0u;
            if (extracting) {
                h_extract_run(extract, fill, index, following - index);
            }
            index = following;
        }
    }
    return vec2<i32>(carry, select(0, 1, nonzero));
}

fn h_saved_word(extract: HExtract, index: u32) -> u32 {
    switch index {
        case 0u: { return extract.saved0; }
        case 1u: { return extract.saved1; }
        case 2u: { return extract.saved2; }
        default: { return 0u; }
    }
}

fn h_shifted_word(extract: HExtract, drop: u32) -> u32 {
    let index = drop / 32u;
    let shift = drop % 32u;
    let low = h_saved_word(extract, index);
    if (shift == 0u) {
        return low;
    }
    return (low >> shift) | (h_saved_word(extract, index + 1u) << (32u - shift));
}

fn h_round(extract: HExtract, anchor: i32, negative: bool) -> HScaled {
    let bits = 96u - countLeadingZeros(extract.saved2);
    let drop = bits - u32(HYPOT_PRECISION);
    var lo = h_shifted_word(extract, drop);
    var hi = h_shifted_word(extract, drop + 32u);
    let guard_index = drop - 1u;
    let guard = (h_saved_word(extract, guard_index / 32u) >> (guard_index % 32u)) & 1u;
    var lower = extract.saved_sticky;
    for (var i = 0u; i < 3u; i = i + 1u) {
        let below = i32(guard_index) - i32(32u * i);
        if (below >= 32) {
            lower = lower | h_saved_word(extract, i);
        } else if (below > 0) {
            lower = lower | (h_saved_word(extract, i) & ((1u << u32(below)) - 1u));
        }
    }
    var exponent = anchor + 32 * (extract.saved_index - 2)
        + i32(drop) + HYPOT_PRECISION - 1;
    if (guard != 0u && (lower != 0u || (lo & 1u) != 0u)) {
        lo = lo + 1u;
        hi = hi + select(0u, 1u, lo == 0u);
        let overflowed = select(lo, hi, HYPOT_PRECISION > 32) == HYPOT_ROUND_CARRY;
        if (overflowed) {
            lo = (lo >> 1u) | (hi << 31u);
            hi = hi >> 1u;
            exponent = exponent + 1;
        }
    }
    let mantissa = (R(hi) * R(4294967296.0) + R(lo))
        / two_to(f32(HYPOT_PRECISION - 1));
    return HScaled(select(mantissa, -mantissa, negative), exponent);
}

fn h_reduce(products: array<HProduct, 4>) -> HScaled {
    var anchor = 0;
    var top = 0;
    var any = false;
    for (var i = 0u; i < 4u; i = i + 1u) {
        let product = products[i];
        if (h_nonzero(product)) {
            if (!any) {
                anchor = product.exponent;
                top = product.exponent;
            }
            anchor = min(anchor, product.exponent);
            top = max(top, product.exponent);
            any = true;
        }
    }
    if (!any) {
        return HScaled(R(0.0), 0);
    }
    // Translate the radix anchor rather than restricting scaled callers to
    // native input exponents. Gap skipping keeps the work support-bounded.
    let bins = (top - anchor + 31) / 32 + i32(HYPOT_LIMBS) + 1;
    var extract: HExtract;
    let first = h_stream(products, anchor, bins, false, false, &extract);
    if (first.x == 0 && first.y == 0) {
        return HScaled(R(0.0), 0);
    }
    let negative = first.x < 0;
    let second = h_stream(products, anchor, bins, negative, true, &extract);
    return h_round(extract, anchor, negative);
}

fn h_principal(value: C) -> C {
    if (value.x < R(0.0) || (value.x == R(0.0) && value.y < R(0.0))) {
        return c_neg(value);
    }
    return c_new(value.x, value.y);
}

// Finite inputs only. The independently scaled root is also consumed by
// derivatives, where packing h before division could discard the slope.
fn h_hypot_parts(a: C, b: C) -> HComplex {
    if (all(a == C(R(0.0)))) {
        let value = h_principal(b);
        return HComplex(h_decompose(value.x), h_decompose(value.y));
    }
    if (all(b == C(R(0.0)))) {
        let value = h_principal(a);
        return HComplex(h_decompose(value.x), h_decompose(value.y));
    }
    var products: array<HProduct, 4>;
    products[0] = h_product(a.x, a.x, false, false);
    products[1] = h_product(a.y, a.y, true, false);
    products[2] = h_product(b.x, b.x, false, false);
    products[3] = h_product(b.y, b.y, true, false);
    let x = h_reduce(products);
    products[0] = h_product(a.x, a.y, false, true);
    products[1] = h_product(b.x, b.y, false, true);
    var empty: HProduct;
    products[2] = empty;
    products[3] = empty;
    let y = h_reduce(products);
    if (x.mantissa == R(0.0) && y.mantissa == R(0.0)) {
        return HComplex(HScaled(R(0.0), 0), HScaled(R(0.0), 0));
    }
    var exponent = x.exponent;
    if (x.mantissa == R(0.0)) {
        exponent = y.exponent;
    } else if (y.mantissa != R(0.0)) {
        exponent = max(exponent, y.exponent);
    }
    var half = exponent / 2;
    if (exponent < 0 && exponent % 2 != 0) {
        half = half - 1;
    }
    let u = h_pack(HScaled(abs(x.mantissa), x.exponent - 2 * half));
    let v = h_pack(HScaled(abs(y.mantissa), y.exponent - 2 * half));
    let h = sqrt((hypot_r(u, v) + u) * R(0.5));
    let large = h_normalize(h, half);
    var small = HScaled(R(0.0), 0);
    if (y.mantissa != R(0.0)) {
        small = h_normalize(abs(y.mantissa) / (R(2.0) * h), y.exponent - half);
    }
    let negative = y.mantissa < R(0.0);
    if (x.mantissa < R(0.0)) {
        return HComplex(small, HScaled(select(large.mantissa, -large.mantissa, negative), large.exponent));
    }
    return HComplex(large, HScaled(select(small.mantissa, -small.mantissa, negative), small.exponent));
}

fn cf_hypot(a: C, b: C) -> C {
    if (c_is_real(a) && c_is_real(b)) {
        return c_real(hypot_r(a.x, b.x));
    }
    if (!is_finite(a.x) || !is_finite(a.y) || !is_finite(b.x) || !is_finite(b.y)) {
        return c_sqrt(c_add(c_mul(a, a), c_mul(b, b)));
    }
    if (all(a == C(R(0.0)))) {
        return h_principal(b);
    }
    if (all(b == C(R(0.0)))) {
        return h_principal(a);
    }
    let root = h_hypot_parts(a, b);
    return c_new(h_pack(root.re), h_pack(root.im));
}
// COMPLEX_HYPOT_END

fn cf_gamma(a: C) -> C {
    let real = r_gamma(a.x);
    if (real_answers(a, real)) {
        return c_real(real);
    }
    return c_gamma(a);
}

fn cf_factorial(a: C) -> C {
    if (c_is_real(a)) {
        return c_real(r_factorial(a.x));
    }
    return c_gamma(c_add(a, c_real(R(1.0))));
}

// What the complex numbers give no meaning to is answered on the real line
// alone.
fn cf_atan2(a: C, b: C) -> C {
    if (c_is_real(a) && c_is_real(b)) {
        return c_real(r_atan2(a.x, b.x));
    }
    return c_nan();
}

fn cf_modulo(a: C, b: C) -> C {
    if (c_is_real(a) && c_is_real(b)) {
        return c_real(r_modulo(a.x, b.x));
    }
    return c_nan();
}

fn cf_rem(a: C, b: C) -> C {
    return cf_modulo(a, b);
}

// ---------------------------------------------------- generated derivatives

// The same range-aware midpoint as the processor. Keep the tiny operand
// whole when halving it first could lose a representable subnormal mean.
fn r_midpoint(a: R, b: R) -> R {
    if (!is_finite(a) || !is_finite(b)) {
        return (a + b) * R(0.5);
    }
    let half_largest = LARGEST * R(0.5);
    if (abs(a) <= half_largest && abs(b) <= half_largest) {
        return (a + b) * R(0.5);
    }
    let tiny = SMALLEST_NORMAL * R(2.0);
    if (abs(a) < tiny) {
        return a + b * R(0.5);
    }
    if (abs(b) < tiny) {
        return a * R(0.5) + b;
    }
    return a * R(0.5) + b * R(0.5);
}

fn cf_midpoint(a: C, b: C) -> C {
    return c_new(r_midpoint(a.x, b.x), r_midpoint(a.y, b.y));
}

// The generated quotient components keep real atan2 derivatives in real
// mode, and reuse the one Smith division implementation without squares.
fn r_quotient_real(den_re: R, den_im: R, num_re: R, num_im: R) -> R {
    return c_div(c_new(num_re, num_im), c_new(den_re, den_im)).x;
}

fn r_quotient_imag(den_re: R, den_im: R, num_re: R, num_im: R) -> R {
    return c_div(c_new(num_re, num_im), c_new(den_re, den_im)).y;
}

fn cf_quotient_real(den_re: C, den_im: C, num_re: C, num_im: C) -> C {
    if (c_is_real(den_re) && c_is_real(den_im) && c_is_real(num_re) && c_is_real(num_im)) {
        return c_real(r_quotient_real(den_re.x, den_im.x, num_re.x, num_im.x));
    }
    return c_nan();
}

fn cf_quotient_imag(den_re: C, den_im: C, num_re: C, num_im: C) -> C {
    if (c_is_real(den_re) && c_is_real(den_im) && c_is_real(num_re) && c_is_real(num_im)) {
        return c_real(r_quotient_imag(den_re.x, den_im.x, num_re.x, num_im.x));
    }
    return c_nan();
}

// DERIVATIVE_RANGE_BEGIN
// These generated helpers share Hypot's sparse short-product arithmetic.
// The numerator keeps its exponent until the final quotient is packed.
fn derivative_scaled_quotient(above: HScaled, below: HScaled) -> R {
    return h_pack(HScaled(above.mantissa / below.mantissa,
                          above.exponent - below.exponent));
}

fn derivative_product_is_normal(a: R, b: R, product: R) -> bool {
    if (a == R(0.0) || b == R(0.0)) {
        return true;
    }
    return is_finite(product) && abs(product) >= SMALLEST_NORMAL;
}

fn r_hypot_slope(a: R, b: R, da: R, db: R) -> R {
    let h = hypot_r(a, b);
    let first = a * da;
    let second = b * db;
    let above = first + second;
    if (!is_finite(a) || !is_finite(b) || !is_finite(da) || !is_finite(db)) {
        return above / h;
    }
    let same_sign = (first >= R(0.0) && second >= R(0.0))
        || (first <= R(0.0) && second <= R(0.0));
    if (same_sign && is_finite(above) && is_finite(h) && h >= SMALLEST_NORMAL
        && derivative_product_is_normal(a, da, first)
        && derivative_product_is_normal(b, db, second)) {
        return above / h;
    }
    let root = h_hypot_parts(c_real(a), c_real(b)).re;
    if (root.mantissa == R(0.0)) {
        return above / h;
    }
    let numerator = h_reduce(array<HProduct, 4>(
        h_product(a, da, false, false), h_product(b, db, false, false),
        h_product(R(0.0), R(0.0), false, false),
        h_product(R(0.0), R(0.0), false, false)));
    return derivative_scaled_quotient(numerator, root);
}

fn derivative_complex_is_finite(value: C) -> bool {
    return is_finite(value.x) && is_finite(value.y);
}

fn cf_hypot_slope(a: C, b: C, da: C, db: C) -> C {
    if (c_is_real(a) && c_is_real(b) && c_is_real(da) && c_is_real(db)) {
        return c_real(r_hypot_slope(a.x, b.x, da.x, db.x));
    }
    if (!derivative_complex_is_finite(a) || !derivative_complex_is_finite(b)
        || !derivative_complex_is_finite(da) || !derivative_complex_is_finite(db)) {
        return c_div(c_add(c_mul(a, da), c_mul(b, db)), cf_hypot(a, b));
    }
    let root = h_hypot_parts(a, b);
    if (root.re.mantissa == R(0.0) && root.im.mantissa == R(0.0)) {
        return c_real(nan_r());
    }
    let real = h_reduce(array<HProduct, 4>(
        h_product(a.x, da.x, false, false), h_product(a.y, da.y, true, false),
        h_product(b.x, db.x, false, false), h_product(b.y, db.y, true, false)));
    let imaginary = h_reduce(array<HProduct, 4>(
        h_product(a.x, da.y, false, false), h_product(a.y, da.x, false, false),
        h_product(b.x, db.y, false, false), h_product(b.y, db.x, false, false)));
    let hr = root.re;
    let hi = root.im;
    let zero = h_product(R(0.0), R(0.0), false, false);
    let below = h_reduce(array<HProduct, 4>(
        h_scaled_product(hr, hr, false), h_scaled_product(hi, hi, false), zero, zero));
    let real_above = h_reduce(array<HProduct, 4>(
        h_scaled_product(real, hr, false), h_scaled_product(imaginary, hi, false), zero, zero));
    let imaginary_above = h_reduce(array<HProduct, 4>(
        h_scaled_product(imaginary, hr, false), h_scaled_product(real, hi, true), zero, zero));
    return c_new(derivative_scaled_quotient(real_above, below),
                 derivative_scaled_quotient(imaginary_above, below));
}
// DERIVATIVE_RANGE_END

// ------------------------------------------------------------------ counting

// `eval::times_iterated`: a whole, non-negative number of times, or NaN.
fn times_iterated(times: R) -> R {
    if (!(times >= R(0.0) && times < COUNTABLE) || fraction(times) != R(0.0)) {
        return nan_r();
    }
    return times;
}

// `eval::term_count`, or NaN where there is no such count.
fn term_count(first: R, last: R) -> R {
    if (!(abs(first) < COUNTABLE && abs(last) < COUNTABLE)) {
        return nan_r();
    }
    if (last < first) {
        return R(0.0);
    }
    return floor(last - first) + R(1.0);
}

// How many equal steps a flow takes over `span` of its time: one every
// `flow::CARD_STEP` at most, and no more than `flow::MOST_STEPS`, or NaN
// when there is no such count.
fn flow_steps(span: R) -> R {
    if (!is_finite(span)) {
        return nan_r();
    }
    return min(ceil(abs(span) / CARD_STEP), MOST_FLOW_STEPS);
}

// Charge `count` terms to the side being worked out, as a series does
// before it starts: false, and nothing left to count, when it has fewer.
fn charge(count: R) -> bool {
    if (count > terms) {
        terms = R(0.0);
        return false;
    }
    terms = terms - count;
    return true;
}

// `eval::smooth_escape`.
fn smooth_escape(steps: u32, size: R) -> R {
    if (steps == 0u) {
        return R(0.0);
    }
    let ln_size = log2_r(size) * LN_2_F32;
    return max(R(steps) + R(1.0) - R(log2(ln_size)), R(0.0));
}

// `analysis::real_part`.
fn real_part(value: C) -> R {
    if (abs(value.y) <= ROUNDING_IN_THE_PLANE * max(abs(value.x), R(1.0))) {
        return value.x;
    }
    return nan_r();
}

// --------------------------------------------------------------- colouring

// What `colour_at` answers: the colour's three channels as whole numbers
// from nought to 255, and one where there is a colour at all.
const NONE: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 0.0);

// `canvas::byte`: a half rounds up, and nothing lands outside a byte.
fn byte(value: f32) -> f32 {
    if (nan32(value) || !(value > 0.0)) {
        return 0.0;
    }
    let whole = floor(value);
    return min(whole + select(0.0, 1.0, value - whole >= 0.5), 255.0);
}

// `canvas::mix`.
fn mix_colour(start: vec3<f32>, end: vec3<f32>, amount: f32) -> vec3<f32> {
    let along = clamp(amount, 0.0, 1.0);
    return vec3<f32>(
        byte(start.x + (end.x - start.x) * along),
        byte(start.y + (end.y - start.y) * along),
        byte(start.z + (end.z - start.z) * along),
    );
}

// `f64::round` of a channel that is never negative, as `as u32` takes it.
fn whole_channel(value: f32) -> f32 {
    if (nan32(value) || !(value > 0.0)) {
        return 0.0;
    }
    let whole = floor(value);
    return whole + select(0.0, 1.0, value - whole >= 0.5);
}

fn rem_euclid32(value: f32, by: f32) -> f32 {
    let remainder = value - by * trunc(value / by);
    return select(remainder, remainder + abs(by), remainder < 0.0);
}

// `plot::field_colour`.
fn field_colour(value: R) -> vec4<f32> {
    if (is_nan(value)) {
        return NONE;
    }
    let level = tanh32(value / view.scales_pixels_magnitude.w);
    let towards = select(FIELD_WARM, FIELD_COLD, level < 0.0);
    return vec4<f32>(mix_colour(PLOT_BACKGROUND, towards, abs(level) * 0.85), 1.0);
}

// `plot::hsl`.
fn hsl(hue: f32, saturation: f32, lightness: f32) -> vec3<f32> {
    let chroma = (1.0 - abs(2.0 * lightness - 1.0)) * saturation;
    let sector = hue * 6.0;
    let second = chroma * (1.0 - abs(rem_euclid32(sector, 2.0) - 1.0));
    var rgb = vec3<f32>(chroma, 0.0, second);
    let which = u32(max(sector, 0.0));
    if (which == 0u) {
        rgb = vec3<f32>(chroma, second, 0.0);
    } else if (which == 1u) {
        rgb = vec3<f32>(second, chroma, 0.0);
    } else if (which == 2u) {
        rgb = vec3<f32>(0.0, chroma, second);
    } else if (which == 3u) {
        rgb = vec3<f32>(0.0, second, chroma);
    } else if (which == 4u) {
        rgb = vec3<f32>(second, 0.0, chroma);
    }
    let lowest = lightness - chroma / 2.0;
    return vec3<f32>(
        whole_channel(clamp(rgb.x + lowest, 0.0, 1.0) * 255.0),
        whole_channel(clamp(rgb.y + lowest, 0.0, 1.0) * 255.0),
        whole_channel(clamp(rgb.z + lowest, 0.0, 1.0) * 255.0),
    );
}

// `plot::phase_colour`.
fn phase_colour(ended: vec2<R>) -> vec4<f32> {
    if (!is_finite(ended.x) || !is_finite(ended.y)) {
        return NONE;
    }
    let hue = f32(rem_euclid(ended.x / TAU_R, R(1.0)));
    let lightness = 0.3 * f32(cos_r(ended.y)) + 0.5;
    return vec4<f32>(hsl(hue, 0.8, lightness), 1.0);
}

// `plot::domain_colour`.
fn domain_colour(value: C) -> vec4<f32> {
    if (c_is_nan(value)) {
        return NONE;
    }
    let size = c_norm(value);
    if (is_infinite(size)) {
        return vec4<f32>(244.0, 246.0, 250.0, 1.0);
    }
    if (size == R(0.0)) {
        // Nought has no direction and no size to brighten: black, which is
        // where every channel of the processor's colour lands too.
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let hue = rem_euclid32(f32(c_arg(value) / TAU_R), 1.0);
    let doublings = log2_r(size);
    let rings = 0.72 + 0.28 * rem_euclid32(doublings, 1.0);
    let lightness = (0.42 * tanh32(R(0.18 * doublings * LN_2_F32)) + 0.5) * rings;
    return vec4<f32>(hsl(hue, 0.85, lightness), 1.0);
}

// One stretch of the escape palette, `along` of the way from `low` to `high`.
fn escape_band(turn: f32, low_at: f32, high_at: f32, low: vec3<f32>, high: vec3<f32>) -> vec4<f32> {
    let along = clamp((turn - low_at) / (high_at - low_at), 0.0, 1.0);
    let mixed = (high - low) * along + low;
    return vec4<f32>(whole_channel(mixed.x), whole_channel(mixed.y), whole_channel(mixed.z), 1.0);
}

// `plot::escape_colour`.
fn escape_colour(steps: R) -> vec4<f32> {
    if (!is_finite(steps)) {
        return NONE;
    }
    let turn = f32(rem_euclid(steps / ESCAPE_PERIOD, R(1.0)));
    return escape_palette(turn);
}

// ------------------------------------------------------------------ drawing

// Which point of the plane one place in the window is: `Placed::to_content`
// of the place in the window's own pixels, step for step.
fn world(across: R, down: R) -> vec2<R> {
    let pixels = view.scales_pixels_magnitude.z;
    let x = across / pixels;
    let y = down / pixels;
    return vec2<R>(
        view.anchor_at.z + (x - view.anchor_at.x) / view.scales_pixels_magnitude.x,
        view.anchor_at.w + (y - view.anchor_at.y) / view.scales_pixels_magnitude.y,
    );
}

// The colour at one place, or the plot's own where the line has none.
fn colour_or_background(across: R, down: R) -> vec3<u32> {
    let colour = colour_pixel(across, down);
    if (colour.w == 0.0) {
        return vec3<u32>(PLOT_BACKGROUND);
    }
    return vec3<u32>(colour.xyz);
}

@vertex
fn plane_vertex(@builtin(vertex_index) corner: u32) -> @builtin(position) vec4<f32> {
    let spot = vec2<f32>(f32((corner << 1u) & 2u), f32(corner & 2u));
    return vec4<f32>(spot.x * 2.0 - 1.0, 1.0 - spot.y * 2.0, 0.0, 1.0);
}

// One pixel of the picture: the point in its middle, or — for the smoothed
// picture of an escape — the mean of four points inside it, which is what
// turns the speckle of an escape's edge into the edge.
@fragment
fn plane_fragment(@builtin(position) place: vec4<f32>) -> @location(0) vec4<f32> {
    let left = R(u32(place.x)) + view.corner_nought_samples.x;
    let top = R(u32(place.y)) + view.corner_nought_samples.y;
    var colour: vec3<u32>;
    if (view.corner_nought_samples.w > R(1.5)) {
        let total = colour_or_background(left + R(0.25), top + R(0.25))
            + colour_or_background(left + R(0.75), top + R(0.25))
            + colour_or_background(left + R(0.25), top + R(0.75))
            + colour_or_background(left + R(0.75), top + R(0.75));
        colour = (total + vec3<u32>(2u)) / 4u;
    } else {
        colour = colour_or_background(left + R(0.5), top + R(0.5));
    }
    return vec4<f32>(vec3<f32>(colour) / 255.0, 1.0);
}

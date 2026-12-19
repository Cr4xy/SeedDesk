//! Complex evaluation runs only for expressions naming i or z (so √−4 stays undefined in real
//! mode). Real subexpressions still use real functions (keeping (−8)^(1/3) = −2 and exact 5!);
//! series bounds, counters, and integrals remain real.

use crate::eval::{self, Angle, Point};
use crate::expr::{BinaryOp, Expr, Function, Series};
use crate::quadrature::{integrate, Integrand, POINTS_PER_INTERVAL};
use crate::zeta;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Complex {
    pub re: f64,
    pub im: f64,
}

impl Complex {
    pub const ZERO: Self = Self::real(0.0);
    pub const ONE: Self = Self::real(1.0);
    pub const I: Self = Self { re: 0.0, im: 1.0 };
    pub(crate) const NAN: Self = Self::real(f64::NAN);

    /// Normalize -0.0 to +0.0 so real negatives stay on the upper side of branch cuts (e.g. ln(-1)
    /// = +pi*i).
    pub const fn new(re: f64, im: f64) -> Self {
        Self {
            re: re + 0.0,
            im: im + 0.0,
        }
    }

    pub const fn real(re: f64) -> Self {
        Self::new(re, 0.0)
    }

    pub const fn is_real(self) -> bool {
        self.im == 0.0
    }

    pub fn is_nan(self) -> bool {
        self.re.is_nan() || self.im.is_nan()
    }

    pub fn norm(self) -> f64 {
        self.re.hypot(self.im)
    }

    /// Which way from nought, in radians from the positive real line.
    pub fn arg(self) -> f64 {
        self.im.atan2(self.re)
    }

    fn polar(norm: f64, arg: f64) -> Self {
        Self::new(norm * arg.cos(), norm * arg.sin())
    }

    pub fn plus(self, other: Self) -> Self {
        Self::new(self.re + other.re, self.im + other.im)
    }

    pub fn minus(self, other: Self) -> Self {
        Self::new(self.re - other.re, self.im - other.im)
    }

    pub fn times(self, other: Self) -> Self {
        if self.is_real() && other.is_real() {
            return Self::real(self.re * other.re);
        }
        // Prevent asymmetric FMA rounding from leaving a nonzero imaginary part when multiplying
        // finite conjugates.
        if self.re == other.re && self.im == -other.im && self.re.is_finite() && self.im.is_finite()
        {
            return Self::real(self.re.mul_add(other.re, -self.im * other.im));
        }
        Self::new(
            self.re.mul_add(other.re, -self.im * other.im),
            self.re.mul_add(other.im, self.im * other.re),
        )
    }

    pub(crate) fn scaled(self, by: f64) -> Self {
        Self::new(self.re * by, self.im * by)
    }

    pub fn divided_by(self, other: Self) -> Self {
        if self.is_real() && other.is_real() {
            return Self::real(self.re / other.re);
        }
        // Smith division avoids squaring the divisor; halve overflowing FMA sums (or both operands
        // on denom overflow) while keeping subnormals.
        let finite = self.re.is_finite()
            && self.im.is_finite()
            && other.re.is_finite()
            && other.im.is_finite();
        let (
            ratio,
            divisor_first,
            divisor_second,
            real_first,
            real_second,
            imaginary_first,
            imaginary_second,
        ) = if other.re.abs() >= other.im.abs() {
            (
                other.im / other.re,
                other.im,
                other.re,
                self.im,
                self.re,
                -self.re,
                self.im,
            )
        } else {
            (
                other.re / other.im,
                other.re,
                other.im,
                self.re,
                self.im,
                self.im,
                -self.re,
            )
        };
        let below = divisor_first.mul_add(ratio, divisor_second);
        if finite && !below.is_finite() {
            let below = (divisor_first * 0.5).mul_add(ratio, divisor_second * 0.5);
            return Self::new(
                (real_first * 0.5).mul_add(ratio, real_second * 0.5) / below,
                (imaginary_first * 0.5).mul_add(ratio, imaginary_second * 0.5) / below,
            );
        }
        let component = |first: f64, second: f64| {
            let above = first.mul_add(ratio, second);
            if finite && !above.is_finite() {
                ((first * 0.5).mul_add(ratio, second * 0.5) / below) * 2.0
            } else {
                above / below
            }
        };
        Self::new(
            component(real_first, real_second),
            component(imaginary_first, imaginary_second),
        )
    }

    pub const fn negated(self) -> Self {
        Self::new(-self.re, -self.im)
    }

    pub fn exp(self) -> Self {
        if self.is_real() {
            return Self::real(self.re.exp());
        }
        let radius = self.re.exp();
        if radius.is_infinite() && self.re.is_finite() && self.im.is_finite() {
            // A component can fit even when the shared radius cannot.
            let component = |coefficient: f64| {
                if coefficient == 0.0 {
                    0.0
                } else {
                    (self.re + coefficient.abs().ln())
                        .exp()
                        .copysign(coefficient)
                }
            };
            return Self::new(component(self.im.cos()), component(self.im.sin()));
        }
        Self::polar(radius, self.im)
    }

    /// The principal logarithm, whose imaginary part is the angle between
    /// minus and plus pi.
    pub fn ln(self) -> Self {
        if self.is_real() && self.re >= 0.0 {
            return Self::real(self.re.ln());
        }
        let magnitude = self.norm();
        // The magnitude of two finite components can overflow even though
        // its logarithm fits. Compute that logarithm without the magnitude.
        let real = if magnitude.is_infinite() && self.re.is_finite() && self.im.is_finite() {
            let high = self.re.abs().max(self.im.abs());
            let low = self.re.abs().min(self.im.abs());
            let ratio = low / high;
            high.ln() + 0.5 * (ratio * ratio).ln_1p()
        } else {
            magnitude.ln()
        };
        Self::new(real, self.arg())
    }

    /// The principal square root, in the right half of the plane.
    pub fn sqrt(self) -> Self {
        if self.is_real() && self.re >= 0.0 {
            return Self::real(self.re.sqrt());
        }
        if self.re.is_finite() && self.im.is_finite() {
            let scale = self.re.abs().max(self.im.abs());
            let radius = (self.re / scale).hypot(self.im / scale);
            let large = scale.sqrt() * ((radius + self.re.abs() / scale) / 2.0).sqrt();
            return if self.re >= 0.0 {
                Self::new(large, self.im / (2.0 * large))
            } else {
                Self::new(
                    self.im.abs() / (2.0 * large),
                    if self.im < 0.0 { -large } else { large },
                )
            };
        }
        let norm = self.norm();
        let re = ((norm + self.re) / 2.0).sqrt();
        let im = ((norm - self.re) / 2.0).sqrt();
        Self::new(re, if self.im < 0.0 { -im } else { im })
    }

    /// A power. Real numbers whose real power exists keep it, odd roots of
    /// negatives included; a whole exponent is multiplied out, so `(1+i)⁸`
    /// is exactly 16; everything else is the principal value.
    pub fn power(self, exponent: Self) -> Self {
        if self.is_real() && exponent.is_real() {
            let real = eval::power(self.re, exponent.re);
            if !real.is_nan() || self.re.is_nan() || exponent.re.is_nan() {
                return Self::real(real);
            }
        }
        if exponent.is_real() && exponent.re.fract() == 0.0 && exponent.re.abs() <= 1024.0 {
            #[allow(clippy::cast_possible_truncation)]
            let mut count = exponent.re.abs() as u32;
            if self == Self::ZERO && exponent.re < 0.0 {
                return Self::ONE.divided_by(Self::ZERO);
            }
            let mut base = if exponent.re < 0.0 {
                Self::ONE.divided_by(self)
            } else {
                self
            };
            let mut product = Self::ONE;
            while count > 0 {
                crate::work::checkpoint();
                if count & 1 == 1 {
                    product = product.times(base);
                }
                count >>= 1;
                if count > 0 {
                    base = base.times(base);
                }
            }
            return product;
        }
        if self == Self::ZERO {
            return if exponent.re > 0.0 {
                Self::ZERO
            } else {
                Self::NAN
            };
        }
        exponent.times(self.ln()).exp()
    }

    pub(crate) fn sin(self) -> Self {
        let finite = self.re.is_finite() && self.im.is_finite();
        Self::new(
            hyperbolic_component(self.re.sin(), self.im.cosh(), finite),
            hyperbolic_component(self.re.cos(), self.im.sinh(), finite),
        )
    }

    fn cos(self) -> Self {
        let finite = self.re.is_finite() && self.im.is_finite();
        Self::new(
            hyperbolic_component(self.re.cos(), self.im.cosh(), finite),
            hyperbolic_component(-self.re.sin(), self.im.sinh(), finite),
        )
    }

    /// Scale double-angle identity by 2*exp(-2|y|), splitting the factor in the real numerator to
    /// preserve subnormals.
    fn tan(self) -> Self {
        if !(self.re.is_finite() && self.im.is_finite()) {
            return self.sin().divided_by(self.cos());
        }
        let a = self.im.abs();
        let h = (-a).exp();
        let q = h * h;
        let u = -(-2.0 * a).exp_m1();
        let (s, c) = self.re.sin_cos();
        let denominator = u * u + 4.0 * q * c * c;
        Self::new(
            ((4.0 * s * c) * h) * h / denominator,
            (-(-4.0 * a).exp_m1() / denominator).copysign(self.im),
        )
    }

    fn tanh(self) -> Self {
        if !(self.re.is_finite() && self.im.is_finite()) {
            return self.sinh().divided_by(self.cosh());
        }
        let tangent = Self::new(-self.im, self.re).tan();
        Self::new(tangent.im, -tangent.re)
    }

    fn sinh(self) -> Self {
        let finite = self.re.is_finite() && self.im.is_finite();
        Self::new(
            hyperbolic_component(self.im.cos(), self.re.sinh(), finite),
            hyperbolic_component(self.im.sin(), self.re.cosh(), finite),
        )
    }

    fn cosh(self) -> Self {
        let finite = self.re.is_finite() && self.im.is_finite();
        Self::new(
            hyperbolic_component(self.im.cos(), self.re.cosh(), finite),
            hyperbolic_component(self.im.sin(), self.re.sinh(), finite),
        )
    }

    /// Evaluate in the lower half-plane so iz + sqrt(1 - z^2) adds instead of cancelling; use asinh
    /// on the imaginary axis.
    fn asin(self) -> Self {
        if self.re.is_finite() && self.im.is_finite() && self.im != 0.0 {
            if self.re == 0.0 {
                return Self::new(0.0, asinh_safe(self.im));
            }
            let reflected = self.im > 0.0;
            let w = if reflected {
                Self::new(self.re, -self.im)
            } else {
                self
            };
            let scale = w.re.abs().max(w.im.abs());
            let logarithm = if scale >= 2.0 {
                let u = Self::new(w.re / scale, w.im / scale);
                let reciprocal = 1.0 / scale;
                let q = Self::real(reciprocal * reciprocal).minus(u.times(u));
                let root = q.sqrt();
                // Carry w.re's sign across the root cut in case normalization erased q.im.
                let root = Self::new(root.re, root.im.abs().copysign(w.re));
                Self::new(-u.im, u.re)
                    .plus(root)
                    .ln()
                    .plus(Self::real(scale.ln()))
            } else {
                let root = Self::ONE.minus(w.times(w)).sqrt();
                Self::new(-w.im, w.re).plus(root).ln()
            };
            let result = Self::new(logarithm.im, -logarithm.re);
            return if reflected {
                Self::new(result.re, -result.im)
            } else {
                result
            };
        }
        let root = Self::ONE.minus(self.times(self)).sqrt();
        Self::I.times(self).plus(root).ln().times(Self::I.negated())
    }

    /// `atan z = (i/2) (ln(1 − iz) − ln(1 + iz))`.
    fn atan(self) -> Self {
        let iz = Self::I.times(self);
        let result = Self::ONE
            .minus(iz)
            .ln()
            .minus(Self::ONE.plus(iz).ln())
            .times(Self::new(0.0, 0.5));
        if result.im != 0.0
            || !self.re.is_finite()
            || !self.im.is_finite()
            || self.im == 0.0
            || (self.re == 0.0 && self.im.abs() == 1.0)
        {
            return result;
        }
        // Only rescue components erased by separately rounded logs; keep result.re's branch-cut
        // convention.
        let a = self.im.abs();
        let d = a - 1.0;
        let scale = self.re.abs().max(d.abs());
        let magnitude = if scale >= 0.5 {
            let u = self.re / scale;
            let v = d / scale;
            let b = ((a / scale) / scale) / (u * u + v * v);
            (4.0 * b).ln_1p() * 0.25
        } else {
            (self.re.hypot(1.0 + a).ln() - self.re.hypot(1.0 - a).ln()) * 0.5
        };
        Self::new(result.re, magnitude.copysign(self.im))
    }

    fn componentwise(self, with: impl Fn(f64) -> f64) -> Self {
        Self::new(with(self.re), with(self.im))
    }
}

fn hyperbolic_component(coefficient: f64, factor: f64, finite: bool) -> f64 {
    if finite && coefficient == 0.0 && factor.is_infinite() {
        0.0
    } else {
        coefficient * factor
    }
}

fn asinh_safe(value: f64) -> f64 {
    let size = value.abs();
    if size > 268_435_456.0 {
        (size.ln() + std::f64::consts::LN_2).copysign(value)
    } else {
        size.asinh().copysign(value)
    }
}

/// The gamma function off the real line: Lanczos' approximation, as the
/// real one is, with the reflection formula for the left half of the plane.
pub(crate) fn gamma(z: Complex) -> Complex {
    if z.re < 0.5 {
        let pi = Complex::real(std::f64::consts::PI);
        return pi.divided_by(pi.times(z).sin().times(gamma(Complex::ONE.minus(z))));
    }
    log_gamma_right_half(z).exp()
}

/// The shifted Lanczos base and the logarithm of its coefficient sum.
/// Keeping these separate lets reflection cancel its large exponential
/// scales before rounding the combined logarithm.
pub(crate) fn lanczos_log_parts(z: Complex) -> (Complex, Complex) {
    const COEFFICIENTS: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    let shifted = z.minus(Complex::ONE);
    let mut series = Complex::real(COEFFICIENTS[0]);
    for (index, coefficient) in COEFFICIENTS.iter().enumerate().skip(1) {
        crate::work::checkpoint();
        series = series.plus(
            Complex::real(*coefficient).divided_by(shifted.plus(Complex::real(index as f64))),
        );
    }
    (shifted.plus(Complex::real(7.5)), series.ln())
}

/// Log gamma for Re(z)>=1/2. Growth and decay meet before exponentiation;
/// the same coefficient series supplies ordinary gamma and zeta reflection.
pub(crate) fn log_gamma_right_half(z: Complex) -> Complex {
    let (t, series) = lanczos_log_parts(z);
    z.minus(Complex::real(0.5))
        .times(t.ln())
        .minus(t)
        .plus(series)
        .plus(Complex::real(0.5 * (2.0 * std::f64::consts::PI).ln()))
}

/// Work one expression out over the complex numbers at one point of the
/// plane, with its series allowed this many terms between them.
pub fn evaluate(expr: &Expr, at: Point, angle: Angle, terms: u64) -> Complex {
    let mut scope = Scope {
        counted: Vec::new(),
        terms,
    };
    worked(expr, at, angle, &mut scope)
}

/// What the series around one part of an expression are counting at, and how
/// many terms they may still count. Counting is real however complex the
/// terms are.
struct Scope {
    counted: Vec<Complex>,
    terms: u64,
}

fn worked(expr: &Expr, at: Point, angle: Angle, scope: &mut Scope) -> Complex {
    crate::work::grow(|| {
        if let Some((re, im)) = crate::expr::exact_complex_identity(expr) {
            return Complex::new(re, im);
        }
        match expr {
            Expr::Number(value) | Expr::Decimal { value, .. } => Complex::real(*value),
            Expr::Constant(constant) => Complex::real(constant.value()),
            Expr::Variable(var) => Complex::real(at.get(*var)),
            Expr::Index(slot) => scope.counted.get(*slot).copied().unwrap_or(Complex::NAN),
            Expr::AngleUnit => Complex::real(angle.radians(1.0)),
            Expr::Imaginary => Complex::I,
            Expr::Series {
                kind,
                slot,
                term,
                from,
                to,
            } => {
                let (from, to) = (worked(from, at, angle, scope), worked(to, at, angle, scope));
                // An iteration may start anywhere in the plane; everything else
                // counts or runs along the real line.
                if *kind == Series::Iterate && to.is_real() {
                    return iterate(*slot, term, (from, to.re), at, angle, scope);
                }
                if *kind == Series::Escape && to.is_real() {
                    return escape(*slot, term, (from, to.re), at, angle, scope);
                }
                if !(from.is_real() && to.is_real()) {
                    return Complex::NAN;
                }
                match kind {
                    Series::Integral => integral(*slot, term, (from.re, to.re), at, angle, scope),
                    Series::Iterate | Series::Escape | Series::Family | Series::Orbit => {
                        Complex::NAN
                    }
                    Series::Sum | Series::Product => {
                        series(*kind, *slot, term, (from.re, to.re), at, angle, scope)
                    }
                }
            }
            // A flow runs on the real line. One that reads nothing complex
            // around it is worked out there; any other has no value.
            Expr::Flow(flow) => {
                let alone = !expr.is_complex()
                    && expr
                        .outermost_index()
                        .is_none_or(|outermost| outermost >= flow.slot);
                if !alone {
                    return Complex::NAN;
                }
                eval::flow_end(flow, at, angle)
                    .and_then(|ended| ended.first().copied())
                    .map_or(Complex::NAN, Complex::real)
            }
            Expr::Negate(inner) => worked(inner, at, angle, scope).negated(),
            Expr::Factorial(inner) => {
                let value = worked(inner, at, angle, scope);
                if value.is_real() {
                    Complex::real(eval::factorial(value.re))
                } else {
                    gamma(value.plus(Complex::ONE))
                }
            }
            Expr::Binary { op, left, right } => {
                let left = worked(left, at, angle, scope);
                let right = worked(right, at, angle, scope);
                match op {
                    BinaryOp::Add => left.plus(right),
                    BinaryOp::Subtract => left.minus(right),
                    BinaryOp::Multiply => left.times(right),
                    BinaryOp::Divide => left.divided_by(right),
                    BinaryOp::Power => left.power(right),
                    BinaryOp::OddRootPower { odd_numerator } => {
                        if left.im == 0.0 && right.im == 0.0 {
                            Complex::real(crate::eval::odd_root_power(
                                left.re,
                                right.re,
                                *odd_numerator,
                            ))
                        } else {
                            left.power(right)
                        }
                    }
                    BinaryOp::Remainder => real_only(&[left, right], |values| {
                        if values[1] == 0.0 {
                            f64::NAN
                        } else {
                            values[0].rem_euclid(values[1])
                        }
                    }),
                }
            }
            Expr::Call {
                function,
                arguments,
            } => {
                let mut values = [Complex::NAN; 8];
                let count = arguments.len().min(values.len());
                for (slot, argument) in values.iter_mut().zip(arguments.iter()).take(count) {
                    crate::work::checkpoint();
                    *slot = worked(argument, at, angle, scope);
                }
                call(*function, &values[..count], angle, &mut scope.terms)
            }
        }
    })
}

fn real_only(values: &[Complex], with: impl Fn(&[f64]) -> f64) -> Complex {
    if !values.iter().all(|value| value.is_real()) {
        return Complex::NAN;
    }
    let reals: Vec<f64> = values.iter().map(|value| value.re).collect();
    Complex::real(with(&reals))
}

fn call(function: Function, values: &[Complex], angle: Angle, terms: &mut u64) -> Complex {
    // Wherever every value is real, the real functions answer: then a
    // complex line agrees with a real one to the last digit wherever both
    // have an answer.
    if values.iter().all(|value| value.is_real()) {
        let reals: Vec<f64> = values.iter().map(|value| value.re).collect();
        let real = eval::call(function, &reals, angle, terms);
        if !real.is_nan() || reals.iter().any(|value| value.is_nan()) {
            return Complex::real(real);
        }
    }
    let first = values.first().copied().unwrap_or(Complex::NAN);
    let second = values.get(1).copied().unwrap_or(Complex::NAN);
    let into = |z: Complex| z.scaled(angle.radians(1.0));
    let out_of = |z: Complex| z.scaled(1.0 / angle.radians(1.0));
    match function {
        Function::Sin => into(first).sin(),
        Function::Cos => into(first).cos(),
        Function::Tan => into(first).tan(),
        Function::Asin => out_of(first.asin()),
        Function::Acos => out_of(Complex::real(std::f64::consts::FRAC_PI_2).minus(first.asin())),
        Function::Atan => out_of(first.atan()),
        Function::Sinh => first.sinh(),
        Function::Cosh => first.cosh(),
        Function::Tanh => first.tanh(),
        Function::Exp => first.exp(),
        Function::Ln => first.ln(),
        Function::Log if values.len() >= 2 => second.ln().divided_by(first.ln()),
        Function::Log => first.ln().scaled(std::f64::consts::LOG10_E),
        Function::Log2 => first.ln().scaled(std::f64::consts::LOG2_E),
        Function::Sqrt => first.sqrt(),
        Function::Cbrt => first.power(Complex::real(1.0 / 3.0)),
        Function::Abs => Complex::real(first.norm()),
        Function::Re => Complex::real(first.re),
        Function::Im => Complex::real(first.im),
        Function::Arg if first == Complex::ZERO => Complex::NAN,
        Function::Arg => Complex::real(angle.angle(first.arg())),
        Function::Conj => Complex::new(first.re, -first.im),
        Function::Sign => {
            let scale = first.re.abs().max(first.im.abs());
            if scale == 0.0 {
                Complex::ZERO
            } else {
                // Normalize without a reciprocal of a subnormal or a norm
                // beyond the largest finite number.
                let unit = Complex::new(first.re / scale, first.im / scale);
                unit.scaled(1.0 / unit.norm())
            }
        }
        // The whole numbers of the plane are the ones whose two parts are
        // whole, so rounding rounds each part.
        Function::Floor => first.componentwise(f64::floor),
        Function::Ceil => first.componentwise(f64::ceil),
        Function::Round => first.componentwise(f64::round),
        Function::Hypot => complex_hypot(first, second),
        Function::HypotSlope => complex_hypot_slope(
            first,
            second,
            values.get(2).copied().unwrap_or(Complex::NAN),
            values.get(3).copied().unwrap_or(Complex::NAN),
        ),
        Function::Midpoint => {
            let midpoint = |a: f64, b: f64| {
                if a.is_finite() && b.is_finite() {
                    a.midpoint(b)
                } else {
                    (a + b) * 0.5
                }
            };
            Complex::new(midpoint(first.re, second.re), midpoint(first.im, second.im))
        }
        Function::Gamma => gamma(first),
        Function::Zeta => zeta::zeta(first, terms),
        // Ordering, remainders, primes, and divisors only apply to real numbers; all-real inputs
        // already dispatched above, so complex inputs here return no answer.
        Function::Atan2
        | Function::QuotientReal
        | Function::QuotientImag
        | Function::Min
        | Function::Max
        | Function::Modulo
        | Function::IsPrime
        | Function::PrimePi
        | Function::Mobius
        | Function::BesselJ
        | Function::Gcd
        | Function::Lcm => Complex::NAN,
    }
}

/// Principal sqrt(a*a+b*b), retaining range and exact signed cancellation
/// of finite products until the two result components are packed separately.
fn complex_hypot(a: Complex, b: Complex) -> Complex {
    if !(a.re.is_finite() && a.im.is_finite() && b.re.is_finite() && b.im.is_finite()) {
        return a.times(a).plus(b.times(b)).sqrt();
    }
    let principal = |z: Complex| {
        if z.re < 0.0 || (z.re == 0.0 && z.im < 0.0) {
            z.negated()
        } else {
            z
        }
    };
    if a == Complex::ZERO {
        return principal(b);
    }
    if b == Complex::ZERO {
        return principal(a);
    }
    crate::complex_range::finite_hypot(a, b)
}

/// A generated derivative keeps the same complex principal branch as Hypot.
/// The finite engine retains numerator and root exponents through division;
/// exceptional inputs keep the defining expression's existing arithmetic.
fn complex_hypot_slope(a: Complex, b: Complex, da: Complex, db: Complex) -> Complex {
    if [a, b, da, db]
        .iter()
        .all(|z| z.re.is_finite() && z.im.is_finite())
    {
        crate::complex_range::finite_hypot_slope(a, b, da, db)
    } else {
        a.times(da)
            .plus(b.times(db))
            .divided_by(complex_hypot(a, b))
    }
}

fn series(
    kind: Series,
    slot: usize,
    term: &Expr,
    (from, to): (f64, f64),
    at: Point,
    angle: Angle,
    scope: &mut Scope,
) -> Complex {
    crate::work::grow(|| {
        let Some(count) = eval::term_count(from, to) else {
            return Complex::NAN;
        };
        if count > scope.terms {
            scope.terms = 0;
            return Complex::NAN;
        }
        scope.terms -= count;
        scope.counted.resize(slot, Complex::NAN);
        scope.counted.push(Complex::real(from));
        let mut total = Complex::real(kind.empty());
        let mut compensation = Complex::ZERO;
        let mut step = from;
        for _ in 0..count {
            crate::work::checkpoint();
            scope.counted[slot] = Complex::real(step);
            let value = worked(term, at, angle, scope);
            match kind {
                Series::Product => total = total.times(value),
                Series::Sum => {
                    eval::compensated_add(&mut total.re, &mut compensation.re, value.re);
                    eval::compensated_add(&mut total.im, &mut compensation.im, value.im);
                }
                Series::Integral
                | Series::Iterate
                | Series::Escape
                | Series::Family
                | Series::Orbit => unreachable!("only a sum or product is counted out"),
            }
            if total.is_nan() {
                break;
            }
            step += 1.0;
        }
        scope.counted.truncate(slot);
        if kind == Series::Sum {
            Complex::new(
                eval::compensated_total(total.re, compensation.re),
                eval::compensated_total(total.im, compensation.im),
            )
        } else {
            total
        }
    })
}

/// Iterates term with w bound to the running value; escaping to infinity yields no answer (leaving
/// the exterior of a Mandelbrot set empty).
fn iterate(
    slot: usize,
    term: &Expr,
    (start, times): (Complex, f64),
    at: Point,
    angle: Angle,
    scope: &mut Scope,
) -> Complex {
    crate::work::grow(|| {
        let Some(count) = eval::times_iterated(times) else {
            return Complex::NAN;
        };
        if count > scope.terms {
            scope.terms = 0;
            return Complex::NAN;
        }
        scope.terms -= count;
        scope.counted.resize(slot, Complex::NAN);
        scope.counted.push(start);
        let mut value = start;
        for _ in 0..count {
            crate::work::checkpoint();
            scope.counted[slot] = value;
            value = worked(term, at, angle, scope);
            if value.is_nan() {
                break;
            }
        }
        scope.counted.truncate(slot);
        value
    })
}

/// Evaluates a family's term for n = first, first + 1, ... to plot complex families without x or y;
/// members with no value are omitted (enabling filtering via e.g. division by isprime(n)).
pub fn members(
    term: &Expr,
    slot: usize,
    first: f64,
    count: u64,
    angle: Angle,
    terms: u64,
) -> Vec<Complex> {
    crate::work::grow(|| {
        let mut scope = Scope {
            counted: vec![Complex::NAN; slot + 1],
            terms,
        };
        let mut points = Vec::new();
        for step in 0..count {
            crate::work::checkpoint();
            scope.counted[slot] = Complex::real(first + step as f64);
            let value = worked(term, Point::ORIGIN, angle, &mut scope);
            if value.re.is_finite() && value.im.is_finite() {
                points.push(value);
            }
        }
        points
    })
}

/// The points of the plane a complex orbit takes over the second half of its
/// steps, from its one start, as [`eval::orbit`] takes real values: what it
/// settles onto, until it has no value or runs off to infinity.
pub fn orbit(expr: &Expr, angle: Angle, terms: u64) -> Vec<Complex> {
    crate::work::grow(|| {
        let Expr::Series {
            kind: Series::Orbit,
            slot,
            term,
            from,
            to,
        } = expr
        else {
            return Vec::new();
        };
        let mut scope = Scope {
            counted: Vec::new(),
            terms,
        };
        let start = worked(from, Point::ORIGIN, angle, &mut scope);
        let times = worked(to, Point::ORIGIN, angle, &mut scope);
        let Some(count) = times
            .is_real()
            .then(|| eval::times_iterated(times.re))
            .flatten()
        else {
            return Vec::new();
        };
        if count > scope.terms {
            return Vec::new();
        }
        scope.counted.resize(*slot, Complex::NAN);
        scope.counted.push(start);
        let settling = count / 2;
        let mut points = Vec::new();
        let mut value = start;
        for step in 1..=count {
            crate::work::checkpoint();
            scope.counted[*slot] = value;
            value = worked(term, Point::ORIGIN, angle, &mut scope);
            if !(value.re.is_finite() && value.im.is_finite()) {
                break;
            }
            if step > settling {
                points.push(value);
            }
        }
        points
    })
}

/// How many steps of an iteration in the plane it takes the value to run
/// away, counted smoothly as the real one is.
fn escape(
    slot: usize,
    term: &Expr,
    (start, times): (Complex, f64),
    at: Point,
    angle: Angle,
    scope: &mut Scope,
) -> Complex {
    crate::work::grow(|| {
        let Some(count) = eval::times_iterated(times) else {
            return Complex::NAN;
        };
        if count > scope.terms {
            scope.terms = 0;
            return Complex::NAN;
        }
        scope.terms -= count;
        scope.counted.resize(slot, Complex::NAN);
        scope.counted.push(start);
        let mut value = start;
        let mut answer = Complex::NAN;
        for step in 0..=count {
            crate::work::checkpoint();
            let size = value.norm();
            if size > eval::ESCAPED {
                answer = Complex::real(eval::smooth_escape(step, size));
                break;
            }
            if step == count || value.is_nan() {
                break;
            }
            scope.counted[slot] = value;
            value = worked(term, at, angle, scope);
        }
        scope.counted.truncate(slot);
        answer
    })
}

/// One integral of a complex term along the real line: its real part and
/// its imaginary part, each worked out as a real integral is.
fn integral(
    slot: usize,
    term: &Expr,
    (from, to): (f64, f64),
    at: Point,
    angle: Angle,
    scope: &mut Scope,
) -> Complex {
    crate::work::grow(|| {
        if from.is_nan() || to.is_nan() {
            return Complex::NAN;
        }
        if from == to {
            return Complex::ZERO;
        }
        if from > to {
            return integral(slot, term, (to, from), at, angle, scope).negated();
        }
        let (low, high, place) = eval::placing(from, to);
        let points = scope.terms.min(eval::INTEGRAL_POINTS);
        if points < POINTS_PER_INTERVAL {
            scope.terms = 0;
            return Complex::NAN;
        }
        scope.counted.resize(slot, Complex::NAN);
        scope.counted.push(Complex::NAN);
        let value = integrate(
            &mut |s: f64| {
                if scope.terms == 0 {
                    return Complex::NAN;
                }
                scope.terms -= 1;
                let (u, stretch) = place(s, from, to);
                scope.counted[slot] = Complex::real(u);
                let value = worked(term, at, angle, scope);
                if value == Complex::ZERO {
                    Complex::ZERO
                } else {
                    value.scaled(stretch)
                }
            },
            low,
            high,
            points,
        )
        .unwrap_or(Complex::NAN);
        scope.counted.truncate(slot);
        value
    })
}

impl Integrand for Complex {
    fn components(self) -> [f64; 2] {
        [self.re, self.im]
    }

    fn from_components(parts: [f64; 2]) -> Self {
        Self::new(parts[0], parts[1])
    }
}

#[cfg(test)]
mod tests {
    use super::{complex_hypot, gamma, log_gamma_right_half, Complex};
    use crate::eval::Angle;
    use crate::expr::Function;
    use crate::test_support::{
        analyse, assert_rel_le, assert_rel_lt, c, eval_complex as value, eval_complex_in,
    };

    fn call(function: Function, values: &[Complex]) -> Complex {
        super::call(function, values, Angle::Radians, &mut 1000)
    }

    fn close(found: Complex, re: f64, im: f64) -> bool {
        (found.re - re).abs() < 1e-12 * re.abs().max(1.0)
            && (found.im - im).abs() < 1e-12 * im.abs().max(1.0)
    }

    #[track_caller]
    fn component(found: f64, expected: f64) {
        assert_rel_le(found, expected, 1e-14);
    }

    #[track_caller]
    fn assert_components(found: Complex, re: f64, im: f64) {
        component(found.re, re);
        component(found.im, im);
    }

    #[track_caller]
    fn assert_bits(found: Complex, expected: Complex) {
        // IEEE 754 and Rust leave NaN sign/payload bits unspecified across
        // constant folding vs hardware arithmetic; require NaN-ness to agree
        // and compare exact bit patterns for every non-NaN value.
        if !(found.re.is_nan() && expected.re.is_nan()) {
            assert_eq!(found.re.to_bits(), expected.re.to_bits());
        }
        if !(found.im.is_nan() && expected.im.is_nan()) {
            assert_eq!(found.im.to_bits(), expected.im.to_bits());
        }
    }

    #[test]
    fn finite_conjugates_are_real_before_real_only_calls_and_branch_cuts() {
        for (re, im) in [(0.1, 0.2), (0.3, 0.7), (-0.3, 0.7), (1e150, 1e-150)] {
            let (a, b) = (c(re, im), c(re, -im));
            for product in [a.times(b), b.times(a)] {
                assert_eq!(product.im.to_bits(), 0.0f64.to_bits());
                assert!(product.re > 0.0);
                let root = product.negated().sqrt();
                assert_eq!(root.re, 0.0);
                component(root.im, product.re.sqrt());
            }
        }
        assert_eq!(value("max((0.1+0.2i)*conj(0.1+0.2i),1)"), Complex::ONE);
        assert_eq!(
            value("min((0.1+0.2i)*conj(0.1+0.2i),1)"),
            value("0.1^2+0.2^2")
        );
        for input in [
            "sqrt(-((0.3+0.7i)*(0.3-0.7i)))",
            "sqrt(-((0.3-0.7i)*(0.3+0.7i)))",
        ] {
            let root = value(input);
            assert_eq!(root.re, 0.0);
            component(root.im, 0.58f64.sqrt());
        }
        let a = c(0.3, 0.7);
        let nearby = c(0.3, f64::from_bits((-0.7f64).to_bits() + 1));
        assert_ne!(a.times(nearby).im, 0.0, "no approximate conjugate snapping");
        for a in [c(0.0, 0.7), c(f64::from_bits(1), 0.7), c(f64::MAX, 1.0)] {
            let product = a.times(c(a.re, -a.im));
            assert_eq!(product.im.to_bits(), 0.0f64.to_bits());
            assert!(!product.re.is_nan());
        }
        assert!(c(f64::INFINITY, 1.0).times(c(f64::INFINITY, -1.0)).is_nan());
    }

    #[test]
    fn finite_trigonometric_axes_keep_exact_zero_components_on_overflow() {
        for size in [-1000.0, 1000.0] {
            let z = c(0.0, size);
            assert_eq!(z.sin().re.to_bits(), 0.0f64.to_bits());
            assert!(z.sin().im.is_infinite());
            assert_eq!(z.cos().im.to_bits(), 0.0f64.to_bits());
            assert!(z.cos().re.is_infinite());
            let z = Complex::real(size);
            assert_eq!(z.sinh().im.to_bits(), 0.0f64.to_bits());
            assert!(z.sinh().re.is_infinite());
            assert_eq!(z.cosh().im.to_bits(), 0.0f64.to_bits());
            assert!(z.cosh().re.is_infinite());
        }
        for input in [
            "re(sin(1000i))",
            "im(cos(1000i))",
            "im(sinh(1000+i*0))",
            "im(cosh(1000+i*0))",
        ] {
            assert_eq!(value(input), Complex::ZERO, "{input}");
        }
        assert!(c(0.0, f64::INFINITY).sin().is_nan());
        assert!(c(f64::NAN, 0.0).cosh().is_nan());
    }

    #[test]
    fn inverse_tangent_rescues_only_erased_imaginary_components() {
        let legacy = |z: Complex| {
            let iz = Complex::I.times(z);
            Complex::ONE
                .minus(iz)
                .ln()
                .minus(Complex::ONE.plus(iz).ln())
                .times(c(0.0, 0.5))
        };
        // For large x, Im atan(x+iy)=y/x²*(1+O((1+y²)/x²)).
        // These bounds are independent of the difference-of-log kernel.
        for (x, y, expected) in [
            (1e8, 1.0, 1e-16),
            (2.0f64.powi(60), 1.0, 2.0f64.powi(-120)),
            (1e8, 1e-200, 1e-216),
        ] {
            for sign in [-1.0, 1.0] {
                let z = c(x, sign * y);
                let found = z.atan();
                assert_eq!(found.re.to_bits(), legacy(z).re.to_bits());
                component(found.im, sign * expected);
            }
        }
        component(value("im(atan(1e8+i))*1e16").re, 1.0);
        assert_eq!(c(0.0, -2.0).atan().re, -std::f64::consts::FRAC_PI_2);
        for z in [
            Complex::I,
            Complex::I.negated(),
            c(f64::INFINITY, 1.0),
            c(f64::NAN, 1.0),
        ] {
            assert_bits(z.atan(), legacy(z));
        }
    }

    #[test]
    fn inverse_sine_scales_before_squaring_and_carries_the_original_root_side() {
        // asin(z) differs from its large-z logarithmic asymptote by O(1/|z|²).
        // Every input here makes that error far below binary64 resolution.
        for (x, y, re, im) in [
            (1.0, 1e308, 1e-308, 709.889_355_822_726),
            (1e308, 1.0, std::f64::consts::FRAC_PI_2, 709.889_355_822_726),
            (
                1e308,
                1e-308,
                std::f64::consts::FRAC_PI_2,
                709.889_355_822_726,
            ),
            (
                1e308,
                1e308,
                std::f64::consts::FRAC_PI_4,
                710.235_929_413_006,
            ),
        ] {
            for xs in [-1.0, 1.0] {
                for ys in [-1.0, 1.0] {
                    assert_components(c(xs * x, ys * y).asin(), xs * re, ys * im);
                }
            }
        }
        component(value("re(asin(1+1e308i))*1e308").re, 1.0);
        component(value("im(acos(-1e308+1e-308i))").re, -709.889_355_822_726);
        let degrees = eval_complex_in("asin(1+1e308i)", Angle::Degrees, 1000);
        let to_deg = 180.0 / std::f64::consts::PI;
        assert_components(degrees, 1e-308 * to_deg, 709.889_355_822_726 * to_deg);
        // Independent ellipse identity: alpha=(|z+1|+|z-1|)/2,
        // Re asin(z)=asin(x/alpha), |Im asin(z)|=acosh(alpha).
        for scale in [2.0_f64.next_down(), 2.0, 2.0_f64.next_up()] {
            for (x, y) in [(scale, 0.3), (0.3, scale)] {
                for xs in [-1.0, 1.0] {
                    for ys in [-1.0, 1.0] {
                        let (x, y) = (xs * x, ys * y);
                        let alpha = ((x + 1.0).hypot(y) + (x - 1.0).hypot(y)) / 2.0;
                        assert_components(
                            c(x, y).asin(),
                            (x / alpha).asin(),
                            alpha.acosh().copysign(y),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn gamma_combines_lanczos_growth_and_decay_before_exponentiating() {
        // Γ(n)=(n-1)!, independently accumulated where it is representable.
        let mut factorial = 1.0;
        for n in 2..=171 {
            factorial *= f64::from(n - 1);
            if n >= 145 {
                let found = gamma(Complex::real(f64::from(n)));
                assert!(found.is_real());
                assert_rel_lt(found.re, factorial, 4e-13);
            }
        }
        // Log recurrence remains valid when materializing gamma would overflow.
        for z in [c(180.0, 2.0), c(0.5, 1000.0)] {
            let a = log_gamma_right_half(z.plus(Complex::ONE));
            let b = log_gamma_right_half(z).plus(z.ln());
            assert!(a.minus(b).norm() < 2e-11, "{a:?} {b:?}");
            let ordinary = log_gamma_right_half(z);
            assert_eq!(
                log_gamma_right_half(c(z.re, -z.im)),
                c(ordinary.re, -ordinary.im)
            );
        }
        // Reference values from 85-digit Stirling series with 12 exact Bernoulli terms (DLMF
        // 5.11.E1), no Lanczos; log remainder < 8.8e-52, so binary64 Lanczos/log rounding
        // dominates.
        for (input, expected) in [
            (
                "gamma(150+i)",
                c(1.103_405_681_334_664_5e260, -3.632_309_144_572_576e260),
            ),
            (
                "gamma(170+i)",
                c(1.737_460_883_562_632_6e304, -3.885_738_931_595_237e304),
            ),
            (
                "(169+i)!",
                c(1.737_460_883_562_632_6e304, -3.885_738_931_595_237e304),
            ),
        ] {
            let found = value(input);
            assert_rel_lt(found.re, expected.re, 4e-13);
            assert_rel_lt(found.im, expected.im, 4e-13);
        }
    }

    #[test]
    fn complex_hypot_keeps_principal_identity_and_extreme_cancellation() {
        for z in [c(1e200, 1.0), c(-1e200, 1.0), c(0.0, -1e200)] {
            let expected = if z.re < 0.0 || (z.re == 0.0 && z.im < 0.0) {
                z.negated()
            } else {
                z
            };
            assert_eq!(complex_hypot(z, Complex::ZERO), expected);
            assert_eq!(complex_hypot(Complex::ZERO, z), expected);
        }
        let (h, t) = (2.0f64.powi(1000), 2.0f64.powi(-1000));
        let (a, b) = (c(h, t), c(t, h));
        for (a, b) in [(a, b), (b, a), (a.negated(), b)] {
            assert_components(complex_hypot(a, b), 2.0f64.sqrt(), 2.0f64.sqrt());
        }
        assert_eq!(complex_hypot(a, c(-t, h)), Complex::ZERO);
        assert_eq!(value("hypot(1e200+i,0)"), c(1e200, 1.0));
        assert_eq!(value("hypot(3,4)"), Complex::real(5.0));
    }

    #[test]
    fn complex_sums_compensate_each_coordinate_and_keep_products_and_budgets() {
        for (input, expected) in [
            ("sum(1e16*(2-n)+(1-(n-2)^2),n,1,3)+i*0", Complex::ONE),
            (
                "sum((1e16+i*2e16)*(2-n)+(1+3i)*(1-(n-2)^2),n,1,3)",
                c(1.0, 3.0),
            ),
            (
                "sum(sum((2e16+i*1e16)*(2-n)+(3+i)*(1-(n-2)^2),n,1,3),m,1,2)",
                c(6.0, 2.0),
            ),
            (
                "sum(-(1e16+i*2e16)*(2-n)-(1+3i)*(1-(n-2)^2),n,1,3)",
                c(-1.0, -3.0),
            ),
        ] {
            assert_eq!(value(input), expected, "{input}");
        }
        assert_eq!(value("product(1+i,n,1,4)"), Complex::real(-4.0));
        assert_eq!(
            eval_complex_in("sum(i,n,1,3)", Angle::Radians, 3),
            c(0.0, 3.0)
        );
        assert!(eval_complex_in("sum(i,n,1,3)", Angle::Radians, 2).is_nan());
        assert_eq!(value("sum(i,n,3,1)"), Complex::ZERO);
        assert!(value("sum(i/(n-2),n,1,3)").is_nan());
        let overflowing = value("sum(1e308+i,n,1,2)");
        assert_eq!((overflowing.re, overflowing.im), (f64::INFINITY, 2.0));
    }

    #[test]
    fn generated_midpoint_keeps_both_finite_components_and_exceptional_means() {
        let midpoint = |a, b| call(Function::Midpoint, &[a, b]);
        assert_eq!(
            midpoint(c(1e308, 1e308), c(1e308, -1e308)),
            Complex::real(1e308)
        );
        let sub = c(f64::from_bits(1), 1.0);
        assert_eq!(midpoint(sub, sub), sub);
        // All-real generated calls keep the real evaluator's dispatch.
        assert_eq!(
            midpoint(Complex::real(1e308), Complex::real(1e308)),
            Complex::real(1e308)
        );
        let mixed = midpoint(c(f64::INFINITY, 1.0), c(2.0, 3.0));
        assert_eq!((mixed.re, mixed.im), (f64::INFINITY, 2.0));
        assert!(midpoint(c(f64::INFINITY, 1.0), c(f64::NEG_INFINITY, 3.0)).is_nan());
    }

    #[test]
    fn generated_quotient_components_delegate_real_inputs_and_reject_complex_inputs() {
        let values = [Complex::real(1e308); 4];
        for (function, expected) in [
            (Function::QuotientReal, Complex::ONE),
            (Function::QuotientImag, Complex::ZERO),
        ] {
            assert_eq!(call(function, &values), expected);
            let mut nonreal = values;
            nonreal[2] = c(1e308, 1.0);
            assert!(call(function, &nonreal).is_nan());
        }
    }

    #[test]
    fn generated_hypot_slope_retains_normalized_complex_range_and_principal_branch() {
        let slope = |values: &[Complex]| call(Function::HypotSlope, values);
        let z = c(f64::MAX, f64::MAX);
        assert_components(
            slope(&[z, z, c(1.0, 1.0), c(1.0, 1.0)]),
            std::f64::consts::SQRT_2,
            std::f64::consts::SQRT_2,
        );
        for (z, expected) in [(c(3.0, 4.0), c(1.0, 2.0)), (c(-3.0, 4.0), c(-1.0, -2.0))] {
            assert_components(
                slope(&[z, Complex::ZERO, c(1.0, 2.0), Complex::ZERO]),
                expected.re,
                expected.im,
            );
        }
        assert!(slope(&[Complex::I, Complex::ONE, Complex::ONE, Complex::ONE]).is_nan());
        // The real kernel remains shared with a larger complex expression.
        let found = slope(&[
            Complex::real(1e308),
            Complex::real(1e308),
            Complex::ONE,
            Complex::ONE,
        ]);
        component(found.re, std::f64::consts::SQRT_2);
        assert!(found.is_real());
        assert!(slope(&[
            c(f64::INFINITY, 1.0),
            Complex::ONE,
            Complex::ONE,
            Complex::I
        ])
        .is_nan());
    }

    #[test]
    fn exact_exponentials_keep_explicit_coordinates_in_both_angle_modes() {
        for angle in [Angle::Radians, Angle::Degrees] {
            for (input, expected) in [
                ("e^(i*pi)", Complex::real(-1.0)),
                ("exp(-i*pi)", Complex::real(-1.0)),
                ("exp(i*pi/2)", Complex::I),
                ("e^(3*i*pi/2)", c(0.0, -1.0)),
                ("e^(i*pi)+1e-15*i", c(-1.0, 1e-15)),
                ("exp(i*pi)-1e-15*i", c(-1.0, -1e-15)),
                ("exp(i*pi/2)+1e-15", c(1e-15, 1.0)),
                ("exp(-i*pi/2)-1e-15", c(-1e-15, -1.0)),
            ] {
                assert_bits(eval_complex_in(input, angle, 1000), expected);
            }
        }
        for phase in [
            f64::from_bits(std::f64::consts::PI.to_bits() - 1),
            f64::from_bits(std::f64::consts::PI.to_bits() + 1),
        ] {
            for input in [format!("e^(i*{phase})"), format!("exp(i*{phase})")] {
                let found = value(&input);
                assert!(found.re.is_finite() && found.im.is_finite(), "{input}");
                assert_ne!(found.im, 0.0, "{input} is not an exact identity");
            }
        }
    }

    #[test]
    fn square_roots_keep_small_components_and_finite_large_components() {
        for sign in [-1.0, 1.0] {
            assert_components(c(1e16, sign).sqrt(), 1e8, sign * 5e-9);
            assert_components(c(-1e16, sign).sqrt(), 5e-9, sign * 1e8);
            assert_components(c(1e308, sign).sqrt(), 1e154, sign * 5e-155);
        }
        component(value("im(sqrt(1e16+i))").re, 5e-9);
        component(value("re(sqrt(-1e16+i))").re, 5e-9);
        component(value("re(sqrt(1e308+i))").re, 1e154);
        assert_eq!(Complex::ZERO.sqrt(), Complex::ZERO);
        assert_eq!(Complex::real(-4.0).sqrt(), c(0.0, 2.0));
        for scale in [f64::MAX, f64::from_bits(1)] {
            let root = c(scale, scale).sqrt();
            component(root.re / scale.sqrt(), 1.098_684_113_467_81);
            component(root.im / scale.sqrt(), 0.455_089_860_562_227_33);
        }
        assert!(c(f64::NAN, 1.0).sqrt().is_nan());
    }

    #[test]
    fn exponential_components_can_fit_when_the_radius_overflows() {
        let reference = 1.579_672_848_288_201e308;
        for phase in [std::f64::consts::FRAC_PI_4, -std::f64::consts::FRAC_PI_4] {
            let found = c(710.0, phase).exp();
            assert_rel_lt(found.re, reference, 1e-12);
            assert_rel_lt(found.im, reference.copysign(phase), 1e-12);
        }
        for input in ["re(exp(710+pi*i/4))", "im(exp(710+pi*i/4))"] {
            assert_rel_lt(value(input).re, reference, 1e-12);
        }
        let mixed = c(710.0, 0.1).exp();
        assert!(mixed.re.is_infinite() && mixed.im.is_finite());
        assert!(Complex::real(710.0).exp().re.is_infinite());
        assert!(close(
            c(1.0, 1.0).exp(),
            1.468_693_939_915_885_1,
            2.287_355_287_178_842_3
        ));
        assert_eq!(c(-1000.0, 1.0).exp(), Complex::ZERO);
        assert!(c(f64::NAN, 1.0).exp().is_nan());
        assert!(c(1.0, f64::INFINITY).exp().is_nan());
    }

    #[test]
    fn inverse_sine_uses_addition_in_the_stable_half_plane() {
        for (input, expected) in [
            (c(0.0, 1e8), c(0.0, 19.113_827_924_512_31)),
            (c(0.0, 1e308), c(0.0, 709.889_355_822_726)),
            (c(0.0, 1e-300), c(0.0, 1e-300)),
            (
                c(2.0, 1e8),
                c(1.999_999_999_999_999_7e-8, 19.113_827_924_512_31),
            ),
            (
                c(0.3, 0.7),
                c(0.245_732_006_101_079_7, 0.670_336_742_987_789_7),
            ),
            (
                c(1.5, 1e-12),
                c(1.570_796_326_794_002_2, 0.962_423_650_119_206_9),
            ),
        ] {
            for sign in [-1.0, 1.0] {
                let found = c(input.re, sign * input.im).asin();
                let scale = expected.norm().max(f64::MIN_POSITIVE);
                assert!((found.re - expected.re).abs() <= 1e-14 * scale, "{found:?}");
                assert!(
                    (found.im - sign * expected.im).abs() <= 1e-14 * scale,
                    "{found:?}"
                );
                if input.re == 0.0 {
                    assert_eq!(found.re, 0.0);
                }
            }
        }
        component(value("asin(100000000*i)").im, 19.113_827_924_512_31);
        assert!(close(
            value("acos(100000000*i)"),
            std::f64::consts::FRAC_PI_2,
            -19.113_827_924_512_31
        ));
        assert!(close(
            Complex::real(2.0).asin(),
            std::f64::consts::FRAC_PI_2,
            -1.316_957_896_924_816_6
        ));
        let degrees = eval_complex_in("asin(100000000*i)", Angle::Degrees, 1000);
        component(
            degrees.im,
            19.113_827_924_512_31 * 180.0 / std::f64::consts::PI,
        );
    }

    #[test]
    fn logarithms_do_not_need_a_representable_magnitude() {
        for (re, im, expected) in [
            (1.3e308, 1.3e308, 709.805_146_496_913_5),
            (f64::MAX, f64::MAX, 710.129_286_483_663_9),
        ] {
            for (rs, is) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
                let z = c(rs * re, is * im);
                component(z.ln().re, expected);
                assert_eq!(z.ln().im, z.arg());
            }
        }
        component(value("re(ln(1.3e308+1.3e308*i))").re, 709.805_146_496_913_5);
        component(
            value("re(log(1.3e308+1.3e308*i))").re,
            709.805_146_496_913_5 * std::f64::consts::LOG10_E,
        );
        component(
            value("re(log2(1.3e308+1.3e308*i))").re,
            709.805_146_496_913_5 * std::f64::consts::LOG2_E,
        );
        assert_eq!(Complex::ONE.ln(), Complex::ZERO);
        assert_eq!(Complex::ZERO.ln().re, f64::NEG_INFINITY);
        assert!(close(Complex::real(-1.0).ln(), 0.0, std::f64::consts::PI));
        assert!(close(
            c(3.0, 4.0).ln(),
            5.0_f64.ln(),
            0.927_295_218_001_612_2
        ));
        assert_eq!(
            c(f64::from_bits(1), f64::from_bits(1)).ln().re,
            f64::from_bits(1).ln()
        );
        assert!(c(f64::INFINITY, 1.0).ln().re.is_infinite());
        assert!(c(f64::NAN, 1.0).ln().is_nan());
    }

    #[test]
    fn tangents_keep_bounded_answers_and_exponentially_small_components() {
        for (input, expected) in [
            ("tan(1000*i)", Complex::I),
            ("tan(-1000*i)", Complex::I.negated()),
            ("tan(1+1000*i)", Complex::I),
            ("tanh(1000+i)", Complex::ONE),
            ("tanh(-1000+i)", Complex::ONE.negated()),
        ] {
            assert_eq!(value(input), expected, "{input}");
        }
        component(value("tan(1+30i)").re, 1.592_454_540_898_266_4e-26);
        let tangent = c(0.3, 0.7).tan();
        assert_components(tangent, 0.189_717_091_519_086_92, 0.639_835_930_263_180_1);
        assert_eq!(c(0.3, -0.7).tan(), c(tangent.re, -tangent.im));
        let tiny = c(std::f64::consts::FRAC_PI_4, 372.7).tan();
        assert!(tiny.re > 0.0 && tiny.re <= 1e-323);
        assert_eq!(tiny.im, 1.0);
        let rotated = c(-0.7, 0.3).tan();
        assert_eq!(c(0.3, 0.7).tanh(), c(rotated.im, -rotated.re));
        for function in [Function::Tan, Function::Tanh] {
            assert_eq!(
                call(function, &[Complex::real(0.3)]),
                Complex::real(crate::eval::call(
                    function,
                    &[0.3],
                    Angle::Radians,
                    &mut 1000
                ))
            );
        }
        assert_eq!(
            eval_complex_in("tan(30+40i)", Angle::Degrees, 1000),
            c(30.0, 40.0).scaled(std::f64::consts::PI / 180.0).tan()
        );
    }

    #[test]
    fn the_arithmetic_of_the_plane_is_the_arithmetic_of_its_numbers() {
        for (input, expected) in [
            ("i^2", -1.0),
            ("(1 + i)^8", 16.0),
            ("(3 + 4i)(3 - 4i)", 25.0),
            ("abs(3 + 4i)", 5.0),
        ] {
            assert_eq!(value(input), Complex::real(expected), "{input}");
        }
        for (input, re, im) in [
            ("1 / (1 + i)", 0.5, -0.5),
            ("e^(i pi)", -1.0, 0.0),
            ("sqrt(-4) + 0i", 0.0, 2.0),
            ("i^i", (-std::f64::consts::FRAC_PI_2).exp(), 0.0),
            ("ln(-1)", 0.0, std::f64::consts::PI),
        ] {
            assert!(close(value(input), re, im), "{input}");
        }
    }

    #[test]
    fn negative_whole_powers_invert_before_the_positive_power_overflows() {
        let found = c(1e155, 1e155).power(Complex::real(-2.0));
        assert!(found.re.is_finite() && found.im < 0.0);
        assert_rel_lt(found.im, -5e-311, 1e-9);
        assert!(found.re.abs() <= 5e-320);
        let parsed = value("im((1e155+1e155i)^-2)");
        assert_rel_lt(parsed.re, -5e-311, 1e-9);
        assert_eq!(parsed, value("im((1/(1e155+1e155i))^2)"));
        assert!(matches!(
            analyse("im((1e155+1e155i)^-2)").outcome,
            crate::analysis::Outcome::Value(v) if v < 0.0 && (v / -5e-311 - 1.0).abs() < 1e-9
        ));
        let base = c(1.0, 1.0);
        for (exponent, expected) in [
            (0.0, Complex::ONE),
            (-1.0, c(0.5, -0.5)),
            (-2.0, c(0.0, -0.5)),
            (-3.0, c(-0.25, -0.25)),
            (8.0, Complex::real(16.0)),
        ] {
            assert_eq!(base.power(Complex::real(exponent)), expected);
        }
        assert_eq!(
            Complex::ZERO.power(Complex::real(-2.0)),
            Complex::ONE.divided_by(Complex::ZERO)
        );
        assert!(Complex::NAN.power(Complex::real(-2.0)).is_nan());
        for exponent in [-1024.0, -1025.0, 1024.0, 1025.0] {
            let angle = exponent * std::f64::consts::FRAC_PI_2;
            assert!(close(
                Complex::I.power(Complex::real(exponent)),
                angle.cos(),
                angle.sin()
            ));
        }
    }

    #[test]
    fn smith_division_rescues_finite_overflow_without_erasing_subnormals() {
        assert_eq!(value("(1e308+1e308i)/(1e308+1e308i)"), Complex::ONE);
        for (numerator, divisor, expected) in [
            (c(1e308, 5e307), c(1e308, 1e308), c(0.75, -0.25)),
            (c(5e307, 1e308), c(1e308, 1e308), c(0.75, 0.25)),
            (c(1.6e308, 1.6e308), c(4e307, 4e307), Complex::real(4.0)),
            (c(1.6e308, -1.6e308), c(4e307, 4e307), c(0.0, -4.0)),
        ] {
            assert_eq!(numerator.divided_by(divisor), expected);
        }
        let sub = c(1e308, f64::from_bits(1));
        assert_eq!(sub.divided_by(Complex::ONE), sub);
        assert!(c(1e308, 1e308).divided_by(c(0.1, 0.1)).re.is_infinite());
        assert!(Complex::I.divided_by(Complex::ZERO).is_nan());
        assert!(c(f64::INFINITY, 1.0)
            .divided_by(Complex::I)
            .im
            .is_infinite());
    }

    #[test]
    fn a_real_value_is_answered_as_the_real_numbers_answer_it() {
        assert_eq!(value("5!"), Complex::real(120.0));
        assert!(close(value("(-8)^(1/3)"), -2.0, 0.0), "the real cube root");
        assert!(close(value("cbrt(-8)"), -2.0, 0.0));
        assert!(value("max(1, i)").is_nan(), "the plane has no larger");
        assert_eq!(value("max(1, 2)"), Complex::real(2.0));
    }

    #[test]
    fn every_function_agrees_with_its_definition_off_the_real_line() {
        let z = c(0.3, -0.7);
        for (input, expected) in [
            ("sin(0.3 - 0.7i)^2 + cos(0.3 - 0.7i)^2", Complex::ONE),
            ("cosh(0.3 - 0.7i)^2 - sinh(0.3 - 0.7i)^2", Complex::ONE),
            ("asin(sin(0.3 - 0.7i))", z),
            ("atan(tan(0.3 - 0.7i))", z),
            ("ln(exp(0.3 - 0.7i))", z),
            ("sqrt(0.3 - 0.7i)^2", z),
        ] {
            assert!(close(value(input), expected.re, expected.im), "{input}");
        }
        let shifted = gamma(z.plus(Complex::ONE)).minus(z.times(gamma(z)));
        assert!(shifted.norm() < 1e-12, "{shifted:?}");
        assert!(close(
            gamma(Complex::real(0.5)),
            std::f64::consts::PI.sqrt(),
            0.0
        ));
    }

    #[test]
    fn a_series_and_an_integral_of_complex_terms_count_along_the_real_line() {
        assert!(value("sum(e^(2 pi i k/5), k, 0, 4)").norm() < 1e-15);
        // Once round the unit circle, where z = e^(iu) and dz = i e^(iu) du:
        // the integral of z is nothing, and of 1/z it is 2πi.
        assert!(value("int(e^(i u), u, 0, 2pi)").norm() < 1e-12);
        let residue = value("int(i e^(i u) / e^(i u), u, 0, 2pi)");
        assert!(close(residue, 0.0, std::f64::consts::TAU), "{residue:?}");
    }
}

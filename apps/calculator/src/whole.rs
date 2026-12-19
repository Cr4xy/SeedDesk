//! Whole-number arithmetic up to u64 in f64: deterministic 12-witness Miller-Rabin is exact below
//! 2^64.
//! Prime counting shares a cached sieve across calls before falling back to O(n^(3/4))
//! term-budgeted counting.

use std::cell::RefCell;

const LARGEST: f64 = 18_446_744_073_709_551_616.0;

fn whole(value: f64) -> Option<u64> {
    // In range and without a fraction, which is what makes the cast exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    ((0.0..LARGEST).contains(&value) && value.fract() == 0.0).then_some(value as u64)
}

pub fn is_prime(n: u64) -> bool {
    const WITNESSES: [u64; 12] = [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37];
    if n < 2 {
        return false;
    }
    for witness in WITNESSES {
        crate::work::checkpoint();
        if n % witness == 0 {
            return n == witness;
        }
    }
    // n − 1 = d · 2^s with d odd.
    let shift = (n - 1).trailing_zeros();
    let odd = (n - 1) >> shift;
    'witnesses: for witness in WITNESSES {
        let mut value = power_mod(witness, odd, n);
        if value == 1 || value == n - 1 {
            continue;
        }
        for _ in 1..shift {
            crate::work::checkpoint();
            value = multiply_mod(value, value, n);
            if value == n - 1 {
                continue 'witnesses;
            }
        }
        return false;
    }
    true
}

fn multiply_mod(left: u64, right: u64, modulus: u64) -> u64 {
    // The product of two numbers below 2⁶⁴ fits in 128 bits, and the
    // remainder below the modulus fits back in 64.
    #[allow(clippy::cast_possible_truncation)]
    let remainder = (u128::from(left) * u128::from(right) % u128::from(modulus)) as u64;
    remainder
}

fn power_mod(mut base: u64, mut exponent: u64, modulus: u64) -> u64 {
    let mut result = 1 % modulus;
    base %= modulus;
    while exponent > 0 {
        crate::work::checkpoint();
        if exponent & 1 == 1 {
            result = multiply_mod(result, base, modulus);
        }
        base = multiply_mod(base, base, modulus);
        exponent >>= 1;
    }
    result
}

/// Max sieve limit (2^27, ~134M): ~12 MB and ~1/12 s to build once, amortizing across plot columns.
const SIEVED: u64 = 1 << 27;

/// The least the sieve is first made, which is no wait at all.
const FIRST_SIEVE: u64 = 1 << 16;

/// Cost weight: 128 array-subtraction steps in counted equal one expression-tree term evaluation.
const STEPS_PER_TERM: f64 = 128.0;

/// The primes up to some power of two, one bit for each odd number.
struct Sieve {
    limit: u64,
    /// Bit `k` stands for the odd number `2k + 1`, and is set when it is
    /// prime.
    odd: Vec<u64>,
    /// How many primes come before each word of `odd`, the prime 2 among
    /// them.
    before: Vec<u32>,
}

impl Sieve {
    fn up_to(limit: u64) -> Self {
        let odds = usize::try_from(limit.div_ceil(2)).unwrap_or(usize::MAX);
        let mut odd = vec![u64::MAX; odds.div_ceil(64)];
        // One is not prime, and the bits past the limit stand for nothing.
        odd[0] &= !1;
        let unused = odd.len() * 64 - odds;
        if unused > 0 {
            if let Some(last) = odd.last_mut() {
                *last &= u64::MAX >> unused;
            }
        }
        let mut prime = 3;
        while prime * prime < odds * 2 {
            crate::work::checkpoint();
            if odd[prime / 2 / 64] >> (prime / 2 % 64) & 1 == 1 {
                // Every odd multiple from the square on, two primes apart.
                let mut multiple = prime * prime / 2;
                while multiple < odds {
                    crate::work::checkpoint();
                    odd[multiple / 64] &= !(1 << (multiple % 64));
                    multiple += prime;
                }
            }
            prime += 2;
        }
        let mut before = Vec::with_capacity(odd.len());
        let mut primes = 1;
        for word in &odd {
            crate::work::checkpoint();
            before.push(primes);
            primes += word.count_ones();
        }
        Self { limit, odd, before }
    }

    fn count(&self, n: u64) -> u64 {
        if n < 2 {
            return 0;
        }
        // The largest odd number up to `n` is `2k + 1`.
        let Ok(k) = usize::try_from((n - 1) / 2) else {
            return 0;
        };
        let below = u64::MAX >> (63 - k % 64);
        u64::from(self.before[k / 64]) + u64::from((self.odd[k / 64] & below).count_ones())
    }
}

const REMEMBERED: usize = 8;

thread_local! {
    static SIEVE: RefCell<Option<Sieve>> = const { RefCell::new(None) };
    /// Cache of non-sieved primepi results so re-evaluating on every keystroke does not recompute
    /// e.g. primepi(10^12).
    static COUNTED: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

/// Budget is deducted even on cache hits so evaluation never depends on history.
pub fn prime_count(n: u64, terms: &mut u64) -> Option<u64> {
    if n <= SIEVED {
        return Some(SIEVE.with_borrow_mut(|kept| {
            let sieve = match kept {
                Some(sieve) if sieve.limit >= n => sieve,
                _ => kept.insert(Sieve::up_to(n.next_power_of_two().max(FIRST_SIEVE))),
            };
            sieve.count(n)
        }));
    }
    // Rounded up and well inside a `u64`, since `n` is.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let cost = ((n as f64).powf(0.75) / STEPS_PER_TERM).ceil() as u64;
    if cost > *terms {
        *terms = 0;
        return None;
    }
    *terms -= cost;
    Some(COUNTED.with_borrow_mut(|remembered| {
        if let Some(&(_, count)) = remembered.iter().find(|(up_to, _)| *up_to == n) {
            return count;
        }
        let count = counted(n);
        if remembered.len() == REMEMBERED {
            remembered.remove(0);
        }
        remembered.push((n, count));
        count
    }))
}

/// The largest number whose primes `terms` terms' worth of time are enough
/// to count.
pub fn largest_counted(terms: u64) -> f64 {
    (terms as f64 * STEPS_PER_TERM)
        .powf(4.0 / 3.0)
        .floor()
        .max(SIEVED as f64)
}

/// Counts primes up to n without enumerating them via Lucy Hedgehog's DP over v <= sqrt(n) and n /
/// i, subtracting multiples of each prime p <= sqrt(n).
fn counted(n: u64) -> u64 {
    if n < 2 {
        return 0;
    }
    let root = n.isqrt();
    let Ok(size) = usize::try_from(root) else {
        return 0;
    };
    // `small[v]` for every `v` up to the root, `large[i]` for `n / i`.
    let mut small: Vec<u64> = (0..=root).map(|v| v.saturating_sub(1)).collect();
    let mut large: Vec<u64> = (0..=root)
        .map(|i| n.checked_div(i).map_or(0, |v| v - 1))
        .collect();
    for p in 2..=size {
        crate::work::checkpoint();
        let primes_below = small[p - 1];
        if small[p] == primes_below {
            continue;
        }
        let prime = p as u64;
        let square = prime * prime;
        let last = usize::try_from(root.min(n / square)).unwrap_or(size);
        for i in 1..=last {
            crate::work::checkpoint();
            let multiple = i * p;
            let left = if multiple <= size {
                large[multiple]
            } else {
                // Below the root, so its index fits as the root's does.
                #[allow(clippy::cast_possible_truncation)]
                let index = (n / multiple as u64) as usize;
                small[index]
            };
            large[i] -= left - primes_below;
        }
        let square = usize::try_from(square).unwrap_or(usize::MAX);
        for v in (square..=size).rev() {
            crate::work::checkpoint();
            small[v] -= small[v / p] - primes_below;
        }
    }
    large[1]
}

/// Trial division cutoff before switching to Pollard's rho for larger prime factors.
const TRIAL_DIVISION: u64 = 1_000;

/// The primes a whole number is made of, smallest first, each as often as it
/// divides it: none for nought and one.
pub fn prime_factors(mut n: u64) -> Vec<u64> {
    let mut factors = Vec::new();
    if n < 2 {
        return factors;
    }
    let mut divisor = 2;
    while divisor <= TRIAL_DIVISION && divisor * divisor <= n {
        crate::work::checkpoint();
        while n % divisor == 0 {
            crate::work::checkpoint();
            factors.push(divisor);
            n /= divisor;
        }
        divisor += if divisor == 2 { 1 } else { 2 };
    }
    split(n, &mut factors);
    factors.sort_unstable();
    factors
}

/// Take a number with no factor up to [`TRIAL_DIVISION`] apart into its
/// primes.
fn split(n: u64, factors: &mut Vec<u64>) {
    if n == 1 {
        return;
    }
    if is_prime(n) {
        factors.push(n);
        return;
    }
    let divisor = rho(n);
    split(divisor, factors);
    split(n / divisor, factors);
}

/// Finds a nontrivial factor of composite n using Pollard's rho (v -> v^2 + c mod n cycle
/// detection).
fn rho(n: u64) -> u64 {
    for step in 1..n {
        crate::work::checkpoint();
        let next = |value: u64| {
            // Below `n` twice over, so back below it after one remainder.
            #[allow(clippy::cast_possible_truncation)]
            let next = ((u128::from(multiply_mod(value, value, n)) + u128::from(step))
                % u128::from(n)) as u64;
            next
        };
        let (mut slow, mut fast, mut divisor) = (2, 2, 1);
        while divisor == 1 {
            crate::work::checkpoint();
            slow = next(slow);
            fast = next(next(fast));
            // A divisor of `n`, which is a `u64`.
            #[allow(clippy::cast_possible_truncation)]
            let shared = gcd(u128::from(slow.abs_diff(fast)), u128::from(n)) as u64;
            divisor = shared;
        }
        if divisor != n {
            return divisor;
        }
    }
    n
}

/// The Möbius function: nought for a number a square divides, and otherwise
/// one or minus one as it is made of an even or an odd number of primes.
pub fn mobius(n: u64) -> i64 {
    let factors = prime_factors(n);
    if factors.windows(2).any(|pair| pair[0] == pair[1]) {
        return 0;
    }
    if factors.len() % 2 == 0 {
        1
    } else {
        -1
    }
}

pub fn mobius_value(value: f64) -> f64 {
    match whole(value) {
        Some(n) if n >= 1 => mobius(n) as f64,
        _ => f64::NAN,
    }
}

pub const fn gcd(mut left: u128, mut right: u128) -> u128 {
    while right != 0 {
        let next = left % right;
        left = right;
        right = next;
    }
    left
}

/// `isprime(n)`: one for a prime, nought for any other number — a fraction
/// included, because only a whole number can be prime.
pub fn is_prime_value(value: f64) -> f64 {
    if value.is_nan() {
        return f64::NAN;
    }
    if whole(value).is_some_and(is_prime) {
        1.0
    } else {
        0.0
    }
}

pub fn prime_count_value(value: f64, terms: &mut u64) -> f64 {
    if value.is_nan() {
        return f64::NAN;
    }
    if value < 2.0 {
        return 0.0;
    }
    whole(value.floor())
        .and_then(|n| prime_count(n, terms))
        .map_or(f64::NAN, |count| count as f64)
}

fn wholes(values: &[f64]) -> Option<Vec<u128>> {
    values
        .iter()
        .map(|value| whole(value.abs()).map(u128::from))
        .collect()
}

pub fn gcd_value(values: &[f64]) -> f64 {
    wholes(values).map_or(f64::NAN, |wholes| wholes.into_iter().fold(0, gcd) as f64)
}

pub fn lcm_value(values: &[f64]) -> f64 {
    let Some(mut wholes) = wholes(values) else {
        return f64::NAN;
    };
    // Validate every operand before zero can absorb the product.
    if wholes.contains(&0) {
        return 0.0;
    }
    let small = wholes.iter().try_fold(1_u128, |least, &value| {
        crate::work::checkpoint();
        (least / gcd(least, value)).checked_mul(value)
    });
    if let Some(least) = small {
        return least as f64;
    }

    // Keep each emitted factor and remove only its shared part from later
    // factors. For each prime, the emitted exponents then sum to the largest
    // exponent in any original operand: for example, 12, 18 becomes 12, 3.
    for index in 0..wholes.len() {
        let factor = wholes[index];
        for later in &mut wholes[index + 1..] {
            crate::work::checkpoint();
            *later /= gcd(factor, *later);
        }
    }
    let mut product = vec![1];
    for factor in wholes {
        crate::work::checkpoint();
        // Validation admitted only u64 operands, and cancellation shrinks them.
        #[allow(clippy::cast_possible_truncation)]
        let factor = factor as u64;
        multiply_limbs(&mut product, factor);
    }
    integer_to_f64(&product)
}

fn multiply_limbs(limbs: &mut Vec<u64>, factor: u64) {
    if factor == 1 {
        return;
    }
    let mut carry = 0_u128;
    for limb in limbs.iter_mut() {
        crate::work::checkpoint();
        // A word product plus a word carry still fits in two words.
        let product = u128::from(*limb) * u128::from(factor) + carry;
        #[allow(clippy::cast_possible_truncation)]
        let low = product as u64;
        *limb = low;
        carry = product >> 64;
    }
    if carry != 0 {
        // Shifting the two-word product leaves only its upper word.
        #[allow(clippy::cast_possible_truncation)]
        let carry = carry as u64;
        limbs.push(carry);
    }
}

/// Round an exact nonnegative little-endian integer once, to nearest even.
///
/// As in `Ratio::to_f64`, the leading 53 bits decide the significand, the next
/// bit is the guard, and any remaining nonzero bit makes the sticky bit.
fn integer_to_f64(limbs: &[u64]) -> f64 {
    let Some(last) = limbs.iter().rposition(|&limb| limb != 0) else {
        return 0.0;
    };
    let mut exponent = last * 64 + (63 - limbs[last].leading_zeros()) as usize;
    if exponent <= 52 {
        return limbs[0] as f64;
    }
    if exponent > 1023 {
        return f64::INFINITY;
    }
    let shift = exponent - 52;
    let word = shift / 64;
    let offset = shift % 64;
    let mut significand = limbs[word] >> offset;
    if offset != 0 && word < last {
        significand |= limbs[word + 1] << (64 - offset);
    }
    let guard_word = (shift - 1) / 64;
    let guard_offset = (shift - 1) % 64;
    let guard = limbs[guard_word] & (1 << guard_offset) != 0;
    let sticky = limbs[..guard_word].iter().any(|&limb| limb != 0)
        || limbs[guard_word] & ((1 << guard_offset) - 1) != 0;
    if guard && (sticky || significand & 1 != 0) {
        significand += 1;
        if significand == 1 << 53 {
            significand >>= 1;
            exponent += 1;
        }
    }
    if exponent > 1023 {
        return f64::INFINITY;
    }
    // Only a finite binary64 exponent reaches here.
    #[allow(clippy::cast_possible_truncation)]
    let biased_exponent = (exponent + 1023) as u64;
    f64::from_bits((biased_exponent << 52) | (significand & ((1 << 52) - 1)))
}

#[cfg(test)]
mod tests {
    use super::{
        counted, gcd, gcd_value, integer_to_f64, is_prime, is_prime_value, lcm_value, mobius,
        mobius_value, multiply_limbs, prime_count, prime_count_value, prime_factors, Sieve, SIEVED,
    };

    const COPRIME_LARGE: [f64; 3] = [
        4_503_599_627_370_496.0,
        4_503_599_627_370_495.0,
        4_503_599_627_370_497.0,
    ];

    fn pow2_bits(exp: u64) -> u64 {
        (exp + 1023) << 52
    }

    fn pow2(exp: u64) -> f64 {
        f64::from_bits(pow2_bits(exp))
    }

    #[test]
    fn a_prime_is_told_from_every_composite_below_two_to_the_sixty_four() {
        let small: Vec<u64> = (0..60).filter(|n| is_prime(*n)).collect();
        assert_eq!(
            small,
            [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59]
        );
        // Carmichael numbers fool a Fermat test with every base they share
        // no factor with; Miller–Rabin is not fooled.
        for carmichael in [561, 1105, 1729, 2465, 2821, 6601, 8911] {
            assert!(!is_prime(carmichael), "{carmichael}");
        }
        assert!(
            is_prime(2_305_843_009_213_693_951),
            "the Mersenne prime 2⁶¹ − 1"
        );
        assert!(!is_prime(2_305_843_009_213_693_953));
        assert!(
            is_prime(18_446_744_073_709_551_557),
            "the largest prime below 2⁶⁴"
        );
        assert!(
            !is_prime(3_825_123_056_546_413_051),
            "a strong pseudoprime to the first nine bases"
        );
    }

    #[test]
    fn only_a_whole_number_is_prime() {
        for (input, expected) in [(7.0, 1.0), (9.0, 0.0), (7.5, 0.0), (-7.0, 0.0)] {
            assert_eq!(is_prime_value(input), expected, "{input}");
        }
        assert!(is_prime_value(f64::NAN).is_nan());
    }

    #[test]
    fn whole_numbers_share_their_divisors() {
        assert_eq!(gcd(0, 0), 0);
        assert_eq!(gcd(12, 18), 6);
        assert_eq!(gcd_value(&[12.0, -18.0, 30.0]), 6.0);
        assert_eq!(gcd_value(&[0.0, 5.0]), 5.0);
        assert!(
            gcd_value(&[1.5, 3.0]).is_nan(),
            "a fraction has no divisors"
        );
        assert_eq!(lcm_value(&[4.0, 6.0, 10.0]), 60.0);
        assert_eq!(lcm_value(&[0.0, 6.0]), 0.0);
        assert!(lcm_value(&[2.0, 0.5]).is_nan());
    }

    #[test]
    fn lcm_validates_every_operand_before_zero_absorbs_the_product() {
        for position in 0..=COPRIME_LARGE.len() {
            let mut values = COPRIME_LARGE.to_vec();
            values.insert(position, 0.0);
            assert_eq!(lcm_value(&values), 0.0, "zero at {position}");
            for invalid in [
                0.5,
                f64::NAN,
                f64::INFINITY,
                -f64::INFINITY,
                super::LARGEST,
                -super::LARGEST,
            ] {
                for invalid_position in 0..=values.len() {
                    let mut invalid_values = values.clone();
                    invalid_values.insert(invalid_position, invalid);
                    assert!(lcm_value(&invalid_values).is_nan(), "{invalid_values:?}");
                }
            }
        }
        assert_eq!(lcm_value(&[-0.0, -6.0]), 0.0);
    }

    #[test]
    fn lcm_stays_finite_past_u128_and_preserves_shared_factors_and_order() {
        let values = COPRIME_LARGE;
        // For N = 2^52 the pairwise-coprime product is N^3 - N. Its
        // difference from 2^156 is far below half of a binary64 step.
        let expected = pow2(156);
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            for signs in 0..8 {
                let permuted: Vec<f64> = order
                    .iter()
                    .enumerate()
                    .map(|(index, &operand)| {
                        values[operand] * if signs & (1 << index) == 0 { 1.0 } else { -1.0 }
                    })
                    .collect();
                assert_eq!(lcm_value(&permuted), expected, "{permuted:?}");
            }
        }
        assert_eq!(
            lcm_value(&[
                values[0],
                values[1],
                values[2],
                values[0],
                values[1],
                values[2],
                2.0 * values[1],
                2.0 * values[2],
            ]),
            expected,
            "repeated factors and smaller shared prime powers at maximum arity"
        );
        let mut beyond_parser_arity = values.repeat(3);
        assert_eq!(lcm_value(&beyond_parser_arity), expected);
        beyond_parser_arity.reverse();
        assert_eq!(lcm_value(&beyond_parser_arity), expected);
        assert_eq!(lcm_value(&[12.0, 18.0, 20.0, -18.0]), 180.0);
        assert_eq!(lcm_value(&[8.0, 12.0, 18.0]), 72.0);
    }

    #[test]
    fn short_integer_products_keep_carries_and_grow_with_the_factors() {
        let mut product = vec![1];
        multiply_limbs(&mut product, u64::MAX);
        multiply_limbs(&mut product, u64::MAX);
        assert_eq!(product, [1, u64::MAX - 1]);
        for _ in 2..9 {
            multiply_limbs(&mut product, u64::MAX);
        }
        assert_eq!(product.len(), 9, "storage is not capped at parser arity");
        // (2^64 - 1)^9 is less than half a binary64 step below 2^576.
        assert_eq!(integer_to_f64(&product), pow2(576));
        // Independent exact limbs for 2^156 - 2^52.
        assert_eq!(
            integer_to_f64(&[u64::MAX - (1 << 52) + 1, u64::MAX, (1 << 28) - 1]),
            pow2(156)
        );
    }

    #[test]
    fn short_integers_round_once_with_guard_sticky_and_even_ties() {
        let two_to_53 = pow2(53);
        let two_to_128 = pow2_bits(128);
        let two_to_116 = pow2_bits(116);
        let cases: &[(&[u64], f64)] = &[
            (&[], 0.0),
            (&[0, 0], 0.0),
            (&[42], 42.0),
            (&[(1 << 53) + 1], two_to_53),
            (&[(1 << 53) + 3], two_to_53 + 4.0),
            (&[u64::MAX], pow2(64)),
            (&[0, 1 << 11, 1], f64::from_bits(two_to_128)),
            // An odd halfway significand rounds up to even.
            (
                &[0, (1 << 12) | (1 << 11), 1],
                f64::from_bits(two_to_128 + 2),
            ),
            // A low sticky bit rounds above the halfway point.
            (&[1, 1 << 11, 1], f64::from_bits(two_to_128 + 1)),
            // Bits below the guard cannot round up on their own.
            (&[u64::MAX, (1 << 11) - 1, 1], f64::from_bits(two_to_128)),
            // A guard at the word boundary, with and without a sticky bit.
            (&[1 << 63, 1 << 52], f64::from_bits(two_to_116)),
            (&[(1 << 63) | 1, 1 << 52], f64::from_bits(two_to_116 + 1)),
            (&[u64::MAX, u64::MAX], f64::from_bits(two_to_128)),
        ];
        for &(limbs, expected) in cases {
            assert_eq!(integer_to_f64(limbs), expected, "{limbs:?}");
        }
        let mut largest = vec![0; 16];
        largest[15] = u64::MAX << 11;
        assert_eq!(integer_to_f64(&largest), f64::MAX);
        let mut below_overflow = vec![u64::MAX; 16];
        below_overflow[15] &= !(1 << 10);
        assert_eq!(integer_to_f64(&below_overflow), f64::MAX);
        largest[15] |= 1 << 10;
        assert_eq!(
            integer_to_f64(&largest),
            f64::INFINITY,
            "rounding carries into the exponent"
        );
        let mut out_of_range = vec![0; 17];
        out_of_range[16] = 1;
        assert_eq!(integer_to_f64(&out_of_range), f64::INFINITY);
    }

    #[test]
    fn the_primes_up_to_a_number_are_counted() {
        let sieve = Sieve::up_to(1 << 16);
        let mut tested = 0;
        for n in 0..3000 {
            tested += u64::from(is_prime(n));
            assert_eq!(sieve.count(n), tested, "sieved up to {n}");
            assert_eq!(counted(n), tested, "counted up to {n}");
        }
        // Every whole number in a word of bits, the last one included.
        assert_eq!(sieve.count(127), 31);
        assert_eq!(sieve.count(1 << 16), 6542);
        assert_eq!(counted(1_000_000_000), 50_847_534);
    }

    #[test]
    fn past_the_sieve_the_count_is_paid_for() {
        let mut terms = 100_000;
        assert_eq!(prime_count(1_000_000, &mut terms), Some(78_498));
        assert_eq!(terms, 100_000, "the sieve costs nothing to ask");
        // 2²⁷ + 1 is a multiple of three, so it adds no prime: where the
        // sieve stops and the count without it starts, the two agree.
        assert_eq!(prime_count(SIEVED, &mut terms), Some(7_603_553));
        assert_eq!(prime_count(SIEVED + 1, &mut terms), Some(7_603_553));
        assert!(terms < 100_000);
        let mut terms = 1_000_000;
        assert_eq!(prime_count(10_000_000_000, &mut terms), Some(455_052_511));
        let spent = 1_000_000 - terms;
        assert_eq!(prime_count(10_000_000_000, &mut terms), Some(455_052_511));
        assert_eq!(
            1_000_000 - terms,
            2 * spent,
            "a remembered count is paid for all the same"
        );
        let mut terms = 1_000;
        assert_eq!(prime_count(1_000_000_000_000, &mut terms), None);
        assert_eq!(terms, 0, "a count past the terms spends them");
    }

    #[test]
    fn a_number_is_taken_apart_into_its_primes() {
        let cases: &[(u64, &[u64])] = &[
            (360, &[2, 2, 2, 3, 3, 5]),
            (1, &[]),
            (600_851_475_143, &[71, 839, 1471, 6857]),
            // Two large primes, found by Pollard's rho, and the square of a prime.
            (1_000_000_007 * 998_244_353, &[998_244_353, 1_000_000_007]),
            (
                2_147_483_647 * 2_147_483_647,
                &[2_147_483_647, 2_147_483_647],
            ),
            (2_305_843_009_213_693_951, &[2_305_843_009_213_693_951]),
        ];
        for &(n, expected) in cases {
            assert_eq!(prime_factors(n), expected, "{n}");
        }
    }

    #[test]
    fn the_mobius_function_tells_square_free_numbers_by_their_primes() {
        let first: Vec<i64> = (1..=30).map(mobius).collect();
        assert_eq!(
            first,
            [
                1, -1, -1, 0, -1, 1, -1, 0, 0, 1, -1, 0, -1, 1, 1, 0, -1, 0, -1, 0, 1, 1, -1, 0, 0,
                1, 0, 0, -1, -1
            ]
        );
        // Mertens' function, the running sum of these, at a few powers of ten.
        let mertens = |to: u64| (1..=to).map(mobius).sum::<i64>();
        assert_eq!(
            [mertens(10), mertens(100), mertens(1000), mertens(10_000)],
            [-1, 1, 2, -23]
        );
        assert_eq!(mobius(600_851_475_143), 1);
        assert_eq!(mobius(2_147_483_647 * 2_147_483_647), 0);
        assert!(mobius_value(0.0).is_nan());
        assert!(mobius_value(2.5).is_nan());
        assert_eq!(mobius_value(30.0), -1.0);
    }

    #[test]
    fn primepi_counts_up_to_any_number() {
        let mut terms = 0;
        for (input, expected) in [(10.0, 4.0), (10.9, 4.0), (1.5, 0.0), (-20.0, 0.0)] {
            assert_eq!(prime_count_value(input, &mut terms), expected, "{input}");
        }
        for invalid in [f64::NAN, 1e30] {
            assert!(prime_count_value(invalid, &mut terms).is_nan(), "{invalid}");
        }
    }
}

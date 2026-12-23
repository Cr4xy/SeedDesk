//! Seeded generators and hashes. None is fit for secrets.

/// The generator to begin with: every seed is good, and seeds next to each
/// other give unrelated numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub const fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Marsaglia's xorshift generator (13, 7, 17): the smallest state and the
/// fewest operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    /// Seeds through [`SplitMix64`], as xorshift itself needs a well mixed
    /// state other than 0.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        let mixed = SplitMix64::new(seed).next_u64();
        Self {
            state: if mixed == 0 { 1 } else { mixed },
        }
    }

    pub const fn next_u64(&mut self) -> u64 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        self.state
    }
}

macro_rules! draws {
    ($($generator:ty),*) => {
        $(
            impl $generator {
                pub const fn next_u32(&mut self) -> u32 {
                    (self.next_u64() >> 32) as u32
                }

                /// At least 0 and below 1.
                pub const fn next_f32(&mut self) -> f32 {
                    unit(self.next_u32())
                }

                /// Between `low` and `high`.
                pub fn range(&mut self, low: f32, high: f32) -> f32 {
                    crate::math::finite(crate::math::lerp(low, high, self.next_f32()))
                }

                /// A whole number below `count`, or 0 when that is 0.
                pub const fn below(&mut self, count: u32) -> u32 {
                    ((self.next_u32() as u64 * count as u64) >> 32) as u32
                }
            }
        )*
    };
}

draws!(SplitMix64, XorShift64);

/// The top 24 bits as a number from 0 to just below 1: as many as an `f32`
/// holds, so it never rounds up to 1.
const fn unit(bits: u32) -> f32 {
    (bits >> 8) as f32 / (1u32 << 24) as f32
}

/// Mixes a number so that every bit of it changes about half the bits of the
/// answer.
#[must_use]
pub const fn hash_u32(value: u32) -> u32 {
    let mut h = value.wrapping_add(0x9E37_79B9);
    h = (h ^ (h >> 16)).wrapping_mul(0x85EB_CA6B);
    h = (h ^ (h >> 13)).wrapping_mul(0xC2B2_AE35);
    h ^ (h >> 16)
}

/// [`hash_u32`] of a whole grid cell.
#[must_use]
pub fn hash_cell<const D: usize>(seed: u32, cell: [i32; D]) -> u32 {
    cell.into_iter()
        .fold(hash_u32(seed), |hash, along| hash_u32(hash ^ along as u32))
}

/// A number from 0 to just below 1 that stands for `value`.
#[must_use]
pub const fn hash_f32(value: u32) -> f32 {
    unit(hash_u32(value))
}

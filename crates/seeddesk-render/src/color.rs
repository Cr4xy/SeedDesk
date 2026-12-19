//! Linear SDR and RGBA16F color pipeline math and verification oracle.
//!
//! Matches the exact scalar sRGB EOTF/OETF, premultiplied linear `source_over`,
//! encoded straight-alpha `source_over`, 3x3 primaries matrix transform, 1D
//! UNORM16 transfer LUT sampling, and `FP16_LINEAR_TOLERANCE = 0.004` probe
//! contract used across SeedDesk's reference canvas and compositor color stages.

use anyhow::{bail, ensure};
use serde::{Deserialize, Serialize};

/// Absolute per-channel tolerance for verifying GPU RGBA16F storage, linear
/// interpolation, and premultiplied blending (`docs/agents/reference/RENDER_ENGINE.md`).
pub const FP16_LINEAR_TOLERANCE: f32 = 0.004;

/// Maximum entries permitted in one 1D UNORM16 transfer LUT.
pub const MAX_LUT_SAMPLES: usize = 4096;

pub const COMPILED_LUT_SAMPLES: usize = 4096;

/// Row-major 3x3 linear RGB primaries/adaptation matrix.
pub type Matrix3x3 = [[f64; 3]; 3];

pub const IDENTITY_MATRIX_3X3: Matrix3x3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Identity 3x3 matrix in single-precision float for GPU uniforms.
pub const IDENTITY_MATRIX_3X3_F32: [[f32; 3]; 3] =
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Exact dyadic left probe sample written to RGBA16F (signed + >1.0 range).
pub const FP16_PROBE_LEFT: [f32; 4] = [-0.5, 2.0, 0.25, 0.5];

/// Exact dyadic right probe sample written to RGBA16F (signed + >1.0 range).
pub const FP16_PROBE_RIGHT: [f32; 4] = [1.5, -0.25, 4.0, 1.0];

/// Exact dyadic translucent signed destination used in the FP16 blend probe.
pub const FP16_PROBE_DST: [f32; 4] = [-0.75, 1.25, 0.125, 0.25];

pub const FP16_PROBE_OPACITY: f32 = 0.5;

/// Exact expected premultiplied linear output of blending the midpoint of
/// [`FP16_PROBE_LEFT`] and [`FP16_PROBE_RIGHT`] at [`FP16_PROBE_OPACITY`] over
/// [`FP16_PROBE_DST`].
pub const FP16_PROBE_EXPECTED_BLENDED: [f32; 4] = [-0.21875, 1.21875, 1.140625, 0.53125];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColorSpaceMode {
    /// Legacy/Original encoded sRGB 8-bit working space.
    #[default]
    EncodedSrgb,
    /// Premultiplied linear-light sRGB/D65 working space (RGBA16F on GPU, f64 on CPU).
    LinearFp16,
}

#[inline]
pub fn srgb_to_linear(encoded: f64) -> f64 {
    let x = encoded.clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
pub fn srgb_to_linear_f32(encoded: f32) -> f32 {
    srgb_to_linear(f64::from(encoded)) as f32
}

#[inline]
pub fn linear_to_srgb(linear: f64) -> f64 {
    let x = linear.clamp(0.0, 1.0);
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
pub fn linear_to_srgb_f32(linear: f32) -> f32 {
    linear_to_srgb(f64::from(linear)) as f32
}

#[inline]
pub fn srgb_u8_to_linear(channel: u8) -> f64 {
    srgb_to_linear(f64::from(channel) / 255.0)
}

#[inline]
pub fn linear_to_srgb_u8(linear: f64) -> u8 {
    (linear_to_srgb(linear).clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
pub fn rgba8_to_f64(pixel: [u8; 4]) -> [f64; 4] {
    [
        f64::from(pixel[0]) / 255.0,
        f64::from(pixel[1]) / 255.0,
        f64::from(pixel[2]) / 255.0,
        f64::from(pixel[3]) / 255.0,
    ]
}

#[inline]
pub fn f64_to_rgba8(color: [f64; 4]) -> [u8; 4] {
    color.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

#[inline]
pub fn premultiply(c: [f64; 4]) -> [f64; 4] {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

#[inline]
pub fn unpremultiply(c: [f64; 4]) -> [f64; 4] {
    if c[3] == 0.0 {
        [0.0; 4]
    } else {
        [c[0] / c[3], c[1] / c[3], c[2] / c[3], c[3]]
    }
}

/// Decodes straight-alpha encoded sRGB into premultiplied linear light,
/// matching `reference_linear.rs::light`.
#[inline]
pub fn encoded_straight_to_linear_premul(c: [f64; 4]) -> [f64; 4] {
    [
        srgb_to_linear(c[0]) * c[3],
        srgb_to_linear(c[1]) * c[3],
        srgb_to_linear(c[2]) * c[3],
        c[3],
    ]
}

/// Encodes premultiplied linear light into straight-alpha encoded sRGB,
/// matching `reference_linear.rs::LinearCanvas::write_srgb`.
#[inline]
pub fn linear_premul_to_encoded_straight(c: [f64; 4]) -> [f64; 4] {
    let straight = unpremultiply(c);
    [
        linear_to_srgb(straight[0].clamp(0.0, 1.0)),
        linear_to_srgb(straight[1].clamp(0.0, 1.0)),
        linear_to_srgb(straight[2].clamp(0.0, 1.0)),
        straight[3].clamp(0.0, 1.0),
    ]
}

/// Premultiplied linear-light Porter-Duff `source_over`, matching `reference_linear.rs`.
#[inline]
pub fn source_over_linear(src: [f64; 4], dst: [f64; 4]) -> [f64; 4] {
    let rem = 1.0 - src[3];
    [
        src[0] + dst[0] * rem,
        src[1] + dst[1] * rem,
        src[2] + dst[2] * rem,
        src[3] + dst[3] * rem,
    ]
}

#[inline]
pub fn source_over_linear_f32(src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    let rem = 1.0 - src[3];
    [
        src[0] + dst[0] * rem,
        src[1] + dst[1] * rem,
        src[2] + dst[2] * rem,
        src[3] + dst[3] * rem,
    ]
}

/// Encoded straight-alpha Porter-Duff `source_over`, matching `reference.rs::over`.
#[inline]
pub fn source_over_encoded(src: [f64; 4], dst: [f64; 4]) -> [f64; 4] {
    let alpha = src[3] + dst[3] * (1.0 - src[3]);
    if alpha == 0.0 {
        return [0.0; 4];
    }
    [
        (src[0] * src[3] + dst[0] * dst[3] * (1.0 - src[3])) / alpha,
        (src[1] * src[3] + dst[1] * dst[3] * (1.0 - src[3])) / alpha,
        (src[2] * src[3] + dst[2] * dst[3] * (1.0 - src[3])) / alpha,
        alpha,
    ]
}

/// Applies a row-major 3x3 primaries or chromatic-adaptation matrix to linear RGB.
#[inline]
pub fn apply_matrix_3x3(matrix: Matrix3x3, rgb: [f64; 3]) -> [f64; 3] {
    [
        matrix[0][0] * rgb[0] + matrix[0][1] * rgb[1] + matrix[0][2] * rgb[2],
        matrix[1][0] * rgb[0] + matrix[1][1] * rgb[1] + matrix[1][2] * rgb[2],
        matrix[2][0] * rgb[0] + matrix[2][1] * rgb[1] + matrix[2][2] * rgb[2],
    ]
}

#[inline]
pub fn apply_matrix_3x3_f32(matrix: [[f32; 3]; 3], rgb: [f32; 3]) -> [f32; 3] {
    [
        matrix[0][0] * rgb[0] + matrix[0][1] * rgb[1] + matrix[0][2] * rgb[2],
        matrix[1][0] * rgb[0] + matrix[1][1] * rgb[1] + matrix[1][2] * rgb[2],
        matrix[2][0] * rgb[0] + matrix[2][1] * rgb[1] + matrix[2][2] * rgb[2],
    ]
}

#[inline]
pub fn multiply_matrix_3x3(a: Matrix3x3, b: Matrix3x3) -> Matrix3x3 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
}

/// 1D nondecreasing UNORM16 transfer LUT (`2..=4096` entries), matching
/// `seeddesk-core::color::TransferCurve` and `color_encoding.rs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferLut {
    samples: Vec<u16>,
}

impl TransferLut {
    pub fn new(samples: Vec<u16>) -> anyhow::Result<Self> {
        ensure!(
            (2..=MAX_LUT_SAMPLES).contains(&samples.len()),
            "transfer LUT must contain 2..={MAX_LUT_SAMPLES} samples, got {}",
            samples.len()
        );
        if samples.windows(2).any(|pair| pair[0] > pair[1]) {
            bail!("transfer LUT samples must be nondecreasing");
        }
        Ok(Self { samples })
    }

    pub fn identity() -> Self {
        Self {
            samples: vec![0, u16::MAX],
        }
    }

    pub fn is_identity(&self) -> bool {
        self.samples.as_slice() == [0, u16::MAX]
    }

    pub fn srgb_decode() -> Self {
        Self::compile(srgb_to_linear)
    }

    pub fn srgb_encode() -> Self {
        Self::compile(linear_to_srgb)
    }

    /// Compiles a monotone `[0, 1] -> [0, 1]` function into [`COMPILED_LUT_SAMPLES`] UNORM16 entries.
    pub fn compile(f: impl Fn(f64) -> f64) -> Self {
        let mut samples = Vec::with_capacity(COMPILED_LUT_SAMPLES);
        for i in 0..COMPILED_LUT_SAMPLES {
            let x = i as f64 / (COMPILED_LUT_SAMPLES - 1) as f64;
            let y = f(x).clamp(0.0, 1.0);
            samples.push((y * f64::from(u16::MAX)).round() as u16);
        }
        Self { samples }
    }

    pub fn samples(&self) -> &[u16] {
        &self.samples
    }

    /// Forward linear-interpolated LUT lookup at `x` clamped to `[0, 1]`,
    /// matching `color_encoding.rs::curve` and `TransferCurve::sample`.
    pub fn sample(&self, x: f64) -> f64 {
        let max_idx = self.samples.len() - 1;
        let p = x.clamp(0.0, 1.0) * max_idx as f64;
        let lo = (p.floor() as usize).min(max_idx);
        let hi = (lo + 1).min(max_idx);
        let a = f64::from(self.samples[lo]);
        let b = f64::from(self.samples[hi]);
        (a + (b - a) * (p - lo as f64)) / f64::from(u16::MAX)
    }

    /// Generalized lower-bound inverse lookup of a forward LUT, matching
    /// `color_encoding.rs::inverse` without crossing plateaus.
    pub fn sample_inverse(&self, y: f64) -> f64 {
        let scaled = y.clamp(0.0, 1.0) * f64::from(u16::MAX);
        let max_idx = self.samples.len() - 1;
        if scaled <= f64::from(self.samples[0]) {
            return 0.0;
        }
        if scaled >= f64::from(self.samples[max_idx]) {
            return 1.0;
        }
        let hi = self
            .samples
            .partition_point(|&v| f64::from(v) < scaled)
            .clamp(1, max_idx);
        let lo = hi - 1;
        let a = f64::from(self.samples[lo]);
        let b = f64::from(self.samples[hi]);
        let frac = if b > a { (scaled - a) / (b - a) } else { 0.0 };
        (lo as f64 + frac) / max_idx as f64
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputColorTransform {
    /// Row-major 3x3 linear RGB matrix applied before transfer encoding.
    pub matrix: [[f32; 3]; 3],
    /// Optional per-channel 1D output encode LUTs; when `None`, exact analytic
    /// `linear_to_srgb` is used.
    pub encode_luts: Option<[TransferLut; 3]>,
    pub opacity: f32,
}

impl Default for OutputColorTransform {
    fn default() -> Self {
        Self {
            matrix: IDENTITY_MATRIX_3X3_F32,
            encode_luts: None,
            opacity: 1.0,
        }
    }
}

impl OutputColorTransform {
    pub fn is_identity_srgb(&self) -> bool {
        self.matrix == IDENTITY_MATRIX_3X3_F32
            && self.encode_luts.is_none()
            && (self.opacity - 1.0).abs() <= f32::EPSILON
    }

    /// Encodes one premultiplied linear pixel into straight-alpha output RGBA `[0, 1]`.
    pub fn encode_linear_premul(&self, premul: [f64; 4]) -> [f64; 4] {
        let straight = unpremultiply(premul);
        let matrix = [
            [
                f64::from(self.matrix[0][0]),
                f64::from(self.matrix[0][1]),
                f64::from(self.matrix[0][2]),
            ],
            [
                f64::from(self.matrix[1][0]),
                f64::from(self.matrix[1][1]),
                f64::from(self.matrix[1][2]),
            ],
            [
                f64::from(self.matrix[2][0]),
                f64::from(self.matrix[2][1]),
                f64::from(self.matrix[2][2]),
            ],
        ];
        let mapped = apply_matrix_3x3(matrix, [straight[0], straight[1], straight[2]]);
        let encoded = match &self.encode_luts {
            Some(luts) => [
                luts[0].sample(mapped[0]),
                luts[1].sample(mapped[1]),
                luts[2].sample(mapped[2]),
            ],
            None => [
                linear_to_srgb(mapped[0]),
                linear_to_srgb(mapped[1]),
                linear_to_srgb(mapped[2]),
            ],
        };
        let alpha = (straight[3] * f64::from(self.opacity)).clamp(0.0, 1.0);
        [encoded[0], encoded[1], encoded[2], alpha]
    }
}

/// 3 rows (R, G, B) of normalized f32 texels, short rows padded with their last entry.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PresentLutTexels {
    pub width: u32,
    pub texels: Vec<f32>,
}

/// The entry count of each encode LUT the present pass reads, as floats.
pub(crate) fn present_lut_lengths(luts: Option<&[TransferLut; 3]>) -> [f32; 3] {
    luts.map_or([2.0; 3], |luts| {
        luts.each_ref().map(|l| l.samples().len() as f32)
    })
}

pub(crate) fn present_lut_texels(luts: Option<&[TransferLut; 3]>) -> PresentLutTexels {
    let identity = [
        TransferLut::identity(),
        TransferLut::identity(),
        TransferLut::identity(),
    ];
    let luts = luts.unwrap_or(&identity);
    let width = luts.iter().map(|l| l.samples().len()).max().unwrap_or(2);
    let mut texels = Vec::with_capacity(width * 3);
    for lut in luts {
        let samples = lut.samples();
        let last = *samples
            .last()
            .expect("a transfer LUT has at least two entries");
        texels.extend(
            (0..width)
                .map(|i| f32::from(samples.get(i).copied().unwrap_or(last)) / f32::from(u16::MAX)),
        );
    }
    PresentLutTexels {
        width: width as u32,
        texels,
    }
}

pub fn verify_fp16_sample(actual: [f32; 4], expected: [f32; 4]) -> bool {
    actual
        .iter()
        .zip(expected.iter())
        .all(|(&a, &e)| a.is_finite() && (a - e).abs() <= FP16_LINEAR_TOLERANCE)
}

pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x001f);
    let mant = u32::from(bits & 0x03ff);
    let f32_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            let biased_exp = (e + 127) as u32;
            sign | (biased_exp << 23) | (m << 13)
        }
    } else if exp == 0x1f {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        let biased_exp = exp + (127 - 15);
        sign | (biased_exp << 23) | (mant << 13)
    };
    f32::from_bits(f32_bits)
}

pub fn decode_rgba16f_pixel(bytes: [u8; 8]) -> [f32; 4] {
    [
        f16_to_f32(u16::from_le_bytes([bytes[0], bytes[1]])),
        f16_to_f32(u16::from_le_bytes([bytes[2], bytes[3]])),
        f16_to_f32(u16::from_le_bytes([bytes[4], bytes[5]])),
        f16_to_f32(u16::from_le_bytes([bytes[6], bytes[7]])),
    ]
}

/// Pure-Rust IEEE 754 binary32 (`f32`) to binary16 (FP16) encoder (round to nearest even).
pub fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;

    if exp == 255 {
        return if mant == 0 {
            sign | 0x7c00
        } else {
            sign | 0x7e00 | ((mant >> 13) as u16)
        };
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7c00;
    }
    if unbiased < -24 {
        return sign;
    }
    if unbiased < -14 {
        let full_mant = mant | 0x0080_0000;
        let shift = (-14 - unbiased + 13) as u32;
        let half = 1u32 << (shift - 1);
        let rounded = (full_mant + half + ((full_mant >> shift) & 1)) >> shift;
        return sign | (rounded as u16);
    }

    let biased = (unbiased + 15) as u32;
    let round_bit = 0x1000u32;
    let mut rounded_mant = mant + round_bit - 1 + ((mant >> 13) & 1);
    let mut out_exp = biased;
    if rounded_mant >= 0x0080_0000 {
        rounded_mant = 0;
        out_exp += 1;
        if out_exp >= 31 {
            return sign | 0x7c00;
        }
    }
    sign | ((out_exp as u16) << 10) | ((rounded_mant >> 13) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srgb_eotf_and_inverse_round_trip_accurately() {
        for v in 0u8..=255 {
            let lin = srgb_u8_to_linear(v);
            assert!((0.0..=1.0).contains(&lin));
            assert_eq!(linear_to_srgb_u8(lin), v);
        }
        // Check exact piecewise junction continuity.
        assert!((srgb_to_linear(0.04045) - 0.04045 / 12.92).abs() < 1e-12);
        assert!((linear_to_srgb(0.0031308) - 0.0031308 * 12.92).abs() < 1e-12);
    }

    #[test]
    fn fp16_probe_math_and_f16_codec_are_exact() {
        let mid: [f32; 4] =
            std::array::from_fn(|i| 0.5 * (FP16_PROBE_LEFT[i] + FP16_PROBE_RIGHT[i]));
        let scaled = mid.map(|v| v * FP16_PROBE_OPACITY);
        let blended = source_over_linear_f32(scaled, FP16_PROBE_DST);
        assert_eq!(blended, FP16_PROBE_EXPECTED_BLENDED);
        assert!(verify_fp16_sample(blended, FP16_PROBE_EXPECTED_BLENDED));

        for sample in [
            FP16_PROBE_LEFT,
            FP16_PROBE_RIGHT,
            FP16_PROBE_DST,
            FP16_PROBE_EXPECTED_BLENDED,
        ] {
            for v in sample {
                let encoded = f32_to_f16(v);
                let decoded = f16_to_f32(encoded);
                assert!((decoded - v).abs() <= 1e-6, "v={v} decoded={decoded}");
            }
        }
        assert!(!verify_fp16_sample(
            [0.0, 0.0, 0.0, 0.0],
            FP16_PROBE_EXPECTED_BLENDED
        ));
    }

    #[test]
    fn transfer_lut_forward_and_inverse_match_analytic_srgb() {
        let decode_lut = TransferLut::srgb_decode();
        let encode_lut = TransferLut::srgb_encode();
        for step in 0..=20 {
            let x = step as f64 / 20.0;
            assert!((decode_lut.sample(x) - srgb_to_linear(x)).abs() < 1e-4);
            assert!((encode_lut.sample(x) - linear_to_srgb(x)).abs() < 1e-4);
            let round = decode_lut.sample_inverse(decode_lut.sample(x));
            assert!((round - x).abs() < 5e-4, "x={x} round={round}");
        }
        assert!(TransferLut::new(vec![10, 5]).is_err());
        assert!(TransferLut::new(vec![0]).is_err());
    }

    #[test]
    fn matrix_3x3_transforms_and_composes_linearly() {
        let swap_rb: Matrix3x3 = [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]];
        assert_eq!(apply_matrix_3x3(swap_rb, [0.2, 0.5, 0.8]), [0.8, 0.5, 0.2]);
        assert_eq!(multiply_matrix_3x3(swap_rb, swap_rb), IDENTITY_MATRIX_3X3);
    }
}

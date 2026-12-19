//! Pure, bounded SDR color transforms for configuration compilation and shaders.
//!
//! `SdrColorTransform` retains the electrical RGB -> decode LUT -> linear
//! matrix -> clamp -> encode LUT contract used by the existing monitor postpass.
//! `SourceToWorking` and `WorkingToDestination` are separate scalar reference
//! stages for signed, unclipped linear-light composition, with a final supported
//! SDR neutral-axis gamut mapper. Neither path does I/O or owns a device.
//! No black-point compensation, HDR, absolute or optical accuracy is claimed.

use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use std::sync::Arc;

mod composition;
mod description;
mod icc_writer;
pub use composition::{LinearPremul, SdrGamutMap, SourceToWorking, WorkingToDestination};
pub use description::{
    ColorMatrix, MatrixTrcDescription, SdrImageDescription, SdrPrimaries, SdrTransfer,
};
pub use icc_writer::{GeneratedIcc, MAX_GENERATED_ICC_BYTES};
mod icc;
pub use icc::{CompiledDisplayProfile, MAX_ICC_BYTES};

#[cfg(test)]
mod source_tests;
#[cfg(test)]
mod tests;

/// Six maximum-size LUTs occupy 48 KiB (plus small allocation headers).
pub const MAX_CURVE_SAMPLES: usize = 4096;
pub const COMPILED_CURVE_SAMPLES: usize = 4096;
pub const MATRIX_SCALE: i32 = 65536;
const MAX_MATRIX_COEFFICIENT: f64 = 16.0;
pub type LinearMatrix = [[f64; 3]; 3];
pub type EncodedMatrix = [[i32; 3]; 3];
pub const IDENTITY_MATRIX: LinearMatrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColorError {
    InvalidCurve(&'static str),
    InvalidMatrix,
    InvalidSample,
    InvalidWhitePoint,
    NonInvertible,
    UnsupportedComposition,
    MalformedProfile(&'static str),
    UnsupportedProfile(&'static str),
}
impl fmt::Display for ColorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCurve(reason) => write!(f, "The color curve is invalid: {reason}"),
            Self::InvalidMatrix => f.write_str("The color matrix is outside the supported range."),
            Self::InvalidSample => {
                f.write_str("The color sample is not finite or its alpha is invalid.")
            }
            Self::InvalidWhitePoint => {
                f.write_str("The requested white point is outside the supported range.")
            }
            Self::NonInvertible => f.write_str("The color transform cannot be inverted."),
            Self::UnsupportedComposition => {
                f.write_str("These transforms cannot be combined into one matrix and curve stage.")
            }
            Self::MalformedProfile(reason) => write!(f, "The color profile is malformed: {reason}"),
            Self::UnsupportedProfile(reason) => {
                write!(f, "The color profile is not supported: {reason}")
            }
        }
    }
}
impl std::error::Error for ColorError {}

/// UNORM16 LUT at x=i/(N-1); shader must use linear clamp-to-edge at (clamp(x,0,1)*(N-1)+0.5)/N.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "CurveWire")]
pub struct TransferCurve {
    // Invariant-preserving immutable storage: clones never copy LUT contents.
    samples: Arc<[u16]>,
}
impl PartialEq for TransferCurve {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.samples, &other.samples) || self.samples == other.samples
    }
}
impl Eq for TransferCurve {}
impl Serialize for TransferCurve {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("TransferCurve", 1)?;
        state.serialize_field("samples", self.samples())?;
        state.end()
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurveWire {
    #[serde(deserialize_with = "bounded_samples")]
    samples: Vec<u16>,
}
fn bounded_samples<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u16>, D::Error> {
    struct Samples;
    impl<'de> serde::de::Visitor<'de> for Samples {
        type Value = Vec<u16>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("at most 4096 integer curve samples")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut a: A,
        ) -> Result<Self::Value, A::Error> {
            if a.size_hint().is_some_and(|n| n > MAX_CURVE_SAMPLES) {
                return Err(serde::de::Error::custom("too many curve samples"));
            }
            let mut samples = Vec::with_capacity(a.size_hint().unwrap_or(0).min(MAX_CURVE_SAMPLES));
            while let Some(sample) = a.next_element()? {
                if samples.len() == MAX_CURVE_SAMPLES {
                    return Err(serde::de::Error::custom("too many curve samples"));
                }
                samples.push(sample);
            }
            Ok(samples)
        }
    }
    d.deserialize_seq(Samples)
}
impl TryFrom<CurveWire> for TransferCurve {
    type Error = ColorError;
    fn try_from(value: CurveWire) -> Result<Self, Self::Error> {
        Self::new(value.samples)
    }
}
impl TransferCurve {
    pub fn new(samples: Vec<u16>) -> Result<Self, ColorError> {
        Self::validate_samples(&samples)?;
        Ok(Self {
            samples: samples.into(),
        })
    }
    pub fn validate(&self) -> Result<(), ColorError> {
        Self::validate_samples(&self.samples)
    }
    fn validate_samples(samples: &[u16]) -> Result<(), ColorError> {
        if !(2..=MAX_CURVE_SAMPLES).contains(&samples.len()) {
            return Err(ColorError::InvalidCurve("expected 2 to 4096 samples"));
        }
        if samples.windows(2).any(|p| p[0] > p[1]) {
            return Err(ColorError::InvalidCurve("samples must be nondecreasing"));
        }
        Ok(())
    }
    pub fn samples(&self) -> &[u16] {
        &self.samples
    }
    pub fn identity() -> Self {
        Self {
            samples: Arc::from([0, u16::MAX]),
        }
    }
    pub fn is_identity(&self) -> bool {
        // Only this representation is algebraically exact, without LUT rounding.
        self.samples.as_ref() == [0, u16::MAX]
    }
    pub fn srgb_decode() -> Self {
        compile_curve(srgb_decode).expect("sRGB decode is bounded and monotone")
    }
    pub fn srgb_encode() -> Self {
        compile_curve(srgb_encode).expect("sRGB encode is bounded and monotone")
    }
    pub fn sample(&self, x: f64) -> Result<f64, ColorError> {
        if !x.is_finite() {
            return Err(ColorError::InvalidSample);
        }
        Ok(self.sample_finite(x))
    }
    pub(super) fn sample_finite(&self, x: f64) -> f64 {
        let p = x.clamp(0.0, 1.0) * (self.samples.len() - 1) as f64;
        let i = p.floor() as usize;
        let a = f64::from(self.samples[i]);
        let b = f64::from(self.samples[(i + 1).min(self.samples.len() - 1)]);
        (a + (b - a) * (p - i as f64)) / f64::from(u16::MAX)
    }
    /// Approximate inverse, only for full-range strictly increasing LUTs.
    /// Forward quantization/linear interpolation is not lossless. Flat curves
    /// are deliberately rejected rather than described as invertible.
    pub fn inverse(&self) -> Result<Self, ColorError> {
        if self.samples[0] != 0
            || *self.samples.last().unwrap() != u16::MAX
            || self.samples.windows(2).any(|p| p[0] >= p[1])
        {
            return Err(ColorError::NonInvertible);
        }
        if self.is_identity() {
            return Ok(Self::identity());
        }
        compile_curve(|y| {
            let scaled = y * f64::from(u16::MAX);
            let hi = self
                .samples
                .partition_point(|&v| f64::from(v) < scaled)
                .clamp(1, self.samples.len() - 1);
            let lo = hi - 1;
            let fraction = (scaled - f64::from(self.samples[lo]))
                / f64::from(self.samples[hi] - self.samples[lo]);
            (lo as f64 + fraction) / (self.samples.len() - 1) as f64
        })
    }
}

pub(super) fn compile_curve(f: impl Fn(f64) -> f64) -> Result<TransferCurve, ColorError> {
    let mut samples = Vec::with_capacity(COMPILED_CURVE_SAMPLES);
    let mut previous = -1.0;
    for i in 0..COMPILED_CURVE_SAMPLES {
        let y = f(i as f64 / (COMPILED_CURVE_SAMPLES - 1) as f64);
        if !y.is_finite() || !(0.0..=1.0).contains(&y) || y < previous {
            return Err(ColorError::InvalidCurve(
                "function must be finite, bounded and nondecreasing",
            ));
        }
        previous = y;
        samples.push((y * f64::from(u16::MAX)).round() as u16);
    }
    TransferCurve::new(samples)
}

fn srgb_decode(encoded: f64) -> f64 {
    let x = encoded.clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}
fn srgb_encode(linear: f64) -> f64 {
    let x = linear.clamp(0.0, 1.0);
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

pub fn srgb_to_linear(encoded: f64) -> Result<f64, ColorError> {
    if !encoded.is_finite() {
        return Err(ColorError::InvalidSample);
    }
    Ok(srgb_decode(encoded))
}
pub fn linear_to_srgb(linear: f64) -> Result<f64, ColorError> {
    if !linear.is_finite() {
        return Err(ColorError::InvalidSample);
    }
    Ok(srgb_encode(linear))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlphaMode {
    Straight,
    Premultiplied,
}

/// Shader contract: row-major Q16.16 matrix dotting column linear RGB.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TransformWire")]
pub struct SdrColorTransform {
    decode_luts: [TransferCurve; 3],
    matrix: EncodedMatrix,
    encode_luts: [TransferCurve; 3],
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransformWire {
    decode_luts: [TransferCurve; 3],
    matrix: EncodedMatrix,
    encode_luts: [TransferCurve; 3],
}
impl TryFrom<TransformWire> for SdrColorTransform {
    type Error = ColorError;
    fn try_from(v: TransformWire) -> Result<Self, Self::Error> {
        Self::new(v.decode_luts, v.matrix, v.encode_luts)
    }
}
impl Default for SdrColorTransform {
    fn default() -> Self {
        Self::identity()
    }
}
impl SdrColorTransform {
    pub fn new(
        decode_luts: [TransferCurve; 3],
        matrix: EncodedMatrix,
        encode_luts: [TransferCurve; 3],
    ) -> Result<Self, ColorError> {
        let result = Self {
            decode_luts,
            matrix,
            encode_luts,
        };
        result.validate()?;
        Ok(result)
    }
    pub fn validate(&self) -> Result<(), ColorError> {
        for curve in self.decode_luts.iter().chain(&self.encode_luts) {
            curve.validate()?;
        }
        validate_matrix(self.linear_matrix())
    }
    pub fn identity() -> Self {
        Self {
            decode_luts: identities(),
            matrix: [
                [MATRIX_SCALE, 0, 0],
                [0, MATRIX_SCALE, 0],
                [0, 0, MATRIX_SCALE],
            ],
            encode_luts: identities(),
        }
    }
    pub fn from_linear_matrix(matrix: LinearMatrix) -> Result<Self, ColorError> {
        Self::new(
            std::array::from_fn(|_| TransferCurve::srgb_decode()),
            encode_matrix(matrix)?,
            std::array::from_fn(|_| TransferCurve::srgb_encode()),
        )
    }
    pub fn decode_luts(&self) -> &[TransferCurve; 3] {
        &self.decode_luts
    }
    pub fn encode_luts(&self) -> &[TransferCurve; 3] {
        &self.encode_luts
    }
    pub fn matrix(&self) -> &EncodedMatrix {
        &self.matrix
    }
    pub fn linear_matrix(&self) -> LinearMatrix {
        self.matrix
            .map(|row| row.map(|c| f64::from(c) / f64::from(MATRIX_SCALE)))
    }
    pub fn shader_matrix(&self) -> [[f32; 3]; 3] {
        self.linear_matrix().map(|row| row.map(|c| c as f32))
    }
    pub fn is_identity(&self) -> bool {
        self.decode_luts.iter().all(TransferCurve::is_identity)
            && self.encode_luts.iter().all(TransferCurve::is_identity)
            && self.matrix
                == [
                    [MATRIX_SCALE, 0, 0],
                    [0, MATRIX_SCALE, 0],
                    [0, 0, MATRIX_SCALE],
                ]
    }
    pub fn apply_rgb(&self, rgb: [f32; 3]) -> Result<[f32; 3], ColorError> {
        if rgb.iter().any(|v| !v.is_finite()) {
            return Err(ColorError::InvalidSample);
        }
        let linear = std::array::from_fn(|i| self.decode_luts[i].sample_finite(f64::from(rgb[i])));
        Ok(self.apply_linear_rgb(linear)?.map(|v| v as f32))
    }
    /// Clips out-of-gamut values at the encode LUT boundary, never before the matrix.
    pub fn apply_linear_rgb(&self, rgb: [f64; 3]) -> Result<[f64; 3], ColorError> {
        if rgb.iter().any(|v| !v.is_finite() || v.abs() > 16.0) {
            return Err(ColorError::InvalidSample);
        }
        let transformed = matrix_vector(self.linear_matrix(), rgb);
        Ok(std::array::from_fn(|i| {
            self.encode_luts[i].sample_finite(transformed[i])
        }))
    }
    /// Unpremultiplies in encoded RGB before decoding and repremultiplies after encoding.
    pub fn apply_rgba(
        &self,
        rgba: [f32; 4],
        alpha_mode: AlphaMode,
    ) -> Result<[f32; 4], ColorError> {
        if rgba.iter().any(|v| !v.is_finite()) || !(0.0..=1.0).contains(&rgba[3]) {
            return Err(ColorError::InvalidSample);
        }
        let alpha = rgba[3];
        if alpha == 0.0 {
            return Ok([0.0; 4]);
        }
        let rgb = std::array::from_fn(|i| match alpha_mode {
            AlphaMode::Straight => rgba[i],
            AlphaMode::Premultiplied => {
                (f64::from(rgba[i]) / f64::from(alpha)).clamp(0.0, 1.0) as f32
            }
        });
        let mut out = self.apply_rgb(rgb)?;
        if alpha_mode == AlphaMode::Premultiplied {
            out = out.map(|v| v * alpha);
        }
        Ok([out[0], out[1], out[2], alpha])
    }
    /// Insert an adjustment in the decoded input's linear RGB space, before
    /// this transform's matrix and its sole clamp. For an output profile this
    /// is canonical linear sRGB: temperature belongs here, not in encoded gains.
    pub fn with_linear_adjustment(&self, adjustment: LinearMatrix) -> Result<Self, ColorError> {
        validate_matrix(adjustment)?;
        Self::new(
            self.decode_luts.clone(),
            encode_matrix(matrix_multiply(self.linear_matrix(), adjustment))?,
            self.encode_luts.clone(),
        )
    }
    /// Composes self then next only when intervening TRCs are identity and self's matrix cannot
    /// clip [0,1]^3. Folding general nonlinear matrix/TRC stages into one matrix is mathematically
    /// wrong and requires multiple stages or a 3D LUT.
    pub fn then(&self, next: &Self) -> Result<Self, ColorError> {
        if !self.encode_luts.iter().all(TransferCurve::is_identity)
            || !next.decode_luts.iter().all(TransferCurve::is_identity)
            || self
                .linear_matrix()
                .iter()
                .any(|r| r.iter().any(|&c| c < 0.0) || r.iter().sum::<f64>() > 1.0)
        {
            return Err(ColorError::UnsupportedComposition);
        }
        Self::new(
            self.decode_luts.clone(),
            encode_matrix(matrix_multiply(next.linear_matrix(), self.linear_matrix()))?,
            next.encode_luts.clone(),
        )
    }
    /// Formal inverse on samples for which neither direction clips. Strict
    /// full-range curve inverses are approximated as bounded LUTs; clipped
    /// gamut information is irrecoverable, and this is not a lossless inverse.
    pub fn inverse(&self) -> Result<Self, ColorError> {
        let curves = |curves: &[TransferCurve; 3]| -> Result<[TransferCurve; 3], ColorError> {
            Ok([
                curves[0].inverse()?,
                curves[1].inverse()?,
                curves[2].inverse()?,
            ])
        };
        Self::new(
            curves(&self.encode_luts)?,
            encode_matrix(invert_matrix(self.linear_matrix())?)?,
            curves(&self.decode_luts)?,
        )
    }
}
pub(super) fn identities() -> [TransferCurve; 3] {
    std::array::from_fn(|_| TransferCurve::identity())
}
pub(super) fn validate_matrix(m: LinearMatrix) -> Result<(), ColorError> {
    if m.iter()
        .flatten()
        .any(|v| !v.is_finite() || v.abs() > MAX_MATRIX_COEFFICIENT)
    {
        Err(ColorError::InvalidMatrix)
    } else {
        Ok(())
    }
}
pub fn encode_matrix(m: LinearMatrix) -> Result<EncodedMatrix, ColorError> {
    validate_matrix(m)?;
    Ok(m.map(|row| row.map(|c| (c * f64::from(MATRIX_SCALE)).round() as i32)))
}
pub(super) fn matrix_vector(m: LinearMatrix, v: [f64; 3]) -> [f64; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}
pub(super) fn matrix_multiply(a: LinearMatrix, b: LinearMatrix) -> LinearMatrix {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
}
pub fn invert_matrix(m: LinearMatrix) -> Result<LinearMatrix, ColorError> {
    validate_matrix(m)?;
    let [a, b, c] = m;
    let cross = |u: [f64; 3], v: [f64; 3]| {
        [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ]
    };
    let cof = [cross(b, c), cross(c, a), cross(a, b)];
    let det: f64 = (0..3).map(|i| a[i] * cof[0][i]).sum();
    if !det.is_finite() || det.abs() < 1e-8 {
        return Err(ColorError::NonInvertible);
    }
    let inverse = std::array::from_fn(|r| std::array::from_fn(|c| cof[c][r] / det));
    validate_matrix(inverse).map_err(|_| ColorError::NonInvertible)?;
    Ok(inverse)
}

pub(super) const D50: [f64; 3] = [0.9642, 1.0, 0.8249];
pub(super) const D65: [f64; 3] = [0.95047, 1.0, 1.08883];
pub(super) const SRGB_TO_XYZ: LinearMatrix = [
    [0.4124564, 0.3575761, 0.1804375],
    [0.2126729, 0.7151522, 0.0721750],
    [0.0193339, 0.1191920, 0.9503041],
];
const BRADFORD: LinearMatrix = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];
pub(super) fn adaptation(source: [f64; 3], target: [f64; 3]) -> Result<LinearMatrix, ColorError> {
    let s = matrix_vector(BRADFORD, source);
    let t = matrix_vector(BRADFORD, target);
    if s.iter().chain(&t).any(|v| !v.is_finite() || *v <= 0.001) {
        return Err(ColorError::InvalidWhitePoint);
    }
    let diagonal =
        std::array::from_fn(|r| std::array::from_fn(|c| if r == c { t[r] / s[r] } else { 0.0 }));
    let result = matrix_multiply(
        matrix_multiply(invert_matrix(BRADFORD)?, diagonal),
        BRADFORD,
    );
    validate_matrix(result)?;
    Ok(result)
}
/// Linear Bradford adaptation from sRGB D65 to CIE xy (Y=1), independent of brightness; preserves
/// reference-white Y (not per-pixel luminance), may clip out-of-gamut highlights, and claims no
/// physical accuracy. Compose via with_linear_adjustment.
pub fn white_point_xy(x: f64, y: f64) -> Result<LinearMatrix, ColorError> {
    if !x.is_finite()
        || !y.is_finite()
        || !(0.05..=0.75).contains(&x)
        || !(0.05..=0.75).contains(&y)
        || x + y >= 1.0
    {
        return Err(ColorError::InvalidWhitePoint);
    }
    let target = [x / y, 1.0, (1.0 - x - y) / y];
    let matrix = matrix_multiply(
        matrix_multiply(invert_matrix(SRGB_TO_XYZ)?, adaptation(D65, target)?),
        SRGB_TO_XYZ,
    );
    validate_matrix(matrix)?;
    Ok(matrix)
}
/// Planckian-locus CIE xy (1667..=25000 K, Kang et al. 2002); 6500 K here is not daylight D65.
pub fn temperature_white_point(kelvin: f64) -> Result<LinearMatrix, ColorError> {
    if !kelvin.is_finite() || !(1667.0..=25000.0).contains(&kelvin) {
        return Err(ColorError::InvalidWhitePoint);
    }
    let t = 1000.0 / kelvin;
    let x = if kelvin <= 4000.0 {
        -0.2661239 * t.powi(3) - 0.2343589 * t.powi(2) + 0.8776956 * t + 0.179910
    } else {
        -3.0258469 * t.powi(3) + 2.1070379 * t.powi(2) + 0.2226347 * t + 0.240390
    };
    let y = if kelvin <= 2222.0 {
        -1.1063814 * x.powi(3) - 1.34811020 * x.powi(2) + 2.18555832 * x - 0.20219683
    } else if kelvin <= 4000.0 {
        -0.9549476 * x.powi(3) - 1.37418593 * x.powi(2) + 2.09137015 * x - 0.16748867
    } else {
        3.0817580 * x.powi(3) - 5.87338670 * x.powi(2) + 3.75112997 * x - 0.37001483
    };
    white_point_xy(x, y)
}

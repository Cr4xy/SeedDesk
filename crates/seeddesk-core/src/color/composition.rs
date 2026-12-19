//! Independent scalar linear-light reference stages. No device or renderer I/O.
use super::description::{inverse_curve, inverse_sample, unit, working_pcs};
use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "PremulWire")]
pub struct LinearPremul {
    rgb: [f64; 3],
    alpha: f64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PremulWire {
    rgb: [f64; 3],
    alpha: f64,
}
impl TryFrom<PremulWire> for LinearPremul {
    type Error = ColorError;
    fn try_from(v: PremulWire) -> Result<Self, ColorError> {
        Self::new(v.rgb, v.alpha)
    }
}
impl LinearPremul {
    pub fn new(rgb: [f64; 3], alpha: f64) -> Result<Self, ColorError> {
        unit(alpha)?;
        if rgb.iter().any(|v| !v.is_finite()) {
            return Err(ColorError::InvalidSample);
        }
        if alpha == 0.0 && rgb != [0.0; 3] {
            return Err(ColorError::InvalidSample);
        }
        Ok(Self { rgb, alpha })
    }
    pub fn rgb(&self) -> [f64; 3] {
        self.rgb
    }
    pub fn alpha(&self) -> f64 {
        self.alpha
    }
    pub fn rgba(&self) -> [f64; 4] {
        [self.rgb[0], self.rgb[1], self.rgb[2], self.alpha]
    }
    /// Surface opacity is applied AFTER decoding, to RGB and alpha together.
    pub fn with_opacity(&self, opacity: f64) -> Result<Self, ColorError> {
        unit(opacity)?;
        Self::new(self.rgb.map(|v| v * opacity), self.alpha * opacity)
    }
    pub fn source_over(&self, destination: &Self) -> Result<Self, ColorError> {
        let remaining = 1.0 - self.alpha;
        Self::new(
            std::array::from_fn(|i| self.rgb[i] + destination.rgb[i] * remaining),
            self.alpha + destination.alpha * remaining,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "SourceWire", into = "SourceWire")]
pub struct SourceToWorking {
    description: SdrImageDescription,
    matrix: ColorMatrix,
    decode_trcs: [TransferCurve; 3],
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceWire {
    description: SdrImageDescription,
}
impl From<SourceToWorking> for SourceWire {
    fn from(v: SourceToWorking) -> Self {
        Self {
            description: v.description,
        }
    }
}
impl TryFrom<SourceWire> for SourceToWorking {
    type Error = ColorError;
    fn try_from(v: SourceWire) -> Result<Self, ColorError> {
        Self::new(&v.description)
    }
}

impl SourceToWorking {
    pub fn new(description: &SdrImageDescription) -> Result<Self, ColorError> {
        let canonical = description.matrix_trc();
        let matrix = ColorMatrix::from_linear(matrix_multiply(
            invert_matrix(working_pcs())?,
            canonical.device_to_d50().linear(),
        ))?;
        Ok(Self {
            description: description.clone(),
            matrix,
            decode_trcs: canonical.decode_trcs().clone(),
        })
    }
    pub fn description(&self) -> &SdrImageDescription {
        &self.description
    }
    pub fn matrix(&self) -> &ColorMatrix {
        &self.matrix
    }
    pub fn decode_trcs(&self) -> &[TransferCurve; 3] {
        &self.decode_trcs
    }
    /// Reject electrical values outside [0,1], whose meaning these normalized
    /// encodings do not define. The resulting WORKING values are never clipped.
    pub fn decode_rgb(&self, encoded: [f64; 3]) -> Result<[f64; 3], ColorError> {
        for v in encoded {
            unit(v)?;
        }
        let decoded = std::array::from_fn(|i| self.decode_trcs[i].sample_finite(encoded[i]));
        finite_rgb(matrix_vector(self.matrix.linear(), decoded))
    }
    /// Electrical premultiplied input is divided by intrinsic buffer alpha
    /// BEFORE the transfer function; alpha itself never receives a TRC.
    pub fn decode_to_working(
        &self,
        rgba: [f64; 4],
        mode: AlphaMode,
    ) -> Result<LinearPremul, ColorError> {
        unit(rgba[3])?;
        if rgba.iter().any(|v| !v.is_finite()) {
            return Err(ColorError::InvalidSample);
        }
        let alpha = rgba[3];
        if alpha == 0.0 {
            return LinearPremul::new([0.0; 3], 0.0);
        }
        let encoded = std::array::from_fn(|i| match mode {
            AlphaMode::Straight => rgba[i],
            AlphaMode::Premultiplied => rgba[i] / alpha,
        });
        LinearPremul::new(self.decode_rgb(encoded)?.map(|v| v * alpha), alpha)
    }
}
fn finite_rgb(rgb: [f64; 3]) -> Result<[f64; 3], ColorError> {
    if rgb.iter().all(|v| v.is_finite()) {
        Ok(rgb)
    } else {
        Err(ColorError::InvalidSample)
    }
}

/// Supported SDR neutral-axis chroma compression, not ICC perceptual LUT
/// evaluation, absolute colorimetry, black-point compensation or HDR mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SdrGamutMap {
    Perceptual,
}
impl SdrGamutMap {
    /// Leaves in-cube RGB unchanged; otherwise clamps toward destination Y n (native or D50 PCS,
    /// clamped to [0,1]) using max t in [0,1] keeping n+t*(RGB-n) in cube. At n=0/1 an outward
    /// component forces t=0 (white/black); signed Y weights stay signed.
    pub fn map(
        self,
        rgb: [f64; 3],
        description: &MatrixTrcDescription,
    ) -> Result<[f64; 3], ColorError> {
        self.map_with_weights(rgb, description.luminance_weights())
    }
    fn map_with_weights(self, rgb: [f64; 3], weights: [f64; 3]) -> Result<[f64; 3], ColorError> {
        finite_rgb(rgb)?;
        if rgb.iter().all(|v| (0.0..=1.0).contains(v)) {
            return Ok(rgb);
        }
        // Scale first to keep even finite extreme inputs from overflowing Y.
        let scale = rgb.iter().fold(1.0f64, |a, v| a.max(v.abs()));
        let normalized: f64 = (0..3).map(|i| weights[i] * (rgb[i] / scale)).sum();
        let n = (normalized * scale).clamp(0.0, 1.0);
        let mut t = 1.0f64;
        for v in rgb {
            let d = v - n;
            if d > 0.0 {
                t = t.min((1.0 - n) / d);
            } else if d < 0.0 {
                t = t.min(-n / d);
            }
        }
        finite_rgb(rgb.map(|v| (n + t * (v - n)).clamp(0.0, 1.0)))
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "DestinationWire", into = "DestinationWire")]
pub struct WorkingToDestination {
    description: SdrImageDescription,
    canonical: MatrixTrcDescription,
    // Exact deterministic cached f64 bits keep stage Eq without float equality.
    luminance_weights: [u64; 3],
    adjustment: ColorMatrix,
    matrix: ColorMatrix,
    encode_trcs: [TransferCurve; 3],
    gamut_map: SdrGamutMap,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DestinationWire {
    description: SdrImageDescription,
    adjustment: ColorMatrix,
    gamut_map: SdrGamutMap,
}
impl From<WorkingToDestination> for DestinationWire {
    fn from(v: WorkingToDestination) -> Self {
        Self {
            description: v.description,
            adjustment: v.adjustment,
            gamut_map: v.gamut_map,
        }
    }
}
impl TryFrom<DestinationWire> for WorkingToDestination {
    type Error = ColorError;
    fn try_from(v: DestinationWire) -> Result<Self, ColorError> {
        Self::new(&v.description, v.gamut_map)?.with_linear_adjustment(v.adjustment)
    }
}
impl WorkingToDestination {
    pub fn new(
        description: &SdrImageDescription,
        gamut_map: SdrGamutMap,
    ) -> Result<Self, ColorError> {
        let canonical = description.matrix_trc();
        let matrix = Self::combined_matrix(description, ColorMatrix::identity())?;
        let curves = canonical.decode_trcs();
        let encode_trcs = [
            inverse_curve(&curves[0])?,
            inverse_curve(&curves[1])?,
            inverse_curve(&curves[2])?,
        ];
        Ok(Self {
            description: description.clone(),
            luminance_weights: canonical.luminance_weights().map(f64::to_bits),
            canonical,
            adjustment: ColorMatrix::identity(),
            matrix,
            encode_trcs,
            gamut_map,
        })
    }
    /// Explicit working-linear adjustment. Off is ColorMatrix::identity(); a
    /// Planckian approximation at 6500 K is not Off. No calibration is included.
    pub fn with_linear_adjustment(&self, adjustment: ColorMatrix) -> Result<Self, ColorError> {
        let mut result = self.clone();
        result.matrix = Self::combined_matrix(&self.description, adjustment)?;
        result.adjustment = adjustment;
        Ok(result)
    }
    /// Validate and quantize the combined destination matrix without building
    /// inverse TRCs. Safe for bounded declaration ingress and state validation.
    pub fn combined_matrix(
        description: &SdrImageDescription,
        adjustment: ColorMatrix,
    ) -> Result<ColorMatrix, ColorError> {
        let canonical = description.matrix_trc();
        let base = matrix_multiply(
            invert_matrix(canonical.device_to_d50().linear())?,
            working_pcs(),
        );
        ColorMatrix::from_linear(matrix_multiply(base, adjustment.linear()))
    }
    pub fn description(&self) -> &SdrImageDescription {
        &self.description
    }
    pub fn matrix(&self) -> &ColorMatrix {
        &self.matrix
    }
    pub fn adjustment(&self) -> &ColorMatrix {
        &self.adjustment
    }
    /// Cached native-known (or D50 fallback) weights used by the scalar gamut map.
    pub fn luminance_weights(&self) -> [f64; 3] {
        self.luminance_weights.map(f64::from_bits)
    }
    pub fn encode_trcs(&self) -> &[TransferCurve; 3] {
        &self.encode_trcs
    }
    pub fn gamut_map(&self) -> SdrGamutMap {
        self.gamut_map
    }
    /// Plateau inverses are discontinuous: renderers needing this scalar result must invert the
    /// forward curve, not interpolate an inverse LUT.
    pub fn encode_linear_rgb(&self, rgb: [f64; 3]) -> Result<[f64; 3], ColorError> {
        finite_rgb(rgb)?;
        let destination = finite_rgb(matrix_vector(self.matrix.linear(), rgb))?;
        let mapped = self
            .gamut_map
            .map_with_weights(destination, self.luminance_weights.map(f64::from_bits))?;
        Ok(std::array::from_fn(|i| {
            inverse_sample(&self.canonical.decode_trcs()[i], mapped[i])
        }))
    }
}

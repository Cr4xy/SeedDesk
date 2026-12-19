//! Immutable normalized SDR encodings, independent of calibration and provenance.
//! Named encodings are nominal assumptions, never measurements of hardware.
use super::*;
use std::sync::OnceLock;

/// Row-major Q16.16 matrix acting on column RGB vectors. All ingress enforces
/// the existing absolute coefficient bound of 16; singular matrices are allowed
/// here (an adjustment can intentionally collapse a channel).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "MatrixWire")]
pub struct ColorMatrix {
    values: EncodedMatrix,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MatrixWire {
    values: EncodedMatrix,
}
impl TryFrom<MatrixWire> for ColorMatrix {
    type Error = ColorError;
    fn try_from(v: MatrixWire) -> Result<Self, ColorError> {
        Self::new(v.values)
    }
}
impl ColorMatrix {
    pub fn new(values: EncodedMatrix) -> Result<Self, ColorError> {
        let result = Self { values };
        validate_matrix(result.linear())?;
        Ok(result)
    }
    pub fn identity() -> Self {
        Self::from_linear(IDENTITY_MATRIX).unwrap()
    }
    pub fn from_linear(values: LinearMatrix) -> Result<Self, ColorError> {
        Self::new(encode_matrix(values)?)
    }
    pub fn values(&self) -> &EncodedMatrix {
        &self.values
    }
    pub fn linear(&self) -> LinearMatrix {
        self.values
            .map(|r| r.map(|v| f64::from(v) / f64::from(MATRIX_SCALE)))
    }
    pub fn shader_values(&self) -> [[f32; 3]; 3] {
        self.linear().map(|r| r.map(|v| v as f32))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SdrPrimaries {
    Srgb,
    DisplayP3,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SdrTransfer {
    CompoundPower24,
    Gamma22,
}
impl SdrTransfer {
    /// Analytic normalized reference. Finite values outside [0,1] are rejected.
    /// IEC 61966-2-1 compound power is distinct from a pure gamma 2.2.
    pub fn decode(self, encoded: f64) -> Result<f64, ColorError> {
        unit(encoded)?;
        Ok(match self {
            Self::CompoundPower24 => srgb_decode(encoded),
            Self::Gamma22 => encoded.powf(2.2),
        })
    }
    pub fn encode(self, linear: f64) -> Result<f64, ColorError> {
        unit(linear)?;
        Ok(match self {
            Self::CompoundPower24 => srgb_encode(linear),
            Self::Gamma22 => linear.powf(1.0 / 2.2),
        })
    }
}
pub(super) fn unit(v: f64) -> Result<(), ColorError> {
    if v.is_finite() && (0.0..=1.0).contains(&v) {
        Ok(())
    } else {
        Err(ColorError::InvalidSample)
    }
}

/// chad describes adaptation already applied to device_to_d50; native white comes only from chad.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "DescriptionWire")]
pub struct MatrixTrcDescription {
    device_to_d50: ColorMatrix,
    chromatic_adaptation: Option<ColorMatrix>,
    decode_trcs: [TransferCurve; 3],
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DescriptionWire {
    device_to_d50: ColorMatrix,
    chromatic_adaptation: Option<ColorMatrix>,
    decode_trcs: [TransferCurve; 3],
}
impl TryFrom<DescriptionWire> for MatrixTrcDescription {
    type Error = ColorError;
    fn try_from(v: DescriptionWire) -> Result<Self, ColorError> {
        Self::new(v.device_to_d50, v.chromatic_adaptation, v.decode_trcs)
    }
}
impl MatrixTrcDescription {
    pub fn new(
        device_to_d50: ColorMatrix,
        chromatic_adaptation: Option<ColorMatrix>,
        decode_trcs: [TransferCurve; 3],
    ) -> Result<Self, ColorError> {
        let inverse = invert_matrix(device_to_d50.linear())?;
        // Every accepted description must compile in BOTH directions within
        // the shared shader coefficient bounds, not fail later on a surface.
        validate_matrix(matrix_multiply(
            invert_matrix(working_pcs())?,
            device_to_d50.linear(),
        ))?;
        validate_matrix(matrix_multiply(inverse, working_pcs()))?;
        let white = matrix_vector(device_to_d50.linear(), [1.0; 3]);
        if (0..3).any(|i| (white[i] - D50[i]).abs() >= 0.005) {
            return Err(ColorError::InvalidWhitePoint);
        }
        if let Some(m) = chromatic_adaptation {
            let native = matrix_vector(invert_matrix(m.linear())?, D50);
            if native
                .iter()
                .any(|v| !v.is_finite() || *v <= 0.0 || *v > 16.0)
            {
                return Err(ColorError::InvalidWhitePoint);
            }
        }
        for curve in &decode_trcs {
            curve.validate()?;
            if curve.samples()[0] == *curve.samples().last().unwrap() {
                return Err(ColorError::InvalidCurve("constant device TRC"));
            }
        }
        Ok(Self {
            device_to_d50,
            chromatic_adaptation,
            decode_trcs,
        })
    }
    pub fn device_to_d50(&self) -> &ColorMatrix {
        &self.device_to_d50
    }
    pub fn chromatic_adaptation(&self) -> Option<&ColorMatrix> {
        self.chromatic_adaptation.as_ref()
    }
    pub fn native_white(&self) -> Option<[f64; 3]> {
        self.chromatic_adaptation
            .map(|m| matrix_vector(invert_matrix(m.linear()).expect("validated chad"), D50))
    }
    pub fn decode_trcs(&self) -> &[TransferCurve; 3] {
        &self.decode_trcs
    }
    /// Destination neutral-axis mapping weights: native Y when adaptation is
    /// known, D50 PCS Y otherwise, with the existing degenerate-row fallback.
    pub fn luminance_weights(&self) -> [f64; 3] {
        let native = match self.chromatic_adaptation {
            Some(m) => matrix_multiply(
                invert_matrix(m.linear()).expect("validated chad"),
                self.device_to_d50.linear(),
            ),
            None => self.device_to_d50.linear(),
        };
        let sum: f64 = native[1].iter().sum();
        // A nearly degenerate native Y row is possible only for unusual chad.
        // Fall back to the D50 PCS Y row (positive sum) rather than divide by zero.
        let row = if sum.is_finite() && sum > 1e-8 {
            native[1]
        } else {
            self.device_to_d50.linear()[1]
        };
        let sum: f64 = row.iter().sum();
        row.map(|v| v / sum)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SdrImageDescription {
    Named {
        primaries: SdrPrimaries,
        transfer: SdrTransfer,
    },
    MatrixTrc(MatrixTrcDescription),
}
impl SdrImageDescription {
    pub fn named(primaries: SdrPrimaries, transfer: SdrTransfer) -> Self {
        Self::Named {
            primaries,
            transfer,
        }
    }
    pub fn from_matrix_trc(description: MatrixTrcDescription) -> Self {
        Self::MatrixTrc(description)
    }
    pub fn as_matrix_trc(&self) -> Option<&MatrixTrcDescription> {
        match self {
            Self::MatrixTrc(v) => Some(v),
            _ => None,
        }
    }
    /// Return the canonical encoding (cheap Arc LUT clones). Named curves are
    /// sampled once per named pair; all stages and ICC information use this.
    pub fn matrix_trc(&self) -> MatrixTrcDescription {
        match self {
            Self::MatrixTrc(v) => v.clone(),
            Self::Named {
                primaries,
                transfer,
            } => {
                static NAMED: [OnceLock<MatrixTrcDescription>; 4] = [const { OnceLock::new() }; 4];
                let i = usize::from(*primaries == SdrPrimaries::DisplayP3) * 2
                    + usize::from(*transfer == SdrTransfer::Gamma22);
                NAMED[i]
                    .get_or_init(|| {
                        let native = match primaries {
                            SdrPrimaries::Srgb => SRGB_TO_XYZ,
                            // DCI-P3 primaries with D65 white (Display P3), not DCI white.
                            SdrPrimaries::DisplayP3 => [
                                [0.4865709486482162, 0.2656676931690931, 0.1982172852343625],
                                [0.2289745640697488, 0.6917385218365064, 0.079286914093745],
                                [0.0, 0.0451133818589026, 1.043944368900976],
                            ],
                        };
                        let chad = ColorMatrix::from_linear(adaptation(D65, D50).unwrap()).unwrap();
                        let matrix =
                            ColorMatrix::from_linear(matrix_multiply(chad.linear(), native))
                                .unwrap();
                        let curve = compile_curve(|x| transfer.decode(x).unwrap()).unwrap();
                        MatrixTrcDescription::new(
                            matrix,
                            Some(chad),
                            std::array::from_fn(|_| curve.clone()),
                        )
                        .unwrap()
                    })
                    .clone()
            }
        }
    }
    pub fn generated_icc(&self) -> Result<GeneratedIcc, ColorError> {
        icc_writer::generate(&self.matrix_trc())
    }
}

/// Lower generalized inverse: plateaus pick the first attaining x; out-of-range inputs saturate.
pub(super) fn inverse_sample(curve: &TransferCurve, y: f64) -> f64 {
    let s = curve.samples();
    let y = y.clamp(0.0, 1.0) * 65535.0;
    if y <= f64::from(s[0]) {
        return 0.0;
    }
    if y >= f64::from(*s.last().unwrap()) {
        return 1.0;
    }
    let hi = s.partition_point(|v| f64::from(*v) < y);
    let lo = hi - 1;
    (lo as f64 + (y - f64::from(s[lo])) / f64::from(s[hi] - s[lo])) / (s.len() - 1) as f64
}
pub(super) fn inverse_curve(curve: &TransferCurve) -> Result<TransferCurve, ColorError> {
    if curve.is_identity() {
        return Ok(TransferCurve::identity());
    }
    compile_curve(|y| inverse_sample(curve, y))
}

// Must not look up named descriptions here: constructor validation would reenter an initializing
// OnceLock.
pub(super) fn working_pcs() -> LinearMatrix {
    let chad = ColorMatrix::from_linear(adaptation(D65, D50).expect("D65 adaptation")).unwrap();
    ColorMatrix::from_linear(matrix_multiply(chad.linear(), SRGB_TO_XYZ))
        .unwrap()
        .linear()
}

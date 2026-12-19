use super::*;
use crate::color::{
    ColorError, ColorMatrix, SdrColorTransform, SdrGamutMap, SdrImageDescription, SdrPrimaries,
    SdrTransfer, TransferCurve, WorkingToDestination,
};
use anyhow::ensure;

/// Maximum simultaneous physical-output declarations, independent of the
/// number of outputs the broker happens to discover. Each transfer curve is
/// separately bounded by the shared color engine.
pub const MAX_OUTPUT_COLOR_DECLARATIONS: usize = 32;

/// Unadjusted means nominal sRGB with no adjustment/calibration; never bypasses linear-to-sRGB
/// encoding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "pipeline", rename_all = "snake_case", deny_unknown_fields)]
pub enum OutputColorPipelineIdentity {
    Unadjusted,
    Transform { fingerprint: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputColorUnavailableReason {
    UnsupportedRenderer,
    ResourceLimit,
    PreparationFailed,
    ApplicationFailed,
    StaleTarget,
    HardwareStateUnknown,
}

/// Broker observation, not a hardware capability or a generation declaration.
/// Presented is published only after a matching frame actually completes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "OutputColorObservationWire")]
pub struct OutputColorObservation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared: Option<OutputColorPipelineIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presented: Option<OutputColorPipelineIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<OutputColorUnavailableReason>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputColorObservationWire {
    #[serde(default)]
    prepared: Option<OutputColorPipelineIdentity>,
    #[serde(default)]
    presented: Option<OutputColorPipelineIdentity>,
    #[serde(default)]
    unavailable: Option<OutputColorUnavailableReason>,
}
impl TryFrom<OutputColorObservationWire> for OutputColorObservation {
    type Error = anyhow::Error;
    fn try_from(wire: OutputColorObservationWire) -> Result<Self> {
        let value = Self {
            prepared: wire.prepared,
            presented: wire.presented,
            unavailable: wire.unavailable,
        };
        value.validate()?;
        Ok(value)
    }
}

impl OutputColorObservation {
    pub fn validate(&self) -> Result<()> {
        for identity in self.prepared.iter().chain(&self.presented) {
            if let OutputColorPipelineIdentity::Transform { fingerprint } = identity {
                ensure!(
                    fingerprint.len() == 64
                        && fingerprint
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                    "invalid output color pipeline fingerprint"
                );
            }
        }
        ensure!(
            self.presented.is_none()
                || (self.presented == self.prepared && self.unavailable.is_none()),
            "presented color must match a prepared available pipeline"
        );
        ensure!(
            self.unavailable.is_none() || (self.prepared.is_none() && self.presented.is_none()),
            "unavailable color cannot claim prepared or presented resources"
        );
        Ok(())
    }
}

/// Descriptive provenance of a compiled profile; it conveys no filesystem
/// access and never authenticates either a monitor or the profile's contents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayColorProfileIdentity {
    /// SHA-256 of the complete imported profile, in lowercase hexadecimal.
    pub fingerprint: String,
    pub description: String,
}

/// Nominal physical SDR encoding (unadjusted device, unchanged by temperature) plus working-linear
/// adjustment and once-applied calibration; neither belongs to source/capture. Mirrors use separate
/// target/config, and cursor/overlay/scanout paths must preserve equivalence (never dropped by
/// effect budgets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "OutputColorDeclarationWire")]
pub struct OutputColorDeclaration {
    pub target: PhysicalOutputTarget,
    pub encoding: SdrImageDescription,
    pub linear_adjustment: ColorMatrix,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration: Option<[TransferCurve; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<DisplayColorProfileIdentity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputColorDeclarationWire {
    target: PhysicalOutputTarget,
    encoding: SdrImageDescription,
    linear_adjustment: ColorMatrix,
    #[serde(default)]
    calibration: Option<[TransferCurve; 3]>,
    #[serde(default)]
    profile: Option<DisplayColorProfileIdentity>,
}
impl TryFrom<OutputColorDeclarationWire> for OutputColorDeclaration {
    type Error = ColorError;
    fn try_from(wire: OutputColorDeclarationWire) -> std::result::Result<Self, ColorError> {
        let value = Self {
            target: wire.target,
            encoding: wire.encoding,
            linear_adjustment: wire.linear_adjustment,
            calibration: wire.calibration,
            profile: wire.profile,
        };
        value.validate_pixel_math()?;
        Ok(value)
    }
}

fn assumed_srgb() -> SdrImageDescription {
    SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24)
}
fn identity_calibration(curves: Option<&[TransferCurve; 3]>) -> bool {
    curves.is_none_or(|curves| curves.iter().all(TransferCurve::is_identity))
}
fn same_encoding(a: &SdrImageDescription, b: &SdrImageDescription) -> bool {
    if a == b {
        return true;
    }
    let a = a.matrix_trc();
    let b = b.matrix_trc();
    a.device_to_d50() == b.device_to_d50()
        && a.decode_trcs() == b.decode_trcs()
        && a.luminance_weights() == b.luminance_weights()
}

impl OutputColorDeclaration {
    fn validate_pixel_math(&self) -> std::result::Result<(), ColorError> {
        // No inverse TRCs are built during ordinary state validation.
        WorkingToDestination::combined_matrix(&self.encoding, self.linear_adjustment)?;
        if let Some(curves) = &self.calibration {
            for curve in curves {
                curve.validate()?;
            }
        }
        Ok(())
    }

    /// Cheap immutable pixel-configuration comparison, independent of custody
    /// and descriptive provenance. Curve Eq shares Arc storage on common reads.
    #[must_use]
    pub fn same_pixel_math(&self, other: &Self) -> bool {
        self.linear_adjustment == other.linear_adjustment
            && same_encoding(&self.encoding, &other.encoding)
            && (self.calibration == other.calibration
                || (identity_calibration(self.calibration.as_ref())
                    && identity_calibration(other.calibration.as_ref())))
    }

    /// Compute at config preparation only, never per frame or inventory read.
    #[must_use]
    pub fn pipeline_identity(&self) -> OutputColorPipelineIdentity {
        if self.is_identity() {
            return OutputColorPipelineIdentity::Unadjusted;
        }
        let mut hash = Sha256::new();
        hash.update(b"SeedDesk nominal physical SDR pipeline v2\0");
        let curves = |hash: &mut Sha256, curves: &[TransferCurve; 3]| {
            for curve in curves {
                hash.update((curve.samples().len() as u32).to_be_bytes());
                for sample in curve.samples() {
                    hash.update(sample.to_be_bytes());
                }
            }
        };
        let encoding = self.encoding.matrix_trc();
        for coefficient in encoding.device_to_d50().values().iter().flatten() {
            hash.update(coefficient.to_be_bytes());
        }
        curves(&mut hash, encoding.decode_trcs());
        for weight in encoding.luminance_weights() {
            hash.update(
                if weight == 0.0 { 0.0 } else { weight }
                    .to_bits()
                    .to_be_bytes(),
            );
        }
        for coefficient in self.linear_adjustment.values().iter().flatten() {
            hash.update(coefficient.to_be_bytes());
        }
        if identity_calibration(self.calibration.as_ref()) {
            curves(
                &mut hash,
                &std::array::from_fn(|_| TransferCurve::identity()),
            );
        } else {
            curves(
                &mut hash,
                self.calibration.as_ref().expect("nonidentity calibration"),
            );
        }
        OutputColorPipelineIdentity::Transform {
            fingerprint: crate::digest::hex(hash.finalize()),
        }
    }

    /// Permits legacy encoded-sRGB shader bypass only; linear output paths must still encode sRGB.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.linear_adjustment == ColorMatrix::identity()
            && same_encoding(&self.encoding, &assumed_srgb())
            && identity_calibration(self.calibration.as_ref())
    }

    /// Scalar reference using direct inverse TRCs (not uniform LUTs); cold path only.
    pub fn apply_linear_rgb(&self, rgb: [f64; 3]) -> std::result::Result<[f64; 3], ColorError> {
        let destination = WorkingToDestination::new(&self.encoding, SdrGamutMap::Perceptual)?
            .with_linear_adjustment(self.linear_adjustment)?;
        let mut device = destination.encode_linear_rgb(rgb)?;
        if let Some(curves) = &self.calibration {
            for (value, curve) in device.iter_mut().zip(curves) {
                *value = curve.sample(*value)?;
            }
        }
        Ok(device)
    }

    /// Compatibility compiler for legacy encoded-sRGB postpass; calibration remains external.
    /// Prepare and cache.
    pub fn legacy_transform(&self) -> std::result::Result<SdrColorTransform, ColorError> {
        if same_encoding(&self.encoding, &assumed_srgb()) {
            if self.linear_adjustment == ColorMatrix::identity() {
                return Ok(SdrColorTransform::identity());
            }
            return SdrColorTransform::from_linear_matrix(self.linear_adjustment.linear());
        }
        let destination = WorkingToDestination::new(&self.encoding, SdrGamutMap::Perceptual)?
            .with_linear_adjustment(self.linear_adjustment)?;
        let decode = assumed_srgb().matrix_trc().decode_trcs().clone();
        SdrColorTransform::new(
            decode,
            *destination.matrix().values(),
            destination.encode_trcs().clone(),
        )
    }

    /// Cold scalar reference for the legacy encoded-sRGB postpass only.
    pub fn apply_legacy_rgb(&self, rgb: [f32; 3]) -> std::result::Result<[f32; 3], ColorError> {
        let mut device = self.legacy_transform()?.apply_rgb(rgb)?;
        if let Some(curves) = &self.calibration {
            for (value, curve) in device.iter_mut().zip(curves) {
                *value = curve.sample(f64::from(*value))? as f32;
            }
        }
        Ok(device)
    }
}

/// Validates live output custody; stale declarations must be rejected, never retargeted.
pub fn validate_output_colors(
    declarations: &[OutputColorDeclaration],
    displays: &[DesktopDisplay],
) -> Result<()> {
    ensure!(
        declarations.len() <= MAX_OUTPUT_COLOR_DECLARATIONS,
        "desktop output color declarations exceed {MAX_OUTPUT_COLOR_DECLARATIONS} outputs"
    );
    for (index, declaration) in declarations.iter().enumerate() {
        ensure!(
            !declaration.target.name.is_empty()
                && declaration.target.name.len() <= 128
                && !declaration.target.name.chars().any(char::is_control),
            "output color declaration has an invalid output name"
        );
        ensure!(
            !declarations[..index]
                .iter()
                .any(|other| other.target.name == declaration.target.name),
            "desktop declares output color twice for one output"
        );
        ensure!(
            displays
                .iter()
                .filter(|display| declaration.target.matches_display(display))
                .count()
                == 1,
            "output color declaration does not name one current physical output"
        );
        declaration
            .validate_pixel_math()
            .context("invalid output color encoding or combined adjustment")?;
        if let Some(profile) = &declaration.profile {
            ensure!(
                profile.fingerprint.len() == 64
                    && profile
                        .fingerprint
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
                "output color profile has an invalid content fingerprint"
            );
            ensure!(
                profile.description.len() <= 256
                    && !profile.description.chars().any(char::is_control),
                "output color profile description exceeds its bounded text contract"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "output_color_tests.rs"]
mod tests;

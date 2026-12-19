//! Deliberately narrow ICC.1 matrix/TRC reader, not a general ICC engine.
//! Supported: v2/v4 RGB display (`mntr`) or color-space (`spac`) encodings,
//! XYZ PCS, r/g/b XYZ columns, curveType (identity/gamma/sampled) or v4
//! parametricCurveType functions 0..4. Metadata desc/mluc and optional vcgt
//! table form (1/3 channels, 8/16-bit) are read; vcgt formula form is rejected.
//! LUT transforms, device links, HDR cicp and other profile classes are rejected,
//! even when matrix tags also exist. Unknown ancillary tags are ignored only
//! after the entire directory and all tag ranges/reserved bytes are validated.
//! ICC.1:2022 sections 7, 9, 10, Annex E define the encoding and adaptation:
//! https://www.color.org/specifications/ICC.1-2022-05.pdf

use super::*;
use sha2::{Digest, Sha256};

pub const MAX_ICC_BYTES: usize = 4 * 1024 * 1024;
const MAX_TAGS: usize = 128;
const MAX_INPUT_CURVE_SAMPLES: usize = 16384;
const MAX_DESCRIPTION_BYTES: usize = 1024;
const WHITE_TOLERANCE: f64 = 0.005;

/// Excludes vcgt: calibration must be applied once after output encode, never on source conversion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ProfileWire")]
pub struct CompiledDisplayProfile {
    fingerprint: String,
    description: String,
    output_transform: SdrColorTransform,
    source_transform: SdrColorTransform,
    calibration: Option<[TransferCurve; 3]>,
    image_description: SdrImageDescription,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileWire {
    fingerprint: String,
    description: String,
    output_transform: SdrColorTransform,
    source_transform: SdrColorTransform,
    calibration: Option<[TransferCurve; 3]>,
    image_description: SdrImageDescription,
}
impl TryFrom<ProfileWire> for CompiledDisplayProfile {
    type Error = ColorError;
    fn try_from(v: ProfileWire) -> Result<Self, Self::Error> {
        let profile = Self {
            fingerprint: v.fingerprint,
            description: v.description,
            output_transform: v.output_transform,
            source_transform: v.source_transform,
            calibration: v.calibration,
            image_description: v.image_description,
        };
        let (source, output) = legacy_transforms(&profile.image_description)?;
        if profile.source_transform != source || profile.output_transform != output {
            return Err(malformed(
                "compiled stages disagree with canonical description",
            ));
        }
        profile.validate()?;
        Ok(profile)
    }
}
impl CompiledDisplayProfile {
    pub fn from_icc(bytes: &[u8]) -> Result<Self, ColorError> {
        compile(bytes)
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    pub fn description(&self) -> &str {
        &self.description
    }
    pub fn image_description(&self) -> &SdrImageDescription {
        &self.image_description
    }
    pub fn output_transform(&self) -> &SdrColorTransform {
        &self.output_transform
    }
    pub fn source_transform(&self) -> &SdrColorTransform {
        &self.source_transform
    }
    pub fn calibration(&self) -> Option<&[TransferCurve; 3]> {
        self.calibration.as_ref()
    }
    pub fn validate(&self) -> Result<(), ColorError> {
        if self.fingerprint.len() != 64
            || !self
                .fingerprint
                .bytes()
                .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
            || self.description.len() > MAX_DESCRIPTION_BYTES
            || self.description.chars().any(char::is_control)
        {
            return Err(ColorError::MalformedProfile(
                "invalid compiled profile identity or description",
            ));
        }
        self.output_transform.validate()?;
        self.source_transform.validate()?;
        if let Some(curves) = &self.calibration {
            for curve in curves {
                curve.validate()?;
            }
        }
        Ok(())
    }
}
#[derive(Clone, Copy)]
struct Tag {
    signature: [u8; 4],
    offset: usize,
    size: usize,
}
fn malformed(reason: &'static str) -> ColorError {
    ColorError::MalformedProfile(reason)
}
fn bytes_at(data: &[u8], offset: usize, size: usize) -> Result<&[u8], ColorError> {
    data.get(
        offset
            ..offset
                .checked_add(size)
                .ok_or_else(|| malformed("offset overflow"))?,
    )
    .ok_or_else(|| malformed("truncated data"))
}
fn u16_at(data: &[u8], off: usize) -> Result<u16, ColorError> {
    Ok(u16::from_be_bytes(
        bytes_at(data, off, 2)?.try_into().unwrap(),
    ))
}
fn u32_at(data: &[u8], off: usize) -> Result<u32, ColorError> {
    Ok(u32::from_be_bytes(
        bytes_at(data, off, 4)?.try_into().unwrap(),
    ))
}
fn sig(data: &[u8], off: usize) -> Result<[u8; 4], ColorError> {
    Ok(bytes_at(data, off, 4)?.try_into().unwrap())
}
fn fixed(data: &[u8], off: usize) -> Result<f64, ColorError> {
    Ok(f64::from(i32::from_be_bytes(
        bytes_at(data, off, 4)?.try_into().unwrap(),
    )) / 65536.0)
}
fn reserved(data: &[u8], off: usize, size: usize) -> Result<(), ColorError> {
    if bytes_at(data, off, size)?.iter().any(|&b| b != 0) {
        Err(malformed("nonzero reserved bytes"))
    } else {
        Ok(())
    }
}
fn tag_length(data: &[u8], expected: usize) -> Result<(), ColorError> {
    // ICC length excludes alignment pad; tolerate at most three zero pad bytes
    // for older writers that include them, never hidden trailing tag content.
    if data.len() < expected
        || data.len() > expected + 3
        || data[expected..].iter().any(|&b| b != 0)
    {
        Err(malformed("incorrect tag length"))
    } else {
        Ok(())
    }
}
fn directory(data: &[u8]) -> Result<(u8, Vec<Tag>), ColorError> {
    if data.len() < 132 || data.len() > MAX_ICC_BYTES || u32_at(data, 0)? as usize != data.len() {
        return Err(malformed("invalid profile size"));
    }
    if sig(data, 36)? != *b"acsp" {
        return Err(malformed("missing ICC signature"));
    }
    let version = data[8];
    if ![2, 4].contains(&version) || data[9] >> 4 > 4 {
        return Err(ColorError::UnsupportedProfile(
            "only ICC v2 and v4 are supported",
        ));
    }
    reserved(data, 10, 2)?;
    reserved(data, 100, 28)?;
    if ![*b"mntr", *b"spac"].contains(&sig(data, 12)?) {
        return Err(ColorError::UnsupportedProfile(
            "only display and RGB color-space matrix profiles are supported",
        ));
    }
    if sig(data, 16)? != *b"RGB " || sig(data, 20)? != *b"XYZ " {
        return Err(ColorError::UnsupportedProfile(
            "an RGB profile with XYZ connection space is required",
        ));
    }
    if u32_at(data, 64)? > 3 {
        return Err(malformed("invalid rendering intent"));
    }
    let illuminant = [fixed(data, 68)?, fixed(data, 72)?, fixed(data, 76)?];
    if !near(illuminant, D50) {
        return Err(ColorError::UnsupportedProfile(
            "the ICC connection-space illuminant must be D50",
        ));
    }
    let count = u32_at(data, 128)? as usize;
    if count == 0 || count > MAX_TAGS {
        return Err(malformed("invalid tag count"));
    }
    let end = 132 + count * 12;
    bytes_at(data, 0, end)?;
    let mut tags: Vec<Tag> = Vec::with_capacity(count);
    for i in 0..count {
        let off = 132 + i * 12;
        let tag = Tag {
            signature: sig(data, off)?,
            offset: u32_at(data, off + 4)? as usize,
            size: u32_at(data, off + 8)? as usize,
        };
        if tag.offset < end || !tag.offset.is_multiple_of(4) || tag.size < 8 {
            return Err(malformed("invalid tag offset or size"));
        }
        let payload = bytes_at(data, tag.offset, tag.size)?;
        reserved(payload, 4, 4)?;
        for other in &tags {
            if other.signature == tag.signature {
                return Err(malformed("duplicate tag signature"));
            }
            if tag.offset < other.offset + other.size
                && other.offset < tag.offset + tag.size
                && (tag.offset != other.offset || tag.size != other.size)
            {
                return Err(malformed("partially overlapping tags"));
            }
        }
        let transform_prefix = &tag.signature[..3];
        if [b"A2B", b"B2A", b"D2B", b"B2D"]
            .iter()
            .any(|p| transform_prefix == p.as_slice())
            || [*b"mft1", *b"mft2", *b"mAB ", *b"mBA ", *b"mpet"].contains(&sig(payload, 0)?)
            || tag.signature == *b"cicp"
        {
            return Err(ColorError::UnsupportedProfile(
                "LUT, multi-process and HDR transforms are not supported",
            ));
        }
        tags.push(tag);
    }
    Ok((version, tags))
}
fn get<'a>(data: &'a [u8], tags: &[Tag], signature: [u8; 4]) -> Option<&'a [u8]> {
    tags.iter()
        .find(|t| t.signature == signature)
        .map(|t| &data[t.offset..t.offset + t.size])
}
fn required<'a>(data: &'a [u8], tags: &[Tag], signature: [u8; 4]) -> Result<&'a [u8], ColorError> {
    get(data, tags, signature)
        .ok_or_else(|| malformed("missing matrix, transfer curve or white-point tag"))
}
fn xyz(data: &[u8]) -> Result<[f64; 3], ColorError> {
    if sig(data, 0)? != *b"XYZ " {
        return Err(malformed("expected XYZ tag type"));
    }
    tag_length(data, 20)?;
    let value = [fixed(data, 8)?, fixed(data, 12)?, fixed(data, 16)?];
    if value.iter().any(|v| v.abs() > 16.0) {
        return Err(malformed("XYZ values outside supported bounds"));
    }
    Ok(value)
}
fn near(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() < WHITE_TOLERANCE)
}
fn compile(data: &[u8]) -> Result<CompiledDisplayProfile, ColorError> {
    let (version, tags) = directory(data)?;
    let white = xyz(required(data, &tags, *b"wtpt")?)?;
    if white[0] <= 0.0 || white[2] <= 0.0 || (white[1] - 1.0).abs() > WHITE_TOLERANCE {
        return Err(malformed("invalid media white point"));
    }
    let columns = [
        xyz(required(data, &tags, *b"rXYZ")?)?,
        xyz(required(data, &tags, *b"gXYZ")?)?,
        xyz(required(data, &tags, *b"bXYZ")?)?,
    ];
    let mut device_to_pcs: LinearMatrix =
        std::array::from_fn(|r| std::array::from_fn(|c| columns[c][r]));
    let matrix_white = matrix_vector(device_to_pcs, [1.0; 3]);
    let chad = get(data, &tags, *b"chad");
    let mut known_adaptation = None;
    if let Some(chad) = chad {
        if sig(chad, 0)? != *b"sf32" {
            return Err(malformed("expected chromatic-adaptation matrix"));
        }
        tag_length(chad, 44)?;
        let mut m = [[0.0; 3]; 3];
        for (r, row) in m.iter_mut().enumerate() {
            for (c, value) in row.iter_mut().enumerate() {
                *value = fixed(chad, 8 + 4 * (r * 3 + c))?;
            }
        }
        let native_white = matrix_vector(invert_matrix(m)?, D50);
        known_adaptation = Some(ColorMatrix::from_linear(m)?);
        if native_white.iter().any(|v| !v.is_finite() || *v <= 0.0) {
            return Err(malformed("invalid adaptation white point"));
        }
        // chad records the adaptation ALREADY applied to matrix columns. Applying
        // it a second time would tint even a properly adapted sRGB profile.
        if !near(matrix_white, D50) {
            return Err(ColorError::UnsupportedProfile(
                "adapted matrix columns must sum to D50",
            ));
        }
    } else if !near(matrix_white, D50) {
        // Legacy v2 writers may store native-white columns and wtpt; only adapt when v2 and both
        // match.
        if version != 2 || !near(matrix_white, white) {
            return Err(ColorError::UnsupportedProfile(
                "ambiguous or unadapted profile white point",
            ));
        }
        let adaptation = ColorMatrix::from_linear(adaptation(white, D50)?)?;
        device_to_pcs = matrix_multiply(adaptation.linear(), device_to_pcs);
        known_adaptation = Some(adaptation);
    }
    if version == 4 && !near(white, D50) {
        return Err(ColorError::UnsupportedProfile(
            "v4 media white point must be D50",
        ));
    }
    let mut decoded = Vec::with_capacity(3);
    for signature in [*b"rTRC", *b"gTRC", *b"bTRC"] {
        let curve = ToneCurve::parse(required(data, &tags, signature)?, version)?;
        curve.validate()?;
        decoded.push(curve.compile()?);
    }
    // Canonicalize once BEFORE deriving any render stage. This deliberately
    // moves inverse compilation to the bounded forward UNORM16 representation.
    let image_description = SdrImageDescription::from_matrix_trc(MatrixTrcDescription::new(
        ColorMatrix::from_linear(device_to_pcs)?,
        known_adaptation,
        decoded.try_into().unwrap(),
    )?);
    let (source_transform, output_transform) = legacy_transforms(&image_description)?;
    let description = match get(data, &tags, *b"desc") {
        Some(v) => description(v)?,
        None => "RGB matrix/TRC profile".to_owned(),
    };
    let calibration = get(data, &tags, *b"vcgt").map(calibration).transpose()?;
    let profile = CompiledDisplayProfile {
        fingerprint: crate::digest::hex(Sha256::digest(data)),
        description,
        output_transform,
        source_transform,
        calibration,
        image_description,
    };
    profile.validate()?;
    Ok(profile)
}

// Preserve the legacy encoded/clamped transform API while sharing the SAME
// canonical matrix/TRCs as the unclipped scalar stages and information writer.
fn legacy_transforms(
    description: &SdrImageDescription,
) -> Result<(SdrColorTransform, SdrColorTransform), ColorError> {
    let source = SourceToWorking::new(description)?;
    let destination = WorkingToDestination::new(description, SdrGamutMap::Perceptual)?;
    Ok((
        SdrColorTransform::new(
            source.decode_trcs().clone(),
            *source.matrix().values(),
            std::array::from_fn(|_| TransferCurve::srgb_encode()),
        )?,
        SdrColorTransform::new(
            std::array::from_fn(|_| TransferCurve::srgb_decode()),
            *destination.matrix().values(),
            destination.encode_trcs().clone(),
        )?,
    ))
}

enum ToneCurve {
    Identity,
    Gamma(f64),
    Sampled(Vec<f64>),
    Parametric(u16, [f64; 7]),
}
impl ToneCurve {
    fn parse(data: &[u8], version: u8) -> Result<Self, ColorError> {
        match sig(data, 0)? {
            tag if tag == *b"curv" => {
                let count = u32_at(data, 8)? as usize;
                if count > MAX_INPUT_CURVE_SAMPLES {
                    return Err(ColorError::UnsupportedProfile(
                        "too many transfer curve samples",
                    ));
                }
                tag_length(data, 12 + count * 2)?;
                match count {
                    0 => Ok(Self::Identity),
                    1 => Ok(Self::Gamma(f64::from(u16_at(data, 12)?) / 256.0)),
                    _ => Ok(Self::Sampled(
                        (0..count)
                            .map(|i| u16_at(data, 12 + i * 2).map(|v| f64::from(v) / 65535.0))
                            .collect::<Result<_, _>>()?,
                    )),
                }
            }
            tag if tag == *b"para" && version == 4 => {
                let kind = u16_at(data, 8)?;
                reserved(data, 10, 2)?;
                let count = match kind {
                    0 => 1,
                    1 => 3,
                    2 => 4,
                    3 => 5,
                    4 => 7,
                    _ => {
                        return Err(ColorError::UnsupportedProfile(
                            "unknown parametric transfer function",
                        ))
                    }
                };
                tag_length(data, 12 + 4 * count)?;
                let mut p = [0.0; 7];
                for (i, param) in p.iter_mut().take(count).enumerate() {
                    *param = fixed(data, 12 + 4 * i)?;
                }
                Ok(Self::Parametric(kind, p))
            }
            _ => Err(ColorError::UnsupportedProfile(
                "unsupported transfer curve encoding",
            )),
        }
    }
    fn evaluate(&self, x: f64) -> f64 {
        match self {
            Self::Identity => x,
            Self::Gamma(g) => x.powf(*g),
            Self::Sampled(s) => {
                let pos = x * (s.len() - 1) as f64;
                let i = pos.floor() as usize;
                let a = s[i];
                a + (s[(i + 1).min(s.len() - 1)] - a) * (pos - i as f64)
            }
            Self::Parametric(kind, p) => {
                let [g, a, b, c, d, e, f] = *p;
                match kind {
                    0 => x.powf(g),
                    1 => {
                        if x >= -b / a {
                            (a * x + b).max(0.0).powf(g)
                        } else {
                            0.0
                        }
                    }
                    2 => {
                        if x >= -b / a {
                            (a * x + b).max(0.0).powf(g) + c
                        } else {
                            c
                        }
                    }
                    3 => {
                        if x >= d {
                            (a * x + b).max(0.0).powf(g)
                        } else {
                            c * x
                        }
                    }
                    4 => {
                        if x >= d {
                            (a * x + b).max(0.0).powf(g) + e
                        } else {
                            c * x + f
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
    fn validate(&self) -> Result<(), ColorError> {
        match self {
            Self::Gamma(g) | Self::Parametric(0, [g, ..]) if !(0.1..=10.0).contains(g) => {
                return Err(malformed("invalid curve exponent"))
            }
            Self::Sampled(s) if s.windows(2).any(|p| p[0] > p[1]) => {
                return Err(malformed("transfer curve is not monotone"))
            }
            Self::Parametric(kind, p) if *kind > 0 => {
                let [g, a, b, c, d, e, f] = *p;
                if p.iter().any(|v| !v.is_finite() || v.abs() > 16.0)
                    || !(0.1..=10.0).contains(&g)
                    || a <= 0.0
                {
                    return Err(malformed("invalid parametric curve parameters"));
                }
                if *kind >= 3 {
                    if !(0.0..=1.0).contains(&d) || c < 0.0 || a * d + b < -1e-12 {
                        return Err(malformed("undefined parametric curve branch"));
                    }
                    let lower = c * d + if *kind == 4 { f } else { 0.0 };
                    let upper = (a * d + b).max(0.0).powf(g) + if *kind == 4 { e } else { 0.0 };
                    // Only continuous branch joins (to fixed-point precision)
                    // are compiled; otherwise uniform LUTs can conceal a jump.
                    if (upper - lower).abs() > 0.0001 {
                        return Err(ColorError::UnsupportedProfile(
                            "discontinuous parametric transfer curve",
                        ));
                    }
                }
            }
            _ => {}
        }
        let mut last = -1.0;
        for i in 0..=MAX_INPUT_CURVE_SAMPLES {
            let y = self.evaluate(i as f64 / MAX_INPUT_CURVE_SAMPLES as f64);
            if !y.is_finite() || y.abs() > 16.0 || y.clamp(0.0, 1.0) + 1e-12 < last {
                return Err(malformed(
                    "nonfinite, unbounded or decreasing transfer function",
                ));
            }
            last = y.clamp(0.0, 1.0);
        }
        if self.evaluate(1.0).clamp(0.0, 1.0) <= self.evaluate(0.0).clamp(0.0, 1.0) {
            return Err(malformed("constant transfer curve"));
        }
        Ok(())
    }
    fn compile(&self) -> Result<TransferCurve, ColorError> {
        if matches!(self, Self::Identity) {
            return Ok(TransferCurve::identity());
        }
        if let Self::Sampled(samples) = self {
            if samples.len() <= MAX_CURVE_SAMPLES {
                return TransferCurve::new(
                    samples
                        .iter()
                        .map(|v| (v * 65535.0).round() as u16)
                        .collect(),
                );
            }
        }
        compile_curve(|x| self.evaluate(x).clamp(0.0, 1.0))
    }
}
fn clean_description(text: String) -> Result<String, ColorError> {
    let text: String = text
        .trim_end_matches('\0')
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if text.len() > MAX_DESCRIPTION_BYTES {
        return Err(malformed("description is too long"));
    }
    Ok(text)
}
fn description(data: &[u8]) -> Result<String, ColorError> {
    match sig(data, 0)? {
        tag if tag == *b"desc" => {
            let count = u32_at(data, 8)? as usize;
            if count == 0 || count > MAX_DESCRIPTION_BYTES {
                return Err(malformed("invalid description length"));
            }
            let ascii = bytes_at(data, 12, count)?;
            if ascii.last() != Some(&0) || !ascii.is_ascii() {
                return Err(malformed("invalid ASCII description"));
            }
            let unicode_count = u32_at(data, 12 + count + 4)? as usize;
            if unicode_count > MAX_DESCRIPTION_BYTES {
                return Err(malformed("invalid Unicode description length"));
            }
            let script = 12 + count + 8 + 2 * unicode_count;
            tag_length(data, script + 70)?;
            if data[script + 2] > 67 {
                return Err(malformed("invalid script description length"));
            }
            // Validate the optional Unicode field even when ASCII is selected.
            let unicode = bytes_at(data, 12 + count + 8, 2 * unicode_count)?;
            String::from_utf16(
                &unicode
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| u16::from_be_bytes([p[0], p[1]]))
                    .collect::<Vec<_>>(),
            )
            .map_err(|_| malformed("invalid Unicode description"))?;
            clean_description(String::from_utf8(ascii[..count - 1].to_vec()).unwrap())
        }
        tag if tag == *b"mluc" => {
            let count = u32_at(data, 8)? as usize;
            let record = u32_at(data, 12)? as usize;
            if count == 0 || count > 32 || record != 12 {
                return Err(malformed("invalid localized description table"));
            }
            let end = 16 + count * record;
            bytes_at(data, 0, end)?;
            let mut selected = None;
            let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(count);
            for i in 0..count {
                let off = 16 + i * record;
                let len = u32_at(data, off + 4)? as usize;
                let start = u32_at(data, off + 8)? as usize;
                if !len.is_multiple_of(2) || len > 2 * MAX_DESCRIPTION_BYTES || start < end {
                    return Err(malformed("invalid localized text range"));
                }
                let value = bytes_at(data, start, len)?;
                for &(other, size) in &ranges {
                    if start < other + size
                        && other < start + len
                        && (start != other || len != size)
                    {
                        return Err(malformed("overlapping localized strings"));
                    }
                }
                ranges.push((start, len));
                let text = String::from_utf16(
                    &value
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|p| u16::from_be_bytes([p[0], p[1]]))
                        .collect::<Vec<_>>(),
                )
                .map_err(|_| malformed("invalid localized Unicode text"))?;
                let text = clean_description(text)?;
                if selected.is_none() || bytes_at(data, off, 4)? == b"enUS" {
                    selected = Some(text);
                }
            }
            Ok(selected.unwrap())
        }
        _ => Err(ColorError::UnsupportedProfile(
            "unsupported profile description encoding",
        )),
    }
}
fn calibration(data: &[u8]) -> Result<[TransferCurve; 3], ColorError> {
    if sig(data, 0)? != *b"vcgt" || u32_at(data, 8)? != 0 {
        return Err(ColorError::UnsupportedProfile(
            "only table-based video-card calibration is supported",
        ));
    }
    let channels = u16_at(data, 12)? as usize;
    let entries = u16_at(data, 14)? as usize;
    let width = u16_at(data, 16)? as usize;
    if ![1, 3].contains(&channels)
        || !(2..=MAX_CURVE_SAMPLES).contains(&entries)
        || ![1, 2].contains(&width)
    {
        return Err(ColorError::UnsupportedProfile(
            "unsupported calibration table dimensions",
        ));
    }
    tag_length(data, 18 + channels * entries * width)?;
    let mut curves = Vec::with_capacity(channels);
    for channel in 0..channels {
        let mut samples = Vec::with_capacity(entries);
        for i in 0..entries {
            let off = 18 + (channel * entries + i) * width;
            samples.push(if width == 1 {
                u16::from(data[off]) * 257
            } else {
                u16_at(data, off)?
            });
        }
        curves.push(TransferCurve::new(samples)?);
    }
    Ok(std::array::from_fn(|i| {
        curves[if channels == 1 { 0 } else { i }].clone()
    }))
}

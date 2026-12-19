//! Original deterministic ICC v4.4 matrix/TRC information, ICC.1:2022 §§7–10.
//! Only canonical encoding data is emitted. No original tags, source identity,
//! calibration, luminance claims or software white-point adjustments are copied.
use super::*;

pub const MAX_GENERATED_ICC_BYTES: usize = 32 * 1024;
/// Immutable bounded payload for a later sealed descriptor. No file I/O here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeneratedIcc {
    bytes: Arc<[u8]>,
}
impl GeneratedIcc {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}
fn xyz(values: [i32; 3]) -> Vec<u8> {
    let mut bytes = b"XYZ \0\0\0\0".to_vec();
    for value in values {
        bytes.extend(value.to_be_bytes());
    }
    bytes
}
fn mluc(text: &str) -> Vec<u8> {
    let mut bytes = b"mluc\0\0\0\0".to_vec();
    bytes.extend(1u32.to_be_bytes());
    bytes.extend(12u32.to_be_bytes());
    bytes.extend(b"enUS");
    bytes.extend((text.len() as u32 * 2).to_be_bytes());
    bytes.extend(28u32.to_be_bytes());
    for c in text.encode_utf16() {
        bytes.extend(c.to_be_bytes());
    }
    bytes
}
pub(super) fn generate(description: &MatrixTrcDescription) -> Result<GeneratedIcc, ColorError> {
    let matrix = description.device_to_d50().values();
    let mut tags = Vec::with_capacity(10);
    tags.push((*b"desc", mluc("SeedDesk nominal SDR encoding")));
    tags.push((
        *b"cprt",
        mluc("Copyright (c) 2026 Brotcrunsher and SeedDesk contributors. MIT license."),
    ));
    tags.push((*b"wtpt", xyz(D50.map(|v| (v * 65536.0).round() as i32))));
    for (i, name) in [*b"rXYZ", *b"gXYZ", *b"bXYZ"].into_iter().enumerate() {
        tags.push((name, xyz(std::array::from_fn(|r| matrix[r][i]))));
    }
    for (curve, name) in description
        .decode_trcs()
        .iter()
        .zip([*b"rTRC", *b"gTRC", *b"bTRC"])
    {
        let mut bytes = b"curv\0\0\0\0".to_vec();
        bytes.extend((curve.samples().len() as u32).to_be_bytes());
        for value in curve.samples() {
            bytes.extend(value.to_be_bytes());
        }
        tags.push((name, bytes));
    }
    if let Some(chad) = description.chromatic_adaptation() {
        let mut bytes = b"sf32\0\0\0\0".to_vec();
        for value in chad.values().iter().flatten() {
            bytes.extend(value.to_be_bytes());
        }
        tags.push((*b"chad", bytes));
    }
    let mut bytes = vec![0; 132 + tags.len() * 12];
    bytes[8..12].copy_from_slice(&[4, 0x40, 0, 0]);
    bytes[12..16].copy_from_slice(b"mntr");
    bytes[16..20].copy_from_slice(b"RGB ");
    bytes[20..24].copy_from_slice(b"XYZ ");
    // Fixed valid creation date makes output independent of clocks and hosts.
    for (i, value) in [2026u16, 1, 1, 0, 0, 0].into_iter().enumerate() {
        bytes[24 + i * 2..26 + i * 2].copy_from_slice(&value.to_be_bytes());
    }
    bytes[36..40].copy_from_slice(b"acsp");
    bytes[64..68].copy_from_slice(&1u32.to_be_bytes()); // matrix relative colorimetry
    for (i, value) in D50.into_iter().enumerate() {
        bytes[68 + i * 4..72 + i * 4]
            .copy_from_slice(&((value * 65536.0).round() as i32).to_be_bytes());
    }
    bytes[80..84].copy_from_slice(b"SDsk");
    // Header ID deliberately zero: never impersonate the imported profile ID.
    bytes[128..132].copy_from_slice(&(tags.len() as u32).to_be_bytes());
    for (i, (name, payload)) in tags.into_iter().enumerate() {
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        let start = bytes.len() as u32;
        let size = payload.len() as u32;
        let entry = 132 + i * 12;
        bytes[entry..entry + 4].copy_from_slice(&name);
        bytes[entry + 4..entry + 8].copy_from_slice(&start.to_be_bytes());
        bytes[entry + 8..entry + 12].copy_from_slice(&size.to_be_bytes());
        bytes.extend(payload);
    }
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    if bytes.len() > MAX_GENERATED_ICC_BYTES {
        return Err(ColorError::MalformedProfile(
            "generated information exceeds bound",
        ));
    }
    let size = bytes.len() as u32;
    bytes[..4].copy_from_slice(&size.to_be_bytes());
    let reparsed = CompiledDisplayProfile::from_icc(&bytes)?;
    if reparsed.image_description().matrix_trc() != *description {
        return Err(ColorError::MalformedProfile(
            "generated information changed encoding",
        ));
    }
    Ok(GeneratedIcc {
        bytes: bytes.into(),
    })
}

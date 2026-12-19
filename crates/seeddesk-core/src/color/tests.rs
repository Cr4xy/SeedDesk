use super::*;
use sha2::{Digest, Sha256};

#[track_caller]
pub(super) fn close(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{actual} != {expected}, tolerance {tolerance}"
    );
}
#[track_caller]
pub(super) fn close_rgb(actual: [f32; 3], expected: [f32; 3], tolerance: f64) {
    for i in 0..3 {
        close(f64::from(actual[i]), f64::from(expected[i]), tolerance);
    }
}
pub(super) fn fixed(value: f64) -> [u8; 4] {
    ((value * 65536.0).round() as i32).to_be_bytes()
}
fn xyz_tag(value: [f64; 3]) -> Vec<u8> {
    let mut v = b"XYZ \0\0\0\0".to_vec();
    for n in value {
        v.extend(fixed(n));
    }
    v
}
fn curve(samples: &[u16]) -> Vec<u8> {
    let mut v = b"curv\0\0\0\0".to_vec();
    v.extend((samples.len() as u32).to_be_bytes());
    for n in samples {
        v.extend(n.to_be_bytes());
    }
    v
}
pub(super) fn parametric(kind: u16, parameters: &[f64]) -> Vec<u8> {
    let mut v = b"para\0\0\0\0".to_vec();
    v.extend(kind.to_be_bytes());
    v.extend([0, 0]);
    for &p in parameters {
        v.extend(fixed(p));
    }
    v
}
fn description(text: &str) -> Vec<u8> {
    let mut v = b"desc\0\0\0\0".to_vec();
    v.extend((text.len() as u32 + 1).to_be_bytes());
    v.extend(text.as_bytes());
    v.push(0);
    v.extend([0; 78]);
    v
}
fn localized(text: &str) -> Vec<u8> {
    let mut v = b"mluc\0\0\0\0".to_vec();
    v.extend(1u32.to_be_bytes());
    v.extend(12u32.to_be_bytes());
    v.extend(b"enUS");
    let utf16: Vec<_> = text.encode_utf16().collect();
    v.extend((utf16.len() as u32 * 2).to_be_bytes());
    v.extend(28u32.to_be_bytes());
    for u in utf16 {
        v.extend(u.to_be_bytes());
    }
    v
}
fn calibration(channels: u16, width: u16) -> Vec<u8> {
    let mut v = b"vcgt\0\0\0\0".to_vec();
    v.extend(0u32.to_be_bytes());
    v.extend(channels.to_be_bytes());
    v.extend(3u16.to_be_bytes());
    v.extend(width.to_be_bytes());
    for _ in 0..channels {
        if width == 1 {
            v.extend([0, 64, 255]);
        } else {
            for n in [0u16, 16384, 65535] {
                v.extend(n.to_be_bytes());
            }
        }
    }
    v
}
// Original generated fixtures: no imported profile or licensed binary data.
fn fixture(version: u8, trc: Vec<u8>, native_v2: bool, extras: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    let matrix = if native_v2 {
        SRGB_TO_XYZ
    } else {
        matrix_multiply(adaptation(D65, D50).unwrap(), SRGB_TO_XYZ)
    };
    let mut tags = Vec::new();
    for (i, name) in [*b"rXYZ", *b"gXYZ", *b"bXYZ"].into_iter().enumerate() {
        tags.push((name, xyz_tag(std::array::from_fn(|r| matrix[r][i]))));
    }
    for name in [*b"rTRC", *b"gTRC", *b"bTRC"] {
        tags.push((name, trc.clone()));
    }
    tags.push((*b"wtpt", xyz_tag(if native_v2 { D65 } else { D50 })));
    if !extras.iter().any(|(s, _)| s == b"desc") {
        tags.push((*b"desc", description("SeedDesk original fixture")));
    }
    tags.extend(extras);
    assemble(version, tags)
}
pub(super) fn assemble_with_header(mut v: Vec<u8>, tags: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    v.truncate(128);
    v.resize(132 + 12 * tags.len(), 0);
    v[128..132].copy_from_slice(&(tags.len() as u32).to_be_bytes());
    for (i, (name, payload)) in tags.into_iter().enumerate() {
        while !v.len().is_multiple_of(4) {
            v.push(0);
        }
        let off = v.len() as u32;
        let len = payload.len() as u32;
        let entry = 132 + 12 * i;
        v[entry..entry + 4].copy_from_slice(&name);
        v[entry + 4..entry + 8].copy_from_slice(&off.to_be_bytes());
        v[entry + 8..entry + 12].copy_from_slice(&len.to_be_bytes());
        v.extend(payload);
    }
    while !v.len().is_multiple_of(4) {
        v.push(0);
    }
    let len = v.len() as u32;
    v[..4].copy_from_slice(&len.to_be_bytes());
    v
}
fn assemble(version: u8, tags: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    let mut v = vec![0; 128];
    v[8] = version;
    v[9] = 0x20;
    v[12..16].copy_from_slice(b"mntr");
    v[16..20].copy_from_slice(b"RGB ");
    v[20..24].copy_from_slice(b"XYZ ");
    v[36..40].copy_from_slice(b"acsp");
    for (i, w) in D50.into_iter().enumerate() {
        v[68 + i * 4..72 + i * 4].copy_from_slice(&fixed(w));
    }
    assemble_with_header(v, tags)
}
#[track_caller]
fn profile(
    version: u8,
    trc: Vec<u8>,
    native_v2: bool,
    extras: Vec<([u8; 4], Vec<u8>)>,
) -> CompiledDisplayProfile {
    CompiledDisplayProfile::from_icc(&fixture(version, trc, native_v2, extras)).unwrap()
}
#[track_caller]
pub(super) fn roundtrip_value<T>(value: &T)
where
    T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert_eq!(
        *value,
        serde_json::from_value(serde_json::to_value(value).unwrap()).unwrap()
    );
}
fn srgb_parametric() -> Vec<u8> {
    parametric(3, &[2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045])
}
fn offset(v: &[u8], index: usize) -> usize {
    u32::from_be_bytes(v[136 + 12 * index..140 + 12 * index].try_into().unwrap()) as usize
}

#[test]
fn identity_and_srgb_reference_vectors() {
    let identity = SdrColorTransform::identity();
    assert!(identity.is_identity());
    for rgb in [[0.0; 3], [1.0; 3], [0.2, 0.5, 0.8]] {
        assert_eq!(identity.apply_rgb(rgb).unwrap(), rgb);
    }
    close(srgb_decode(0.04045), 0.0031308049535603713, 1e-14);
    close(srgb_decode(0.5), 0.21404114048223255, 1e-14);
    close(srgb_encode(0.21404114048223255), 0.5, 1e-14);
    let decode = TransferCurve::srgb_decode();
    let encode = TransferCurve::srgb_encode();
    for x in [0.0, 0.003, 0.02, 0.04045, 0.5, 1.0] {
        close(decode.sample(x).unwrap(), srgb_decode(x), 0.00001);
    }
    for x in [0.0, 0.003, 0.02, 0.5, 1.0] {
        close(encode.sample(x).unwrap(), srgb_encode(x), 0.00005);
    }
    let roundtrip = SdrColorTransform::from_linear_matrix(IDENTITY_MATRIX).unwrap();
    for i in 0..=1000 {
        let x = i as f32 / 1000.0;
        close_rgb(roundtrip.apply_rgb([x; 3]).unwrap(), [x; 3], 0.0002);
    }
}
#[test]
fn lut_semantics_and_strict_validation() {
    let c = TransferCurve::new(vec![0, 16384, 65535]).unwrap();
    close(c.sample(0.25).unwrap(), 8192.0 / 65535.0, 1e-12);
    assert_eq!(c.sample(-1.0).unwrap(), 0.0);
    assert_eq!(c.sample(2.0).unwrap(), 1.0);
    assert!(TransferCurve::new(vec![0]).is_err());
    assert!(TransferCurve::new(vec![0; MAX_CURVE_SAMPLES + 1]).is_err());
    assert!(TransferCurve::new(vec![0, 5, 4]).is_err());
    assert!(c.sample(f64::NAN).is_err());
    assert!(c.sample(f64::INFINITY).is_err());
    let json = serde_json::to_string(&c).unwrap();
    assert_eq!(serde_json::from_str::<TransferCurve>(&json).unwrap(), c);
    for invalid in [
        "{\"samples\":[0,65536]}",
        "{\"samples\":[0,1.5]}",
        "{\"samples\":[0,10,9]}",
        "{\"samples\":[0,65535],\"unknown\":1}",
    ] {
        assert!(serde_json::from_str::<TransferCurve>(invalid).is_err());
    }
    let too_many = serde_json::json!({"samples":vec![0;MAX_CURVE_SAMPLES+1]});
    assert!(serde_json::from_value::<TransferCurve>(too_many).is_err());
    assert!(TransferCurve::new(vec![0, 0, 65535])
        .unwrap()
        .inverse()
        .is_err());
    assert!(TransferCurve::new(vec![1, 65535])
        .unwrap()
        .inverse()
        .is_err());
}
#[test]
fn fixed_matrix_validation_inverse_and_composition() {
    let m = [[0.8, 0.1, 0.0], [0.0, 0.75, 0.05], [0.0, 0.0, 0.9]];
    let inv = invert_matrix(m).unwrap();
    let product = matrix_multiply(m, inv);
    for r in 0..3 {
        for c in 0..3 {
            close(product[r][c], IDENTITY_MATRIX[r][c], 1e-12);
        }
    }
    assert!(invert_matrix([[0.0; 3]; 3]).is_err());
    assert!(invert_matrix([[1e-9, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]).is_err());
    for bad in [f64::NAN, f64::INFINITY, 16.01] {
        let mut m = IDENTITY_MATRIX;
        m[0][0] = bad;
        assert!(encode_matrix(m).is_err());
    }
    let first =
        SdrColorTransform::new(identities(), encode_matrix(m).unwrap(), identities()).unwrap();
    let second = SdrColorTransform::new(
        identities(),
        encode_matrix([[0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.5]]).unwrap(),
        identities(),
    )
    .unwrap();
    let combined = first.then(&second).unwrap();
    let rgb = [0.3, 0.4, 0.5];
    close_rgb(
        combined.apply_rgb(rgb).unwrap(),
        second.apply_rgb(first.apply_rgb(rgb).unwrap()).unwrap(),
        0.00003,
    );
    let inverse = first.inverse().unwrap();
    close_rgb(
        inverse.apply_rgb(first.apply_rgb(rgb).unwrap()).unwrap(),
        rgb,
        0.00003,
    );
    let nonlinear = SdrColorTransform::from_linear_matrix(IDENTITY_MATRIX).unwrap();
    assert!(nonlinear.then(&nonlinear).is_err());
    let clip = SdrColorTransform::new(
        identities(),
        encode_matrix([[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]).unwrap(),
        identities(),
    )
    .unwrap();
    assert!(clip.then(&second).is_err());
    assert_eq!(
        first,
        serde_json::from_str(&serde_json::to_string(&first).unwrap()).unwrap()
    );
    let mut wire = serde_json::to_value(&first).unwrap();
    wire["matrix"][0][0] = serde_json::json!(i32::MAX);
    assert!(serde_json::from_value::<SdrColorTransform>(wire).is_err());
}
#[test]
fn alpha_and_linear_light_adjustment() {
    let tint =
        SdrColorTransform::from_linear_matrix([[0.5, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.25]])
            .unwrap();
    let opaque = tint
        .apply_rgba([0.5, 0.7, 1.0, 1.0], AlphaMode::Straight)
        .unwrap();
    close(
        f64::from(opaque[0]),
        srgb_encode(0.5 * srgb_decode(0.5)),
        0.0001,
    );
    close(f64::from(opaque[2]), srgb_encode(0.25), 0.0001);
    let straight = tint
        .apply_rgba([0.5, 0.7, 1.0, 0.25], AlphaMode::Straight)
        .unwrap();
    assert_eq!(straight[3], 0.25);
    for i in 0..3 {
        assert_eq!(straight[i], opaque[i]);
    }
    let premultiplied = tint
        .apply_rgba([0.125, 0.175, 0.25, 0.25], AlphaMode::Premultiplied)
        .unwrap();
    for i in 0..3 {
        close(
            f64::from(premultiplied[i]),
            f64::from(opaque[i]) * 0.25,
            1e-7,
        );
    }
    assert_eq!(premultiplied[3], 0.25);
    for mode in [AlphaMode::Straight, AlphaMode::Premultiplied] {
        assert_eq!(
            tint.apply_rgba([1.0, 0.5, 0.3, 0.0], mode).unwrap(),
            [0.0; 4]
        );
    }
    assert!(tint
        .apply_rgba([0.0, 0.0, 0.0, -0.1], AlphaMode::Straight)
        .is_err());
    assert!(tint.apply_rgb([f32::NAN, 0.0, 0.0]).is_err());
    assert!(tint.apply_linear_rgb([f64::INFINITY, 0.0, 0.0]).is_err());
    // Tiny nonzero alpha must not create infinities during unpremultiplication.
    assert!(tint
        .apply_rgba([1.0, 0.0, 0.0, f32::MIN_POSITIVE], AlphaMode::Premultiplied)
        .unwrap()
        .iter()
        .all(|v| v.is_finite()));
}
#[test]
fn desired_white_point_is_linear_and_independent_of_brightness() {
    let sum = D65.iter().sum::<f64>();
    let neutral = white_point_xy(D65[0] / sum, D65[1] / sum).unwrap();
    for r in 0..3 {
        for c in 0..3 {
            close(neutral[r][c], IDENTITY_MATRIX[r][c], 1e-6);
        }
    }
    let warm = temperature_white_point(3000.0).unwrap();
    let white = matrix_vector(warm, [1.0; 3]);
    assert!(white[0] > white[1] && white[1] > white[2]);
    let xyz = matrix_vector(SRGB_TO_XYZ, white);
    close(xyz[1], 1.0, 1e-6);
    for k in [1667.0, 2222.0, 4000.0, 6500.0, 25000.0] {
        assert!(temperature_white_point(k).is_ok());
    }
    for k in [0.0, 1666.0, 25001.0, f64::NAN] {
        assert!(temperature_white_point(k).is_err());
    }
    assert!(white_point_xy(0.6, 0.6).is_err());
    assert!(white_point_xy(f64::INFINITY, 0.3).is_err());
    let output = SdrColorTransform::from_linear_matrix(IDENTITY_MATRIX)
        .unwrap()
        .with_linear_adjustment(warm)
        .unwrap();
    assert_eq!(output.matrix(), &encode_matrix(warm).unwrap());
}
#[test]
fn matrix_profiles_v2_v4_and_source_conversion() {
    let v4 = profile(4, srgb_parametric(), false, vec![]);
    let native = profile(2, curve(&[]), true, vec![]);
    let adapted = profile(2, curve(&[]), false, vec![]);
    for rgb in [[0.0; 3], [1.0; 3], [0.3, 0.5, 0.7]] {
        close_rgb(v4.output_transform().apply_rgb(rgb).unwrap(), rgb, 0.0003);
        close_rgb(v4.source_transform().apply_rgb(rgb).unwrap(), rgb, 0.0003);
        close_rgb(
            native.output_transform().apply_rgb(rgb).unwrap(),
            rgb.map(|v| srgb_decode(f64::from(v)) as f32),
            0.0001,
        );
        close_rgb(
            native.output_transform().apply_rgb(rgb).unwrap(),
            adapted.output_transform().apply_rgb(rgb).unwrap(),
            0.0001,
        );
        close_rgb(
            native.source_transform().apply_rgb(rgb).unwrap(),
            rgb.map(|v| srgb_encode(f64::from(v)) as f32),
            0.0001,
        );
    }
    assert_eq!(v4.description(), "SeedDesk original fixture");
    assert!(v4.calibration().is_none());
    assert_eq!(
        v4,
        serde_json::from_str(&serde_json::to_string(&v4).unwrap()).unwrap()
    );
    let mut wire = serde_json::to_value(&v4).unwrap();
    wire["fingerprint"] = serde_json::json!("bad");
    assert!(serde_json::from_value::<CompiledDisplayProfile>(wire).is_err());
}
#[test]
fn profile_curve_encodings_and_generalized_inverse() {
    for (kind, p) in [
        (0, vec![2.2]),
        (1, vec![2.2, 1.0, 0.0]),
        (2, vec![2.2, 1.0, 0.0, 0.0]),
        (3, vec![2.2, 1.0, 0.0, 0.0, 0.0]),
        (4, vec![2.2, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ] {
        let p = profile(4, parametric(kind, &p), false, vec![]);
        close_rgb(
            p.source_transform().apply_rgb([0.5; 3]).unwrap(),
            [srgb_encode(0.5f64.powf(2.2)) as f32; 3],
            0.0001,
        );
        close_rgb(
            p.output_transform().apply_rgb([0.5; 3]).unwrap(),
            [srgb_decode(0.5).powf(1.0 / 2.2) as f32; 3],
            0.0001,
        );
    }
    let gamma = profile(2, curve(&[512]), false, vec![]);
    close_rgb(
        gamma.source_transform().apply_rgb([0.5; 3]).unwrap(),
        [srgb_encode(0.25) as f32; 3],
        0.0001,
    );
    let sampled = profile(2, curve(&[0, 16384, 65535]), false, vec![]);
    close_rgb(
        sampled.source_transform().apply_rgb([0.5; 3]).unwrap(),
        [srgb_encode(16384.0 / 65535.0) as f32; 3],
        0.0002,
    );
    // Valid noninjective ICC curves have an explicitly approximate lower inverse.
    let plateau = profile(2, curve(&[0, 0, 65535]), false, vec![]);
    assert_eq!(
        plateau.output_transform().apply_rgb([0.0; 3]).unwrap(),
        [0.0; 3]
    );
}
#[test]
fn calibration_and_chad_are_never_baked_in_twice() {
    let base = profile(4, srgb_parametric(), false, vec![]);
    let mut chad = b"sf32\0\0\0\0".to_vec();
    for row in adaptation(D65, D50).unwrap() {
        for n in row {
            chad.extend(fixed(n));
        }
    }
    for (channels, width) in [(1, 1), (3, 2)] {
        let p = profile(
            4,
            srgb_parametric(),
            false,
            vec![
                (*b"chad", chad.clone()),
                (*b"vcgt", calibration(channels, width)),
            ],
        );
        assert_eq!(p.output_transform(), base.output_transform());
        assert_eq!(p.source_transform(), base.source_transform());
        let c = p.calibration().unwrap();
        close(
            c[0].sample(0.5).unwrap(),
            if width == 1 {
                64.0 / 255.0
            } else {
                16384.0 / 65535.0
            },
            1e-9,
        );
        assert_eq!(c[0], c[2]);
    }
}
#[test]
fn descriptions_and_content_fingerprints() {
    let a = fixture(
        4,
        curve(&[]),
        false,
        vec![(*b"desc", localized("Generated α profile"))],
    );
    let p = CompiledDisplayProfile::from_icc(&a).unwrap();
    assert_eq!(p.description(), "Generated α profile");
    assert_eq!(p.fingerprint(), crate::digest::hex(Sha256::digest(&a)));
    let b = fixture(
        4,
        curve(&[]),
        false,
        vec![(*b"desc", localized("Generated β profile"))],
    );
    let q = CompiledDisplayProfile::from_icc(&b).unwrap();
    assert_ne!(p.fingerprint(), q.fingerprint());
    assert_eq!(p.output_transform(), q.output_transform());
    let mut c = a.clone();
    c[84] = 1;
    let r = CompiledDisplayProfile::from_icc(&c).unwrap();
    assert_ne!(p.fingerprint(), r.fingerprint());
}
#[test]
fn reject_malformed_size_offsets_overlap_truncation_and_duplicates() {
    let base = fixture(4, srgb_parametric(), false, vec![]);
    for len in [0, 1, 127, 131, base.len() - 1] {
        assert!(CompiledDisplayProfile::from_icc(&base[..len]).is_err());
    }
    for off in [0u32, 128, 132, u32::MAX] {
        let mut v = base.clone();
        v[136..140].copy_from_slice(&off.to_be_bytes());
        assert!(CompiledDisplayProfile::from_icc(&v).is_err());
    }
    for (range, bytes) in [
        (0..4, 0u32.to_be_bytes()),
        (140..144, u32::MAX.to_be_bytes()),
        (148..152, (offset(&base, 0) as u32 + 4).to_be_bytes()),
        (144..148, *b"rXYZ"),
        (128..132, u32::MAX.to_be_bytes()),
    ] {
        let mut v = base.clone();
        v[range].copy_from_slice(&bytes);
        assert!(CompiledDisplayProfile::from_icc(&v).is_err());
    }
    let mut v = base.clone();
    let off = offset(&v, 0);
    v[off + 4] = 1;
    assert!(CompiledDisplayProfile::from_icc(&v).is_err());
    // Exact shared payloads are legal; partial overlap is not.
    let mut shared = base.clone();
    let r = shared[172..180].to_vec();
    shared[184..192].copy_from_slice(&r);
    shared[196..204].copy_from_slice(&r);
    assert!(CompiledDisplayProfile::from_icc(&shared).is_ok());
}
#[test]
fn reject_explicit_unsupported_profiles_and_bad_curve_parameters() {
    let base = fixture(4, curve(&[]), false, vec![]);
    for (off, value) in [
        (12, *b"link"),
        (12, *b"prtr"),
        (12, *b"scnr"),
        (16, *b"CMYK"),
        (16, *b"GRAY"),
        (20, *b"Lab "),
    ] {
        let mut b = base.clone();
        b[off..off + 4].copy_from_slice(&value);
        assert!(matches!(
            CompiledDisplayProfile::from_icc(&b),
            Err(ColorError::UnsupportedProfile(_))
        ));
    }
    for bad in [
        curve(&[0, 50000, 30000]),
        curve(&[0, 0]),
        parametric(0, &[0.0]),
        parametric(0, &[11.0]),
        parametric(3, &[2.2, 1.0, -0.5, 0.1, 0.1]),
        parametric(3, &[2.2, 1.0, 0.0, 0.0, 0.5]),
        parametric(7, &[1.0]),
    ] {
        assert!(CompiledDisplayProfile::from_icc(&fixture(4, bad, false, vec![])).is_err());
    }
    for name in [*b"A2B0", *b"B2A0", *b"D2B0", *b"cicp"] {
        assert!(matches!(
            CompiledDisplayProfile::from_icc(&fixture(
                4,
                curve(&[]),
                false,
                vec![(name, b"text\0\0\0\0".to_vec())]
            )),
            Err(ColorError::UnsupportedProfile(_))
        ));
    }
    let mut v = base.clone();
    v[8] = 5;
    assert!(CompiledDisplayProfile::from_icc(&v).is_err());
    let mut vcgt = calibration(1, 2);
    vcgt[8..12].copy_from_slice(&1u32.to_be_bytes());
    assert!(CompiledDisplayProfile::from_icc(&fixture(
        4,
        curve(&[]),
        false,
        vec![(*b"vcgt", vcgt)]
    ))
    .is_err());
    let mut v = base.clone();
    let off = offset(&v, 0);
    v[off + 8..off + 12].copy_from_slice(&fixed(20.0));
    assert!(CompiledDisplayProfile::from_icc(&v).is_err());
}
#[test]
fn reject_malformed_descriptions_and_calibration() {
    let mut d = localized("test");
    d[24..28].copy_from_slice(&0u32.to_be_bytes());
    assert!(
        CompiledDisplayProfile::from_icc(&fixture(4, curve(&[]), false, vec![(*b"desc", d)]))
            .is_err()
    );
    let mut d = localized("test");
    d[28..30].copy_from_slice(&0xd800u16.to_be_bytes());
    assert!(
        CompiledDisplayProfile::from_icc(&fixture(4, curve(&[]), false, vec![(*b"desc", d)]))
            .is_err()
    );
    let mut d = description("test");
    d[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(
        CompiledDisplayProfile::from_icc(&fixture(4, curve(&[]), false, vec![(*b"desc", d)]))
            .is_err()
    );
    let mut c = calibration(1, 2);
    c[20..22].copy_from_slice(&65535u16.to_be_bytes());
    c[22..24].copy_from_slice(&0u16.to_be_bytes());
    assert!(
        CompiledDisplayProfile::from_icc(&fixture(4, curve(&[]), false, vec![(*b"vcgt", c)]))
            .is_err()
    );
}

#[test]
fn finite_reference_functions_and_original_curve_inversion() {
    assert!(srgb_to_linear(f64::NAN).is_err());
    assert!(linear_to_srgb(f64::INFINITY).is_err());
    close(srgb_to_linear(0.5).unwrap(), 0.21404114048223255, 1e-14);
    close(linear_to_srgb(0.25).unwrap(), 0.5370987304831942, 1e-14);
    let curve = TransferCurve::srgb_decode();
    let inverse = curve.inverse().unwrap();
    for x in [0.1, 0.3, 0.6, 0.9] {
        close(inverse.sample(curve.sample(x).unwrap()).unwrap(), x, 0.0002);
    }
}
#[test]
fn reject_white_ambiguity_missing_tags_and_truncated_payloads() {
    let v4_native = fixture(4, curve(&[]), true, vec![]);
    assert!(CompiledDisplayProfile::from_icc(&v4_native).is_err());
    let mut bad = fixture(2, curve(&[]), true, vec![]);
    let white_offset = offset(&bad, 6);
    bad[white_offset + 8..white_offset + 12].copy_from_slice(&fixed(0.5));
    assert!(CompiledDisplayProfile::from_icc(&bad).is_err());
    let base = fixture(4, srgb_parametric(), false, vec![]);
    for index in 0..7 {
        let mut bad = base.clone();
        bad[132 + index * 12..136 + index * 12].copy_from_slice(b"none");
        assert!(CompiledDisplayProfile::from_icc(&bad).is_err());
        let mut bad = base.clone();
        bad[140 + index * 12..144 + index * 12].copy_from_slice(&8u32.to_be_bytes());
        assert!(CompiledDisplayProfile::from_icc(&bad).is_err());
    }
    // Color-space RGB matrix/TRC encoding uses the same declared conversion.
    let mut color_space = base;
    color_space[12..16].copy_from_slice(b"spac");
    assert!(CompiledDisplayProfile::from_icc(&color_space).is_ok());
}

#[test]
fn immutable_curve_clones_share_storage_and_preserve_wire_format() {
    let original = TransferCurve::new(vec![0, 10000, 65535]).unwrap();
    let cloned = original.clone();
    assert!(std::sync::Arc::ptr_eq(&original.samples, &cloned.samples));
    assert_eq!(original, cloned);
    assert_eq!(original.samples(), [0, 10000, 65535]);
    assert_eq!(
        serde_json::to_string(&original).unwrap(),
        "{\"samples\":[0,10000,65535]}"
    );
    let decoded: TransferCurve = serde_json::from_str("{\"samples\":[0,10000,65535]}").unwrap();
    assert!(!std::sync::Arc::ptr_eq(&original.samples, &decoded.samples));
    assert_eq!(original, decoded); // Content equality remains valid across processes.
    let distinct = TransferCurve::new(vec![0, 10001, 65535]).unwrap();
    assert_ne!(original, distinct);
    assert!(serde_json::from_str::<TransferCurve>("{\"samples\":[0,10,9]}").is_err());
    drop(original);
    assert_eq!(cloned.samples(), [0, 10000, 65535]);
    assert!(cloned.validate().is_ok());
}
#[test]
fn transform_and_profile_clones_share_all_compiled_resources() {
    let profile = profile(
        4,
        srgb_parametric(),
        false,
        vec![(*b"vcgt", calibration(3, 2))],
    );
    let clone = profile.clone();
    assert_eq!(profile, clone);
    for (a, b) in [
        (profile.output_transform(), clone.output_transform()),
        (profile.source_transform(), clone.source_transform()),
    ] {
        for (x, y) in a
            .decode_luts()
            .iter()
            .chain(a.encode_luts())
            .zip(b.decode_luts().iter().chain(b.encode_luts()))
        {
            assert!(std::sync::Arc::ptr_eq(&x.samples, &y.samples));
        }
    }
    for (a, b) in profile
        .calibration()
        .unwrap()
        .iter()
        .zip(clone.calibration().unwrap())
    {
        assert!(std::sync::Arc::ptr_eq(&a.samples, &b.samples));
    }
    let bytes = serde_json::to_vec(&profile).unwrap();
    let restored: CompiledDisplayProfile = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(profile, restored);
    assert_eq!(bytes, serde_json::to_vec(&restored).unwrap());
}

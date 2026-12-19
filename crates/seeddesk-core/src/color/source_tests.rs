//! Deterministic numerical and wire contracts for the independent linear path.
use super::tests::{
    assemble_with_header as assemble, close as near, fixed, parametric, roundtrip_value,
};
use super::*;
use serde_json::json;

#[track_caller]
fn rgb(a: [f64; 3], b: [f64; 3], e: f64) {
    for i in 0..3 {
        near(a[i], b[i], e);
    }
}
fn named(p: SdrPrimaries) -> SdrImageDescription {
    SdrImageDescription::named(p, SdrTransfer::CompoundPower24)
}
fn srgb() -> SdrImageDescription {
    named(SdrPrimaries::Srgb)
}
fn source() -> SourceToWorking {
    SourceToWorking::new(&srgb()).unwrap()
}
fn destination() -> WorkingToDestination {
    WorkingToDestination::new(&srgb(), SdrGamutMap::Perceptual).unwrap()
}
#[track_caller]
fn srgb_with_trcs(curves: [TransferCurve; 3], adapted: bool) -> SdrImageDescription {
    let base = srgb().matrix_trc();
    SdrImageDescription::from_matrix_trc(
        MatrixTrcDescription::new(
            *base.device_to_d50(),
            adapted
                .then(|| base.chromatic_adaptation().copied())
                .flatten(),
            curves,
        )
        .unwrap(),
    )
}
fn set_xyz(payload: &mut [u8], values: [f64; 3]) {
    for (i, v) in values.into_iter().enumerate() {
        payload[8 + i * 4..12 + i * 4].copy_from_slice(&fixed(v));
    }
}
#[track_caller]
fn assert_shared_trcs(a: &[TransferCurve; 3], b: &[TransferCurve; 3]) {
    for i in 0..3 {
        assert!(Arc::ptr_eq(&a[i].samples, &b[i].samples));
    }
}

#[test]
fn named_transfer_breakpoints_and_gamma_are_distinct() {
    let s = SdrTransfer::CompoundPower24;
    near(s.decode(0.04045).unwrap(), 0.0031308049535603713, 1e-16);
    near(s.decode(0.040450001).unwrap(), 0.003130807361788874, 1e-15);
    near(s.decode(0.5).unwrap(), 0.21404114048223255, 1e-15);
    near(s.encode(0.0031308).unwrap(), 0.040449936, 1e-15);
    near(s.encode(0.003130801).unwrap(), 0.04044992018576637, 1e-14);
    near(
        SdrTransfer::Gamma22.decode(0.5).unwrap(),
        0.217637640824031,
        1e-15,
    );
    assert!((SdrTransfer::Gamma22.decode(0.04).unwrap() - s.decode(0.04).unwrap()).abs() > 0.002);
    for v in [-0.001, 1.001, f64::NAN, f64::INFINITY] {
        assert!(s.decode(v).is_err());
        assert!(s.encode(v).is_err());
    }
}
#[test]
fn matrix_orientation_bounds_equality_and_serde_validation() {
    let m = ColorMatrix::from_linear([[1.0, 2.0, 3.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 1.0]]).unwrap();
    assert_eq!(
        matrix_vector(m.linear(), [0.1, 0.2, 0.3]),
        [1.4, 0.2, 0.19999999999999998]
    );
    assert_eq!(
        m.shader_values(),
        [[1.0, 2.0, 3.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 1.0]]
    );
    assert_eq!(
        serde_json::to_value(m).unwrap(),
        json!({"values":[[65536,131072,196608],[0,65536,0],[-65536,0,65536]]})
    );
    let mut wire = serde_json::to_value(m).unwrap();
    wire["values"][0][0] = json!(1048577);
    assert!(serde_json::from_value::<ColorMatrix>(wire).is_err());
    for v in [f64::NAN, f64::INFINITY, 16.00001] {
        let mut x = IDENTITY_MATRIX;
        x[0][0] = v;
        assert!(ColorMatrix::from_linear(x).is_err());
    }
    let mut x = IDENTITY_MATRIX;
    x[0][0] = -16.0;
    assert!(ColorMatrix::from_linear(x).is_ok());
    roundtrip_value(&m);
}
#[test]
fn description_and_stage_wires_are_validated_and_canonical() {
    let d = srgb();
    assert_eq!(
        serde_json::to_value(&d).unwrap(),
        json!({"kind":"named","primaries":"srgb","transfer":"compound_power24"})
    );
    assert!(serde_json::from_value::<SdrImageDescription>(
        json!({"kind":"named","primaries":"srgb","transfer":"compound_power24","vcgt":[]})
    )
    .is_err());
    let matrix = SdrImageDescription::from_matrix_trc(d.matrix_trc());
    let wire = serde_json::to_value(&matrix).unwrap();
    assert_eq!(wire["kind"], "matrix_trc");
    assert_eq!(matrix, serde_json::from_value(wire.clone()).unwrap());
    let mut bad = wire.clone();
    bad["device_to_d50"]["values"] = json!([[0, 0, 0], [0, 0, 0], [0, 0, 0]]);
    assert!(serde_json::from_value::<SdrImageDescription>(bad).is_err());
    let mut bad = wire;
    bad["decode_trcs"][0] = json!({"samples":[0,10,9]});
    assert!(serde_json::from_value::<SdrImageDescription>(bad).is_err());
    roundtrip_value(&source());
    roundtrip_value(&destination());
    assert!(
        serde_json::from_value::<LinearPremul>(json!({"rgb":[1.0,0.0,0.0],"alpha":0.0})).is_err()
    );
    assert!(
        serde_json::from_value::<LinearPremul>(json!({"rgb":[0.0,0.0,0.0],"alpha":1.01})).is_err()
    );
}
#[test]
fn p3_primaries_keep_signed_and_above_one_working_rgb() {
    let s = SourceToWorking::new(&named(SdrPrimaries::DisplayP3)).unwrap();
    let red = s.decode_rgb([1.0, 0.0, 0.0]).unwrap();
    // Independently tabulated P3 -> sRGB/D65 matrix, Q16 error permitted.
    rgb(red, [1.224745, -0.042058, -0.019642], 0.00015);
    let green = s.decode_rgb([0.0, 1.0, 0.0]).unwrap();
    rgb(green, [-0.224904, 1.042081, -0.078655], 0.00015);
    assert!(red[0] > 1.0 && red[1] < 0.0 && green[0] < 0.0 && green[1] > 1.0);
}
#[test]
fn electrical_premultiplication_low_alpha_and_opacity_order() {
    let s = source();
    let a = s
        .decode_to_working([0.125, 0.0625, 0.25, 0.25], AlphaMode::Premultiplied)
        .unwrap();
    rgb(
        a.rgb(),
        [0.05351028512055814, 0.012_719_022_082_524_64, 0.25],
        0.000003,
    );
    near(a.alpha(), 0.25, 0.0);
    let opacity = a.with_opacity(0.2).unwrap();
    rgb(
        opacity.rgb(),
        [0.010702057024111628, 0.002543804416504928, 0.05],
        0.000001,
    );
    near(opacity.alpha(), 0.05, 1e-16);
    let low = s
        .decode_to_working([0.5e-20, 0.25e-20, 1e-20, 1e-20], AlphaMode::Premultiplied)
        .unwrap();
    rgb(
        low.rgb(),
        [0.21404114048223255e-20, 0.050876088330098556e-20, 1e-20],
        1e-25,
    );
    for mode in [AlphaMode::Straight, AlphaMode::Premultiplied] {
        assert_eq!(
            s.decode_to_working([1.0, 0.2, 0.0, 0.0], mode)
                .unwrap()
                .rgba(),
            [0.0; 4]
        );
    }
    assert!(s
        .decode_to_working([0.2, 0.0, 0.0, 0.1], AlphaMode::Premultiplied)
        .is_err());
    for v in [-0.1, 1.1, f64::NAN] {
        assert!(a.with_opacity(v).is_err());
    }
}
#[test]
fn source_over_uses_signed_linear_premultiplied_values_without_clipping() {
    let a = LinearPremul::new([0.75, -0.1, 0.2], 0.25).unwrap();
    let b = LinearPremul::new([-0.2, 1.2, 0.4], 0.5).unwrap();
    let out = a.source_over(&b).unwrap();
    rgb(out.rgb(), [0.6, 0.8, 0.5], 1e-15);
    near(out.alpha(), 0.625, 0.0);
    let p3 = SourceToWorking::new(&named(SdrPrimaries::DisplayP3)).unwrap();
    let red = p3
        .decode_to_working([1.0, 0.0, 0.0, 0.5], AlphaMode::Straight)
        .unwrap();
    assert!(red.rgb()[1] < 0.0);
    let mixed = red
        .source_over(&LinearPremul::new([0.0, 0.5, 0.0], 1.0).unwrap())
        .unwrap();
    assert!(mixed.rgb()[1] < 0.25); // would be exactly .25 if source clipped first
    for v in [f64::NAN, f64::INFINITY] {
        assert!(LinearPremul::new([v, 0.0, 0.0], 1.0).is_err());
    }
}
#[test]
fn destination_gamut_neutral_axis_boundary_highlights_and_gray() {
    let d = srgb().matrix_trc();
    let g = SdrGamutMap::Perceptual;
    assert_eq!(g.map([0.0, 0.5, 1.0], &d).unwrap(), [0.0, 0.5, 1.0]);
    rgb(g.map([2.0; 3], &d).unwrap(), [1.0; 3], 0.0);
    rgb(g.map([-1.0; 3], &d).unwrap(), [0.0; 3], 0.0);
    rgb(g.map([0.4; 3], &d).unwrap(), [0.4; 3], 0.0);
    // Y=0.21267*1.2 + .71515*.2 + .07218*(-.1) ~= .391.
    let mapped = g.map([1.2, 0.2, -0.1], &d).unwrap();
    near(mapped[0], 1.0, 1e-15);
    rgb(mapped, [1.0, 0.247203, 0.021364], 0.0001);
    let weights = d.luminance_weights();
    near(
        (0..3).map(|i| weights[i] * mapped[i]).sum(),
        (0..3).map(|i| weights[i] * [1.2, 0.2, -0.1][i]).sum(),
        1e-14,
    );
    assert_eq!(g.map([3.0, 3.0, 0.0], &d).unwrap(), [1.0; 3]);
    assert_eq!(g.map([-3.0, -3.0, 0.0], &d).unwrap(), [0.0; 3]);
    assert!(g.map([f64::NAN, 0.0, 0.0], &d).is_err());
}
#[test]
fn destination_stage_encodes_linear_and_off_adjustment_is_exact_identity() {
    let d = destination();
    assert_eq!(*d.matrix(), ColorMatrix::identity());
    assert_eq!(
        d,
        d.with_linear_adjustment(ColorMatrix::identity()).unwrap()
    );
    rgb(
        d.encode_linear_rgb([0.25; 3]).unwrap(),
        [0.5370987304831942; 3],
        0.00002,
    );
    assert_ne!(d.encode_linear_rgb([0.25; 3]).unwrap(), [0.25; 3]);
    assert_ne!(
        ColorMatrix::from_linear(temperature_white_point(6500.0).unwrap()).unwrap(),
        ColorMatrix::identity()
    );
    let p3 = named(SdrPrimaries::DisplayP3);
    let s = SourceToWorking::new(&p3).unwrap();
    let dst = WorkingToDestination::new(&p3, SdrGamutMap::Perceptual).unwrap();
    rgb(
        dst.encode_linear_rgb(s.decode_rgb([0.2, 0.6, 0.8]).unwrap())
            .unwrap(),
        [0.2, 0.6, 0.8],
        0.0001,
    );
}
#[test]
fn monotone_flat_curves_have_defined_lower_inverse_and_share_storage() {
    let curve = TransferCurve::new(vec![0, 0, 32768, 32768, 65535]).unwrap();
    near(
        super::description::inverse_sample(&curve, 32768.0 / 65535.0),
        0.5,
        0.0,
    );
    near(super::description::inverse_sample(&curve, 0.0), 0.0, 0.0);
    near(super::description::inverse_sample(&curve, 1.0), 1.0, 0.0);
    let limited = TransferCurve::new(vec![1000, 1000, 50000, 50000]).unwrap();
    near(
        super::description::inverse_sample(&limited, 50000.0 / 65535.0),
        1.0,
        0.0,
    );
    near(super::description::inverse_sample(&limited, 1.0), 1.0, 0.0);
    let base = srgb().matrix_trc();
    let canonical = MatrixTrcDescription::new(
        *base.device_to_d50(),
        None,
        std::array::from_fn(|_| curve.clone()),
    )
    .unwrap();
    let desc = SdrImageDescription::from_matrix_trc(canonical.clone());
    let stage = SourceToWorking::new(&desc).unwrap();
    assert!(Arc::ptr_eq(
        &stage.decode_trcs()[0].samples,
        &canonical.decode_trcs()[0].samples
    ));
    assert!(WorkingToDestination::new(&desc, SdrGamutMap::Perceptual).is_ok());
    assert!(MatrixTrcDescription::new(
        *base.device_to_d50(),
        None,
        std::array::from_fn(|_| TransferCurve::new(vec![5, 5]).unwrap())
    )
    .is_err());
}

fn tags(bytes: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let u32at = |i| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
    (0..u32at(128))
        .map(|i| {
            let n = 132 + i * 12;
            (
                bytes[n..n + 4].try_into().unwrap(),
                bytes[u32at(n + 4)..u32at(n + 4) + u32at(n + 8)].to_vec(),
            )
        })
        .collect()
}
#[test]
fn generated_icc_structure_bounded_immutable_and_exact_canonical_roundtrip() {
    for p in [SdrPrimaries::Srgb, SdrPrimaries::DisplayP3] {
        for t in [SdrTransfer::CompoundPower24, SdrTransfer::Gamma22] {
            let d = SdrImageDescription::named(p, t);
            let info = d.generated_icc().unwrap();
            let bytes = info.as_bytes();
            assert!(bytes.len() <= MAX_GENERATED_ICC_BYTES);
            assert_eq!(&bytes[8..12], &[4, 0x40, 0, 0]);
            assert_eq!(&bytes[36..40], b"acsp");
            assert!(bytes[84..128].iter().all(|v| *v == 0));
            let parsed = CompiledDisplayProfile::from_icc(bytes).unwrap();
            assert_eq!(parsed.image_description().matrix_trc(), d.matrix_trc());
            assert_eq!(
                SourceToWorking::new(parsed.image_description())
                    .unwrap()
                    .matrix(),
                SourceToWorking::new(&d).unwrap().matrix()
            );
            assert_eq!(parsed.image_description().generated_icc().unwrap(), info);
            assert_eq!(d.generated_icc().unwrap(), info);
            let clone = info.clone();
            assert_eq!(clone.as_bytes().as_ptr(), info.as_bytes().as_ptr());
            let ts = tags(bytes);
            for required in [
                *b"desc", *b"cprt", *b"wtpt", *b"rXYZ", *b"gXYZ", *b"bXYZ", *b"rTRC", *b"gTRC",
                *b"bTRC", *b"chad",
            ] {
                assert!(ts.iter().any(|(n, _)| *n == required));
            }
            assert!(parsed.calibration().is_none());
        }
    }
    assert_ne!(
        srgb().generated_icc().unwrap(),
        SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::Gamma22)
            .generated_icc()
            .unwrap()
    );
}
#[test]
fn generated_information_excludes_provenance_calibration_and_unknown_tags() {
    let info = srgb().generated_icc().unwrap();
    let mut ts = tags(info.as_bytes());
    let mut vcgt = b"vcgt\0\0\0\0".to_vec();
    vcgt.extend([0, 0, 0, 0, 0, 1, 0, 2, 0, 2, 0, 0, 128, 0]);
    ts.push((*b"vcgt", vcgt));
    ts.push((*b"test", b"text\0\0\0\0private original metadata".to_vec()));
    let mut header = info.as_bytes().to_vec();
    header[84] = 42;
    let bytes = assemble(header, ts);
    let p = CompiledDisplayProfile::from_icc(&bytes).unwrap();
    assert!(p.calibration().is_some());
    assert_ne!(
        p.fingerprint(),
        CompiledDisplayProfile::from_icc(info.as_bytes())
            .unwrap()
            .fingerprint()
    );
    assert_eq!(p.image_description().generated_icc().unwrap(), info);
    let output = p.image_description().generated_icc().unwrap();
    let ts = tags(output.as_bytes());
    assert!(!ts.iter().any(|(n, _)| [*b"vcgt", *b"test"].contains(n)));
    assert_eq!(p.description(), "SeedDesk nominal SDR encoding");
}
#[test]
fn adapted_native_v2_and_unknown_metadata_remain_distinct() {
    let info = srgb().generated_icc().unwrap();
    let known = CompiledDisplayProfile::from_icc(info.as_bytes()).unwrap();
    rgb(
        known
            .image_description()
            .matrix_trc()
            .native_white()
            .unwrap(),
        D65,
        0.00003,
    );
    let ts = tags(info.as_bytes())
        .into_iter()
        .filter(|(n, _)| n != b"chad")
        .collect();
    let unknown =
        CompiledDisplayProfile::from_icc(&assemble(info.as_bytes().to_vec(), ts)).unwrap();
    assert!(unknown
        .image_description()
        .matrix_trc()
        .native_white()
        .is_none());
    let regenerated = unknown.image_description().generated_icc().unwrap();
    assert!(!tags(regenerated.as_bytes())
        .iter()
        .any(|(n, _)| n == b"chad"));
    // Adapted v2 columns with non-D50 wtpt don't identify adaptation; never invent chad/native
    // metadata.
    let mut legacy_header = regenerated.as_bytes().to_vec();
    legacy_header[8] = 2;
    legacy_header[9] = 0x20;
    let mut legacy_tags = tags(regenerated.as_bytes());
    let media = &mut legacy_tags
        .iter_mut()
        .find(|(n, _)| n == b"wtpt")
        .unwrap()
        .1;
    set_xyz(media, D65);
    let legacy = CompiledDisplayProfile::from_icc(&assemble(legacy_header, legacy_tags)).unwrap();
    assert!(legacy
        .image_description()
        .matrix_trc()
        .native_white()
        .is_none());
    assert_eq!(legacy.image_description(), unknown.image_description());
    assert_eq!(
        legacy.image_description().generated_icc().unwrap(),
        regenerated
    );
    let mut header = info.as_bytes().to_vec();
    header[8] = 2;
    header[9] = 0x20;
    let mut ts = tags(info.as_bytes())
        .into_iter()
        .filter(|(n, _)| n != b"chad")
        .collect::<Vec<_>>();
    for (name, payload) in &mut ts {
        let values = match &*name {
            b"rXYZ" => Some(SRGB_TO_XYZ.map(|r| r[0])),
            b"gXYZ" => Some(SRGB_TO_XYZ.map(|r| r[1])),
            b"bXYZ" => Some(SRGB_TO_XYZ.map(|r| r[2])),
            b"wtpt" => Some(D65),
            _ => None,
        };
        if let Some(values) = values {
            set_xyz(payload, values);
        }
    }
    let native = CompiledDisplayProfile::from_icc(&assemble(header, ts)).unwrap();
    rgb(
        native
            .image_description()
            .matrix_trc()
            .native_white()
            .unwrap(),
        D65,
        0.00005,
    );
    assert!(native
        .image_description()
        .matrix_trc()
        .chromatic_adaptation()
        .is_some());
    assert_eq!(
        native.image_description().matrix_trc(),
        CompiledDisplayProfile::from_icc(
            native
                .image_description()
                .generated_icc()
                .unwrap()
                .as_bytes()
        )
        .unwrap()
        .image_description()
        .matrix_trc()
    );
}
#[test]
fn unequal_sampled_trcs_roundtrip_and_invalid_profile_wire_cannot_override_stages() {
    let curves = [
        TransferCurve::new(vec![0, 16384, 65535]).unwrap(),
        TransferCurve::identity(),
        TransferCurve::new(vec![0, 0, 32768, 65535]).unwrap(),
    ];
    let desc = srgb_with_trcs(curves, false);
    let info = desc.generated_icc().unwrap();
    let parsed = CompiledDisplayProfile::from_icc(info.as_bytes()).unwrap();
    assert_eq!(parsed.image_description(), &desc);
    assert_eq!(parsed.image_description().generated_icc().unwrap(), info);
    let mut wire = serde_json::to_value(&parsed).unwrap();
    wire["output_transform"]["matrix"][0][0] = json!(1);
    assert!(serde_json::from_value::<CompiledDisplayProfile>(wire).is_err());
    let mut bad = serde_json::to_value(&desc).unwrap();
    bad["chromatic_adaptation"] = json!({"values":[[0,0,0],[0,0,0],[0,0,0]]});
    assert!(serde_json::from_value::<SdrImageDescription>(bad).is_err());
}

#[test]
fn canonical_inverse_quantization_toe_near_black_and_plateau_vectors() {
    use super::description::inverse_sample;
    for transfer in [SdrTransfer::CompoundPower24, SdrTransfer::Gamma22] {
        let d = SdrImageDescription::named(SdrPrimaries::Srgb, transfer).matrix_trc();
        let curve = &d.decode_trcs()[0];
        for y in [
            0.0,
            1e-8,
            1e-6,
            1.0 / 65535.0,
            0.0031308,
            0.01,
            0.21404114,
            1.0,
        ] {
            let canonical = inverse_sample(curve, y);
            let analytic = transfer.encode(y).unwrap();
            let tolerance = if y < 0.00002 { 0.006 } else { 0.0002 };
            near(canonical, analytic, tolerance);
            println!("canonical inverse {transfer:?} y={y:.10}: {canonical:.10}, analytic={analytic:.10}, delta={:.10}",canonical-analytic);
        }
    }
    let plateau = TransferCurve::new(vec![0, 32768, 32768, 65535]).unwrap();
    near(inverse_sample(&plateau, 32768.0 / 65535.0), 1.0 / 3.0, 0.0);
    // Lower generalized inverse chooses the first point on the exact plateau.
    assert!(inverse_sample(&plateau, 32768.0 / 65535.0 + 1e-8) > 2.0 / 3.0);
}
#[test]
fn description_wire_and_information_byte_bounds() {
    let curve = TransferCurve::new(
        (0..4096)
            .map(|i| ((i as u32 * 65535) / 4095) as u16)
            .collect(),
    )
    .unwrap();
    let d = srgb_with_trcs(std::array::from_fn(|_| curve.clone()), true);
    let wire = serde_json::to_vec(&d).unwrap();
    let information = d.generated_icc().unwrap();
    assert!(wire.len() < 75 * 1024);
    assert!(information.as_bytes().len() <= 32 * 1024);
    println!("maximum-length TRCs: description JSON {} bytes; generated ICC {} bytes; curve payload {} bytes",wire.len(),information.as_bytes().len(),3*4096*2);
    let s = SourceToWorking::new(&d).unwrap();
    let out = WorkingToDestination::new(&d, SdrGamutMap::Perceptual).unwrap();
    assert!(serde_json::to_vec(&s).unwrap().len() < 76 * 1024);
    assert!(serde_json::to_vec(&out).unwrap().len() < 76 * 1024);
}

#[test]
fn named_preparation_and_stage_clones_share_immutable_luts() {
    assert_shared_trcs(
        srgb().matrix_trc().decode_trcs(),
        srgb().matrix_trc().decode_trcs(),
    );
    let source = source();
    assert_shared_trcs(source.decode_trcs(), source.clone().decode_trcs());
    let destination = destination();
    assert_shared_trcs(destination.encode_trcs(), destination.clone().encode_trcs());
}

#[test]
fn legacy_output_inverse_quantization_stays_bounded_for_gamma22() {
    let information = srgb().generated_icc().unwrap();
    let mut entries = tags(information.as_bytes());
    let para = parametric(0, &[2.2]);
    for (name, payload) in &mut entries {
        if [*b"rTRC", *b"gTRC", *b"bTRC"].contains(name) {
            *payload = para.clone();
        }
    }
    let imported =
        CompiledDisplayProfile::from_icc(&assemble(information.as_bytes().to_vec(), entries))
            .unwrap();
    let new = imported.output_transform().encode_luts()[0].samples();
    let gamma = f64::from((2.2f64 * 65536.0).round() as i32) / 65536.0;
    let mut maximum = 0.0f64;
    // The former compiler inverted the original analytic function at uniform
    // output knots before UNORM16 rounding. This independent power expression
    // specifies those values without calling either inverse implementation.
    for (i, sample) in new.iter().enumerate() {
        let y = i as f64 / (new.len() - 1) as f64;
        let previous = (y.powf(1.0 / gamma) * 65535.0).round() / 65535.0;
        maximum = maximum.max((f64::from(*sample) / 65535.0 - previous).abs());
    }
    println!("gamma22 newly compiled legacy inverse LUT maximum knot delta={maximum:.10}");
    // At the first nonzero uniform inverse knot Y=1/4095, the gamma
    // slope is >.022. Forward half-UNORM error / that slope, one input
    // sample interval and final half-UNORM error together are below .0006.
    assert!(maximum <= 0.0006);
    let plateau = TransferCurve::new(vec![1000, 1000, 50000, 50000]).unwrap();
    near(
        super::description::inverse_sample(&plateau, 50000.0 / 65535.0),
        1.0,
        0.0,
    );
}

#[test]
fn forward_inverse_and_uniform_encode_lut_are_not_interchangeable() {
    let plateau = TransferCurve::new(vec![0, 32768, 32768, 65535]).unwrap();
    let description = srgb_with_trcs(std::array::from_fn(|_| plateau.clone()), false);
    let stage = WorkingToDestination::new(&description, SdrGamutMap::Perceptual).unwrap();
    let y = 32768.0 / 65535.0;
    let reference = stage.encode_linear_rgb([y; 3]).unwrap()[0];
    let interpolated = stage.encode_trcs()[0].sample(y).unwrap();
    near(reference, 1.0 / 3.0, 1e-15);
    assert!((interpolated - reference).abs() > 0.15);
    println!("plateau forward inverse={reference:.10}, interpolated inverse LUT={interpolated:.10}, delta={:.10}", interpolated-reference);

    let gamma = WorkingToDestination::new(
        &SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::Gamma22),
        SdrGamutMap::Perceptual,
    )
    .unwrap();
    let mut worst = 0.0f64;
    for y in [1e-10, 1e-8, 1e-6, 1.0 / 65535.0, 0.0001, 0.0031308] {
        let reference = gamma.encode_linear_rgb([y; 3]).unwrap()[0];
        let interpolated = gamma.encode_trcs()[0].sample(y).unwrap();
        worst = worst.max((reference - interpolated).abs());
        println!("gamma22 Y={y:.10}: forward inverse={reference:.10}, interpolated inverse LUT={interpolated:.10}, delta={:.10}",interpolated-reference);
    }
    assert!(worst > 0.004 && worst < 0.006);
    println!("gamma22 worst tested near-black inverse-LUT delta={worst:.10}");
    // Uniform inverse LUT interpolation cannot replace scalar forward-TRC inversion across
    // discontinuities.
}

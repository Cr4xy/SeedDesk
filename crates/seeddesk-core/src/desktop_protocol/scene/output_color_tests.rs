use super::*;
use crate::color::{MatrixTrcDescription, SourceToWorking};
use crate::desktop_protocol::state::state;

fn profile_id(fingerprint: String, description: &str) -> DisplayColorProfileIdentity {
    DisplayColorProfileIdentity {
        fingerprint,
        description: description.into(),
    }
}

#[track_caller]
fn uniform_trcs(samples: &[u16]) -> [TransferCurve; 3] {
    std::array::from_fn(|_| TransferCurve::new(samples.to_vec()).unwrap())
}

#[track_caller]
fn adjustment_matrix() -> ColorMatrix {
    ColorMatrix::from_linear([[0.8, 0.1, 0.0], [0.0, 0.9, 0.0], [0.0, 0.0, 1.0]]).unwrap()
}

#[track_caller]
fn with_trcs(canonical: &MatrixTrcDescription, trcs: [TransferCurve; 3]) -> SdrImageDescription {
    SdrImageDescription::from_matrix_trc(
        MatrixTrcDescription::new(
            *canonical.device_to_d50(),
            canonical.chromatic_adaptation().copied(),
            trcs,
        )
        .unwrap(),
    )
}

fn display() -> DesktopDisplay {
    let mut display = state().displays.remove(0);
    display.physical = Some(PhysicalDisplayInfo {
        incarnation: 9,
        capability_revision: 2,
        monitor: DisplayMonitorIdentity::Unknown {
            reason: DisplayMonitorUnknownReason::Virtual,
        },
        capabilities: DisplayHardwareCapabilities {
            gamma_lut_size: DisplayHardwareFact::Absent,
            degamma_lut_size: DisplayHardwareFact::Absent,
            ctm: DisplayHardwareFact::Absent,
            hdr_output_metadata: DisplayHardwareFact::Absent,
            colorspace: DisplayHardwareFact::Absent,
            max_bpc: DisplayHardwareFact::Absent,
            vrr_capable: DisplayHardwareFact::Absent,
            vrr: DisplayHardwareFact::Absent,
        },
    });
    display
}

fn declaration(display: &DesktopDisplay) -> OutputColorDeclaration {
    OutputColorDeclaration {
        target: display.physical_target().unwrap(),
        encoding: assumed_srgb(),
        linear_adjustment: ColorMatrix::identity(),
        calibration: None,
        profile: None,
    }
}

#[test]
fn output_color_pipeline_identity_observations_and_trial_action() {
    let mut value = declaration(&display());
    assert_eq!(
        value.pipeline_identity(),
        OutputColorPipelineIdentity::Unadjusted
    );
    value.linear_adjustment = adjustment_matrix();
    let identity = value.pipeline_identity();
    let canonical = value.encoding.matrix_trc();
    let original = value.clone();
    value.encoding = SdrImageDescription::from_matrix_trc(canonical.clone());
    value.calibration = Some(std::array::from_fn(|_| TransferCurve::identity()));
    value.target.name = "metadata".into();
    value.target.incarnation += 1;
    value.target.capability_revision += 1;
    value.target.monitor_fingerprint = Some("b".repeat(64));
    value.profile = Some(profile_id("c".repeat(64), "different text"));
    assert!(value.same_pixel_math(&original));
    assert_eq!(value.pipeline_identity(), identity);

    for encoding in [
        SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::Gamma22),
        SdrImageDescription::named(SdrPrimaries::DisplayP3, SdrTransfer::CompoundPower24),
        SdrImageDescription::from_matrix_trc(
            MatrixTrcDescription::new(
                *canonical.device_to_d50(),
                None,
                canonical.decode_trcs().clone(),
            )
            .unwrap(),
        ),
    ] {
        let changed = OutputColorDeclaration {
            encoding,
            ..original.clone()
        };
        assert!(!changed.same_pixel_math(&original) && changed.pipeline_identity() != identity);
    }
    value.linear_adjustment = ColorMatrix::identity();
    assert_ne!(value.pipeline_identity(), identity);
    value.linear_adjustment = original.linear_adjustment;
    value.calibration.as_mut().unwrap()[0] = TransferCurve::new(vec![0, 40000]).unwrap();
    assert!(!value.same_pixel_math(&original) && value.pipeline_identity() != identity);
    value.linear_adjustment = ColorMatrix::identity();
    assert_ne!(
        value.pipeline_identity(),
        OutputColorPipelineIdentity::Unadjusted
    );

    let transform = OutputColorPipelineIdentity::Transform {
        fingerprint: "a".repeat(64),
    };
    for bad in [
        OutputColorObservation {
            presented: Some(transform.clone()),
            ..Default::default()
        },
        OutputColorObservation {
            prepared: Some(OutputColorPipelineIdentity::Unadjusted),
            presented: Some(transform.clone()),
            unavailable: None,
        },
        OutputColorObservation {
            prepared: Some(transform.clone()),
            presented: None,
            unavailable: Some(OutputColorUnavailableReason::HardwareStateUnknown),
        },
        OutputColorObservation {
            prepared: Some(OutputColorPipelineIdentity::Transform {
                fingerprint: "A".repeat(64),
            }),
            ..Default::default()
        },
    ] {
        assert!(bad.validate().is_err());
    }
    OutputColorObservation {
        prepared: Some(transform.clone()),
        presented: Some(transform),
        unavailable: None,
    }
    .validate()
    .unwrap();
    OutputColorObservation {
        unavailable: Some(OutputColorUnavailableReason::StaleTarget),
        ..Default::default()
    }
    .validate()
    .unwrap();

    let ordinary = serde_json::json!({"action":"configure_displays","displays":[],"timeout_seconds":15,"persistent_state":null});
    let DesktopAction::ConfigureDisplays { output_colors, .. } =
        serde_json::from_value(ordinary.clone()).unwrap()
    else {
        panic!("wrong action")
    };
    assert!(output_colors.is_none());
    let mut explicit = ordinary;
    explicit["output_colors"] = serde_json::json!([]);
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<DesktopAction>(explicit.clone()).unwrap())
            .unwrap(),
        explicit
    );
}

#[test]
fn output_color_custody_mirrors_migration_deltas_and_profile_bounds() {
    let disp = display();
    let valid = declaration(&disp);
    validate_output_colors(std::slice::from_ref(&valid), std::slice::from_ref(&disp)).unwrap();
    for target in [
        PhysicalOutputTarget {
            incarnation: 0,
            ..valid.target.clone()
        },
        PhysicalOutputTarget {
            incarnation: 10,
            ..valid.target.clone()
        },
        PhysicalOutputTarget {
            capability_revision: 3,
            ..valid.target.clone()
        },
        PhysicalOutputTarget {
            monitor_fingerprint: Some("a".repeat(64)),
            ..valid.target.clone()
        },
        PhysicalOutputTarget {
            name: "other-output".into(),
            ..valid.target.clone()
        },
    ] {
        assert!(validate_output_colors(
            &[OutputColorDeclaration {
                target,
                ..valid.clone()
            }],
            std::slice::from_ref(&disp)
        )
        .is_err());
    }
    assert!(
        validate_output_colors(&[valid.clone(), valid.clone()], std::slice::from_ref(&disp))
            .is_err()
    );
    assert!(
        validate_output_colors(std::slice::from_ref(&valid), &[disp.clone(), disp.clone()])
            .is_err()
    );
    assert!(validate_output_colors(&[valid], &[]).is_err());

    let mut mirror = disp.clone();
    mirror.name = "mirror-output".into();
    mirror.primary = false;
    mirror.mirror_of = Some(disp.name.clone());
    mirror.physical.as_mut().unwrap().incarnation += 1;
    let source_color = declaration(&disp);
    let mut mirror_color = declaration(&mirror);
    mirror_color.calibration = Some(uniform_trcs(&[0, 32768]));
    validate_output_colors(
        &[source_color.clone(), mirror_color.clone()],
        &[disp.clone(), mirror],
    )
    .unwrap();
    assert_eq!(source_color.apply_legacy_rgb([1.0; 3]).unwrap(), [1.0; 3]);
    for v in mirror_color.apply_legacy_rgb([1.0; 3]).unwrap() {
        assert!((v - 32768.0 / 65535.0).abs() < 1e-6);
    }

    let mut before = state();
    before.displays = vec![disp];
    let mut after = before.clone();
    let mut color = declaration(&before.displays[0]);
    color.profile = Some(profile_id("a".repeat(64), "Test monitor"));
    after.appearance.output_colors = vec![color.clone()];
    validate_migration(&before, &after).unwrap();
    assert_eq!(
        serde_json::from_slice::<DesktopAppearance>(
            &serde_json::to_vec(&after.appearance).unwrap()
        )
        .unwrap(),
        after.appearance
    );

    let req = after.for_generation();
    assert_eq!(req.appearance.output_colors, after.appearance.output_colors);
    let mut delta = DesktopChanges::request(&before.for_generation(), &req);
    assert_eq!(
        delta.output_colors.take(),
        Some(after.appearance.output_colors.clone())
    );
    assert!(DesktopChanges::request(&req, &req).output_colors.is_none());
    assert!(
        DesktopChanges::answer(&req, &req, &ComposedOutputs::of(&req))
            .output_colors
            .is_none()
    );
    let mut receiver = before.for_generation();
    DesktopChanges::request(&before.for_generation(), &req)
        .write_request_into(&mut receiver)
        .unwrap();
    assert_eq!(
        receiver.appearance.output_colors,
        req.appearance.output_colors
    );
    assert_eq!(
        DesktopChanges::request(&req, &before.for_generation()).output_colors,
        Some(Vec::new())
    );
    assert!(!serde_json::to_string(&DesktopAppearance::default())
        .unwrap()
        .contains("output_colors"));

    for profile in [
        profile_id("A".repeat(64), "Test"),
        profile_id("a".repeat(63), "Test"),
        profile_id("a".repeat(64), &"x".repeat(257)),
        profile_id("a".repeat(64), "Test\nmonitor"),
    ] {
        after.appearance.output_colors[0].profile = Some(profile);
        assert!(validate_migration(&before, &after).is_err());
    }
    after.appearance.output_colors = vec![color.clone(); MAX_OUTPUT_COLOR_DECLARATIONS + 1];
    assert!(validate_migration(&before, &after).is_err());
    color.target.incarnation += 1;
    after.appearance.output_colors = vec![color];
    assert!(validate_migration(&before, &after).is_err());
}

#[test]
fn output_color_ingress_and_combined_matrix_math() {
    let mut value = declaration(&display());
    let mut wire = serde_json::to_value(&value).unwrap();
    assert_eq!(
        serde_json::from_value::<OutputColorDeclaration>(wire.clone()).unwrap(),
        value
    );
    wire["transform"] = serde_json::to_value(SdrColorTransform::identity()).unwrap();
    assert!(serde_json::from_value::<OutputColorDeclaration>(wire.clone()).is_err());
    wire.as_object_mut().unwrap().remove("encoding");
    wire.as_object_mut().unwrap().remove("linear_adjustment");
    assert!(serde_json::from_value::<OutputColorDeclaration>(wire).is_err());

    let canonical = value.encoding.matrix_trc();
    let matrix = canonical.device_to_d50().linear();
    let narrow = std::array::from_fn(|r| {
        [
            matrix[r][0] * 0.25,
            matrix[r][0] * 0.75 + matrix[r][1],
            matrix[r][2],
        ]
    });
    value.encoding = SdrImageDescription::from_matrix_trc(
        MatrixTrcDescription::new(
            ColorMatrix::from_linear(narrow).unwrap(),
            canonical.chromatic_adaptation().copied(),
            canonical.decode_trcs().clone(),
        )
        .unwrap(),
    );
    let multiply = |a: [[f64; 3]; 3], b: [[f64; 3]; 3]| {
        std::array::from_fn(|r| {
            std::array::from_fn(|c| a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c])
        })
    };
    for adjustment in [ColorMatrix::identity(), adjustment_matrix()] {
        let stage = WorkingToDestination::new(&value.encoding, SdrGamutMap::Perceptual)
            .unwrap()
            .with_linear_adjustment(adjustment)
            .unwrap();
        assert_eq!(
            WorkingToDestination::combined_matrix(&value.encoding, adjustment).unwrap(),
            *stage.matrix()
        );
        let expected = ColorMatrix::from_linear(multiply(
            multiply(
                crate::color::invert_matrix(value.encoding.matrix_trc().device_to_d50().linear())
                    .unwrap(),
                canonical.device_to_d50().linear(),
            ),
            adjustment.linear(),
        ))
        .unwrap();
        assert_eq!(*stage.matrix(), expected);
        assert_eq!(
            SourceToWorking::new(&value.encoding).unwrap().description(),
            &value.encoding
        );
    }
    value.linear_adjustment =
        ColorMatrix::from_linear([[5.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]).unwrap();
    assert!(
        WorkingToDestination::combined_matrix(&value.encoding, value.linear_adjustment).is_err()
    );
    assert!(serde_json::from_value::<OutputColorDeclaration>(
        serde_json::to_value(&value).unwrap()
    )
    .is_err());
    assert!(validate_output_colors(&[value], &[display()]).is_err());
}

#[test]
fn output_color_reference_transforms_calibration_plateaus_and_gamma() {
    let mut cal = declaration(&display());
    assert!(cal.is_identity());
    assert_eq!(
        cal.apply_legacy_rgb([0.25, 0.5, 0.75]).unwrap(),
        [0.25, 0.5, 0.75]
    );
    let canonical = cal.encoding.matrix_trc();
    cal.encoding = with_trcs(&canonical, uniform_trcs(&[0, 16384, 65535]));
    cal.linear_adjustment =
        ColorMatrix::new([[32768, 0, 0], [0, 65536, 0], [0, 0, 65536]]).unwrap();
    cal.calibration = Some(uniform_trcs(&[0, 32768]));
    assert!(!cal.is_identity());
    let gain = 32768.0 / 65535.0;
    for (actual, expected) in cal
        .apply_linear_rgb([16384.0 / 65535.0; 3])
        .unwrap()
        .into_iter()
        .zip([0.25 * gain, 0.5 * gain, 0.5 * gain])
    {
        assert!((actual - expected).abs() < 1e-6);
    }
    assert!(cal.apply_linear_rgb([f64::NAN, 0.0, 0.0]).is_err());
    assert!(cal.apply_legacy_rgb([f32::NAN, 0.0, 0.0]).is_err());

    let nominal = declaration(&display());
    let rgb = [0.0625; 3];
    assert!(nominal.legacy_transform().unwrap().is_identity());
    assert_eq!(
        nominal.apply_legacy_rgb(rgb.map(|v| v as f32)).unwrap(),
        [0.0625; 3]
    );
    for encoded in nominal.apply_linear_rgb(rgb).unwrap() {
        assert!((encoded - 0.2773).abs() < 0.0001);
    }
    let signed = [-0.1, 0.4, 1.2];
    let full = nominal.apply_linear_rgb(signed).unwrap();
    assert!(full.into_iter().all(|v| (0.0..=1.0).contains(&v)));
    assert_ne!(
        full,
        nominal
            .legacy_transform()
            .unwrap()
            .apply_linear_rgb(signed)
            .unwrap()
    );

    let mut plateau_decl = declaration(&display());
    plateau_decl.encoding = with_trcs(
        &plateau_decl.encoding.matrix_trc(),
        uniform_trcs(&[0, 16384, 16384, 65535]),
    );
    let plateau = 16384.0 / 65535.0;
    for (direct, approx) in plateau_decl
        .apply_linear_rgb([plateau; 3])
        .unwrap()
        .into_iter()
        .zip(
            plateau_decl
                .legacy_transform()
                .unwrap()
                .apply_linear_rgb([plateau; 3])
                .unwrap(),
        )
    {
        assert!((direct - 1.0 / 3.0).abs() < 1e-12 && (direct - approx).abs() > 0.1);
    }

    let mut gamma = declaration(&display());
    gamma.encoding = SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::Gamma22);
    let samples = gamma.encoding.matrix_trc().decode_trcs()[0]
        .samples()
        .to_vec();
    let first = samples.iter().position(|&v| v > 0).unwrap();
    let linear = f64::from(samples[first]) / 65535.0 * 0.5;
    let expected = (first as f64 - 0.5) / (samples.len() - 1) as f64;
    for (direct, approx) in gamma
        .apply_linear_rgb([linear; 3])
        .unwrap()
        .into_iter()
        .zip(
            gamma
                .legacy_transform()
                .unwrap()
                .apply_linear_rgb([linear; 3])
                .unwrap(),
        )
    {
        assert!((direct - expected).abs() < 1e-12 && (direct - approx).abs() > 0.003);
    }
}

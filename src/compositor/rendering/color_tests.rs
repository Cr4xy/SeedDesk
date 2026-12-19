use super::*;
use crate::compositor::headless::software_rendering::SoftwareRendering;
use seeddesk_core::color::{
    ColorMatrix, SdrColorTransform, SdrImageDescription, SdrPrimaries, SdrTransfer, TransferCurve,
    MATRIX_SCALE,
};

fn declaration(linear_adjustment: ColorMatrix) -> OutputColorDeclaration {
    OutputColorDeclaration {
        target: crate::desktop_protocol::PhysicalOutputTarget {
            name: "Test-output".into(),
            incarnation: 1,
            capability_revision: 1,
            monitor_fingerprint: None,
        },
        encoding: SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24),
        linear_adjustment,
        calibration: None,
        profile: None,
    }
}

fn grid(width: i32) -> scene::OutputGrid {
    scene::OutputGrid {
        rectangle: Rect {
            x: 0,
            y: 0,
            width,
            height: 8,
        },
        device_width: width,
        device_height: 8,
        scale_percent: 100,
    }
}

fn darken(gain: i32) -> OutputColorDeclaration {
    declaration(ColorMatrix::new([[gain, 0, 0], [0, gain, 0], [0, 0, gain]]).unwrap())
}

fn display() -> DesktopDisplay {
    use crate::desktop_protocol::{
        DisplayHardwareCapabilities, DisplayHardwareFact as Fact, DisplayMonitorIdentity,
        DisplayMonitorUnknownReason, PhysicalDisplayInfo,
    };
    let mode = DisplayMode {
        width: 8,
        height: 8,
        refresh_mhz: 60000,
    };
    DesktopDisplay {
        adaptive_sync: Default::default(),
        adaptive_sync_state: Default::default(),
        name: "Test-output".into(),
        output_color: None,
        physical: Some(PhysicalDisplayInfo {
            incarnation: 1,
            capability_revision: 1,
            monitor: DisplayMonitorIdentity::Unknown {
                reason: DisplayMonitorUnknownReason::Virtual,
            },
            capabilities: DisplayHardwareCapabilities {
                gamma_lut_size: Fact::Absent,
                degamma_lut_size: Fact::Absent,
                ctm: Fact::Absent,
                hdr_output_metadata: Fact::Absent,
                colorspace: Fact::Absent,
                max_bpc: Fact::Absent,
                vrr_capable: Fact::Absent,
                vrr: Fact::Absent,
            },
        }),
        modes: vec![mode],
        mode,
        scale_percent: 100,
        primary: true,
        orientation: DisplayOrientation::Landscape,
        mirror_of: None,
    }
}

#[test]
fn superseded_candidates_release_capacity_without_losing_active_or_rollback_sources() {
    seeddesk_test_seal::seal_test!();
    let mut software = SoftwareRendering::new().unwrap();
    let mut cache = OutputColorPrograms {
        limits_override: Some(ColorLimits {
            texture_size: 4096,
            texture_units: 2,
            fragment_precision: 23,
            uniform_vectors: 16,
            scene_bytes: 600,
        }),
        ..OutputColorPrograms::default()
    };
    let active = darken(32768);
    cache
        .prepare(&mut software.renderer, &[(active.clone(), grid(8))], &[])
        .unwrap();
    let accepted = cache.get(&active, grid(8)).unwrap();
    let prepare_candidate =
        |cache: &mut OutputColorPrograms, renderer: &mut GlesRenderer, gain, width| {
            cache.prepare(
                renderer,
                &[(darken(gain), grid(width))],
                std::slice::from_ref(&active),
            )
        };
    prepare_candidate(&mut cache, &mut software.renderer, 30000, 9).unwrap();
    prepare_candidate(&mut cache, &mut software.renderer, 28000, 10).unwrap();
    assert!(cache.get(&active, grid(8)).is_some());
    // A held rollback source stays charged even when no cache entry names it.
    let rollback = cache.get(&darken(28000), grid(10)).unwrap();
    assert!(prepare_candidate(&mut cache, &mut software.renderer, 26000, 11).is_err());
    assert_eq!(accepted.scene.as_ref().unwrap().borrow().bytes, 256);
    drop(rollback);
    prepare_candidate(&mut cache, &mut software.renderer, 26000, 10).unwrap();
}

#[test]
fn unprepared_and_foreign_resources_never_announce_an_unadjusted_pipeline() {
    seeddesk_test_seal::seal_test!();
    let mut software = SoftwareRendering::new().unwrap();
    let value = darken(32768);
    let mut stage = OutputColorStage::default();
    stage.select(Some(value.clone()), None, &display(), 1);
    let observation = stage.observation.as_ref().unwrap();
    assert_eq!(observation.prepared, None);
    assert_eq!(
        observation.unavailable,
        Some(OutputColorUnavailableReason::PreparationFailed)
    );
    let mut cache = OutputColorPrograms::default();
    cache
        .prepare(&mut software.renderer, &[(value.clone(), grid(8))], &[])
        .unwrap();
    let mut equivalent = value.clone();
    equivalent.encoding = SdrImageDescription::from_matrix_trc(equivalent.encoding.matrix_trc());
    equivalent.calibration = Some(std::array::from_fn(|_| TransferCurve::identity()));
    equivalent.profile = Some(crate::desktop_protocol::DisplayColorProfileIdentity {
        fingerprint: "a".repeat(64),
        description: "metadata only".into(),
    });
    let original = cache.get(&value, grid(8)).unwrap();
    let reused = cache.get(&equivalent, grid(8)).unwrap();
    assert!(Rc::ptr_eq(
        original.resources.as_ref().unwrap(),
        reused.resources.as_ref().unwrap()
    ));
    assert_eq!(original.identity, reused.identity);
    assert!(original.rebound(&equivalent, grid(8)).is_some());
    let foreign = cache.get(&darken(30000), grid(8));
    assert!(foreign.is_none());
    let mut foreign = cache.get(&value, grid(8)).unwrap();
    foreign.declaration.target.incarnation += 1;
    stage.select(Some(value), Some(foreign), &display(), 2);
    let observation = stage.observation.as_ref().unwrap();
    assert_eq!(observation.prepared, None);
    assert_eq!(observation.presented, None);
}

// Independent scalar evaluator: no production sampler, matrix helper or atlas.
fn reference(
    transform: &SdrColorTransform,
    calibration: Option<&[TransferCurve; 3]>,
    rgb: [u8; 3],
) -> [u8; 3] {
    fn curve(samples: &[u16], x: f64) -> f64 {
        let position = x.clamp(0.0, 1.0) * (samples.len() - 1) as f64;
        let low = position as usize;
        let high = (low + 1).min(samples.len() - 1);
        (f64::from(samples[low]) * (1.0 - position.fract())
            + f64::from(samples[high]) * position.fract())
            / 65535.0
    }
    let linear: [f64; 3] = std::array::from_fn(|c| {
        curve(
            transform.decode_luts()[c].samples(),
            f64::from(rgb[c]) / 255.0,
        )
    });
    std::array::from_fn(|r| {
        let sum = (0..3)
            .map(|c| f64::from(transform.matrix()[r][c]) / 65536.0 * linear[c])
            .sum();
        let encoded = curve(transform.encode_luts()[r].samples(), sum);
        let calibrated = calibration.map_or(encoded, |curves| curve(curves[r].samples(), encoded));
        (calibrated * 255.0).round() as u8
    })
}

#[test]
fn packed_atlas_preserves_all_sixteen_bits_and_curve_boundaries() {
    let curve =
        TransferCurve::new((0..4096).map(|i| ((i * 65535) / 4095) as u16).collect()).unwrap();
    let transform = SdrColorTransform::new(
        [curve.clone(), TransferCurve::identity(), curve.clone()],
        [
            [MATRIX_SCALE, 0, 0],
            [0, MATRIX_SCALE, 0],
            [0, 0, MATRIX_SCALE],
        ],
        [curve.clone(), curve.clone(), curve.clone()],
    )
    .unwrap();
    let atlas = PackedAtlas::new(&transform, None, 256).unwrap();
    for (channel, original) in transform
        .decode_luts()
        .iter()
        .chain(transform.encode_luts())
        .enumerate()
    {
        let start = atlas.curves[channel][0] as usize;
        assert_eq!(atlas.curves[channel][1] as usize, original.samples().len());
        for (i, sample) in original.samples().iter().enumerate() {
            let pixel = &atlas.pixels[(start + i) * 4..(start + i + 1) * 4];
            assert_eq!(u16::from_be_bytes([pixel[0], pixel[1]]), *sample);
        }
    }
    assert!(PackedAtlas::new(&transform, None, 64).is_err());
}

#[test]
fn native_color_draw_matches_independent_curves_matrix_encoding_and_calibration() {
    seeddesk_test_seal::seal_test!();
    let mut software = SoftwareRendering::new().unwrap();
    let renderer = &mut software.renderer;
    let curve = |values: &[u16]| TransferCurve::new(values.to_vec()).unwrap();
    let transform = SdrColorTransform::new(
        [
            curve(&[0, 6000, 28000, 65535]),
            curve(&[1000, 17000, 65535]),
            curve(&[0, 65535]),
        ],
        [
            [32768, 16384, -8192],
            [8192, 49152, 16384],
            [65536, 0, 32768],
        ],
        [
            curve(&[0, 33000, 50000, 65535]),
            curve(&[0, 5000, 42000, 65535]),
            curve(&[2000, 65535]),
        ],
    )
    .unwrap();
    let calibration = [
        curve(&[3000, 23000, 60000]),
        curve(&[0, 42000]),
        curve(&[0, 65535]),
    ];
    let samples = [
        [0, 0, 0],
        [255, 255, 255],
        [113, 67, 201],
        [11, 29, 43],
        [250, 10, 0],
    ];
    let resources =
        ColorResources::prepare_legacy(renderer, &mut None, &transform, Some(&calibration), 4096)
            .unwrap();
    let input: Vec<u8> = samples
        .iter()
        .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
        .collect();
    let source = renderer
        .import_memory(&input, SUPPORTED_CAPTURE_FORMAT, (5, 1).into(), false)
        .unwrap();
    let mut target: GlesTexture = renderer
        .create_buffer(SUPPORTED_CAPTURE_FORMAT, (5, 1).into())
        .unwrap();
    let mut framebuffer = renderer.bind(&mut target).unwrap();
    let mut frame = renderer
        .render(&mut framebuffer, (5, 1).into(), Transform::Normal)
        .unwrap();
    let rectangle = SmithayRectangle::from_size((5, 1).into());
    resources
        .draw(
            &source,
            &mut frame,
            SmithayRectangle::from_size((5.0, 1.0).into()),
            rectangle,
            &[rectangle],
        )
        .unwrap();
    frame.finish().unwrap().wait().unwrap();
    let mapping = renderer
        .copy_framebuffer(
            &framebuffer,
            SmithayRectangle::from_size((5, 1).into()),
            SUPPORTED_CAPTURE_FORMAT,
        )
        .unwrap();
    let pixels = renderer.map_texture(&mapping).unwrap();
    for (i, rgb) in samples.into_iter().enumerate() {
        let expected = reference(&transform, Some(&calibration), rgb);
        for c in 0..3 {
            assert!(
                pixels[i * 4 + c].abs_diff(expected[c]) <= 1,
                "sample {i}, channel {c}: got {}, expected {}",
                pixels[i * 4 + c],
                expected[c]
            );
        }
        assert_eq!(pixels[i * 4 + 3], 255);
    }
}

use super::super::linear::{self, LinearPreparation, LinearRgba, WorkingRole, WORKING_FORMAT};
use super::*;
use crate::compositor::headless::software_rendering::SoftwareRendering;
use seeddesk_core::color::{ColorMatrix, MatrixTrcDescription};
use smithay::{
    backend::renderer::{Bind, Offscreen},
    utils::Transform,
};

fn description(primaries: SdrPrimaries, transfer: SdrTransfer) -> SdrImageDescription {
    SdrImageDescription::named(primaries, transfer)
}
fn srgb() -> SdrImageDescription {
    description(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24)
}
fn stage(d: &SdrImageDescription) -> WorkingToDestination {
    WorkingToDestination::new(d, SdrGamutMap::Perceptual).unwrap()
}
fn custom(curves: [TransferCurve; 3], native: bool) -> SdrImageDescription {
    let base = srgb().matrix_trc();
    SdrImageDescription::from_matrix_trc(
        MatrixTrcDescription::new(
            *base.device_to_d50(),
            if native {
                base.chromatic_adaptation().copied()
            } else {
                None
            },
            curves,
        )
        .unwrap(),
    )
}
fn rgba8(
    renderer: &mut GlesRenderer,
    values: &[[u8; 4]],
    size: (i32, i32),
    opaque: bool,
    inverted: bool,
) -> GlesTexture {
    renderer
        .import_memory(
            &values.iter().flatten().copied().collect::<Vec<_>>(),
            if opaque {
                Fourcc::Xbgr8888
            } else {
                Fourcc::Abgr8888
            },
            size.into(),
            inverted,
        )
        .unwrap()
}
#[track_caller]
fn close(actual: [f32; 4], expected: [f64; 4], tolerance: f64) {
    for c in 0..4 {
        assert!(
            actual[c].is_finite() && (f64::from(actual[c]) - expected[c]).abs() <= tolerance,
            "channel {c}: {actual:?}, expected {expected:?}, tolerance {tolerance}"
        );
    }
}
fn working_pixels(renderer: &mut GlesRenderer, source: &mut WorkingTexture) -> Vec<[f32; 4]> {
    linear::encoding_test_pixels(renderer, source).unwrap()
}
// Diagnostic FLOAT readback only; no Smithay HALF_FLOAT map or slice extension.
fn output_pixels(renderer: &mut GlesRenderer, texture: &mut GlesTexture) -> Vec<[f32; 4]> {
    let size = texture.size();
    let result = {
        let mut framebuffer = renderer.bind(texture).unwrap();
        let mut frame = renderer
            .render(&mut framebuffer, (size.w, size.h).into(), Transform::Normal)
            .unwrap();
        let mut pixels = vec![[0f32; 4]; size.w as usize * size.h as usize];
        frame
            .with_context(|gl| unsafe {
                gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, 0);
                gl.PixelStorei(ffi::PACK_ROW_LENGTH, 0);
                gl.PixelStorei(ffi::PACK_SKIP_PIXELS, 0);
                gl.PixelStorei(ffi::PACK_SKIP_ROWS, 0);
                gl.ReadPixels(
                    0,
                    0,
                    size.w,
                    size.h,
                    ffi::RGBA,
                    ffi::FLOAT,
                    pixels.as_mut_ptr().cast(),
                );
                assert_eq!(gl.GetError(), ffi::NO_ERROR);
            })
            .unwrap();
        let _ = frame.finish().unwrap();
        pixels
    };
    renderer.cleanup_texture_cache().unwrap();
    result
}
struct DrawRegion {
    src_origin: (f64, f64),
    src_size: (f64, f64),
    dst_size: (i32, i32),
}
fn draw_encoded(
    renderer: &mut GlesRenderer,
    output: &mut GlesTexture,
    lifetime: &RendererLifetime,
    encoder: &DestinationEncoder,
    source: &WorkingTexture,
    region: DrawRegion,
    alpha: EncodedAlpha,
) -> Result<()> {
    let output_size = output.size();
    let mut framebuffer = renderer.bind(output).unwrap();
    let mut frame = renderer
        .render(
            &mut framebuffer,
            (output_size.w, output_size.h).into(),
            Transform::Normal,
        )
        .unwrap();
    let dst = Rectangle::from_size(region.dst_size.into());
    let drawn = encoder.draw(
        source,
        &mut frame,
        lifetime,
        Rectangle::new(region.src_origin.into(), region.src_size.into()),
        dst,
        &[dst],
        alpha,
    );
    let _ = frame.finish().unwrap();
    drawn
}
fn draw_full_encoded(
    renderer: &mut GlesRenderer,
    output: &mut GlesTexture,
    lifetime: &RendererLifetime,
    encoder: &DestinationEncoder,
    source: &WorkingTexture,
    size: (i32, i32),
    alpha: EncodedAlpha,
) -> Result<()> {
    draw_encoded(
        renderer,
        output,
        lifetime,
        encoder,
        source,
        DrawRegion {
            src_origin: (0.0, 0.0),
            src_size: (size.0 as f64, size.1 as f64),
            dst_size: size,
        },
        alpha,
    )
}
fn encode(
    renderer: &mut GlesRenderer,
    lifetime: &RendererLifetime,
    encoder: &DestinationEncoder,
    source: &WorkingTexture,
    alpha: EncodedAlpha,
) -> Vec<[f32; 4]> {
    let size = source.size();
    let mut output: GlesTexture = renderer.create_buffer(WORKING_FORMAT, size).unwrap();
    draw_full_encoded(
        renderer,
        &mut output,
        lifetime,
        encoder,
        source,
        (size.w, size.h),
        alpha,
    )
    .unwrap();
    output_pixels(renderer, &mut output)
}
struct EncodingFixture {
    preparation: EncodingPreparation,
    pipeline: Rc<LinearPipeline>,
    lifetime: RendererLifetime,
    // Drop the EGL/GLES context last so every retained GL handle releases safely.
    software: SoftwareRendering,
}
impl EncodingFixture {
    fn new(lut_budget: usize) -> Self {
        let mut software = SoftwareRendering::new().unwrap();
        let lifetime = RendererLifetime::new(&software.renderer);
        let pipeline = LinearPreparation::new(4096)
            .prepare_for(&mut software.renderer, &lifetime)
            .unwrap();
        Self {
            preparation: EncodingPreparation::new(lut_budget),
            pipeline,
            lifetime,
            software,
        }
    }
    fn allocate(&mut self, size: (i32, i32), role: WorkingRole) -> WorkingTexture {
        self.pipeline
            .allocate(&mut self.software.renderer, size.into(), role)
            .unwrap()
    }
    fn filled(
        &mut self,
        size: (i32, i32),
        role: WorkingRole,
        values: &[[f32; 4]],
    ) -> WorkingTexture {
        let mut texture = self.allocate(size, role);
        fill(
            &self.pipeline,
            &mut self.software.renderer,
            &mut texture,
            values,
        );
        texture
    }
    fn rgba8(
        &mut self,
        values: &[[u8; 4]],
        size: (i32, i32),
        opaque: bool,
        inverted: bool,
    ) -> GlesTexture {
        rgba8(&mut self.software.renderer, values, size, opaque, inverted)
    }
    fn prepare_source(&mut self, source: &SourceToWorking) -> Rc<SourceDecoder> {
        self.preparation
            .prepare_source(&mut self.software.renderer, &self.lifetime, source)
            .unwrap()
    }
    fn prepare_destination(
        &mut self,
        destination: &WorkingToDestination,
        calibration: Option<&[TransferCurve; 3]>,
    ) -> Rc<DestinationEncoder> {
        self.preparation
            .prepare_destination(
                &mut self.software.renderer,
                &self.lifetime,
                destination,
                calibration,
            )
            .unwrap()
    }
    fn prepare_public_encoder(&mut self) -> Rc<DestinationEncoder> {
        self.preparation
            .prepare_public_encoder(&mut self.software.renderer, &self.lifetime)
            .unwrap()
    }
    fn decode_into(
        &mut self,
        decoder: &SourceDecoder,
        encoded: &GlesTexture,
        working: &mut WorkingTexture,
        mode: AlphaMode,
    ) -> Result<SyncPoint> {
        let context_id = self.software.renderer.context_id();
        decoder.decode_into(
            &self.pipeline,
            &mut self.software.renderer,
            &self.lifetime,
            encoded,
            context_id,
            working,
            mode,
        )
    }
    fn working_pixels(&mut self, source: &mut WorkingTexture) -> Vec<[f32; 4]> {
        working_pixels(&mut self.software.renderer, source)
    }
    fn encode(
        &mut self,
        encoder: &DestinationEncoder,
        source: &WorkingTexture,
        alpha: EncodedAlpha,
    ) -> Vec<[f32; 4]> {
        encode(
            &mut self.software.renderer,
            &self.lifetime,
            encoder,
            source,
            alpha,
        )
    }
    fn compose_texture(
        &mut self,
        target: &mut WorkingTexture,
        source: &WorkingTexture,
        opacity: f32,
    ) {
        let src = source.size();
        let dst = target.size();
        let _ = self
            .pipeline
            .compose(
                &mut self.software.renderer,
                target,
                Some(LinearRgba::TRANSPARENT),
                |frame| {
                    frame.texture(
                        source,
                        Rectangle::from_size((src.w as f64, src.h as f64).into()),
                        Rectangle::from_size((dst.w, dst.h).into()),
                        opacity,
                    )
                },
            )
            .unwrap();
    }
}
fn fill(
    pipeline: &LinearPipeline,
    renderer: &mut GlesRenderer,
    source: &mut WorkingTexture,
    values: &[[f32; 4]],
) {
    let size = source.size();
    let _ = pipeline
        .compose(renderer, source, Some(LinearRgba::TRANSPARENT), |frame| {
            for (i, value) in values.iter().enumerate() {
                frame.solid(
                    Rectangle::new(
                        ((i as i32) % size.w, (i as i32) / size.w).into(),
                        (1, 1).into(),
                    ),
                    LinearRgba::premultiplied(*value)?,
                    1.0,
                )?;
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn native_decode_distinguishes_toes_and_intrinsic_alpha_from_surface_opacity() {
    seeddesk_test_seal::seal_test!();
    let mut f = EncodingFixture::new(200_000);
    let values = [
        [10, 10, 10, 255],
        [8, 4, 2, 16],
        [91, 72, 33, 0],
        [128, 64, 192, 255],
    ];
    let encoded = f.rgba8(&values, (4, 1), false, false);
    let mut working = f.allocate((4, 1), WorkingRole::Source);
    for transfer in [SdrTransfer::CompoundPower24, SdrTransfer::Gamma22] {
        let source = SourceToWorking::new(&description(SdrPrimaries::Srgb, transfer)).unwrap();
        let decoder = f.prepare_source(&source);
        for mode in [AlphaMode::Premultiplied, AlphaMode::Straight] {
            let sync = f
                .decode_into(&decoder, &encoded, &mut working, mode)
                .unwrap();
            sync.wait().unwrap();
            let actual = f.working_pixels(&mut working);
            let expected: Vec<_> = values
                .iter()
                .map(|v| {
                    source
                        .decode_to_working(v.map(|v| f64::from(v) / 255.0), mode)
                        .unwrap()
                })
                .collect();
            // Store scalar reference in native FP16 to match Mesa render-target truncation instead
            // of widening tolerance.
            let mut reference = f.filled(
                (4, 1),
                WorkingRole::Probe,
                &expected
                    .iter()
                    .map(|v| v.rgba().map(|v| v as f32))
                    .collect::<Vec<_>>(),
            );
            assert_eq!(
                actual,
                f.working_pixels(&mut reference),
                "native decode versus independently stored scalar reference"
            );
            // Independent analytic toe golden; named sRGB differs markedly from gamma22.
            let analytic = match transfer {
                SdrTransfer::CompoundPower24 => (10.0 / 255.0) / 12.92,
                SdrTransfer::Gamma22 => (10.0f64 / 255.0).powf(2.2),
            };
            assert!((f64::from(actual[0][0]) - analytic).abs() < 0.00002);
            assert_eq!(actual[2], [0.0; 4]);
            let mut scene = f.allocate((4, 1), WorkingRole::Scene);
            f.compose_texture(&mut scene, &working, 0.375);
            for (a, decoded) in f.working_pixels(&mut scene).into_iter().zip(&actual) {
                close(a, decoded.map(|v| f64::from(v) * 0.375), 0.00025);
            }
        }
    }
    let opaque = f.rgba8(&values, (4, 1), true, false);
    let source = SourceToWorking::new(&srgb()).unwrap();
    let decoder = f.prepare_source(&source);
    let _decode_sync = f
        .decode_into(&decoder, &opaque, &mut working, AlphaMode::Premultiplied)
        .unwrap();
    let actual = f.working_pixels(&mut working);
    for (a, v) in actual.into_iter().zip(values) {
        let rgb = source
            .decode_rgb([v[0], v[1], v[2]].map(|v| f64::from(v) / 255.0))
            .unwrap();
        close(a, [rgb[0], rgb[1], rgb[2], 1.0], 0.0006);
    }
}

#[test]
fn native_p3_decode_preserves_signed_storage_and_precedes_spatial_interpolation() {
    seeddesk_test_seal::seal_test!();
    let mut f = EncodingFixture::new(100_000);
    let source = SourceToWorking::new(&description(
        SdrPrimaries::DisplayP3,
        SdrTransfer::CompoundPower24,
    ))
    .unwrap();
    let decoder = f.prepare_source(&source);
    let encoded = f.rgba8(&[[255, 0, 0, 255], [0, 255, 0, 255]], (2, 1), false, false);
    let mut working = f.allocate((2, 1), WorkingRole::Source);
    let _decode_sync = f
        .decode_into(&decoder, &encoded, &mut working, AlphaMode::Straight)
        .unwrap();
    let retained = f.working_pixels(&mut working);
    assert!(retained.iter().any(|v| v[0] > 1.0));
    assert!(retained.iter().any(|v| v[0] < 0.0));
    let mut scene = f.allocate((1, 1), WorkingRole::Scene);
    f.compose_texture(&mut scene, &working, 1.0);
    let a = source.decode_rgb([1.0, 0.0, 0.0]).unwrap();
    let b = source.decode_rgb([0.0, 1.0, 0.0]).unwrap();
    let actual = f.working_pixels(&mut scene)[0];
    close(
        actual,
        [
            (a[0] + b[0]) / 2.0,
            (a[1] + b[1]) / 2.0,
            (a[2] + b[2]) / 2.0,
            1.0,
        ],
        0.001,
    );
    let wrong = source.decode_rgb([0.5, 0.5, 0.0]).unwrap();
    assert!((f64::from(actual[0]) - wrong[0]).abs() > 0.1);
}

#[test]
fn native_decode_orientation_centres_then_integer_crop_are_exact() {
    seeddesk_test_seal::seal_test!();
    let mut f = EncodingFixture::new(100_000);
    let identity = custom(std::array::from_fn(|_| TransferCurve::identity()), true);
    let decoder = f.prepare_source(&SourceToWorking::new(&identity).unwrap());
    let encoder = f.prepare_destination(&stage(&identity), None);
    let values = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
        [255, 0, 255, 255],
        [0, 255, 255, 255],
    ];
    let mut orientations = Vec::new();
    for inverted in [false, true] {
        let encoded = f.rgba8(&values, (3, 2), false, inverted);
        let mut working = f.allocate((3, 2), WorkingRole::Source);
        let _decode_sync = f
            .decode_into(&decoder, &encoded, &mut working, AlphaMode::Straight)
            .unwrap();
        let actual = f.working_pixels(&mut working);
        // Every original centre survives, in the exact native import orientation.
        for (i, pixel) in actual.iter().enumerate() {
            let row = if inverted { 1 - i / 3 } else { i / 3 };
            close(
                *pixel,
                values[row * 3 + i % 3].map(|v| f64::from(v) / 255.0),
                0.0006,
            );
        }
        let mut output: GlesTexture = f
            .software
            .renderer
            .create_buffer(WORKING_FORMAT, (1, 2).into())
            .unwrap();
        draw_encoded(
            &mut f.software.renderer,
            &mut output,
            &f.lifetime,
            &encoder,
            &working,
            DrawRegion {
                src_origin: (1.0, 0.0),
                src_size: (1.0, 2.0),
                dst_size: (1, 2),
            },
            EncodedAlpha::OpaqueOverBlack,
        )
        .unwrap();
        let cropped = output_pixels(&mut f.software.renderer, &mut output);
        close(cropped[0], actual[1].map(f64::from), 0.001);
        close(cropped[1], actual[4].map(f64::from), 0.001);
        orientations.push(actual);
    }
    assert_eq!(orientations[0][..3], orientations[1][3..]);
}

#[test]
fn native_destination_matches_core_gamut_unequal_trcs_and_separate_calibration_once() {
    seeddesk_test_seal::seal_test!();
    let mut f = EncodingFixture::new(300_000);
    let curves = [
        TransferCurve::srgb_decode(),
        TransferCurve::new(vec![0, 4096, 20000, 65535]).unwrap(),
        TransferCurve::identity(),
    ];
    let calibration = [
        TransferCurve::new(vec![1024, 48000]).unwrap(),
        TransferCurve::new(vec![0, 32768, 60000]).unwrap(),
        TransferCurve::new(vec![4000, 65535]).unwrap(),
    ];
    let values = [
        [-0.2, 0.8, 1.4, 1.0],
        [1.3, -0.1, 0.2, 1.0],
        [0.18, 0.003, 0.75, 1.0],
        [2.0, 2.0, 2.0, 1.0],
        [-0.2, -0.2, -0.2, 1.0],
    ];
    let mut source = f.filled((5, 1), WorkingRole::Scene, &values);
    // Expected values use actual FP16 retained inputs, explicitly separating
    // input quantization from canonical inverse and final output-store rounding.
    let retained = f.working_pixels(&mut source);
    for native in [false, true] {
        let destination = stage(&custom(curves.clone(), native))
            .with_linear_adjustment(
                ColorMatrix::from_linear([[0.8, 0.1, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.9]])
                    .unwrap(),
            )
            .unwrap();
        for calibrate in [false, true] {
            let encoder = f.prepare_destination(&destination, calibrate.then_some(&calibration));
            let actual = f.encode(&encoder, &source, EncodedAlpha::OpaqueOverBlack);
            for (a, input) in actual.into_iter().zip(&retained) {
                let encoded = destination
                    .encode_linear_rgb([input[0], input[1], input[2]].map(f64::from))
                    .unwrap();
                let expected: [f64; 3] = std::array::from_fn(|c| {
                    if calibrate {
                        calibration[c].sample(encoded[c]).unwrap()
                    } else {
                        encoded[c]
                    }
                });
                close(a, [expected[0], expected[1], expected[2], 1.0], 0.00055);
            }
        }
    }
}

#[test]
fn native_inverse_uses_forward_lower_bound_plateaus_endpoints_and_nearblack() {
    seeddesk_test_seal::seal_test!();
    let mut f = EncodingFixture::new(200_000);
    let plateau = TransferCurve::new(vec![4096, 32768, 32768, 32768, 60000]).unwrap();
    let desc = custom(
        [
            plateau.clone(),
            TransferCurve::srgb_decode(),
            TransferCurve::new(vec![10000, 50000]).unwrap(),
        ],
        true,
    );
    let destination = stage(&desc);
    let encoder = f.prepare_destination(&destination, None);
    let values = [
        [0.5, 0.0001, 0.0, 1.0],
        [0.5004883, 0.0005, 1.0, 1.0],
        [0.0, 0.003, 0.1, 1.0],
        [1.0, 0.01, 0.9, 1.0],
    ];
    let mut source = f.filled((4, 1), WorkingRole::Scene, &values);
    let retained = f.working_pixels(&mut source);
    let actual = f.encode(&encoder, &source, EncodedAlpha::OpaqueOverBlack);
    for (a, input) in actual.iter().zip(&retained) {
        let expected = destination
            .encode_linear_rgb([input[0], input[1], input[2]].map(f64::from))
            .unwrap();
        close(*a, [expected[0], expected[1], expected[2], 1.0], 0.00055);
    }
    // Original numeric inverse goldens: plateau sides, endpoint saturation,
    // and a toe that uniform inverse-LUT interpolation cannot approximate.
    assert!((actual[0][0] - 0.25).abs() < 0.0003);
    assert!((actual[1][0] - 0.75).abs() <= 0.0005);
    assert_eq!(actual[2][0], 0.0);
    assert_eq!(actual[3][0], 1.0);
    assert!((actual[0][1] - 0.00129).abs() < 0.00008);
    assert_eq!(actual[0][2], 0.0);
    assert_eq!(actual[1][2], 1.0);
}

#[test]
fn native_public_encoder_and_output_alpha_contracts_do_not_bypass_srgb() {
    seeddesk_test_seal::seal_test!();
    let mut f = EncodingFixture::new(200_000);
    let adjusted = stage(&srgb())
        .with_linear_adjustment(
            ColorMatrix::from_linear([[0.4, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.6]]).unwrap(),
        )
        .unwrap();
    let calibration = std::array::from_fn(|_| TransferCurve::new(vec![1000, 32000]).unwrap());
    let physical = f.prepare_destination(&adjusted, Some(&calibration));
    let public = f.prepare_public_encoder();
    let source = f.filled(
        (2, 1),
        WorkingRole::Scene,
        &[[0.125, 0.25, 0.0625, 0.5], [0.0; 4]],
    );
    let physical_pixels = f.encode(&physical, &source, EncodedAlpha::OpaqueOverBlack);
    for alpha in [
        EncodedAlpha::OpaqueOverBlack,
        EncodedAlpha::Straight,
        EncodedAlpha::Premultiplied,
    ] {
        let actual = f.encode(&public, &source, alpha);
        let input = if matches!(alpha, EncodedAlpha::OpaqueOverBlack) {
            [0.125, 0.25, 0.0625]
        } else {
            [0.25, 0.5, 0.125]
        };
        let mut expected = stage(&srgb()).encode_linear_rgb(input).unwrap();
        if matches!(alpha, EncodedAlpha::Premultiplied) {
            expected = expected.map(|v| v * 0.5);
        }
        close(
            actual[0],
            [
                expected[0],
                expected[1],
                expected[2],
                if matches!(alpha, EncodedAlpha::OpaqueOverBlack) {
                    1.0
                } else {
                    0.5
                },
            ],
            0.00055,
        );
        assert!(
            actual[0][0]
                > if matches!(alpha, EncodedAlpha::Premultiplied) {
                    0.25
                } else {
                    0.35
                }
        );
        assert!((actual[0][0] - physical_pixels[0][0]).abs() > 0.1);
        close(
            actual[1],
            [
                0.0,
                0.0,
                0.0,
                if matches!(alpha, EncodedAlpha::OpaqueOverBlack) {
                    1.0
                } else {
                    0.0
                },
            ],
            0.0,
        );
    }
}

#[test]
fn native_resources_refuse_foreign_context_and_bad_geometry_without_hot_allocations() {
    seeddesk_test_seal::seal_test!();
    let mut f = EncodingFixture::new(200_000);
    let mut second = SoftwareRendering::new().unwrap();
    let foreign = second.renderer.context_id();
    let stage = SourceToWorking::new(&srgb()).unwrap();
    let decoder = f.prepare_source(&stage);
    assert!(Rc::ptr_eq(&decoder, &f.prepare_source(&stage)));
    let encoder = f.prepare_public_encoder();
    assert!(Rc::ptr_eq(&encoder, &f.prepare_public_encoder()));
    let retained = f.preparation.retained_lut_bytes();
    let atlas_id = decoder.resources.atlas.tex_id();
    let encoded = f.rgba8(&[[64, 128, 192, 255]], (1, 1), false, false);
    let mut source = f.allocate((1, 1), WorkingRole::Source);
    assert!(matches!(
        decoder.decode_into(
            &f.pipeline,
            &mut f.software.renderer,
            &f.lifetime,
            &encoded,
            foreign,
            &mut source,
            AlphaMode::Straight
        ),
        Err(EncodingError::ForeignContext)
    ));
    assert!(matches!(
        decoder.decode_into(
            &f.pipeline,
            &mut second.renderer,
            &f.lifetime,
            &encoded,
            f.software.renderer.context_id(),
            &mut source,
            AlphaMode::Straight
        ),
        Err(EncodingError::ForeignContext)
    ));
    let mut bad_size = f.allocate((2, 1), WorkingRole::Source);
    assert!(matches!(
        f.decode_into(&decoder, &encoded, &mut bad_size, AlphaMode::Straight),
        Err(EncodingError::Linear(LinearError::InvalidSize))
    ));
    let mut retained_output: GlesTexture = f
        .software
        .renderer
        .create_buffer(WORKING_FORMAT, (1, 1).into())
        .unwrap();
    let output_id = retained_output.tex_id();
    for _ in 0..4 {
        let _decode_sync = f
            .decode_into(&decoder, &encoded, &mut source, AlphaMode::Straight)
            .unwrap();
        draw_full_encoded(
            &mut f.software.renderer,
            &mut retained_output,
            &f.lifetime,
            &encoder,
            &source,
            (1, 1),
            EncodedAlpha::OpaqueOverBlack,
        )
        .unwrap();
        f.software.renderer.cleanup_texture_cache().unwrap();
        assert_eq!(retained_output.tex_id(), output_id);
        assert_eq!(f.preparation.retained_lut_bytes(), retained);
        assert_eq!(decoder.resources.atlas.tex_id(), atlas_id);
    }
    let mut output: GlesTexture = f
        .software
        .renderer
        .create_buffer(WORKING_FORMAT, (2, 1).into())
        .unwrap();
    for (src_origin, src_size) in [((0.0, 0.0), (1.0, 1.0)), ((0.5, 0.0), (2.0, 1.0))] {
        assert!(matches!(
            draw_encoded(
                &mut f.software.renderer,
                &mut output,
                &f.lifetime,
                &encoder,
                &source,
                DrawRegion {
                    src_origin,
                    src_size,
                    dst_size: (2, 1),
                },
                EncodedAlpha::OpaqueOverBlack
            ),
            Err(EncodingError::InvalidGeometry)
        ));
    }
    let foreign_pipeline = LinearPreparation::new(1024)
        .prepare(&mut second.renderer)
        .unwrap();
    let foreign_source = foreign_pipeline
        .allocate(&mut second.renderer, (1, 1).into(), WorkingRole::Source)
        .unwrap();
    assert!(matches!(
        draw_full_encoded(
            &mut f.software.renderer,
            &mut output,
            &f.lifetime,
            &encoder,
            &foreign_source,
            (1, 1),
            EncodedAlpha::OpaqueOverBlack
        ),
        Err(EncodingError::Linear(LinearError::ForeignContext))
    ));
}

#[test]
fn lut_budget_counts_rollback_and_recovers_after_denied_candidate() {
    seeddesk_test_seal::seal_test!();
    let mut first = SoftwareRendering::new().unwrap();
    let mut second = SoftwareRendering::new().unwrap();
    let first_lifetime = RendererLifetime::new(&first.renderer);
    let second_lifetime = RendererLifetime::new(&second.renderer);
    let source = SourceToWorking::new(&srgb()).unwrap();
    let mut preparation = EncodingPreparation::new(49_152);
    let active = preparation
        .prepare_source(&mut first.renderer, &first_lifetime, &source)
        .unwrap();
    let rollback = active.clone();
    assert_eq!(preparation.retained_lut_bytes(), 49_152);
    assert!(matches!(
        preparation.prepare_source(&mut second.renderer, &second_lifetime, &source),
        Err(EncodingError::BudgetExceeded { .. })
    ));
    assert_eq!(preparation.retained_lut_bytes(), 49_152);
    drop(active);
    assert!(preparation
        .prepare_source(&mut second.renderer, &second_lifetime, &source)
        .is_err());
    drop(rollback);
    assert_eq!(preparation.retained_lut_bytes(), 0);
    let recovered = preparation
        .prepare_source(&mut second.renderer, &second_lifetime, &source)
        .unwrap();
    assert!(Rc::ptr_eq(
        &recovered,
        &preparation
            .prepare_source(&mut second.renderer, &second_lifetime, &source)
            .unwrap()
    ));
    let curves: [TransferCurve; 3] = std::array::from_fn(|_| {
        TransferCurve::new((0..4096).map(|i| ((i * 65535) / 4095) as u16).collect()).unwrap()
    });
    let atlas = Atlas::pack(curves.clone().into_iter().chain(curves), 256).unwrap();
    assert_eq!(atlas.pixels.len(), 98_304);
    assert!(Atlas::pack([TransferCurve::identity()], 1).is_err());
    let budget = Budget::unlimited();
    let _maximum = budget.charge(usize::MAX).unwrap();
    assert!(matches!(budget.charge(1), Err(LinearError::InvalidSize)));
}

fn raw_state(gl: &ffi::Gles2) -> [i32; 9] {
    let mut state = [0; 9];
    unsafe {
        gl.GetIntegerv(ffi::ACTIVE_TEXTURE, &mut state[0]);
        gl.ActiveTexture(ffi::TEXTURE1);
        gl.GetIntegerv(ffi::TEXTURE_BINDING_2D, &mut state[1]);
        gl.ActiveTexture(state[0] as u32);
        state[2] = i32::from(gl.IsEnabled(ffi::BLEND));
        for (parameter, value) in [
            ffi::BLEND_EQUATION_RGB,
            ffi::BLEND_EQUATION_ALPHA,
            ffi::BLEND_SRC_RGB,
            ffi::BLEND_DST_RGB,
            ffi::BLEND_SRC_ALPHA,
            ffi::BLEND_DST_ALPHA,
        ]
        .into_iter()
        .zip(&mut state[3..])
        {
            gl.GetIntegerv(parameter, value);
        }
    }
    state
}
#[test]
fn native_encoding_restores_extra_sampler_and_blend_on_success_and_uniform_failure() {
    seeddesk_test_seal::seal_test!();
    let mut f = EncodingFixture::new(200_000);
    let decoder = f.prepare_source(&SourceToWorking::new(&srgb()).unwrap());
    let encoder = f.prepare_public_encoder();
    let encoded = f.rgba8(&[[64, 128, 192, 128]], (1, 1), false, false);
    let mut working = f.allocate((1, 1), WorkingRole::Source);
    let mut output: GlesTexture = f
        .software
        .renderer
        .create_buffer(WORKING_FORMAT, (1, 1).into())
        .unwrap();
    let invalid = f.software.renderer.compile_custom_texture_shader("#version 100\n//_DEFINES_\n#if defined(EXTERNAL)\n#extension GL_OES_EGL_image_external : require\nuniform highp samplerExternalOES tex;\n#else\nuniform highp sampler2D tex;\n#endif\nprecision highp float; uniform float alpha; varying vec2 v_coords; void main() { gl_FragColor = texture2D(tex,v_coords)*alpha; }", &[]).unwrap();
    f.software
        .renderer
        .with_context(|gl| unsafe {
            gl.ActiveTexture(ffi::TEXTURE1);
            gl.BindTexture(ffi::TEXTURE_2D, encoded.tex_id());
            gl.ActiveTexture(ffi::TEXTURE3);
        })
        .unwrap();
    let before = f.software.renderer.with_context(raw_state).unwrap();
    let _decode_sync = f
        .decode_into(&decoder, &encoded, &mut working, AlphaMode::Straight)
        .unwrap();
    // Begin/end of a native frame owns ordinary renderer blend state. The
    // extra sampler/active unit scope also spans that boundary in source decode.
    let after = f.software.renderer.with_context(raw_state).unwrap();
    assert_eq!(&before[..2], &after[..2]);
    for failure in [false, true] {
        let mut framebuffer_id = 0;
        {
            let mut fb = f.software.renderer.bind(&mut output).unwrap();
            let mut frame = f
                .software
                .renderer
                .render(&mut fb, (1, 1).into(), Transform::Normal)
                .unwrap();
            frame
                .with_context(|gl| unsafe {
                    gl.GetIntegerv(ffi::FRAMEBUFFER_BINDING, &mut framebuffer_id);
                    gl.Disable(ffi::BLEND);
                    gl.BlendEquationSeparate(ffi::FUNC_REVERSE_SUBTRACT, ffi::FUNC_SUBTRACT);
                    gl.BlendFuncSeparate(ffi::SRC_ALPHA, ffi::ONE, ffi::ZERO, ffi::ONE);
                    gl.ActiveTexture(ffi::TEXTURE3);
                })
                .unwrap();
            let before = frame.with_context(raw_state).unwrap();
            let saved = frame
                .with_context(|gl| AtlasBinding::bind(gl, &encoder.resources.atlas))
                .unwrap();
            let drawn = working.encode_to(
                &mut frame,
                Rectangle::from_size((1.0, 1.0).into()),
                Rectangle::from_size((1, 1).into()),
                &[Rectangle::from_size((1, 1).into())],
                if failure {
                    &invalid
                } else {
                    &encoder.resources.program
                },
                &encoder.resources.uniforms[0],
            );
            frame.with_context(|gl| saved.restore(gl)).unwrap();
            if failure {
                assert!(
                    matches!(drawn, Err(LinearError::Renderer { source, .. }) if matches!(source.as_ref(), GlesError::UnknownUniform(_)))
                );
            } else {
                drawn.unwrap();
            }
            assert_eq!(before, frame.with_context(raw_state).unwrap());
            let _ = frame.finish().unwrap();
        }
        f.software.renderer.cleanup_texture_cache().unwrap();
        assert_ne!(framebuffer_id, 0);
        assert!(!f
            .software
            .renderer
            .with_context(|gl| unsafe { gl.IsFramebuffer(framebuffer_id as u32) != ffi::FALSE })
            .unwrap());
    }
    f.preparation.source = None;
    let mut broken = Rc::try_unwrap(decoder).ok().unwrap();
    broken.resources.program = invalid;
    let before = f.software.renderer.with_context(raw_state).unwrap();
    let binds = f.pipeline.framebuffer_binds();
    assert!(
        matches!(f.decode_into(&broken, &encoded, &mut working, AlphaMode::Straight),
        Err(EncodingError::Linear(LinearError::Renderer { source, .. })) if matches!(source.as_ref(), GlesError::UnknownUniform(_)))
    );
    assert_eq!(f.pipeline.framebuffer_binds(), binds + 1);
    assert_eq!(
        &before[..2],
        &f.software.renderer.with_context(raw_state).unwrap()[..2]
    );
}

#[test]
fn canonical_cache_revisions_and_capability_changes_refuse_stale_resources() {
    seeddesk_test_seal::seal_test!();
    let mut f = EncodingFixture::new(200_000);
    let original = SourceToWorking::new(&srgb()).unwrap();
    let old = f.prepare_source(&original);
    let revised =
        SourceToWorking::new(&description(SdrPrimaries::Srgb, SdrTransfer::Gamma22)).unwrap();
    let new = f.prepare_source(&revised);
    assert!(!Rc::ptr_eq(&old, &new));
    f.preparation.source = None;
    let mut stale = Rc::try_unwrap(new).ok().unwrap();
    stale.resources.key.capabilities.clear();
    let encoded = f.rgba8(&[[0, 0, 0, 255]], (1, 1), false, false);
    let mut working = f.allocate((1, 1), WorkingRole::Source);
    assert!(matches!(
        f.decode_into(&stale, &encoded, &mut working, AlphaMode::Straight),
        Err(EncodingError::CapabilitiesChanged)
    ));
    let public = f.prepare_public_encoder();
    let adjusted = stage(&srgb())
        .with_linear_adjustment(
            ColorMatrix::from_linear([[0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.5]]).unwrap(),
        )
        .unwrap();
    let changed = f.prepare_destination(&adjusted, None);
    assert!(!Rc::ptr_eq(&public, &changed));
}

#[test]
fn native_lut_resources_refuse_a_different_context_in_the_same_sharing_group() {
    seeddesk_test_seal::seal_test!();
    use smithay::backend::egl::EGLContext;
    let mut f = EncodingFixture::new(300_000);
    let stage = SourceToWorking::new(&srgb()).unwrap();
    let decoder = f.prepare_source(&stage);
    let encoder = f.prepare_public_encoder();
    let context = EGLContext::new_shared(
        f.software.renderer.egl_context().display(),
        f.software.renderer.egl_context(),
    )
    .unwrap();
    let mut shared = unsafe { GlesRenderer::new(context) }.unwrap();
    let shared_lifetime = RendererLifetime::new(&shared);
    assert_eq!(
        f.software.renderer.context_id(),
        shared.context_id(),
        "Smithay IDs identify the sharing group"
    );
    let encoded = f.rgba8(&[[128, 64, 32, 255]], (1, 1), false, false);
    let mut working = f.allocate((1, 1), WorkingRole::Source);
    assert!(matches!(
        decoder.decode_into(
            &f.pipeline,
            &mut shared,
            &shared_lifetime,
            &encoded,
            f.software.renderer.context_id(),
            &mut working,
            AlphaMode::Straight
        ),
        Err(EncodingError::ForeignContext)
    ));
    let distinct = f
        .preparation
        .prepare_source(&mut shared, &shared_lifetime, &stage)
        .unwrap();
    assert!(!Rc::ptr_eq(&decoder, &distinct));
    let mut output: GlesTexture = shared.create_buffer(WORKING_FORMAT, (1, 1).into()).unwrap();
    assert!(matches!(
        draw_full_encoded(
            &mut shared,
            &mut output,
            &shared_lifetime,
            &encoder,
            &working,
            (1, 1),
            EncodedAlpha::OpaqueOverBlack
        ),
        Err(EncodingError::ForeignContext)
    ));
    let _decode_sync = f
        .decode_into(&decoder, &encoded, &mut working, AlphaMode::Straight)
        .unwrap();
    let shared_encoder = f
        .preparation
        .prepare_public_encoder(&mut shared, &shared_lifetime)
        .unwrap();
    let pixels = encode(
        &mut shared,
        &shared_lifetime,
        &shared_encoder,
        &working,
        EncodedAlpha::OpaqueOverBlack,
    );
    close(
        pixels[0],
        [128.0 / 255.0, 64.0 / 255.0, 32.0 / 255.0, 1.0],
        0.001,
    );
}

#[test]
fn expired_owner_and_fresh_marker_refuse_old_resources_even_with_identical_native_ids() {
    seeddesk_test_seal::seal_test!();
    let mut software = SoftwareRendering::new().unwrap();
    let renderer = &mut software.renderer;
    let owner = RendererLifetime::new(renderer);
    let previous = owner.key(renderer).unwrap();
    let mut linear = LinearPreparation::new(4096);
    let pipeline = linear.prepare_for(renderer, &owner).unwrap();
    let mut preparation = EncodingPreparation::new(400_000);
    let stage = SourceToWorking::new(&srgb()).unwrap();
    let decoder = preparation
        .prepare_source(renderer, &owner, &stage)
        .unwrap();
    let encoder = preparation
        .prepare_public_encoder(renderer, &owner)
        .unwrap();
    let encoded = rgba8(renderer, &[[128, 64, 32, 255]], (1, 1), false, false);
    let mut source = pipeline
        .allocate(renderer, (1, 1).into(), WorkingRole::Source)
        .unwrap();
    // Retire the owner while native numeric IDs deliberately stay identical:
    // this proves nonce identity without relying on a driver recycling handles.
    drop(owner);
    assert!(previous
        .check(
            renderer.context_id(),
            renderer.egl_context().get_context_handle() as usize
        )
        .is_err());
    let owner = RendererLifetime::new(renderer);
    assert_ne!(previous, owner.key(renderer).unwrap());
    assert!(matches!(
        pipeline.allocate(renderer, (1, 1).into(), WorkingRole::Source),
        Err(LinearError::ForeignContext)
    ));
    assert!(matches!(
        decoder.decode_into(
            &pipeline,
            renderer,
            &owner,
            &encoded,
            renderer.context_id(),
            &mut source,
            AlphaMode::Straight
        ),
        Err(EncodingError::ForeignContext)
    ));
    let mut output: GlesTexture = renderer
        .create_buffer(WORKING_FORMAT, (1, 1).into())
        .unwrap();
    assert!(matches!(
        draw_full_encoded(
            renderer,
            &mut output,
            &owner,
            &encoder,
            &source,
            (1, 1),
            EncodedAlpha::OpaqueOverBlack
        ),
        Err(EncodingError::ForeignContext)
    ));
    let fresh = preparation
        .prepare_source(renderer, &owner, &stage)
        .unwrap();
    assert!(!Rc::ptr_eq(&decoder, &fresh));
    let fresh_pipeline = linear.prepare_for(renderer, &owner).unwrap();
    assert!(!Rc::ptr_eq(&pipeline, &fresh_pipeline));
    let _decode_sync = fresh
        .decode_into(
            &fresh_pipeline,
            renderer,
            &owner,
            &encoded,
            renderer.context_id(),
            &mut source,
            AlphaMode::Straight,
        )
        .unwrap();
}

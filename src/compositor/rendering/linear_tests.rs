use super::*;
use crate::compositor::headless::software_rendering::SoftwareRendering;
use smithay::backend::egl::{EGLContext, EGLDevice, EGLDisplay};

// Independent readback helper and scalar goldens; it does not call the
// production probe or evaluator. Reads actual native RGBA float pixels.
fn pixels(renderer: &mut GlesRenderer, texture: &mut WorkingTexture) -> Vec<[f32; 4]> {
    let size = texture.size();
    let mut framebuffer = renderer.bind(&mut texture.texture).unwrap();
    let mut frame = renderer
        .render(&mut framebuffer, (size.w, size.h).into(), Transform::Normal)
        .unwrap();
    let mut result = vec![[0.0f32; 4]; size.w as usize * size.h as usize];
    frame
        .with_context(|gl| unsafe {
            let mut pack = 0;
            gl.GetIntegerv(ffi::PIXEL_PACK_BUFFER_BINDING, &mut pack);
            gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, 0);
            gl.ReadPixels(
                0,
                0,
                size.w,
                size.h,
                ffi::RGBA,
                ffi::FLOAT,
                result.as_mut_ptr().cast(),
            );
            let error = gl.GetError();
            gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, pack as u32);
            assert_eq!(error, ffi::NO_ERROR, "independent float readback");
        })
        .unwrap();
    let _ = frame.finish().unwrap();
    result
}
fn close(actual: [f32; 4], expected: [f64; 4]) {
    // FP16 round-to-nearest has <= 2^-11 relative error for normal values;
    // allow four such errors across stored sources, interpolation and blending.
    for c in 0..4 {
        let tolerance = 0.002 * expected[c].abs().max(1.0);
        assert!(
            actual[c].is_finite() && (f64::from(actual[c]) - expected[c]).abs() <= tolerance,
            "channel {c}: got {}, expected {} +/- {tolerance}",
            actual[c],
            expected[c]
        );
    }
}

#[test]
fn actual_fp16_probe_is_retained_and_signed_values_blend_with_opacity() {
    seeddesk_test_seal::seal_test!();
    let mut software = SoftwareRendering::new().unwrap();
    let renderer = &mut software.renderer;
    let mut preparation = LinearPreparation::new(1024);
    let pipeline = preparation.prepare(renderer).unwrap();
    assert!(Rc::ptr_eq(
        &pipeline,
        &preparation.prepare(renderer).unwrap()
    ));
    assert_eq!(preparation.retained_bytes(), 24); // retained 2x1 + 1x1 probes
    let mut source = pipeline
        .allocate(renderer, (1, 1).into(), WorkingRole::Source)
        .unwrap();
    let mut target = pipeline
        .allocate(renderer, (1, 1).into(), WorkingRole::Scene)
        .unwrap();
    assert_eq!(source.domain(), WorkingDomain::PremultipliedLinearSrgbD65);
    let samples = [
        ([-0.375, 1.75, 0.0625, 0.25], [1.25, -0.625, 2.75, 0.5]),
        ([2.2, -1.3, 0.18, 1.0], [-0.71, 3.3, -0.45, 0.75]),
        ([0.0, 0.0, 0.0, 0.0], [-0.125, 1.5, 0.25, 1.0]),
    ];
    for (src, dst) in samples {
        let _ = pipeline
            .compose(
                renderer,
                &mut source,
                Some(LinearRgba::premultiplied(src).unwrap()),
                |_| Ok(()),
            )
            .unwrap();
        close(pixels(renderer, &mut source)[0], src.map(f64::from));
        for opacity in [0.0, 0.375, 1.0] {
            let _ = pipeline
                .compose(
                    renderer,
                    &mut target,
                    Some(LinearRgba::premultiplied(dst).unwrap()),
                    |frame| {
                        frame.texture(
                            &source,
                            Rectangle::from_size((1.0, 1.0).into()),
                            Rectangle::from_size((1, 1).into()),
                            opacity,
                        )
                    },
                )
                .unwrap();
            let expected = std::array::from_fn(|c| {
                f64::from(src[c]) * f64::from(opacity)
                    + f64::from(dst[c]) * (1.0 - f64::from(src[3]) * f64::from(opacity))
            });
            close(pixels(renderer, &mut target)[0], expected);
        }
    }
}

#[test]
fn linear_interpolation_samples_decoded_texels_in_both_dimensions() {
    seeddesk_test_seal::seal_test!();
    let mut software = SoftwareRendering::new().unwrap();
    let renderer = &mut software.renderer;
    let mut preparation = LinearPreparation::new(1024);
    let pipeline = preparation.prepare(renderer).unwrap();
    let mut source = pipeline
        .allocate(renderer, (2, 2).into(), WorkingRole::Source)
        .unwrap();
    let mut target = pipeline
        .allocate(renderer, (3, 3).into(), WorkingRole::Effect)
        .unwrap();
    let values = [
        [-0.5, 2.0, 0.25, 0.5],
        [1.5, -0.25, 4.0, 1.0],
        [2.0, -1.0, 1.0, 0.75],
        [-1.0, 3.0, 2.0, 0.25],
    ];
    let _ = pipeline
        .compose(
            renderer,
            &mut source,
            Some(LinearRgba::TRANSPARENT),
            |frame| {
                for (i, value) in values.into_iter().enumerate() {
                    frame.solid(
                        Rectangle::new(((i % 2) as i32, (i / 2) as i32).into(), (1, 1).into()),
                        LinearRgba::premultiplied(value)?,
                        1.0,
                    )?;
                }
                Ok(())
            },
        )
        .unwrap();
    // Even an unrelated nearest-filter selection must not change the primitive's
    // explicit linear interpolation of centre taps.
    renderer
        .downscale_filter(smithay::backend::renderer::TextureFilter::Nearest)
        .unwrap();
    renderer
        .upscale_filter(smithay::backend::renderer::TextureFilter::Nearest)
        .unwrap();
    let _ = pipeline
        .compose(
            renderer,
            &mut target,
            Some(LinearRgba::TRANSPARENT),
            |frame| {
                frame.texture(
                    &source,
                    Rectangle::from_size((2.0, 2.0).into()),
                    Rectangle::from_size((3, 3).into()),
                    1.0,
                )
            },
        )
        .unwrap();
    let result = pixels(renderer, &mut target);
    // GL readback is bottom-up; the source/frame geometry here follows the same
    // native framebuffer orientation. Corners and midpoint are independent goldens.
    close(
        result[4],
        std::array::from_fn(|c| values.iter().map(|v| f64::from(v[c])).sum::<f64>() / 4.0),
    );
    let corners = [result[0], result[2], result[6], result[8]];
    for expected in values {
        assert!(
            corners
                .iter()
                .any(|actual| (0..4).all(|c| (actual[c] - expected[c]).abs() < 0.002)),
            "missing retained corner {expected:?}: {corners:?}"
        );
    }
}

#[test]
fn aggregate_budget_counts_candidates_rollback_and_probe_handles() {
    seeddesk_test_seal::seal_test!();
    let mut software = SoftwareRendering::new().unwrap();
    let renderer = &mut software.renderer;
    let mut preparation = LinearPreparation::new(56);
    let pipeline = preparation.prepare(renderer).unwrap();
    let active = pipeline
        .allocate(renderer, (2, 1).into(), WorkingRole::Scene)
        .unwrap();
    let rollback = active.clone();
    let candidate = pipeline
        .allocate(renderer, (2, 1).into(), WorkingRole::Scene)
        .unwrap();
    assert_eq!(preparation.retained_bytes(), 56);
    assert!(matches!(
        pipeline.allocate(renderer, (1, 1).into(), WorkingRole::Effect),
        Err(LinearError::BudgetExceeded { .. })
    ));
    drop(active);
    assert_eq!(preparation.retained_bytes(), 56);
    drop(rollback);
    assert_eq!(preparation.retained_bytes(), 40);
    let source = pipeline
        .allocate(renderer, (2, 1).into(), WorkingRole::Source)
        .unwrap();
    assert_eq!(source.bytes(), 16);
    drop((source, candidate));
    assert_eq!(preparation.retained_bytes(), 24);
    assert_eq!(
        checked_bytes((3840, 2160).into(), 4096).unwrap(),
        66_355_200
    );
    assert!(checked_bytes((i32::MAX, i32::MAX).into(), i32::MAX).is_err());
    assert!(checked_bytes((0, 1).into(), 4096).is_err());
    assert!(LinearRgba::premultiplied([1.0, 0.0, 0.0, 0.0]).is_err());
    assert!(LinearRgba::premultiplied([f32::INFINITY, 0.0, 0.0, 1.0]).is_err());
}

#[test]
fn incapable_renderer_and_foreign_resources_are_honest_errors() {
    seeddesk_test_seal::seal_test!();
    let device = EGLDevice::enumerate()
        .unwrap()
        .find(EGLDevice::is_software)
        .unwrap();
    let display = unsafe { EGLDisplay::new(device) }.unwrap();
    let context = EGLContext::new(&display).unwrap();
    let mut incapable = unsafe { GlesRenderer::with_capabilities(context, []) }.unwrap();
    let mut preparation = LinearPreparation::new(1024);
    assert!(matches!(
        preparation.prepare(&mut incapable),
        Err(LinearError::UnsupportedFp16Layout)
    ));
    assert!(matches!(
        preparation.prepare(&mut incapable),
        Err(LinearError::UnsupportedFp16Layout)
    ));
    assert_eq!(preparation.retained_bytes(), 0);
    let mut first = SoftwareRendering::new().unwrap();
    let pipeline = preparation.prepare(&mut first.renderer).unwrap();
    let mut second = SoftwareRendering::new().unwrap();
    assert!(matches!(
        pipeline.allocate(&mut second.renderer, (1, 1).into(), WorkingRole::Scene),
        Err(LinearError::ForeignContext)
    ));
    let mut target = pipeline
        .allocate(&mut first.renderer, (1, 1).into(), WorkingRole::Scene)
        .unwrap();
    let alias = target.clone();
    assert!(matches!(
        pipeline.compose(&mut first.renderer, &mut target, None, |frame| frame
            .texture(
                &alias,
                Rectangle::from_size((1.0, 1.0).into()),
                Rectangle::from_size((1, 1).into()),
                1.0
            )),
        Err(LinearError::FeedbackLoop)
    ));
    assert!(matches!(
        pipeline.compose(&mut first.renderer, &mut target, None, |frame| frame.solid(
            Rectangle::from_size((1, 1).into()),
            LinearRgba::TRANSPARENT,
            f32::NAN
        )),
        Err(LinearError::InvalidOpacity)
    ));
}

fn blend_snapshot(gl: &ffi::Gles2) -> [i32; 7] {
    let mut snapshot = [0; 7];
    unsafe {
        snapshot[0] = i32::from(gl.IsEnabled(ffi::BLEND));
        for (parameter, value) in [
            ffi::BLEND_EQUATION_RGB,
            ffi::BLEND_EQUATION_ALPHA,
            ffi::BLEND_SRC_RGB,
            ffi::BLEND_DST_RGB,
            ffi::BLEND_SRC_ALPHA,
            ffi::BLEND_DST_ALPHA,
        ]
        .into_iter()
        .zip(&mut snapshot[1..])
        {
            gl.GetIntegerv(parameter, value);
        }
    }
    snapshot
}

#[test]
fn native_failure_restores_blend_state_and_releases_its_scoped_framebuffer() {
    seeddesk_test_seal::seal_test!();
    let mut software = SoftwareRendering::new().unwrap();
    let renderer = &mut software.renderer;
    let mut preparation = LinearPreparation::new(1024);
    let pipeline = preparation.prepare(renderer).unwrap();
    let mut target = pipeline
        .allocate(renderer, (1, 1).into(), WorkingRole::Scene)
        .unwrap();
    // Actual native uniform failure after entering our GL state scope. It must
    // neither escape with altered blend state nor leave its FBO allocated.
    let wrong_solid = renderer.compile_custom_pixel_shader("precision highp float; uniform float alpha; void main() { gl_FragColor = vec4(alpha); }", &[]).unwrap();
    let bad = LinearPipeline {
        key: RendererKey::of(renderer),
        framebuffer_binds: Cell::new(0),
        budget: pipeline.budget.clone(),
        maximum_size: pipeline.maximum_size,
        solid: wrong_solid,
        sample: pipeline.sample.clone(),
        probe: None,
    };
    let mut framebuffer = 0;
    let result = bad.compose(renderer, &mut target, None, |frame| {
        frame
            .frame
            .with_context(|gl| unsafe {
                gl.GetIntegerv(ffi::FRAMEBUFFER_BINDING, &mut framebuffer);
                gl.Disable(ffi::BLEND);
                gl.BlendEquationSeparate(ffi::FUNC_REVERSE_SUBTRACT, ffi::FUNC_SUBTRACT);
                gl.BlendFuncSeparate(ffi::SRC_ALPHA, ffi::ONE, ffi::ZERO, ffi::ONE);
            })
            .unwrap();
        let before = frame.frame.with_context(blend_snapshot).unwrap();
        let failed = frame.solid(
            Rectangle::from_size((1, 1).into()),
            LinearRgba::premultiplied([-0.5, 2.0, 0.25, 0.5])?,
            0.375,
        );
        let after = frame.frame.with_context(blend_snapshot).unwrap();
        assert_eq!(before, after, "restore even after native uniform rejection");
        failed
    });
    assert!(
        matches!(result, Err(LinearError::Renderer { source, .. }) if matches!(source.as_ref(), GlesError::UnknownUniform(_)))
    );
    assert_ne!(framebuffer, 0);
    assert!(!renderer
        .with_context(|gl| unsafe { gl.IsFramebuffer(framebuffer as u32) != ffi::FALSE })
        .unwrap());
    assert_eq!(bad.framebuffer_binds(), 1);
    // A valid draw still works after the rejection and caller's unusual state.
    let _ = pipeline
        .compose(
            renderer,
            &mut target,
            Some(LinearRgba::TRANSPARENT),
            |frame| {
                frame.solid(
                    Rectangle::from_size((1, 1).into()),
                    LinearRgba::premultiplied([-0.5, 2.0, 0.25, 0.5])?,
                    0.375,
                )
            },
        )
        .unwrap();
    close(
        pixels(renderer, &mut target)[0],
        [-0.1875, 0.75, 0.09375, 0.1875],
    );
}

#[test]
fn cold_allocation_restores_bindings_and_starts_transparent() {
    seeddesk_test_seal::seal_test!();
    let mut software = SoftwareRendering::new().unwrap();
    let renderer = &mut software.renderer;
    let mut preparation = LinearPreparation::new(1024);
    let pipeline = preparation.prepare(renderer).unwrap();
    let marker = pipeline.probe.as_ref().unwrap()[0].texture.tex_id();
    renderer
        .with_context(|gl| unsafe {
            gl.ActiveTexture(ffi::TEXTURE3);
            gl.BindTexture(ffi::TEXTURE_2D, marker);
        })
        .unwrap();
    let before = renderer.with_context(Bindings::save).unwrap();
    let mut candidate = pipeline
        .allocate(renderer, (2, 1).into(), WorkingRole::Source)
        .unwrap();
    let after = renderer.with_context(Bindings::save).unwrap();
    assert_eq!(
        (before.active, before.texture, before.draw, before.read),
        (after.active, after.texture, after.draw, after.read)
    );
    for pixel in pixels(renderer, &mut candidate) {
        close(pixel, [0.0; 4]);
    }
    let retained = preparation.retained_bytes();
    assert!(matches!(
        pipeline.allocate(renderer, (i32::MAX, 1).into(), WorkingRole::Source),
        Err(LinearError::InvalidSize)
    ));
    assert_eq!(preparation.retained_bytes(), retained);
}

#[test]
fn capacity_denial_recovers_after_old_context_handles_are_released() {
    seeddesk_test_seal::seal_test!();
    let mut first = SoftwareRendering::new().unwrap();
    let mut second = SoftwareRendering::new().unwrap();
    // 24 denies the first B allocation; 40 allows B's source but denies its
    // target, so partially prepared candidates must unwind before caching.
    for limit in [24, 40] {
        let mut preparation = LinearPreparation::new(limit);
        let active = preparation.prepare(&mut first.renderer).unwrap();
        let rollback = active.clone();
        assert_eq!(preparation.retained_bytes(), 24);
        assert!(matches!(
            preparation.prepare(&mut second.renderer),
            Err(LinearError::BudgetExceeded { .. })
        ));
        assert_eq!(preparation.retained_bytes(), 24);
        // A failed candidate's own cleanup is not capacity recovery. Retain the
        // same denied result while active/rollback references still own A.
        assert_eq!(preparation.cached.as_ref().unwrap().retained, 24);
        assert!(matches!(
            preparation.prepare(&mut second.renderer),
            Err(LinearError::BudgetExceeded { .. })
        ));
        drop(active);
        assert_eq!(preparation.retained_bytes(), 24);
        assert!(matches!(
            preparation.prepare(&mut second.renderer),
            Err(LinearError::BudgetExceeded { .. })
        ));
        drop(rollback);
        assert_eq!(preparation.retained_bytes(), 0);
        let recovered = preparation.prepare(&mut second.renderer).unwrap();
        assert_eq!(preparation.retained_bytes(), 24);
        assert!(Rc::ptr_eq(
            &recovered,
            &preparation.prepare(&mut second.renderer).unwrap()
        ));
        let mut composed = recovered.probe.as_ref().unwrap()[1].clone();
        close(
            pixels(&mut second.renderer, &mut composed)[0],
            [-0.21875, 1.21875, 1.140625, 0.53125],
        );
    }
}

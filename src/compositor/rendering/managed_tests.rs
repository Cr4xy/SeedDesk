use super::super::linear::{encoding_test_pixels, LinearRgba};
use super::*;
use crate::compositor::headless::software_rendering::SoftwareRendering;

struct ManagedFixture(SoftwareRendering);

impl ManagedFixture {
    fn new() -> Self {
        Self(SoftwareRendering::new().unwrap())
    }
    fn enter(&self) -> ManagedScope {
        self.0
            .raster_textures
            .managed
            .enter(&self.0.renderer)
            .unwrap()
    }
    fn context(&self) -> Rc<ManagedContext> {
        self.0
            .raster_textures
            .managed
            .context
            .as_ref()
            .unwrap()
            .clone()
    }
    fn prepare_grid(&mut self, grid: scene::OutputGrid) -> Result<()> {
        self.0
            .raster_textures
            .managed
            .prepare_grid(&mut self.0.renderer, grid, "output")
    }
    fn prepare_workload(&mut self, grid: scene::OutputGrid, scene: &GpuScene) -> Result<()> {
        self.0
            .raster_textures
            .managed
            .prepare_workload(&mut self.0.renderer, grid, scene)
    }
    fn prepare_shell(&mut self, sizes: &[(SmithaySize<i32, BufferCoord>, usize)]) -> Result<()> {
        self.0
            .raster_textures
            .managed
            .prepare_shell(&mut self.0.renderer, sizes)
    }
}

fn square_grid(size: i32) -> scene::OutputGrid {
    scene::OutputGrid {
        rectangle: Rect {
            x: 0,
            y: 0,
            width: size,
            height: size,
        },
        device_width: size,
        device_height: size,
        scale_percent: 100,
    }
}

fn identity_effect_scene() -> GpuScene {
    GpuScene {
        effect: Some(crate::generation_primitives::builders::full_screen_effect(
            "vec4 seeddesk_effect(vec2 uv, vec4 c) {return c;}",
            [0; crate::desktop_protocol::EFFECT_PARAMETER_COUNT],
        )),
        ..Default::default()
    }
}

fn first_pixel(renderer: &mut GlesRenderer, texture: &mut WorkingTexture) -> [f32; 4] {
    encoding_test_pixels(renderer, texture).unwrap()[0]
}

fn scratch_tex_ids(context: &ManagedContext) -> Vec<u32> {
    context
        .scratch
        .borrow()
        .iter()
        .map(|t| t.native().tex_id())
        .collect()
}

#[track_caller]
fn close(actual: [f32; 4], expected: [f64; 4]) {
    // FP16 stores may truncate. This bound covers two stores and one blend in
    // [-0.3,1.3], against an independent double-precision analytical reference.
    for c in 0..4 {
        assert!(
            (actual[c] as f64 - expected[c]).abs() <= 0.003,
            "{actual:?} != {expected:?}"
        );
    }
}
fn draw(
    source: &SceneTexture,
    renderer: &mut GlesRenderer,
    context: &Rc<ManagedContext>,
    size: (i32, i32),
    opacity: f32,
) -> WorkingTexture {
    let mut target = context
        .pipeline
        .allocate(renderer, size.into(), WorkingRole::Scene)
        .unwrap();
    let mut framebuffer = renderer.bind(target.native_mut()).unwrap();
    let mut frame = renderer
        .render(&mut framebuffer, size.into(), Transform::Normal)
        .unwrap();
    frame
        .clear([0.; 4].into(), &[SmithayRectangle::from_size(size.into())])
        .unwrap();
    source
        .draw(
            &mut frame,
            SmithayRectangle::from_size(source.size().to_f64()),
            SmithayRectangle::from_size(size.into()),
            &[SmithayRectangle::from_size(size.into())],
            &[],
            Transform::Normal,
            opacity,
            None,
        )
        .unwrap();
    let sync = frame.finish().unwrap();
    assert!(sync.wait().is_ok());
    drop(framebuffer);
    target
}

#[test]
fn source_texture_decodes_original_taps_before_interpolation_and_opacity() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    let _scope = f.enter();
    let context = current().unwrap();
    let source = upload_srgb(
        &mut f.0.renderer,
        &[0, 0, 0, 255, 255, 255, 255, 255],
        (2, 1).into(),
    )
    .unwrap();
    let mut target = draw(&source, &mut f.0.renderer, &context, (1, 1), 0.25);
    close(
        first_pixel(&mut f.0.renderer, &mut target),
        [0.125, 0.125, 0.125, 0.25],
    );
    // Decoding the electrical interpolation would produce ~0.0535, not 0.125.
    let source = upload_srgb(&mut f.0.renderer, &[64, 0, 0, 128], (1, 1).into()).unwrap();
    let mut target = draw(&source, &mut f.0.renderer, &context, (1, 1), 0.25);
    let a = 128.0 / 255.0;
    let e = 64.0 / 128.0;
    let light = ((e + 0.055_f64) / 1.055).powf(2.4) * a * 0.25;
    close(
        first_pixel(&mut f.0.renderer, &mut target),
        [light, 0., 0., a * 0.25],
    );
}

/// Covers both linear and encoded domains, straight channel clamping, and leaving in-range colours
/// untouched.
#[test]
fn a_shell_colour_brighter_than_its_alpha_is_capped_instead_of_refused() {
    seeddesk_test_seal::seal_test!();
    let over = [255, 200, 40, 128]; // theme-ratchet: content - over-bright test colour.
    let capped = [128, 128, 40, 128]; // theme-ratchet: content - the same colour capped.
    assert!(!active());
    assert_eq!(shell_premultiplied(over), shell_premultiplied(capped));
    assert_eq!(
        shell_premultiplied(capped),
        capped.map(|channel| f32::from(channel) / 255.0)
    );
    let f = ManagedFixture::new();
    let _scope = f.enter();
    assert!(active());
    assert_eq!(shell_premultiplied(over), shell_premultiplied(capped));
    let [red, green, blue, alpha] = shell_premultiplied(over);
    assert_eq!([red, green], [alpha, alpha]);
    assert!(blue < alpha);
    for brightest in 0..=u8::MAX {
        for alpha in 0..=u8::MAX {
            let drawn = shell_premultiplied([brightest, 0, 255, alpha]);
            assert!(drawn[..3]
                .iter()
                .all(|channel| (0.0..=drawn[3]).contains(channel)));
        }
    }
    assert_eq!(
        shell_straight([1.5, -0.5, f32::NAN, 1.0]),
        shell_straight([1.0, 0.0, 0.0, 1.0])
    );
}

#[test]
fn signed_p3_source_survives_retention_and_effect_boundary_is_explicit_srgb() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    let _scope = f.enter();
    let context = current().unwrap();
    let native =
        f.0.renderer
            .import_memory(
                &[255, 0, 0, 255],
                SUPPORTED_CAPTURE_FORMAT,
                (1, 1).into(),
                false,
            )
            .unwrap();
    let p3 = SdrImageDescription::named(SdrPrimaries::DisplayP3, SdrTransfer::CompoundPower24);
    let mut working = context.decode(&mut f.0.renderer, &native, &p3).unwrap();
    let before = first_pixel(&mut f.0.renderer, &mut working);
    close(before, [1.224745, -0.042058, -0.019642, 1.]);
    let source = SceneTexture::Linear {
        working,
        context: context.clone(),
    };
    let mut retained = draw(&source, &mut f.0.renderer, &context, (1, 1), 1.);
    close(
        first_pixel(&mut f.0.renderer, &mut retained),
        before.map(f64::from),
    );
    f.prepare_workload(square_grid(1), &identity_effect_scene())
        .unwrap();
    let encoded = effect_input(&mut f.0.renderer, source).unwrap();
    assert!(matches!(encoded, SceneTexture::EffectEncoded { .. }));
    assert_eq!(encoded.bytes(), 8);
    let SceneTexture::Linear { mut working, .. } =
        effect_result(&mut f.0.renderer, encoded).unwrap()
    else {
        panic!("effect result domain");
    };
    let after = first_pixel(&mut f.0.renderer, &mut working);
    assert!(after[..3].iter().all(|v| *v >= -0.001 && *v <= 1.001));
    assert!(
        (before[0] - after[0]).abs() > 0.2,
        "legacy sRGB creative-effect boundary must be explicit"
    );
}

#[test]
fn shared_payload_lease_counts_final_owner_and_recovers_admission() {
    seeddesk_test_seal::seal_test!();
    let budget = Budget::new(64);
    let first = budget.charge(48).unwrap();
    let rollback = first.clone();
    drop(first);
    assert_eq!(budget.retained.get(), 48);
    assert!(budget.charge(17).is_err());
    drop(rollback);
    assert_eq!(budget.retained.get(), 0);
    assert!(budget.charge(64).is_ok());
    let mut f = ManagedFixture::new();
    let _scope = f.enter();
    let context = current().unwrap();
    let before = context.budget.retained.get();
    let source = context
        .pipeline
        .allocate(&mut f.0.renderer, (2, 1).into(), WorkingRole::Source)
        .unwrap();
    let clone = source.clone();
    drop(source);
    assert_eq!(context.budget.retained.get(), before + 16);
    drop(clone);
    assert_eq!(context.budget.retained.get(), before);
}

#[test]
fn retired_renderer_cannot_draw_kept_scene_or_encode_capture() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    let _scope = f.enter();
    let context = current().unwrap();
    let mut working = context
        .pipeline
        .allocate(&mut f.0.renderer, (1, 1).into(), WorkingRole::Scene)
        .unwrap();
    let _ = context
        .pipeline
        .compose(
            &mut f.0.renderer,
            &mut working,
            Some(LinearRgba::premultiplied([0.25, 0.5, 0.75, 1.]).unwrap()),
            |_| Ok(()),
        )
        .unwrap();
    context.owner.retire();
    assert!(encode_public(&mut f.0.renderer, SceneTexture::Linear { working, context }).is_err());
}

#[test]
fn candidate_grid_denial_keeps_accepted_scene_and_recovers_after_final_lease() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    let grid = square_grid(2);
    f.prepare_grid(grid).unwrap();
    let accepted = f.0.raster_textures.managed.output_for_grid(grid).unwrap();
    let context = accepted.context.clone();
    let before = context.budget.retained.get();
    let _limit = context.budget.limit_additional(64);
    let reservation = context.budget.charge(64).unwrap();
    let rollback = reservation.clone();
    let candidate = scene::OutputGrid {
        device_width: 3,
        ..grid
    };
    assert!(f.prepare_grid(candidate).is_err());
    assert!(Rc::ptr_eq(
        &accepted.scene,
        &f.0.raster_textures
            .managed
            .output_for_grid(grid)
            .unwrap()
            .scene
    ));
    assert_eq!(context.budget.retained.get(), before + 64);
    drop(reservation);
    assert!(f.prepare_grid(candidate).is_err());
    drop(rollback);
    f.prepare_grid(candidate).unwrap();
    // A same-device-grid transform candidate reuses the accepted allocation.
    let moved = scene::OutputGrid {
        rectangle: Rect {
            x: 1,
            ..grid.rectangle
        },
        ..grid
    };
    f.prepare_grid(moved).unwrap();
    assert!(Rc::ptr_eq(
        &accepted.scene,
        &f.0.raster_textures
            .managed
            .output_for_grid(moved)
            .unwrap()
            .scene
    ));
}

#[test]
fn managed_domain_transition_rejects_old_proof_and_scene_failure_is_explicit() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    let before = f.0.raster_textures.managed.domain();
    assert!(f.0.raster_textures.managed.require());
    let after = f.0.raster_textures.managed.domain();
    assert_ne!(before, after);
    let future = ManagedRenderer::default();
    assert!(
        future.required,
        "future hotplug owners inherit the publication latch"
    );
    assert!(
        future.enter(&f.0.renderer).is_err(),
        "an incapable future owner cannot fall back"
    );
    assert!(!f.0.raster_textures.managed.require());
    assert_eq!(after, f.0.raster_textures.managed.domain());
    let scope = f.enter();
    content_failed("native source import unavailable");
    assert!(allocate(&mut f.0.renderer, (1, 1).into(), WorkingRole::Scene).is_err());
    drop(scope);
    let _scope = f.enter();
    assert!(allocate(&mut f.0.renderer, (1, 1).into(), WorkingRole::Scene).is_ok());
}

#[test]
fn partial_shell_preparation_rolls_back_all_new_payload_before_retry() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    let context = f.context();
    f.prepare_shell(&[((2, 2).into(), 1)]).unwrap();
    let before = context.budget.retained.get();
    // Exactly one additional target fits; the next allocation is denied. No
    // GL failure injection or scheduler timing is involved.
    let _limit = context.budget.limit_additional(64);
    let other_owner = context.budget.charge(32).unwrap();
    assert!(f.prepare_shell(&[((2, 2).into(), 3)]).is_err());
    assert_eq!(context.shell.borrow().len(), 1);
    assert_eq!(context.budget.retained.get(), before + 32);
    drop(other_owner);
    f.prepare_shell(&[((2, 2).into(), 3)]).unwrap();
    assert_eq!(context.shell.borrow().len(), 3);
    assert_eq!(context.budget.retained.get(), before + 64);
    let _scope = f.enter();
    let first = context.shell.borrow()[0].native().tex_id();
    let target = allocate_shell(&mut f.0.renderer, (2, 2).into()).unwrap();
    assert_eq!(
        target.native().tex_id(),
        first,
        "draw must lease the cold prepared target"
    );
    assert_eq!(context.budget.retained.get(), before + 64);
}

#[test]
fn production_allocations_cross_former_payload_ceiling_with_only_small_textures() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    let _scope = f.enter();
    let context = current().unwrap();
    let budget = process_budget();
    assert!(Rc::ptr_eq(&budget, &context.budget));
    let before = retained_payload();
    // Model other live owners by ledger charges, never by allocating 512 MiB.
    // The actual production FP16, RGBA8 and upload paths still allocate natively.
    let other_owners = budget.charge(512 * 1024 * 1024).unwrap();
    let working = allocate(&mut f.0.renderer, (1, 1).into(), WorkingRole::Scene).unwrap();
    let encoded =
        allocate_encoded(&mut f.0.renderer, (1, 1).into(), SUPPORTED_CAPTURE_FORMAT).unwrap();
    let uploaded = upload_srgb(&mut f.0.renderer, &[24, 80, 170, 255], (1, 1).into()).unwrap(); // theme-ratchet: content - source test pixels.
    assert_eq!(retained_payload(), before + 512 * 1024 * 1024 + 20);
    drop((working, encoded, uploaded, other_owners));
    assert_eq!(retained_payload(), before);
}

#[test]
fn smaller_workloads_release_unused_scratch_but_keep_live_and_rollback_leases() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    let grid = square_grid(2);
    let effect = identity_effect_scene();
    f.prepare_grid(grid).unwrap();
    f.prepare_workload(grid, &effect).unwrap();
    let context = f.context();
    let payload = context.budget.retained.get();
    let checkpoint = f.0.raster_textures.managed.checkpoint();
    f.prepare_workload(grid, &GpuScene::default()).unwrap();
    assert_eq!(
        context.scratch.borrow().len(),
        3,
        "rollback keeps its targets"
    );
    f.0.raster_textures.managed.rollback(checkpoint);
    let lease = context.scratch.borrow()[0].clone();
    f.prepare_workload(grid, &GpuScene::default()).unwrap();
    assert_eq!(context.scratch.borrow().len(), 1);
    assert_eq!(context.budget.retained.get(), payload - 64);
    drop(lease);
    let scope = f.enter();
    assert!(context.scratch.borrow().is_empty());
    assert_eq!(context.budget.retained.get(), payload - 96);
    drop(scope);

    // A mirror's source grid can differ from its physical output grid. Even
    // an empty shell declares that source size for subsequent compositions.
    f.prepare_shell(&[((4, 2).into(), 0)]).unwrap();
    let scope = f.enter();
    f.prepare_workload(
        scene::OutputGrid {
            device_width: 4,
            ..grid
        },
        &effect,
    )
    .unwrap();
    drop(scope);
    f.0.raster_textures
        .managed
        .retain_grids(&[("output".to_owned(), grid)]);
    assert_eq!(
        context.scratch.borrow().len(),
        3,
        "live source-grid reuse survives topology retention"
    );
}

#[test]
fn replacing_output_grid_releases_old_scene_after_final_live_lease() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    let grid = square_grid(2);
    f.prepare_grid(grid).unwrap();
    let accepted = f.0.raster_textures.managed.output_for_grid(grid).unwrap();
    let old = Rc::downgrade(&accepted.scene);
    let context = accepted.context.clone();
    let before = context.budget.retained.get();
    f.prepare_grid(scene::OutputGrid {
        device_width: 3,
        ..grid
    })
    .unwrap();
    assert_eq!(f.0.raster_textures.managed.defaults.len(), 1);
    assert!(old.upgrade().is_some(), "accepted lease stays usable");
    assert_eq!(context.budget.retained.get(), before + 48);
    drop(accepted);
    assert!(old.upgrade().is_none());
    assert_eq!(context.budget.retained.get(), before + 48 - 32);
}

#[test]
fn capture_workload_scratch_is_released_after_success_and_partial_admission_failure() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    let scene = identity_effect_scene();
    f.prepare_workload(square_grid(1), &scene).unwrap();
    let context = f.context();
    let before = context.budget.retained.get();
    let old_targets = scratch_tex_ids(&context);
    let old_sizes = context.scratch_sizes.borrow().clone();
    {
        let _capture = f.0.raster_textures.managed.transient_workload();
        // Transient preparation may shrink and reorder a shared pool. It must
        // restore the exact standing leases and demand, not a vector length.
        let reusable = context.scratch((1, 1).into()).unwrap();
        assert!(old_targets.contains(&reusable.native().tex_id()));
        drop(reusable);
        f.prepare_workload(square_grid(1), &GpuScene::default())
            .unwrap();
        f.prepare_workload(square_grid(2), &scene).unwrap();
        assert!(context.budget.retained.get() > before);
    }
    assert_eq!(context.budget.retained.get(), before);
    assert_eq!(*context.scratch_sizes.borrow(), old_sizes);
    let limit = context.budget.limit_additional(32);
    {
        let _capture = f.0.raster_textures.managed.transient_workload();
        assert!(f.prepare_workload(square_grid(2), &scene).is_err());
    }
    drop(limit);
    assert_eq!(context.budget.retained.get(), before);
    assert_eq!(*context.scratch_sizes.borrow(), old_sizes);
    assert_eq!(scratch_tex_ids(&context), old_targets);
}

#[test]
fn capture_layer_retirement_releases_only_unleased_targets_before_readback_admission() {
    seeddesk_test_seal::seal_test!();
    let mut f = ManagedFixture::new();
    f.prepare_shell(&[((2, 2).into(), 1)]).unwrap();
    let _scope = f.enter();
    let live = allocate_shell(&mut f.0.renderer, (2, 2).into()).unwrap();
    let before = retained_payload();
    let capture = allocate_shell(&mut f.0.renderer, (2, 2).into()).unwrap();
    assert_eq!(retained_payload(), before + 32);
    drop(capture);
    release_unused_shell_targets();
    assert_eq!(retained_payload(), before);
    assert_eq!(live.bytes(), 32);
}

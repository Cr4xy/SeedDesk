//! Actual client requests cross publication, cached commits and selected GLES.
use super::probe::{probe_dispatch, ProbeState};
use super::*;
use smithay::reexports::wayland_protocols::wp::color_management::v1::client as cm;
use std::sync::atomic::{AtomicU64, Ordering};

::wayland_client::delegate_noop!(ProbeState: ignore cm::wp_color_manager_v1::WpColorManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore cm::wp_color_management_surface_v1::WpColorManagementSurfaceV1);
::wayland_client::delegate_noop!(ProbeState: ignore cm::wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1);

probe_dispatch!(cm::wp_image_description_v1::WpImageDescriptionV1, Arc<AtomicU64> => |_, _, event, ready| {
    match event {
        cm::wp_image_description_v1::Event::Ready2 {
            identity_hi,
            identity_lo,
        } => {
            ready.store(
                (u64::from(identity_hi) << 32) | u64::from(identity_lo),
                Ordering::Relaxed,
            );
        }
        event => panic!("expected a v3 ready description, received {event:?}"),
    }
});

fn close(actual: [u8; 4], expected: [u8; 4]) {
    assert!(
        actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1),
        "{actual:?} differs from independent {expected:?}; one-byte FP16/UNORM16/final RGBA8 bound"
    );
}

#[test]
fn advertised_color_description_changes_real_pixels_only_after_surface_commit() {
    seeddesk_test_seal::seal_test!();
    const OUTPUT: &str = "Virtual-1";
    const TITLE: &str = "Wire color pixels";
    const PIXEL: [u8; 4] = [128, 64, 96, 255]; // theme-ratchet: content — independent source pixel fixture

    // gamma22 decode -> P3/D65-to-sRGB/D65 matrix
    // [[1.224940176,-.224940176,0],[-.042056955,1.042056955,0],[-.01963755,-.078636046,1.098273596]]
    // -> analytic sRGB encode.
    // In-gamut device-linear RGB is [.25815184,.04055273,.11996437].
    const P3_GAMMA22: [u8; 4] = [139, 57, 97, 255]; // theme-ratchet: content — independent converted pixel fixture
    let mut session = HeadlessSession::start_single(OUTPUT, 800, 600);
    let mut probe = session.connect();
    assert!(!probe.advertises("wp_color_manager_v1"));
    session.runtime.enable_source_color_management();
    session.roundtrip(&mut probe);
    assert!(!session.runtime.wayland.source_color_management_published());
    assert!(!probe.advertises("wp_color_manager_v1"));

    session.enable_software_rendering();
    session.runtime.try_publish_source_color_management();
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.source_color_management_published());
    assert!(probe.advertises("wp_color_manager_v1"));
    let manager: cm::wp_color_manager_v1::WpColorManagerV1 =
        probe.bind_global("wp_color_manager_v1", 3);
    let window = probe.create_window(&mut session, TITLE, (320, 240), None);
    probe.draw_solid(&mut session, window, PIXEL);
    session.move_pointer(point(790., 590.));
    let id = session.window_id(TITLE);
    let content = session.client_rectangle(id);
    let at = |frame: &super::software_rendering::SoftwareFrame| {
        frame.pixel((content.x + 20) as u32, (content.y + 20) as u32)
    };
    close(at(&session.render_output(OUTPUT)), PIXEL);
    let native_commit = session.window_buffer_commit(id).unwrap();
    let native_surface = session
        .runtime
        .wayland
        .capture_window_snapshot(id)
        .unwrap()
        .surface;
    let revision = || {
        crate::compositor::wayland_color_management::committed_surface_color(&native_surface)
            .revision
    };

    let creator = manager.create_parametric_creator(&probe.handle(), ());
    creator.set_primaries_named(cm::wp_color_manager_v1::Primaries::DisplayP3);
    creator.set_tf_named(cm::wp_color_manager_v1::TransferFunction::Gamma22);
    let ready = Arc::new(AtomicU64::new(0));
    let image = creator.create(&probe.handle(), ready.clone());
    session.roundtrip(&mut probe);
    assert_ne!(ready.load(Ordering::Relaxed), 0);
    let surface = probe.window_surface(window);
    let color = manager.get_surface(&surface, &probe.handle(), ());
    color.set_image_description(&image, cm::wp_color_manager_v1::RenderIntent::Perceptual);
    image.destroy();
    session.roundtrip(&mut probe);
    assert_eq!(revision(), 0);
    close(at(&session.render_output(OUTPUT)), PIXEL);

    surface.commit();
    session.roundtrip(&mut probe);
    assert_eq!(revision(), 1);
    assert_eq!(session.window_buffer_commit(id).unwrap(), native_commit);
    close(at(&session.render_output(OUTPUT)), P3_GAMMA22);
    let (capture_width, _, capture) = session
        .runtime
        .test_desktop_capture_pixels(content, true)
        .unwrap();
    let offset = ((20 * capture_width + 20) * 4) as usize;
    close(capture[offset..offset + 4].try_into().unwrap(), P3_GAMMA22);

    // Destruction is pending unset; the issued description remains copied
    // into committed state until the ordinary surface commit applies it.
    color.destroy();
    session.roundtrip(&mut probe);
    assert_eq!(revision(), 1);
    close(at(&session.render_output(OUTPUT)), P3_GAMMA22);
    surface.commit();
    session.roundtrip(&mut probe);
    assert_eq!(revision(), 2);
    assert_eq!(session.window_buffer_commit(id).unwrap(), native_commit);
    close(at(&session.render_output(OUTPUT)), PIXEL);
}

#[test]
fn unverified_native_baseline_withholds_publication_without_blocking_ordinary_desktop() {
    seeddesk_test_seal::seal_test!();
    const OUTPUT: &str = "Virtual-1";
    const TITLE: &str = "Baseline publication fixture";
    const PIXEL: [u8; 4] = [96, 64, 128, 255]; // theme-ratchet: content — independent client pixels
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new(OUTPUT, 800, 600),
        VirtualDisplay::new("Virtual-2", 800, 600),
    ]);
    // Give startup a real GLES renderer with no prepared/selected source path.
    // The ordinary helper also requires managed rendering, so construct just
    // its renderer here to observe the actual pre-publication boundary.
    let mut rendering = super::software_rendering::SoftwareRendering::new().unwrap();
    rendering.raster_textures = RasterTextureCache::default();
    session.runtime.software_rendering = Some(rendering);
    session
        .runtime
        .virtual_outputs
        .get_mut(&1)
        .unwrap()
        .sdr_baseline_owned = false;
    let mut probe = session.connect();
    let window = probe.create_window(&mut session, TITLE, (320, 240), None);
    probe.draw_solid(&mut session, window, PIXEL);
    session.move_pointer(point(790., 590.));
    let id = session.window_id(TITLE);
    let content = session.client_rectangle(id);
    let commit = session.window_buffer_commit(id).unwrap();

    session.runtime.enable_source_color_management();
    session.roundtrip(&mut probe);
    assert!(!session.runtime.source_management_ready());
    assert!(!session.runtime.wayland.source_color_management_published());
    assert!(!probe.advertises("wp_color_manager_v1"));
    assert!(!session
        .runtime
        .software_rendering
        .as_ref()
        .unwrap()
        .raster_textures
        .source_management_ready());
    let first = session.submit_render(OUTPUT);
    assert!(
        !session.runtime.model.ready(),
        "submission is not completion"
    );
    close(
        session
            .complete_render(first)
            .pixel((content.x + 20) as u32, (content.y + 20) as u32),
        PIXEL,
    );
    assert!(!session.runtime.model.ready(), "every output must complete");
    let second = session.submit_render("Virtual-2");
    assert!(
        !session.runtime.model.ready(),
        "the second frame is still pending"
    );
    session.complete_render(second);
    assert!(
        session.runtime.model.ready(),
        "ordinary frames must reach readiness"
    );

    // Only verified recovery allows the same connected client to learn the
    // contract. No client, surface or buffer commit is replaced by publication.
    session
        .runtime
        .virtual_outputs
        .get_mut(&1)
        .unwrap()
        .sdr_baseline_owned = true;
    session.runtime.try_publish_source_color_management();
    session.roundtrip(&mut probe);
    assert!(session.runtime.source_management_ready());
    assert!(probe.advertises("wp_color_manager_v1"));
    assert_eq!(session.window_buffer_commit(id).unwrap(), commit);
    close(
        session
            .render_output(OUTPUT)
            .pixel((content.x + 20) as u32, (content.y + 20) as u32),
        PIXEL,
    );

    // After publication the promise remains sticky: losing verification cannot
    // silently revert to encoded composition or allow an unmanaged frame.
    session
        .runtime
        .virtual_outputs
        .get_mut(&0)
        .unwrap()
        .sdr_baseline_owned = false;
    assert!(!session.runtime.source_management_ready());
    session.runtime.try_publish_source_color_management();
    assert!(session.runtime.wayland.source_color_management_published());
    assert!(session.try_submit_render(OUTPUT, None).is_err());
    session
        .runtime
        .virtual_outputs
        .get_mut(&0)
        .unwrap()
        .sdr_baseline_owned = true;
    session.runtime.prepare_source_management().unwrap();
    session
        .runtime
        .adopt_output_colors(&[], session.runtime.wayland.state_revision);
    close(
        session
            .render_output(OUTPUT)
            .pixel((content.x + 20) as u32, (content.y + 20) as u32),
        PIXEL,
    );
    assert_eq!(session.window_buffer_commit(id).unwrap(), commit);
}

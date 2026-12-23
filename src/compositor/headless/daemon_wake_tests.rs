//! A Theme Bundle's background that moves by itself keeps its display drawing
//! at every refresh, and only while the daemon says so; a display the broker
//! draws for a reason of its own still asks for the daemon's background behind
//! its frame, where the scene carries the theme's bundle.
//!
//! A virtual display has no DRM device, so no daemon is started and nothing
//! is flipped here: the display's own bookkeeping is driven as the broker's
//! frame and page flip drive it (`hardware/outputs.rs`).

use super::*;
use crate::generation_primitives::builders::background_program;
use crate::performance::BrokerFrameReason;

fn first_display(session: &mut HeadlessSession) -> &mut SurfaceRuntime {
    session
        .runtime
        .virtual_outputs
        .values_mut()
        .next()
        .expect("the session has a display")
}

/// Settles the display: its last frame is on screen and nothing is owed.
fn settle(surface: &mut SurfaceRuntime) {
    surface.begin_frame();
    surface.frame_rendered(true);
    surface.flip.flip_completed();
    assert!(!surface.flip.may_render(), "a settled display owes a frame");
}

#[test]
fn a_picture_the_daemon_says_moves_is_drawn_again_after_every_frame() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let surface = first_display(&mut session);
    settle(surface);

    // A frame that flipped: composing it clears its damage, and the flip
    // owes the next frame.
    surface.begin_frame();
    surface.owe_daemon_frame();
    assert!(surface.flip.may_render());
    surface.frame_rendered(true);
    assert!(!surface.flip.may_render(), "the frame is on its way");
    surface.flip.flip_completed();
    assert!(
        surface.daemon_owes_frame_after_flip(),
        "a moving picture was forgotten at its flip"
    );

    // A frame that queued no flip gets no vblank, so it stays owed at once,
    // for the next refresh's idle wake to draw.
    surface.begin_frame();
    surface.owe_daemon_frame();
    surface.frame_rendered(false);
    assert!(
        surface.flip.may_render(),
        "a moving picture whose frame queued no flip was forgotten"
    );

    // Once the daemon no longer says so, the display rests.
    surface.begin_frame();
    surface.frame_rendered(false);
    assert!(!surface.flip.may_render());
    surface.begin_frame();
    surface.frame_rendered(true);
    surface.flip.flip_completed();
    assert!(!surface.daemon_owes_frame_after_flip());

    // Live particles owe their clearing frame the same way.
    surface.daemon_had_particles = true;
    assert!(surface.daemon_owes_frame_after_flip());
}

#[test]
fn only_the_daemons_own_answer_keeps_a_display_drawing() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let surface = first_display(&mut session);
    settle(surface);

    // The desktop's scene still says it animates after a finite animation
    // settled, or for a layer the daemon does not draw: the frame is drawn,
    // but nothing is owed after it.
    surface.begin_frame();
    surface.follow_daemon_animation(false, true);
    assert!(surface.flip.may_render());
    surface.frame_rendered(true);
    surface.flip.flip_completed();
    assert!(
        !surface.daemon_owes_frame_after_flip(),
        "a stale scene flag kept an idle display drawing"
    );
    surface.begin_frame();
    surface.follow_daemon_animation(false, true);
    surface.frame_rendered(false);
    assert!(!surface.flip.may_render());

    // The daemon's own answer owes the next frame.
    surface.begin_frame();
    surface.follow_daemon_animation(true, false);
    surface.frame_rendered(true);
    surface.flip.flip_completed();
    assert!(surface.daemon_owes_frame_after_flip());
}

#[test]
fn a_daemon_frame_the_broker_draws_instead_owes_nothing_unless_its_flip_was_busy() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let surface = first_display(&mut session);

    for reason in [
        BrokerFrameReason::UploadFailed,
        BrokerFrameReason::DeviceLost,
        BrokerFrameReason::FlipRefused,
        BrokerFrameReason::DaemonFailed,
    ] {
        settle(surface);
        surface.begin_frame();
        surface.follow_daemon_animation(true, true);
        surface.daemon_had_particles = true;
        surface.broker_draws_instead(reason);
        surface.frame_rendered(false);
        assert!(
            !surface.flip.may_render(),
            "{reason:?} asks the daemon again at every refresh"
        );
        assert!(!surface.daemon_owes_frame_after_flip(), "{reason:?}");
    }

    // A flip that was only busy: the picture goes on moving.
    settle(surface);
    surface.begin_frame();
    surface.follow_daemon_animation(true, false);
    surface.broker_draws_instead(BrokerFrameReason::FlipBusy);
    surface.frame_rendered(true);
    surface.flip.flip_completed();
    assert!(surface.daemon_owes_frame_after_flip());

    // A background behind the broker's frame that cannot be shown owes
    // nothing either.
    settle(surface);
    surface.begin_frame();
    surface.follow_daemon_animation(true, false);
    surface.daemon_background_refused();
    surface.frame_rendered(false);
    assert!(!surface.flip.may_render());
}

#[test]
fn a_refused_swapchain_still_wants_the_daemons_background_so_its_daemon_is_started() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    session.settle();
    assert!(
        session
            .runtime
            .wayland
            .desktop_appearance
            .gpu_scene
            .retained_scene
            .is_some(),
        "the settled desktop carries no retained scene"
    );

    // A display whose swapchain was refused is drawn by the broker, which
    // wants the daemon's background behind its frame: it is what starts a
    // daemon that went away.
    for reason in [
        BrokerFrameReason::SwapchainRefused,
        BrokerFrameReason::SwapchainWithoutFramebuffers,
        BrokerFrameReason::FlipRefused,
    ] {
        assert!(
            session.runtime.wants_daemon_background(reason),
            "{reason:?}"
        );
    }
    // Reasons that leave no daemon or cover the background start none.
    for reason in [
        BrokerFrameReason::DaemonFailed,
        BrokerFrameReason::DirectScanout,
        BrokerFrameReason::FlipBusy,
    ] {
        assert!(
            !session.runtime.wants_daemon_background(reason),
            "{reason:?}"
        );
    }

    // A theme drawing its own background program never wants the daemon's.
    session
        .runtime
        .wayland
        .desktop_appearance
        .gpu_scene
        .background_program = Some(background_program(
        String::from("void main() {}"),
        [0; 16],
        100,
    ));
    assert!(!session
        .runtime
        .wants_daemon_background(BrokerFrameReason::SwapchainRefused));
    session
        .runtime
        .wayland
        .desktop_appearance
        .gpu_scene
        .background_program = None;

    // High contrast, a locked session and screen effects turned off leave
    // the bundle out of the scene: no daemon is started or asked for them.
    let refused = BrokerFrameReason::SwapchainRefused;
    session.runtime.effects_disabled = true;
    assert!(
        !session.runtime.wants_daemon_background(refused),
        "effects off"
    );
    session.runtime.effects_disabled = false;
    session.runtime.wayland.desktop_appearance.lock_screen = true;
    assert!(
        !session.runtime.wants_daemon_background(refused),
        "lock screen"
    );
    session.runtime.wayland.desktop_appearance.lock_screen = false;
    session.runtime.wayland.desktop_power.lock_required = true;
    assert!(
        !session.runtime.wants_daemon_background(refused),
        "lock due"
    );
    session.runtime.wayland.desktop_power.lock_required = false;
    let hint = &mut session
        .runtime
        .wayland
        .desktop_appearance
        .gpu_scene
        .theme_hint;
    let before = hint.clone();
    *hint = Some(crate::desktop_protocol::ActiveThemeHint {
        high_contrast: true,
        ..before.clone().unwrap_or_default()
    });
    assert!(
        !session.runtime.wants_daemon_background(refused),
        "high contrast"
    );
    session
        .runtime
        .wayland
        .desktop_appearance
        .gpu_scene
        .theme_hint = before;
    assert!(session.runtime.wants_daemon_background(refused));

    // Nor does a desktop without a retained scene to draw it from.
    session
        .runtime
        .wayland
        .desktop_appearance
        .gpu_scene
        .retained_scene = None;
    assert!(!session
        .runtime
        .wants_daemon_background(BrokerFrameReason::SwapchainRefused));
}

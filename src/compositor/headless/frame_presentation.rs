//! How a display presents follows the window covering it: a fullscreen window,
//! or one declaring game or video content through `wp_content_type_v1`, makes
//! the display immersive, and only that window's `wp_tearing_control_v1` hint
//! may let frames flip without waiting for vertical blank. The person's
//! Variable refresh choice travels through Display Settings, the trial and
//! the durable store like every other display setting.
//!
//! Virtual displays have no KMS backing, so adopting adaptive sync and
//! asynchronous flips on real connectors is left to hardware; the rules that
//! decide when to ask are exercised here and in the broker's unit tests.

use super::display_confirmation::{button, keep, opener, settings_panel, trial, CONTROL_GUARD};
use super::probe::*;
use super::*;
use crate::desktop_protocol::{
    DisplayAdaptiveSync, DisplayHardwareFact, DisplayMonitorIdentity, DisplayVrrSupport,
};
use smithay::reexports::wayland_protocols::wp::content_type::v1::client::{
    wp_content_type_manager_v1::WpContentTypeManagerV1,
    wp_content_type_v1::{self, WpContentTypeV1},
};
use smithay::reexports::wayland_protocols::wp::tearing_control::v1::client::{
    wp_tearing_control_manager_v1::WpTearingControlManagerV1,
    wp_tearing_control_v1::{self, WpTearingControlV1},
};

::wayland_client::delegate_noop!(ProbeState: ignore WpContentTypeManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore WpContentTypeV1);
::wayland_client::delegate_noop!(ProbeState: ignore WpTearingControlManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore WpTearingControlV1);

fn presentation(session: &HeadlessSession) -> OutputPresentation {
    let output = session.runtime.wayland.desktop_outputs[0];
    session.runtime.wayland.output_presentation(output)
}

fn commit(session: &mut HeadlessSession, probe: &mut Probe, window: usize) {
    probe.window_surface(window).commit();
    session.roundtrip(probe);
}

fn tearing_control(probe: &Probe, window: usize) -> WpTearingControlV1 {
    let manager: WpTearingControlManagerV1 = probe.bind_global("wp_tearing_control_manager_v1", 1);
    let control = manager.get_tearing_control(&probe.window_surface(window), &probe.handle(), ());
    manager.destroy();
    control
}

#[test]
fn only_the_window_covering_a_display_decides_how_it_presents() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let mut probe = session.connect();
    let window = probe.create_window(&mut session, "Game", (640, 400), None);

    let manager: WpContentTypeManagerV1 = probe.bind_global("wp_content_type_manager_v1", 1);
    let content =
        manager.get_surface_content_type(&probe.window_surface(window), &probe.handle(), ());
    content.set_content_type(wp_content_type_v1::Type::Game);
    let control = tearing_control(&probe, window);
    control.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
    session.roundtrip(&mut probe);
    assert_eq!(
        presentation(&session),
        OutputPresentation::default(),
        "hints wait for the surface's commit"
    );
    commit(&mut session, &mut probe, window);
    assert_eq!(
        presentation(&session),
        OutputPresentation::default(),
        "a game in a window beside the desktop leaves the display alone"
    );

    probe.set_fullscreen(&mut session, window);
    commit(&mut session, &mut probe, window);
    assert_eq!(
        presentation(&session),
        OutputPresentation {
            immersive: true,
            tearing: true
        }
    );

    // Destroying the control resets the hint at the next commit, and a new
    // control may then be made for the same surface.
    control.destroy();
    session.roundtrip(&mut probe);
    assert!(
        presentation(&session).tearing,
        "the reset waits for a commit"
    );
    commit(&mut session, &mut probe, window);
    assert_eq!(
        presentation(&session),
        OutputPresentation {
            immersive: true,
            tearing: false
        }
    );
    let control = tearing_control(&probe, window);
    control.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
    commit(&mut session, &mut probe, window);
    assert!(presentation(&session).tearing);

    // A second window stacked over part of the display takes it out of the
    // game's hands.
    let note = probe.create_window(&mut session, "Note", (200, 100), None);
    session.roundtrip(&mut probe);
    assert_eq!(presentation(&session), OutputPresentation::default());
    probe.close_window(&mut session, note);
    session.roundtrip(&mut probe);
    assert!(presentation(&session).immersive);

    // Leaving fullscreen keeps the declared game content, but a window that
    // no longer covers the display is not immersive.
    content.set_content_type(wp_content_type_v1::Type::None);
    probe.unset_fullscreen(&mut session, window);
    commit(&mut session, &mut probe, window);
    assert_eq!(presentation(&session), OutputPresentation::default());
}

#[test]
fn variable_refresh_is_chosen_kept_and_remembered_per_display() {
    seeddesk_test_seal::seal_test!();
    let mut session =
        HeadlessSession::start(&[VirtualDisplay::with_modes("Virtual-1", &[(1280, 800, 60)])]);
    let physical = session.displays()[0].physical.clone().unwrap();
    let mut capabilities = physical.capabilities;
    capabilities.vrr_capable = DisplayHardwareFact::Known { value: true };
    capabilities.vrr = DisplayHardwareFact::Known {
        value: DisplayVrrSupport::Advertised,
    };
    session.set_physical_display_facts(
        0,
        DisplayMonitorIdentity::Edid {
            fingerprint: "c".repeat(64),
            manufacturer: "AUS".into(),
            product_code: 9,
            serial_number: Some(3),
        },
        capabilities,
    );
    assert_eq!(
        session.displays()[0].adaptive_sync,
        DisplayAdaptiveSync::Off
    );

    let opener = opener(&mut session);
    session.click(centre(&opener));
    let (inventory, panel, _) = settings_panel(&mut session);
    let (_, choice) = inventory.one("the Variable refresh row", |node| {
        node.role == "checkbox_row"
            && node.label == "Variable refresh"
            && inventory.descends_from(node, panel)
    });
    session.click(centre(choice));
    assert_eq!(
        session.displays()[0].adaptive_sync,
        DisplayAdaptiveSync::Off,
        "choosing it changes nothing before Apply"
    );
    let (inventory, panel, _) = settings_panel(&mut session);
    session.click(centre(&button(&inventory, panel, "Apply")));
    let pending = trial(&mut session);
    assert_eq!(
        session.displays()[0].adaptive_sync,
        DisplayAdaptiveSync::Fullscreen
    );
    assert!(session
        .stored()
        .is_none_or(|stored| stored["displays"][0].get("adaptive_sync").is_none()));
    session.advance(CONTROL_GUARD);
    keep(&mut session, &pending, false);
    session.wait_for("the kept display settings to be saved", |session| {
        matches!(session.display_change(), DisplayChange::Finished { .. })
    });
    let stored = session.stored().expect("a kept configuration is stored");
    assert_eq!(stored["displays"][0]["adaptive_sync"], "fullscreen");

    let session = session.restart();
    assert_eq!(
        session.displays()[0].adaptive_sync,
        DisplayAdaptiveSync::Fullscreen,
        "a new session starts the display with the kept choice"
    );
}

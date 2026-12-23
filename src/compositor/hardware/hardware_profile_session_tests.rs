//! Whole desks of real displays on the headless runtime: one display's
//! unusable layout, a dock that goes away and comes back while the session
//! sleeps, and a connector that returns with another monitor on it.
//!
//! Mounted below `headless::daemon_frames`, whose buffer and daemon helpers
//! these scenarios share.

use super::*;
use crate::compositor::rendering::daemon_host::tests::mock_daemon_refusing;
use crate::desktop_protocol::{
    DisplayAdaptiveSyncState, DisplayHardwareCapabilities, DisplayHardwareFact as Fact,
    DisplayMonitorIdentity, DisplayVrrSupport, OutputColorDeclaration,
};
use seeddesk_core::color::{
    ColorMatrix, SdrImageDescription, SdrPrimaries, SdrTransfer, TransferCurve,
};

/// RDNA 2 tiling without and with DCC, and Intel's Y tiling without and with
/// its render compression.
const AMD_TILED: u64 = 0x0200_0000_1880_1b03;
const AMD_DCC: u64 = 0x0200_0000_1896_bb03;
const INTEL_Y: u64 = 0x0100_0000_0000_0002;
const INTEL_CCS: u64 = 0x0100_0000_0000_0006;

#[derive(Clone, Copy)]
struct Desk {
    name: &'static str,
    mode: (u16, u16, u16),
    scale: u32,
    x: i32,
}

impl Desk {
    fn display(self) -> VirtualDisplay {
        VirtualDisplay::with_modes(self.name, &[self.mode])
    }
}

/// A 120 Hz laptop panel at 200 % with a 165 Hz and a 60 Hz monitor docked.
const PANEL: Desk = Desk {
    name: "card1-eDP-1",
    mode: (2880, 1800, 120),
    scale: 200,
    x: 0,
};
const FAST: Desk = Desk {
    name: "card1-DP-5",
    mode: (2560, 1440, 165),
    scale: 100,
    x: 1440,
};
const FINE: Desk = Desk {
    name: "card1-DP-6",
    mode: (3840, 2160, 60),
    scale: 150,
    x: 4000,
};

fn start(desk: &[Desk]) -> HeadlessSession {
    let store = serde_json::json!({
        "schema": 2,
        "displays": desk.iter().map(|display| serde_json::json!({
            "name": display.name,
            "enabled": true,
            "x": display.x,
            "y": 0,
            "mode": {
                "width": display.mode.0,
                "height": display.mode.1,
                "refresh_mhz": u32::from(display.mode.2) * 1000,
            },
            "scale_percent": display.scale,
            "primary": display.x == 0,
            "adaptive_sync": "fullscreen",
        })).collect::<Vec<_>>(),
        "generation": { "hidden_bars": [] },
    });
    let displays: Vec<_> = desk.iter().map(|display| display.display()).collect();
    HeadlessSession::start_with(
        HeadlessStart::new(&displays).store(serde_json::to_vec(&store).unwrap()),
    )
}

/// Where each display stands, by name rather than by discovery order.
fn arrangement(session: &HeadlessSession) -> BTreeMap<String, (Rect, u32, DisplayMode, bool)> {
    session
        .runtime
        .virtual_outputs
        .values()
        .map(|surface| {
            let shown = surface.inventory_entry();
            let facts = (
                surface.rectangle,
                shown.scale_percent,
                shown.mode,
                shown.primary,
            );
            (shown.name, facts)
        })
        .collect()
}

/// Opens a window on `display`, where the pointer stands when it opens.
fn open_on(
    session: &mut HeadlessSession,
    program: &mut Probe,
    display: &Desk,
    title: &str,
) -> (usize, u64) {
    let place = arrangement(session)[display.name].0;
    session.move_pointer(crate::model::Point {
        x: f64::from(place.x + place.width / 2),
        y: f64::from(place.y + place.height / 2),
    });
    let window = program.create_window(session, title, (400, 300), None);
    let id = session.window_id(title);
    assert!(
        within(session.client_rectangle(id), place),
        "{title} did not open on {}",
        display.name
    );
    (window, id)
}

fn within(window: Rect, display: Rect) -> bool {
    window.x >= display.x
        && window.y >= display.y
        && window.x + window.width <= display.x + display.width
        && window.y + window.height <= display.y + display.height
}

/// A program on the 165 Hz monitor draws in a layout this card's driver fails
/// to import: the broker draws that monitor and the daemon keeps the laptop's
/// panel. Once the program draws in a plain layout the daemon has both again.
#[test]
fn a_layout_the_driver_refuses_returns_only_the_display_showing_it_to_the_broker() {
    seeddesk_test_seal::seal_test!();
    for (tiled, compressed) in [(AMD_TILED, AMD_DCC), (INTEL_Y, INTEL_CCS)] {
        let mut session = start(&[PANEL, FAST]);
        session.offer_dmabuf_layouts(&[tiled, compressed]);
        let mut program = session.connect();
        open_on(&mut session, &mut program, &PANEL, "Editor");
        let (video, shown) = open_on(&mut session, &mut program, &FAST, "Video");
        let importable = vec![layout(tiled), layout(compressed)];
        let (mut daemon, offers) = mock_daemon_refusing(importable, &[compressed]);
        let places = arrangement(&session);
        let frame =
            |session: &mut HeadlessSession, daemon: &mut RenderDaemonHost, display: &Desk| {
                session
                    .runtime
                    .plan_headless_daemon_frame(daemon, places[display.name].0)
            };

        program.draw_dmabuf(&mut session, video, compressed);
        let refused = frame(&mut session, &mut daemon, &FAST).expect_err("the driver refused");
        assert_eq!(refused.reason, BrokerFrameReason::BufferRefused);
        let asked = offers();
        for _ in 0..165 {
            // The program goes on flipping between buffers of that layout.
            program.draw_dmabuf(&mut session, video, compressed);
            let refused = frame(&mut session, &mut daemon, &FAST).expect_err("still refused");
            assert_eq!(refused.reason, BrokerFrameReason::BufferRefused);
            assert_eq!(refused.surface.unwrap().modifier, Some(compressed));
        }
        assert_eq!(offers(), asked, "the daemon was asked about it again");
        let placements = frame(&mut session, &mut daemon, &PANEL).expect("the panel is untouched");
        assert!(!placements.is_empty());
        assert!(session.placement_of(shown, &placements).is_none());
        assert_eq!(daemon.total_failures(), 0);

        program.draw_dmabuf(&mut session, video, tiled);
        let placements = frame(&mut session, &mut daemon, &FAST).expect("a layout it imports");
        assert!(session.placement_of(shown, &placements).is_some());
        frame(&mut session, &mut daemon, &PANEL).expect("the panel is still the daemon's");
        assert_eq!(session.window_id("Video"), shown);
        daemon.shutdown();
        program.disconnect(&mut session);
    }
}

/// One connector as discovery finds it: gone, or with a display on it.
type Found = (u32, Option<Desk>);

/// Sleeps and wakes the session, which then finds `connectors` changed, in
/// the order the kernel lists them.
fn resume_finding(session: &mut HeadlessSession, connectors: &[Found]) {
    session.switch_away(2);
    session.switch_back();
    session
        .runtime
        .activate_graphics_with(
            |_| Ok(false),
            |_| Ok(()),
            |_| connectors.to_vec(),
            |runtime, (index, display)| match display {
                Some(display) => runtime.connect_virtual_output(index, &display.display()),
                None => {
                    runtime.disconnect_output(OutputKey::Virtual(index));
                    Ok(())
                }
            },
            Runtime::restore_stored_output_enablement,
        )
        .expect("resume after a dock changed");
    session.settle();
}

#[test]
fn a_dock_lost_in_sleep_and_found_again_in_another_order_restores_the_desk() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[PANEL, FAST, FINE]);
    let desk = arrangement(&session);
    assert_eq!(desk.len(), 3);
    assert_eq!(desk[FINE.name].0.width, 2560, "3840 pixels at 150 %");
    let stored = session.stored();
    let mut program = session.connect();
    let windows = [(PANEL, "Editor"), (FAST, "Game"), (FINE, "Film")]
        .map(|(display, title)| open_on(&mut session, &mut program, &display, title).1);

    let titles = ["Editor", "Game", "Film"];
    let mut connectors = (1, 2);
    for (game, film) in [(9, 4), (3, 12)] {
        resume_finding(&mut session, &[(connectors.0, None), (connectors.1, None)]);
        let undocked = arrangement(&session);
        assert_eq!(undocked.len(), 1);
        assert_eq!(undocked[PANEL.name], desk[PANEL.name], "the panel moved");
        session.roundtrip(&mut program);
        for (title, id) in titles.into_iter().zip(windows) {
            assert_eq!(session.window_id(title), id);
            assert!(
                within(session.client_rectangle(id), undocked[PANEL.name].0),
                "{title} is out of reach"
            );
        }

        // MultiStream ports come back as new objects, the 60 Hz one first.
        resume_finding(&mut session, &[(film, Some(FINE)), (game, Some(FAST))]);
        connectors = (game, film);
        assert_eq!(arrangement(&session), desk);
        assert_eq!(session.stored(), stored, "a dock rewrote the kept choices");
        session.roundtrip(&mut program);
        assert_eq!(titles.map(|title| session.window_id(title)), windows);
    }
    assert!(session.broker_running());
    program.disconnect(&mut session);
}

fn monitor(fingerprint: char, product_code: u16) -> DisplayMonitorIdentity {
    DisplayMonitorIdentity::Edid {
        fingerprint: fingerprint.to_string().repeat(64),
        manufacturer: "TST".into(),
        product_code,
        serial_number: Some(1),
    }
}

/// Unplugging a monitor and plugging another into the same connector keeps
/// nothing the broker learned of the first: not its calibration, not that it
/// was adaptive, and not that the driver refused it.
#[test]
fn another_monitor_on_the_same_connector_starts_with_nothing_of_the_first() {
    seeddesk_test_seal::seal_test!();
    const DOCKED: u32 = 1;
    let mut session = start(&[PANEL, FAST]);
    session.enable_software_rendering();
    let plain = session.displays()[0].physical.clone().unwrap().capabilities;
    let with_vrr = |vrr| DisplayHardwareCapabilities {
        vrr_capable: Fact::Known { value: true },
        vrr: Fact::Known { value: vrr },
        ..plain.clone()
    };
    let shown = |session: &HeadlessSession| {
        session
            .displays()
            .into_iter()
            .find(|display| display.name == FAST.name)
            .expect("the docked display")
    };
    let replace = |session: &mut HeadlessSession, identity, capabilities| {
        session
            .runtime
            .disconnect_output(OutputKey::Virtual(DOCKED));
        session.runtime.finish_topology_change().unwrap();
        session
            .runtime
            .connect_virtual_output(DOCKED, &FAST.display())
            .unwrap();
        session.set_physical_display_facts(DOCKED, identity, capabilities);
        session.runtime.finish_topology_change().unwrap();
    };

    session.set_physical_display_facts(
        DOCKED,
        monitor('a', 1),
        with_vrr(DisplayVrrSupport::Advertised),
    );
    session.runtime.update_desktop_environment();
    let calibrated = OutputColorDeclaration {
        target: shown(&session).physical_target().unwrap(),
        encoding: SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24),
        linear_adjustment: ColorMatrix::identity(),
        calibration: Some(std::array::from_fn(|_| {
            TransferCurve::new(vec![0, 32_768]).unwrap()
        })),
        profile: None,
    };
    session
        .runtime
        .prepare_output_colors(std::slice::from_ref(&calibrated), None)
        .unwrap();
    let revision = session.runtime.wayland.state_revision;
    session
        .runtime
        .adopt_output_colors(std::slice::from_ref(&calibrated), revision);
    session.runtime.wayland.desktop_appearance.output_colors = vec![calibrated.clone()];
    let docked = session.runtime.virtual_outputs.get_mut(&DOCKED).unwrap();
    assert_eq!(docked.output_color.declaration, Some(calibrated.clone()));
    assert!(docked.output_color.prepared.is_some());
    assert!(docked.adaptive_sync_advertised());
    assert!(docked.adaptive_sync.wanted(true, true, true));
    docked.adaptive_sync.adopted(true);
    assert_eq!(
        docked.adaptive_sync.state(),
        DisplayAdaptiveSyncState::Active
    );

    // A monitor that only changes its rate with a modeset.
    replace(
        &mut session,
        monitor('b', 2),
        with_vrr(DisplayVrrSupport::RequiresModeset),
    );
    let second = shown(&session);
    assert!(!calibrated.target.matches_display(&second));
    assert!(!session
        .runtime
        .wayland
        .desktop_appearance
        .output_colors
        .iter()
        .any(|color| color.target.name == FAST.name));
    let docked = session.runtime.virtual_outputs.get_mut(&DOCKED).unwrap();
    assert_eq!(docked.output_color.declaration, None);
    assert_eq!(
        docked.adaptive_sync.state(),
        DisplayAdaptiveSyncState::Inactive
    );
    assert!(!docked.adaptive_sync_advertised());
    docked.adaptive_sync.refused();

    // The first one again: its facts are read anew, and it is asked anew.
    replace(
        &mut session,
        monitor('a', 1),
        with_vrr(DisplayVrrSupport::Advertised),
    );
    let third = shown(&session);
    assert!(!calibrated.target.matches_display(&third));
    assert_ne!(
        third.physical.as_ref().unwrap().incarnation,
        second.physical.as_ref().unwrap().incarnation
    );
    let docked = &session.runtime.virtual_outputs[&DOCKED];
    assert!(docked.adaptive_sync_advertised());
    assert!(docked.adaptive_sync.wanted(true, true, true));
    assert_eq!(docked.adaptive_sync.change(true), Some(true));
}

/// Only a driver that switches without a modeset counts as advertising it;
/// one that answered nothing counts as not.
#[test]
fn variable_refresh_is_advertised_only_where_switching_it_needs_no_modeset() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[PANEL]);
    let physical = session.displays()[0].physical.clone().unwrap();
    let known = |value| Fact::Known { value };
    for (vrr, advertised) in [
        (known(DisplayVrrSupport::Advertised), true),
        (known(DisplayVrrSupport::RequiresModeset), false),
        (known(DisplayVrrSupport::Unsupported), false),
        (Fact::QueryFailed, false),
        (known(DisplayVrrSupport::Advertised), true),
        (Fact::Absent, false),
    ] {
        let capabilities = DisplayHardwareCapabilities {
            vrr_capable: Fact::Known { value: true },
            vrr: vrr.clone(),
            ..physical.capabilities.clone()
        };
        session.set_physical_display_facts(0, physical.monitor.clone(), capabilities);
        assert_eq!(
            session.runtime.virtual_outputs[&0].adaptive_sync_advertised(),
            advertised,
            "{vrr:?}"
        );
    }
}

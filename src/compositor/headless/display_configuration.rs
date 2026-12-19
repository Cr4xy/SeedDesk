//! Display Settings walked through a whole configuration, end to end on a
//! headless session: a resolution tried and reverted, the first display
//! turned upright and kept, a further turn left to run out, and the second
//! display mirroring the first at its own mode, refresh and scale — with an
//! application's window standing through all of it and a session started
//! again from what was kept.
//!
//! This is what the full VM layer's `display-configuration` case asserted
//! about the broker and the generation together, read here from what a
//! client is told of every display (`wl_output` and `xdg_output`, as the VM
//! case's layout probe read it), from the broker's durable store, from the
//! windows the broker holds and from where a touch lands in a program's
//! window. What needs a machine stays with the VM case: the KMS modeset
//! itself, the direction a turned display physically scans out, installed
//! capture/scanout wiring, the libinput association of a touchscreen with its
//! connector, and a partial modeset rolled back by the driver. The reload and
//! worker-crash recovery under a standing mirror, and the broker's rollback
//! of a partial modeset, are `display_recovery.rs`.
//! Production software-GLES tests additionally exercise orientation, fitted
//! mirror pixels, upright capture PNGs and restored output lifetimes.

use super::display_confirmation::{
    button, close, finished, keep, opener, settings_panel, snapshot, trial, Snapshot, Trial,
    CONTROL_GUARD, LEASE,
};
use super::probe::*;
use super::*;
use crate::widget_inspection::WidgetWorkState;
use ::wayland_client::protocol::wl_output::Transform;

pub(super) const SOURCE: &str = "Virtual-1";
pub(super) const PROJECTOR: &str = "Virtual-2";

/// The two connectors: the first offers two resolutions, the projector two
/// resolutions at two refresh rates each, so the mirror can differ from its
/// source in mode, refresh and scale at once.
pub(super) fn displays() -> Vec<VirtualDisplay> {
    vec![
        VirtualDisplay::with_modes(SOURCE, &[(1280, 800, 60), (1024, 768, 60)]),
        VirtualDisplay::with_modes(
            PROJECTOR,
            &[
                (1280, 800, 60),
                (1280, 800, 50),
                (1024, 768, 60),
                (1024, 768, 50),
            ],
        ),
    ]
}

/// The second display made a mirror of the first at a lower resolution and
/// refresh and a larger scale.
pub(super) const MIRROR_STEPS: &[(&str, bool)] = &[
    ("Selected display", true),
    ("Resolution", false),
    ("Refresh rate", false),
    ("Render scale", true),
    ("Render scale", true),
    ("Render scale", true),
    ("Render scale", true),
    ("Render scale", true),
    ("Extend or mirror", true),
];

/// Every window the broker holds, as what makes it the same window of the
/// same program: its identity, its application, the launch it came from and
/// the connection it draws on.
pub(super) fn identities(
    session: &HeadlessSession,
) -> BTreeSet<(u64, Option<String>, String, u64)> {
    session
        .runtime
        .wayland
        .windows
        .iter()
        .filter(|record| record.shell.alive())
        .map(|record| {
            (
                record.id,
                record.application.clone(),
                format!("{:?}", record.application_instance),
                record.client_connection,
            )
        })
        .collect()
}

/// Opens Settings, steps each control (`true` = forward), verifies stepping alone applies nothing,
/// presses Apply, and returns the prior snapshot.
pub(super) fn press_apply(session: &mut HeadlessSession, steps: &[(&str, bool)]) -> Snapshot {
    let before = snapshot(session);
    let opener = opener(session);
    session.click(centre(&opener));
    let (_, _, identity) = settings_panel(session);
    for (label, forward) in steps {
        let (inventory, panel, stepped) = settings_panel(session);
        assert_eq!(stepped, identity, "stepping replaced the Settings panel");
        let label = format!("{}: {label}", if *forward { "Next" } else { "Previous" });
        session.click(centre(&button(&inventory, panel, &label)));
    }
    assert_eq!(
        snapshot(session),
        before,
        "stepping the settings changed a display before Apply"
    );
    let (inventory, panel, _) = settings_panel(session);
    session.click(centre(&button(&inventory, panel, "Apply")));
    before
}

fn apply(session: &mut HeadlessSession, steps: &[(&str, bool)]) -> (Trial, Snapshot) {
    let before = press_apply(session, steps);
    let trial = trial(session);
    let tentative = snapshot(session);
    assert_eq!(
        tentative.stored, before.stored,
        "Apply stored a configuration nobody kept"
    );
    (trial, tentative)
}

/// Keeps a pending mirror: mirrored displays share one rectangle so the desktop omits the owning
/// display from the scope, and the prompt is matched by role like the VM case.
pub(super) fn keep_mirror(session: &mut HeadlessSession, before: &Snapshot) {
    let prompt = |session: &mut HeadlessSession| {
        let inventory = session.inventory();
        let (dialog, _) = inventory.one("the display confirmation", |node| {
            node.role == "dialog" && node.label == "Display confirmation"
        });
        let (_, keep) = inventory.one("Keep", |node| {
            node.role == "button" && node.label == "Keep" && inventory.descends_from(node, dialog)
        });
        keep.clone()
    };
    assert!(matches!(
        session.display_change(),
        DisplayChange::Pending { .. }
    ));
    assert_eq!(
        session.stored(),
        before.stored,
        "Apply stored a mirror nobody kept"
    );
    assert!(
        !prompt(session).interaction.enabled,
        "Keep was live the moment the mirror's prompt appeared"
    );
    session.advance(CONTROL_GUARD);
    let keep = prompt(session);
    assert!(keep.interaction.enabled && keep.interaction.supports_press);
    session.click(centre(&keep));
    session.wait_for("the kept mirror's save to be reported", |session| {
        matches!(session.display_change(), DisplayChange::Finished { .. })
    });
    let inventory = session.inventory();
    assert!(
        inventory
            .all(|node| node.role == "dialog" && node.label == "Display confirmation")
            .is_empty(),
        "the kept mirror's prompt stayed standing"
    );
}

fn revert(session: &mut HeadlessSession, trial: &Trial) {
    let inventory = super::display_confirmation::inventory(session);
    let dialog = super::display_confirmation::trial_dialogs(&inventory, trial)[0];
    session.click(centre(&button(&inventory, dialog, "Revert")));
    finished(session, trial, WidgetWorkState::Failed);
    close(session, trial, false);
}

fn client<'a>(snapshot: &'a Snapshot, name: &str) -> &'a super::client::ClientOutput {
    snapshot
        .client
        .iter()
        .find(|output| output.name == name)
        .unwrap_or_else(|| panic!("clients are told of no display named {name}"))
}

fn stored_display<'a>(snapshot: &'a Snapshot, name: &str) -> &'a serde_json::Value {
    snapshot
        .stored
        .as_ref()
        .expect("a kept configuration is stored")["displays"]
        .as_array()
        .expect("the store holds its displays")
        .iter()
        .find(|display| display["name"] == name)
        .unwrap_or_else(|| panic!("the store keeps no display named {name}"))
}

#[test]
fn display_settings_try_turn_mirror_and_restore_a_configuration_around_a_running_program() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&displays());
    let mut program = session.connect_as(ProbeIdentity::new("program", 1));
    let window = program.create_window(&mut session, "Program", (500, 300), None);
    let original = snapshot(&mut session);
    let windows = identities(&session);
    assert_eq!(
        original.client.len(),
        2,
        "clients are not told of both displays"
    );
    assert_eq!(original.stored, None);

    let (trial, tried) = apply(&mut session, &[("Resolution", false)]);
    assert_ne!(
        client(&tried, SOURCE).mode,
        client(&original, SOURCE).mode,
        "the resolution tried is not the mode clients are told"
    );
    revert(&mut session, &trial);
    assert_eq!(snapshot(&mut session), original);
    assert_eq!(identities(&session), windows);

    let (trial, _) = apply(&mut session, &[("Orientation", true)]);
    keep(&mut session, &trial, false);
    let portrait = snapshot(&mut session);
    let (turned, landscape) = (client(&portrait, SOURCE), client(&original, SOURCE));
    assert_eq!(
        (turned.logical.width, turned.logical.height),
        (landscape.logical.height, landscape.logical.width),
        "the turned display's logical axes were not swapped for clients"
    );
    assert_eq!(turned.transform, Transform::_270);
    assert_eq!(landscape.transform, Transform::Normal);
    assert_eq!(stored_display(&portrait, SOURCE)["orientation"], "portrait");
    assert_eq!(identities(&session), windows);

    let display = session.layout()[0];
    let placed = session.client_rectangle(session.window_id("Program"));
    let mut touched = Vec::new();
    for (slot, (dx, dy)) in [(0_u32, (0, 0)), (1, (40, 30))] {
        let (x, y) = (
            placed.x + placed.width / 3 + dx,
            placed.y + placed.height / 3 + dy,
        );
        // The panel is turned clockwise, so its own x runs up the upright
        // desktop and its own y runs along it: the VM case's mapping.
        let native = (
            1.0 - f64::from(y - display.y) / f64::from(display.height),
            f64::from(x - display.x) / f64::from(display.width),
        );
        program.forget_events(&mut session);
        session.touch_down(slot, SOURCE, native);
        session.touch_motion(slot, SOURCE, native);
        session.touch_up(slot);
        session.roundtrip(&mut program);
        let moved = program.state.events.iter().find_map(|event| match event {
            ProbeEvent::TouchMotion { x, y, .. } => Some((*x, *y)),
            _ => None,
        });
        assert_eq!(
            moved,
            Some((f64::from(x - placed.x), f64::from(y - placed.y))),
            "the finger's motion was told elsewhere than it stood"
        );
        let down = program
            .state
            .events
            .iter()
            .find_map(|event| match event {
                ProbeEvent::TouchDown {
                    window: on, x, y, ..
                } if *on == window => Some((*x, *y)),
                _ => None,
            })
            .expect("the touch never reached the program's window");
        assert!(
            program
                .state
                .events
                .iter()
                .any(|event| matches!(event, ProbeEvent::TouchUp { .. })),
            "the finger lifting never reached the program"
        );
        assert_eq!(
            down,
            (f64::from(x - placed.x), f64::from(y - placed.y)),
            "the touch landed elsewhere in the window than the finger stood"
        );
        touched.push(down);
    }
    assert_eq!(
        (touched[1].0 - touched[0].0, touched[1].1 - touched[0].1),
        (40.0, 30.0),
        "the turned display's touch axes or scale disagree with the upright window"
    );

    let (trial, _) = apply(&mut session, &[("Orientation", false)]);
    assert_eq!(
        session.stored(),
        portrait.stored,
        "a turn nobody kept replaced the stored configuration"
    );
    session.advance_in_steps(
        LEASE - CONTROL_GUARD - Duration::from_millis(1),
        Duration::from_secs(1),
    );
    assert!(matches!(
        session.display_change(),
        DisplayChange::Pending {
            remaining_millis: 1,
            ..
        }
    ));
    session.advance(Duration::from_millis(1));
    finished(&mut session, &trial, WidgetWorkState::Failed);
    assert_eq!(snapshot(&mut session), portrait);
    close(&mut session, &trial, false);
    assert_eq!(identities(&session), windows);

    let (trial, _) = apply(&mut session, &[("Orientation", false)]);
    keep(&mut session, &trial, false);
    let landscape = snapshot(&mut session);
    assert_eq!(landscape.client, original.client);

    let before = press_apply(&mut session, MIRROR_STEPS);
    keep_mirror(&mut session, &before);
    let mirrored = snapshot(&mut session);
    assert_eq!(
        mirrored
            .client
            .iter()
            .map(|output| output.name.as_str())
            .collect::<Vec<_>>(),
        [SOURCE],
        "the mirror is offered to clients as a second workspace"
    );
    let stored = mirrored.stored.as_ref().expect("the mirror was stored");
    assert_eq!(
        stored["displays"].as_array().map(Vec::len),
        Some(2),
        "the store did not keep both connectors: {stored}"
    );
    let (source, projector) = (
        stored_display(&mirrored, SOURCE),
        stored_display(&mirrored, PROJECTOR),
    );
    assert_eq!(projector["mirror_of"], SOURCE);
    assert_ne!(projector["mode"], source["mode"]);
    assert_ne!(
        projector["mode"]["refresh_mhz"], source["mode"]["refresh_mhz"],
        "the projector does not keep a refresh of its own"
    );
    assert_ne!(projector["scale_percent"], source["scale_percent"]);
    let projected = mirrored
        .displays
        .iter()
        .find(|display| display.name == PROJECTOR)
        .expect("the broker still drives the projector");
    assert_eq!(projected.mirror_of.as_deref(), Some(SOURCE));
    assert_eq!(
        serde_json::to_value(projected.mode).expect("a mode"),
        projector["mode"],
        "the projector is not driven at the mode kept for it"
    );
    assert_eq!(identities(&session), windows);
    drop(program);

    let mut session = session.restart();
    let restored = snapshot(&mut session);
    assert_eq!(restored.client, mirrored.client);
    assert_eq!(restored.layout, mirrored.layout);
    assert_eq!(restored.displays, mirrored.displays);
    assert_eq!(restored.stored, mirrored.stored);
}

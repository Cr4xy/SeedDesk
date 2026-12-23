//! A display transaction left pending when the generation is replaced or
//! dies, and one whose second modeset fails, end to end on a headless
//! session.
//!
//! This is what the full VM layer's `display-configuration` case asserted of
//! the broker and the generation together under a kept mirror: a reload while
//! Extend is pending returning every display to the kept mirror, the
//! generation killed while Extend is pending brought back by the broker over
//! the same kept mirror, a shell that answers afterwards, and neither
//! touching the program's window or what the store kept; and a failure of the
//! second of two modesets rolled back to the displays as they stood. The
//! modesets themselves, physical mirror scanout and a driver's own partial
//! modeset stay with the VM case. Software-GLES scenarios separately verify
//! fresh output lifetimes and actual composed pixels after rollback.

use super::display_configuration::{displays, identities, keep_mirror, press_apply, MIRROR_STEPS};
use super::display_confirmation::{button, snapshot, Snapshot};
use super::generations::process_exists;
use super::probe::*;
use super::*;
use crate::widget_inspection::WidgetInventoryNode;

fn mirrored() -> (HeadlessSession, Probe, Snapshot) {
    let mut session = HeadlessSession::start_with(HeadlessStart::new(&displays()).capture_logs());
    let mut program = session.connect_as(ProbeIdentity::new("program", 1));
    program.create_window(&mut session, "Program", (500, 300), None);
    let before = press_apply(&mut session, MIRROR_STEPS);
    keep_mirror(&mut session, &before);
    let kept = snapshot(&mut session);
    assert_eq!(
        kept.client.len(),
        1,
        "the kept mirror is offered as a second display"
    );
    (session, program, kept)
}

/// The desktop's inventory. Two displays showing one picture publish one
/// scope that names neither of them, so everything here is found by what it
/// is rather than by the display it stands on.
fn desktop_inventory(session: &mut HeadlessSession) -> Inventory {
    session.inventory()
}

fn settings_opener(session: &mut HeadlessSession) -> WidgetInventoryNode {
    for _ in 0..=10 {
        let inventory = desktop_inventory(session);
        let opener = inventory
            .all(|node| {
                node.role == "button"
                    && (node.label == "Display settings"
                        || node.label.starts_with("Display settings: "))
            })
            .into_iter()
            .map(|(_, node)| node.clone())
            .find(|node| node.interaction.enabled);
        if let Some(opener) = opener {
            return opener;
        }
        session.advance(Duration::from_millis(100));
    }
    panic!("no Display settings button ever took a press");
}

fn settings(inventory: &Inventory) -> Option<usize> {
    let panels = inventory.all(|node| node.role == "panel" && node.label == "Displays & Power");
    assert!(panels.len() <= 1, "more than one Settings panel stands");
    panels.first().map(|(index, _)| *index)
}

fn apply_anywhere(session: &mut HeadlessSession, steps: &[(&str, bool)]) {
    let opener = settings_opener(session);
    session.click(centre(&opener));
    for (label, forward) in steps {
        let inventory = desktop_inventory(session);
        let panel = settings(&inventory).expect("Settings opened");
        let label = format!("{}: {label}", if *forward { "Next" } else { "Previous" });
        session.click(centre(&button(&inventory, panel, &label)));
    }
    let inventory = desktop_inventory(session);
    let panel = settings(&inventory).expect("Settings stands");
    session.click(centre(&button(&inventory, panel, "Apply")));
}

fn extend(session: &mut HeadlessSession, kept: &Snapshot) {
    apply_anywhere(session, &[("Extend or mirror", false)]);
    assert!(
        matches!(session.display_change(), DisplayChange::Pending { .. }),
        "Extend is not pending"
    );
    let pending = snapshot(session);
    assert_eq!(
        pending.client.len(),
        2,
        "the pending Extend does not offer clients both displays"
    );
    assert_eq!(pending.stored, kept.stored, "Apply stored the Extend");
}

fn shell_answers(session: &mut HeadlessSession) {
    for _ in 0..4 {
        let inventory = desktop_inventory(session);
        let Some((notice, _)) = inventory
            .all(|node| node.role == "dialog" && node.label == "Display confirmation")
            .first()
            .copied()
        else {
            break;
        };
        let close = inventory
            .one("the notice's Close", |node| {
                node.role == "button"
                    && node.label == "Close"
                    && inventory.descends_from(node, notice)
            })
            .1
            .clone();
        if !close.interaction.enabled {
            session.advance(super::display_confirmation::CONTROL_GUARD);
        }
        session.click(centre(&close));
    }
    let inventory = desktop_inventory(session);
    if let Some(panel) = settings(&inventory) {
        session.click(centre(&button(&inventory, panel, "Close")));
    }
    let inventory = desktop_inventory(session);
    assert!(
        inventory
            .all(|node| node.role == "dialog" && node.label == "Display confirmation")
            .is_empty(),
        "a notice could not be dismissed"
    );
    let opener = settings_opener(session);
    session.click(centre(&opener));
    let inventory = desktop_inventory(session);
    let panel = settings(&inventory).expect("Settings does not open");
    session.click(centre(&button(&inventory, panel, "Close")));
    let inventory = desktop_inventory(session);
    assert_eq!(settings(&inventory), None, "Settings does not close");
}

/// `Super+W` while Extend is pending reverts the transaction before handing the desktop to the new
/// generation, keeping the mirror in the store and preserving the client window and shell.
#[test]
fn a_reload_while_extend_is_pending_returns_every_display_to_the_kept_mirror() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _program, kept) = mirrored();
    let windows = identities(&session);
    let generation = session.generation_process_id();
    extend(&mut session, &kept);

    let candidate = session.reload_canonical_generation("display recovery", "");

    assert_eq!(
        session.runtime.active_generation.candidate_id,
        candidate,
        "the reload was refused: {:?}",
        session.logged("desktop_reload_failed")
    );
    assert_ne!(session.generation_process_id(), generation);
    assert!(session.generation_runs_on_the_harness_clock());
    assert!(
        matches!(
            session.display_change(),
            DisplayChange::Finished {
                outcome: DisplayChangeOutcome::Reverted,
                ..
            }
        ),
        "the pending Extend was not reverted: {:?}",
        session.display_change()
    );
    let after = snapshot(&mut session);
    assert_eq!(
        after.client, kept.client,
        "clients are not told of the kept mirror"
    );
    assert_eq!(after.layout, kept.layout);
    assert_eq!(after.displays, kept.displays);
    assert_eq!(
        after.stored, kept.stored,
        "the reload stored the Extend nobody kept"
    );
    assert_eq!(identities(&session), windows);
    shell_answers(&mut session);
    assert_eq!(snapshot(&mut session).stored, kept.stored);
}

/// Killing the generation while Extend is pending makes the broker revert the transaction and
/// respawn the same generation as a new process without reloading, keeping the mirror, client
/// window, and shell.
#[test]
fn a_generation_killed_while_extend_is_pending_is_brought_back_over_the_kept_mirror() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _program, kept) = mirrored();
    let windows = identities(&session);
    let generation = session.generation_process_id();
    let active = session.runtime.active_generation.candidate_id.clone();
    extend(&mut session, &kept);

    session.expect_generation_failures();
    session.kill_generation();
    // The pending prompt's countdown is the next thing the generation is
    // asked about, which is what finds it gone.
    session.wait_for("the broker to bring the generation back", |session| {
        session.advance(Duration::from_millis(100));
        !session.logged("desktop_worker_recovered").is_empty()
    });
    assert_eq!(session.generation_failure(), None);
    let recovered = session.generation_process_id();
    assert_ne!(
        recovered, generation,
        "the killed generation is still the one running"
    );
    assert!(!process_exists(generation));
    assert!(
        session.generation_runs_on_the_harness_clock(),
        "the broker brought the generation back off the session's clock"
    );
    assert_eq!(
        session.runtime.active_generation.candidate_id, active,
        "recovery activated another generation"
    );
    assert!(
        session
            .logged("desktop_generation_activated")
            .iter()
            .all(|activation| activation["initial"] == true),
        "recovery replaced the generation by activating one"
    );
    assert!(matches!(
        session.display_change(),
        DisplayChange::Finished {
            outcome: DisplayChangeOutcome::Reverted,
            ..
        }
    ));
    let after = snapshot(&mut session);
    assert_eq!(after.client, kept.client);
    assert_eq!(after.layout, kept.layout);
    assert_eq!(after.displays, kept.displays);
    assert_eq!(
        after.stored, kept.stored,
        "the failure stored the Extend nobody kept"
    );
    assert_eq!(identities(&session), windows);
    shell_answers(&mut session);
    assert_eq!(session.generation_process_id(), recovered);
    assert_eq!(snapshot(&mut session).stored, kept.stored);
}

/// Injecting a modeset failure on the second display after the first applied (scoped to this broker
/// only) rolls both back to their prior state without persisting anything or losing the client
/// window or Settings.
#[test]
fn a_failed_second_modeset_rolls_every_display_back() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&displays())
            .fault("display-modeset-after-first")
            .capture_logs(),
    );
    let mut program = session.connect_as(ProbeIdentity::new("program", 1));
    program.create_window(&mut session, "Program", (500, 300), None);
    let windows = identities(&session);
    let before = snapshot(&mut session);

    apply_anywhere(
        &mut session,
        &[
            ("Resolution", false),
            ("Selected display", true),
            ("Resolution", false),
        ],
    );
    assert!(
        session
            .captured_logs()
            .contains("injected second-output modeset failure"),
        "the second display's modeset never failed"
    );
    assert!(
        !matches!(session.display_change(), DisplayChange::Pending { .. }),
        "a transaction whose modeset failed is pending"
    );
    let after = snapshot(&mut session);
    assert_eq!(
        after.client, before.client,
        "clients are told of other displays"
    );
    assert_eq!(after.layout, before.layout);
    assert_eq!(after.displays, before.displays);
    assert_eq!(after.stored, before.stored, "the failed change was stored");
    assert_eq!(identities(&session), windows);
    shell_answers(&mut session);
}

//! The desktop display confirmation, end to end on a headless session: the
//! real Settings panel and confirmation prompt of the real generation, the
//! broker's own display transaction and durable store, and the person's
//! pointer, keyboard and lock screen — with the fifteen-second lease crossed
//! by moving the clock rather than by waiting for it.
//!
//! This is the scenario the `display-confirmation` VM case used to run, and
//! it asserts everything that case asserted. A display here is virtual, so a
//! render-scale change is a layout change the broker makes and a mode change
//! is a mode it records; the KMS modeset under a real one belongs to the full
//! VM layer's display cases.

use super::client::ClientOutput;
use super::*;
use crate::widget_inspection::WidgetWorkState;
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;

const SETTINGS: &str = "Displays & Power";
const TRIAL: &str = "Display confirmation";

const LOCK_CURTAIN: [u8; 4] = [13, 13, 13, 255];

/// How long a control that has just appeared stays inactive.
pub(super) const CONTROL_GUARD: Duration = Duration::from_millis(500);
pub(super) const LEASE: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Snapshot {
    pub(super) session: String,
    pub(super) client: Vec<ClientOutput>,
    pub(super) layout: Vec<Rect>,
    pub(super) displays: Vec<DesktopDisplay>,
    pub(super) stored: Option<serde_json::Value>,
}

#[derive(Clone, Debug)]
pub(super) struct Trial {
    pub(super) identity: String,
    pub(super) work: String,
}

pub(super) fn snapshot(session: &mut HeadlessSession) -> Snapshot {
    Snapshot {
        session: session.session_id().to_owned(),
        client: session.client_outputs(),
        layout: session.layout(),
        // Physical operation targets expire across rollback; physical_displays tests those
        // identities directly.
        displays: session
            .displays()
            .into_iter()
            .map(|mut display| {
                display.physical = None;
                display
            })
            .collect(),
        stored: session.stored(),
    }
}

pub(super) fn inventory(session: &mut HeadlessSession) -> Inventory {
    let inventory = session.inventory();
    assert_eq!(inventory.inventory.session_id, session.session_id());
    inventory
}

pub(super) fn scopes(
    session: &mut HeadlessSession,
    inventory: &Inventory,
) -> Vec<WidgetInventoryNode> {
    let outputs = inventory.outputs().into_iter().cloned().collect::<Vec<_>>();
    let layout = session.layout();
    assert_eq!(outputs.len(), layout.len(), "one scope per display");
    let identities = outputs
        .iter()
        .map(|node| node.control_id.clone())
        .collect::<BTreeSet<_>>();
    assert_eq!(identities.len(), outputs.len(), "display identities repeat");
    for (node, rectangle) in outputs.iter().zip(&layout) {
        assert_eq!(
            node.region.spans.first().map(|span| span.rectangle),
            Some(SceneRect::from_logical(*rectangle)),
            "{:?} does not stand where its display does",
            node.control_id
        );
    }
    outputs
}

pub(super) fn modal(node: &WidgetInventoryNode) -> Option<(String, String)> {
    let (complete, modal, _) = Inventory::scope(node);
    assert!(complete, "{:?} is not a complete scope", node.control_id);
    modal.map(|modal| (modal.title, modal.identity))
}

pub(super) fn work(node: &WidgetInventoryNode) -> Option<(String, WidgetWorkState)> {
    Inventory::scope(node).2
}

pub(super) fn button(inventory: &Inventory, panel: usize, label: &str) -> WidgetInventoryNode {
    inventory
        .one(label, |node| {
            node.role == "button"
                && node.label == label
                && node.interaction.enabled
                && node.interaction.supports_press
                && inventory.descends_from(node, panel)
        })
        .1
        .clone()
}

pub(super) fn settings_panel(session: &mut HeadlessSession) -> (Inventory, usize, String) {
    let inventory = inventory(session);
    let scope = scopes(session, &inventory).remove(0);
    let (title, identity) = modal(&scope).expect("Settings stands over the display");
    assert_eq!(title, SETTINGS);
    let (index, _) = inventory.one("the Settings panel", |node| {
        node.role == "panel" && node.label == SETTINGS
    });
    assert_eq!(
        inventory.desktop()[index].control_id.as_deref(),
        Some(identity.as_str()),
        "the Settings panel is not the modal its display names"
    );
    (inventory, index, identity)
}

fn scale_text(inventory: &Inventory, panel: &str) -> String {
    let control = format!("{panel}:scale-value");
    let (_, node) = inventory.one("the render scale", |node| {
        node.control_id.as_deref() == Some(control.as_str())
    });
    node.label.clone()
}

fn apply(session: &mut HeadlessSession, before: &Snapshot, increase: bool) -> (Trial, Snapshot) {
    let opener = opener(session);
    session.click(centre(&opener));

    let (inventory, panel, identity) = settings_panel(session);
    let current = scale_text(&inventory, &identity);
    let percent = current
        .replace('.', "")
        .parse::<i32>()
        .expect("a render scale reads D.DD");
    let expected = if increase { percent + 1 } else { percent - 1 };
    assert!(expected >= 100, "the scale cannot step below 1.00");
    let expected = format!("{}.{:02}", expected / 100, expected % 100);
    let step = button(
        &inventory,
        panel,
        if increase {
            "Next: Render scale"
        } else {
            "Previous: Render scale"
        },
    );
    session.click(centre(&step));

    let (inventory, panel, stepped) = settings_panel(session);
    assert_eq!(stepped, identity, "stepping the scale replaced the panel");
    assert_eq!(scale_text(&inventory, &identity), expected);
    assert_eq!(snapshot(session), *before);

    let apply = button(&inventory, panel, "Apply");
    session.click(centre(&apply));
    let trial = trial(session);
    let tentative = snapshot(session);
    assert_ne!(
        tentative.client, before.client,
        "Apply did not change the output geometry clients are told"
    );
    assert_ne!(
        tentative.layout, before.layout,
        "Apply did not change the actual output geometry"
    );
    assert_eq!(
        tentative.stored, before.stored,
        "Apply persisted unconfirmed display settings"
    );
    (trial, tentative)
}

/// Returns the first display's Settings button once active; a bar whose buttons just moved stays
/// inactive for the settling period, so this waits it out.
pub(super) fn opener(session: &mut HeadlessSession) -> WidgetInventoryNode {
    for _ in 0..=BAR_SETTLE_STEPS {
        let inventory = inventory(session);
        let scope = scopes(session, &inventory).remove(0);
        assert_eq!(
            modal(&scope),
            None,
            "a modal already stands over the display"
        );
        let (output, _) =
            inventory.all(|node| node.role == "output" && node.control_id.is_some())[0];
        let (_, opener) = inventory.one("the display settings opener", |node| {
            node.role == "button"
                && (node.label == "Display settings"
                    || node.label.starts_with("Display settings: "))
                && inventory.descends_from(node, output)
        });
        if opener.interaction.enabled {
            return opener.clone();
        }
        session.advance(Duration::from_millis(100));
    }
    panic!("the display settings button never settled");
}

/// A bar settles in half a second; ten steps of a tenth are twice that.
const BAR_SETTLE_STEPS: usize = 10;

pub(super) fn trial(session: &mut HeadlessSession) -> Trial {
    let inventory = inventory(session);
    let scopes = scopes(session, &inventory);
    let mut prompts = BTreeSet::new();
    let mut works = BTreeSet::new();
    for scope in &scopes {
        let (title, identity) = modal(scope).expect("the prompt stands over every display");
        assert_eq!(title, TRIAL);
        prompts.insert(identity);
        let (work, state) = work(scope).expect("every display owns the transaction");
        assert_eq!(state, WidgetWorkState::Pending);
        works.insert(work);
    }
    assert_eq!(prompts.len(), 1, "displays describe different transactions");
    assert_eq!(works.len(), 1, "displays own different pending work");
    let trial = Trial {
        identity: prompts.pop_first().unwrap(),
        work: works.pop_first().unwrap(),
    };
    // Its controls appear inactive, and stay so for the whole guard even
    // though nothing else happens.
    let dialogs = trial_dialogs(&inventory, &trial);
    for dialog in &dialogs {
        for label in ["Keep", "Revert"] {
            let (_, control) = inventory.one(label, |node| {
                node.role == "button"
                    && node.label == label
                    && inventory.descends_from(node, *dialog)
            });
            assert!(
                !control.interaction.enabled,
                "{label} was live the moment it appeared"
            );
        }
    }
    session.advance(CONTROL_GUARD - Duration::from_millis(1));
    let inventory = self::inventory(session);
    let dialogs = trial_dialogs(&inventory, &trial);
    let (_, keep) = inventory.one("Keep", |node| {
        node.role == "button" && node.label == "Keep" && inventory.descends_from(node, dialogs[0])
    });
    assert!(
        !keep.interaction.enabled,
        "Keep came alive before its guard ran out"
    );
    session.advance(Duration::from_millis(1));
    let inventory = self::inventory(session);
    for dialog in trial_dialogs(&inventory, &trial) {
        button(&inventory, dialog, "Keep");
        button(&inventory, dialog, "Revert");
    }
    trial
}

pub(super) fn trial_dialogs(inventory: &Inventory, trial: &Trial) -> Vec<usize> {
    let dialogs = inventory.all(|node| {
        node.role == "dialog"
            && node.label == TRIAL
            && node
                .control_id
                .as_deref()
                .is_some_and(|control| control.starts_with(&format!("{}:output:", trial.identity)))
    });
    assert_eq!(
        dialogs.len(),
        inventory.outputs().len(),
        "the prompt is not on every display"
    );
    dialogs.into_iter().map(|(index, _)| index).collect()
}

pub(super) fn finished(session: &mut HeadlessSession, trial: &Trial, outcome: WidgetWorkState) {
    let inventory = inventory(session);
    for scope in scopes(session, &inventory) {
        assert_eq!(work(&scope), Some((trial.work.clone(), outcome)));
    }
}

pub(super) fn no_modal(session: &mut HeadlessSession) {
    let inventory = inventory(session);
    for scope in scopes(session, &inventory) {
        assert_eq!(modal(&scope), None, "a modal still stands over a display");
    }
}

pub(super) fn keep(session: &mut HeadlessSession, trial: &Trial, keyboard: bool) {
    let inventory = inventory(session);
    let dialog = trial_dialogs(&inventory, trial)[0];
    let keep = button(&inventory, dialog, "Keep");
    if keyboard {
        // The prompt starts on Revert, so keeping takes a deliberate choice.
        let revert = button(&inventory, dialog, "Revert");
        assert_eq!(revert.interaction.focused, Some(true));
        assert_eq!(keep.interaction.focused, Some(false));
        session.tap(keys::TAB);
        let inventory = self::inventory(session);
        let dialog = trial_dialogs(&inventory, trial)[0];
        assert_eq!(
            button(&inventory, dialog, "Keep").interaction.focused,
            Some(true)
        );
        session.tap(keys::ENTER);
    } else {
        session.click(centre(&keep));
    }
    // Keep is reported once its settings are on the disk, which the store
    // writes off the loop.
    session.wait_for("the kept settings' save to be reported", |session| {
        matches!(session.display_change(), DisplayChange::Finished { .. })
    });
    finished(session, trial, WidgetWorkState::Succeeded);
    no_modal(session);
}

fn kept(session: &mut HeadlessSession, before: &Snapshot, tentative: &Snapshot) -> Snapshot {
    let current = snapshot(session);
    assert_eq!(current.client, tentative.client);
    assert_eq!(current.layout, tentative.layout);
    let stored = current.stored.as_ref().expect("Keep stored the settings");
    assert_ne!(current.stored, before.stored, "Keep stored nothing new");
    assert!(
        stored["displays"]
            .as_array()
            .is_some_and(|displays| !displays.is_empty()),
        "the store holds no display: {stored}"
    );
    current
}

pub(super) fn close(session: &mut HeadlessSession, trial: &Trial, keyboard: bool) {
    let inventory = inventory(session);
    let scope = scopes(session, &inventory).remove(0);
    let (title, notice) = modal(&scope).expect("the outcome is shown");
    assert_eq!(title, TRIAL);
    assert_ne!(
        notice, trial.identity,
        "the notice reused the prompt's identity, so its Close could be the prompt's Revert"
    );
    let notice = Trial {
        identity: notice,
        work: trial.work.clone(),
    };
    let dialog = trial_dialogs(&inventory, &notice)[0];
    assert!(inventory
        .all(|node| node.label == "Keep" && inventory.descends_from(node, dialog))
        .is_empty());
    let close = inventory
        .one("Close", |node| {
            node.role == "button" && node.label == "Close" && inventory.descends_from(node, dialog)
        })
        .1
        .clone();
    if !close.interaction.enabled {
        session.advance(CONTROL_GUARD);
    }
    let inventory = self::inventory(session);
    let dialog = trial_dialogs(&inventory, &notice)[0];
    let close = button(&inventory, dialog, "Close");
    if keyboard {
        assert_eq!(close.interaction.focused, Some(true));
        session.tap(keys::ENTER);
    } else {
        session.click(centre(&close));
    }
    no_modal(session);
}

#[test]
fn display_confirmation_keeps_reverts_expires_and_survives_a_lock() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1024, 768),
    ]);
    let initial = snapshot(&mut session);
    assert_eq!(
        initial.stored, None,
        "a new session starts with nothing stored"
    );

    let (trial, tentative) = apply(&mut session, &initial, true);
    keep(&mut session, &trial, false);
    let accepted = kept(&mut session, &initial, &tentative);

    let (trial, _) = apply(&mut session, &accepted, true);
    session.tap(keys::ESCAPE);
    finished(&mut session, &trial, WidgetWorkState::Failed);
    assert_eq!(snapshot(&mut session), accepted);
    close(&mut session, &trial, false);
    assert_eq!(snapshot(&mut session), accepted);

    let (trial, _) = apply(&mut session, &accepted, true);
    session.advance_in_steps(
        Duration::from_secs(10) - CONTROL_GUARD,
        Duration::from_secs(1),
    );
    assert_eq!(
        session.display_change(),
        DisplayChange::Pending {
            id: 3,
            remaining_millis: 5_000,
        }
    );
    session.advance_in_steps(
        LEASE - Duration::from_secs(10) - Duration::from_millis(1),
        Duration::from_secs(1),
    );
    finished_after_pending(&mut session, &trial);
    session.advance(Duration::from_millis(1));
    finished(&mut session, &trial, WidgetWorkState::Failed);
    assert_eq!(snapshot(&mut session), accepted);
    // The same key that keeps a pending change only dismisses an expired one.
    close(&mut session, &trial, true);
    assert_eq!(snapshot(&mut session), accepted);

    // Locking during a pending change restores it while the screen is locked,
    // and unlocking finds it reverted rather than awaiting an answer.
    let (trial, _) = apply(&mut session, &accepted, true);
    session.chord(&[keys::LEFT_META], keys::L);
    assert!(session.locked(), "Super+L did not lock the desktop");
    // The curtain covers every display whole, on the plane no client can
    // stand above.
    for display in session.layout() {
        assert!(
            session.runtime.wayland.desktop_scene.iter().any(|element| {
                element.rgba == LOCK_CURTAIN
                    && element.rectangle == SceneRect::from_logical(display)
            }),
            "no curtain covers the display at {display:?}"
        );
    }
    assert_eq!(snapshot(&mut session), accepted);
    let locked = inventory(&mut session);
    for scope in locked.outputs() {
        let (complete, _, _) = Inventory::scope(scope);
        assert!(
            !complete,
            "a locked display published what stands behind the lock"
        );
    }
    session.unlock();
    finished(&mut session, &trial, WidgetWorkState::Failed);
    assert_eq!(snapshot(&mut session), accepted);
    close(&mut session, &trial, false);

    let (trial, reset) = apply(&mut session, &accepted, false);
    assert_eq!(
        (&reset.client, &reset.layout),
        (&initial.client, &initial.layout),
        "the reset scale did not restore the original geometry"
    );
    keep(&mut session, &trial, true);
    kept(&mut session, &accepted, &reset);
}

/// Checks 1ms-before-expiry lease behavior and non-blocking Keep persistence: writing/flushing the
/// store on the Keep loop would stall under disk starvation until the service watchdog kills the
/// broker and all clients.
#[test]
fn a_kept_change_is_reported_once_saved_without_holding_the_desktop_on_the_disk() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1024, 768),
    ]);
    let mut program = session.connect_as(super::probe::ProbeIdentity::new("program", 1));
    program.create_window(&mut session, "Working document", (500, 300), None);
    let focused = session.runtime.wayland.focused_window;
    assert!(focused.is_some());
    let initial = snapshot(&mut session);
    let (release, held) = std::sync::mpsc::channel();
    let writes = session.hold_store_writes(held);
    let (trial, tentative) = apply(&mut session, &initial, true);

    let prompt_inventory = inventory(&mut session);
    let dialog = trial_dialogs(&prompt_inventory, &trial)[0];
    session.click(centre(&button(&prompt_inventory, dialog, "Keep")));
    assert!(
        !writes.outlasted.load(std::sync::atomic::Ordering::Acquire),
        "the loop that pressed Keep waited for the disk"
    );
    assert_eq!(session.layout(), tentative.layout);
    assert_eq!(
        session.stored(),
        initial.stored,
        "the held write reached the disk"
    );
    assert!(
        matches!(session.display_change(), DisplayChange::Saving { .. }),
        "Keep must distinguish accepted-live from saved: {:?}",
        session.display_change()
    );
    no_modal(&mut session);
    assert_eq!(session.runtime.wayland.focused_window, focused);
    let inventory = inventory(&mut session);
    for scope in scopes(&mut session, &inventory) {
        assert_eq!(
            work(&scope),
            Some((trial.work.clone(), WidgetWorkState::Pending))
        );
    }
    session.roundtrip(&mut program);
    let before_keys = program.keys().len();
    session.tap(keys::V);
    session.roundtrip(&mut program);
    assert!(program.keys()[before_keys..].contains(&(keys::V, true)));
    let previous_press = program.last_press();
    let content = session.client_rectangle(focused.unwrap());
    session.click(crate::model::Point {
        x: f64::from(content.x + content.width / 2),
        y: f64::from(content.y + content.height / 2),
    });
    let before_scroll = program.scrolled();
    let (time, _) = session.input_time();
    session.inject(InputMessage::PointerAxis {
        frame: AxisFrame::new(time)
            .source(AxisSource::Wheel)
            .value(Axis::Vertical, 15.0),
    });
    session.roundtrip(&mut program);
    assert_ne!(
        program.last_press(),
        previous_press,
        "saving swallowed the application click"
    );
    assert_eq!(program.scrolled().1, before_scroll.1 + 15.0);
    // A later Apply cannot supersede the transaction whose exact durable
    // receipt is still outstanding, even though ordinary input is free.
    let persistent = session.runtime.wayland.desktop_persistent_state.clone();
    session.runtime.begin_display_trial(&[], 15, persistent);
    assert!(matches!(
        session.display_change(),
        DisplayChange::Saving { .. }
    ));

    release.send(()).expect("the held write is still waiting");
    session.wait_for("the kept settings' save to be reported", |session| {
        matches!(session.display_change(), DisplayChange::Finished { .. })
    });
    finished(&mut session, &trial, WidgetWorkState::Succeeded);
    no_modal(&mut session);
    kept(&mut session, &initial, &tentative);
    assert!(!writes.outlasted.load(std::sync::atomic::Ordering::Acquire));
}

fn finished_after_pending(session: &mut HeadlessSession, trial: &Trial) {
    let inventory = inventory(session);
    for scope in scopes(session, &inventory) {
        assert_eq!(
            work(&scope),
            Some((trial.work.clone(), WidgetWorkState::Pending))
        );
    }
    assert!(matches!(
        session.display_change(),
        DisplayChange::Pending {
            remaining_millis: 1,
            ..
        }
    ));
}

#[test]
fn an_unreadable_store_reports_display_keep_failure_and_keeps_the_live_layout() {
    seeddesk_test_seal::seal_test!();
    let original = br#"{"schema":999,"displays":[],"generation":null}"#.to_vec();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[
            VirtualDisplay::new("Virtual-1", 1280, 800),
            VirtualDisplay::new("Virtual-2", 1024, 768),
        ])
        .store(original.clone()),
    );
    let initial = snapshot(&mut session);
    let (trial, tentative) = apply(&mut session, &initial, true);
    let inventory = inventory(&mut session);
    let dialog = trial_dialogs(&inventory, &trial)[0];
    session.click(centre(&button(&inventory, dialog, "Keep")));
    session.wait_for("the unreadable store's failed Keep", |session| {
        matches!(
            session.display_change(),
            DisplayChange::Finished {
                outcome: DisplayChangeOutcome::SaveFailed,
                ..
            }
        )
    });
    assert_eq!(session.layout(), tentative.layout);
    assert_eq!(session.client_outputs(), tentative.client);
    assert_eq!(
        fs::read(&session.runtime.desktop_store.path).unwrap(),
        original
    );
    assert!(session
        .runtime
        .running
        .load(std::sync::atomic::Ordering::SeqCst));
}

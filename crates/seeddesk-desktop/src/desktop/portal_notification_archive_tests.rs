//! Presentation tests start after parent admission; none of these fixtures
//! authenticates an application or grants retained activation authority.
use super::super::{
    portal_test_support::{published_notification, service_origin},
    tests::{catalog_app, desk_state, hold_catalog},
};
use super::*;

const SOURCE: &str = "desktop:Exact.App";
const INST: &str = "0123456789abcdef0123456789abcdef";

fn note(id: u32) -> notifications::PublishedNotification {
    let actions = (0..4)
        .map(|i| notifications::NotificationAction {
            key: format!("button-{i}"),
            label: format!("Button {i}"),
        })
        .collect();
    published_notification(INST, id, &format!("Private summary {id}"), 1, actions)
}
fn try_p(
    g: &mut GenerationState,
    p: &PersistentState,
    n: notifications::PublishedNotification,
    rev: u64,
    src: &str,
) -> Result<PortalPresentationOutcome> {
    accept_portal_notification(g, p, n, rev, src.into(), 0, false)
}
fn accept_p(
    g: &mut GenerationState,
    p: &PersistentState,
    id: u32,
    rev: u64,
) -> PortalPresentationOutcome {
    let out = try_p(g, p, note(id), rev, SOURCE).unwrap();
    prune_notification_provenance(g);
    out
}
fn accept_legacy(
    g: &mut GenerationState,
    p: &PersistentState,
    id: u32,
) -> Vec<notifications::NotificationKey> {
    let ev = notifications::NotificationEvent::Notify {
        notification: note(id),
        fresh: true,
    };
    let retired = accept_application_notification(g, p, ev, Some(SOURCE.into()), 0, false);
    prune_notification_provenance(g);
    retired
}
fn accept_owned(
    g: &mut GenerationState,
    id: u32,
    origin: NotificationOrigin,
) -> Vec<notifications::NotificationKey> {
    let mut n = note(id);
    n.actions.clear();
    g.notifications
        .accept_owned((n, origin), 0, None, false, false, false)
}

#[test]
fn portal_archive_presentation_validation_and_revision_fencing() {
    for (mode, dnd, sup, center, exp_ret, exp_pop, exp_unread) in [
        (NotificationMode::Alert, false, false, false, true, 1, 1),
        (NotificationMode::Alert, true, false, false, true, 0, 1),
        (NotificationMode::Alert, false, true, false, true, 0, 1),
        (NotificationMode::Alert, false, false, true, true, 0, 0),
        (
            NotificationMode::HistoryOnly,
            false,
            false,
            false,
            true,
            0,
            1,
        ),
        (NotificationMode::Off, false, false, false, false, 0, 0),
    ] {
        let mut g = GenerationState {
            notification_center: center.then(NotificationCenter::default),
            ..Default::default()
        };
        let mut p = PersistentState {
            do_not_disturb: dnd,
            ..Default::default()
        };
        if mode != NotificationMode::Alert {
            p.notification_preferences.insert(SOURCE.into(), mode);
        }
        let out =
            accept_portal_notification(&mut g, &p, note(1), 1, SOURCE.into(), 3, sup).unwrap();
        prune_notification_provenance(&mut g);
        assert_eq!(
            (
                out.retained,
                g.notifications.popups.len(),
                g.notifications.unread()
            ),
            (exp_ret, exp_pop, exp_unread)
        );
        validate_notification_policy(&g).unwrap();
    }

    // Input validation fails before CoW mutation; 256-byte UTF-8 boundary succeeds.
    let (mut g, normal) = (GenerationState::default(), PersistentState::default());
    accept_p(&mut g, &normal, 1, 1);
    let before = g.clone();
    let long_src = format!("desktop:{}", "a".repeat(249));
    for bad in ["", "catalog:", "app:spoof", "desktop:bad\nentry", &long_src] {
        assert!(try_p(&mut g, &normal, note(2), 2, bad).is_err());
    }
    let mut five = note(2);
    five.actions.push(notifications::NotificationAction {
        key: "fifth".into(),
        label: "Fifth".into(),
    });
    let mut bad_inst = note(2);
    bad_inst.key.instance = "0".repeat(32);
    for (n, rev) in [(note(0), 2), (note(2), 0), (bad_inst, 2), (five, 2)] {
        assert!(try_p(&mut g, &normal, n, rev, SOURCE).is_err());
    }
    assert!(std::ptr::eq(&*g.notifications, &*before.notifications));
    let bounded = format!("desktop:{}", "é".repeat(124));
    assert!(
        bounded.len() == 256
            && try_p(&mut g, &normal, note(u32::MAX), u64::MAX, &bounded)
                .unwrap()
                .retained
    );

    // Revision fencing on replace, withdraw, and Mode::Off replacement.
    let mut g = GenerationState::default();
    accept_p(&mut g, &normal, 1, 4);
    assert!(accept_p(&mut g, &normal, 1, 5).retained);
    let snap = g.notifications.clone();
    for rev in [0, 4, 5] {
        assert!(try_p(&mut g, &normal, note(1), rev, SOURCE).is_err());
    }
    for rev in [0, 4, 6] {
        withdraw_portal_notification(&mut g, &note(1).key, rev);
    }
    assert!(std::ptr::eq(&*snap, &*g.notifications));
    withdraw_portal_notification(&mut g, &note(1).key, 5);
    assert!(!g.notifications.items[0].active && g.notifications.items[0].unread);
    assert!(accept_p(&mut g, &normal, 1, 6).retained);
    withdraw_portal_notification(&mut g, &note(1).key, 5);
    assert!(g.notifications.items[0].active);
    let mut off = normal;
    off.notification_preferences
        .insert(SOURCE.into(), NotificationMode::Off);
    assert!(
        !accept_p(&mut g, &off, 1, 7).retained
            && !g.notifications.items[0].active
            && g.notifications.popups.is_empty()
    );
}

#[test]
fn portal_archive_origin_isolation_strict_serde_and_payload_helper() {
    let normal = PersistentState::default();
    let mut g = GenerationState::default();
    accept_owned(
        &mut g,
        1,
        NotificationOrigin::ShellMessage {
            creation: INST.into(),
        },
    );
    let snap = g.notifications.clone();
    assert!(try_p(&mut g, &normal, note(1), 1, SOURCE).is_err());
    withdraw_portal_notification(&mut g, &note(1).key, 1);
    assert!(std::ptr::eq(&*snap, &*g.notifications));

    let mut g = GenerationState::default();
    accept_p(&mut g, &normal, 1, 1);
    let before = g.notifications.items.clone();
    assert!(accept_legacy(&mut g, &normal, 1).is_empty());
    let ev = notifications::NotificationEvent::Closed {
        key: note(1).key,
        reason: 3,
    };
    assert!(accept_application_notification(&mut g, &normal, ev, None, 0, false).is_empty());
    assert_eq!(g.notifications.items, before);

    let mut dup = g.clone();
    let first = dup.notification_policy.provenance[0].clone();
    dup.notification_policy.provenance.push(first);
    assert!(validate_notification_policy(&dup).is_err());

    // Payload helper requires authenticated installed desktop_application context.
    let helper = DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID;
    let _cat = hold_catalog(vec![catalog_app(helper, 800, 600)]);
    let inst = DesktopApplicationInstance::Launch { serial: 1 };
    let mut origin = service_origin((41, 100), None, Some("untrusted"), BTreeMap::new());
    let mut state = desk_state();
    assert!(authenticated_notification_source(helper, inst, &origin).is_none());
    assert!(!preference_sources(&state).contains(&format!("catalog:{helper}")));
    origin
        .service_context
        .insert("desktop_application".into(), "Exact.App".into());
    assert_eq!(
        authenticated_notification_source(helper, inst, &origin).as_deref(),
        Some(SOURCE)
    );
    let raw = br#"{"service":"notification_source","version":1}"#;
    let DesktopAction::AnswerDesktopServiceRequest { body, .. } =
        handle_notification_source_service(
            &mut state,
            1,
            DesktopServiceRequestSource::ActiveDesktop,
            helper,
            inst,
            &origin,
            raw,
            false,
        )
    else {
        panic!()
    };
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["source"],
        SOURCE
    );
}

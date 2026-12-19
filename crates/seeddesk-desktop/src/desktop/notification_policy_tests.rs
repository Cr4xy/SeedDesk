use super::super::{
    portal_test_support::{flat_actions, published_notification, service_origin},
    tests::{catalog_app, desk_state, hold_catalog},
};
use super::*;
use DesktopAction as Act;
use NotificationFailure as Fail;
use NotificationMode as Mode;

const INST: &str = "0123456789abcdef0123456789abcdef";

fn origin() -> DesktopServiceOrigin {
    service_origin((41, 100), Some((42, 101)), Some("spoofed"), BTreeMap::new())
}
fn note(id: u32) -> notifications::PublishedNotification {
    let act = notifications::NotificationAction {
        key: "default".into(),
        label: "Open".into(),
    };
    let mut n = published_notification(INST, id, "Private notification summary", 2, vec![act]);
    (n.app_name, n.desktop_entry) = ("Claimed Alpha".into(), Some("alpha".into()));
    n
}
fn notify(
    g: &mut GenerationState,
    p: &PersistentState,
    id: u32,
    src: Option<&str>,
    fresh: bool,
) -> Vec<notifications::NotificationKey> {
    let ev = notifications::NotificationEvent::Notify {
        notification: note(id),
        fresh,
    };
    let ret = accept_application_notification(g, p, ev, src.map(str::to_owned), 0, false);
    prune_notification_provenance(g);
    ret
}
fn body(action: &Act) -> serde_json::Value {
    flat_actions(action.clone())
        .into_iter()
        .rev()
        .find_map(|a| match a {
            Act::AnswerDesktopServiceRequest { body, .. } => {
                Some(serde_json::from_slice(&body).unwrap())
            }
            _ => None,
        })
        .expect("reply")
}
fn pref_op(s: &mut DesktopState, op: &str, extra: &[(&str, serde_json::Value)]) -> Act {
    let mut map = serde_json::Map::from_iter([
        ("service".into(), "notification_preferences".into()),
        ("version".into(), 1.into()),
        ("operation".into(), op.into()),
        ("offset".into(), 0.into()),
    ]);
    for (k, v) in extra {
        map.insert((*k).into(), v.clone());
    }
    let raw = serde_json::to_vec(&serde_json::Value::Object(map)).unwrap();
    handle_notification_preferences_service(s, 1, &raw, false)
}
fn set_mode(s: &mut DesktopState, src: &str, mode: &str) -> Act {
    pref_op(s, "set", &[("source", src.into()), ("mode", mode.into())])
}
fn query(s: &mut DesktopState, off: usize) -> serde_json::Value {
    body(&pref_op(s, "query", &[("offset", off.into())]))
}
fn save_id(s: &DesktopState) -> PersistentWriteId {
    generation_state(s)
        .notification_policy
        .latest
        .as_ref()
        .unwrap()
        .request
}
fn record_src(s: &mut DesktopState, src: &str, id: u32) {
    let p = persistent_state(s);
    update_generation_state(s, |g| {
        notify(g, &p, id, Some(src), true);
    });
}
fn src_reply(s: &mut DesktopState, app: &str, serial: u64) -> serde_json::Value {
    let inst = DesktopApplicationInstance::Launch { serial };
    let raw = br#"{"service":"notification_source","version":1}"#;
    let src = DesktopServiceRequestSource::ActiveDesktop;
    body(&handle_notification_source_service(
        s,
        1,
        src,
        app,
        inst,
        &origin(),
        raw,
        false,
    ))
}
fn accept_shell(g: &mut GenerationState, id: u32, inst: &str) -> notifications::NotificationKey {
    let mut n = note(id);
    n.key.instance = inst.into();
    n.actions.clear();
    let origin = NotificationOrigin::ShellMessage {
        creation: n.key.instance.clone(),
    };
    let key = n.key.clone();
    g.notifications
        .accept_owned((n, origin), 0, None, false, false, false);
    key
}
fn event(state: DesktopState, event: DesktopEvent) -> (DesktopState, Act) {
    let DesktopResponse::Updated { state, action, .. } = handle_request(
        BrokerRequest::Event { state, event },
        &DesktopPolicy::default(),
    ) else {
        panic!()
    };
    (state, action)
}

#[test]
fn notification_policy_modes_and_trusted_origins() {
    let mut g = GenerationState::default();
    let mut p = PersistentState::default();
    notify(&mut g, &p, 3, Some("catalog:beta"), true);
    notify(&mut g, &p, 7, Some("catalog:alpha"), true);
    p.notification_preferences
        .insert("catalog:beta".into(), Mode::Off);
    assert_eq!(apply_notification_choices(&mut g, &p), vec![note(3).key]);
    assert_eq!(
        notify(&mut g, &p, 6, Some("catalog:beta"), true),
        vec![note(6).key]
    );
    let pk = notifications::NotificationKey {
        instance: "4".repeat(32),
        id: 8,
    };
    let mut pn = note(8);
    pn.key = pk.clone();
    accept_portal_notification(
        &mut g,
        &PersistentState::default(),
        pn,
        1,
        "catalog:beta".into(),
        0,
        false,
    )
    .unwrap();
    assert!(apply_notification_choices(&mut g, &p).is_empty());
    withdraw_portal_notification(&mut g, &pk, 1);
    p.notification_preferences.clear();
    assert!(apply_notification_choices(&mut g, &p).is_empty());
    notify(&mut g, &p, 3, Some("catalog:beta"), false);
    assert!(!g.notifications.popups.contains(&note(3).key));
    notify(&mut g, &p, 5, Some("catalog:beta"), true);
    p.notification_preferences
        .insert("catalog:beta".into(), Mode::HistoryOnly);
    notify(&mut g, &p, 5, Some("catalog:beta"), true);
    assert!(!g.notifications.popups.contains(&note(5).key));
    p.notification_preferences
        .insert("catalog:beta".into(), Mode::Off);
    assert_eq!(
        notify(&mut g, &p, 5, Some("catalog:beta"), true),
        vec![note(5).key]
    );
    assert!(!g
        .notifications
        .items
        .iter()
        .any(|r| r.notification.key == note(5).key && r.active));

    // DND clears current popups while future trusted ShellMessage ignores app modes and blocks spoofing.
    let mut s = desk_state();
    record_src(&mut s, "catalog:alpha", 1);
    update_generation_state(&mut s, |g| {
        accept_shell(g, 1, "11111111111111111111111111111111");
    });
    set_notification_do_not_disturb(&mut s, true);
    assert!(generation_state(&s).notifications.popups.is_empty());
    let mut k2 = None;
    update_generation_state(&mut s, |g| {
        k2 = Some(accept_shell(g, 1, "22222222222222222222222222222222"));
    });
    settle_notification_policy(&mut s);
    let k2 = k2.unwrap();
    assert_eq!(generation_state(&s).notifications.popups, vec![k2.clone()]);

    let mut g = GenerationState::default();
    let k3 = accept_shell(&mut g, 1, "22222222222222222222222222222222");
    let mut p = PersistentState::default();
    p.notification_preferences
        .insert("catalog:alpha".into(), Mode::Off);
    let mut spoof = note(1);
    spoof.key = k3.clone();
    let ev = notifications::NotificationEvent::Notify {
        notification: spoof,
        fresh: true,
    };
    assert!(
        accept_application_notification(&mut g, &p, ev, Some("catalog:alpha".into()), 0, false)
            .is_empty()
            && apply_notification_choices(&mut g, &p).is_empty()
            && g.notifications.popups == vec![k3]
    );
}

#[test]
fn notification_policy_sources_and_provenance() {
    let _cat = hold_catalog(vec![
        catalog_app("alpha", 800, 600),
        catalog_app(SEEDTERM_APPLICATION_ID, 800, 600),
    ]);
    let launch = DesktopApplicationInstance::Launch { serial: 1 };
    let mut o = origin();
    assert_eq!(
        authenticated_notification_source("alpha", launch, &o).as_deref(),
        Some("catalog:alpha")
    );
    assert!(authenticated_notification_source(SEEDTERM_APPLICATION_ID, launch, &o).is_none());
    o.service_context
        .insert("desktop_application".into(), "Exact.App".into());
    assert_eq!(
        authenticated_notification_source(SEEDTERM_APPLICATION_ID, launch, &o).as_deref(),
        Some("desktop:Exact.App")
    );
    let bad_proc = DesktopApplicationInstance::Process {
        pid: 42,
        start_ticks: 101,
    };
    for (app, inst) in [
        ("Unknown application", launch),
        ("missing", launch),
        ("alpha", bad_proc),
        ("alpha", DesktopApplicationInstance::Launch { serial: 0 }),
    ] {
        assert!(authenticated_notification_source(app, inst, &o).is_none());
    }
    o.service_context
        .insert("desktop_application".into(), "bad\nentry".into());
    assert!(authenticated_notification_source(SEEDTERM_APPLICATION_ID, launch, &o).is_none());

    let mut s = desk_state();
    let ok = br#"{"service":"notification_source","version":1}"#.as_slice();
    let v2 = br#"{"service":"notification_source","version":2}"#.as_slice();
    for (src, desc, raw) in [
        (DesktopServiceRequestSource::Application, false, ok),
        (DesktopServiceRequestSource::ActiveDesktop, true, ok),
        (DesktopServiceRequestSource::ActiveDesktop, false, v2),
    ] {
        assert!(body(&handle_notification_source_service(
            &mut s,
            1,
            src,
            "alpha",
            launch,
            &origin(),
            raw,
            desc
        ))
        .get("source")
        .is_none());
    }
    for serial in 1..=130 {
        assert_eq!(
            src_reply(&mut s, "alpha", serial)["source"],
            "catalog:alpha"
        );
    }
    assert_eq!(
        generation_state(&s).notification_policy.live.len(),
        MAX_LIVE_SOURCES
    );
    notification_application_exited(&mut s, DesktopApplicationInstance::Launch { serial: 130 });
    assert_eq!(
        generation_state(&s).notification_policy.live.len(),
        MAX_LIVE_SOURCES - 1
    );

    let (mut saved, mut obs) = (desk_state(), desk_state());
    set_mode(&mut saved, "catalog:alpha", "off");
    let _ = src_reply(&mut obs, "alpha", 1);
    let _empty = hold_catalog(Vec::new());
    assert_eq!(
        (
            src_reply(&mut saved, "alpha", 1)["source"].as_str(),
            src_reply(&mut obs, "alpha", 1)["source"].as_str()
        ),
        (Some("catalog:alpha"), Some("catalog:alpha"))
    );
    assert!(src_reply(&mut obs, "alpha", 2)["source"].is_null());
    assert!(src_reply(&mut obs, "alpha", 0)["source"].is_null());
    assert!(body(&handle_notification_preferences_service(
        &mut obs, 1, b"{", false
    ))["error"]
        .is_string());

    // Provenance and live-source validation reject invalid/duplicate entries and oversize popups.
    let mut g = GenerationState::default();
    notify(
        &mut g,
        &PersistentState::default(),
        1,
        Some("catalog:alpha"),
        true,
    );
    g.notification_policy.live.push(LiveNotificationSource {
        instance: DesktopApplicationInstance::Process {
            pid: 5,
            start_ticks: 9,
        },
        source: "catalog:alpha".into(),
    });
    validate_notification_policy(&g).unwrap();
    let mut bad_live = g.clone();
    bad_live
        .notification_policy
        .live
        .push(LiveNotificationSource {
            instance: DesktopApplicationInstance::Launch { serial: 0 },
            source: "catalog:alpha".into(),
        });
    assert!(validate_notification_policy(&bad_live).is_err());
    let mut bad = g.clone();
    bad.notification_policy.provenance[0].key.id = 999;
    assert!(validate_notification_policy(&bad).is_err());
    let mut bad_pop = g.clone();
    bad_pop.notifications.popups = (0..10).map(|id| note(id).key).collect();
    assert!(!bad_pop.notifications.valid());
    g.notifications.items.clear();
    g.notifications.popups.clear();
    prune_notification_provenance(&mut g);
    assert!(g.notification_policy.provenance.is_empty());
}

#[test]
fn notification_policy_settings_profiles_and_icons() {
    let base = serde_json::to_value(PersistentState::default()).unwrap();
    let mut bad_s = desk_state();
    bad_s.persistent_state = base.clone().into();
    bad_s
        .persistent_state
        .edit_json(|w| w["notification_preferences"] = serde_json::json!({"app:alpha": "off"}));
    assert!(validate_private_state(&bad_s).is_err());
    let refused: PrivateState<PersistentState> =
        serde_json::from_value(bad_s.persistent_state.encode()).unwrap();
    assert!(refused.encode().is_object());

    let mut apps: Vec<_> = (0..15)
        .map(|i| catalog_app(&format!("app-{i:02}"), 800, 600))
        .collect();
    apps[0].icon_png =
        seeddesk_core::png::encode_rgba(16, 16, &[120, 80, 40, 255].repeat(256)).unwrap();
    let _cat = hold_catalog(apps.clone());
    let mut s = desk_state();
    update_persistent_state(&mut s, |p| {
        p.notification_preferences
            .insert("catalog:missing".into(), Mode::Off);
    });
    record_src(&mut s, "desktop:Exact.App", 1);
    let p = persistent_state(&s);
    update_generation_state(&mut s, |g| {
        notify(g, &p, 2, None, true);
    });
    let (first, second) = (query(&mut s, 0), query(&mut s, 12));
    assert_eq!(
        (
            first["rows"].as_array().unwrap().len(),
            first["next"].as_u64(),
            first["unclassified"].as_u64()
        ),
        (12, Some(12), Some(1))
    );
    let icon = native_notification_icon(&apps[0]).unwrap();
    let text = serde_json::to_string(&first).unwrap() + &serde_json::to_string(&second).unwrap();
    assert!(
        icon.starts_with("rgba16:785028ff")
            && first["rows"][0]["icon"] == icon
            && second["next"].is_null()
    );
    assert!(!text.contains("Private notification") && !text.contains("Claimed Alpha"));
    assert!(
        body(&set_mode(&mut s, "catalog:missing", "alert"))["error"].is_null()
            && !persistent_state(&s)
                .notification_preferences
                .contains_key("catalog:missing")
    );

    let raw = serde_json::to_vec(&serde_json::json!({"service":"notification_preferences","version":1,"operation":"set","offset":0,"source":"catalog:app-00","mode":"off"})).unwrap();
    let inst = DesktopApplicationInstance::Launch { serial: 1 };
    let denied = handle_desktop_service_request(
        &mut s,
        1,
        DesktopServiceRequestSource::Application,
        "app-00".into(),
        inst,
        origin(),
        raw,
        false,
    );
    assert!(
        body(&denied)["error"].is_string()
            && body(&pref_op(&mut s, "query", &[("version", 2.into())]))["error"].is_string()
    );
    update_generation_state(&mut s, |g| g.lock = Some(Lock::default()));
    assert!(
        query(&mut s, 0)["rows"].as_array().unwrap().is_empty()
            && body(&set_mode(&mut s, "catalog:app-00", "off"))["error"].is_string()
    );
    update_generation_state(&mut s, |g| g.lock = None);

    let (mut cap_s, mut big) = (desk_state(), PersistentState::default());
    big.carried
        .insert("future".into(), serde_json::json!("f".repeat(63000)));
    let sz = serde_json::to_vec(&big).unwrap().len();
    big.carried.insert(
        "future".into(),
        serde_json::json!("f".repeat(63000 + 65530 - sz)),
    );
    cap_s.persistent_state = PrivateState::received(serde_json::to_value(&big).unwrap());
    assert!(body(&set_mode(&mut cap_s, "catalog:app-00", "off"))["error"].is_string());

    let rows = (0..12)
        .map(|i| PreferencesRow {
            source: format!("catalog:app-{i}"),
            label: "\"".repeat(1024),
            icon: Some(format!("rgba16:{}", "f".repeat(2048))),
            mode: Mode::Alert,
            available: true,
        })
        .collect();
    let rep_in = PreferencesReply {
        version: 1,
        rows,
        offset: 5,
        next: Some(17),
        do_not_disturb: false,
        saving: false,
        unsaved: false,
        error: Some("\"".repeat(8192)),
        unclassified: 0,
    };
    let act = encode_notification_preferences_reply(1, rep_in, 30);
    let Act::AnswerDesktopServiceRequest {
        body: ref bytes, ..
    } = act
    else {
        panic!()
    };
    let rep = body(&act);
    let count = rep["rows"].as_array().unwrap().len();
    assert!(
        bytes.len() < seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
            && count > 0
            && count < 12
            && rep["next"] == 5 + count
    );
}

#[test]
fn notification_policy_saves_recovery_and_localized_errors() {
    use seeddesk_core::desktop_protocol::RepositoryApplicationLocale;
    use seeddesk_locale::Language;
    NotificationPolicyError::validate_messages();

    let mut app = catalog_app("alpha", 800, 600);
    app.locales.insert(
        "de".into(),
        RepositoryApplicationLocale {
            title: Some("Beispielprogramm".into()),
            ..Default::default()
        },
    );
    let _cat = hold_catalog(vec![app]);

    let mut s = desk_state();
    assert_eq!(
        body(&set_mode(&mut s, "catalog:alpha", "history"))["saving"],
        true
    );
    let (old, old_p) = (save_id(&s), s.persistent_state.encode());
    set_mode(&mut s, "catalog:alpha", "off");
    let (latest, cur) = (save_id(&s), s.persistent_state.encode());
    notification_preferences_saved(&mut s, Some(old), &old_p, None);
    notification_preferences_saved(&mut s, Some(latest), &old_p, None);
    assert_eq!(save_id(&s), latest);
    notification_preferences_saved(&mut s, Some(latest), &cur, Some("Disk is full."));
    assert_eq!(query(&mut s, 0)["unsaved"], true);
    pref_op(&mut s, "retry", &[]);
    let retry = save_id(&s);
    assert_ne!(retry, latest);
    notification_preferences_saved(&mut s, Some(retry), &cur, None);
    assert_eq!(query(&mut s, 0)["unsaved"], false);
    assert!(matches!(
        set_notification_do_not_disturb(&mut s, true),
        Act::SavePersistentState { request: Some(_) }
    ));
    assert_eq!(
        body(&pref_op(&mut s, "set_dnd", &[("enabled", false.into())]))["do_not_disturb"],
        false
    );
    let (r2, p2) = (save_id(&s), s.persistent_state.encode());
    notification_preferences_saved(&mut s, Some(r2), &p2, None);
    assert_eq!(query(&mut s, 0)["saving"], false);

    let detail = "Saved /system/{read}: external";
    let NotificationPolicyError::Owned(Fail::Read { detail: trunc }) =
        NotificationPolicyError::read(&format!("{}\n", "é".repeat(4096)))
    else {
        panic!()
    };
    let leg = NotificationPolicyError::Legacy("old".into());
    assert!(
        trunc.len() == 4096
            && !trunc.chars().any(char::is_control)
            && leg.valid()
            && leg.render_in(Language::English) == "old"
    );

    let mut s = desk_state();
    set_mode(&mut s, "catalog:alpha", "off");
    let (exp, r) = (s.persistent_state.encode(), save_id(&s));
    notification_preferences_saved(&mut s, Some(r), &exp, Some(detail));
    assert!(query(&mut s, 0)["error"]
        .as_str()
        .unwrap()
        .starts_with("Notification choices apply"));
    update_persistent_state(&mut s, |p| p.locale.language = Language::German);
    let de = query(&mut s, 0);
    assert!(
        de["rows"][0]["label"] == "Beispielprogramm"
            && de["error"].as_str().unwrap().ends_with(detail)
    );
    for f in [
        Fail::Capacity,
        Fail::InvalidRequest,
        Fail::EditsBlocked,
        Fail::MissingSource,
        Fail::SettingsOnly,
    ] {
        assert!(!NotificationPolicyError::Owned(f)
            .render_in(Language::German)
            .is_empty());
    }

    // Read refusal retains unsaved choices and recovers on PersistentStateRead with untagged save.
    let mut s = desk_state();
    let base = serde_json::to_value(owned_persistent_state(&s)).unwrap();
    update_generation_state(&mut s, |g| {
        g.preferences_read_error = Some("The file is damaged.".into());
        g.preferences_recovery_base = Some(base.clone());
    });
    assert_eq!(
        body(&set_mode(&mut s, "catalog:alpha", "off"))["unsaved"],
        true
    );
    let r_act = pref_op(&mut s, "retry", &[]);
    assert!(
        matches!(r_act, Act::Batch { ref actions } if actions.iter().any(|a| matches!(a, Act::RetryPersistentStateRead)))
    );
    let mut file = base;
    file["notification_preferences"] = serde_json::json!({"catalog:alpha": "history"});
    file["do_not_disturb"] = true.into();
    let (s, act) = event(
        s,
        DesktopEvent::PersistentStateRead {
            state: Some(file),
            error: None,
        },
    );
    let acts = match &act {
        Act::Batch { actions } => actions.as_slice(),
        other => std::slice::from_ref(other),
    };
    assert!(acts
        .iter()
        .any(|a| matches!(a, Act::FinishPersistentStateRead { accepted: true })));
    assert!(acts
        .iter()
        .any(|a| matches!(a, Act::SavePersistentState { request: None })));
    assert_eq!(
        persistent_state(&s).notification_preferences["catalog:alpha"],
        Mode::Off
    );
    let saved = s.persistent_state.encode();
    let (mut s, _) = event(
        s,
        DesktopEvent::PersistentStateSaved {
            request: None,
            state: saved,
            error: None,
        },
    );
    assert_eq!(query(&mut s, 0)["unsaved"], false);
    assert_eq!(
        save_recovered_notification_preferences(&mut s),
        Act::SavePersistentState { request: None }
    );
}

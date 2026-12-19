mod application_shortcut_tests {
    use super::*;
    use crate::global_shortcuts::{
        self as gs, Assignment, Call, Envelope, Event, Reply, Resolver, Trigger,
    };
    const SESSION: &str = "/org/freedesktop/portal/desktop/session/1_2/global";
    const REQUEST: &str = "/org/freedesktop/portal/desktop/request/1_2/bind";
    thread_local! {
        static STREAMS: std::cell::RefCell<BTreeMap<u64,Vec<Event>>> = const {std::cell::RefCell::new(BTreeMap::new())};
    }
    fn observe_stream(action: &DesktopAction) {
        match action {
            DesktopAction::Batch { actions } => {
                for a in actions {
                    observe_stream(a);
                }
            }
            DesktopAction::EstablishDesktopServiceSubscription { request, body }
            | DesktopAction::SendDesktopServiceEvent { request, body } => {
                // The section a Settings window is asked to show travels on the
                // same relay, and is no shortcut reply.
                if serde_json::from_slice::<serde_json::Value>(body)
                    .is_ok_and(|message| message.get("event").is_some())
                {
                    return;
                }
                if let Reply::Events { events, .. } = serde_json::from_slice(body).unwrap() {
                    STREAMS.with(|s| s.borrow_mut().entry(*request).or_default().extend(events));
                }
            }
            _ => {}
        }
    }
    fn state() -> DesktopState {
        STREAMS.with(|s| s.borrow_mut().clear());
        let mut s = click_focus_state();
        s.keyboard.policy = Some(desktop_policy().keyboard);
        s
    }
    fn origin(bus: u32, app: &str) -> DesktopServiceOrigin {
        let process = |pid| DesktopServiceProcess {
            pid,
            start_ticks: 1,
            program: "/fixture".to_owned(),
        };
        DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: BTreeMap::new(),
            peer: process(bus),
            delegated: Some(process(bus + 1)),
            bus_application_id: Some(app.to_owned()),
        }
    }
    fn call(
        s: &mut DesktopState,
        request: u64,
        bus: u32,
        app: &str,
        operation: Call,
    ) -> DesktopAction {
        call_from(s, request, bus, app, origin(bus, app), operation)
    }
    fn call_from(
        s: &mut DesktopState,
        request: u64,
        bus: u32,
        app: &str,
        origin: DesktopServiceOrigin,
        operation: Call,
    ) -> DesktopAction {
        let envelope = Envelope {
            service: gs::PORTAL_SERVICE.to_owned(),
            version: 1,
            session: SESSION.to_owned(),
            call: operation,
        };
        let action = app_service_call(
            s,
            request,
            app,
            u64::from(bus),
            origin,
            serde_json::to_vec(&envelope).unwrap(),
        );
        observe_stream(&action);
        action
    }
    fn replies(action: DesktopAction) -> Vec<(u64, Reply)> {
        match action {
            DesktopAction::Batch { actions } => actions.into_iter().flat_map(replies).collect(),
            DesktopAction::AnswerDesktopServiceRequest { request, body }
            | DesktopAction::EstablishDesktopServiceSubscription { request, body }
            | DesktopAction::SendDesktopServiceEvent { request, body } => {
                vec![(request, serde_json::from_slice(&body).unwrap())]
            }
            _ => Vec::new(),
        }
    }
    fn bind(s: &mut DesktopState, bus: u32, app: &str, ids: &[&str]) -> DesktopAction {
        call(s, 1, bus, app, Call::Create);
        call(
            s,
            2,
            bus,
            app,
            Call::Bind {
                request: REQUEST.to_owned(),
                actions: ids
                    .iter()
                    .map(|id| gs::Action {
                        id: (*id).to_owned(),
                        description: format!("Action {id}"),
                        preferred_trigger: Some("CTRL+y".to_owned()),
                    })
                    .collect(),
            },
        )
    }
    fn assigned(s: &mut DesktopState, app: &str, id: &str, trigger: &str) {
        update_persistent_state(s, |p| {
            p.application_shortcuts.push(Assignment {
                application: app.to_owned(),
                id: id.to_owned(),
                description: format!("Action {id}"),
                trigger: Some(trigger.to_owned()),
                enabled: true,
                revoked: false,
            })
        });
    }
    fn events(s: &mut DesktopState, bus: u32, app: &str) -> Vec<Event> {
        let request = u64::from(bus) + 500;
        if !STREAMS.with(|streams| streams.borrow().contains_key(&request)) {
            call(s, request, bus, app, Call::Events { acknowledged: 0 });
        }
        STREAMS.with(|streams| streams.borrow().get(&request).cloned().unwrap_or_default())
    }
    fn key(s: DesktopState, code: u32, pressed: bool, ctrl: bool) -> (DesktopState, bool) {
        let mut press = key_press(code)
            .mods(if ctrl { MOD_CTRL } else { MOD_NONE })
            .key_state(if pressed {
                ShortcutKeyState::Pressed
            } else {
                ShortcutKeyState::Released
            });
        if s.keyboard.other_modifiers {
            press = press.with_other_modifiers();
        }
        let (s, action, consumed) = key_event(s, press);
        observe_stream(&action);
        (s, consumed)
    }

    fn activation_counts_for(s: &mut DesktopState, bus: u32, app: &str) -> (usize, usize) {
        let events = events(s, bus, app);
        (
            events
                .iter()
                .filter(|event| matches!(event, Event::Activated { .. }))
                .count(),
            events
                .iter()
                .filter(|event| matches!(event, Event::Deactivated { .. }))
                .count(),
        )
    }
    #[test]
    fn application_shortcuts_desktop_entries_keep_distinct_immutable_permission_identities() {
        for application in [
            DESKTOP_ENTRY_APPLICATION_ID,
            DESKTOP_ENTRY_DBUS_APPLICATION_ID,
            AUTOSTART_APPLICATION_ID,
        ] {
            let mut s = state();
            assigned(&mut s, "desktop:org.example.First", "talk", "CTRL+F9");
            let declare = |bus, id: &str| {
                let mut origin = origin(bus, application);
                origin
                    .service_context
                    .insert("desktop_application".into(), id.to_owned());
                origin
            };
            let actions = vec![gs::Action {
                id: "talk".into(),
                description: "Push to talk".into(),
                preferred_trigger: Some("CTRL+F9".into()),
            }];
            for (bus, id) in [(10, "org.example.First"), (20, "org.example.Second")] {
                call_from(&mut s, 1, bus, application, declare(bus, id), Call::Create);
                let result = call_from(
                    &mut s,
                    2,
                    bus,
                    application,
                    declare(bus, id),
                    Call::Bind {
                        request: REQUEST.into(),
                        actions: actions.clone(),
                    },
                );
                if bus == 10 {
                    assert!(
                        matches!(&replies(result)[0].1, Reply::Accepted{shortcuts} if shortcuts.len() == 1)
                    );
                } else {
                    assert!(replies(result).is_empty());
                }
            }
            assert_eq!(
                owned_generation_state(&s)
                    .application_shortcuts
                    .prompt
                    .unwrap()
                    .application,
                "desktop:org.example.Second"
            );
            assert!(matches!(
                &replies(call(&mut s, 3, 30, application, Call::Create))[0].1,
                Reply::Refused { .. }
            ));
        }
        let launch = launch_desktop_command_with_source(
            &[b"/usr/bin/fixture".to_vec()],
            false,
            Some("org.example.First"),
            None,
            shell(output()),
            LaunchActivationSource::Desktop,
        );
        assert!(
            matches!(launch, DesktopAction::LaunchApplication {service_context, ..} if service_context.get("desktop_application").map(String::as_str) == Some("org.example.First"))
        );
    }
    #[test]
    fn application_shortcuts_terminal_entries_keep_the_programs_identity() {
        let mut s = state();
        assigned(&mut s, "desktop:editor", "talk", "CTRL+F11");
        assigned(&mut s, SEEDTERM_APPLICATION_ID, "talk", "CTRL+F9");
        for (bus, entry, expected) in [(10, Some("editor"), "Ctrl+F11"), (20, None, "Ctrl+F9")] {
            let mut caller = origin(bus, SEEDTERM_APPLICATION_ID);
            if let Some(entry) = entry {
                caller
                    .service_context
                    .insert("desktop_application".into(), entry.into());
            }
            call_from(
                &mut s,
                1,
                bus,
                SEEDTERM_APPLICATION_ID,
                caller.clone(),
                Call::Create,
            );
            let reply = call_from(
                &mut s,
                2,
                bus,
                SEEDTERM_APPLICATION_ID,
                caller,
                Call::Bind {
                    request: REQUEST.into(),
                    actions: vec![gs::Action {
                        id: "talk".into(),
                        description: "Talk".into(),
                        preferred_trigger: None,
                    }],
                },
            );
            assert!(
                matches!(&replies(reply)[0].1, Reply::Accepted { shortcuts } if shortcuts.len() == 1 && shortcuts[0].trigger_description == expected)
            );
        }
    }
    /// Every launch carries which program it was opened for, and a second
    /// program asking while Settings is still opening is the same window,
    /// told to show the second program's shortcuts once it is there.
    #[test]
    fn application_shortcuts_concurrent_configuration_reaches_one_settings_window() {
        let catalog = hold_catalog(vec![catalog_app(SETTINGS_APPLICATION_ID, 820, 580)]);
        let mut s = state();
        s.repository_catalog_id.clone_from(&catalog.identity);
        call(&mut s, 1, 10, "first", Call::Create);
        let configure = call(&mut s, 2, 10, "first", Call::Configure);
        let (launch, _) = expect_launch_and_reply(&configure);
        let mut first = origin(100, SETTINGS_APPLICATION_ID);
        first.service_context = launch.service_context.clone();
        let answer = handle_shortcut_management(
            &mut s,
            3,
            first,
            br#"{"service":"application_shortcuts","version":1,"operation":"query"}"#.to_vec(),
            false,
        );
        assert_eq!(
            decode_service_reply::<serde_json::Value>(&answer)["application"],
            "first"
        );

        call(&mut s, 1, 20, "second", Call::Create);
        let second = call(&mut s, 2, 20, "second", Call::Configure);
        assert!(
            !matches!(&second, DesktopAction::Batch { actions } if actions.iter().any(|action| matches!(action, DesktopAction::LaunchApplication { .. }))),
            "a second Settings window was started while the first was opening: {second:?}"
        );
        assert!(matches!(replies(second)[0].1, Reply::Accepted { .. }));
        let pending = &generation_state(&s).activation.pending;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].application_id, SETTINGS_APPLICATION_ID);
        assert_eq!(pending[0].section, activation::SECTION_SHORTCUTS);
        assert_eq!(pending[0].device.as_deref(), Some("second"));
    }

    #[test]
    fn application_shortcuts_configure_reaches_the_settings_window_already_open() {
        let catalog = hold_catalog(vec![catalog_app(SETTINGS_APPLICATION_ID, 820, 580)]);
        let mut s = state();
        s.repository_catalog_id.clone_from(&catalog.identity);
        let instance = DesktopApplicationInstance::Launch { serial: 6 };
        s.windows.push(
            test_window(31, rect(0, 0, 400, 300))
                .with_app(SETTINGS_APPLICATION_ID)
                .with_instance(instance),
        );
        handle_activation_service_request(
            &mut s,
            44,
            SETTINGS_APPLICATION_ID.to_owned(),
            instance,
            br#"{"operation":"subscribe","service":"app_activation","version":1}"#.to_vec(),
            false,
        );
        call(&mut s, 1, 10, "fixture", Call::Create);
        let answer = call(&mut s, 2, 10, "fixture", Call::Configure);
        let actions = expect_batch_ref(&answer);
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, DesktopAction::LaunchApplication { .. })),
            "a second Settings window was started: {actions:?}"
        );
        assert!(
            actions.iter().any(|action| matches!(action,
            DesktopAction::EstablishDesktopServiceSubscription { request: 44, body }
            | DesktopAction::SendDesktopServiceEvent { request: 44, body }
                if String::from_utf8_lossy(body).contains(r#""section":"shortcuts""#)
                    && String::from_utf8_lossy(body).contains(r#""device":"fixture""#))),
            "the open window was not told whose shortcuts to show: {actions:?}"
        );
        assert_eq!(s.focused_window, Some(31));
    }
    #[test]
    fn application_shortcuts_configure_launches_catalog_settings_from_its_authenticated_request() {
        let catalog = hold_catalog(vec![catalog_app(SETTINGS_APPLICATION_ID, 1000, 700)]);
        let mut s = state();
        s.repository_catalog_id.clone_from(&catalog.identity);
        call(&mut s, 1, 100, "fixture", Call::Create);
        let answer = call(&mut s, 82, 100, "fixture", Call::Configure);
        let (launch, _) = expect_launch_and_reply(&answer);
        assert_eq!(launch.application_id, SETTINGS_APPLICATION_ID);
        assert_eq!(
            launch.activation_source,
            LaunchActivationSource::DesktopServiceRequest { request: 82 }
        );
        assert_eq!(
            launch
                .service_context
                .get("shortcut_settings_application")
                .map(String::as_str),
            Some("fixture")
        );
        s.outputs.clear();
        assert!(matches!(
            replies(call(&mut s, 83, 100, "fixture", Call::Configure))[0].1,
            Reply::Refused { .. }
        ));
    }
    #[test]
    fn application_shortcuts_labels_do_not_replace_permission_identity() {
        let mut application = catalog_app("fixture", 820, 580);
        application.title = "Friendly application".into();
        let catalog = hold_catalog(vec![application]);
        let mut s = state();
        s.repository_catalog_id = catalog.identity.clone();
        assigned(&mut s, "fixture", "talk", "CTRL+F9");
        let answer = handle_shortcut_management(
            &mut s,
            3,
            origin(100, SETTINGS_APPLICATION_ID),
            br#"{"service":"application_shortcuts","version":1,"operation":"query"}"#.to_vec(),
            false,
        );
        let reply: serde_json::Value = decode_service_reply(&answer);
        assert_eq!(reply["rows"][0]["application"], "fixture");
        assert_eq!(
            reply["rows"][0]["application_label"],
            "Friendly application (fixture)"
        );
        assert_eq!(
            owned_persistent_state(&s).application_shortcuts[0].application,
            "fixture"
        );
    }
    #[test]
    fn application_shortcuts_management_pages_keep_large_permissions_accessible() {
        let mut s = state();
        let application = "a".repeat(64);
        update_persistent_state(&mut s, |p| {
            p.application_shortcuts = (0..116)
                .rev()
                .map(|i| Assignment {
                    application: application.clone(),
                    id: format!("{i:03}{}", "i".repeat(125)),
                    description: "d".repeat(256),
                    trigger: None,
                    enabled: true,
                    revoked: false,
                })
                .collect();
        });
        assert!(
            serde_json::to_vec(&s.persistent_state).unwrap().len()
                <= seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES
        );
        let mut query = |operation: &str, id: &str, offset: usize| {
            let body = serde_json::to_vec(&serde_json::json!({"service":gs::SERVICE,"version":1,"operation":operation,"application":application,"id":id,"offset":offset})).unwrap();
            let action = handle_shortcut_management(
                &mut s,
                90,
                origin(900, SETTINGS_APPLICATION_ID),
                body,
                false,
            );
            let (_, body) = expect_service_reply(&action);
            assert!(
                body.len() < seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
            );
            serde_json::from_slice::<serde_json::Value>(body).unwrap()
        };
        let mut offset = 0;
        loop {
            let page = query("query", "", offset);
            let rows = page["rows"].as_array().unwrap();
            assert!(!rows.is_empty() && rows.len() <= 16);
            assert_eq!(rows[0]["id"].as_str().unwrap()[..3], format!("{offset:03}"));
            offset += rows.len();
            if page["next"].is_null() {
                break;
            }
            assert_eq!(page["next"].as_u64().unwrap(), offset as u64);
        }
        assert_eq!(offset, 116);
        let last_id = format!("115{}", "i".repeat(125));
        let page = query("change", &last_id, 0);
        assert!(page["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == last_id));
    }
    #[test]
    fn application_shortcuts_recovery_clears_missed_physical_releases() {
        let mut s = state();
        assigned(&mut s, "fixture", "talk", "CTRL+F9");
        bind(&mut s, 100, "fixture", &["talk"]);
        events(&mut s, 100, "fixture");
        (s, _) = key(s, 67, true, true);
        reset_restored_shortcuts(&mut s);
        assert!(owned_generation_state(&s)
            .application_shortcuts
            .held
            .is_empty());
        (s, _) = key(s, 67, true, true);
        assert_eq!(activation_counts(&mut s).0, 2);
    }
    #[test]
    fn application_shortcuts_extra_layout_modifiers_end_an_activation_until_a_fresh_press() {
        let mut s = state();
        assigned(&mut s, "app-a", "talk", "CTRL+F9");
        bind(&mut s, 10, "app-a", &["talk"]);
        events(&mut s, 10, "app-a");
        (s, _) = key(s, 67, true, true);
        s.keyboard.other_modifiers = true;
        (s, _) = key(s, 100, true, true);
        assert_eq!(activation_counts_for(&mut s, 10, "app-a").1, 1);
        s.keyboard.other_modifiers = false;
        (s, _) = key(s, 100, false, true);
        assert_eq!(activation_counts_for(&mut s, 10, "app-a").0, 1);
        (s, _) = key(s, 67, false, true);
        (s, _) = key(s, 67, true, true);
        assert_eq!(activation_counts_for(&mut s, 10, "app-a").0, 2);
    }

    fn current_shift_shortcut() -> DesktopState {
        let mut s = state();
        s.keyboard.epoch = 1;
        assigned(&mut s, "fixture", "talk", "SHIFT+F9");
        bind(&mut s, 100, "fixture", &["talk"]);
        events(&mut s, 100, "fixture");
        flush_shortcut_events(&mut s);
        s
    }
    fn flush_shortcut_events(s: &mut DesktopState) {
        let action = settle_application_shortcuts(s, 0, false);
        observe_stream(&action);
    }
    fn source_key(s: &mut DesktopState, source: Option<u64>, code: u32, down: bool, shift: bool) {
        let key = key_press(code)
            .mods(ShortcutModifiers {
                shift,
                ..Default::default()
            })
            .key_state(if down {
                ShortcutKeyState::Pressed
            } else {
                ShortcutKeyState::Released
            });
        with_key_snapshot(s, key, |s| {
            let mut dispatch = || {
                let already = track_application_shortcut_key(s, key);
                let _ = application_shortcut_key(s, key, already);
            };
            if let Some(source) = source {
                with_virtual_source(source, dispatch);
            } else {
                dispatch();
            }
        });
        flush_shortcut_events(s);
    }
    fn activation_counts(s: &mut DesktopState) -> (usize, usize) {
        activation_counts_for(s, 100, "fixture")
    }

    #[test]
    fn application_shortcuts_current_cleanup_preserves_physical_modifier_coholds() {
        for physical_cohold in [false, true] {
            let mut s = current_shift_shortcut();
            s.input_routing.modifiers.shift = true;
            source_key(&mut s, Some(8101), 42, true, true);
            if physical_cohold {
                source_key(&mut s, None, 42, true, true);
            }
            source_key(&mut s, Some(8102), 67, true, true);
            assert_eq!(activation_counts(&mut s), (1, 0));

            // The broker has released this virtual modifier. A physical
            // cohold is still independently reflected in current facts.
            s.input_routing.modifiers.shift = physical_cohold;
            retire_virtual_shortcut_source(&mut s, 8101);
            restore_current_modifiers(&mut s);
            flush_shortcut_events(&mut s);
            assert_eq!(
                activation_counts(&mut s),
                (1, usize::from(!physical_cohold))
            );
            assert!(generation_state(&s)
                .application_shortcuts
                .held
                .contains(&67));
            if physical_cohold {
                s.input_routing.modifiers.shift = false;
                source_key(&mut s, None, 42, false, false);
            }
            assert_eq!(activation_counts(&mut s), (1, 1));
            retire_virtual_shortcut_source(&mut s, 8102);
            flush_shortcut_events(&mut s);
            assert_eq!(activation_counts(&mut s), (1, 1));
        }
    }

    #[test]
    fn application_shortcuts_new_current_facts_retire_after_cancel_and_rejected_late_end() {
        use seeddesk_core::desktop_protocol::{
            InputRoutingEvent, KeyInputLease, KeyInputTarget, VirtualKeyOrigin,
        };
        let mut s = current_shift_shortcut();
        s.input_routing.modifiers.shift = true;
        source_key(&mut s, Some(8201), 42, true, true);
        source_key(&mut s, Some(8202), 67, true, true);

        // Generation cancellation precedes the broker's actual release.
        retire_virtual_shortcut_source(&mut s, 8201);
        flush_shortcut_events(&mut s);
        assert_eq!(activation_counts(&mut s), (1, 0));
        let target = KeyInputLease {
            target: KeyInputTarget::Generation,
            epoch: 1,
            keyboard_epoch: 1,
        };
        s.input_routing.keyboard_target = Some(target);
        s.keyboard.epoch = 1;
        // This source is already absent from the model; the late cleanup
        // acknowledgement cannot itself authorize another ledger transition.
        receive_input_routing(
            &mut s,
            InputRoutingEvent::VirtualSourceEnded {
                source: 8201,
                origin: VirtualKeyOrigin::Local,
                target,
            },
        );
        flush_shortcut_events(&mut s);
        assert_eq!(activation_counts(&mut s), (1, 0));

        s.input_routing.modifiers.shift = false;
        receive_input_routing(&mut s, InputRoutingEvent::Changed);
        receive_input_routing(&mut s, InputRoutingEvent::Changed);
        flush_shortcut_events(&mut s);
        assert_eq!(activation_counts(&mut s), (1, 1));
        retire_virtual_shortcut_source(&mut s, 8202);
        flush_shortcut_events(&mut s);
        assert_eq!(activation_counts(&mut s), (1, 1));
    }

    #[test]
    fn application_shortcuts_historical_activation_balances_against_current_modifiers() {
        let mut s = current_shift_shortcut();
        assert!(!s.input_routing.modifiers.shift);
        source_key(&mut s, Some(8301), 67, true, true);
        assert_eq!(activation_counts(&mut s), (1, 1));
        let transitions = events(&mut s, 100, "fixture")
            .into_iter()
            .filter(|event| matches!(event, Event::Activated { .. } | Event::Deactivated { .. }))
            .collect::<Vec<_>>();
        assert!(matches!(
            transitions.as_slice(),
            [Event::Activated { .. }, Event::Deactivated { .. }]
        ));
        assert_eq!(held_modifiers(), s.input_routing.modifiers);
        restore_current_modifiers(&mut s);
        retire_virtual_shortcut_source(&mut s, 8301);
        flush_shortcut_events(&mut s);
        assert_eq!(activation_counts(&mut s), (1, 1));
    }
    #[test]
    fn application_shortcuts_cancel_approval_when_its_display_geometry_changes() {
        let mut s = state();
        bind(&mut s, 10, "app-a", &["talk"]);
        assert!(shortcut_prompt_pending(&s));
        s.outputs[0].width -= 1;
        let cancelled = replies(settle_application_shortcuts(&mut s, 0, false));
        assert!(!shortcut_prompt_pending(&s));
        assert!(cancelled.iter().any(|(_, r)| matches!(
            r,
            Reply::Refused {
                cancelled: true,
                ..
            }
        )));
        assert!(owned_persistent_state(&s).application_shortcuts.is_empty());
        let mut small = state();
        for output in &mut small.outputs {
            output.height = 200;
        }
        let refused = replies(bind(&mut small, 11, "app-b", &["talk"]));
        assert!(refused
            .iter()
            .any(|(_, r)| matches!(r, Reply::Refused { .. })));
        assert!(!shortcut_prompt_pending(&small));
    }
    #[test]
    fn application_shortcuts_empty_binding_registers_no_actions_or_permission() {
        let mut s = state();
        let reply = replies(bind(&mut s, 10, "app-a", &[]));
        assert!(matches!(&reply[0].1, Reply::Accepted { shortcuts } if shortcuts.is_empty()));
        assert!(!shortcut_prompt_pending(&s));
        assert!(owned_persistent_state(&s).application_shortcuts.is_empty());
    }
    #[test]
    fn application_shortcuts_use_the_current_xkb_group_and_equivalent_names() {
        let mut s = state();
        s.keyboard.policy.as_mut().unwrap().layout = "de,us".to_owned();
        let de = Resolver::new(&s.keyboard).unwrap();
        assert_eq!(de.codes(&Trigger::parse("CTRL+y").unwrap()), vec![44]);
        assert_eq!(de.codes(&Trigger::parse("CTRL+Y").unwrap()), vec![44]);
        s.keyboard.group = 1;
        let us = Resolver::new(&s.keyboard).unwrap();
        assert_eq!(us.codes(&Trigger::parse("CTRL+y").unwrap()), vec![21]);
        for bad in [
            "<Ctrl>a",
            "CTRL+CTRL+a",
            "CTRL+",
            "CTRL+a\n",
            "META+a",
            "CTRL+made_up_keysym",
        ] {
            assert!(Trigger::parse(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn application_shortcuts_require_approval_and_never_take_a_suggestion_silently() {
        let mut s = state();
        assert!(replies(bind(&mut s, 100, "fixture", &["talk"])).is_empty());
        assert!(owned_persistent_state(&s).application_shortcuts.is_empty());
        let p = owned_generation_state(&s)
            .application_shortcuts
            .prompt
            .unwrap();
        assert_eq!(p.assignments[0].trigger, None);
        assert_eq!(p.application, "fixture");
        assert_eq!(p.ready_micros, 500_000);
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        let (mut s, _) = press_in(s, buttons[2]);
        assert!(owned_generation_state(&s)
            .application_shortcuts
            .prompt
            .as_ref()
            .unwrap()
            .assignments[0]
            .trigger
            .is_none());
        settle_application_shortcuts(&mut s, 500_000, false);
        let (s, _) = press_in(s, buttons[2]);
        let (s, _) = press_in(s, buttons[6]);
        assert_eq!(
            owned_persistent_state(&s).application_shortcuts[0]
                .trigger
                .as_deref(),
            Some("CTRL+y")
        );
    }
    #[test]
    fn application_shortcuts_retire_before_a_global_key_answers_the_transition() {
        let mut s = state();
        assigned(&mut s, "fixture", "talk", "CTRL+y");
        bind(&mut s, 100, "fixture", &["talk"]);
        let (s, consumed) = key(s, 44, true, true);
        assert!(consumed);
        machine_at(50, false);
        let (mut s, consumed) = key(s, VOLUME_UP_EVDEV_CODE, true, false);
        assert!(consumed);
        assert!(sound::reading().unwrap().percent > 50);
        assert!(generation_state(&s)
            .application_shortcuts
            .held
            .contains(&44));
        assert_eq!(activation_counts(&mut s).1, 1);
        let (s, consumed) = key(s, VOLUME_UP_EVDEV_CODE, false, false);
        assert!(!consumed);
        let (mut s, consumed) = key(s, 44, false, false);
        assert!(!consumed);
        assert!(generation_state(&s).application_shortcuts.held.is_empty());
        assert_eq!(activation_counts(&mut s).1, 1);
    }
    #[test]
    fn application_shortcuts_deliver_once_without_focus_and_release_modifiers_first() {
        let mut s = state();
        assigned(&mut s, "fixture", "talk", "CTRL+y");
        bind(&mut s, 100, "fixture", &["talk"]);
        let focused = s.focused_window;
        let (s, _) = key(s, 29, true, true);
        let (s, consumed) = key(s, 44, true, true);
        assert!(consumed);
        assert_eq!(s.focused_window, focused);
        let (s, consumed) = key(s, 44, true, true);
        assert!(consumed);
        let (s, consumed) = key(s, 29, false, false);
        assert!(
            !consumed,
            "an already delivered modifier must be released to the client"
        );
        let (mut s, _) = key(s, 44, false, false);
        assert_eq!(activation_counts(&mut s), (1, 1));
        let (_, typing) = key(s, 30, true, false);
        assert!(!typing, "ordinary typing still reaches applications");
    }
    #[test]
    fn application_shortcuts_isolate_identical_paths_on_private_buses_and_competing_instances() {
        let mut s = state();
        assigned(&mut s, "first", "talk", "CTRL+y");
        assigned(&mut s, "second", "talk", "CTRL+u");
        bind(&mut s, 100, "first", &["talk"]);
        bind(&mut s, 200, "second", &["talk"]);
        let (mut s, _) = key(s, 44, true, true);
        assert!(events(&mut s, 100, "first")
            .iter()
            .any(|e| matches!(e, Event::Activated { .. })));
        assert!(!events(&mut s, 200, "second")
            .iter()
            .any(|e| matches!(e, Event::Activated { .. })));
        let refusal = replies(bind(&mut s, 300, "first", &["talk"]));
        assert!(matches!(&refusal[0].1, Reply::Refused { .. }));
        let refusal = replies(call(&mut s, 70, 100, "second", Call::List));
        assert!(matches!(&refusal[0].1, Reply::Refused { .. }));
    }
    #[test]
    fn application_shortcuts_closed_apps_reserve_keys_and_disabled_actions_release_them() {
        let mut s = state();
        assigned(&mut s, "first", "talk", "CTRL+y");
        assigned(&mut s, "second", "talk", "CTRL+Y");
        bind(&mut s, 200, "second", &["talk"]);
        let result = replies(call(&mut s, 8, 200, "second", Call::List));
        assert!(matches!(&result[0].1,Reply::Accepted{shortcuts} if shortcuts.is_empty()));
        update_persistent_state(&mut s, |p| p.application_shortcuts[0].enabled = false);
        let result = replies(call(&mut s, 8, 200, "second", Call::List));
        assert!(matches!(&result[0].1,Reply::Accepted{shortcuts} if shortcuts.len()==1));
    }
    #[test]
    fn application_shortcuts_revoked_permission_survives_restart_and_reregistration() {
        let mut s = state();
        assigned(&mut s, "fixture", "talk", "CTRL+y");
        update_persistent_state(&mut s, |p| {
            p.application_shortcuts[0].enabled = false;
            p.application_shortcuts[0].revoked = true;
        });
        let persisted = serde_json::to_vec(&s.persistent_state).unwrap();
        let mut restarted = state();
        restarted.persistent_state = serde_json::from_slice(&persisted).unwrap();
        let result = replies(bind(&mut restarted, 100, "fixture", &["talk"]));
        assert!(matches!(&result[0].1,Reply::Accepted{shortcuts} if shortcuts.is_empty()));
        assert!(!key(restarted, 44, true, true).1);
    }
    #[test]
    fn application_shortcuts_cancellation_cleans_the_prompt_without_permissions() {
        let mut s = state();
        bind(&mut s, 100, "fixture", &["talk"]);
        call(
            &mut s,
            3,
            100,
            "fixture",
            Call::Cancel {
                request: REQUEST.to_owned(),
            },
        );
        assert!(!shortcut_prompt_pending(&s));
        assert!(owned_persistent_state(&s).application_shortcuts.is_empty());
        call(&mut s, 4, 100, "fixture", Call::Close);
        assert!(owned_generation_state(&s)
            .application_shortcuts
            .sessions
            .is_empty());
    }
    #[test]
    fn application_shortcuts_disable_layout_change_removal_and_reload_end_held_actions() {
        for transition in 0..4 {
            let mut s = state();
            assigned(&mut s, "fixture", "talk", "CTRL+y");
            bind(&mut s, 100, "fixture", &["talk"]);
            let (mut s, _) = key(s, 44, true, true);
            match transition {
                0 => {
                    update_persistent_state(&mut s, |p| p.application_shortcuts[0].enabled = false)
                }
                1 => s.keyboard.group = 1,
                2 => s.keyboard.epoch += 1,
                _ => reset_restored_shortcuts(&mut s),
            }
            settle_application_shortcuts(&mut s, 0, false);
            assert_eq!(activation_counts(&mut s).1, 1, "transition {transition}");
        }
    }
    #[test]
    fn application_shortcuts_reserved_bindings_are_never_live() {
        for trigger in [
            "LOGO+w",
            "CTRL+ALT+F1",
            "LOGO+Escape",
            "LOGO+l",
            "ALT+Tab",
            "CTRL+SHIFT+Escape",
            "Print",
        ] {
            let mut s = state();
            assigned(&mut s, "fixture", "talk", trigger);
            bind(&mut s, 100, "fixture", &["talk"]);
            let result = replies(call(&mut s, 8, 100, "fixture", Call::List));
            assert!(
                matches!(&result[0].1,Reply::Accepted{shortcuts} if shortcuts.is_empty()),
                "{trigger}"
            );
        }
    }
    fn change_assignment(s: &mut DesktopState, application: &str) {
        let body = serde_json::to_vec(&serde_json::json!({
            "service": gs::SERVICE,
            "version": 1,
            "operation": "change",
            "application": application,
            "id": "talk"
        }))
        .unwrap();
        handle_shortcut_management(s, 90, origin(900, SETTINGS_APPLICATION_ID), body, false);
        assert!(shortcut_prompt_pending(s));
    }

    fn prompt_inventory_node(s: &DesktopState, role: &str, label: &str) -> WidgetInventoryNode {
        let mut observed = s.clone();
        refresh_scene(&mut observed);
        let inventory = shell_ui_inventory(&observed);
        validate_widget_inventory_payload(&inventory).unwrap();
        let dialogs = inventory
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.role == "dialog" && node.label == "Application shortcuts")
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        assert_eq!(dialogs.len(), 1);
        let matches = inventory
            .nodes
            .iter()
            .filter(|node| {
                node.parent == Some(dialogs[0]) && node.role == role && node.label == label
            })
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1, "{role} {label}");
        let node = matches[0].clone();
        let rectangle = node.region.spans[0].rectangle;
        observed.pointer = pt(
            (f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0)
                / f64::from(SCENE_UNITS_PER_PIXEL),
            (f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0)
                / f64::from(SCENE_UNITS_PER_PIXEL),
        );
        let point = shell_widget_inspection(&observed).unwrap();
        let leaf = point.nodes.last().unwrap();
        assert_eq!(leaf.label, node.label);
        assert_eq!(leaf.role, node.role);
        assert_eq!(leaf.region, node.region);
        assert_eq!(leaf.sources, node.sources);
        node
    }

    fn prompt_button_edge(
        s: DesktopState,
        rectangle: Rect,
        direction: DesktopPointerButtonState,
    ) -> DesktopState {
        pointer_event(
            s,
            pointer_button_event(PRIMARY_POINTER_BUTTON, center_of(rectangle), direction),
        )
        .0
    }

    #[test]
    fn application_shortcuts_inventory_follows_capture_owner_and_staged_assignment() {
        let mut s = state();
        assigned(&mut s, "fixture", "talk", "CTRL+y");
        change_assignment(&mut s, "fixture");
        let capture = prompt_inventory_node(&s, "button", "Press shortcut");
        assert!(!capture.interaction.enabled);
        assert_eq!(capture.interaction.focused, Some(false));
        prompt_inventory_node(&s, "text", "Application: fixture");
        prompt_inventory_node(&s, "text", "Action 1 of 1: Action talk");
        let initial_assignment = prompt_inventory_node(&s, "text", "Assigned: Ctrl+y");
        assert_eq!(
            initial_assignment.control_id.as_deref(),
            Some("shortcut-prompt-assigned")
        );
        settle_application_shortcuts(&mut s, 500_000, false);

        let (s, _) = key(s, 67, true, true);
        let (s, _) = key(s, 67, false, true);
        prompt_inventory_node(&s, "text", "Assigned: Ctrl+y");
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        let s = prompt_button_edge(s, buttons[3], DesktopPointerButtonState::Pressed);
        let capture = prompt_inventory_node(&s, "button", "Press shortcut");
        assert!(capture.interaction.enabled);
        assert_eq!(capture.interaction.focused, Some(false));
        let mut s = prompt_button_edge(s, buttons[3], DesktopPointerButtonState::Released);
        let capture = prompt_inventory_node(&s, "button", "Press shortcut");
        assert_eq!(capture.interaction.focused, Some(true));
        let prompt = owned_generation_state(&s).application_shortcuts.prompt;
        let mut painted = Vec::new();
        push_shortcut_prompt(&mut painted, &s);

        begin_widget_picker(&mut s, 900);
        settle_application_shortcuts(&mut s, 0, false);
        let owner = InteractionRoute::of(&s).keyboard();
        assert_eq!(owner, InteractionOwner::WidgetPicker);
        assert_eq!(
            owned_generation_state(&s).application_shortcuts.prompt,
            prompt
        );
        let capture = prompt_inventory_node(&s, "button", "Press shortcut");
        assert_eq!(capture.interaction.focused, Some(false));
        prompt_inventory_node(&s, "text", "Assigned: Ctrl+y");
        let mut inspected = Vec::new();
        push_shortcut_prompt(&mut inspected, &s);
        assert_eq!(painted, inspected);
        let (s, _) = key(s, ESCAPE_EVDEV_CODE, true, false);
        let (s, _) = key(s, ESCAPE_EVDEV_CODE, false, false);
        assert!(owned_generation_state(&s).widget_picker.is_none());
        assert_eq!(
            owned_generation_state(&s).application_shortcuts.prompt,
            prompt
        );
        let capture = prompt_inventory_node(&s, "button", "Press shortcut");
        assert_eq!(capture.interaction.focused, Some(true));

        let (s, _) = key(s, 67, true, true);
        let (s, _) = key(s, 67, false, true);
        let capture = prompt_inventory_node(&s, "button", "Press shortcut");
        assert_eq!(capture.interaction.focused, Some(false));
        let assignment = prompt_inventory_node(&s, "text", "Assigned: Ctrl+F9");
        assert_eq!(assignment.control_id, initial_assignment.control_id);
        assert_ne!(assignment.label, initial_assignment.label);
        prompt_inventory_node(
            &s,
            "text",
            "Combination selected. Save to apply these choices.",
        );
        let saved = owned_persistent_state(&s).application_shortcuts;
        assert_eq!(saved[0].trigger.as_deref(), Some("CTRL+y"));
        let (s, _) = press_in(s, buttons[6]);
        assert!(!shortcut_prompt_pending(&s));
        let saved = owned_persistent_state(&s).application_shortcuts;
        assert_eq!(saved[0].trigger.as_deref(), Some("CTRL+F9"));
    }

    #[test]
    fn application_shortcuts_inventory_distinguishes_conflict_from_reassignment() {
        let mut s = state();
        assigned(&mut s, "amber", "talk", "CTRL+F10");
        update_persistent_state(&mut s, |p| p.application_shortcuts[0].enabled = false);
        assigned(&mut s, "blue", "talk", "CTRL+F10");
        change_assignment(&mut s, "amber");
        settle_application_shortcuts(&mut s, 500_000, false);
        prompt_inventory_node(&s, "text", "Assigned: Ctrl+F10");
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        let (s, _) = press_in(s, buttons[3]);
        let (s, _) = key(s, 68, true, true);
        let (s, _) = key(s, 68, false, true);
        let capture = prompt_inventory_node(&s, "button", "Press shortcut");
        assert_eq!(capture.interaction.focused, Some(false));
        prompt_inventory_node(&s, "text", "Assigned: Ctrl+F10");
        let conflict = prompt_inventory_node(
            &s,
            "text",
            "This combination is assigned to Action talk in blue.",
        );
        assert_eq!(
            conflict.control_id.as_deref(),
            Some("shortcut-prompt-message")
        );
        let prompt = owned_generation_state(&s)
            .application_shortcuts
            .prompt
            .unwrap();
        assert_eq!(prompt.candidate.as_deref(), Some("CTRL+F10"));
        assert!(prompt.displaced.is_empty());

        let (s, _) = press_in(s, buttons[5]);
        let capture = prompt_inventory_node(&s, "button", "Press shortcut");
        assert_eq!(capture.interaction.focused, Some(false));
        prompt_inventory_node(&s, "text", "Assigned: Ctrl+F10");
        let success = prompt_inventory_node(
            &s,
            "text",
            "Combination selected. Save to apply these choices.",
        );
        assert_eq!(success.control_id, conflict.control_id);
        assert_ne!(success.label, conflict.label);
        let prompt = owned_generation_state(&s)
            .application_shortcuts
            .prompt
            .unwrap();
        assert!(prompt.candidate.is_none());
        assert_eq!(prompt.displaced.len(), 1);
        assert_eq!(prompt.displaced[0].application, "blue");
        assert!(!prompt.displaced[0].enabled);
        let saved = owned_persistent_state(&s).application_shortcuts;
        let blue = saved.iter().find(|a| a.application == "blue").unwrap();
        let amber = saved.iter().find(|a| a.application == "amber").unwrap();
        assert!(blue.enabled);
        assert!(!amber.enabled);
        let (s, _) = press_in(s, buttons[6]);
        let saved = owned_persistent_state(&s).application_shortcuts;
        let blue = saved.iter().find(|a| a.application == "blue").unwrap();
        let amber = saved.iter().find(|a| a.application == "amber").unwrap();
        assert!(!blue.enabled);
        assert!(amber.enabled);
    }

    #[test]
    fn application_shortcuts_capture_swallows_candidates_and_keeps_releases_routable() {
        let mut s = state();
        bind(&mut s, 100, "fixture", &["talk"]);
        settle_application_shortcuts(&mut s, 500_000, false);
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        let (s, _) = press_in(s, buttons[3]);
        let (s, consumed) = key(s, 30, true, false);
        assert!(consumed);
        let (s, consumed) = key(s, 30, false, false);
        assert!(!consumed);
        assert_eq!(
            owned_generation_state(&s)
                .application_shortcuts
                .prompt
                .unwrap()
                .assignments[0]
                .trigger
                .as_deref(),
            Some("a")
        );
    }

    #[test]
    fn application_shortcuts_reassignment_commits_both_owners_or_neither() {
        for approve in [false, true] {
            let mut s = state();
            assigned(&mut s, "first", "talk", "CTRL+y");
            bind(&mut s, 100, "first", &["talk"]);
            let (mut s, _) = key(s, 44, true, true);
            bind(&mut s, 200, "second", &["talk"]);
            settle_application_shortcuts(&mut s, 500_000, false);
            let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
            let (s, _) = press_in(s, buttons[2]);
            assert!(owned_generation_state(&s)
                .application_shortcuts
                .prompt
                .as_ref()
                .unwrap()
                .message
                .contains("Action talk in first"));
            let (s, _) = press_in(s, buttons[5]);
            assert!(owned_persistent_state(&s).application_shortcuts[0].enabled);
            assert_eq!(owned_persistent_state(&s).application_shortcuts.len(), 1);
            let (mut s, _) = press_in(s, buttons[if approve { 6 } else { 7 }]);
            let assignments = owned_persistent_state(&s).application_shortcuts;
            assert_eq!(assignments[0].enabled, !approve);
            assert_eq!(assignments.len(), if approve { 2 } else { 1 });
            if approve {
                assert!(assignments[1].enabled);
                assert!(events(&mut s, 100, "first")
                    .iter()
                    .any(|e| matches!(e,Event::Changed{shortcuts} if shortcuts.is_empty())));
                assert!(events(&mut s, 200, "second")
                    .iter()
                    .any(|e| matches!(e,Event::Changed{shortcuts} if shortcuts.len()==1)));
            }
        }
    }
    #[test]
    fn application_shortcuts_lock_suspend_and_menu_require_a_fresh_press() {
        for transition in 0..3 {
            let mut s = state();
            assigned(&mut s, "fixture", "talk", "CTRL+y");
            bind(&mut s, 100, "fixture", &["talk"]);
            let (mut s, _) = key(s, 44, true, true);
            match transition {
                0 => update_generation_state(&mut s, |g| g.lock = Some(Lock::default())),
                1 => {}
                _ => update_generation_state(&mut s, |g| g.menu_output = Some(0)),
            };
            settle_application_shortcuts(&mut s, 0, transition == 1);
            update_generation_state(&mut s, |g| {
                g.lock = None;
                g.menu_output = None;
            });
            let (mut s, _) = key(s, 44, true, true);
            assert_eq!(activation_counts(&mut s).0, 1);
            let (s, _) = key(s, 44, false, true);
            let (mut s, _) = key(s, 44, true, true);
            assert_eq!(activation_counts(&mut s).0, 2);
        }
    }
    #[test]
    fn application_shortcuts_point_inspection_preserves_the_approval_and_capture_owner() {
        let mut s = state();
        bind(&mut s, 100, "fixture", &["talk"]);
        settle_application_shortcuts(&mut s, 500_000, false);
        let (_, panel, buttons) = shortcut_prompt_layout(&s).unwrap();
        let (s, _) = press_in(s, buttons[3]);
        let mut s = s;
        s.pointer = pt(f64::from(buttons[6].x + 4), f64::from(buttons[6].y + 4));
        let inspection = shell_widget_inspection(&s).unwrap();
        assert_eq!(inspection.nodes.last().unwrap().label, "Save");
        begin_widget_picker(&mut s, 900);
        settle_application_shortcuts(&mut s, 0, false);
        assert!(shortcut_prompt_pending(&s));
        let (s, _) = key(s, ESCAPE_EVDEV_CODE, true, false);
        assert!(owned_generation_state(&s).widget_picker.is_none());
        assert!(shortcut_prompt_pending(&s));
        let mut s = s;
        s.outputs.push(rect(2000, 0, 1920, 1080));
        s.pointer = pt(2200.0, 100.0);
        assert_eq!(
            shortcut_prompt_layout(&s).unwrap().1,
            panel,
            "moving to another output must not move approval controls"
        );
        let inspection = shell_widget_inspection(&s).unwrap();
        assert!(inspection
            .nodes
            .iter()
            .all(|n| n.region.contains(s.pointer)));
    }
    #[test]
    fn application_shortcuts_disappearance_and_invalid_migration_leave_no_live_owner() {
        let mut s = state();
        bind(&mut s, 100, "fixture", &["talk"]);
        application_shortcut_request_closed(&mut s, 2);
        assert!(!shortcut_prompt_pending(&s));
        assert!(owned_generation_state(&s)
            .application_shortcuts
            .sessions
            .is_empty());
        assigned(&mut s, "fixture", "talk", "CTRL+y");
        assigned(&mut s, "fixture", "talk", "CTRL+u");
        assert!(validate_application_shortcuts(&s).is_err());
    }
    #[test]
    fn application_shortcuts_keep_their_event_connection_while_suspended() {
        let mut s = state();
        assigned(&mut s, "fixture", "talk", "CTRL+y");
        bind(&mut s, 100, "fixture", &["talk"]);
        events(&mut s, 100, "fixture");
        let (mut s, _) = key(s, 44, true, true);
        observe_stream(&settle_application_shortcuts(&mut s, 60_000_000, true));
        assert_eq!(
            owned_generation_state(&s)
                .application_shortcuts
                .sessions
                .len(),
            1
        );
        assert_eq!(activation_counts(&mut s).1, 1);
        let (s, _) = key(s, 44, false, true);
        let (mut s, _) = key(s, 44, true, true);
        assert_eq!(activation_counts(&mut s).0, 2);
    }
    #[test]
    fn application_shortcuts_never_remember_a_generic_or_mismatched_identity() {
        let mut s = state();
        let envelope = Envelope {
            service: gs::PORTAL_SERVICE.to_owned(),
            version: 1,
            session: SESSION.to_owned(),
            call: Call::Create,
        };
        let answer = app_service_call(
            &mut s,
            1,
            "Unknown application",
            100,
            origin(100, "fixture"),
            serde_json::to_vec(&envelope).unwrap(),
        );
        assert!(matches!(replies(answer)[0].1, Reply::Refused { .. }));
        assert!(owned_generation_state(&s)
            .application_shortcuts
            .sessions
            .is_empty());
    }
    #[test]
    fn application_shortcuts_equivalent_physical_keys_end_on_the_last_release() {
        let mut s = state();
        s.keyboard.policy.as_mut().unwrap().options = "caps:escape".to_owned();
        assigned(&mut s, "fixture", "talk", "CTRL+Escape");
        bind(&mut s, 100, "fixture", &["talk"]);
        events(&mut s, 100, "fixture");
        let (s, _) = key(s, 1, true, true);
        let (s, _) = key(s, 58, true, true);
        let (mut s, _) = key(s, 1, false, true);
        assert_eq!(activation_counts(&mut s).1, 0);
        let (mut s, _) = key(s, 58, false, true);
        assert_eq!(activation_counts(&mut s), (1, 1));
    }
    fn bind_request(s: &mut DesktopState, request: u64, id: &str) {
        call(
            s,
            request,
            100,
            "fixture",
            Call::Bind {
                request: REQUEST.to_owned(),
                actions: vec![gs::Action {
                    id: id.to_owned(),
                    description: format!("Action {id}"),
                    preferred_trigger: Some("CTRL+y".into()),
                }],
            },
        );
    }

    fn hold_shortcut_operation(mut s: DesktopState, operation: usize) -> DesktopState {
        if operation == 5 {
            update_generation_state(&mut s, |g| {
                g.application_shortcuts.prompt.as_mut().unwrap().candidate = Some("CTRL+y".into())
            });
        }
        // Admission happened through a direct service call. Draw its prompt
        // before the keyboard ring reads the controls on that surface.
        refresh_scene(&mut s);
        let (s, _, _) = ring_key(s, super_b(), FOCUS_BAR_EVDEV_CODE);
        let s = walk_to(s, |node| node.label == PROMPT_BUTTONS[operation]);
        ring_key(s, MOD_NONE, RETURN_EVDEV_CODE).0
    }

    #[test]
    fn a_shortcut_approval_hold_never_transfers_to_a_replacement_request() {
        let _clock = StableTargetClock::new();
        for operation in [2, 5, 6] {
            let began = fixed_keyboard_clock();
            let mut s = state();
            if operation == 5 {
                assigned(&mut s, "other", "reserved", "CTRL+y");
            }
            call(&mut s, 1, 100, "fixture", Call::Create);
            bind_request(&mut s, 102, "old");
            settle_application_shortcuts(&mut s, 500_000, false);
            let mut s = hold_shortcut_operation(s, operation);
            fix_keyboard_clock(began + Duration::from_millis(100));
            call(&mut s, 103, 100, "fixture", Call::Close);
            call(&mut s, 201, 100, "fixture", Call::Create);
            bind_request(&mut s, 202, "new");
            assert_eq!(ring_index(&s), None);
            if operation == 5 {
                update_generation_state(&mut s, |g| {
                    g.application_shortcuts.prompt.as_mut().unwrap().candidate =
                        Some("CTRL+y".into())
                });
            }
            let saved_before = owned_persistent_state(&s).application_shortcuts;
            let staged = generation_state(&s)
                .application_shortcuts
                .prompt
                .as_ref()
                .unwrap()
                .assignments
                .clone();
            fix_keyboard_clock(began + Duration::from_millis(1500));
            let (s, action) = ring_wake(s, 1_400_000);
            assert!(replies(action).is_empty());
            assert_eq!(
                generation_state(&s)
                    .application_shortcuts
                    .prompt
                    .as_ref()
                    .unwrap()
                    .assignments,
                staged
            );
            assert_eq!(
                owned_persistent_state(&s).application_shortcuts,
                saved_before
            );
            let (s, action, _) = ring_key(s, MOD_NONE, RETURN_EVDEV_CODE);
            assert!(
                replies(action).is_empty(),
                "repeated down cannot revive the retired ring"
            );
            assert_eq!(ring_index(&s), None);
            // Even explicitly opening the replacement's ring does not turn
            // the still-held old Enter into a fresh approval press.
            let (s, _, _) = ring_key(s, super_b(), FOCUS_BAR_EVDEV_CODE);
            let s = walk_to(s, |node| node.label == PROMPT_BUTTONS[operation]);
            let (s, _, _) = ring_key(s, MOD_NONE, RETURN_EVDEV_CODE);
            fix_keyboard_clock(began + Duration::from_millis(2500));
            let (s, action) = ring_wake(s, 1_000_000);
            assert!(replies(action).is_empty());
            assert_eq!(
                generation_state(&s)
                    .application_shortcuts
                    .prompt
                    .as_ref()
                    .unwrap()
                    .assignments,
                staged
            );
            let (s, _, _) = ring_release(s, RETURN_EVDEV_CODE);
            assert_eq!(
                ring_index(&s),
                None,
                "release precedes reopening the ring for a new hold"
            );
            let fresh = fixed_keyboard_clock();
            let s = hold_shortcut_operation(s, operation);
            fix_keyboard_clock(fresh + Duration::from_secs(1));
            let (s, action) = ring_wake(s, 1_000_000);
            if operation == 6 {
                assert!(replies(action)
                    .iter()
                    .any(|(request, reply)| *request == 202
                        && matches!(reply, Reply::Accepted { .. })));
                assert!(generation_state(&s).application_shortcuts.prompt.is_none());
                assert!(owned_persistent_state(&s)
                    .application_shortcuts
                    .iter()
                    .any(|choice| choice.id == "new"));
            } else {
                assert!(replies(action).is_empty());
                assert_eq!(
                    generation_state(&s)
                        .application_shortcuts
                        .prompt
                        .as_ref()
                        .unwrap()
                        .assignments[0]
                        .trigger
                        .as_deref(),
                    Some("CTRL+y")
                );
            }
            let (s, action) = ring_wake(s, 1_000_000);
            assert!(replies(action).is_empty(), "a completed hold acts once");
            let (mut s, _, _) = ring_release(s, RETURN_EVDEV_CODE);
            call(&mut s, 203, 100, "fixture", Call::Close);
        }
    }

    #[test]
    fn shortcut_prompt_lifecycle_retires_its_ring_but_an_unrelated_close_does_not() {
        let _clock = StableTargetClock::new();
        for ending in 0..7 {
            let mut s = state();
            call(&mut s, 1, 100, "fixture", Call::Create);
            bind_request(&mut s, 102, "talk");
            settle_application_shortcuts(&mut s, 500_000, false);
            let mut s = hold_shortcut_operation(s, 6);
            match ending {
                0 => {
                    call(&mut s, 103, 100, "fixture", Call::Close);
                }
                1 => {
                    call(
                        &mut s,
                        103,
                        100,
                        "fixture",
                        Call::Cancel {
                            request: REQUEST.into(),
                        },
                    );
                }
                2 => {
                    application_shortcut_request_closed(&mut s, 102);
                }
                3 => {
                    application_shortcuts_exited(
                        &mut s,
                        DesktopApplicationInstance::Launch { serial: 100 },
                    );
                }
                4 => {
                    settle_application_shortcuts(&mut s, 0, true);
                }
                5 => {
                    s.outputs[0].width -= 1;
                    settle_application_shortcuts(&mut s, 0, false);
                }
                6 => {
                    settle_application_shortcuts(&mut s, 30_000_000, false);
                }
                _ => unreachable!(),
            }
            assert_eq!(ring_index(&s), None, "ending {ending}");
            ring_release(s, RETURN_EVDEV_CODE);
        }
        let began = fixed_keyboard_clock();
        let mut s = state();
        call(&mut s, 1, 200, "other", Call::Create);
        call(&mut s, 2, 100, "fixture", Call::Create);
        bind_request(&mut s, 102, "talk");
        settle_application_shortcuts(&mut s, 500_000, false);
        let mut s = hold_shortcut_operation(s, 6);
        let index = ring_index(&s);
        call(&mut s, 103, 200, "other", Call::Close);
        assert_eq!(ring_index(&s), index);
        fix_keyboard_clock(began + Duration::from_secs(1));
        let (s, action) = ring_wake(s, 1_000_000);
        assert!(replies(action)
            .iter()
            .any(|(request, reply)| *request == 102 && matches!(reply, Reply::Accepted { .. })));
        ring_release(s, RETURN_EVDEV_CODE);
        let mut s = interaction_underlay("shortcut");
        refresh_scene(&mut s);
        let (next, _, _) = ring_key(s, super_b(), FOCUS_BAR_EVDEV_CODE);
        s = walk_to(next, |node| node.label == PROMPT_BUTTONS[6]);
        let (mut s, _, _) = ring_key(s, MOD_NONE, RETURN_EVDEV_CODE);
        reset_restored_shortcuts(&mut s);
        assert_eq!(
            ring_index(&s),
            None,
            "sessionless Settings prompts retire on replacement too"
        );
        ring_release(s, RETURN_EVDEV_CODE);
    }

    #[test]
    fn shortcut_hold_identity_check_retires_a_changed_pending_request() {
        let _clock = StableTargetClock::new();
        let began = fixed_keyboard_clock();
        let mut s = state();
        call(&mut s, 1, 100, "fixture", Call::Create);
        bind_request(&mut s, 102, "talk");
        settle_application_shortcuts(&mut s, 500_000, false);
        let mut s = hold_shortcut_operation(s, 6);
        // Simulate a missed lifecycle call: geometry and owner stay identical,
        // while the broker's request changes underneath the held operation.
        update_generation_state(&mut s, |g| {
            let mut value = serde_json::to_value(&g.application_shortcuts).unwrap();
            value["sessions"][0]["pending"][0] = serde_json::json!(202);
            g.application_shortcuts = serde_json::from_value(value).unwrap();
        });
        fix_keyboard_clock(began + Duration::from_secs(2));
        let (s, action) = ring_wake(s, 2_000_000);
        assert!(replies(action).is_empty());
        assert_eq!(ring_index(&s), None);
        assert!(owned_persistent_state(&s).application_shortcuts.is_empty());
        let (s, action, _) = ring_key(s, MOD_NONE, RETURN_EVDEV_CODE);
        assert!(replies(action).is_empty());
        assert_eq!(ring_index(&s), None);
        ring_release(s, RETURN_EVDEV_CODE);
    }

    /// A key advancing the shortcut clock records a lead so the following pre-key wake-up delta is
    /// not counted twice.
    /// A clock starting far behind the first key snaps to it with zero lead.
    #[test]
    fn application_shortcuts_clock_counts_a_key_s_lead_once() {
        use crate::desktop::application_shortcuts::{advance_shortcut_clock, ApplicationShortcuts};
        let mut r = ApplicationShortcuts {
            clock: 1_000_000,
            ..ApplicationShortcuts::default()
        };
        // A key 10 ms after the broker last measured the wake-ups.
        advance_shortcut_clock(&mut r, 0, 1_010);
        assert_eq!((r.clock, r.clock_lead), (1_010_000, 10_000));
        // The next wake-up states the 20 ms since that measurement.
        advance_shortcut_clock(&mut r, 20_000, 0);
        assert_eq!(
            (r.clock, r.clock_lead),
            (1_020_000, 0),
            "the 10 ms before the key were counted twice"
        );
        advance_shortcut_clock(&mut r, 0, 1_025);
        assert_eq!(r.clock, 1_025_000);

        let mut r = ApplicationShortcuts::default();
        advance_shortcut_clock(&mut r, 0, 5_000_000);
        assert_eq!((r.clock, r.clock_lead), (5_000_000_000, 0));
        advance_shortcut_clock(&mut r, 20_000, 0);
        assert_eq!(r.clock, 5_000_020_000);
    }

    fn repo_origin(bus: u32, app: &str, repository: &str) -> DesktopServiceOrigin {
        let mut caller = origin(bus, app);
        caller
            .service_context
            .insert("catalog_repository".to_owned(), repository.to_owned());
        caller
    }

    fn bind_with_origin(
        s: &mut DesktopState,
        bus: u32,
        app: &str,
        caller: DesktopServiceOrigin,
        actions: Vec<gs::Action>,
    ) -> DesktopAction {
        call_from(s, 1, bus, app, caller.clone(), Call::Create);
        call_from(
            s,
            2,
            bus,
            app,
            caller,
            Call::Bind {
                request: REQUEST.to_owned(),
                actions,
            },
        )
    }

    #[test]
    fn repository_shortcuts_stay_with_their_repository_across_landing_and_takeover() {
        let mut photos_app = catalog_app("viewer", 800, 600);
        photos_app.title = "Photo Viewer".to_owned();
        photos_app.repository = Some("photos".to_owned());
        let photos_catalog = hold_catalog(vec![photos_app]);

        let mut s = state();
        s.repository_catalog_id.clone_from(&photos_catalog.identity);
        // Existing saved row without a recorded repository name (before upgrade).
        assigned(&mut s, "viewer", "talk", "CTRL+y");
        assert!(owned_persistent_state(&s).shortcut_repositories.is_empty());

        // Restoring with the photos catalog records "photos" beside the row.
        let DesktopResponse::Restored { state: mut s } = restore(s) else {
            panic!("expected restored response");
        };
        assert_eq!(
            owned_persistent_state(&s)
                .shortcut_repositories
                .get("viewer")
                .map(String::as_str),
            Some("photos")
        );

        // The photos app binds with no prompt and receives key activations.
        let photos_caller = repo_origin(100, "viewer", "photos");
        let reply = bind_with_origin(
            &mut s,
            100,
            "viewer",
            photos_caller.clone(),
            vec![gs::Action {
                id: "talk".to_owned(),
                description: "Photo action".to_owned(),
                preferred_trigger: Some("CTRL+y".to_owned()),
            }],
        );
        assert!(
            matches!(&replies(reply)[0].1, Reply::Accepted { shortcuts } if shortcuts.len() == 1)
        );
        assert!(!shortcut_prompt_pending(&s));
        events(&mut s, 100, "viewer");
        (s, _) = key(s, 44, true, true);
        (s, _) = key(s, 44, false, true);
        assert_eq!(activation_counts_for(&mut s, 100, "viewer").0, 1);
        call_from(&mut s, 3, 100, "viewer", photos_caller, Call::Close);

        // Another repository's app takes over the same id.
        drop(photos_catalog);
        let mut studio_app = catalog_app("viewer", 800, 600);
        studio_app.title = "Studio Viewer".to_owned();
        studio_app.repository = Some("studio".to_owned());
        let studio_catalog = hold_catalog(vec![studio_app]);
        s.repository_catalog_id.clone_from(&studio_catalog.identity);

        let studio_caller = repo_origin(200, "viewer", "studio");
        call_from(
            &mut s,
            10,
            200,
            "viewer",
            studio_caller.clone(),
            Call::Create,
        );
        let listed = call_from(&mut s, 11, 200, "viewer", studio_caller.clone(), Call::List);
        assert!(
            matches!(&replies(listed)[0].1, Reply::Accepted { shortcuts } if shortcuts.is_empty()),
            "newcomer must not see the earlier repository's saved shortcuts"
        );

        let bound = call_from(
            &mut s,
            12,
            200,
            "viewer",
            studio_caller.clone(),
            Call::Bind {
                request: REQUEST.to_owned(),
                actions: vec![gs::Action {
                    id: "talk".to_owned(),
                    description: "Studio capture".to_owned(),
                    preferred_trigger: Some("CTRL+y".to_owned()),
                }],
            },
        );
        assert!(replies(bound).is_empty(), "newcomer must be asked");
        let prompt = owned_generation_state(&s)
            .application_shortcuts
            .prompt
            .unwrap();
        assert_eq!(prompt.application, "viewer.studio");
        assert_eq!(prompt.assignments.len(), 1);
        assert_eq!(prompt.assignments[0].trigger, None);
        assert_eq!(prompt.assignments[0].description, "Studio capture");

        // While the prompt stands, pressing the earlier combination delivers
        // nothing to the newcomer.
        call_from(
            &mut s,
            700,
            200,
            "viewer",
            studio_caller.clone(),
            Call::Events { acknowledged: 0 },
        );
        (s, _) = key(s, 44, true, true);
        (s, _) = key(s, 44, false, true);
        assert_eq!(
            STREAMS
                .with(|streams| streams.borrow().get(&700).cloned().unwrap_or_default())
                .iter()
                .filter(|event| matches!(event, Event::Activated { .. }))
                .count(),
            0
        );

        // Choosing the exact same combination reports no conflict; Save replaces
        // the earlier row, records "studio", and delivers keys to the newcomer.
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        settle_application_shortcuts(&mut s, 500_000, false);
        let (s, _) = press_in(s, buttons[2]);
        let staged = owned_generation_state(&s)
            .application_shortcuts
            .prompt
            .unwrap();
        assert_eq!(staged.assignments[0].trigger.as_deref(), Some("CTRL+y"));
        assert_eq!(staged.candidate, None);

        let (s, save_action) = press_in(s, buttons[6]);
        assert!(
            matches!(
                replies(save_action).iter().find(|(req, _)| *req == 12),
                Some((_, Reply::Accepted { shortcuts })) if shortcuts.len() == 1
            ),
            "Save approves the newcomer's shortcut"
        );
        let saved_state = owned_persistent_state(&s);
        let viewer_rows: Vec<_> = saved_state
            .application_shortcuts
            .iter()
            .filter(|a| a.application == "viewer")
            .collect();
        assert_eq!(viewer_rows.len(), 1);
        assert_eq!(viewer_rows[0].description, "Studio capture");
        assert_eq!(viewer_rows[0].trigger.as_deref(), Some("CTRL+y"));
        assert_eq!(
            saved_state
                .shortcut_repositories
                .get("viewer")
                .map(String::as_str),
            Some("studio")
        );

        let (mut s, consumed) = key(s, 44, true, true);
        assert!(consumed);
        (s, _) = key(s, 44, false, true);
        flush_shortcut_events(&mut s);
        assert_eq!(
            STREAMS
                .with(|streams| streams.borrow().get(&700).cloned().unwrap_or_default())
                .iter()
                .filter(|event| matches!(event, Event::Activated { .. }))
                .count(),
            1
        );

        // Closing studio and binding again from a photos launch asks photos anew.
        call_from(&mut s, 13, 200, "viewer", studio_caller, Call::Close);
        let photos_again = bind_with_origin(
            &mut s,
            300,
            "viewer",
            repo_origin(300, "viewer", "photos"),
            vec![gs::Action {
                id: "talk".to_owned(),
                description: "Photo action".to_owned(),
                preferred_trigger: Some("CTRL+y".to_owned()),
            }],
        );
        assert!(replies(photos_again).is_empty());
        assert_eq!(
            owned_generation_state(&s)
                .application_shortcuts
                .prompt
                .unwrap()
                .application,
            "viewer.photos"
        );
    }

    #[test]
    fn repository_shortcuts_cancel_size_refusal_empty_bind_and_live_owner() {
        let mut studio_app = catalog_app("viewer", 800, 600);
        studio_app.title = "Studio Viewer".to_owned();
        studio_app.repository = Some("studio".to_owned());
        let studio_catalog = hold_catalog(vec![studio_app]);

        let mut s = state();
        s.repository_catalog_id.clone_from(&studio_catalog.identity);
        assigned(&mut s, "viewer", "talk", "CTRL+y");
        update_persistent_state(&mut s, |p| {
            p.shortcut_repositories
                .insert("viewer".to_owned(), "photos".to_owned());
        });

        // Empty Bind registers nothing, asks nothing, and changes no repository name.
        let studio_caller = repo_origin(200, "viewer", "studio");
        let empty = bind_with_origin(&mut s, 200, "viewer", studio_caller.clone(), Vec::new());
        assert!(
            matches!(&replies(empty)[0].1, Reply::Accepted { shortcuts } if shortcuts.is_empty())
        );
        assert!(!shortcut_prompt_pending(&s));
        assert_eq!(
            owned_persistent_state(&s)
                .shortcut_repositories
                .get("viewer")
                .map(String::as_str),
            Some("photos")
        );
        call_from(
            &mut s,
            20,
            200,
            "viewer",
            studio_caller.clone(),
            Call::Close,
        );

        // Cancel leaves saved rows and repository name unchanged.
        let asked = bind_with_origin(
            &mut s,
            210,
            "viewer",
            repo_origin(210, "viewer", "studio"),
            vec![gs::Action {
                id: "talk".to_owned(),
                description: "Studio capture".to_owned(),
                preferred_trigger: Some("CTRL+y".to_owned()),
            }],
        );
        assert!(replies(asked).is_empty());
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        settle_application_shortcuts(&mut s, 500_000, false);
        let (mut s, _) = press_in(s, buttons[7]);
        assert!(!shortcut_prompt_pending(&s));
        assert_eq!(
            owned_persistent_state(&s)
                .shortcut_repositories
                .get("viewer")
                .map(String::as_str),
            Some("photos")
        );
        assert_eq!(
            owned_persistent_state(&s).application_shortcuts[0].description,
            "Action talk"
        );
        call_from(
            &mut s,
            21,
            210,
            "viewer",
            repo_origin(210, "viewer", "studio"),
            Call::Close,
        );

        // Save refused by persistent_state_fits leaves both rows and repository name intact.
        let mut full = s.clone();
        update_persistent_state(&mut full, |p| {
            let current = serde_json::to_vec(p).unwrap().len();
            let pad = seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES
                .saturating_sub(current + 28);
            p.carried.insert(
                "padding".to_owned(),
                serde_json::Value::String("x".repeat(pad)),
            );
        });
        assert!(persistent_state_fits(&persistent_state(&full)));
        let asked = bind_with_origin(
            &mut full,
            220,
            "viewer",
            repo_origin(220, "viewer", "studio"),
            vec![gs::Action {
                id: "talk".to_owned(),
                description: "A much longer studio description that exceeds the persistent limit"
                    .to_owned(),
                preferred_trigger: Some("CTRL+y".to_owned()),
            }],
        );
        assert!(replies(asked).is_empty());
        let (_, _, buttons) = shortcut_prompt_layout(&full).unwrap();
        settle_application_shortcuts(&mut full, 500_000, false);
        let (full, _) = press_in(full, buttons[2]);
        let (full, _) = press_in(full, buttons[6]);
        assert!(
            shortcut_prompt_pending(&full),
            "refused save keeps prompt open"
        );
        assert_eq!(
            owned_persistent_state(&full)
                .shortcut_repositories
                .get("viewer")
                .map(String::as_str),
            Some("photos")
        );
        assert_eq!(
            owned_persistent_state(&full).application_shortcuts[0].description,
            "Action talk"
        );

        // While an earlier repository app's bound session is still open, the
        // newcomer is refused as today.
        let photos_caller = repo_origin(100, "viewer", "photos");
        let photos_bound = bind_with_origin(
            &mut s,
            100,
            "viewer",
            photos_caller,
            vec![gs::Action {
                id: "talk".to_owned(),
                description: "Photo action".to_owned(),
                preferred_trigger: Some("CTRL+y".to_owned()),
            }],
        );
        assert!(matches!(
            &replies(photos_bound)[0].1,
            Reply::Accepted { shortcuts } if shortcuts.len() == 1
        ));
        let refused = bind_with_origin(
            &mut s,
            230,
            "viewer",
            repo_origin(230, "viewer", "studio"),
            vec![gs::Action {
                id: "talk".to_owned(),
                description: "Studio capture".to_owned(),
                preferred_trigger: Some("CTRL+y".to_owned()),
            }],
        );
        assert!(matches!(&replies(refused)[0].1, Reply::Refused { .. }));
    }

    #[test]
    fn repository_shortcut_labels_and_desktop_entry_callers() {
        let mut studio_app = catalog_app("viewer", 800, 600);
        studio_app.title = "Studio Viewer".to_owned();
        studio_app.repository = Some("studio".to_owned());
        let studio_catalog = hold_catalog(vec![studio_app]);

        let mut s = state();
        s.repository_catalog_id.clone_from(&studio_catalog.identity);
        assigned(&mut s, "viewer", "talk", "CTRL+y");
        update_persistent_state(&mut s, |p| {
            p.shortcut_repositories
                .insert("viewer".to_owned(), "photos".to_owned());
        });

        // Settings rows for an earlier repository read "<repo> · <id>", not the newcomer's title.
        let query_body = serde_json::to_vec(&serde_json::json!({
            "service": gs::SERVICE,
            "version": 1,
            "operation": "query",
            "offset": 0
        }))
        .unwrap();
        let reply = handle_shortcut_management(
            &mut s,
            50,
            origin(900, SETTINGS_APPLICATION_ID),
            query_body,
            false,
        );
        let payload = decode_service_reply::<serde_json::Value>(&reply);
        assert_eq!(
            payload["rows"][0]["application_label"].as_str(),
            Some("photos · viewer")
        );

        // Settings Change on that row also shows "photos · viewer" in the prompt.
        change_assignment(&mut s, "viewer");
        prompt_inventory_node(&s, "text", "Application: photos · viewer");
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        settle_application_shortcuts(&mut s, 500_000, false);
        let (mut s, _) = press_in(s, buttons[7]);

        // Another app choosing the conflicting key sees "photos · viewer" in the conflict text.
        let other = bind_with_origin(
            &mut s,
            250,
            "other-app",
            origin(250, "other-app"),
            vec![gs::Action {
                id: "act".to_owned(),
                description: "Other action".to_owned(),
                preferred_trigger: Some("CTRL+y".to_owned()),
            }],
        );
        assert!(replies(other).is_empty());
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        settle_application_shortcuts(&mut s, 500_000, false);
        let (s, _) = press_in(s, buttons[2]);
        assert!(owned_generation_state(&s)
            .application_shortcuts
            .prompt
            .as_ref()
            .unwrap()
            .message
            .contains("photos · viewer"));
        let (mut s, _) = press_in(s, buttons[7]);
        call(&mut s, 251, 250, "other-app", Call::Close);

        // Settings Change for a row belonging to the present app shows its title as today.
        update_persistent_state(&mut s, |p| {
            p.shortcut_repositories
                .insert("viewer".to_owned(), "studio".to_owned());
        });
        change_assignment(&mut s, "viewer");
        prompt_inventory_node(&s, "text", "Application: Studio Viewer (viewer)");
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        settle_application_shortcuts(&mut s, 500_000, false);
        let (mut s, _) = press_in(s, buttons[7]);

        // A prompt opened by a still-running app of the earlier repository never
        // carries the newcomer's title.
        let stale_prompt = bind_with_origin(
            &mut s,
            260,
            "viewer",
            repo_origin(260, "viewer", "photos"),
            vec![gs::Action {
                id: "talk".to_owned(),
                description: "Photo action".to_owned(),
                preferred_trigger: None,
            }],
        );
        assert!(replies(stale_prompt).is_empty());
        prompt_inventory_node(&s, "text", "Application: photos · viewer");
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        settle_application_shortcuts(&mut s, 500_000, false);
        let (mut s, _) = press_in(s, buttons[7]);
        call_from(
            &mut s,
            261,
            260,
            "viewer",
            repo_origin(260, "viewer", "photos"),
            Call::Close,
        );

        // A desktop-entry caller keeps desktop:<id> and never gets a repository entry.
        let mut desktop_caller = origin(270, DESKTOP_ENTRY_APPLICATION_ID);
        desktop_caller.service_context.insert(
            "desktop_application".to_owned(),
            "org.example.Tool".to_owned(),
        );
        let entry_prompt = bind_with_origin(
            &mut s,
            270,
            DESKTOP_ENTRY_APPLICATION_ID,
            desktop_caller,
            vec![gs::Action {
                id: "act".to_owned(),
                description: "Tool action".to_owned(),
                preferred_trigger: Some("CTRL+F8".to_owned()),
            }],
        );
        assert!(replies(entry_prompt).is_empty());
        assert_eq!(
            owned_generation_state(&s)
                .application_shortcuts
                .prompt
                .as_ref()
                .unwrap()
                .application,
            "desktop:org.example.Tool"
        );
        let (_, _, buttons) = shortcut_prompt_layout(&s).unwrap();
        settle_application_shortcuts(&mut s, 500_000, false);
        let (s, _) = press_in(s, buttons[2]);
        let (s, _) = press_in(s, buttons[6]);
        assert!(!owned_persistent_state(&s)
            .shortcut_repositories
            .contains_key("desktop:org.example.Tool"));
    }
}

mod desktop_shortcut_tests {
    use super::*;
    use crate::global_shortcuts::Assignment;

    fn state() -> DesktopState {
        let mut s = click_focus_state();
        s.keyboard.policy = Some(KeyboardPolicy {
            rules: "evdev".into(),
            model: "pc105".into(),
            layout: "us".into(),
            variant: String::new(),
            options: String::new(),
            ..desktop_policy().keyboard
        });
        s.keyboard.group = 0;
        s
    }
    fn key(code: u32, pressed: bool, ctrl: bool, alt: bool) -> KeyPress {
        key_press(code)
            .mods(ShortcutModifiers {
                ctrl,
                alt,
                ..Default::default()
            })
            .key_state(if pressed {
                ShortcutKeyState::Pressed
            } else {
                ShortcutKeyState::Released
            })
    }
    fn begin(s: &mut DesktopState, id: &str) {
        let action = handle_desktop_shortcut_management(s, 41, "change", id, 0);
        assert!(
            flattened(action)
                .iter()
                .all(|action| !matches!(action, DesktopAction::AnswerDesktopServiceRequest { .. })),
            "Settings must await the dialog's result, not the old binding"
        );
        assert!(generation_state(s)
            .application_shortcuts
            .prompt
            .as_ref()
            .is_some_and(|p| p.desktop.is_some()));
        settle_application_shortcuts(s, 500_000, false);
    }
    fn bind(s: &mut DesktopState, id: &str, t: &str) -> DesktopAction {
        begin(s, id);
        choose_desktop_trigger(s, t.into(), false);
        assert!(generation_state(s)
            .application_shortcuts
            .prompt
            .as_ref()
            .unwrap()
            .candidate
            .is_none());
        finish_desktop_shortcut_prompt(s, true)
    }
    fn flattened(a: DesktopAction) -> Vec<DesktopAction> {
        flatten_actions(a)
    }
    fn settings_answer(actions: &[DesktopAction]) -> serde_json::Value {
        let answers = actions
            .iter()
            .filter_map(|action| match action {
                DesktopAction::AnswerDesktopServiceRequest { request: 41, body } => {
                    Some(serde_json::from_slice::<serde_json::Value>(body).unwrap())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            answers.len(),
            1,
            "one terminal answer to the change request"
        );
        answers.into_iter().next().unwrap()
    }
    fn prompt_button(s: &mut DesktopState, operation: usize) -> DesktopAction {
        let (_, _, buttons) = shortcut_prompt_layout(s).unwrap();
        let r = buttons[operation];
        s.pointer = pt(f64::from(r.x + r.width / 2), f64::from(r.y + r.height / 2));
        shortcut_prompt_pointer(
            s,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Pressed,
        );
        shortcut_prompt_pointer(
            s,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Released,
        )
        .unwrap()
    }

    #[test]
    fn portal_reassignment_can_disable_a_desktop_binding_without_creating_a_launcher_session() {
        let mut s = state();
        bind(&mut s, "close", "CTRL+k");
        update_persistent_state(&mut s, |p| {
            p.application_shortcuts = vec![Assignment {
                application: "closed-fixture".into(),
                id: "talk".into(),
                description: "Talk".into(),
                trigger: Some("CTRL+y".into()),
                enabled: true,
                revoked: false,
            }]
        });
        let before = s.persistent_state.encode();
        let prepare = |s: &mut DesktopState| {
            let a = persistent_state(s).application_shortcuts[0].clone();
            let output_bounds = s.outputs[0];
            update_generation_state(s, |g| {
                g.application_shortcuts.prompt = Some(ShortcutPrompt {
                    application: a.application.clone(),
                    session: None,
                    output: 0,
                    output_bounds,
                    assignments: vec![a],
                    displaced: Vec::new(),
                    selected: 0,
                    capture: true,
                    message: String::new(),
                    candidate: None,
                    ready_micros: 0,
                    pressed: None,
                    desktop: None,
                    desktop_displaced: None,
                })
            });
        };
        prepare(&mut s);
        handle_key(&mut s, key(37, true, true, false), None);
        assert!(generation_state(&s)
            .application_shortcuts
            .prompt
            .as_ref()
            .unwrap()
            .candidate
            .is_some());
        prompt_button(&mut s, 5);
        assert_eq!(s.persistent_state, before);
        prompt_button(&mut s, 7);
        assert_eq!(s.persistent_state, before);
        handle_key(&mut s, key(37, false, false, false), None);
        prepare(&mut s);
        handle_key(&mut s, key(37, true, true, false), None);
        prompt_button(&mut s, 5);
        assert!(validate_private_state(&s).is_ok());
        let actions = flattened(prompt_button(&mut s, 6));
        assert!(!persistent_state(&s).desktop_shortcuts.0["close"].enabled);
        assert_eq!(
            persistent_state(&s).application_shortcuts[0]
                .trigger
                .as_deref(),
            Some("CTRL+k")
        );
        assert!(actions
            .iter()
            .any(|a| matches!(a, DesktopAction::SavePersistentState { request: Some(_) })));
        assert!(generation_state(&s)
            .application_shortcuts
            .sessions
            .is_empty());
    }

    #[test]
    fn a_rebound_close_uses_the_existing_client_request_and_frees_its_default() {
        let mut s = state();
        let target = s.focused_window.unwrap();
        bind(&mut s, "close", "CTRL+k");
        let (a, consumed) = handle_key(
            &mut s,
            key(CLOSE_WINDOW_EVDEV_CODE, true, false, true),
            None,
        );
        assert!(!consumed);
        assert_eq!(a, DesktopAction::None);
        handle_key(
            &mut s,
            key(CLOSE_WINDOW_EVDEV_CODE, false, false, false),
            None,
        );
        let (a, consumed) = handle_key(&mut s, key(37, true, true, false), None);
        assert!(consumed);
        assert_eq!(
            a,
            DesktopAction::RequestWindow {
                window: target,
                request: WindowRequest::Close
            }
        );
        let (a, consumed) = handle_key(&mut s, key(37, true, true, false), None);
        assert!(consumed);
        assert_eq!(
            a,
            DesktopAction::None,
            "a repeated down is not another close"
        );
        handle_key(&mut s, key(37, false, false, false), None);
        handle_desktop_shortcut_management(&mut s, 42, "forget", "close", 0);
        let (a, consumed) = handle_key(
            &mut s,
            key(CLOSE_WINDOW_EVDEV_CODE, true, false, true),
            None,
        );
        assert!(consumed);
        assert_eq!(
            a,
            DesktopAction::RequestWindow {
                window: target,
                request: WindowRequest::Close
            }
        );
    }

    #[test]
    fn a_launcher_binding_starts_the_registered_app_without_a_portal_session() {
        let mut s = state();
        bind(&mut s, "app/mutator", "CTRL+F9");
        assert!(generation_state(&s)
            .application_shortcuts
            .sessions
            .is_empty());
        assert!(persistent_state(&s).application_shortcuts.is_empty());
        let (a, consumed) = handle_key(&mut s, key(67, true, true, false), None);
        assert!(consumed);
        assert!(flattened(a).iter().any(|a|matches!(a,DesktopAction::LaunchApplication {application_id,..} if application_id==MUTATOR_APPLICATION_ID)));
        let (a, consumed) = handle_key(&mut s, key(67, true, true, false), None);
        assert!(consumed);
        assert_eq!(a, DesktopAction::None);
        handle_key(&mut s, key(67, false, false, false), None);
        handle_desktop_shortcut_management(&mut s, 42, "disable", "app/mutator", 0);
        let (a, consumed) = handle_key(&mut s, key(67, true, true, false), None);
        assert!(!consumed);
        assert_eq!(a, DesktopAction::None);
    }

    #[test]
    fn desktop_reassignment_and_cancellation_keep_both_offline_owners_atomic() {
        let mut s = state();
        update_persistent_state(&mut s, |p| {
            p.application_shortcuts = vec![Assignment {
                application: "closed-fixture".into(),
                id: "talk".into(),
                description: "Talk".into(),
                trigger: Some("CTRL+k".into()),
                enabled: true,
                revoked: false,
            }]
        });
        let before = s.persistent_state.encode();
        begin(&mut s, "close");
        choose_desktop_trigger(&mut s, "CTRL+k".into(), false);
        assert!(generation_state(&s)
            .application_shortcuts
            .prompt
            .as_ref()
            .unwrap()
            .candidate
            .is_some());
        choose_desktop_trigger(&mut s, "CTRL+k".into(), true);
        assert_eq!(
            s.persistent_state, before,
            "Reassign only stages the choices"
        );
        let cancelled = flattened(finish_desktop_shortcut_prompt(&mut s, false));
        let answer = settings_answer(&cancelled);
        assert!(answer["reason"].is_null());
        assert!(answer["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["id"] == "close" && row["trigger"] == "Alt+F4 (key position)" }));
        assert_eq!(s.persistent_state, before);
        begin(&mut s, "close");
        choose_desktop_trigger(&mut s, "CTRL+k".into(), true);
        let action = finish_desktop_shortcut_prompt(&mut s, true);
        assert!(!persistent_state(&s).application_shortcuts[0].enabled);
        assert!(!persistent_state(&s).application_shortcuts[0].revoked);
        assert!(persistent_state(&s).desktop_shortcuts.0["close"].enabled);
        assert!(flattened(action)
            .iter()
            .any(|a| matches!(a, DesktopAction::SavePersistentState { request: Some(_) })));
    }

    #[test]
    fn launcher_capture_cannot_displace_permanent_or_fixed_gestures() {
        for trigger in [
            "LOGO+w",
            "CTRL+ALT+F9",
            "CTRL+ALT+SHIFT+e",
            "XF86AudioRaiseVolume",
        ] {
            let mut s = state();
            let before = s.persistent_state.encode();
            begin(&mut s, "app/mutator");
            choose_desktop_trigger(&mut s, trigger.into(), true);
            assert!(
                generation_state(&s)
                    .application_shortcuts
                    .prompt
                    .as_ref()
                    .unwrap()
                    .candidate
                    .is_some(),
                "{trigger}"
            );
            finish_desktop_shortcut_prompt(&mut s, false);
            assert_eq!(s.persistent_state, before);
        }
        let mut s = state();
        update_persistent_state(&mut s, |p| {
            p.desktop_shortcuts.0 = (0..MAX_DESKTOP_BINDINGS)
                .map(|i| (format!("fixture-{i}"), DesktopChoice::default()))
                .collect()
        });
        let before = s.persistent_state.encode();
        begin(&mut s, "close");
        choose_desktop_trigger(&mut s, "CTRL+k".into(), true);
        assert_eq!(s.persistent_state, before);
        assert!(generation_state(&s)
            .application_shortcuts
            .prompt
            .as_ref()
            .unwrap()
            .candidate
            .is_some());
        assert!(
            validate_desktop_shortcuts(&s).is_ok(),
            "a rejected edit remains reloadable"
        );
        finish_desktop_shortcut_prompt(&mut s, false);
    }

    #[test]
    fn symbol_bindings_follow_the_accepted_layout_and_defaults_keep_their_positions() {
        let mut s = state();
        bind(&mut s, "close", "CTRL+y");
        let mut k = key(21, true, true, false);
        assert_eq!(effective_fixed_shortcut(&s, k), Some(FixedShortcut::Close));
        s.keyboard.policy.as_mut().unwrap().layout = "de".into();
        assert_eq!(effective_fixed_shortcut(&s, k), None);
        k.evdev_code = 44;
        assert_eq!(effective_fixed_shortcut(&s, k), Some(FixedShortcut::Close));
        k = key(TERMINAL_EVDEV_CODE, true, false, false);
        k.modifiers.logo = true;
        assert_eq!(
            effective_fixed_shortcut(&s, k),
            Some(FixedShortcut::Terminal)
        );
    }

    #[test]
    fn a_missing_launch_target_stays_visible_and_never_becomes_another_program() {
        let mut s = state();
        update_persistent_state(&mut s, |p| {
            p.desktop_shortcuts.0.insert(
                "app/absent-fixture".into(),
                DesktopChoice {
                    enabled: true,
                    trigger: Some(DesktopTrigger::Symbol {
                        trigger: "CTRL+F9".into(),
                    }),
                },
            );
        });
        let (a, consumed) = handle_key(&mut s, key(67, true, true, false), None);
        assert!(consumed);
        assert_eq!(a, DesktopAction::None);
        assert!(persistent_state(&s)
            .desktop_shortcuts
            .0
            .contains_key("app/absent-fixture"));
        assert!(generation_state(&s)
            .media_warnings
            .iter()
            .any(|w| w.lines.iter().any(|l| l.contains("absent-fixture"))));
        assert!(validate_desktop_shortcuts(&s).is_ok());
        let before = s.persistent_state.encode();
        handle_desktop_shortcut_management(&mut s, 1, "change", "app/../another", 0);
        assert_eq!(s.persistent_state, before);
    }

    #[test]
    fn desktop_binding_saves_wait_for_the_exact_receipt_and_keep_failure_visible() {
        let mut s = state();
        let actions = flattened(bind(&mut s, "close", "CTRL+k"));
        let answer = settings_answer(&actions);
        assert!(answer["reason"].is_null());
        assert!(answer["rows"].as_array().unwrap().iter().any(|row| {
            row["id"] == "close"
                && row["trigger"] == "Ctrl+k"
                && row["save_status"] == "saving"
        }), "the live binding reaches Settings in Save's answer, before the disk receipt or any query");
        let request = actions
            .iter()
            .find_map(|a| {
                if let DesktopAction::SavePersistentState { request } = a {
                    *request
                } else {
                    None
                }
            })
            .unwrap();
        let expected = s.persistent_state.encode();
        desktop_shortcut_preferences_saved(
            &mut s,
            Some(seeddesk_core::desktop_protocol::PersistentWriteId::allocate()),
            &expected,
            None,
        );
        assert_eq!(
            generation_state(&s)
                .desktop_shortcut_save
                .as_ref()
                .unwrap()
                .status,
            "saving"
        );
        desktop_shortcut_preferences_saved(
            &mut s,
            Some(request),
            &expected,
            Some("Fixture disk full"),
        );
        assert_eq!(
            generation_state(&s)
                .desktop_shortcut_save
                .as_ref()
                .unwrap()
                .status,
            "failed"
        );
        assert!(
            persistent_state(&s).desktop_shortcuts.0["close"].enabled,
            "the live choice is retained and visibly unsaved"
        );
        let actions = flattened(handle_desktop_shortcut_management(
            &mut s,
            42,
            "retry-save",
            "close",
            0,
        ));
        let request = actions
            .iter()
            .find_map(|a| {
                if let DesktopAction::SavePersistentState { request } = a {
                    *request
                } else {
                    None
                }
            })
            .unwrap();
        let expected = s.persistent_state.encode();
        desktop_shortcut_preferences_saved(&mut s, Some(request), &expected, None);
        assert_eq!(
            generation_state(&s)
                .desktop_shortcut_save
                .as_ref()
                .unwrap()
                .status,
            "saved"
        );
    }

    #[test]
    fn an_edit_cannot_overwrite_newer_bindings_and_lock_cancels_capture() {
        let mut s = state();
        begin(&mut s, "close");
        choose_desktop_trigger(&mut s, "CTRL+k".into(), false);
        update_persistent_state(&mut s, |p| {
            p.desktop_shortcuts
                .0
                .insert("files".into(), DesktopChoice::default());
        });
        let newer = s.persistent_state.encode();
        assert_eq!(
            finish_desktop_shortcut_prompt(&mut s, true),
            DesktopAction::None
        );
        assert_eq!(s.persistent_state, newer);
        lock_desktop(&mut s);
        let cancelled = flattened(settle_application_shortcuts(&mut s, 0, false));
        assert!(settings_answer(&cancelled)["reason"]
            .as_str()
            .unwrap()
            .contains("cancelled"));
        assert!(generation_state(&s).application_shortcuts.prompt.is_none());
        let (a, _) = handle_key(&mut s, key(37, true, true, false), None);
        assert!(!flattened(a).iter().any(|a| matches!(
            a,
            DesktopAction::RequestWindow { .. } | DesktopAction::LaunchApplication { .. }
        )));

        let mut s = state();
        let before = s.persistent_state.encode();
        begin(&mut s, "close");
        choose_desktop_trigger(&mut s, "CTRL+k".into(), false);
        application_shortcut_request_closed(&mut s, 42);
        assert!(generation_state(&s).application_shortcuts.prompt.is_some());
        application_shortcut_request_closed(&mut s, 41);
        assert!(generation_state(&s).application_shortcuts.prompt.is_none());
        assert_eq!(s.persistent_state, before);
        assert_eq!(
            finish_desktop_shortcut_prompt(&mut s, true),
            DesktopAction::None
        );

        for reset in [false, true] {
            begin(&mut s, "close");
            if !reset {
                s.outputs.clear();
            }
            let cancelled = flattened(settle_application_shortcuts(&mut s, 0, reset));
            assert!(settings_answer(&cancelled)["reason"]
                .as_str()
                .unwrap()
                .contains("cancelled"));
            assert!(generation_state(&s).application_shortcuts.prompt.is_none());
            assert_eq!(s.persistent_state, before);
            s = state();
        }
    }
}

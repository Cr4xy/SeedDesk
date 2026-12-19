use super::super::background_policy::BackgroundRequestScope;
use super::*;
use seeddesk_core::background_portal::{
    BackgroundCallerScope, BackgroundOwner, BackgroundProcessIdentity,
};

#[test]
fn background_catalog_validates_both_languages_and_keeps_app_text_opaque() {
    BACKGROUND_CATALOG.validate().unwrap();
    let view = application();
    let english = BACKGROUND_CATALOG
        .text(seeddesk_locale::Language::English, "Allow this time")
        .unwrap();
    let german = BACKGROUND_CATALOG
        .text(seeddesk_locale::Language::German, "Allow this time")
        .unwrap();
    assert_ne!(english, german);
    assert!(BACKGROUND_CATALOG
        .plural(
            seeddesk_locale::Language::German,
            "waiting",
            2,
            &[("count", "2")]
        )
        .unwrap()
        .contains('2'));
    assert!(background_words(&view, 2)
        .iter()
        .any(|(text, bright)| *bright
            && text == "Keep the download running while its window is closed"));
}

fn application() -> BackgroundConsentView {
    let principal = RegisteredPrincipalId::new("example.app").unwrap();
    BackgroundConsentView {
        principal: principal.clone(),
        purpose: BackgroundConsentPurpose::Application(BackgroundPrompt {
            scope: BackgroundRequestScope {
                request: 11,
                serial: 1,
                owner: BackgroundOwner {
                    principal,
                    application_instance: DesktopApplicationInstance::Launch { serial: 501 },
                    scope: BackgroundCallerScope {
                        relay: BackgroundProcessIdentity {
                            pid: 400,
                            start_ticks: 40,
                        },
                        caller: BackgroundProcessIdentity {
                            pid: 501,
                            start_ticks: 51,
                        },
                        sender: ":1.5".to_owned(),
                    },
                },
            },
            request_handle: "/request/example".to_owned(),
            reason: Some("Keep the download running while its window is closed".to_owned()),
            parent_window: String::new(),
            revision: 7,
            expires_millis: 120_000,
            startup_requested: true,
            startup_available: true,
            startup_will_disable: false,
        }),
    }
}

fn settings(enabled: bool) -> BackgroundConsentView {
    let principal = RegisteredPrincipalId::new("example.app").unwrap();
    BackgroundConsentView {
        principal: principal.clone(),
        purpose: BackgroundConsentPurpose::Settings {
            call: BackgroundSettingsCall {
                request: 21,
                admitted_millis: 50,
            },
            operation: BackgroundSettingsOperation::SetStartup {
                principal,
                expected_revision: 7,
                enabled,
            },
        },
    }
}

fn bounds(width: i32, height: i32) -> Rect {
    Rect {
        x: -width,
        y: 10,
        width,
        height,
    }
}

fn layout(view: BackgroundConsentView) -> BackgroundConsentLayout {
    background_layout_for_view(0, bounds(1280, 800), view, 0, 0)
}

fn answer(
    layout: &BackgroundConsentLayout,
    choice: BackgroundConsentChoice,
) -> &BackgroundConsentButton {
    layout
        .buttons
        .iter()
        .find(|button| button.target == BackgroundConsentTarget::Answer(choice))
        .unwrap()
}

fn centre(rectangle: Rect) -> Point {
    Point {
        x: f64::from(rectangle.x + rectangle.width / 2),
        y: f64::from(rectangle.y + rectangle.height / 2),
    }
}

#[test]
fn background_labels_make_startup_explicit_and_settings_separate() {
    let mut view = application();
    for choice in [
        BackgroundConsentChoice::AllowOnce,
        BackgroundConsentChoice::RememberAllow,
    ] {
        assert!(background_choice_label(&view, choice).contains("enable login startup"));
    }
    assert!(!background_choices(&view).contains(&BackgroundConsentChoice::ConfirmChange));
    let BackgroundConsentPurpose::Application(prompt) = &mut view.purpose else {
        unreachable!()
    };
    prompt.startup_available = false;
    assert_eq!(
        background_choice_label(&view, BackgroundConsentChoice::AllowOnce),
        "Allow this time"
    );
    let words = background_words(&view, 0)
        .into_iter()
        .map(|(word, _)| word)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(words.contains("will not be enabled"));
    assert!(words.contains("allowed independently"));
    assert!(!words.contains("separate instance"));
    let BackgroundConsentPurpose::Application(prompt) = &mut view.purpose else {
        unreachable!()
    };
    prompt.startup_will_disable = true;
    assert!(background_words(&view, 0)
        .iter()
        .any(|(text, _)| text.contains("will disable")));
    assert_eq!(
        background_choice_label(&settings(true), BackgroundConsentChoice::ConfirmChange),
        "Start a separate instance at next login"
    );
    assert_eq!(
        background_choices(&settings(true)),
        &[
            BackgroundConsentChoice::CancelChange,
            BackgroundConsentChoice::ConfirmChange
        ]
    );
}

#[test]
fn a_background_press_rejects_every_changed_scope_revision_deadline_or_target() {
    let view = application();
    let original = layout(view.clone());
    let target = answer(&original, BackgroundConsentChoice::AllowOnce);
    let held = HeldBackgroundAnswer {
        target: target.target,
        rectangle: target.rectangle,
        view: view.clone(),
    };
    let pointer = centre(target.rectangle);
    assert!(background_held_is_current(&held, &original, pointer));
    let mut changes = Vec::new();
    for change in 0..12 {
        let mut view = view.clone();
        let BackgroundConsentPurpose::Application(prompt) = &mut view.purpose else {
            unreachable!()
        };
        match change {
            0 => prompt.scope.request += 1,
            1 => prompt.scope.serial += 1,
            2 => prompt.scope.owner.scope.relay.start_ticks += 1,
            3 => prompt.scope.owner.scope.caller.start_ticks += 1,
            4 => prompt.scope.owner.scope.sender = ":1.6".to_owned(),
            5 => prompt.revision += 1,
            6 => prompt.expires_millis += 1,
            7 => prompt.reason = Some("Changed reason".to_owned()),
            8 => prompt.startup_available = false,
            9 => prompt.startup_requested = false,
            10 => prompt.startup_will_disable = true,
            _ => view.principal = RegisteredPrincipalId::new("other.app").unwrap(),
        }
        changes.push(view);
    }
    for view in changes {
        assert!(!background_held_is_current(&held, &layout(view), pointer));
    }
    let mut moved = original.clone();
    moved
        .buttons
        .iter_mut()
        .for_each(|button| button.rectangle.x += 1);
    assert!(!background_held_is_current(&held, &moved, pointer));
    assert!(!background_held_is_current(
        &held,
        &original,
        centre(answer(&original, BackgroundConsentChoice::RememberAllow).rectangle)
    ));
}

#[test]
fn a_settings_background_press_retains_the_call_and_exact_operation() {
    let view = settings(true);
    let original = layout(view.clone());
    let target = answer(&original, BackgroundConsentChoice::ConfirmChange);
    let held = HeldBackgroundAnswer {
        target: target.target,
        rectangle: target.rectangle,
        view: view.clone(),
    };
    let pointer = centre(target.rectangle);
    assert!(background_held_is_current(&held, &original, pointer));
    for change in 0..4 {
        let mut view = view.clone();
        let BackgroundConsentPurpose::Settings { call, operation } = &mut view.purpose else {
            unreachable!()
        };
        match change {
            0 => call.request += 1,
            1 => call.admitted_millis += 1,
            2 => {
                *operation = BackgroundSettingsOperation::RemoveStartup {
                    principal: view.principal.clone(),
                    expected_revision: 7,
                }
            }
            _ => {
                *operation = BackgroundSettingsOperation::SetStartup {
                    principal: view.principal.clone(),
                    expected_revision: 8,
                    enabled: true,
                }
            }
        }
        assert!(!background_held_is_current(&held, &layout(view), pointer));
    }
}

#[test]
fn background_consent_wraps_and_scrolls_every_answer_on_small_outputs() {
    let mut view = application();
    let reason = "x".repeat(256);
    let BackgroundConsentPurpose::Application(prompt) = &mut view.purpose else {
        unreachable!()
    };
    prompt.reason = Some(reason.clone());
    for bounds in [bounds(640, 480), bounds(320, 240), bounds(1280, 800)] {
        let mut scroll = 0;
        let mut reached = Vec::new();
        loop {
            let layout = background_layout_for_view(0, bounds, view.clone(), 2, scroll);
            assert!(fully_inside(layout.panel, bounds));
            assert!(fully_inside(layout.explanation, layout.panel));
            for button in &layout.buttons {
                assert!(fully_inside(button.rectangle, layout.panel));
                if let BackgroundConsentTarget::Answer(choice) = button.target {
                    assert!(fully_inside(button.rectangle, layout.explanation));
                    // Wrapping never drops the startup wording or substitutes
                    // ellipsis for any part of an authorization label.
                    let painted = button.lines.join("");
                    let label = background_choice_label(&view, choice).replace(' ', "");
                    assert_eq!(painted.replace(' ', ""), label);
                    if !reached.contains(&choice) {
                        reached.push(choice);
                    }
                }
            }
            let reason_rows = layout
                .lines
                .iter()
                .filter(|line| line.bright && line.text.chars().all(|c| c == 'x'))
                .map(|line| line.text.as_str())
                .collect::<String>();
            assert_eq!(reason_rows, reason);
            if layout.scroll == layout.max_scroll {
                break;
            }
            assert!(layout
                .buttons
                .iter()
                .any(|button| button.target == BackgroundConsentTarget::ScrollDown));
            scroll = (layout.scroll + layout.scroll_step).min(layout.max_scroll);
        }
        for choice in background_choices(&view) {
            assert!(reached.contains(choice), "{bounds:?}: missing {choice:?}");
        }
    }
}

#[test]
fn scrolling_background_consent_retires_the_press_and_preserves_the_view() {
    let view = application();
    let output = bounds(640, 480);
    let layout = background_layout_for_view(0, output, view.clone(), 0, 0);
    BACKGROUND_PRESENTATION.with(|slot| *slot.borrow_mut() = Some((view.clone(), output, 0)));
    let target = layout.buttons.first().unwrap();
    BACKGROUND_HELD.with(|slot| {
        *slot.borrow_mut() = Some(HeldBackgroundAnswer {
            view: view.clone(),
            target: target.target,
            rectangle: target.rectangle,
        })
    });
    background_scroll_layout(&layout, 1);
    assert!(BACKGROUND_HELD.with(|slot| slot.borrow().is_none()));
    BACKGROUND_PRESENTATION.with(|slot| {
        let saved = slot.borrow();
        let (shown, bounds, scroll) = saved.as_ref().unwrap();
        assert_eq!(shown, &view);
        assert_eq!(*bounds, output);
        assert_eq!(*scroll, layout.scroll_step.min(layout.max_scroll));
    });
    let mut replacement = application();
    let BackgroundConsentPurpose::Application(prompt) = &mut replacement.purpose else {
        unreachable!()
    };
    prompt.scope.serial += 1;
    BACKGROUND_PRESENTATION
        .with(|slot| *slot.borrow_mut() = Some((replacement.clone(), output, 0)));
    // A delayed scroll for an older view cannot move the replacement panel.
    background_scroll_layout(&layout, 1);
    assert!(BACKGROUND_PRESENTATION.with(|slot| slot
        .borrow()
        .as_ref()
        .is_some_and(|(view, _, scroll)| view == &replacement && *scroll == 0)));
    BACKGROUND_PRESENTATION.with(|slot| *slot.borrow_mut() = None);
}

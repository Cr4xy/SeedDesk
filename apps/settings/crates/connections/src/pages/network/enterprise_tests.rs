//! Disposable D-Bus and libnm integration checks; no host bus or network is used.
#[allow(unused_imports)]
use crate::pages::network::enterprise::MethodPresentation as _;
#[allow(unused_imports)]
use crate::pages::network::model::{
    DevicePresentation as _, KindPresentation as _, NetworkPresentation as _,
    ReachPresentation as _, SecurityPresentation as _, StatePresentation as _,
};
use crate::pages::network::{
    client::Command,
    enterprise::{Method, Secret, Trust},
    enterprise_client::{Event, SavedEdit},
    enterprise_custody::Outcome,
    fixture::enterprise_window,
    nm,
};
use seeddesk_app_network_manager::test_support::*;
use seeddesk_app_services::dbus::{Connection, Message, Value};
use seeddesk_settings_ui::test_support::Frame;
use std::time::Duration;

#[derive(Clone, Copy)]
enum CleanupReason {
    Cancelled,
    TimedOut,
    CredentialsNeeded,
}

#[test]
fn enterprise_ui_changes_fields_by_method_asks_file_explorer_and_hides_secrets() {
    use crate::pages::network::app::{Key, Target};
    use crate::pages::network::enterprise_ui::Control;
    use seeddesk_app_services::file_question::{stand_in, Answer, Question};
    let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::<Question>::new()));
    let kept = std::rc::Rc::clone(&asked);
    let _explorer = stand_in::answering(move |question| {
        kept.borrow_mut().push(question.clone());
        None
    });
    let mut app = enterprise_window();
    assert!(app.outbox.is_empty());
    app.activate(Target::Enterprise(Control::Method));
    assert_eq!(
        app.enterprise.as_ref().unwrap().config.method,
        Some(Method::Peap)
    );
    app.activate(Target::Enterprise(Control::Inner));
    app.activate(Target::Enterprise(Control::Identity));
    app.key(
        Key::Character,
        Default::default(),
        Some("account@example.test"),
    );
    app.activate(Target::Enterprise(Control::Next));
    app.activate(Target::Enterprise(Control::Trust));
    app.activate(Target::Enterprise(Control::Ca));
    assert!(app.asking(), "File Explorer asks which certificate");
    let question = asked
        .borrow()
        .last()
        .cloned()
        .expect("File Explorer was asked");
    assert_eq!(
        question.heading(),
        "Choose the organisation's CA certificate"
    );
    assert_eq!(question.verb(), "Use this file");
    app.key(Key::Escape, Default::default(), None);
    assert!(app.asking(), "the sheet waits for File Explorer's answer");
    assert!(stand_in::answer_waiting(Answer::Files {
        files: vec!["/etc/ssl/organisation.pem".into()],
        replace: Vec::new(),
        filter: 0,
    }));
    app.enterprise_tick_at(seeddesk_ui::clock::behaviour());
    assert!(!app.asking());
    assert_eq!(
        app.enterprise.as_ref().unwrap().config.ca,
        "/etc/ssl/organisation.pem"
    );
    app.activate(Target::Enterprise(Control::Trust));
    app.activate(Target::Enterprise(Control::Domain));
    app.pasted("radius.example.test");
    app.activate(Target::Enterprise(Control::Next));
    app.activate(Target::Enterprise(Control::Password));
    app.pasted("unique-secret-to-redact");
    let payload = crate::pages::network::inspect::inventory(&app, 256);
    let json = serde_json::to_string(&payload).unwrap();
    assert!(!json.contains("unique-secret-to-redact"));
    assert!(json.contains("Account password"));
    app.activate(Target::Enterprise(Control::Submit));
    assert_eq!(app.outbox.len(), 1);
    let (token, operation) = match &app.outbox[0].command {
        Command::Enterprise {
            token,
            custody: Some(custody),
            ..
        } => (*token, custody.operation.clone()),
        _ => panic!("the admitted enterprise save"),
    };
    assert_eq!(operation.token, token);
    assert_eq!(operation.owner, app.machine.manager_owner);
    assert!(app.enterprise.as_ref().unwrap().pending);
    assert_eq!(
        app.enterprise.as_ref().unwrap().fields[3].text(),
        "unique-secret-to-redact"
    );
    assert!(!format!("{:?}", app.outbox).contains("unique-secret-to-redact"));
    app.activate(Target::Enterprise(Control::Cancel));
    assert!(app.enterprise.is_none());
    assert!(operation.cancelled());
    assert!(matches!(
        app.outbox[1].command,
        Command::CancelEnterprise { token: cancelled } if cancelled == token
    ));
    app.enterprise_event(Event::Finished {
        token,
        result: Ok("/active/1".into()),
    });
    assert!(
        app.enterprise.is_none(),
        "a late result cannot reopen a cancelled form"
    );
    assert!(
        !operation.settled(),
        "the stop still needs its own terminal receipt"
    );
    assert!(operation.settle(Outcome::Cancelled));
    app.enterprise_custody_poll();
    assert!(app.enterprise_operation.is_none());

    let mut app = enterprise_window();
    for _ in 0..3 {
        app.activate(Target::Enterprise(Control::Method));
    }
    let editor = app.enterprise.as_ref().unwrap();
    assert_eq!(editor.config.method, Some(Method::Tls));
    let layout = editor.layout(
        &app.text,
        crate::pages::network::geom::Rect::new(0, 0, 720, 440),
    );
    assert!(!layout
        .rows
        .iter()
        .any(|r| matches!(r.control, Control::Inner | Control::Anonymous)));
    app.activate(Target::Enterprise(Control::Next));
    app.activate(Target::Enterprise(Control::Next));
    let editor = app.enterprise.as_ref().unwrap();
    let layout = editor.layout(
        &app.text,
        crate::pages::network::geom::Rect::new(0, 0, 720, 440),
    );
    for control in [
        Control::ClientCert,
        Control::PrivateKey,
        Control::KeyKind,
        Control::Password,
    ] {
        assert!(layout.rows.iter().any(|r| r.control == control));
    }
    assert!(layout
        .rows
        .iter()
        .all(|r| r.area.bottom() < layout.frame.buttons[0].y));
}

#[test]
fn saved_enterprise_selection_reuses_profile_and_edit_targets_its_exact_path() {
    use crate::pages::network::app::Target;
    let mut app = crate::pages::network::app::App::for_test();
    let mut machine = crate::pages::network::fixture::described();
    let network = &mut machine.devices[0].networks[1];
    network.security = crate::pages::network::model::Security::Enterprise;
    network.saved = Some(crate::pages::network::model::Saved {
        path: PROFILE.into(),
        kind: "802-11-wireless".into(),
        id: "My university account".into(),
        key_management: "wpa-eap".into(),
        ..Default::default()
    });
    app.describe(machine, 0);
    app.activate(Target::Network(1));
    assert!(app.enterprise.is_none());
    assert!(
        matches!(&app.outbox[0].command,Command::Connect {profile,..} if profile.path==PROFILE)
    );
    app.activate(Target::EditEnterprise(1));
    assert!(app.enterprise.is_some());
    assert!(
        matches!(&app.outbox[1].command,Command::LoadEnterprise {connection,..} if connection==PROFILE)
    );
}

#[test]
fn ui_failure_service_loss_and_a_different_active_profile_do_not_claim_success_or_stick() {
    use crate::pages::network::enterprise_client::Event;
    let mut app = enterprise_window();
    {
        let e = app.enterprise.as_mut().unwrap();
        e.pending = true;
        e.fields[3].set("secret");
    }
    app.enterprise_event(Event::Finished {
        token: 1,
        result: Err("Authorization was refused".into()),
    });
    let e = app.enterprise.as_ref().unwrap();
    assert!(!e.pending);
    assert_eq!(e.fields[3].text(), "secret");
    assert!(e.note.contains("refused"));
    {
        let e = app.enterprise.as_mut().unwrap();
        e.pending = true;
    }
    app.enterprise_event(Event::Finished {
        token: 1,
        result: Ok("/active/our_attempt".into()),
    });
    app.describe(crate::pages::network::fixture::described(), 1);
    assert!(
        app.enterprise.as_ref().unwrap().pending,
        "a different active profile is not our success"
    );
    app.gone("service stopped");
    assert!(!app.enterprise.as_ref().unwrap().pending);
    assert!(app.enterprise.as_ref().unwrap().blocked);
}

#[test]
fn setup_layout_and_masking_remain_correct_at_the_minimum_window_size() {
    use crate::pages::network::enterprise_ui::Control;
    let mut app = enterprise_window();
    app.resize(720, 440);
    let window = crate::pages::network::geom::Rect::new(0, 0, 720, 440);
    let mut steady = None;
    for method in [Method::Peap, Method::Ttls, Method::Tls] {
        for page in 0..3 {
            let editor = app.enterprise.as_mut().unwrap();
            editor.config.method = Some(method);
            editor.page = page;
            editor.pending = page == 2;
            editor.note = if page == 1 {
                "NetworkManager refused the enterprise connection. Check the method, credentials, certificate files and server domain, then retry. If the profile changed elsewhere, close this form and choose Edit again.".into()
            } else {
                String::new().into()
            };
            let layout = editor.layout(&app.text, window);
            let frame = &layout.frame;
            assert_eq!(window.intersect(frame.panel), frame.panel);
            for row in &layout.rows {
                assert_eq!(
                    editor.target(
                        &app.text,
                        window,
                        f64::from(row.area.x + 1),
                        f64::from(row.area.y + 1)
                    ),
                    Some(row.control)
                );
                assert!(row.caption.right() <= row.area.x);
                assert!(row.area.x >= frame.panel.x && row.area.right() <= frame.panel.right());
                assert!(frame.content.y <= row.area.y);
                assert!(row.area.bottom() <= frame.content.bottom());
            }
            assert!(frame.note.bottom() <= frame.content.y);
            assert!(frame.content.bottom() <= frame.buttons[0].y);
            assert!(
                frame
                    .lines
                    .iter()
                    .all(|(_, line)| line != seeddesk_app_widgets::dialog::MORE_HINT),
                "the guide is read whole"
            );
            assert_eq!(
                *steady.get_or_insert((frame.panel, frame.buttons.clone())),
                (frame.panel, frame.buttons.clone()),
                "one size on every page, whatever the note says, and the answers stay put"
            );
        }
    }
    {
        let e = app.enterprise.as_mut().unwrap();
        e.pending = false;
        e.config.method = Some(Method::Peap);
        e.focused = Some(Control::Password);
        e.fields[3].set("secret-one");
    }
    let render = |app: &crate::pages::network::app::App| {
        Frame::render(720, 440, 1, |canvas| app.draw(canvas))
    };
    let first = render(&app).bytes;
    app.enterprise.as_mut().unwrap().fields[3].set("secret-two");
    assert_eq!(
        first,
        render(&app).bytes,
        "masked passwords with equal lengths paint identically"
    );
    // Each page of the panel, kept as a picture for reviewing it without host
    // networking when `SEEDDESK_APP_FRAME_DIR` asks for pictures.
    for page in 0..3 {
        let e = app.enterprise.as_mut().unwrap();
        e.page = page;
        e.config = config(Method::Tls, None);
        e.fields[0].set("account@example.test");
        e.fields[2].set("radius.example.test");
        e.fields[3].set("");
        e.note="Use the settings supplied by your organisation. Certificate and server-name verification are required.".into();
        render(&app).keep(seeddesk_app_media::frame_png::keep);
    }
}

#[test]
fn the_sheet_reads_out_its_page_and_walks_them_with_back_and_next() {
    use crate::pages::network::app::Target;
    use crate::pages::network::enterprise_ui::Control;
    let mut app = enterprise_window();
    app.resize(720, 440);
    let window = crate::pages::network::geom::Rect::new(0, 0, 720, 440);
    let answer = |app: &crate::pages::network::app::App, control: Control| {
        let layout = app.enterprise.as_ref().unwrap().layout(&app.text, window);
        let index = layout
            .answers
            .iter()
            .position(|answer| *answer == control)
            .expect("the answer stands on the sheet");
        layout.frame.buttons[index]
    };
    let enabled = |app: &crate::pages::network::app::App, control| {
        app.enterprise
            .as_ref()
            .unwrap()
            .enabled_at(control, std::time::Instant::now())
    };
    assert!(
        !enabled(&app, Control::Back),
        "nothing before the first page"
    );
    let next = answer(&app, Control::Next);
    for page in 1..3 {
        let (x, y) = next.middle();
        assert_eq!(app.target_at(x, y), Some(Target::Enterprise(Control::Next)));
        app.activate(Target::Enterprise(Control::Next));
        assert_eq!(app.enterprise.as_ref().unwrap().page, page);
        assert!(enabled(&app, Control::Back));
    }
    assert_eq!(
        answer(&app, Control::Submit),
        next,
        "the last page saves and connects where Next stood"
    );
    let inspected = |app: &crate::pages::network::app::App, x: f64, y: f64| {
        crate::pages::network::inspect::payload(app, x, y)
            .map(|payload| {
                payload
                    .nodes
                    .iter()
                    .map(|node| (node.label.clone(), node.role))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let editor = app.enterprise.as_ref().unwrap();
    let layout = editor.layout(&app.text, window);
    let (x, y) = layout.frame.page.middle();
    assert!(inspected(&app, x, y).contains(&("Step 3 of 3".to_owned(), "text")));
    let (x, y) = layout.frame.buttons[1].middle();
    assert!(inspected(&app, x, y).contains(&("Back".to_owned(), "button")));
    app.enterprise.as_mut().unwrap().note = "Connecting…".into();
    let editor = app.enterprise.as_ref().unwrap();
    let (x, y) = editor.layout(&app.text, window).frame.note_lines[0]
        .0
        .middle();
    assert!(inspected(&app, x, y).contains(&("Connecting…".to_owned(), "status")));
    app.activate(Target::Enterprise(Control::Back));
    assert_eq!(app.enterprise.as_ref().unwrap().page, 1);
}

#[test]
fn cooling_controls_and_timeout_cancellation_are_explicit() {
    use crate::pages::network::enterprise_ui::Control;
    let mut app = enterprise_window();
    let start = std::time::Instant::now();
    let editor = app.enterprise.as_mut().unwrap();
    editor.finish_at("Check the supplied settings.", start);
    let before_ready = start + Duration::from_millis(499);
    assert!(!editor.enabled_at(Control::Submit, before_ready));
    assert!(editor.enabled_at(Control::Cancel, before_ready));
    let ready = start + Duration::from_millis(500);
    app.enterprise_tick_at(ready);
    assert!(!app.enterprise.as_ref().unwrap().cooling);
    assert!(app
        .enterprise
        .as_ref()
        .unwrap()
        .enabled_at(Control::Submit, ready));
    let editor = app.enterprise.as_mut().unwrap();
    editor.pending = true;
    editor.submitted = Some(ready);
    app.enterprise_tick_at(ready + Duration::from_secs(89));
    assert!(app.enterprise.as_ref().unwrap().pending);
    app.enterprise_tick_at(ready + Duration::from_secs(90));
    assert!(!app.enterprise.as_ref().unwrap().pending);
    assert!(matches!(
        app.outbox.last().unwrap().command,
        Command::CancelEnterprise { token: 1 }
    ));
}

#[test]
fn enterprise_submission_keeps_file_checks_off_the_window_and_retains_failed_input() {
    use crate::pages::network::{app::Target, enterprise_ui::Control};
    let mut app = enterprise_window();
    let editor = app.enterprise.as_mut().unwrap();
    editor.config = config(Method::Peap, Some(0));
    editor.config.trust = Trust::File;
    editor.config.ca = "/missing-seeddesk-enterprise-certificate/ca.pem".into();
    editor.fields[0].set("person@example.test");
    editor.fields[2].set("radius.example.test");
    editor.fields[3].set("retained-password");
    let opening_token = editor.token;
    app.activate(Target::Enterprise(Control::Submit));
    assert_eq!(
        app.outbox.len(),
        1,
        "only the worker checks whether the file exists"
    );
    assert!(app.enterprise.as_ref().unwrap().pending);
    let (token, operation) = match &app.outbox[0].command {
        Command::Enterprise {
            token,
            custody: Some(custody),
            ..
        } => (*token, custody.operation.clone()),
        _ => panic!("the admitted enterprise save"),
    };
    assert_ne!(token, opening_token, "submission is a new attempt");
    assert_eq!(operation.token, token);
    assert_eq!(operation.owner, app.machine.manager_owner);
    app.enterprise_event(Event::Finished {
        token: opening_token,
        result: Err("An earlier attempt failed.".into()),
    });
    assert!(app.enterprise.as_ref().unwrap().pending);
    let failure =
        seeddesk_locale::message_value::deferred("Choose a readable CA certificate file.", &[]);
    assert!(operation.settle(Outcome::Failed(failure.clone())));
    app.enterprise_event(Event::Finished {
        token,
        result: Err(failure),
    });
    app.enterprise_custody_poll();
    assert!(app.enterprise_operation.is_none());
    let editor = app.enterprise.as_ref().unwrap();
    assert!(!editor.pending);
    assert_eq!(editor.fields[3].text(), "retained-password");
    assert_eq!(
        editor.config.ca,
        "/missing-seeddesk-enterprise-certificate/ca.pem"
    );
    assert!(editor.note.contains("readable CA"));
    app.activate(Target::Enterprise(Control::Cancel));
    app.enterprise_event(Event::Finished {
        token,
        result: Ok("/active".into()),
    });
    assert!(app.enterprise.is_none());
    let mut pure = config(Method::Peap, Some(0));
    pure.trust = Trust::File;
    pure.ca = "relative.pem".into();
    assert!(pure
        .validate_submission(&Secret("password".into()))
        .is_err());
    pure.ca = "/absolute\0.pem".into();
    assert!(pure
        .validate_submission(&Secret("password".into()))
        .is_err());
    pure.ca = "/missing-seeddesk-enterprise-certificate/ca.pem".into();
    assert!(pure.validate_submission(&Secret::default()).is_err());
    assert!(pure.validate_submission(&Secret("password".into())).is_ok());
    assert!(pure.section(&Secret("password".into())).is_err());
}

fn held_enterprise_cleanup(reason: CleanupReason, succeeds: bool) {
    use crate::pages::network::{app::App, configuration_app::CloseState};

    let mut fixture = Fixture::new();
    let (cmd, operation) = admitted(&mut fixture, config(Method::Peap, Some(0)));
    succeeded(&fixture.execute(&cmd));
    let receipt = operation.receipt().unwrap();
    let expected = match reason {
        CleanupReason::Cancelled => {
            operation.cancel();
            Outcome::Cancelled
        }
        CleanupReason::TimedOut => {
            fixture.expire_custody();
            Outcome::Failed(seeddesk_locale::message_value::deferred(
                "The connection timed out. Check the supplied settings and retry.",
                &[],
            ))
        }
        CleanupReason::CredentialsNeeded => {
            fixture.require_credentials(PROFILE);
            Outcome::Failed(seeddesk_locale::message_value::deferred("NetworkManager needs new enterprise credentials. Choose Edit beside that saved network, enter credentials, and save and connect again.", &[]))
        }
    };
    fixture.scenario("hold-deactivate");
    let mut control = Connection::connect(&fixture.directory.join("bus")).unwrap();
    let mut app = App::for_test();
    app.enterprise_operation = Some(operation.clone());
    let client = &mut fixture.client;
    let (outcome_while_held, close_while_held) = std::thread::scope(|scope| {
        let polling = scope.spawn(|| client.poll_enterprise());
        // The fixture acknowledges this only after receiving the real
        // DeactivateConnection. No sleep or scheduling assumption is needed.
        control
            .call(
                Message::call(
                    nm::SERVICE,
                    "/fixture",
                    "org.seeddesk.NetworkFixture",
                    "WaitDeactivation",
                    vec![],
                ),
                &mut seeddesk_app_services::dbus::NoCalls,
            )
            .unwrap();
        let held = (operation.outcome(), app.legacy_close_state());
        control
            .call(
                Message::call(
                    nm::SERVICE,
                    "/fixture",
                    "org.seeddesk.NetworkFixture",
                    "ReleaseDeactivation",
                    vec![Value::Bool(succeeds)],
                ),
                &mut seeddesk_app_services::dbus::NoCalls,
            )
            .unwrap();
        polling.join().unwrap().unwrap();
        held
    });
    assert_eq!(outcome_while_held, None, "cleanup has not answered yet");
    assert_eq!(close_while_held, CloseState::Pending);
    assert!(!fixture.client.holds_custody());
    assert_eq!(operation.receipt(), Some(receipt));
    if succeeds {
        assert_eq!(operation.outcome(), Some(expected));
    } else {
        assert!(matches!(operation.outcome(), Some(Outcome::Uncertain(_))));
    }
    assert_eq!(app.legacy_close_state(), CloseState::Clean);
    assert_eq!(
        fixture
            .calls()
            .iter()
            .filter(|call| *call == "DeactivateConnection")
            .count(),
        1
    );
}

#[test]
fn enterprise_cleanup_keeps_close_pending_until_deactivation_answers() {
    for reason in [
        CleanupReason::Cancelled,
        CleanupReason::TimedOut,
        CleanupReason::CredentialsNeeded,
    ] {
        held_enterprise_cleanup(reason, true);
    }
}

#[test]
fn failed_enterprise_cleanup_is_uncertain_and_keeps_its_receipt() {
    for reason in [
        CleanupReason::Cancelled,
        CleanupReason::TimedOut,
        CleanupReason::CredentialsNeeded,
    ] {
        held_enterprise_cleanup(reason, false);
    }
}

#[test]
fn a_success_seen_while_the_pointer_holds_the_list_ends_the_attempt_and_its_deadline() {
    use crate::pages::network::enterprise_client::Event;
    let mut app = enterprise_window();
    app.resize(
        crate::pages::network::theme::INITIAL_WIDTH,
        crate::pages::network::theme::INITIAL_HEIGHT,
    );
    let token = app.enterprise.as_ref().unwrap().token;
    app.enterprise.as_mut().unwrap().pending = true;
    app.enterprise_event(Event::Finished {
        token,
        result: Ok("/active/campus".into()),
    });
    let started = app.enterprise.as_ref().unwrap().submitted.unwrap();
    // The pointer rests over the page, which holds its rows where they are.
    app.pointer_moved(5.0, 5.0);
    let mut machine = crate::pages::network::fixture::described();
    machine.devices[0].networks[1].security = crate::pages::network::model::Security::Enterprise;
    machine.devices[0].active.as_mut().unwrap().path = "/active/campus".into();
    machine.activations.push("/active/campus".into());
    app.absorb(machine, 0, started + Duration::from_secs(1));
    let editor = app.enterprise.as_ref().unwrap();
    assert!(editor.note.contains("Connected"));
    assert!(editor.submitted.is_none(), "the deadline is gone");
    app.enterprise_tick_at(started + Duration::from_secs(91));
    app.absorb(
        crate::pages::network::fixture::described(),
        0,
        started + Duration::from_secs(92),
    );
    assert!(
        !app.outbox
            .iter()
            .any(|order| matches!(order.command, Command::CancelEnterprise { .. })),
        "a connection that succeeded is never timed out"
    );
}

#[test]
fn every_submission_is_its_own_attempt() {
    use crate::pages::network::app::Target;
    use crate::pages::network::enterprise_client::Event;
    use crate::pages::network::enterprise_ui::Control;
    let mut app = enterprise_window();
    let ready = |app: &mut crate::pages::network::app::App| {
        let editor = app.enterprise.as_mut().unwrap();
        editor.config = config(Method::Peap, Some(0));
        editor.fields[0].set("account@example.test");
        editor.fields[2].set("radius.example.test");
        editor.fields[3].set("password");
        editor.cooling = false;
        editor.available_at = std::time::Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap();
    };
    ready(&mut app);
    app.activate(Target::Enterprise(Control::Submit));
    let first = app.enterprise.as_ref().unwrap().token;
    assert!(app.enterprise_operation.is_some());
    app.enterprise_event(Event::Finished {
        token: first,
        result: Err("refused".into()),
    });
    // The network thread settles a refused save before it says so.
    app.enterprise_operation
        .as_ref()
        .unwrap()
        .settle(Outcome::Failed("refused".into()));
    ready(&mut app);
    app.activate(Target::Enterprise(Control::Submit));
    let second = app.enterprise.as_ref().unwrap().token;
    assert!(second > first);
    assert!(matches!(
        app.outbox.last().unwrap().command,
        Command::Enterprise { token, .. } if token == second
    ));
    app.enterprise_event(Event::Finished {
        token: first,
        result: Ok("/active/late".into()),
    });
    app.enterprise_event(Event::Saved {
        token: first,
        saved: SavedEdit {
            path: "/late".into(),
            version: 3,
            settings: Value::empty_options(),
        },
    });
    let editor = app.enterprise.as_ref().unwrap();
    assert!(
        editor.active.is_none(),
        "a late receipt of the first attempt"
    );
    assert!(editor.saved.is_none());
    assert!(editor.pending);
}

#[test]
fn a_typed_enterprise_password_can_be_looked_at_and_is_covered_again_on_its_own() {
    use crate::pages::network::{app::Target, enterprise_ui::Control};
    use seeddesk_app_drawing::shown_text;
    let mut app = enterprise_window();
    let editor = app.enterprise.as_mut().unwrap();
    editor.config.method = Some(Method::Peap);
    editor.page = 2;
    editor.fields[3].set("typed-enterprise-secret");
    let (width, height) = app.size();
    let window = crate::pages::network::geom::Rect::new(0, 0, width, height);
    let place = |app: &crate::pages::network::app::App| {
        let editor = app.enterprise.as_ref().unwrap();
        let rows = editor.layout(&app.text, window).rows;
        let row = rows.into_iter().find(|r| r.control == Control::Reveal);
        let row = row.expect("the button beside the password");
        (row.area, row.value)
    };
    let shown = |app: &crate::pages::network::app::App| {
        !app.enterprise.as_ref().unwrap().fields[3].is_secret()
    };
    assert!(!shown(&app));
    let (area, face) = place(&app);
    assert_eq!(face, "Show");
    let at = (f64::from(area.centre_x()), f64::from(area.centre_y()));
    app.pressed(at.0, at.1);
    app.released(at.0, at.1);
    assert!(shown(&app));
    assert_eq!(place(&app), (area, "Hide".to_owned()), "nothing moves");
    let (_, recorded) = shown_text::recording(Vec::new(), (1, (width, height)), || {
        Frame::render(width, height, 1, |canvas| app.draw(canvas))
            .keep(seeddesk_app_media::frame_png::keep);
    });
    assert!(!recorded
        .lines()
        .iter()
        .any(|line| line.text.contains("typed-enterprise-secret")));
    let inventory = crate::pages::network::inspect::inventory(&app, 256);
    let json = serde_json::to_string(&inventory).unwrap();
    assert!(!json.contains("typed-enterprise-secret"));
    assert!(json.contains("Hide · Account password"));

    // Leaving the page, and a credential of another kind, cover it again.
    app.page_hidden();
    assert!(!shown(&app));
    assert_eq!(
        app.enterprise.as_ref().unwrap().fields[3].text(),
        "typed-enterprise-secret"
    );
    app.activate(Target::Enterprise(Control::Reveal));
    assert!(shown(&app));
    let editor = app.enterprise.as_mut().unwrap();
    editor.page = 0;
    app.activate(Target::Enterprise(Control::Method));
    assert!(!shown(&app));
    assert!(app.enterprise.as_ref().unwrap().fields[3].is_empty());
}

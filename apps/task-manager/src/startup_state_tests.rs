use super::*;
use crate::test_support::{empty_app, open_window, process, unmeasured_app, unmeasured_reader};
use crate::worker::{self, Outside};
use seeddesk_app_window::shell::{calloop::channel, Application as _};

fn known_machines() -> Vec<String> {
    vec!["builder".to_owned(), "nas".to_owned()]
}

fn only_nas() -> Vec<String> {
    vec!["nas".to_owned()]
}

fn take_submitted_sample(
    window: &mut seeddesk_app_window::shell::test::TestWindow<crate::TaskManager>,
) -> worker::SampleRequest {
    let position = window
        .app()
        .submitted
        .iter()
        .position(|job| matches!(job, worker::Job::Sample(_)))
        .expect("a sample job was submitted");
    let worker::Job::Sample(request) = window.app_mut().submitted.remove(position) else {
        unreachable!();
    };
    request
}

fn initial_sample_with_machines(
    request: worker::SampleRequest,
    load: fn() -> Vec<String>,
) -> worker::Snapshot {
    let mut reader = unmeasured_reader().with_stand_ins(Outside {
        load,
        ..Outside::stand_ins()
    });
    let mut snapshot = reader.sample(request);
    snapshot.table_available = true;
    snapshot.table.rows = vec![process(101, "local-proc", 0.2, 4096, 1)];
    snapshot
}

#[test]
fn a_saved_window_keeps_its_tab_and_selected_machine() {
    let mut app = unmeasured_app();
    app.machines = known_machines();
    let mut window = open_window(
        crate::theme::INITIAL_WIDTH,
        crate::theme::INITIAL_HEIGHT,
        app,
    );
    assert!(window.app().keeps_startup_state());

    assert_eq!(
        window.startup_state(window.window()),
        json!({"v": 1, "tab": "processes"})
    );

    window.app_mut().app.tab = Tab::Performance;
    assert_eq!(
        window.startup_state(window.window()),
        json!({"v": 1, "tab": "performance"})
    );

    window.app_mut().app.tab = Tab::Stalls;
    assert_eq!(
        window.startup_state(window.window()),
        json!({"v": 1, "tab": "stalls"})
    );

    window
        .app_mut()
        .app
        .show_machine(Some("builder".to_owned()));
    assert_eq!(
        window.startup_state(window.window()),
        json!({"v": 1, "tab": "performance", "machine": "builder"})
    );

    window.app_mut().app.tab = Tab::Processes;
    assert_eq!(
        window.startup_state(window.window()),
        json!({"v": 1, "tab": "processes", "machine": "builder"})
    );

    window.app_mut().app.tab = Tab::Stalls;
    assert_eq!(
        window.startup_state(window.window()),
        json!({"v": 1, "tab": "stalls", "machine": "builder"})
    );

    window.app_mut().app.show_machine(None);
    assert_eq!(
        window.startup_state(window.window()),
        json!({"v": 1, "tab": "stalls"})
    );
}

#[test]
fn restoring_after_machines_loaded_selects_the_tab_and_machine_and_requests_a_reading() {
    let mut app = unmeasured_app();
    app.machines = known_machines();
    let mut window = open_window(
        crate::theme::INITIAL_WIDTH,
        crate::theme::INITIAL_HEIGHT,
        app,
    );

    let saved = json!({"v": 1, "tab": "performance", "machine": "nas"});
    window.restore_startup_state(saved.clone());
    assert_eq!(window.app().app.tab, Tab::Performance);
    assert_eq!(window.app().app.remote_machine(), Some("nas"));
    assert_eq!(window.app().app.machine_chooser_text(), "nas");
    assert_eq!(window.startup_state(window.window()), saved);
    let request = take_submitted_sample(&mut window);
    assert_eq!(request.machine.as_deref(), Some("nas"));

    // Restoring Frame stalls together with a remote machine keeps Frame stalls
    // instead of letting `show_machine` move it to Performance.
    window
        .app_mut()
        .app
        .sample_finished(initial_sample_with_machines(request, known_machines));
    let stalls_remote = json!({"v": 1, "tab": "stalls", "machine": "builder"});
    window.restore_startup_state(stalls_remote.clone());
    assert_eq!(window.app().app.tab, Tab::Stalls);
    assert_eq!(window.app().app.remote_machine(), Some("builder"));
    assert_eq!(window.startup_state(window.window()), stalls_remote);

    window.restore_startup_state(json!({"v": 1, "tab": "processes", "machine": null}));
    assert_eq!(window.app().app.tab, Tab::Processes);
    assert_eq!(window.app().app.remote_machine(), None);
}

#[test]
fn restoring_before_the_machine_list_loads_waits_for_it_and_switches_on_arrival() {
    for saved_tab in [Tab::Processes, Tab::Performance, Tab::Stalls] {
        let mut window = open_window(
            crate::theme::INITIAL_WIDTH,
            crate::theme::INITIAL_HEIGHT,
            empty_app(),
        );
        // Mirror startup: the initial local sample is already in flight and
        // carrying `machines.load == true`.
        window.with(|manager, desk| {
            manager.dispatch_requests(desk);
        });
        let initial = take_submitted_sample(&mut window);
        assert_eq!(initial.machine, None);
        assert!(initial.machines.load);

        let saved = json!({
            "v": 1,
            "tab": tab_name(saved_tab),
            "machine": "builder",
        });
        window.restore_startup_state(saved.clone());
        assert_eq!(window.app().app.tab, saved_tab);
        assert_eq!(
            window.app().app.remote_machine(),
            None,
            "machine waits until the configured list arrives"
        );
        assert!(
            window.app().submitted.is_empty(),
            "no duplicate sample while the initial one is still in flight"
        );

        assert_eq!(
            window.startup_state(window.window()),
            saved,
            "a window saved again meanwhile keeps the machine it waits for"
        );

        let snapshot = initial_sample_with_machines(initial, known_machines);
        window.with(|manager, desk| {
            manager.worker_event(
                channel::Event::Msg(worker::Answer::Sample(Box::new(snapshot))),
                desk,
            );
        });
        assert_eq!(window.app().app.remote_machine(), Some("builder"));
        assert_eq!(window.app().app.tab, saved_tab);
        assert!(
            window.app().app.reading.processes.is_empty(),
            "the stale local process list is discarded when switching to the restored machine"
        );
        assert_eq!(window.startup_state(window.window()), saved);
        let follow_up = take_submitted_sample(&mut window);
        assert_eq!(follow_up.machine.as_deref(), Some("builder"));
        assert!(!follow_up.machines.load);
    }
}

#[test]
fn restoring_skips_a_removed_machine_while_still_restoring_the_tab() {
    let mut app = unmeasured_app();
    app.machines = only_nas();
    let mut window = open_window(
        crate::theme::INITIAL_WIDTH,
        crate::theme::INITIAL_HEIGHT,
        app,
    );
    window.restore_startup_state(json!({
        "v": 1,
        "tab": "performance",
        "machine": "builder",
    }));
    assert_eq!(window.app().app.tab, Tab::Performance);
    assert_eq!(window.app().app.remote_machine(), None);
    assert!(window.app().app.status.text().is_empty());

    let mut deferred = open_window(
        crate::theme::INITIAL_WIDTH,
        crate::theme::INITIAL_HEIGHT,
        empty_app(),
    );
    deferred.with(|manager, desk| {
        manager.dispatch_requests(desk);
    });
    let initial = take_submitted_sample(&mut deferred);
    deferred.restore_startup_state(json!({
        "v": 1,
        "tab": "stalls",
        "machine": "builder",
    }));
    let snapshot = initial_sample_with_machines(initial, only_nas);
    deferred.with(|manager, desk| {
        manager.worker_event(
            channel::Event::Msg(worker::Answer::Sample(Box::new(snapshot))),
            desk,
        );
    });
    assert_eq!(deferred.app().app.tab, Tab::Stalls);
    assert_eq!(deferred.app().app.remote_machine(), None);
    assert_eq!(
        deferred.startup_state(deferred.window()),
        json!({"v": 1, "tab": "stalls"}),
        "and lets go of one that is no longer on the list"
    );
    assert_eq!(
        deferred.app().app.reading.processes.len(),
        1,
        "the local reading stays when the removed machine is skipped"
    );
    assert!(deferred.app().app.status.text().is_empty());
}

#[test]
fn choosing_a_machine_before_the_list_loads_cancels_the_pending_startup_machine() {
    let mut window = open_window(
        crate::theme::INITIAL_WIDTH,
        crate::theme::INITIAL_HEIGHT,
        empty_app(),
    );
    window.with(|manager, desk| {
        manager.dispatch_requests(desk);
    });
    let initial = take_submitted_sample(&mut window);
    window.restore_startup_state(json!({
        "v": 1,
        "tab": "performance",
        "machine": "builder",
    }));
    window.app_mut().app.show_machine(Some("nas".to_owned()));
    let snapshot = initial_sample_with_machines(initial, known_machines);
    window.with(|manager, desk| {
        manager.worker_event(
            channel::Event::Msg(worker::Answer::Sample(Box::new(snapshot))),
            desk,
        );
    });
    assert_eq!(window.app().app.remote_machine(), Some("nas"));

    // Explicitly choosing This computer while already on This computer.
    let mut local = open_window(
        crate::theme::INITIAL_WIDTH,
        crate::theme::INITIAL_HEIGHT,
        empty_app(),
    );
    local.with(|manager, desk| {
        manager.dispatch_requests(desk);
    });
    let initial = take_submitted_sample(&mut local);
    local.restore_startup_state(json!({
        "v": 1,
        "tab": "performance",
        "machine": "builder",
    }));
    local.app_mut().app.show_machine(None);
    let snapshot = initial_sample_with_machines(initial, known_machines);
    local.with(|manager, desk| {
        manager.worker_event(
            channel::Event::Msg(worker::Answer::Sample(Box::new(snapshot))),
            desk,
        );
    });
    assert_eq!(local.app().app.remote_machine(), None);

    let mut adding = open_window(
        crate::theme::INITIAL_WIDTH,
        crate::theme::INITIAL_HEIGHT,
        empty_app(),
    );
    adding.with(|manager, desk| {
        manager.dispatch_requests(desk);
    });
    let initial = take_submitted_sample(&mut adding);
    adding.restore_startup_state(json!({
        "v": 1,
        "tab": "performance",
        "machine": "builder",
    }));
    let chooser = adding.with(|manager, _| crate::layout::frame(&manager.app).machine_chooser);
    adding.click_in(chooser);
    let add_row = adding.with(|manager, _| {
        crate::geom::Rect::from(
            crate::layout::machine_list(&manager.app)
                .option(1)
                .expect("Add machine…"),
        )
    });
    adding.click_in(add_row);
    assert!(adding.app().app.adding.is_some());
    let snapshot = initial_sample_with_machines(initial, known_machines);
    adding.with(|manager, desk| {
        manager.worker_event(
            channel::Event::Msg(worker::Answer::Sample(Box::new(snapshot))),
            desk,
        );
    });
    assert_eq!(adding.app().app.remote_machine(), None);
}

#[test]
fn malformed_or_unsupported_startup_state_is_passed_over_quietly() {
    let mut app = unmeasured_app();
    app.machines = known_machines();
    let mut window = open_window(
        crate::theme::INITIAL_WIDTH,
        crate::theme::INITIAL_HEIGHT,
        app,
    );

    for nonsense in [
        Value::Null,
        json!("performance"),
        json!(["performance"]),
        json!({"tab": "performance", "machine": "builder"}),
        json!({"v": 2, "tab": "performance", "machine": "builder"}),
        json!({"v": 1, "tab": "unknown", "machine": "-oProxyCommand=evil"}),
        json!({"v": 1, "tab": 7, "machine": "two words"}),
        json!({"v": 1, "tab": "", "machine": ""}),
        json!({"v": 1, "machine": 42}),
    ] {
        window.restore_startup_state(nonsense.clone());
        assert_eq!(window.app().app.tab, Tab::Processes, "{nonsense}");
        assert_eq!(window.app().app.remote_machine(), None, "{nonsense}");
    }

    // Valid fields still apply beside unknown or invalid sibling fields.
    window.restore_startup_state(json!({
        "v": 1,
        "tab": "unknown",
        "machine": "builder",
        "later": {"extra": true},
    }));
    assert_eq!(window.app().app.tab, Tab::Processes);
    assert_eq!(window.app().app.remote_machine(), Some("builder"));

    window.restore_startup_state(json!({
        "v": 1,
        "tab": "performance",
        "machine": "-oEvil",
        "later": {"extra": true},
    }));
    assert_eq!(window.app().app.tab, Tab::Performance);
    assert_eq!(
        window.app().app.remote_machine(),
        Some("builder"),
        "an invalid machine field leaves the current machine alone"
    );
}

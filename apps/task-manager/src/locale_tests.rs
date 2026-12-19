use crate::test_support::{centre, empty_app, open_window};
use seeddesk_app_services::regional::{self, Language, Preferences, Region};
fn german() -> Preferences {
    Preferences {
        language: Language::German,
        language_selected: true,
        region: Some(Region::Germany),
        ..Preferences::default()
    }
}
#[test]
fn catalog_is_complete() {
    crate::locale::CATALOG.validate().unwrap();
}

#[test]
fn german_end_dialog_retains_process_identity_and_live_cancel_geometry() {
    let mut app = empty_app();
    let process = crate::system::Process {
        pid: 4242,
        start_ticks: 123,
        name: "Save Memory 東京".into(),
        command: "Save --raw=$PATH /sys/class/Memory".into(),
        ..Default::default()
    };
    app.reading.processes.push(crate::system::ProcessReading {
        process,
        ..Default::default()
    });
    app.rebuild();
    app.select_window_process(4242, 123);
    app.ask_to_end();
    let mut window = open_window(720, 480, app);
    regional::with_preferences(&german(), || {
        window.regional_changed(true);
        let app = &window.app().app;
        let asked = app.question.as_ref().unwrap();
        assert_eq!((asked.pid, asked.start_ticks), (4242, 123));
        assert!(asked.view.title().contains("Save Memory 東京"));
        assert!(asked.view.title().contains("beenden"));
        assert_eq!(
            asked.view.message(),
            "Prozess 4242\nNicht gespeicherte Änderungen gehen verloren."
        );
        assert_eq!(
            app.reading.processes[0].process.command,
            "Save --raw=$PATH /sys/class/Memory"
        );
        assert_eq!(window.title(), "Task-Manager");
        assert!(app
            .command_table()
            .commands
            .iter()
            .any(|command| command.name.contains("beenden")));
        assert!(crate::layout::frame(app).window.width > 0);
    });
    regional::with_preferences(&Preferences::default(), || {
        window.regional_changed(true);
        assert_eq!(
            window.app().app.question.as_ref().unwrap().name,
            "Save Memory 東京"
        );
        assert!(window
            .app()
            .app
            .question
            .as_ref()
            .unwrap()
            .view
            .title()
            .starts_with("End "));
    });
}

#[test]
fn retained_scheduling_words_and_sampler_failure_refresh_in_german() {
    use crate::{
        app::{PriorityChange, Scheduling},
        priority::Priority,
    };
    let mut app = empty_app();
    let change = PriorityChange {
        pid: 4242,
        start_ticks: 123,
        name: "Memory Save 東京".into(),
        scheduling: Scheduling::Priority(Priority::High),
        gives_back_cores: false,
    };
    app.priority_changed(&change, Ok(()));
    regional::with_preferences(&german(), || {
        app.language_changed();
        assert!(app.status.text().contains("hohe Priorität"));
        assert!(app.status.text().contains("Memory Save 東京"));
    });
    app.sampling_stopped_owned(crate::locale::owned(crate::worker::STOPPED, &[], None));
    regional::with_preferences(&german(), || {
        app.language_changed();
        assert!(app.measurement_notice().unwrap().contains("Abfrage"));
        assert_eq!(app.sampling_fault.as_deref(), Some(crate::worker::STOPPED));
    });
    app.control_stopped_owned(crate::worker::stopped_message(crate::worker::Lane::Control));
    regional::with_preferences(&german(), || {
        app.language_changed();
        assert!(app.status.text().contains("keine Prozesse mehr ändern"));
    });
}

#[test]
fn large_external_scheduling_detail_retains_instruction_tone_expiry_and_raw_bytes() {
    let mut app = empty_app();
    let name = "Opaque Memory 東京".repeat(400);
    let detail = "external service Memory {Save} 東京\n".repeat(300);
    let change = crate::app::PriorityChange {
        pid: 4242,
        start_ticks: 123,
        name: name.clone(),
        scheduling: crate::app::Scheduling::Priority(crate::priority::Priority::High),
        gives_back_cores: false,
    };
    let fixed_now = std::time::Instant::now();
    app.hold_clock(fixed_now);
    app.priority_changed(&change, Err(detail.clone().into()));
    let before = app.status.words().unwrap().clone();
    let expiry = app.status.notice().unwrap().left(fixed_now);
    assert!(expiry.is_some());
    let raw = format!("{name}\n{detail}");
    assert!(app.status.text().ends_with(&raw));
    assert_eq!(
        app.status.owned_source().unwrap().1.as_bytes(),
        raw.as_bytes()
    );
    regional::with_preferences(&german(), || {
        app.language_changed();
        assert!(app
            .status
            .text()
            .contains("konnte hohe Priorität nicht zugewiesen"));
        assert!(app.status.text().ends_with(&raw));
        assert_eq!(app.status.notice().unwrap().left(fixed_now), expiry);
        assert_eq!(
            app.status.words().unwrap().is_trouble(),
            before.is_trouble()
        );
        assert_eq!(
            app.status.owned_source().unwrap().1.as_bytes(),
            raw.as_bytes()
        );
    });
    regional::with_preferences(&Preferences::default(), || {
        app.language_changed();
        assert!(app
            .status
            .text()
            .starts_with("The process could not be given high priority."));
        assert!(app.status.text().ends_with(&raw));
        assert_eq!(app.status.notice().unwrap().left(fixed_now), expiry);
    });
}

#[test]
fn missing_disk_pressure_words_follow_live_language_without_changing_the_reading() {
    let mut app = empty_app();
    app.tab = crate::app::Tab::Performance;
    app.resized(1500, 1000);
    assert_eq!(app.reading.machine.io_pressure, None);
    for (preferences, title, detail) in [
        (Preferences::default(), "Time everything waited on disks", "Time everything waited on disks is not reported by this system (no kernel I/O pressure)"),
        (german(), "Zeit, in der alles auf Datenträger wartete", "Dieses System meldet keine Gesamtwartezeit auf Datenträger (kein Kernel-I/O-Druck)"),
        (Preferences::default(), "Time everything waited on disks", "Time everything waited on disks is not reported by this system (no kernel I/O pressure)"),
    ] {
        regional::with_preferences(&preferences, || {
            app.language_changed();
            let (x, y) = centre(crate::layout::performance(&app).waiting.readout);
            let payload = crate::inspect::payload(&app, x, y)
                .expect("the painter's disk-pressure readout is inspectable");
            assert_eq!(payload.nodes.last().unwrap().label, detail);
            assert!(payload.nodes.iter().any(|node| node.label == title && node.role == "group"));
            assert_eq!(app.reading.machine.io_pressure, None);
            assert_eq!(app.tab, crate::app::Tab::Performance);
        });
    }
}

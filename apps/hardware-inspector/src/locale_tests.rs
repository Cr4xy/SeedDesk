use crate::scratch::{german, Painted};
use seeddesk_app_services::regional::{self, Preferences};
#[test]
fn catalog_is_complete() {
    crate::locale::CATALOG.validate().unwrap();
}

#[test]
fn german_hardware_search_help_and_geometry_preserve_raw_report_values() {
    let (mut app, _scratch) = crate::app::tests::app("german-locale");
    let raw = app.report.clone();
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert_eq!(app.report, raw);
        let memory = app
            .report
            .categories
            .iter()
            .find(|category| category.id == "memory")
            .unwrap();
        assert_eq!(memory.title, "Memory");
        assert_eq!(memory.display_title(), "Arbeitsspeicher");
        let inventory = crate::inspect::inventory(&app, 512);
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label.contains("Arbeitsspeicher")));
        assert!(!app.lines.is_empty());
        let mut group = crate::report::Group::new(
            crate::locale::label("Memory"),
            crate::probe::memory::PHYSICAL,
        );
        group.row(
            crate::locale::label("Model"),
            "Memory Save 東京 /sys/class/raw",
        );
        assert_eq!(group.rows[0].display_label(), "Modell");
        assert_eq!(
            group.rows[0].display_value(),
            "Memory Save 東京 /sys/class/raw"
        );
        assert_eq!(
            group.rows[0].value.as_bytes(),
            b"Memory Save \xe6\x9d\xb1\xe4\xba\xac /sys/class/raw"
        );
        assert_eq!(group.rows[0].label, "Model");
    });
    regional::with_preferences(&Preferences::default(), || {
        app.appearance_changed();
        assert_eq!(app.report, raw);
        assert_eq!(
            app.report
                .categories
                .iter()
                .find(|category| category.id == "memory")
                .unwrap()
                .display_title(),
            "Memory"
        );
    });
}

#[test]
fn scan_failure_refresh_keeps_large_opaque_detail_outside_formatter() {
    let (mut app, _scratch) = crate::app::tests::app("german-error");
    let raw = "Memory Save /sys/test 東京".repeat(400);
    app.refresh();
    let (epoch, _) = app.take_scan().unwrap();
    app.scan_finished(
        epoch,
        Err(crate::app::ScanFailure::owned(
            "Hardware reading stopped. Read again to retry.",
            "Hardware reading stopped. Read again to retry.".into(),
            raw.clone(),
        )),
    );
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert_eq!(
            app.scan_error_text(),
            format!("Das Lesen der Hardwaredaten wurde beendet. Wählen Sie Erneut lesen für einen neuen Versuch.\n{raw}")
        );
    });
    regional::with_preferences(&Preferences::default(), || {
        app.appearance_changed();
        assert!(app
            .scan_error_text()
            .starts_with("Hardware reading stopped."));
        assert!(app.scan_error_text().ends_with(&raw));
    });
}

#[test]
fn long_processor_name_keeps_raw_report_and_complete_live_summary() {
    let (mut app, _scratch) = crate::app::tests::app("german-long-report");
    let name = "Opaque Memory 東京".repeat(400);
    let info = crate::probe::cpu::CpuInfo::parse(&format!(
        "processor: 0\nmodel name: {name}\n\nprocessor: 1\nmodel name: {name}\n"
    ));
    let category = crate::probe::cpu::category(&app.machine, &info);
    let raw = category.summary.clone();
    assert!(raw.starts_with(&name));
    app.report.categories[0] = category;
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        let category = &app.report.categories[0];
        assert_eq!(category.summary.as_bytes(), raw.as_bytes());
        assert!(category.display_summary().starts_with("Prozessor mit"));
        assert!(category.display_summary().ends_with(&name));
    });
    regional::with_preferences(&Preferences::default(), || {
        app.appearance_changed();
        let category = &app.report.categories[0];
        assert_eq!(category.summary.as_bytes(), raw.as_bytes());
        assert!(category.display_summary().starts_with("Processor with"));
        assert!(category.display_summary().ends_with(&name));
    });
}

#[track_caller]
fn painted_title(app: &crate::app::App) -> String {
    let _ = Painted::scaled(app, 1);
    let title = crate::layout::frame(app).title;
    let nodes = crate::inspect::payload(app, f64::from(title.x + 2), f64::from(title.centre_y()))
        .expect("the title is inspectable")
        .nodes;
    let heading = nodes
        .iter()
        .find(|node| node.role == "heading")
        .expect("a title heading");
    assert_eq!(heading.label, app.display_title());
    heading.label.clone()
}

#[test]
fn title_without_a_section_is_translated_once_while_pending_empty_or_failed() {
    let scratch = crate::app::tests::machine("german-empty-title");
    let machine = crate::machine::Machine::at(scratch.path());
    let mut app = crate::app::App::new(
        crate::text::Text::new().expect("the compiled-in font parses"),
        machine.clone(),
    );
    app.resized(1040, 700);
    let check = |app: &mut crate::app::App| {
        assert!(app.report.categories.get(app.selected).is_none());
        regional::with_preferences(&german(), || {
            app.appearance_changed();
            assert_eq!(painted_title(app), "Hardware-Inspektion");
        });
        regional::with_preferences(&Preferences::default(), || {
            app.appearance_changed();
            assert_eq!(painted_title(app), "Hardware Inspector");
        });
    };
    assert!(app.reading());
    check(&mut app);
    let (epoch, _) = app.take_scan().unwrap();
    app.scan_finished(epoch, Ok(crate::report::Report::default()));
    check(&mut app);
    app.refresh();
    let (epoch, _) = app.take_scan().unwrap();
    app.scan_finished(
        epoch,
        Err(crate::app::ScanFailure::owned(
            "Hardware reading stopped. Read again to retry.",
            "Hardware reading stopped. Read again to retry.".into(),
            String::new(),
        )),
    );
    check(&mut app);
    app.refresh();
    let (epoch, _) = app.take_scan().unwrap();
    app.scan_finished(epoch, Ok(crate::probe::report(&machine)));
    let memory = app.report.position("memory").unwrap();
    app.select(memory);
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert_eq!(painted_title(&app), "Arbeitsspeicher");
    });
    regional::with_preferences(&Preferences::default(), || {
        app.appearance_changed();
        assert_eq!(painted_title(&app), "Memory");
    });
}

#[test]
fn sensor_help_read_in_german_follows_the_display_language_without_reading_again() {
    let scratch = crate::app::tests::machine("german-sensor-help");
    let chip = "sys/class/hwmon/hwmon3";
    scratch.write(&format!("{chip}/name"), "testchip\n");
    let kinds = [
        ("temp", "42000", "A temperature", "Temperatursensorkanal"),
        ("fan", "1200", "A fan speed", "Lüfterdrehzahl"),
        ("in", "1200", "A voltage", "Spannungssensorkanal"),
        ("curr", "1500", "An electrical-current", "Stromsensorkanal"),
        ("power", "2500000", "A power", "Leistungssensorkanal"),
        ("freq", "100000000", "A frequency", "Frequenzsensorkanal"),
    ];
    for (kind, raw, _, _) in kinds {
        scratch.write(&format!("{chip}/{kind}1_input"), raw);
        scratch.write(
            &format!("{chip}/{kind}1_label"),
            &format!("{{Memory}} 東京 {kind}"),
        );
    }
    let machine = crate::machine::Machine::at(scratch.path());
    let report = regional::with_preferences(&german(), || crate::probe::report(&machine));
    let mut app = crate::app::App::with_report(
        crate::text::Text::new().expect("the compiled-in font parses"),
        machine,
        report,
    );
    app.resized(1040, 700);
    let sensors = app.report.position("sensors").unwrap();
    app.select(sensors);
    let raw = app.report.clone();
    let mut now = std::time::Instant::now();
    let mut help = |app: &mut crate::app::App, kind: &str| -> (String, Vec<String>) {
        let label = format!("{{Memory}} 東京 {kind}");
        let index = (0..app.lines.len())
            .find(|index| {
                let crate::app::Line::Reading { group, row, .. } = app.lines[*index].line else {
                    return false;
                };
                app.report.categories[sensors].groups[group].rows[row].label == label
            })
            .unwrap_or_else(|| panic!("no {kind} reading"));
        let top = usize::try_from(app.lines[index].top).unwrap_or(0);
        let extent = app.detail_extent();
        app.detail_scroll.set(top, extent);
        let frame = crate::layout::frame(app);
        let (name, _) = crate::layout::reading(crate::layout::line_row(&frame, app, index));
        now += seeddesk_app_widgets::tooltip::DELAY * 4;
        app.pointer_left();
        app.pointer_moved_at(f64::from(name.x + 1), f64::from(name.centre_y()), now);
        assert!(app.update_tooltip(now + seeddesk_app_widgets::tooltip::DELAY));
        let popup = app.tooltip.popup.take().expect("help is showing");
        (popup.heading.expect("a headed explanation"), popup.lines)
    };
    for german_shown in [true, false, true] {
        let preferences = if german_shown {
            german()
        } else {
            Preferences::default()
        };
        regional::with_preferences(&preferences, || {
            app.appearance_changed();
            for (kind, _, english, translated) in kinds {
                let (heading, lines) = help(&mut app, kind);
                assert_eq!(heading, format!("{{Memory}} 東京 {kind}"));
                let start = if german_shown { translated } else { english };
                assert!(lines[0].starts_with(start), "{kind}: {lines:?}");
            }
            let unknown = crate::help::sensor("unpublished-kind").text();
            assert!(unknown.starts_with(if german_shown {
                "Ein vom Gerätetreiber veröffentlichter Wert."
            } else {
                "A value published by this device's driver."
            }));
        });
        assert_eq!(app.report, raw);
    }
}

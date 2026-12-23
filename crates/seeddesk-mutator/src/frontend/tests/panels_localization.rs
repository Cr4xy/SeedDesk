use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::ui::view::panels_localization;
use seeddesk_locale::{presentation, Language, Preferences};

fn preferences(language: Language) -> Preferences {
    Preferences {
        language,
        ..Preferences::default()
    }
}

#[test]
fn german_permission_card_keeps_opaque_opening_and_exact_decline_action() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.focus();
    let index = window.store_chat("00000000000000000000000000324001");
    window.mutator.select_chat(index);
    window.attach_host(index);
    window.resize(640, 480);
    let opening = "Save exactly: /home/User/Save.txt\n{count} <tag> Ö\u{301} English user content";
    let consent = prepared_chat_consent_projection(
        "opaque-request-324".to_owned(),
        ChatAgent::chosen(AgentModel::CodexSol),
        opening,
        2000,
    );
    window.mutator.chats[index].shared.pending_prepared_chat = Some(consent.clone());
    presentation::with_preferences(&preferences(Language::English), || {
        window.draw();
        let body = prepared_chat_consent_body(
            &window.mutator.font,
            window.mutator.sidebar_width,
            640,
            480,
            &consent,
            true,
            0,
        );
        assert_eq!(body.lines[0].0, "Prepare a new chat?");
    });
    presentation::with_preferences(&preferences(Language::German), || {
        window.draw();
        window.keep_frame("german-prepare-card");
        let body = prepared_chat_consent_body(
            &window.mutator.font,
            window.mutator.sidebar_width,
            640,
            480,
            &consent,
            true,
            0,
        );
        assert_eq!(body.lines[0].0, "Neuen Chat vorbereiten?");
        let text = body
            .lines
            .iter()
            .map(|line| line.0.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("Der Agent dieses Chats hat einen separaten eigenen Chat angefragt."));
        assert_eq!(
            window.mutator.chats[index]
                .shared
                .pending_prepared_chat
                .as_ref()
                .unwrap()
                .opening_preview
                .as_bytes(),
            opening.as_bytes()
        );
        let layout = prepared_chat_consent_layout(window.mutator.sidebar_width, 640, 480);
        let cancel = (
            f64::from(layout.cancel.x + layout.cancel.width / 2),
            f64::from(layout.cancel.y + layout.cancel.height / 2),
        );
        assert_eq!(
            window.mutator.resolve_click_target(cancel),
            Some(ClickTarget::CancelPreparedChat)
        );
        window.press_key(Keysym::Return, None);
        assert!(
            !std::iter::from_fn(|| window.host_request()).any(|request| matches!(
                request.command,
                ChatHostWireCommand::PreparedChatDecision { .. }
            ))
        );
        window.click(cancel);
        window.settle_filesystem();
        let decisions: Vec<_> = std::iter::from_fn(|| window.host_request())
            .filter(|request| {
                matches!(
                    request.command,
                    ChatHostWireCommand::PreparedChatDecision { .. }
                )
            })
            .collect();
        assert_eq!(decisions.len(), 1);
        assert!(
            matches!(&decisions[0].command, ChatHostWireCommand::PreparedChatDecision { prepared_chat_request_id, decision: PreparedChatDecisionWire::Cancel } if prepared_chat_request_id == &consent.request_id)
        );
    });
}

#[test]
fn german_panel_tabs_switch_live_keep_drafts_and_have_room_for_labels() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.focus();
    window.mutator.settings_open = true;
    let draft = "Save {path} /mnt/External Ö\u{301}";
    window.mutator.settings.path_editor.insert_str(draft);
    for language in [Language::English, Language::German, Language::English] {
        presentation::with_preferences(&preferences(language), || {
            window.draw();
            for width in [640, 1280] {
                let layout = settings_tabs_layout(
                    window.mutator.sidebar_width,
                    width,
                    window.mutator.settings_tabs_top(),
                );
                let tabs = layout.tabs();
                assert_eq!(tabs[0].0, SettingsPage::General);
                assert_eq!(
                    tabs[0].1,
                    if language == Language::German {
                        "Allgemein"
                    } else {
                        "General"
                    }
                );
                for (_, label, area) in tabs {
                    assert!(
                        text_width(
                            &window.mutator.font,
                            label,
                            seeddesk_ui::appearance::text_pixels(12.0)
                        ) <= area.width as f32,
                        "{label}: {area:?}"
                    );
                    assert!(area.width > 0);
                }
            }
            let tabs = settings_tabs_layout(
                window.mutator.sidebar_width,
                window.mutator.width as i32,
                window.mutator.settings_tabs_top(),
            );
            let center = |area: Area| {
                (
                    f64::from(area.x + area.width / 2),
                    f64::from(area.y + area.height / 2),
                )
            };
            window.click(center(tabs.storage));
            assert_eq!(window.mutator.settings.page, SettingsPage::Storage);
            window.click(center(tabs.general));
            assert_eq!(window.mutator.settings.page, SettingsPage::General);
            assert_eq!(
                window.mutator.settings.path_editor.text().as_bytes(),
                draft.as_bytes()
            );
            assert_eq!(
                panels_localization::text("p0060"),
                if language == Language::German {
                    "Speichern"
                } else {
                    "Save"
                }
            );
        });
    }
}

#[test]
fn german_permission_button_labels_fit_their_real_control_areas() {
    seeddesk_test_seal::seal_test!();
    let window = HeadlessMutator::open();
    presentation::with_preferences(&preferences(Language::German), || {
        let size = crate::themed_text(|typography| typography.overlays.consent_button_label);
        for (width, height) in [(640, 480), (1280, 800)] {
            let diagnostic = diagnostic_consent_layout(width, height);
            let soak = soak_consent_layout(width, height);
            let prepared =
                prepared_chat_consent_layout(window.mutator.sidebar_width, width, height);
            for (key, area) in [
                ("p0728", diagnostic.review),
                ("p0729", diagnostic.share),
                ("p0711", diagnostic.deny),
                ("p0710", soak.start),
                ("p0751", prepared.create),
                ("p0513", prepared.cancel),
            ] {
                let label = panels_localization::text(key);
                assert!(
                    text_width(&window.mutator.font, label, size) <= (area.width - 8) as f32,
                    "{label}: {area:?}"
                );
            }
        }
    });
}

const RELEASE_CHECKS: &str = r#"{"schema": 1, "checks": [
    {"id": "probe", "name": {"en": "Probe", "de": "Sonde"},
     "description": {"en": "Probes once.", "de": "Prüft einmal."},
     "repeatable": false, "steps": [["true"]]},
    {"id": "every-test", "name": {"en": "Every test", "de": "Jeder Test"},
     "description": {"en": "Runs every test.", "de": "Führt jeden Test aus."},
     "repeatable": true, "steps": [["true"]]}
]}"#;

fn record_release_run(
    shared: &std::path::Path,
    check: &str,
    state: &str,
    commit: &str,
    number: u64,
) -> String {
    let id = format!("20261214T000000Z-{check}-{number:06x}");
    let ended = 1_765_674_000_000 + number;
    let directory = shared.join("release-checks/runs").join(&id);
    std::fs::create_dir_all(&directory).unwrap();
    let failures = if state == "failed" {
        r#"["job-a: FAILED: boom"]"#
    } else {
        "[]"
    };
    let exit = if state == "failed" { 2 } else { 0 };
    seeddesk_atomic_file::write(
        directory.join("run.json"),
        format!(
            r#"{{"schema": 1, "run_id": "{id}", "check": "{check}", "commit": "{commit}",
                "runs": 1, "state": "{state}", "requested_unix_ms": {ended},
                "started_unix_ms": 1765670400000, "finished_unix_ms": {ended},
                "supervisor_pid": null, "detail": null, "attempts": [{{"number": 1,
                "state": "{state}", "steps": [{{"command": ["true"], "exit_code": {exit},
                "log": "run-1-step-1.log", "artifacts": null, "failures": {failures}}}]}}]}}"#
        ),
    )
    .unwrap();
    id
}

/// A window over a repository declaring [`RELEASE_CHECKS`], in Maintainer
/// Mode, and that repository's newest commit.
fn release_gate_window() -> (HeadlessMutator, String) {
    let (temporary, repository) = crate::tests_prelude::test_repository_with_providers();
    std::fs::create_dir_all(repository.join("config")).unwrap();
    crate::tests_prelude::commit_file(
        &repository,
        "config/release_checks.json",
        RELEASE_CHECKS,
        "declare release checks",
    );
    let head = crate::checkout_git_stdout(&repository, &["rev-parse", "HEAD"], "read HEAD")
        .unwrap()
        .trim()
        .to_owned();
    let mut window = HeadlessMutator::open_in(temporary, repository);
    window.turn_on_maintainer_mode();
    window.focus();
    (window, head)
}

fn release_gate_control(window: &HeadlessMutator, wanted: crate::ReleaseGateAction) -> Area {
    window
        .mutator
        .release_gate_layout()
        .unwrap()
        .buttons
        .iter()
        .find(|(action, _, _)| *action == wanted)
        .map(|(_, area, _)| *area)
        .unwrap_or_else(|| panic!("the page offers no {wanted:?}"))
}

/// What a screen reader hears of the first check's loop switch.
fn read_loop_switch(window: &HeadlessMutator, label: &str) -> Option<bool> {
    window.mutator.reader_description()["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["label"] == label && node["role"] == "button")
        .unwrap_or_else(|| panic!("no control reads {label}"))["interaction"]["checked"]
        .as_bool()
}

#[test]
fn release_gate_page_asks_one_chat_about_every_failure_on_the_newest_commit() {
    seeddesk_test_seal::seal_test!();
    let (mut window, head) = release_gate_window();
    let shared = window.mutator.chat_store.shared_state_directory.clone();
    let older = record_release_run(&shared, "probe", "failed", &"b".repeat(40), 1);
    let failed = [2, 3].map(|number| record_release_run(&shared, "probe", "failed", &head, number));
    record_release_run(&shared, "probe", "passed", &head, 4);
    window.mutator.open_release_gate();
    window.mutator.read_release_gate_now();
    let layout = window.mutator.release_gate_layout().unwrap();
    assert_eq!(
        layout.cards[0].colour,
        crate::release_checks::Colour::Orange
    );
    let command = format!(
        "python3 \"$SEEDDESK_MUTATOR_CANONICAL_SOURCE/scripts/release_checks.py\" --home '{}' failures probe --commit {head}\n",
        shared.join("release-checks").display()
    );
    for (language, name, counts) in [
        (Language::English, "Probe", "1 passed, 2 failed"),
        (Language::German, "Sonde", "1 bestanden, 2 fehlgeschlagen"),
    ] {
        presentation::with_preferences(&preferences(language), || {
            window.mutator.locale_changed();
            window.draw();
            let ask = release_gate_control(&window, crate::ReleaseGateAction::AskFailures(0));
            window.click_area(ask);
            let (chat, opening) = window.mutator.release_gate.chat.clone().unwrap();
            assert_eq!(chat, format!("Release Gate: {name}"));
            for part in [counts, head.as_str(), command.as_str()] {
                assert!(opening.contains(part), "{part}: {opening}");
            }
            for run in &failed {
                assert!(opening.contains(run), "{opening}");
            }
            assert!(!opening.contains(&older), "{opening}");
            assert_eq!(opening.matches("  - job-a: FAILED: boom\n").count(), 2);
            window.mutator.close_picker();
        });
    }
}

#[test]
fn a_chat_about_many_failures_lists_the_newest_and_counts_the_rest() {
    use crate::release_checks::{parse_checks, standing, Run};
    let head = "a".repeat(40);
    let runs = (0..23_u64)
        .rev()
        .map(|number| {
            serde_json::from_value::<Run>(serde_json::json!({
                "schema": 1, "run_id": format!("20261214T000000Z-probe-{number:06x}"),
                "check": "probe", "commit": head, "state": "failed",
                "requested_unix_ms": number, "started_unix_ms": number,
                "finished_unix_ms": number, "supervisor_pid": null, "detail": null,
            }))
            .unwrap()
        })
        .collect::<Vec<_>>();
    let check = parse_checks(RELEASE_CHECKS.as_bytes()).unwrap().remove(0);
    let opening = presentation::with_preferences(&preferences(Language::English), || {
        crate::frontend::release_gate::release_gate_failures_opening(
            "Probe",
            &standing(&check, &runs, Some(&head)),
            std::path::Path::new("/shared/release-checks"),
        )
    });
    assert!(opening.contains("-000016\n"), "{opening}");
    assert_eq!(opening.matches("20261214T000000Z-probe-").count(), 20);
    assert!(opening.contains("The output names no failed job or test."));
    assert!(opening.ends_with("- 3 more failed runs, which the command above lists\n"));
}

#[test]
fn release_gate_loop_switch_answers_mouse_and_keyboard_and_reads_its_state() {
    use crate::{ReleaseGateAction, ReleaseGateControl};
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = release_gate_window();
    window.mutator.open_release_gate();
    window.mutator.read_release_gate_now();
    let switch = ReleaseGateAction::Loop(0);
    assert_eq!(read_loop_switch(&window, "Loop"), Some(false));
    assert!(window
        .mutator
        .window_inventory()
        .controls
        .iter()
        .any(|control| control.target == ClickTarget::ReleaseGate(switch)));

    // The press shows at once. This repository's newest commit carries no
    // supervisor to start, so the loop cannot begin: the switch goes back and
    // the page says why.
    let area = release_gate_control(&window, switch);
    window.click_area(area);
    window.settle_filesystem();
    assert!(window.mutator.release_gate.control.is_empty());
    let notice = window
        .mutator
        .notice
        .as_ref()
        .expect("the refusal")
        .as_str();
    assert!(
        notice.contains("The loop could not be switched on."),
        "{notice}"
    );
    window.mutator.read_release_gate_now();
    assert_eq!(read_loop_switch(&window, "Loop"), Some(false));

    window
        .mutator
        .release_gate
        .control
        .insert("probe".to_owned(), ReleaseGateControl::LoopOn);
    assert_eq!(read_loop_switch(&window, "Loop"), Some(true));
}

/// A loop outlives its page and its window, so whichever window knows of it
/// keeps its asset repositories current once a minute, and none that knows of
/// no running check wakes for it.
#[test]
fn a_window_tends_a_running_check_with_the_page_closed() {
    use crate::release_checks::{
        parse_checks, standing_with_details, CommitCounts, LoopPhase, LoopStatus, ReleaseGateView,
    };
    seeddesk_test_seal::seal_test!();
    let (mut window, head) = release_gate_window();
    let view = |phase| ReleaseGateView {
        canonical: Some(head.clone()),
        home: std::path::PathBuf::from("/shared/release-checks"),
        checks: parse_checks(RELEASE_CHECKS.as_bytes())
            .unwrap()
            .iter()
            .map(|check| {
                standing_with_details(
                    check,
                    &[],
                    Some(&head),
                    CommitCounts::default(),
                    LoopStatus {
                        enabled: phase != LoopPhase::Off,
                        phase,
                        ..LoopStatus::default()
                    },
                )
            })
            .collect(),
        hardware: None,
    };
    assert_eq!(window.mutator.release_gate_deadline(), None);
    let before = seeddesk_core::clock::behaviour();
    window
        .mutator
        .show_release_gate_fixture(view(LoopPhase::Backoff));
    let due = window.mutator.release_gate_deadline().unwrap();
    assert!(due >= before + std::time::Duration::from_secs(60));
    assert!(!window.mutator.release_gate_poll_needed(before));
    assert!(window.mutator.release_gate_poll_needed(due));
    // Another reading of the same loop does not put the refresh off.
    window
        .mutator
        .show_release_gate_fixture(view(LoopPhase::Running));
    assert_eq!(window.mutator.release_gate_deadline(), Some(due));
    window
        .mutator
        .show_release_gate_fixture(view(LoopPhase::Off));
    assert_eq!(window.mutator.release_gate_deadline(), None);

    // A window opening where a check ever ran looks for one still running.
    let shared = tempfile::tempdir().unwrap();
    let due_at_once = |shared: &std::path::Path| {
        crate::frontend::release_gate::ReleaseGateState::over(shared).looks_for_running_checks()
    };
    assert!(!due_at_once(shared.path()));
    std::fs::create_dir_all(shared.path().join("release-checks/loops")).unwrap();
    assert!(due_at_once(shared.path()));
}

/// Every line of the hardware evidence fits its place in both languages, down to the narrowest
/// window, and a screen reader hears it.
#[test]
fn release_gate_hardware_evidence_reads_whole_in_both_languages() {
    use crate::hardware_evidence::{FallbackCause, Freshness, HardwareEvidence, Verdict};
    seeddesk_test_seal::seal_test!();
    let (mut window, head) = release_gate_window();
    let older = "b".repeat(40);
    let mut failing = crate::observed_hardware(
        &older,
        Freshness::Another {
            changed: vec!["src/compositor/hardware/outputs.rs".to_owned()],
        },
    );
    failing.generation = "c".repeat(40);
    failing.left_out_problem = true;
    failing.screens.verdict = Verdict::Problem;
    failing.screens.fallbacks = [
        FallbackCause::WindowPicture,
        FallbackCause::Renderer,
        FallbackCause::Display,
        FallbackCause::DesktopPicture,
        FallbackCause::Unknown,
    ]
    .into_iter()
    .zip(1..)
    .collect();
    failing.screens.displays[1].missing_flips = true;
    failing.xwayland.verdict = Verdict::Problem;
    failing.xwayland.implicit = 12;
    failing.crashes.verdict = Verdict::Problem;
    failing.crashes.broker = 1;
    failing.crashes.later_start = true;
    failing.crashes.renderer_failures = 3;
    failing.crashes.reports_read = false;
    let working = crate::observed_hardware(&head, Freshness::Newest);
    let behind = crate::observed_hardware(&older, Freshness::Unknown);
    window.mutator.open_release_gate();
    window.mutator.read_release_gate_now();
    let mut view = window.mutator.release_gate.view.clone().unwrap();
    for build in [working, behind, failing] {
        view.hardware = Some(HardwareEvidence::Observed(Box::new(build)));
        window.mutator.show_release_gate_fixture(view.clone());
        for (language, title) in [
            (Language::English, "Hardware evidence"),
            (Language::German, "Nachweise auf echter Hardware"),
        ] {
            presentation::with_preferences(&preferences(language), || {
                window.mutator.locale_changed();
                for width in [crate::frontend::MINIMUM_WINDOW.0, 1200] {
                    window.resize(width, 2400);
                    window.draw();
                    let layout = window.mutator.release_gate_layout().unwrap();
                    let from = layout
                        .texts
                        .iter()
                        .position(|text| text.text == title)
                        .unwrap();
                    assert_eq!(layout.evidence.len(), 3, "the whole section is in sight");
                    let font = &window.mutator.font;
                    let theme = crate::mutator_theme();
                    let size = theme.text(theme.typography().flake_hunt.text);
                    for text in &layout.texts[from..] {
                        assert!(
                            text_width(font, &text.text, size) <= text.area.width as f32,
                            "{width}: {text:?}"
                        );
                    }
                    let nodes = window.mutator.reader_description()["nodes"].clone();
                    for text in &layout.texts[from..] {
                        assert!(
                            nodes
                                .as_array()
                                .unwrap()
                                .iter()
                                .any(|node| node["label"] == text.text.as_str()),
                            "no node reads {text:?}"
                        );
                    }
                }
            });
        }
    }
}

/// The open page follows the performance record, and reads it only.
#[test]
fn release_gate_page_follows_the_hardware_records_of_this_computer() {
    use crate::hardware_evidence::{Reader, Sources};
    seeddesk_test_seal::seal_test!();
    let (mut window, head) = release_gate_window();
    let records = tempfile::tempdir().unwrap();
    let performance = records.path().join("performance");
    let reports = records.path().join("reports");
    std::fs::create_dir_all(&performance).unwrap();
    std::fs::create_dir_all(&reports).unwrap();
    window.mutator.release_gate.hardware =
        std::sync::Arc::new(std::sync::Mutex::new(Reader::over(Sources {
            performance: performance.clone(),
            reports,
        })));
    let says = |window: &HeadlessMutator, wanted: &str| {
        let layout = window.mutator.release_gate_layout().unwrap();
        layout.texts.iter().any(|text| text.text.contains(wanted))
    };
    window.resize(1200, 2000);
    window.mutator.open_release_gate();
    window.mutator.read_release_gate_now();
    assert!(says(&window, "Nothing is recorded yet."));

    let snapshot = |sequence: u64, outputs: serde_json::Value| {
        serde_json::json!({
            "schema": seeddesk_core::performance::SNAPSHOT_SCHEMA,
            "sequence": sequence,
            "run_id": "11111111-1111-4111-8111-111111111111",
            "broker_build_id": head,
            "generation_build_id": head,
            "generation_candidate_id": "candidate",
            "captured_unix_seconds": 1_765_740_000 + sequence,
            "interval_seconds": 10.0,
            "graphics": {
                "devices": [{"driver": "amdgpu", "renderer": {
                    "transport": "dma_buf_sync_file", "build_id": head}}],
                "displays": [{"output": "card0_dp_1", "width": 2560, "height": 1440,
                    "refresh_mhz": 144_000, "device": 0}],
            },
            "interval": {"outputs": outputs},
        })
        .to_string()
    };
    let history = performance.join(seeddesk_core::performance::HISTORY_FILE);
    let shown = snapshot(
        1,
        serde_json::json!({"card0_dp_1.daemon_frame": {"count": 3},
            "card0_dp_1.daemon_page_flips": {"count": 3}}),
    );
    seeddesk_atomic_file::write(&history, format!("{shown}\n")).unwrap();
    window.mutator.read_release_gate_now();
    assert!(says(&window, "Screens: working"));
    assert!(says(
        &window,
        "DP-1 · 2560 × 1440 · 144 Hz · 3 pictures of the renderer shown"
    ));

    let refused = snapshot(
        2,
        serde_json::json!({"card0_dp_1.broker_frames.buffer_layout": {"count": 1}}),
    );
    let written = format!("{shown}\n{refused}\n");
    seeddesk_atomic_file::write(&history, &written).unwrap();
    window.mutator.read_release_gate_now();
    assert!(says(&window, "Screens: problem found"));
    assert!(says(
        &window,
        "The hardware evidence below the checks shows a problem."
    ));
    assert_eq!(std::fs::read_to_string(&history).unwrap(), written);
    assert_eq!(std::fs::read_dir(&performance).unwrap().count(), 1);
}

#[test]
fn release_gate_page_shows_each_check_in_its_colour_and_language() {
    seeddesk_test_seal::seal_test!();
    let (mut window, head) = release_gate_window();
    let shared = window.mutator.chat_store.shared_state_directory.clone();
    let failed = record_release_run(&shared, "probe", "failed", &"b".repeat(40), 1);
    record_release_run(&shared, "every-test", "passed", &head, 2);
    let sidebar = window.mutator.sidebar_width;
    window.click_area(crate::release_gate_row_area(sidebar, window.mutator.height));
    assert!(window.mutator.release_gate_open);
    window.mutator.read_release_gate_now();

    let layout = window.mutator.release_gate_layout().unwrap();
    assert_eq!(
        layout
            .cards
            .iter()
            .map(|card| card.colour)
            .collect::<Vec<_>>(),
        [
            crate::release_checks::Colour::Red,
            crate::release_checks::Colour::Green
        ]
    );
    for (language, name, start, status) in [
        (
            Language::English,
            "Probe",
            "Start",
            "Failed on bbbbbbbbbb · ",
        ),
        (
            Language::German,
            "Sonde",
            "Starten",
            "Fehlgeschlagen auf bbbbbbbbbb · ",
        ),
    ] {
        presentation::with_preferences(&preferences(language), || {
            window.mutator.locale_changed();
            window.draw();
            let layout = window.mutator.release_gate_layout().unwrap();
            assert!(layout.texts.iter().any(|text| text.text == name));
            assert!(
                layout
                    .texts
                    .iter()
                    .any(|text| text.text.starts_with(status)),
                "{:?}",
                layout.texts
            );
            let font = &window.mutator.font;
            let size =
                crate::mutator_theme().text(crate::mutator_theme().typography().flake_hunt.text);
            for (action, area, label) in &layout.buttons {
                // The loop switch stands before its label.
                let taken = layout
                    .switches
                    .iter()
                    .find(|(switch, _, _)| switch == action)
                    .map_or(16, |(_, track, _)| track.x + track.width + 8 - area.x);
                assert!(
                    text_width(font, label, size) <= (area.width - taken) as f32,
                    "{label}: {area:?}"
                );
            }
            let controls = window.mutator.window_inventory().controls;
            assert!(
                controls.iter().any(|control| control.label == start
                    && control.target
                        == ClickTarget::ReleaseGate(crate::ReleaseGateAction::Start(0))),
                "{controls:?}"
            );
        });
    }

    // A check that may run several times counts the runs its next press asks for.
    let more = |window: &HeadlessMutator| {
        window
            .mutator
            .release_gate_layout()
            .unwrap()
            .buttons
            .iter()
            .find(|(action, _, _)| *action == crate::ReleaseGateAction::More(1))
            .map(|(_, area, _)| *area)
            .unwrap()
    };
    window.click_area(more(&window));
    window.click_area(more(&window));
    assert_eq!(window.mutator.release_gate.panel.runs_for("every-test"), 3);
    assert!(!window
        .mutator
        .release_gate_layout()
        .unwrap()
        .buttons
        .iter()
        .any(|(action, _, _)| *action == crate::ReleaseGateAction::More(0)));

    let runs = window
        .mutator
        .release_gate_layout()
        .unwrap()
        .buttons
        .iter()
        .find(|(action, _, _)| *action == crate::ReleaseGateAction::Runs(0))
        .map(|(_, area, _)| *area)
        .unwrap();
    window.click_area(runs);
    let ask = window
        .mutator
        .release_gate_layout()
        .unwrap()
        .buttons
        .iter()
        .find(|(action, _, _)| *action == crate::ReleaseGateAction::AskChat(0))
        .map(|(_, area, _)| *area)
        .unwrap();
    window.click_area(ask);
    assert!(window.mutator.picker.is_some());
    let (name, opening) = window.mutator.release_gate.chat.clone().unwrap();
    assert_eq!(name, "Release Gate: Probe");
    assert!(opening.contains(&format!(
        "release_checks.py\" --home '{}' show {failed}",
        shared.join("release-checks").display()
    )));
    assert!(opening.contains("- job-a: FAILED: boom"));
    window.mutator.close_picker();
    assert!(window.mutator.release_gate.chat.is_none());

    window.press_key(Keysym::Escape, None);
    assert!(!window.mutator.release_gate_open);
}

#[test]
fn retained_settings_and_dialog_errors_switch_language_without_touching_drafts() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let draft = "Keep {count} /mnt/User Ö\u{301}";
    let opaque = "External English diagnostic {error} /home/User/Save.txt Ö\u{301}".repeat(500);
    presentation::with_preferences(&preferences(Language::English), || {
        window.mutator.settings_open = true;
        window.mutator.add_settings_mount();
        assert_eq!(
            window.mutator.settings.error.as_deref(),
            Some("Type a directory path to mount, absolute or under ~/.")
        );
        window.mutator.settings.path_editor.insert_str(draft);
        window.mutator.new_app = Some(NewAppForm::default());
        let form = window.mutator.new_app.as_mut().unwrap();
        form.description.insert_str(draft);
        form.error = Some(panels_localization::new_app_refusal_notice(
            "empty_title",
            &NewAppLocation::SeedDesk,
        ));
        window.mutator.template_store_error = Some(panels_localization::notice_with_heading(
            "dialog.error.read_templates",
            &[("detail", &opaque)],
            None,
            "dialog.error.read_templates.overflow",
        ));
    });
    presentation::with_preferences(&preferences(Language::German), || {
        window.mutator.locale_changed();
        assert_eq!(
            window.mutator.settings.error.as_deref(),
            Some("Geben Sie einen Verzeichnispfad zum Einbinden ein, absolut oder unter ~/.")
        );
        let form = window.mutator.new_app.as_ref().unwrap();
        assert!(form
            .error
            .as_deref()
            .unwrap()
            .starts_with("Geben Sie der App einen Titel."));
        assert_eq!(form.description.text().as_bytes(), draft.as_bytes());
        let error = window.mutator.template_store_error.as_deref().unwrap();
        assert!(error.starts_with("Die gespeicherten Vorlagen konnten nicht gelesen werden:"));
        assert!(error.ends_with(&opaque));
        assert_eq!(
            window.mutator.settings.path_editor.text().as_bytes(),
            draft.as_bytes()
        );
    });
    presentation::with_preferences(&preferences(Language::English), || {
        window.mutator.locale_changed();
        assert!(window
            .mutator
            .template_store_error
            .as_deref()
            .unwrap()
            .ends_with(&opaque));
        assert_eq!(
            window
                .mutator
                .new_app
                .as_ref()
                .unwrap()
                .description
                .text()
                .as_bytes(),
            draft.as_bytes()
        );
    });
}

#[test]
fn manager_display_switch_keeps_episode_identity_and_canonical_selected_log_bytes() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let log = "Canonical external activity Save {value0} /exact/User.log Ö\u{301}";
    presentation::with_preferences(&preferences(Language::English), || {
        window
            .mutator
            .merge_manager_model
            .apply_event(&test_phase_change(1, 1000, test_working_phase()));
        window
            .mutator
            .merge_manager_model
            .apply_activity(&test_activity_stream("opaque-stream", 1000, &[log]));
        window.mutator.open_manager_event(0);
    });
    let key = window.mutator.merge_manager_model.entries[0].key;
    let canonical_lines = window
        .mutator
        .manager_detail
        .as_ref()
        .unwrap()
        .lines
        .clone();
    presentation::with_preferences(&preferences(Language::German), || {
        window.mutator.locale_changed();
        window
            .mutator
            .merge_manager_model
            .apply_event(&test_phase_change(2, 1001, test_working_phase()));
        let entries = &window.mutator.merge_manager_model.entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, key);
        assert_eq!(entries[0].title, "Building and testing");
        assert_eq!(
            crate::manager::manager_display_title(
                &entries[0].title,
                entries[0].title_source.as_ref()
            ),
            "Build und Tests"
        );
        assert!(window
            .mutator
            .merge_manager_model
            .phase_line(1001)
            .contains("Build und Tests"));
        let detail = window.mutator.manager_detail.as_ref().unwrap();
        assert_eq!(detail.lines, canonical_lines);
        assert!(detail.lines.iter().any(|line| line == log));
        assert_eq!(
            crate::manager::manager_display_title(&detail.title, detail.title_source.as_ref()),
            "Build und Tests"
        );
        assert!(
            crate::manager_identity_label(detail.identity_facts.as_ref().unwrap())
                .contains("läuft")
        );
    });
    presentation::with_preferences(&preferences(Language::English), || {
        window.mutator.locale_changed();
        assert_eq!(
            window.mutator.manager_detail.as_ref().unwrap().lines,
            canonical_lines
        );
        assert_eq!(window.mutator.merge_manager_model.entries[0].key, key);
    });
}

#[test]
fn german_question_controls_keep_authored_choices_and_send_the_exact_decline() {
    seeddesk_test_seal::seal_test!();
    use crate::questions::{Question, QuestionCard, QuestionOption, QuestionOrigin, QuestionState};
    let mut window = HeadlessMutator::open();
    window.focus();
    window.resize(640, 480);
    let index = window.store_chat("00000000000000000000000000324002");
    window.mutator.select_chat(index);
    window.attach_host(index);
    let authored = "Which Save {count} /exact/Path Ö\u{301}?";
    let choice = "External agent choice /home/Exact.txt";
    let card = QuestionCard {
        key: "00000000000000000000000000324003".to_owned(),
        connection: "opaque-connection".to_owned(),
        thread: "opaque-thread".to_owned(),
        turn: "opaque-turn".to_owned(),
        item: "opaque-item".to_owned(),
        delegated: false,
        origin: QuestionOrigin::AsyncMessage,
        state: QuestionState::Pending,
        reply: None,
        replied_at_unix_ms: None,
        routing: Default::default(),
        wishlist: None,
        dependency_approval: None,
        questions: vec![Question {
            id: "opaque-question-id".to_owned(),
            header: "Agent header Save".to_owned(),
            text: authored.to_owned(),
            options: vec![QuestionOption {
                label: choice.to_owned(),
                description: "Agent description {name}".to_owned(),
            }],
        }],
    };
    let canonical = serde_json::to_vec(&card).unwrap();
    window
        .mutator
        .request_private_chat_host(
            index,
            ChatHostWireCommand::Snapshot {
                since_revision: None,
                after_transcript_ordinal: None,
                merge_manager_hold: None,
                question_routing: None,
                merge_manager_socket: None,
            },
        )
        .unwrap();
    let request = window.host_request().unwrap();
    let mut response = test_snapshot_response("Independent work continues".into());
    response.revision = window.mutator.chats[index].shared.host_revision + 1;
    response.request_id = Some(request.request_id.clone());
    response
        .guardian_epoch
        .clone_from(&request.host.guardian_epoch);
    let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload.as_mut() else {
        unreachable!()
    };
    snapshot.identity.clone_from(&request.identity);
    snapshot.host_pid = request.host.host_pid;
    snapshot.revision = response.revision;
    snapshot.questions = vec![card.clone()];
    window.answer_host(request, response);
    window.mutator.poll_frontend_host_operations();
    window.mutator.reconcile_question_panel();
    let present = |window: &mut HeadlessMutator| window.present_questions();
    presentation::with_preferences(&preferences(Language::English), || {
        present(&mut window);
        let (_, _, area) = window
            .mutator
            .question_geometry(QuestionControl::Open(0, 0));
        window.click_area(area);
        window
            .mutator
            .insert_question_text("User answer {value0} /user/Keep.txt Ö\u{301}");
    });
    let draft = window.mutator.field_chat().unwrap().input.text().to_owned();
    presentation::with_preferences(&preferences(Language::German), || {
        window.mutator.locale_changed();
        let viewport = window.mutator.question_viewport().unwrap();
        if viewport.extra > 0 {
            let notches = viewport.extra / seeddesk_ui::appearance::metric(36) + 1;
            assert!(notches <= 64, "the small card needs bounded wheel input");
            window.wheel(
                (
                    f64::from(viewport.viewport.x + 10),
                    f64::from(viewport.viewport.y + 10),
                ),
                notches,
            );
        }
        present(&mut window);
        let (label, _, decline) = window.mutator.question_geometry(QuestionControl::Decline);
        assert_eq!(label, "Ablehnen");
        assert!(window.mutator.question_viewport().unwrap().whole(decline));
        let (_, _, send) = window.mutator.question_geometry(QuestionControl::Send);
        assert!(
            text_width(
                &window.mutator.font,
                panels_localization::text("question.send_one"),
                seeddesk_ui::appearance::text_pixels(13.0)
            ) <= send.width as f32
        );
        assert_eq!(
            serde_json::to_vec(&window.mutator.chats[index].shared.questions[0]).unwrap(),
            canonical
        );
        assert_eq!(
            window.mutator.field_chat().unwrap().input.text().as_bytes(),
            draft.as_bytes()
        );
        window.click_area(decline);
        let request = window.host_request().expect("decline reaches the host");
        assert!(
            matches!(request.command, ChatHostWireCommand::QuestionReply { key, answers: None, .. } if key == card.key)
        );
    });
}

#[test]
fn oversized_account_name_keeps_a_complete_heading_and_exact_bytes_after_live_change() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let name = "Save {label} /exact/User Ö\u{301}\n".repeat(512);
    let detail = "external: Refresh tries again. Save {count}";
    presentation::with_preferences(&preferences(Language::English), || {
        window.mutator.settings.error = Some(panels_localization::notice_with_heading(
            "settings.error.rename",
            &[("label", &name)],
            Some(detail.into()),
            "settings.error.rename.overflow",
        ));
        assert!(window
            .mutator
            .settings
            .error
            .as_deref()
            .unwrap()
            .starts_with(
                "The account name could not be stored. Original name and diagnostic details:\n\n"
            ));
    });
    for language in [Language::German, Language::English] {
        presentation::with_preferences(&preferences(language), || {
            window.mutator.locale_changed();
            assert!(
                window
                    .mutator
                    .settings
                    .error
                    .as_ref()
                    .unwrap()
                    .retained_bytes()
                    >= 2 * name.len()
            );
            let error = window.mutator.settings.error.as_deref().unwrap();
            let heading = if language == Language::German {
                "Der Kontoname konnte nicht gespeichert werden. Ursprünglicher Name und Diagnoseangaben:"
            } else {
                "The account name could not be stored. Original name and diagnostic details:"
            };
            assert_eq!(error, format!("{heading}\n\n{name}\n\n{detail}"));
            assert!(panels_localization::is_notice_source(
                window.mutator.settings.error.as_ref().unwrap(),
                "settings.error.rename",
                &[("label", &name)],
                "settings.error.rename.overflow"
            ));
            assert!(!panels_localization::is_notice_source(
                window.mutator.settings.error.as_ref().unwrap(),
                "settings.error.rename",
                &[("label", "a different name")],
                "settings.error.rename.overflow"
            ));
        });
    }
}

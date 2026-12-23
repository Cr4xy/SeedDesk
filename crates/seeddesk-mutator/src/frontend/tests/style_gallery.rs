//! The Mutator's real frontend over fixed conversations and controls.
use super::*;
use seeddesk_ui::appearance::theme::probe as gallery_theme; // style-gallery: theme
use seeddesk_ui::appearance::{self, Snapshot, TextSize};

struct Restore(Snapshot);
impl Drop for Restore {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

#[test]
fn style_gallery_mutator() {
    seeddesk_test_seal::seal_test!();
    let _restore = Restore(appearance::current());
    let pictures = std::env::var_os("SEEDDESK_APP_FRAME_DIR").is_some();
    let checked = TextSize::CHECKED
        .map(|size| (size, false))
        .into_iter()
        .chain([(TextSize::STANDARD, true)]);
    let checked = gallery_theme::style_gallery_profiles(checked); // style-gallery: theme
    for (size, contrast) in checked {
        if !pictures && (size != TextSize::STANDARD || contrast) {
            continue;
        }
        let profile = format!(
            "text-{}{}",
            size.percent(),
            if contrast { "-contrast" } else { "" }
        );
        let mut window = chat_row_gallery::gallery();
        // The harness's unavailable executables live in a fresh temporary
        // directory. The Settings path fields are fixture data as well.
        for (backend, executable) in [
            (Backend::Codex, "codex"),
            (Backend::Claude, "claude"),
            (Backend::Gemini, "agy"),
        ] {
            window.mutator.settings.provider_defaults.insert(
                backend,
                PathBuf::from("/opt/seeddesk/gallery").join(executable),
            );
        }
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        snapshot.preferences.high_contrast = contrast;
        let snapshot = gallery_theme::style_gallery(snapshot); // style-gallery: theme
        appearance::adopt(snapshot);
        window.resize(1200, 1000);
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("chat-list-{profile}"));
        let index = window.store_started_chat(
            "0000000000000000000000000000ffff",
            "A style gallery conversation",
        );
        window.mutator.select_chat(index);
        let chat = &mut window.mutator.chats[index].chat;
        chat.messages = [
            (Speaker::User, "Give my desktop a futuristic look."),
            (Speaker::Agent, "I’ll paint each surface and compare it with Original.\n\nA paragraph with **bold**, *italic*, `code` and a [link](https://example.invalid/).\n\n```rust\nlet theme = Original;\n```"),
            (Speaker::System, "The gallery comparison finished."),
            (Speaker::Failure, "The preview could not start. Read the retained output."),
            (Speaker::Instruction, "The Mutator merged the project into this chat. Resolve the conflicts."),
        ].into_iter().map(|(speaker, text)| ChatMessage { speaker, text: text.into(), item_id: None, model: None, at_unix_ms: Some(1_700_000_000_000) }).collect();
        chat.invalidate_layout();
        for (index, status) in [
            crate::ActivityStatus::Started,
            crate::ActivityStatus::Completed,
            crate::ActivityStatus::Failed,
            crate::ActivityStatus::Interrupted,
        ]
        .into_iter()
        .enumerate()
        {
            let mut event = crate::ActivityEvent {
                model: AgentModel::CodexSol,
                backend: crate::RecordedBackend::Codex,
                turn: 1,
                call: format!("gallery-{index}"),
                status: crate::ActivityStatus::Started,
                category: Some(crate::ActivityCategory::Test),
                tool: Some("exec_command".into()),
                summary: Some("Render the style gallery".into()),
                command: Some("make style-gallery THEME=original".into()),
                command_truncated: false,
                commentary: Some("Reading the painter fixtures.".into()),
                target: None,
                result_bytes: Some(1024),
                after_transcript_ordinal: Some(1),
                at_unix_ms: 1_700_000_000_000,
            };
            chat.activity.apply(&event);
            event.status = status;
            chat.activity.apply(&event);
        }
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("transcript-{profile}"));
        let first = window.window_frame();
        window.mutator.frames.invalidate();
        window.draw();
        let second = window.window_frame();
        assert_eq!(
            first.differing_pixels(&second, None),
            0,
            "an unchanged fixture repaints identical pixels"
        );
        if !pictures {
            continue;
        }
        let chat = &mut window.mutator.chats[index].chat;
        chat.toggle_provider_activity_block(crate::ProviderActivityBlockKey {
            after_transcript_ordinal: 1,
        });
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("transcript-activity-{profile}"));
        window.mutator.chats[index]
            .chat
            .toggle_provider_activity_block(crate::ProviderActivityBlockKey {
                after_transcript_ordinal: 1,
            });
        window.mutator.open_chat_settings_menu();
        window.keep_frame(&format!("chat-settings-card-{profile}"));
        window.mutator.close_chat_settings_menu();
        window.mutator.chats[index].shared.pending_diagnostic =
            Some(test_diagnostic_consent_wire());
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("diagnostic-card-{profile}"));
        window.mutator.chats[index].shared.pending_diagnostic = None;
        window.mutator.chats[index].shared.pending_soak = Some(test_soak_consent_wire());
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("soak-card-{profile}"));
        window.mutator.chats[index].shared.pending_soak = None;
        window.mutator.chats[index].shared.pending_prepared_chat =
            Some(prepared_chat_consent_projection(
                "gallery-request".into(),
                ChatAgent::chosen(AgentModel::CodexSol),
                "Paint the shared app controls and compare them with Original.",
                2_000,
            ));
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("prepare-chat-card-{profile}"));
        window.mutator.chats[index].shared.pending_prepared_chat = None;
        let mut changes = test_changed_files_panel();
        changes.chat = window.mutator.chats[index].identity().into();
        window.mutator.changed_files = Some(changes);
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("changes-card-{profile}"));
        window.mutator.changed_files = None;
        let card = crate::questions::QuestionCard::asked_with_tool(
            vec![crate::questions::Question {
                id: "direction".into(),
                header: "Appearance".into(),
                text: "Choose the direction for this desktop’s theme.".into(),
                options: vec![
                    crate::questions::QuestionOption {
                        label: "Calm (Recommended)".into(),
                        description: "Keep clear edges and restrained colour.".into(),
                    },
                    crate::questions::QuestionOption {
                        label: "Bright".into(),
                        description: "Use a vivid accent.".into(),
                    },
                ],
            }],
            false,
            None,
        )
        .unwrap();
        window.mutator.chats[index].shared.questions = vec![card];
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("question-footer-{profile}"));
        window.mutator.question_presentation.presented();
        window.advance(Duration::from_millis(500));
        window.mutator.advance_question_presentation();
        window.mutator.act_on_question(QuestionControl::Open(0, 0));
        window.keep_frame(&format!("question-card-{profile}"));
        window.mutator.close_question();
        window.mutator.chats[index].shared.questions.clear();
        let plan = crate::plan::Plan::new(1_700_000_000_000);
        let update = crate::plan::tools::parse_update(&serde_json::json!({"title":"Style gallery", "sections":[{"title":"Paint and compare", "items":[{"title":"Read the painters", "status":"done"}, {"title":"Render every surface", "status":"doing"}, {"title":"Review the pixel differences"}]}]})).unwrap();
        plan.apply(
            &update,
            &crate::plan::Checked {
                now_unix_ms: 1_700_000_000_000,
                is_own_child: &|_| false,
                is_on_branch: &|_| false,
            },
        )
        .unwrap();
        window.mutator.chats[index].chat.plan = Some(plan);
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("plan-card-{profile}"));
        for (name, page) in [
            ("general", SettingsPage::General),
            ("storage", SettingsPage::Storage),
            ("providers", SettingsPage::Providers),
            ("backup", SettingsPage::Backup),
            ("servers", SettingsPage::Servers),
        ] {
            window.mutator.settings_open = true;
            window.mutator.settings.page = page;
            window.mutator.frames.invalidate();
            window.keep_frame(&format!("settings-{name}-{profile}"));
        }
        window.mutator.settings.page = SettingsPage::Providers;
        let form = &mut window.mutator.settings.git_identity;
        form.problem = Some("Git does not know your email address yet.".to_owned());
        form.name = Editor::with_text("Ada Lovelace".to_owned());
        form.email = Editor::default();
        form.focused = Some(crate::GitIdentityField::Email);
        form.error = Some(
            "Git refuses the name and email address set for your commits: \
             unable to auto-detect email address."
                .to_owned(),
        );
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("settings-providers-git-identity-{profile}"));
        window.mutator.settings.git_identity = Default::default();
    }
}

#[test]
fn style_gallery_mutator_surfaces() {
    seeddesk_test_seal::seal_test!();
    let _restore = Restore(appearance::current());
    let pictures = std::env::var_os("SEEDDESK_APP_FRAME_DIR").is_some();
    let checked = TextSize::CHECKED
        .map(|size| (size, false))
        .into_iter()
        .chain([(TextSize::STANDARD, true)]);
    let checked = gallery_theme::style_gallery_profiles(checked); // style-gallery: theme
    for (size, contrast) in checked {
        if !pictures && (size != TextSize::STANDARD || contrast) {
            continue;
        }
        let profile = format!(
            "text-{}{}",
            size.percent(),
            if contrast { "-contrast" } else { "" }
        );
        let mut window = chat_row_gallery::gallery();
        // The picker names each provider's program, which the harness keeps
        // in a fresh temporary directory: name fixed ones instead.
        for (backend, executable) in [
            (Backend::Codex, "codex"),
            (Backend::Claude, "claude"),
            (Backend::Gemini, "agy"),
        ] {
            window.mutator.settings.provider_defaults.insert(
                backend,
                PathBuf::from("/opt/seeddesk/gallery").join(executable),
            );
        }
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        snapshot.preferences.high_contrast = contrast;
        let snapshot = gallery_theme::style_gallery(snapshot); // style-gallery: theme
        appearance::adopt(snapshot);
        window.resize(1200, 1000);
        let index =
            window.store_started_chat("0000000000000000000000000000fffe", "A style gallery chat");
        window.mutator.select_chat(index);
        window.mutator.frames.invalidate();

        window.mutator.open_picker();
        window.keep_frame(&format!("picker-{profile}"));
        window.mutator.close_picker();

        window.mutator.open_new_app_picker();
        window.keep_frame(&format!("new-app-{profile}"));
        window.mutator.close_picker();

        window
            .mutator
            .open_chat_menu((40.0, f64::from(chat_list_top(false) + 10)));
        window.keep_frame(&format!("chat-menu-{profile}"));
        window.mutator.close_chat_menu();

        window
            .mutator
            .template_store
            .save("Gallery", "A template the gallery keeps")
            .unwrap();
        window.mutator.templates = window.mutator.template_store.load().unwrap();
        window.mutator.open_template_picker();
        window.keep_frame(&format!("templates-{profile}"));
        window.mutator.close_template_dialog();

        window.mutator.window_question = Some(WindowQuestion::Archive(ArchiveConfirmation {
            scroll: 0,
            chats: vec![crate::ConcernedChat {
                chat: window.mutator.chats[index].identity().to_owned(),
                title: window.mutator.chats[index].chat.title(),
                concerns: vec![ArchiveConcern::Working],
                keeps_worktree: false,
            }],
        }));
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("archive-{profile}"));
        for (tag, language) in [
            ("en", seeddesk_locale::Language::English),
            ("de", seeddesk_locale::Language::German),
        ] {
            let preferences = seeddesk_locale::Preferences {
                language,
                ..seeddesk_locale::Preferences::default()
            };
            seeddesk_locale::presentation::with_preferences(&preferences, || {
                window.mutator.window_question =
                    Some(WindowQuestion::LetWrite(WriteConfirmation {
                        chat: window.mutator.chats[index].identity().to_owned(),
                        title: window.mutator.chats[index].chat.title(),
                        path: PathBuf::from("/home/person/dotfiles/fish/config.fish"),
                        link: Some(PathBuf::from("/home/person/.config/fish/config.fish")),
                        scroll: 0,
                    }));
                window.mutator.frames.invalidate();
                window.keep_frame(&format!("path-write-{tag}-{profile}"));
            });
        }
        window.mutator.window_question = None;

        window.mutator.manager_open = true;
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("merge-manager-{profile}"));
        window.mutator.manager_open = false;

        for (moment, view) in [
            ("stopped", gallery_flake_hunt(&window, false)),
            ("running", gallery_flake_hunt(&window, true)),
        ] {
            window.mutator.open_flake_hunt();
            window.mutator.show_flake_hunt_fixture(view);
            window.mutator.flake_hunt.as_mut().unwrap().repair_model = Some(gallery_repair_model());
            window.mutator.frames.invalidate();
            window.keep_frame(&format!("flake-hunt-{moment}-{profile}"));
            window.mutator.close_flake_hunt();
        }

        window.mutator.open_test_jobs();
        window.keep_frame(&format!("test-jobs-{profile}"));
        window.mutator.close_test_jobs();

        keep_fleet_frames(&mut window, &profile);
        keep_job_history_frames(&mut window, &profile);

        window.mutator.open_wishlist();
        window.keep_frame(&format!("wishlist-{profile}"));
        window.mutator.wishlist = None;

        window.mutator.open_release_gate();
        window
            .mutator
            .show_release_gate_fixture(gallery_release_gate());
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("release-gate-{profile}"));
        window.mutator.release_gate.panel.open_runs = Some("all-tests".to_owned());
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("release-gate-runs-{profile}"));
        let mark = window.mutator.release_gate_layout().unwrap().marks[4].area;
        window.move_pointer_through(&[(
            f64::from(mark.x + mark.width / 2),
            f64::from(mark.y + mark.height / 2),
        )]);
        assert_eq!(window.mutator.hovered.release_gate_mark, Some(4));
        window.keep_frame(&format!("release-gate-run-hover-{profile}"));
        window.move_pointer_through(&[(1.0, 1.0)]);
        window.mutator.release_gate.panel.open_runs = None;
        window.mutator.release_gate.panel.scroll = usize::MAX;
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("release-gate-hardware-{profile}"));
        window.mutator.release_gate.panel.scroll = 0;
        window.resize(900, 1000);
        window.mutator.frames.invalidate();
        window.keep_frame(&format!("release-gate-narrow-{profile}"));
        window.resize(1200, 1000);
        window.mutator.close_release_gate();
        window.mutator.frames.invalidate();
    }
}

/// One check in every standing the Release Gate page draws, each in another
/// state of its loop.
fn gallery_release_gate() -> crate::release_checks::ReleaseGateView {
    use crate::release_checks::{
        parse_checks, standing_with_details, CommitCounts, LoopPhase, LoopStatus, ReleaseGateView,
        Run,
    };
    const CHECKS: &str = r#"{"schema": 1, "checks": [
        {"id": "all-tests", "name": {"en": "All tests"}, "repeatable": true,
         "description": {"en": "Runs every test job of SeedDesk once, ignoring earlier passes."}},
        {"id": "install-mint", "name": {"en": "Fresh install: Linux Mint"}, "repeatable": false,
         "description": {"en": "Installs SeedDesk into a fresh Linux Mint virtual machine as the README says."}},
        {"id": "install-arch", "name": {"en": "Fresh install: Arch Linux"}, "repeatable": false,
         "description": {"en": "Installs SeedDesk into a fresh Arch Linux virtual machine as the README says."}},
        {"id": "install-fedora", "name": {"en": "Fresh install: Fedora"}, "repeatable": true,
         "description": {"en": "Installs SeedDesk into a fresh Fedora virtual machine as the README says."}},
        {"id": "install-debian", "name": {"en": "Fresh install: Debian"}, "repeatable": false,
         "description": {"en": "Installs SeedDesk into a fresh Debian virtual machine as the README says."}}
    ]}"#;
    let commit = |letter: char| letter.to_string().repeat(40);
    let head = commit('a');
    // Each letter is one run, oldest first: passed, failed, mixed or running.
    let runs = |check: &str, outcomes: &str, on: &str| -> Vec<Run> {
        outcomes
            .bytes()
            .zip(on.bytes())
            .enumerate()
            .map(|(index, (outcome, letter))| {
                let (outcome, letter) = (char::from(outcome), char::from(letter));
                let ended = 1_765_670_400_000_u64 + index as u64 * 4_500_000;
                let attempt = |number: usize, failed: bool| {
                    serde_json::json!({
                        "number": number,
                        "state": if failed { "failed" } else { "passed" },
                        "steps": [{"command": ["make"], "exit_code": i32::from(failed),
                            "log": "run.log", "artifacts": null,
                            "failures": if failed {
                                vec!["vm-desktop-network-shares: the share did not mount"]
                            } else {
                                Vec::new()
                            }}],
                    })
                };
                let (state, attempts) = match outcome {
                    'p' => ("passed", vec![attempt(1, false)]),
                    'm' => ("failed", vec![attempt(1, false), attempt(2, true)]),
                    'r' => ("running", Vec::new()),
                    _ => ("failed", vec![attempt(1, true)]),
                };
                serde_json::from_value(serde_json::json!({
                    "schema": 1,
                    "run_id": format!("20261214T000000Z-{check}-{index:06x}"),
                    "check": check,
                    "commit": commit(letter),
                    "runs": attempts.len().max(1),
                    "continuous": letter == 'a',
                    "artifacts_pruned": outcome == 'f' && index < 12,
                    "state": state,
                    "requested_unix_ms": ended,
                    "started_unix_ms": ended,
                    "finished_unix_ms": (outcome != 'r').then_some(ended),
                    "supervisor_pid": null,
                    "detail": null,
                    "attempts": attempts,
                }))
                .expect("a gallery run")
            })
            .rev()
            .collect()
    };
    let looping = |enabled, phase| LoopStatus {
        enabled,
        phase,
        consecutive_failures: 3,
        backoff_seconds: 300,
        next_run_unix_ms: Some(1_765_740_000_000),
        ..LoopStatus::default()
    };
    let states = [
        (
            "pppfppmpfppfpr",
            "ccccbbbaaaaaaa",
            looping(true, LoopPhase::Running),
        ),
        ("ppffff", "bbaaaa", looping(true, LoopPhase::Backoff)),
        (
            "fppppppr",
            "caaaaaaa",
            looping(false, LoopPhase::StoppingAfterRun),
        ),
        ("fpp", "cbb", LoopStatus::default()),
        ("", "", LoopStatus::default()),
    ];
    let checks = parse_checks(CHECKS.as_bytes()).expect("the gallery's checks");
    ReleaseGateView {
        checks: checks
            .iter()
            .zip(states)
            .map(|(check, (outcomes, on, status))| {
                standing_with_details(
                    check,
                    &runs(&check.id, outcomes, on),
                    Some(&head),
                    CommitCounts::default(),
                    status,
                )
            })
            .collect(),
        hardware: Some(gallery_hardware(&head)),
        canonical: Some(head),
        home: PathBuf::from("/opt/seeddesk/gallery/release-checks"),
    }
}

/// A build behind canonical that worked on the displays and failed with X11
/// programs, so the section shows every tone.
fn gallery_hardware(head: &str) -> crate::hardware_evidence::HardwareEvidence {
    use crate::hardware_evidence::{Freshness, HardwareEvidence, Verdict};
    let mut build = crate::observed_hardware(
        &"b".repeat(40),
        Freshness::Another {
            changed: vec![format!("{head}/outputs.rs")],
        },
    );
    build.xwayland.verdict = Verdict::Problem;
    build.xwayland.implicit = 12;
    build.crashes.verdict = Verdict::NoEvidence;
    build.crashes.reports_read = false;
    HardwareEvidence::Observed(Box::new(build))
}

/// High contrast darkens every surface; a status that only its colour and
/// shape tell has to stay bright on it.
#[test]
fn release_gate_statuses_stand_out_with_and_without_high_contrast() {
    seeddesk_test_seal::seal_test!();
    let _restore = Restore(appearance::current());
    let mut window = crate::frontend::headless::HeadlessMutator::open();
    window.resize(1200, 1000);
    for contrast in [false, true] {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.high_contrast = contrast;
        appearance::adopt(snapshot);
        window.mutator.open_release_gate();
        window
            .mutator
            .show_release_gate_fixture(gallery_release_gate());
        window.mutator.frames.invalidate();
        window.draw();
        let layout = window.mutator.release_gate_layout().unwrap();
        let frame = window.window_frame();
        let at = |x: i32, y: i32| {
            let (crate::Color(red, green, blue), _) = frame.pixel(x as u32, y as u32);
            [red, green, blue]
        };
        let ground = {
            let area = layout.cards[0].area;
            at(area.x + area.width / 2, area.y + 6)
        };
        let stands_out = |what: &str, x: i32, y: i32| {
            let ratio = appearance::contrast_ratio(at(x, y), ground);
            assert!(
                ratio >= appearance::theme::readability::MARK,
                "{what} reads {ratio:.2}:1, high contrast {contrast}"
            );
        };
        for card in &layout.cards {
            let (area, colour) = (card.area, card.colour);
            stands_out(
                &format!("{colour:?}'s rim"),
                area.x + area.width / 2,
                area.y,
            );
            stands_out(
                &format!("{colour:?}'s bar"),
                area.x + 9,
                area.y + area.height / 2,
            );
        }
        for mark in &layout.marks {
            let y = match mark.kind {
                crate::ReleaseGateMarkKind::Failed => mark.area.y + mark.area.height - 4,
                crate::ReleaseGateMarkKind::Running => mark.area.y + mark.area.height / 2,
                _ => mark.area.y + 4,
            };
            stands_out(
                &format!("{:?}", mark.kind),
                mark.area.x + mark.area.width / 2,
                y,
            );
        }

        // The hardware evidence stands below the cards, on bands of its own.
        window.mutator.release_gate.panel.scroll = usize::MAX;
        window.mutator.frames.invalidate();
        window.draw();
        let layout = window.mutator.release_gate_layout().unwrap();
        let frame = window.window_frame();
        let at = |x: i32, y: i32| {
            let (crate::Color(red, green, blue), _) = frame.pixel(x as u32, y as u32);
            [red, green, blue]
        };
        assert_eq!(
            layout
                .evidence
                .iter()
                .map(|(_, colour)| *colour)
                .collect::<Vec<_>>(),
            [
                crate::release_checks::Colour::Yellow,
                crate::release_checks::Colour::Red,
                crate::release_checks::Colour::Grey
            ]
        );
        for (disc, colour) in &layout.evidence {
            let middle = disc.y + disc.height / 2;
            let ratio = appearance::contrast_ratio(at(disc.x + 1, middle), at(disc.x - 6, middle));
            assert!(
                ratio >= appearance::theme::readability::MARK,
                "{colour:?}'s disc reads {ratio:.2}:1, high contrast {contrast}"
            );
        }
        window.mutator.release_gate.panel.scroll = 0;
    }
}

/// The job whose history the gallery unfolds: a guest that runs for minutes,
/// so every figure of its history has something to show.
const GALLERY_JOB: &str = "vm-desktop-network-shares";

fn write_job_history(shared: &std::path::Path, now: u64) {
    const RUNS: u64 = 24;
    let hour = 3_600_000;
    let rows: Vec<_> = (0..RUNS)
        .map(|index| {
            // Fixed figures that wander like real ones, with no random source.
            let wobble = ((index * 7919) % 13) as f64 / 13.0;
            let ended = now - (RUNS - index) * 14 * hour + (index * 37 % 11) * hour / 3;
            let seconds = 380.0 + 140.0 * wobble + index as f64 * 3.0;
            let failed = matches!(index, 6 | 17);
            serde_json::json!({
                "run": format!("{:016}-{:016x}", ended - (seconds * 1000.0) as u64, index + 1),
                "job": GALLERY_JOB,
                "machine": if index == 11 { "build-server" } else { "local" },
                "outcome": if failed { "failed" } else { "passed" },
                "start_ms": ended - (seconds * 1000.0) as u64,
                "end_ms": ended,
                "metrics": {
                    "seconds": seconds,
                    "cpu_seconds": seconds * (1.3 + 0.3 * wobble),
                    "average_cpus": 1.3 + 0.3 * wobble,
                    "memory_peak_bytes": 5_100_000_000.0 + 400_000_000.0 * wobble,
                },
            })
        })
        .collect();
    crate::test_jobs::publish_test_run_index(shared, "store", &rows, &[], serde_json::Value::Null);
}

fn keep_job_history_frames(window: &mut crate::frontend::headless::HeadlessMutator, profile: &str) {
    use crate::test_jobs::history::{self, JobKey};
    let shared = window.mutator.chat_store.shared_state_directory.clone();
    let now = now_unix_ms();
    write_job_history(&shared, now);
    window.mutator.open_test_jobs();
    let panel = window.mutator.test_jobs.as_mut().unwrap();
    panel.tab = crate::TestJobsTab::Jobs;
    panel.snapshot = Some(crate::test_jobs::Snapshot {
        definitions: ["build-rust-mutator", GALLERY_JOB, "tests-mutator-ui"]
            .into_iter()
            .map(|id| crate::test_jobs::Definition {
                id: id.to_owned(),
                kind: if id.starts_with("vm-") { "vm" } else { "build" }.to_owned(),
                depends_on: Vec::new(),
            })
            .collect(),
        ..Default::default()
    });
    let key = JobKey::of(GALLERY_JOB);
    let mut detail = crate::TestJobDetail::new(GALLERY_JOB.to_owned());
    let read = |detail: &mut crate::TestJobDetail| {
        detail.cache = Some(
            history::prepare(
                &shared,
                &detail.query,
                &[],
                now,
                &std::sync::atomic::AtomicBool::new(false),
                None,
            )
            .unwrap(),
        );
        detail.dirty = false;
        detail.checked_at = now;
        detail.invalidate_lines();
    };
    read(&mut detail);
    panel.details.insert(key, detail);
    window.mutator.next_test_jobs_refresh =
        seeddesk_core::clock::behaviour() + Duration::from_secs(3600);
    window.mutator.frames.invalidate();
    window.keep_frame(&format!("test-jobs-history-{profile}"));
    window.mutator.test_jobs.as_mut().unwrap().scroll = 16;
    window.mutator.frames.invalidate();
    window.keep_frame(&format!("test-jobs-history-runs-{profile}"));
    window.mutator.test_jobs.as_mut().unwrap().scroll = 0;
    let panel = window.mutator.test_jobs.as_mut().unwrap();
    let detail = panel.details.get_mut(&key).unwrap();
    detail.change(crate::HistoryAction::Run(0));
    read(detail);
    window.mutator.frames.invalidate();
    window.keep_frame(&format!("test-jobs-run-{profile}"));
    window.mutator.close_test_jobs();
}

/// When the gallery's fleet observation was read, so every time it shows is
/// the same in every picture.
const GALLERY_FLEET_NOW: f64 = 1_794_330_000.0;

fn gallery_sdscheduler_status(moment: &str) -> serde_json::Value {
    let priority = "0000000000000000000000000000b003";
    let working = "0000000000000000000000000000b001";
    let gib = 1_u64 << 30;
    match moment {
        "busy" => serde_json::json!({
            "done": true,
            "protocol_version": 1,
            "slots": 4,
            "draining": false,
            "active": [
                {
                    "id": 1,
                    "worktree": format!("/tmp/worktrees/{priority}/checkout"),
                    "chat_id": priority,
                    "base": "abc",
                    "commit": "7d820cbfa3d3365492c5ed23ba26f169b4e5dfb8",
                    "seconds": 210.0,
                    "extra_builds": 0,
                    "jobs": {"running": 2, "waiting": 3},
                    "cancelling": false,
                    "home": "local",
                    "priority": [0, 100, -1],
                    "queue": "main"
                },
                {
                    "id": 2,
                    "worktree": format!("/tmp/worktrees/{working}/checkout"),
                    "chat_id": working,
                    "base": "abc",
                    "commit": "7d820cbfa3d3365492c5ed23ba26f169b4e5dfb8",
                    "seconds": 80.0,
                    "extra_builds": 0,
                    "jobs": {"running": 0, "waiting": 5},
                    "cancelling": false,
                    "home": "buildhost",
                    "priority": [0, 0, -3],
                    "queue": "side"
                }
            ],
            "waiting": [
                {
                    "id": 3,
                    "worktree": "/tmp/app-rebuilds",
                    "jobs": 8,
                    "seconds": 40.0,
                    "priority": [0, -50],
                    "request_kind": "app_build",
                    "queue": "main"
                }
            ],
            "queues": {
                "main": {"active": 1, "waiting": 1, "cpu": 10.5},
                "side": {"active": 1, "waiting": 0, "cpu": 4.0}
            },
            "runs": [
                {
                    "request": 1,
                    "job": "tests-mutator-ui",
                    "run": "r1",
                    "runner": "local",
                    "extra": false,
                    "on_luck": false,
                    "seconds": 140.0,
                    "remaining": 240.0,
                    "cpu": 6.5,
                    "ram": 4 * gib,
                    "swap": 0
                },
                {
                    "request": 1,
                    "job": "vm-desktop-network-shares",
                    "run": "r2",
                    "runner": "buildhost",
                    "extra": false,
                    "on_luck": false,
                    "seconds": 190.0,
                    "remaining": 230.0,
                    "cpu": 4.0,
                    "ram": 6 * gib,
                    "swap": 0
                }
            ],
            "machines": [
                {
                    "runner": "local",
                    "running": 1,
                    "state": "online",
                    "free": {"cpu": 18.0, "cpuCount": 32, "ram": 48 * gib, "swap": 0, "disks": {}}
                },
                {
                    "runner": "buildhost",
                    "running": 1,
                    "state": "online",
                    "vm_jobs": true,
                    "free": {"cpu": 20.0, "cpuCount": 32, "ram": 40 * gib, "swap": 0, "disks": {}}
                }
            ]
        }),
        "rebuilds" => serde_json::json!({
            "done": true,
            "protocol_version": 1,
            "slots": 4,
            "draining": false,
            "active": [
                {
                    "id": 4,
                    "worktree": "/tmp/app-rebuilds",
                    "base": "abc",
                    "commit": "7d820cbfa3d3365492c5ed23ba26f169b4e5dfb8",
                    "seconds": 25.0,
                    "extra_builds": 0,
                    "jobs": {"running": 0, "waiting": 6},
                    "cancelling": false,
                    "home": "local",
                    "priority": [0, -50],
                    "request_kind": "app_build",
                    "queue": "main"
                }
            ],
            "waiting": [],
            "queues": {"main": {"active": 1, "waiting": 0, "cpu": 0.0}},
            "runs": [],
            "machines": [
                {
                    "runner": "local",
                    "running": 0,
                    "state": "online",
                    "free": {"cpu": 30.0, "cpuCount": 32, "ram": 60 * gib, "swap": 0, "disks": {}}
                },
                {
                    "runner": "buildhost",
                    "running": 0,
                    "state": "online",
                    "vm_jobs": true,
                    "free": {"cpu": 32.0, "cpuCount": 32, "ram": 60 * gib, "swap": 0, "disks": {}}
                }
            ]
        }),
        _ => serde_json::json!({
            "done": true,
            "protocol_version": 1,
            "slots": 4,
            "draining": false,
            "active": [],
            "waiting": [],
            "queues": {},
            "runs": [],
            "machines": [
                {
                    "runner": "local",
                    "running": 0,
                    "state": "online",
                    "free": {"cpu": 31.0, "cpuCount": 32, "ram": 62 * gib, "swap": 0, "disks": {}}
                },
                {
                    "runner": "buildhost",
                    "running": 0,
                    "state": "online",
                    "vm_jobs": true,
                    "free": {"cpu": 32.0, "cpuCount": 32, "ram": 62 * gib, "swap": 0, "disks": {}}
                }
            ]
        }),
    }
}

fn gallery_repair_model() -> AgentModel {
    PickerGrid::every_backend()
        .choices()
        .find_map(|choice| match choice {
            PickerChoice::Single(model) => Some(model),
            PickerChoice::Mixed => None,
        })
        .unwrap()
}

fn gallery_flake_hunt(
    window: &crate::frontend::headless::HeadlessMutator,
    running: bool,
) -> crate::flake_hunt::HuntView {
    use crate::flake_hunt::{
        Attempt, Claim, ClaimState, HuntMode, HuntOptions, HuntState, HuntStatus, HuntView,
        LaneState, RunningRecord,
    };
    if !running {
        return HuntView {
            status: HuntStatus::NeverStarted,
            state: None,
            reports: Vec::new(),
            claims: Vec::new(),
            supervisor_alive: false,
            chats: BTreeMap::new(),
        };
    }
    let now = crate::now_unix_ms();
    let minutes_ago = |minutes: u64| now.saturating_sub(minutes * 60_000);
    let chat = |index: usize| window.mutator.chats[index].identity().to_owned();
    let claim = |job: &str,
                 chat: String,
                 state: ClaimState,
                 automatic: bool,
                 attempts: Vec<Attempt>| Claim {
        schema: 1,
        job: job.to_owned(),
        hunt_id: Some("gallery".to_owned()),
        proposed_source: None,
        handled_through: 0,
        state,
        chat: Some(chat),
        automatic,
        landed_oid: (state == ClaimState::Landed).then(|| "3f2a9c1d0b7e".repeat(3)),
        settled_unix_ms: 0,
        attention: (!automatic)
            .then(|| "The chat asked whether the test may wait for the share to mount.".to_owned()),
        attempts,
        handled: Vec::new(),
        preparation: None,
    };
    let attempt = |chat: String, minutes: u64, outcome: &str| Attempt {
        chat,
        report: "gallery#0001".to_owned(),
        started_unix_ms: minutes_ago(minutes),
        outcome: outcome.to_owned(),
    };
    let mut state = HuntState {
        options: HuntOptions {
            mode: HuntMode::Repair,
            repair_model: Some(gallery_repair_model()),
        },
        hunt_id: "gallery".to_owned(),
        head: Some("b".repeat(40)),
        phase: "hunting".to_owned(),
        started_at: (minutes_ago(125) / 1000) as f64,
        ..HuntState::default()
    };
    for (job, streak, runs, failures, status) in [
        ("tests-mutator-ui", 0, 14, 2, "parked"),
        ("vm-desktop-network-shares", 3, 5, 1, "running"),
        ("tests-gate-scripts", 12, 13, 1, "running"),
        ("tests-workflow", 0, 0, 0, "idle"),
        ("vm-files-dialogs", 4, 4, 0, "idle"),
        ("tests-desktop-headless", 9, 9, 0, "idle"),
        ("tests-appearance", 11, 11, 0, "idle"),
        ("tests-locale", 15, 15, 0, "done"),
    ] {
        state.lanes.insert(
            job.to_owned(),
            LaneState {
                streak,
                runs,
                failures,
                status: status.to_owned(),
                family: if job.starts_with("vm-") {
                    "vm"
                } else {
                    "tests"
                }
                .to_owned(),
                ..LaneState::default()
            },
        );
    }
    for (job, stuck) in [
        ("vm-desktop-network-shares", Some(7)),
        ("tests-gate-scripts", None),
    ] {
        state.running.insert(
            job.to_owned(),
            RunningRecord {
                run: 1,
                family: "tests".to_owned(),
                started_at: 0.0,
                scheduler_state: Some("running".to_owned()),
                stuck_report: stuck,
            },
        );
    }
    HuntView {
        status: HuntStatus::Running,
        state: Some(state),
        reports: Vec::new(),
        claims: vec![
            claim(
                "tests-mutator-ui",
                chat(0),
                ClaimState::Investigating,
                true,
                vec![attempt(chat(0), 40, "")],
            ),
            claim(
                "vm-desktop-network-shares",
                chat(1),
                ClaimState::Investigating,
                false,
                vec![attempt(chat(1), 75, "")],
            ),
            claim(
                "tests-gate-scripts",
                chat(2),
                ClaimState::Landed,
                true,
                vec![
                    attempt(chat(2), 115, "Landed in an earlier commit"),
                    attempt(chat(2), 95, "Landed in this commit"),
                ],
            ),
        ],
        supervisor_alive: true,
        chats: BTreeMap::new(),
    }
}

fn keep_fleet_frames(window: &mut crate::frontend::headless::HeadlessMutator, profile: &str) {
    let shared = window.mutator.chat_store.shared_state_directory.clone();
    let canonical = window.mutator.project_root.clone();
    for (moment, tabs) in [
        (
            "busy",
            &[
                (crate::TestJobsTab::Running, "running"),
                (crate::TestJobsTab::Queue, "queue"),
            ][..],
        ),
        ("rebuilds", &[(crate::TestJobsTab::Queue, "rebuilds")][..]),
        ("idle", &[(crate::TestJobsTab::Running, "idle")][..]),
    ] {
        let _server = crate::test_jobs::serve_test_sdscheduler_status(
            &shared,
            gallery_sdscheduler_status(moment),
        );
        let mut snapshot = crate::test_jobs::read(&shared, &canonical, &[]);
        snapshot.read_unix = GALLERY_FLEET_NOW;
        snapshot.servers = vec![crate::gate_runners::ListedServer::new("buildhost")];
        for (tab, name) in tabs {
            window.mutator.open_test_jobs();
            window.mutator.next_test_jobs_refresh =
                seeddesk_core::clock::behaviour() + Duration::from_secs(3600);
            let panel = window.mutator.test_jobs.as_mut().unwrap();
            panel.tab = *tab;
            panel.snapshot = Some(snapshot.clone());
            window.mutator.frames.invalidate();
            window.keep_frame(&format!("test-jobs-fleet-{name}-{profile}"));
            window.mutator.close_test_jobs();
        }
    }
}

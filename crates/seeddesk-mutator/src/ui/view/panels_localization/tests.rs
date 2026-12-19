use seeddesk_locale::{presentation, Language, Preferences};

#[test]
fn typed_plan_display_keeps_instructions_and_tool_output_fixed() {
    use crate::plan::finish::{EarlierFact, FinishFacts, GateFact, OfferFact};
    use crate::plan::{CurrentItem, PlanSummary};
    let title = "Save {count} /home/Plan.md Ö\u{301}";
    let summary = PlanSummary {
        done: 1,
        total: 3,
        blocked: 1,
        current: Some(CurrentItem {
            id: "B2".into(),
            title: title.into(),
            doing: true,
        }),
        updated_unix_ms: 0,
    };
    let facts = FinishFacts::Root {
        flake_gate: None,
        gate: GateFact::Running {
            finished: Some((2, 4)),
        },
        offer: OfferFact::Nothing,
        earlier: Some(EarlierFact::WithManager),
    };
    let original = crate::plan::finish::steps(&facts);
    presentation::with_preferences(
        &Preferences {
            language: Language::German,
            ..Preferences::default()
        },
        || {
            let line = crate::plan_summary_label(&summary);
            assert_eq!(line, format!("1/3 · jetzt B2 {title} · 1 blockiert"));
            let display = crate::plan_finish_display_steps(&facts);
            assert_eq!(display[0].note, "2 von 4 Aufträgen");
            assert_eq!(display[0].state, original[0].state);
            assert_eq!(
                display[2].note,
                "ein früherer Stand liegt beim Merge Manager"
            );
            assert_eq!(crate::plan::finish::steps(&facts), original);
        },
    );
}

#[test]
fn a_completed_review_display_ignores_gate_and_flake_facts_in_every_language() {
    use crate::plan::finish::{
        self, FinishFacts, FinishStep, FlakeFact, GateFact, ReportFact, StepState,
    };

    for (language, label) in [
        (Language::English, "review completed"),
        (Language::German, "Prüfung abgeschlossen"),
    ] {
        presentation::with_preferences(
            &Preferences {
                language,
                ..Preferences::default()
            },
            || {
                for gate_mode in crate::ChildGateMode::ALL {
                    for gate in [
                        GateFact::NotYet,
                        GateFact::Running { finished: None },
                        GateFact::Running {
                            finished: Some((2, 4)),
                        },
                        GateFact::Accepted,
                    ] {
                        for flake_gate in [
                            None,
                            Some(FlakeFact::Owed { remaining: 1 }),
                            Some(FlakeFact::Owed { remaining: 2 }),
                            Some(FlakeFact::Running),
                            Some(FlakeFact::Satisfied),
                        ] {
                            let facts = FinishFacts::Child {
                                gate_mode,
                                flake_gate,
                                gate,
                                report: ReportFact::Reviewed,
                            };
                            let original = finish::steps(&facts);
                            assert_eq!(
                                crate::plan_finish_display_steps(&facts),
                                [FinishStep {
                                    label,
                                    state: StepState::Done,
                                    note: "nothing to merge".to_owned(),
                                }],
                                "{language:?}, {facts:?}"
                            );
                            assert_eq!(finish::steps(&facts), original);
                        }
                    }
                }
            },
        );
    }
}

#[test]
fn german_gate_job_plural_and_large_grouped_count_keep_their_values() {
    use seeddesk_workflow::live_gate::GateJobCounts;
    let preferences = Preferences {
        language: Language::German,
        region: Some(seeddesk_locale::Region::Germany),
        ..Preferences::default()
    };
    presentation::with_preferences(&preferences, || {
        for count in [1, 2] {
            let jobs = GateJobCounts {
                passed: count,
                ..GateJobCounts::default()
            };
            let expected = if count == 1 {
                "1 von 1 Auftrag bestanden"
            } else {
                "2 von 2 Aufträgen bestanden"
            };
            assert_eq!(crate::running_gate_jobs_label(&jobs), expected);
        }
        assert_eq!(
            seeddesk_locale::presentation::preferences().number_text(&u64::MAX.to_string(), true),
            "18.446.744.073.709.551.615"
        );
    });
}

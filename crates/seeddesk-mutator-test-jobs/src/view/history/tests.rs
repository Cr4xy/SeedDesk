use super::*;
use seeddesk_mutator_paint::test_support::test_font;

fn notes(shared: &std::path::Path, job: &str) -> Vec<String> {
    let mut detail = Detail::new(job.to_owned());
    detail.cache = Some(
        crate::test_jobs::history::prepare(
            shared,
            &detail.query,
            &[],
            1_790_000_000_000,
            &AtomicBool::new(false),
            None,
        )
        .unwrap(),
    );
    detail.dirty = false;
    let font = test_font();
    lines(JobKey::of(job), &detail, &|_| None, &font, 1000)
        .into_iter()
        .filter_map(|line| match line {
            TestJobsLine::History(line) => match line.as_ref() {
                HistoryLine::Note { text, .. } => Some(text.clone()),
                _ => None,
            },
            other => panic!("not a history line: {other:?}"),
        })
        .collect()
}

#[test]
fn a_history_says_when_the_scheduler_has_not_published_its_runs_or_is_still_reading_them() {
    seeddesk_test_seal::seal_test!();
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    assert_eq!(
        notes(shared, "build"),
        ["The test scheduler has not published its run history yet. This job's runs appear here once it has."]
    );
    crate::test_jobs::publish_test_run_index(shared, "store", &[], &[], serde_json::Value::Null);
    assert_eq!(
        notes(shared, "build"),
        ["No measurements recorded in this period. Future runs will appear here."],
        "a published history directory without the job's runs has none in any period"
    );
}

#[test]
fn every_result_a_run_can_carry_is_said_in_words() {
    assert_eq!(outcome_label("passed"), "Passed");
    assert_eq!(outcome_label("failed"), "Failed");
    assert_eq!(outcome_label("stopped"), "Stopped");
    assert_eq!(outcome_label("host-unavailable"), "Host unavailable");
}

#[test]
fn outcomes_show_in_their_tone_and_filter_cycles_only_real_outcomes() {
    assert_eq!(
        outcome_of("failed"),
        Outcome {
            words: "Failed".to_owned(),
            tone: Tone::Failed,
        }
    );
    assert_eq!(outcome_of("passed").tone, Tone::Plain);
    assert_eq!(outcome_of("stopped").tone, Tone::Muted);
    assert_eq!(outcome_of("host-unavailable").tone, Tone::Muted);

    let prepared = crate::test_jobs::history::Prepared {
        total: 4,
        outcomes: [("passed", 1), ("failed", 2), ("stopped", 1)]
            .into_iter()
            .map(|(outcome, count)| (outcome.to_owned(), count))
            .collect(),
        ..Default::default()
    };
    let runs = history_tiles(&prepared).remove(0);
    assert_eq!(
        (runs.caption.as_str(), runs.split, runs.tone),
        ("1 passed · 2 failed", Some((1, 2, 4)), Tone::Failed)
    );

    let mut detail = Detail::new("build".to_owned());
    let mut offered = Vec::new();
    for _ in 0..8 {
        detail.change(HistoryAction::Outcome);
        match &detail.query.outcome {
            Some(outcome) => offered.push(outcome.clone()),
            None => break,
        }
    }
    assert_eq!(
        offered,
        ["passed", "failed", "stopped", "host-unavailable"],
        "the result filter offers every result SDScheduler records, then all again"
    );
}

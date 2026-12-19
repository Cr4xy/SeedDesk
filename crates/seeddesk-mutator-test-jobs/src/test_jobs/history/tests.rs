use super::*;
use serde_json::json;
use std::fs;

#[test]
fn streaming_percentiles_stay_bounded_and_follow_the_distribution_in_either_order() {
    for reversed in [false, true] {
        let mut envelope = Envelope::default();
        for i in 1..=10000 {
            let value = if reversed { 10001 - i } else { i };
            envelope.add(Point {
                at: i,
                value: value as f64,
                run: i.to_string(),
                failed: false,
            });
        }
        let series = envelope.finish();
        assert!((series.median - 5000.0).abs() < 50.0);
        assert!((series.p95 - 9500.0).abs() < 50.0);
        assert_eq!(series.points.first().unwrap().at, 1);
        assert_eq!(series.points.last().unwrap().at, 10000);
        assert!(series.points.len() <= BINS * 2 + 2);
    }
}

const JOB: &str = "tests-fixture";
const NOW: u64 = 1_790_000_000_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

fn ago(milliseconds: i64) -> i64 {
    NOW as i64 - milliseconds
}

fn job_rows() -> Vec<Value> {
    use crate::test_jobs::new_test_run_row;
    let mut on_server = new_test_run_row("final-1", JOB, "server-a", ago(3 * DAY), 400.0);
    on_server["outcome"] = json!("failed");
    on_server["metrics"]["memory_peak_bytes"] = json!(4096);
    let mut stopped = new_test_run_row("final-3", JOB, "local", ago(HOUR), 5.0);
    stopped["outcome"] = json!("stopped");
    stopped["end_ms"] = Value::Null;
    vec![
        new_test_run_row("old-0", JOB, "local", ago(60 * DAY), 20.0),
        new_test_run_row("old-1", JOB, "local", ago(20 * DAY), 30.0),
        on_server,
        new_test_run_row("final-2", JOB, "local", ago(2 * HOUR), 410.0),
        stopped,
    ]
}

fn publish(shared: &Path, rows: &[Value]) {
    crate::test_jobs::publish_test_run_index(shared, "store", rows, &[], Value::Null);
}

fn listed() -> Vec<crate::gate_runners::ListedServer> {
    vec![crate::gate_runners::ListedServer::new("server-a")]
}

fn read(shared: &Path, query: &Query) -> Cached {
    prepare(shared, query, &listed(), NOW, &AtomicBool::new(false), None).unwrap()
}

#[test]
fn a_jobs_runs_are_read_from_sdscheduler_csv_history_and_filtered_by_window_outcome_and_host() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let mut query = Query::new(JOB.to_owned());

    let absent = read(shared, &query);
    assert_eq!(absent.prepared.index, Index::NotPublished);
    assert_eq!(absent.prepared.total, 0);

    publish(shared, &job_rows());
    query.days = None;
    let all = read(shared, &query);
    let prepared = &all.prepared;
    assert_eq!(prepared.index, Index::Ready);
    assert_eq!(prepared.total, 5);
    assert_eq!(
        prepared.outcomes,
        BTreeMap::from([
            ("failed".to_owned(), 1),
            ("passed".to_owned(), 3),
            ("stopped".to_owned(), 1),
        ])
    );
    assert_eq!(
        prepared
            .hosts
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["This computer", "server-a"]
    );
    // Newest first; timeless run last.
    assert_eq!(prepared.runs[0].metrics["seconds"], 410.0);
    assert_eq!(prepared.runs[0].place(), "This computer");
    assert_eq!(prepared.runs[1].metrics["seconds"], 400.0);
    assert_eq!(prepared.runs[1].place(), "server-a");
    assert_eq!(prepared.runs[1].outcome, "failed");
    assert_eq!(prepared.runs[1].metrics["memory_peak_bytes"], 4096.0);
    assert_eq!(prepared.runs[1].metrics["actual_average_cpus"], 2.0);
    assert!(!prepared.runs[4].timed);

    let mut counts = Vec::new();
    for days in [Some(1), Some(7), Some(30)] {
        query.days = days;
        counts.push(read(shared, &query).prepared.total);
    }
    assert_eq!(counts, [1, 2, 3]);

    query.days = None;
    query.host = Some("server-a".to_owned());
    assert_eq!(read(shared, &query).prepared.total, 1);
    query.host = None;
    query.outcome = Some("failed".to_owned());
    assert_eq!(read(shared, &query).prepared.total, 1);
    query.outcome = Some("stopped".to_owned());
    assert_eq!(read(shared, &query).prepared.total, 1);
    query.outcome = None;
    query.window = Some((NOW - 4 * 86_400_000, NOW - 86_400_000));
    assert_eq!(read(shared, &query).prepared.total, 1);
}

#[test]
fn a_chart_has_one_point_per_timed_run_and_a_selected_run_shows_its_own_figures_alone() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    publish(shared, &job_rows());
    let mut query = Query::new(JOB.to_owned());
    query.days = None;
    let all = read(shared, &query);
    let seconds = &all.prepared.series["seconds"];
    assert_eq!(
        seconds.count, 4,
        "one point per timed run; the timeless run is counted but not charted"
    );
    assert_eq!(seconds.max, 410.0);
    let failed_id = all
        .prepared
        .runs
        .iter()
        .find(|r| r.outcome == "failed")
        .unwrap()
        .id
        .clone();

    query.run = Some(failed_id.clone());
    let one = read(shared, &query);
    let selected = one.prepared.selected.as_ref().expect("the run is found");
    assert_eq!(selected.id, failed_id);
    assert_eq!(selected.metrics["seconds"], 400.0);
    assert_eq!(selected.metrics["memory_peak_bytes"], 4096.0);
    assert!(one.prepared.series.is_empty());
}

#[test]
fn a_runs_machine_is_named_as_the_page_names_it() {
    let listed = listed();
    let named = |runner: &str| {
        let row = HistoryRow {
            runner: runner.to_owned(),
            timestamp_ms: Some(NOW as i64),
            cpu_avg_cores: Some(1.0),
            ram_peak_bytes: None,
            ram_avg_bytes: None,
            disk_peak_bytes: None,
            duration_seconds: Some(1.0),
            exit_status: Some(0),
            dirty: false,
        };
        run(&row, JOB, 0, &listed).place()
    };
    assert_eq!(named("local"), "This computer");
    assert_eq!(named("server-a"), "server-a");
    let hashed = crate::gate_runners::venue("server-a");
    assert_eq!(named(&hashed), "server-a");
    let gone = crate::gate_runners::venue("gone");
    assert_eq!(named(&gone), "A server no longer listed");
    assert_eq!(named("buildhost@10.0.0.2"), "buildhost@10.0.0.2");
}

#[test]
fn export_writes_every_matching_run_row_and_never_replaces_a_file_without_consent() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let mut rows = job_rows();
    rows.extend((0..200).map(|index| {
        crate::test_jobs::new_test_run_row(
            &format!("many-{index}"),
            JOB,
            "local",
            ago(90 * DAY + index * 1000),
            1.0,
        )
    }));
    publish(shared, &rows);
    let mut query = Query::new(JOB.to_owned());
    query.days = None;
    let destination = shared.join("export.jsonl");
    export(shared, &query, &listed(), NOW, &destination, false).unwrap();
    let written: Vec<Value> = fs::read_to_string(&destination)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(written.len(), 205, "every row, not the chart's envelope");

    query.outcome = Some("failed".to_owned());
    let failed = shared.join("failed.jsonl");
    export(shared, &query, &listed(), NOW, &failed, false).unwrap();
    let text = fs::read_to_string(&failed).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("\"failed\""), "{text}");

    seeddesk_atomic_file::write(&destination, "keep this").unwrap();
    assert!(export(shared, &query, &listed(), NOW, &destination, false).is_err());
    assert_eq!(fs::read_to_string(&destination).unwrap(), "keep this");
    export(shared, &query, &listed(), NOW, &destination, true).unwrap();
    assert_eq!(fs::read_to_string(&destination).unwrap(), text);
}

#[test]
fn a_read_is_kept_while_the_jobs_csv_files_stay_the_same_and_cancellation_stops_it() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let rows = job_rows();
    publish(shared, &rows);
    let query = Query::new(JOB.to_owned());
    let cancel = AtomicBool::new(false);
    let first = prepare(shared, &query, &listed(), NOW, &cancel, None).unwrap();
    let graph = first.prepared.clone();
    assert_eq!(graph.total, 3);
    let kept = prepare(
        shared,
        &query,
        &listed(),
        NOW + 60_000,
        &cancel,
        Some(first),
    )
    .unwrap();
    assert!(
        Arc::ptr_eq(&graph, &kept.prepared),
        "a clock tick alone does not read again"
    );

    let mut more = rows.clone();
    more.push(crate::test_jobs::new_test_run_row(
        "final-5",
        JOB,
        "local",
        ago(HOUR / 4),
        3.0,
    ));
    publish(shared, &more);
    let newer = prepare(shared, &query, &listed(), NOW, &cancel, Some(kept)).unwrap();
    assert!(!Arc::ptr_eq(&graph, &newer.prepared));
    assert_eq!(newer.prepared.total, 4);

    // A run that leaves the 30-day rolling window expires on the manual clock.
    let later = prepare(
        shared,
        &query,
        &listed(),
        NOW + 18 * 86_400_000,
        &cancel,
        Some(newer),
    )
    .unwrap();
    assert_eq!(later.prepared.total, 3);

    assert!(prepare(shared, &query, &listed(), NOW, &AtomicBool::new(true), None).is_err());
}

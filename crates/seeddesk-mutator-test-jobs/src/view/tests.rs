use super::fixtures::*;
use super::*;
use seeddesk_mutator_paint::test_support::test_font;

#[test]
fn history_chart_targets_cover_band_boundaries_once_and_fit_a_narrow_view() {
    seeddesk_test_seal::seal_test!();
    use crate::test_jobs::history::{JobKey, Point, Series};
    use std::sync::Arc;
    let key = JobKey::of("chart-boundaries");
    let points: Vec<_> = [0, 26, 27, 28, 29, 30, 55, 56, 57, 84, 112]
        .into_iter()
        .enumerate()
        .map(|(index, y)| Point {
            at: index as u64 * 1000,
            value: (1.0 - f64::from(y) / 112.0) * 100.0,
            run: index.to_string(),
            failed: index == 3,
        })
        .collect();
    let series = Arc::new(Series {
        count: points.len() as u64,
        points,
        min: 0.0,
        max: 100.0,
        mean: 50.0,
        median: 50.0,
        p95: 100.0,
    });
    let chart = Arc::new(history::chart("seconds", &series, None, None));
    for width in [80, 600] {
        let band = metric(28);
        let list = Area {
            x: 20,
            y: 70,
            width: metric(width),
            height: i32::from(history::CHART_BANDS) * band,
        };
        let mut counts = vec![0; series.points.len()];
        for index in 0..history::CHART_BANDS {
            let area = Area {
                y: list.y + i32::from(index) * band,
                height: band,
                ..list
            };
            let line = history::HistoryLine::Chart {
                key,
                chart: chart.clone(),
                band: index,
            };
            for (action, hit, _) in history::buttons(&line, &area, &list) {
                let TestJobsAction::History(_, HistoryAction::Point(index)) = action else {
                    panic!("expected a point target");
                };
                counts[usize::from(index)] += 1;
                assert!(hit.x >= list.x && hit.x + hit.width <= list.x + list.width);
                assert!(hit.y >= list.y && hit.y + hit.height <= list.y + list.height);
                assert!(hit.width > 0 && hit.height > 0);
            }
        }
        assert!(
            counts.iter().all(|count| *count == 1),
            "{width}: {counts:?}"
        );
    }
}

#[test]
fn a_charts_axes_count_in_round_steps_of_a_unit_that_suits_its_values() {
    seeddesk_test_seal::seal_test!();
    use crate::test_jobs::history::{Point, Series};
    use std::sync::Arc;
    let series = |name: &str, values: &[f64]| {
        let points: Vec<_> = values
            .iter()
            .enumerate()
            .map(|(index, value)| Point {
                at: 1_000_000 + index as u64 * 3_600_000,
                value: *value,
                run: index.to_string(),
                failed: false,
            })
            .collect();
        let series = Arc::new(Series {
            count: points.len() as u64,
            min: values.iter().copied().fold(f64::MAX, f64::min),
            max: values.iter().copied().fold(0.0, f64::max),
            mean: 0.0,
            median: values[values.len() / 2],
            p95: 0.0,
            points,
        });
        history::chart(name, &series, None, None)
    };
    let time = series("seconds", &[150.0, 420.0, 610.0]);
    assert_eq!(time.low, 0.0);
    assert!(time.high >= 610.0);
    assert!(
        time.values.iter().all(|(_, label)| label.ends_with(" min")),
        "{:?}",
        time.values
    );
    let gib = 1024.0 * 1024.0 * 1024.0;
    let memory = series("memory_peak_bytes", &[4.8 * gib, 5.0 * gib, 5.1 * gib]);
    assert!(
        memory.low > 4.0 * gib && memory.high <= 5.5 * gib,
        "{memory:?}"
    );
    assert!(memory
        .values
        .iter()
        .all(|(_, label)| label.ends_with(" GiB")));
    assert_eq!(
        memory.values.first().map(|(value, _)| *value),
        Some(memory.low)
    );
    assert!(time.times.iter().all(|(_, label)| label.contains(':')));
}

#[test]
fn an_unfolded_history_reads_as_figures_a_chart_and_a_table_of_runs() {
    seeddesk_test_seal::seal_test!();
    use crate::test_jobs::history::{self as data, JobKey};
    use std::sync::atomic::AtomicBool;
    let job = "tests-history-view";
    let key = JobKey::of(job);
    let temporary = tempfile::tempdir().unwrap();
    let now = 1_767_268_800_000_u64;
    let listed = [crate::gate_runners::ListedServer::new("workstation")];
    let workstation = crate::gate_runners::venue("workstation");
    let rows: Vec<_> = (0..6_i64)
        .map(|index| {
            let ended = now as i64 - 3_600_000 * (6 - index);
            serde_json::json!({
                "run": format!("final-{index}"), "job": job, "machine": workstation, "host": null,
                "outcome": if index == 2 { "failed" } else { "passed" },
                "start_ms": ended - 400_000, "end_ms": ended, "restored": false, "imported": false,
                "mode": {"family": "tests", "phase": "run", "scope": "full"},
                "owner": "gate 0123456789ab", "commit": "abc", "sequence": index,
                "metrics": {"seconds": 400.0 + index as f64, "memory_peak_bytes": 5e9,
                            "average_cpus": 1.5, "cpu_seconds": 600.0},
            })
        })
        .collect();
    crate::test_jobs::publish_test_run_index(
        temporary.path(),
        "store",
        &rows,
        &[],
        serde_json::Value::Null,
    );
    let mut detail = TestJobDetail::new(job.to_owned());
    let read = |detail: &mut TestJobDetail| {
        detail.cache = Some(
            data::prepare(
                temporary.path(),
                &detail.query,
                &listed,
                now,
                &AtomicBool::new(false),
                None,
            )
            .unwrap(),
        );
        detail.dirty = false;
        detail.invalidate_lines();
    };
    read(&mut detail);
    let font = test_font();
    let lines_of = |detail: &TestJobDetail| -> Vec<_> {
        history::lines(key, detail, &titles, &font, 1000)
            .into_iter()
            .map(|line| match line {
                TestJobsLine::History(line) => line,
                other => panic!("not a history line: {other:?}"),
            })
            .collect()
    };
    let lines = lines_of(&detail);
    let tiles = lines
        .iter()
        .find_map(|line| match line.as_ref() {
            history::HistoryLine::Tiles(tiles) => Some(tiles.clone()),
            _ => None,
        })
        .expect("figures head the history");
    assert_eq!(tiles[0].value, "6");
    assert_eq!(tiles[0].caption, "5 passed · 1 failed");
    assert_eq!(tiles[1].label, "Typical time");
    assert!(tiles[1].value.starts_with("6 min"), "{:?}", tiles[1]);
    let bands = lines
        .iter()
        .filter(|line| matches!(line.as_ref(), history::HistoryLine::Chart { .. }))
        .count();
    assert_eq!(bands, usize::from(history::CHART_BANDS));
    let rows: Vec<_> = lines
        .iter()
        .filter_map(|line| match line.as_ref() {
            history::HistoryLine::Run { cells, .. } => Some(cells.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[3].outcome.tone, history::Tone::Failed, "newest first");
    assert_eq!(rows[0].time, "6 min 45 s");
    assert_eq!(rows[0].memory, "4.7 GiB");
    assert!(rows[0].place.contains("workstation"));
    let area = Area {
        x: 0,
        y: 0,
        width: 1000,
        height: metric(30),
    };
    let row = lines
        .iter()
        .find(|line| matches!(line.as_ref(), history::HistoryLine::Run { .. }))
        .unwrap();
    assert_eq!(
        history::buttons(row, &area, &area)[0].0,
        TestJobsAction::History(key, HistoryAction::Run(0))
    );
    detail.change(HistoryAction::Run(0));
    read(&mut detail);
    let run = lines_of(&detail);
    assert!(
        matches!(run[0].as_ref(), history::HistoryLine::Title { title, .. } if title.contains("Run")),
        "{:?}",
        run[0]
    );
    let figures = run
        .iter()
        .find_map(|line| match line.as_ref() {
            history::HistoryLine::Tiles(tiles) => Some(tiles.clone()),
            _ => None,
        })
        .expect("the run's own figures");
    assert_eq!(figures[0].label, "Time");
    assert!(figures[0].value.starts_with("6 min 45"), "{:?}", figures[0]);
    assert!(
        run.iter().all(|line| !matches!(
            line.as_ref(),
            history::HistoryLine::Chart { .. }
                | history::HistoryLine::Run { .. }
                | history::HistoryLine::Heading { .. }
        )),
        "{run:?}"
    );
}

#[test]
fn a_runs_owner_is_named_as_the_running_page_names_it_never_by_its_identity() {
    seeddesk_test_seal::seal_test!();
    use crate::test_jobs::history::{self as data, JobKey};
    let job = "a-fast";
    let key = JobKey::of(job);
    let now = 1_790_000_000_000_u64;
    let owners = [
        CHAT_IDENTITY,
        "fedcba9876543210fedcba9876543210",
        "merge-manager",
        "hunt:0a1b",
        "gate 0123456789ab",
    ];
    let runs: Vec<data::Run> = owners
        .iter()
        .zip(1_u64..)
        .map(|(owner, hours)| {
            let ended = now - hours * 3_600_000;
            data::Run {
                id: format!("final-{hours}"),
                at: ended - 5_000,
                ended,
                timed: true,
                outcome: "passed".to_owned(),
                host: "This computer".to_owned(),
                venue: LOCAL_VENUE.to_owned(),
                commit: "abc".to_owned(),
                owner: (*owner).to_owned(),
                chat: crate::test_jobs::fleet::chat_identity(owner).then(|| (*owner).to_owned()),
                metrics: std::collections::BTreeMap::from([("seconds".to_owned(), 5.0)]),
                raw: serde_json::json!({"run": format!("final-{hours}"), "owner": owner}),
            }
        })
        .collect();
    let mut panel = on(TestJobsTab::Jobs);
    let mut detail = TestJobDetail::new(job.to_owned());
    detail.query.days = None;
    detail.cache = Some(data::Cached::from_prepared(
        detail.query.clone(),
        data::Prepared {
            total: runs.len() as u64,
            runs: runs.clone(),
            ..Default::default()
        },
    ));
    detail.dirty = false;
    detail.invalidate_lines();
    panel.details.insert(key, detail);
    let history = |panel: &TestJobsPanel, titles: &dyn Fn(&str) -> Option<String>| {
        test_jobs_lines(panel, titles, &test_font(), 1000)
            .into_iter()
            .filter_map(|line| match line {
                TestJobsLine::History(line) => Some(line),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let places = |panel: &TestJobsPanel, titles: &dyn Fn(&str) -> Option<String>| {
        history(panel, titles)
            .iter()
            .filter_map(|line| match line.as_ref() {
                history::HistoryLine::Run { cells, .. } => Some(cells.place.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        places(&panel, &titles),
        [
            "This computer · Add a Test Jobs overview",
            "This computer · Chat fedcba98",
            "This computer · Merge Manager",
            "This computer · Flake hunt",
            "This computer · gate 0123456789ab",
        ]
    );
    assert_eq!(
        places(&panel, &|_| None)[0],
        "This computer · Chat 01234567",
        "a history laid out again names a chat by what is known of it now"
    );
    assert!(
        test_jobs_named_chats(&panel).contains(&CHAT_IDENTITY.to_owned()),
        "the page is laid out again when the title of a chat a run names changes"
    );

    let detail = panel.details.get_mut(&key).unwrap();
    detail.change(HistoryAction::Run(0));
    detail.cache = Some(data::Cached::from_prepared(
        detail.query.clone(),
        data::Prepared {
            total: runs.len() as u64,
            selected: Some(runs[0].clone()),
            ..Default::default()
        },
    ));
    detail.dirty = false;
    detail.invalidate_lines();
    let title = history(&panel, &titles)
        .iter()
        .find_map(|line| match line.as_ref() {
            history::HistoryLine::Title { detail, .. } => Some(detail.clone()),
            _ => None,
        })
        .expect("an opened run has its title");
    assert_eq!(title, "This computer · Add a Test Jobs overview · abc");
}

fn texts(lines: &[TestJobsLine]) -> Vec<String> {
    lines.iter().map(TestJobsLine::describe).collect()
}

/// Every line of `panel`'s open page, laid out wide enough for `columns`
/// cells to a row of a card's jobs.
fn lines_at(panel: &TestJobsPanel, columns: usize) -> Vec<TestJobsLine> {
    let width = 2 * content_inset() + metric(250) * i32::try_from(columns).unwrap();
    test_jobs_lines(panel, &titles, &test_font(), width)
}

#[test]
fn every_declared_job_is_listed_with_its_averages_and_largest_and_sorts_by_each_column() {
    let mut panel = on(TestJobsTab::Jobs);
    let declared = |panel: &TestJobsPanel| -> Vec<String> {
        lines_at(panel, 3)
            .iter()
            .filter_map(|line| match line {
                TestJobsLine::Declared(line) => Some(line.job.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(declared(&panel), ["a-fast", "b-slow", "c-hungry", "d-new"]);
    let lines = lines_at(&panel, 3);
    let text = texts(&lines);
    assert!(text.contains(
        &"b-slow | tests | 3 | 15 min 00 s / 30 min 00 s | 12 / 13 | 6.0 GiB / 12 GiB | 5.0 GiB/s / 10 GiB/s"
            .to_owned()
    ));
    assert!(text.contains(&"d-new | tests | – | not measured yet |  |  | ".to_owned()));
    let TestJobsLine::Declared(slow) = &lines[1] else {
        panic!("{lines:?}");
    };
    assert_eq!(
        slow.shares,
        [Some(1.0), Some(1.0), Some(0.3), Some(1.0)],
        "each bar measures a job against the largest average in its column"
    );
    let mut seen = Vec::new();
    for order in [
        TestJobsOrder::Runs,
        TestJobsOrder::Longest,
        TestJobsOrder::MostCpu,
        TestJobsOrder::MostMemory,
        TestJobsOrder::MostDisk,
        TestJobsOrder::Name,
    ] {
        panel.order = order;
        seen.push((order, declared(&panel)));
    }
    let names = |names: [&str; 4]| names.map(str::to_owned).to_vec();
    assert_eq!(
        seen,
        [
            (
                TestJobsOrder::Runs,
                names(["a-fast", "b-slow", "c-hungry", "d-new"])
            ),
            (
                TestJobsOrder::Longest,
                names(["b-slow", "c-hungry", "a-fast", "d-new"])
            ),
            (
                TestJobsOrder::MostCpu,
                names(["b-slow", "c-hungry", "a-fast", "d-new"])
            ),
            (
                TestJobsOrder::MostMemory,
                names(["c-hungry", "b-slow", "a-fast", "d-new"])
            ),
            (
                TestJobsOrder::MostDisk,
                names(["b-slow", "c-hungry", "a-fast", "d-new"])
            ),
            (
                TestJobsOrder::Name,
                names(["a-fast", "b-slow", "c-hungry", "d-new"])
            ),
        ],
        "an unmeasured job ranks last in every order"
    );
}

#[test]
fn before_the_scheduler_is_selected_the_running_and_queue_pages_say_so() {
    let mut panel = TestJobsPanel::default();
    assert_eq!(
        texts(&lines_at(&panel, 3)),
        ["Reading what the test scheduler published…"]
    );
    panel.snapshot = Some(Snapshot {
        definitions_error: Some("TestJobDefinitions.json is missing".to_owned()),
        ..Snapshot::default()
    });
    for tab in [TestJobsTab::Running, TestJobsTab::Queue] {
        panel.tab = tab;
        assert_eq!(
            texts(&lines_at(&panel, 8)),
            ["The fleet scheduler is not selected on this computer, so this page has nothing to show."],
            "{tab:?}"
        );
        assert_eq!(tab_label(tab, &panel), tab.title(), "nothing is counted");
    }
    panel.tab = TestJobsTab::Jobs;
    assert_eq!(
        texts(&lines_at(&panel, 3)),
        ["The declared jobs could not be read: TestJobDefinitions.json is missing"]
    );
    assert!(tiles(None).is_empty());
    assert!(
        tiles(panel.snapshot.as_ref()).is_empty(),
        "no tiles stand for work nothing publishes"
    );
}

#[test]
fn quantities_read_in_the_units_a_person_compares() {
    assert_eq!(describe_bytes(0), "0 B");
    assert_eq!(describe_bytes(1023), "1023 B");
    assert_eq!(describe_bytes(1536), "1.5 KiB");
    assert_eq!(describe_bytes(20 << 30), "20 GiB");
    assert_eq!(describe_seconds(0.25), "0.2 s");
    assert_eq!(describe_seconds(59.4), "59 s");
    assert_eq!(describe_seconds(3599.0), "59 min 59 s");
    assert_eq!(describe_seconds(7300.0), "2 h 01 min");
    assert_eq!(describe_roughly(45.0), "45 s");
    assert_eq!(describe_roughly(190.0), "3 min");
    assert_eq!(describe_roughly(7300.0), "2 h 01 min");
}

#[test]
fn every_page_scrolls_within_its_list_and_its_controls_stand_where_they_are_drawn() {
    let font = test_font();
    for tab in TestJobsTab::ALL {
        let mut panel = on(tab);
        panel.scroll = usize::MAX;
        let layout = test_jobs_layout(&panel, &titles, &font, 260, 1100, 360, 40);
        let total = test_jobs_lines(&panel, &titles, &font, layout.list.width).len();
        assert!(layout.max_scroll < total, "{tab:?}");
        assert_eq!(
            layout.lines.len(),
            total - layout.max_scroll,
            "{tab:?}: the last screenful shows every line to the end"
        );
        let bottom = layout.list.y + layout.list.height;
        for (area, _) in &layout.lines {
            assert!(
                area.y >= layout.list.y && area.y + area.height <= bottom,
                "{tab:?}"
            );
        }
        let tabs: Vec<_> = layout
            .buttons
            .iter()
            .filter(|(action, _, _)| matches!(action, TestJobsAction::Tab(_)))
            .map(|(_, area, label)| (*area, label.clone()))
            .collect();
        assert_eq!(
            tabs.iter()
                .map(|(_, label)| label.as_str())
                .collect::<Vec<_>>(),
            [
                "Running",
                "Queue",
                "All jobs  4",
                "Files  7",
                "Definitions  6",
                "Scheduler"
            ]
        );
        for pair in tabs.windows(2) {
            assert!(
                pair[0].0.x + pair[0].0.width < pair[1].0.x,
                "tabs never overlap"
            );
        }
        assert!(tabs[0].0.y + tabs[0].0.height < layout.list.y);
        let sorts = layout
            .buttons
            .iter()
            .filter(|(action, _, _)| matches!(action, TestJobsAction::SortBy(_)))
            .count();
        assert_eq!(sorts, if tab == TestJobsTab::Jobs { 6 } else { 0 });
        let file_sorts = layout
            .buttons
            .iter()
            .filter(|(action, _, _)| matches!(action, TestJobsAction::SortFilesBy(_)))
            .count();
        assert_eq!(file_sorts, if tab == TestJobsTab::Files { 2 } else { 0 });
        for (action, area, _) in &layout.buttons {
            if matches!(
                action,
                TestJobsAction::File(_) | TestJobsAction::Definition(_)
            ) {
                assert!(
                    area.y >= layout.list.y && area.y + area.height <= bottom,
                    "{tab:?}"
                );
            }
        }
    }
}

#[test]
fn all_tabs_wrap_inside_a_narrow_window_and_counts_do_not_move_them() {
    let font = test_font();
    let panel = TestJobsPanel::default();
    for sidebar in [168, 230, 280] {
        let layout = test_jobs_layout(&panel, &|_| None, &font, sidebar, 640, 480, 48);
        let tabs: Vec<_> = layout
            .buttons
            .iter()
            .filter(|(action, _, _)| matches!(action, TestJobsAction::Tab(_)))
            .collect();
        assert_eq!(tabs.len(), 6);
        for (_, area, _) in &tabs {
            assert!(area.x >= sidebar && area.x + area.width <= 640);
            assert!(area.y + area.height <= layout.list.y);
        }
        assert!(tabs.last().unwrap().1.y > tabs.first().unwrap().1.y);
    }
}

fn fleet_titles(identity: &str) -> Option<String> {
    match identity {
        CHAT_IDENTITY => Some("Add a Test Jobs overview".to_owned()),
        PRIORITY_IDENTITY => Some("Repair the gate".to_owned()),
        _ => None,
    }
}

fn fleet_texts(panel: &TestJobsPanel) -> Vec<String> {
    let font = test_font();
    texts(&test_jobs_lines(panel, &fleet_titles, &font, 1100))
}

fn shows_internals(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word.len() >= 16 && word.bytes().all(|byte| byte.is_ascii_hexdigit()))
        || [
            "calculation/",
            "machine:",
            "reason:",
            "state:",
            "Details",
            "evidence",
        ]
        .iter()
        .any(|raw| text.contains(raw))
}

#[test]
fn running_jobs_stand_under_their_owner_with_their_machine_time_and_use() {
    let panel = fleet_fixture(TestJobsTab::Running);
    let lines = fleet_texts(&panel);
    assert_eq!(
        lines,
        [
            "Repair the gate | Priority | 1 running · 1 waiting",
            "tests-priority-a | tests | This computer | 1 min 40 s | usually 3 min | 3.5 | 2.0 GiB",
            "",
            "Merge Manager | 1 running",
            "build-manager | build | builder | 10 s | starting | – | –",
            "",
        ]
    );
    assert!(
        !lines.iter().any(|line| shows_internals(line)),
        "{lines:#?}"
    );
    assert_eq!(
        table_columns(&panel).len(),
        5,
        "running jobs stand in a table of job, machine, time, CPUs and memory"
    );
    assert_eq!(
        [TestJobsTab::Running, TestJobsTab::Queue].map(|tab| tab_label(tab, &panel)),
        ["Running  2", "Queue  5"],
        "the tabs count the running jobs and the waiting ones"
    );
}

#[test]
fn nothing_running_is_one_calm_sentence_and_says_what_waits() {
    let mut panel = fleet_fixture(TestJobsTab::Running);
    let fleet = panel.snapshot.as_mut().unwrap().fleet.as_mut().unwrap();
    fleet.runs.clear();
    assert_eq!(
        fleet_texts(&panel),
        ["Nothing is running. | 5 jobs are waiting to start — see Queue."]
    );
    assert!(
        table_columns(&panel).is_empty(),
        "an empty page has no table heading"
    );
    for owner in &mut panel
        .snapshot
        .as_mut()
        .unwrap()
        .fleet
        .as_mut()
        .unwrap()
        .owners
    {
        owner.waiting.clear();
    }
    assert_eq!(
        fleet_texts(&panel),
        ["Nothing is running. | Nothing is waiting either."]
    );
    panel.tab = TestJobsTab::Queue;
    assert_eq!(
        fleet_texts(&panel),
        ["No jobs are waiting for room. | Nothing is running either."]
    );
}

#[test]
fn the_queue_says_in_plain_words_why_each_owners_jobs_wait() {
    let panel = fleet_fixture(TestJobsTab::Queue);
    let lines = fleet_texts(&panel);
    assert_eq!(
        lines,
        [
            "3 jobs are ready and waiting for room.",
            "1 job is waiting for a job it needs.",
            "1 job has no machine that can take it.",
            "",
            "Legend",
            "#1 | Repair the gate | Priority | 1 running · 1 waiting",
            "Its ready jobs wait for room: This computer: your network is in use; builder: every try there was turned down.",
            "tests-priority-b (Next)",
            "",
            "#2 | Add a Test Jobs overview | 3 waiting",
            "Its ready jobs wait for room: This computer: your network is in use; builder: as busy as its CPU target allows.",
            "check-chat-b (Next), tests-chat-a (Ready), vm-chat-d · after build-chat-c (After)",
            "",
            "#3 | Flake hunt | 1 waiting",
            "No machine offers what its 1 waiting job needs.",
            "vm-hunt (Elsewhere)",
            "",
        ]
    );
    assert!(
        !lines.iter().any(|line| shows_internals(line)),
        "{lines:#?}"
    );
}

#[test]
fn the_tiles_say_what_runs_what_waits_and_what_each_machine_carries() {
    let mut panel = fleet_fixture(TestJobsTab::Running);
    let shown_tiles = tiles(panel.snapshot.as_ref());
    let shown: Vec<_> = shown_tiles
        .iter()
        .map(|tile| (tile.value.as_str(), tile.caption.as_str(), tile.attention))
        .collect();
    assert_eq!(
        shown,
        [
            ("2", "running for 2 requesters", false),
            ("5", "queued by 3 requesters", false),
            (
                "9.5 of 32 CPUs",
                "This computer · 1 job · 34 GiB of 64 GiB memory",
                false
            ),
            ("1 job", "builder · load not measured yet", false),
        ]
    );
    for tile in &shown_tiles {
        assert!(tile.value != "–" && !tile.caption.contains("see machine evidence"));
    }
    panel
        .snapshot
        .as_mut()
        .unwrap()
        .fleet
        .as_mut()
        .unwrap()
        .machines[0]
        .lock_screen = true;
    assert_eq!(
        tiles(panel.snapshot.as_ref())[2].caption,
        "This computer · 1 job · 34 GiB of 64 GiB memory · all processors while locked"
    );
    let fleet = panel.snapshot.as_mut().unwrap().fleet.as_mut().unwrap();
    fleet.machines[0].lock_screen = false;
    fleet.machines[1].ready = false;
    fleet.machines[1].failed_checks = vec!["ssh_unreachable".to_owned()];
    let shown_tiles = tiles(panel.snapshot.as_ref());
    assert_eq!(
        (
            shown_tiles[3].value.as_str(),
            shown_tiles[3].caption.as_str(),
            shown_tiles[3].attention
        ),
        (
            "Not ready",
            "builder · not ready: can't reach it over SSH",
            true
        )
    );
    panel.snapshot.as_mut().unwrap().fleet = None;
    panel.snapshot.as_mut().unwrap().scheduler = Some(Err("unreadable".to_owned()));
    assert!(tiles(panel.snapshot.as_ref()).is_empty());
    assert_eq!(
        [TestJobsTab::Running, TestJobsTab::Queue].map(|tab| tab_label(tab, &panel)),
        [TestJobsTab::Running.title(), TestJobsTab::Queue.title()],
        "a selected scheduler that cannot be read never shows the old pool's numbers"
    );
}

#[test]
fn an_owners_name_leads_to_its_chat_or_the_merge_manager() {
    let panel = fleet_fixture(TestJobsTab::Queue);
    let font = test_font();
    let layout = test_jobs_layout(&panel, &fleet_titles, &font, 260, 1400, 900, 40);
    let targets: Vec<_> = layout
        .buttons
        .iter()
        .filter_map(|(action, _, label)| match action {
            TestJobsAction::Owner(link) => Some((
                label.clone(),
                owner_target(panel.snapshot.as_ref().unwrap(), *link),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        targets,
        [
            (
                "Repair the gate".to_owned(),
                Some(OwnerTarget::Chat(PRIORITY_IDENTITY.to_owned()))
            ),
            (
                "Add a Test Jobs overview".to_owned(),
                Some(OwnerTarget::Chat(CHAT_IDENTITY.to_owned()))
            ),
        ]
    );
    let running = fleet_fixture(TestJobsTab::Running);
    let layout = test_jobs_layout(&running, &fleet_titles, &font, 260, 1400, 900, 40);
    assert!(layout.buttons.iter().any(|(action, _, label)| matches!(action, TestJobsAction::Owner(link)
        if label == "Merge Manager"
            && owner_target(running.snapshot.as_ref().unwrap(), *link) == Some(OwnerTarget::MergeManager))));
    assert_eq!(
        test_jobs_named_chats(&running),
        {
            let mut named = vec![CHAT_IDENTITY.to_owned(), PRIORITY_IDENTITY.to_owned()];
            named.sort();
            named
        },
        "the page is laid out again when one of the chats it names is renamed"
    );
}

#[test]
fn the_schedulers_records_stay_on_their_own_tab() {
    let mut panel = fleet_fixture(TestJobsTab::Scheduler);
    let font = test_font();
    let lines = texts(&test_jobs_lines(&panel, &fleet_titles, &font, 1100));
    assert!(
        lines.iter().any(|line| line.starts_with("SDScheduler")),
        "{lines:#?}"
    );
    for tab in [TestJobsTab::Running, TestJobsTab::Queue] {
        panel.tab = tab;
        let shown = fleet_texts(&panel).join("\n");
        assert!(!shown.contains("SDScheduler ·"), "{shown}");
    }
    let mut unselected = fixture();
    unselected.tab = TestJobsTab::Scheduler;
    assert_eq!(
        texts(&test_jobs_lines(&unselected, &titles, &font, 2000)),
        ["The fleet scheduler is not selected on this computer, so this page has nothing to show."]
    );
}

#[test]
fn scheduler_tab_names_chats_by_chat_id_not_worktree_folder() {
    let mut panel = on(TestJobsTab::Scheduler);
    let mut status = empty_scheduler_status();
    let folder_only_active = format!("/tmp/worktrees/chat-9-{PRIORITY_IDENTITY}/SeedDesk");
    let folder_only_waiting = format!("/tmp/worktrees/chat-10-{PRIORITY_IDENTITY}/SeedDesk");
    status
        .active
        .push(seeddesk_workflow::sdscheduler_ipc::ActiveRequestStatus {
            id: 1,
            worktree: "/tmp/arbitrary-worktree".to_owned(),
            chat_id: Some(CHAT_IDENTITY.to_owned()),
            queue: "main".to_owned(),
            priority: vec![0, 0, -1],
            ..Default::default()
        });
    status
        .active
        .push(seeddesk_workflow::sdscheduler_ipc::ActiveRequestStatus {
            id: 2,
            worktree: folder_only_active.clone(),
            chat_id: None,
            queue: "main".to_owned(),
            priority: vec![0, 0, -2],
            ..Default::default()
        });
    status
        .waiting
        .push(seeddesk_workflow::sdscheduler_ipc::WaitingRequestStatus {
            id: 3,
            worktree: folder_only_waiting.clone(),
            chat_id: None,
            jobs: 2,
            queue: "main".to_owned(),
            priority: vec![0, 0, -3],
            ..Default::default()
        });
    let snapshot = panel.snapshot.as_mut().unwrap();
    snapshot.scheduler = Some(Ok(status));
    snapshot.fleet = None;

    assert_eq!(
        test_jobs_named_chats(&panel),
        vec![CHAT_IDENTITY.to_owned()]
    );
    let font = test_font();
    let lines = texts(&test_jobs_lines(&panel, &fleet_titles, &font, 1400));
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("#1 · Add a Test Jobs overview")),
        "active request with chat_id should show its chat title: {lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with(&format!("#2 · {folder_only_active}"))),
        "active request naming chat only in worktree should keep raw folder: {lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with(&format!("#3 · {folder_only_waiting}"))),
        "waiting request naming chat only in worktree should keep raw folder: {lines:#?}"
    );
}

#[test]
fn the_all_jobs_page_shows_the_fleet_schedulers_figures_and_says_when_it_has_none() {
    let selected = |measurements: Vec<(&str, Measurement)>, gap: Option<MeasurementsGap>| {
        let mut panel = on(TestJobsTab::Jobs);
        let snapshot = panel.snapshot.as_mut().unwrap();
        snapshot.scheduler = Some(Ok(empty_scheduler_status()));
        snapshot.measurements = measurements
            .into_iter()
            .map(|(job, measured)| (job.to_owned(), measured))
            .collect();
        snapshot.measurements_gap = gap;
        panel
    };
    let mut panel = selected(
        vec![
            (
                "b-slow",
                Measurement {
                    runs: Some(20),
                    mean_seconds: Some(480.4),
                    max_seconds: Some(900.0),
                    mean_average_cpus: Some(6.5),
                    max_average_cpus: Some(12.0),
                    mean_peak: Some((4_u64 << 30) as f64),
                    max_peak: Some((6_u64 << 30) as f64),
                    mean_disk_rate: Some(1536.0),
                    ..Measurement::default()
                },
            ),
            (
                "c-hungry",
                Measurement {
                    mean_peak: Some(100.0),
                    max_peak: Some(2048.0),
                    ..Measurement::default()
                },
            ),
        ],
        None,
    );
    let parted = |panel: &TestJobsPanel, width: i32| {
        let lines = test_jobs_lines(panel, &titles, &test_font(), width);
        let rows = lines
            .iter()
            .position(|line| matches!(line, TestJobsLine::Declared(_)))
            .unwrap();
        (
            texts(&lines[..rows]).join(" "),
            lines[..rows].to_vec(),
            texts(&lines[rows..]),
        )
    };
    let wide = 2 * content_inset() + metric(250) * 3;
    let covered = "The figures cover each job's recent full passing runs on every machine. Runs that restored their outputs or ran only part of the job are left out. Runs counts the runs covered.";
    let (above, drawn, rows) = parted(&panel, wide);
    assert_eq!(above, covered);
    assert!(drawn
        .iter()
        .all(|line| matches!(line, TestJobsLine::Prose(_))));
    assert_eq!(
        rows,
        [
            "a-fast | tests | – | not measured yet |  |  | ",
            "b-slow | tests | 20 | 8 min 00 s / 15 min 00 s | 6.5 / 12 | 4.0 GiB / 6.0 GiB | 1.5 KiB/s",
            "c-hungry | tests | – | – | – | 100 B / 2.0 KiB | –",
            "d-new | tests | – | not measured yet |  |  | ",
        ],
        "a figure the scheduler does not have stays empty, and no largest disk rate is made up"
    );
    let (narrow_above, narrow_drawn, narrow_rows) = parted(&panel, wide / 2);
    assert_eq!(
        (narrow_above.as_str(), narrow_rows.len()),
        (covered, 4),
        "a narrower page cut the sentence off instead of wrapping it"
    );
    assert!(narrow_drawn.len() > drawn.len());
    panel.order = TestJobsOrder::MostDisk;
    assert!(
        parted(&panel, wide).2[0].starts_with("b-slow"),
        "a job with an average disk rate and no largest still ranks by disk"
    );

    let (above, drawn, rows) = parted(
        &selected(Vec::new(), Some(MeasurementsGap::NotPublished)),
        wide,
    );
    assert_eq!(
        above,
        "The test scheduler has not published its measurements of these jobs yet."
    );
    assert!(drawn
        .iter()
        .all(|line| matches!(line, TestJobsLine::Prose(_))));
    assert_eq!(rows.len(), 4, "the declared jobs are still listed below");
    // While the scheduler reads its run history after a start, the page
    // says how far it has got rather than showing fewer runs as all of them.
    let (above, drawn, rows) = parted(
        &selected(Vec::new(), Some(MeasurementsGap::Building { runs: 1200 })),
        wide / 2,
    );
    assert_eq!(
        above,
        "The test scheduler is still reading its run history (1200 runs so far); the figures appear when it is done."
    );
    assert!(
        drawn.len() > 1
            && drawn
                .iter()
                .all(|line| matches!(line, TestJobsLine::Prose(_))),
        "a state the scheduler gets out of by itself is no failure: {drawn:?}"
    );
    assert_eq!(rows.len(), 4);
    let (above, drawn, rows) = parted(
        &selected(
            Vec::new(),
            Some(MeasurementsGap::Unreadable(
                "EOF while parsing an object".to_owned(),
            )),
        ),
        wide / 2,
    );
    assert_eq!(
        above,
        "The test scheduler's measurements of these jobs could not be read: EOF while parsing an object"
    );
    assert!(
        drawn.len() > 1
            && drawn
                .iter()
                .all(|line| matches!(line, TestJobsLine::Alert(_))),
        "a reason is shown whole, in the failure colour: {drawn:?}"
    );
    assert_eq!(rows.len(), 4);
}

#[test]
fn a_run_history_the_scheduler_could_not_update_is_said_in_the_failure_colour() {
    seeddesk_test_seal::seal_test!();
    let alerts = |failure: Option<&str>| {
        let mut panel = on(TestJobsTab::Jobs);
        let declared = panel.snapshot.take().unwrap().definitions;
        panel.snapshot = Some(Snapshot {
            definitions: declared,
            definitions_error: None,
            run_index_failure: failure.map(str::to_owned),
            ..Snapshot::default()
        });
        let lines = test_jobs_lines(&panel, &titles, &test_font(), 2000);
        let rows = lines
            .iter()
            .position(|line| matches!(line, TestJobsLine::Declared(_)))
            .unwrap();
        texts(
            &lines[..rows]
                .iter()
                .filter(|line| matches!(line, TestJobsLine::Alert(_)))
                .cloned()
                .collect::<Vec<_>>(),
        )
        .join(" ")
    };
    assert_eq!(
        alerts(Some("OSError: [Errno 28] No space left on device")),
        "The test scheduler could not update its run history, so the figures and runs shown here may be out of date. The reason it gave: OSError: [Errno 28] No space left on device"
    );
    assert_eq!(alerts(None), "");
}

#[test]
fn scheduler_tab_renders_typed_sdscheduler_status_and_retains_expanded_details() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_workflow::sdscheduler_ipc::{
        ActiveRequestStatus, MachineFreeResources, MachineStatus, OverallStatus, QueueStatus,
        RunningJobStatus,
    };
    let status = OverallStatus {
        protocol_version: 1,
        slots: 4,
        draining: false,
        machines: vec![MachineStatus {
            runner: "local".to_owned(),
            running: 1,
            state: "online".to_owned(),
            arch: Some("x86_64".to_owned()),
            vm_jobs: Some(true),
            free: Some(MachineFreeResources {
                cpu: 12.0,
                cpu_count: 16,
                ram: 16 << 30,
                ram_total: Some(32 << 30),
                ..Default::default()
            }),
            ..Default::default()
        }],
        runs: vec![RunningJobStatus {
            request: 7,
            job: "tests-core".to_owned(),
            run: "run-7".to_owned(),
            runner: "local".to_owned(),
            seconds: 12.5,
            cpu: Some(3.0),
            ram: Some(2 << 30),
            ..Default::default()
        }],
        active: vec![ActiveRequestStatus {
            id: 7,
            worktree: "/tmp/wt".to_owned(),
            commit: "abc1234".to_owned(),
            priority: vec![0, 100, -1],
            queue: "main".to_owned(),
            home: "local".to_owned(),
            queued_jobs: vec!["tests-mutator-others".to_owned()],
            ..Default::default()
        }],
        waiting: Vec::new(),
        queues: std::collections::BTreeMap::from([(
            "main".to_owned(),
            QueueStatus {
                active: 1,
                waiting: 0,
                cpu: 3.0,
                spent_core_seconds: 0.0,
            },
        )]),
        ..Default::default()
    };
    let mut panel = TestJobsPanel {
        tab: TestJobsTab::Scheduler,
        snapshot: Some(Snapshot {
            scheduler: Some(Ok(status)),
            read_unix: 104.0,
            ..Default::default()
        }),
        ..Default::default()
    };
    let font = test_font();
    let described = texts(&test_jobs_lines(&panel, &|_| None, &font, 620)).join(" ");
    assert!(
        described.contains("SDScheduler · work assigned"),
        "{described}"
    );
    assert!(described.contains("Machines · 1"), "{described}");
    assert!(described.contains("tests-core"), "{described}");
    assert!(!described.contains("queued jobs: tests-mutator-others"));

    panel.scheduler_detail = Some((SchedulerSection::Active, 7));
    let expanded = texts(&test_jobs_lines(&panel, &|_| None, &font, 620)).join(" ");
    assert!(expanded.contains("commit: abc1234"), "{expanded}");
    assert!(
        expanded.contains("queued jobs: tests-mutator-others"),
        "{expanded}"
    );
    let layout = test_jobs_layout(&panel, &|_| None, &font, 0, 1000, 800, 20);
    assert!(layout.buttons.iter().any(|(action, _, _)| matches!(
        action,
        TestJobsAction::SchedulerDetail(SchedulerSection::Active, 7)
    )));

    let mut refreshed = panel.snapshot.as_ref().unwrap().clone();
    if let Some(Ok(status)) = &mut refreshed.scheduler {
        status.runs[0].seconds = 20.0;
    }
    panel.retain_scheduler_detail(&refreshed);
    assert_eq!(
        panel.scheduler_detail,
        Some((SchedulerSection::Active, 7)),
        "refresh preserves an expanded subject while it remains present"
    );

    let genuine_error = Snapshot {
        scheduler: Some(Err("publisher unavailable".to_owned())),
        ..Default::default()
    };
    panel.retain_scheduler_detail(&genuine_error);
    assert!(
        panel.scheduler_detail.is_none(),
        "a genuine current error clears stale details"
    );
    panel.snapshot = Some(genuine_error);
    let unavailable = texts(&test_jobs_lines(&panel, &|_| None, &font, 620)).join(" ");
    assert!(unavailable.contains("publisher unavailable"));
}

/// App rebuilds after a landing can only run locally because installed apps are read from this
/// computer's build folder. Verifies owner, local-only, and idle-server messages.
#[test]
fn app_rebuilds_say_whose_they_are_that_only_this_computer_runs_them_and_why_the_server_idles() {
    use crate::test_jobs::fleet::{FleetJob, FleetOwner, OwnerKind, Waits};
    let mut panel = fleet_fixture(TestJobsTab::Queue);
    let fleet = panel.snapshot.as_mut().unwrap().fleet.as_mut().unwrap();
    let here = |name: &str| FleetJob {
        name: name.to_owned(),
        kind: "build".to_owned(),
        waits: Waits::Ready,
        machines: vec![LOCAL_VENUE.to_owned()],
    };
    fleet.runs.truncate(1);
    fleet.machines[1].runs = 0;
    fleet.owners = vec![
        FleetOwner {
            waiting: Vec::new(),
            ..fleet.owners[0].clone()
        },
        FleetOwner {
            requester: format!("app-repository-build:{}", "8".repeat(32)),
            kind: OwnerKind::AppBuild,
            label: None,
            standing: Some((crate::test_jobs::fleet::APP_REBUILD, None)),
            revision: Some("7d820cbfa3d3365492c5ed23ba26f169b4e5dfb8".to_owned()),
            repositories: vec!["teamapps".to_owned()],
            arrived: Some(10.0),
            running: 0,
            held_captures: 0,
            possible_copies: 0,
            possible_rebuilds: 0,
            waiting: (0..129)
                .map(|index| here(&format!("build-app-{index:03}")))
                .collect(),
            refusals: Vec::new(),
        },
        // A guest no machine offers keeps no machine idle.
        FleetOwner {
            waiting: vec![FleetJob {
                name: "vm-release".to_owned(),
                kind: "vm".to_owned(),
                waits: Waits::NoMachine,
                machines: Vec::new(),
            }],
            ..fleet.owners[3].clone()
        },
    ];
    let lines = fleet_texts(&panel);
    let card = lines
        .iter()
        .position(|line| line.starts_with("#1 |"))
        .unwrap();
    assert_eq!(
        lines[card..card + 3],
        [
            "#1 | App rebuilds for the new canonical commit | teamapps · 7d820cbfa3 | 129 waiting",
            "Its ready jobs wait for room: This computer: your network is in use.",
            "Only this computer can run these: the installed apps are read from its build folder.",
        ],
        "named plainly with their commit, and only this computer's room counts"
    );
    assert!(!lines.iter().any(|line| line.contains("888888")));
    let shown = tiles(panel.snapshot.as_ref());
    assert_eq!(
        (shown[1].value.as_str(), shown[1].caption.as_str()),
        ("130", "queued by 2 requesters")
    );
    assert_eq!(
        shown[3].caption,
        "builder · idle: the waiting jobs can only run on this computer · load not measured yet"
    );
    assert_eq!(
        shown[2].caption, "This computer · 1 job · 34 GiB of 64 GiB memory",
        "this computer's own tile says what it runs"
    );
    // A repository's own new commit is served with the Merge Manager, and is
    // named so, with its repository.
    let fleet = panel.snapshot.as_mut().unwrap().fleet.as_mut().unwrap();
    fleet.owners[1].standing = Some((1, None));
    let lines = fleet_texts(&panel);
    assert!(
        lines.contains(
            &"#1 | Asset repositories | teamapps: new commit, served with the Merge Manager | 129 waiting"
                .to_owned()
        ),
        "{lines:#?}"
    );
    let fleet = panel.snapshot.as_mut().unwrap().fleet.as_mut().unwrap();
    fleet.owners[1].kind = OwnerKind::Chat(CHAT_IDENTITY.to_owned());
    let lines = fleet_texts(&panel);
    assert!(
        lines.contains(&"Only this computer can run these.".to_owned()),
        "{lines:#?}"
    );
    let fleet = panel.snapshot.as_mut().unwrap().fleet.as_mut().unwrap();
    fleet.owners[1].waiting[0]
        .machines
        .push(crate::gate_runners::venue("builder"));
    assert!(!tiles(panel.snapshot.as_ref())[3].caption.contains("idle"));
}

#[test]
fn a_reading_that_fails_says_so_plainly_and_only_the_scheduler_tab_says_how() {
    let error = "EOF while parsing an object at line 1 column 412";
    let mut panel = fleet_fixture(TestJobsTab::Running);
    let snapshot = panel.snapshot.as_mut().unwrap();
    snapshot.scheduler = Some(Err(error.to_owned()));
    snapshot.fleet = None;
    for tab in [TestJobsTab::Running, TestJobsTab::Queue] {
        panel.tab = tab;
        assert_eq!(
            fleet_texts(&panel),
            ["The scheduler's latest information could not be read. The Scheduler tab says why."]
        );
    }
    panel.tab = TestJobsTab::Scheduler;
    assert!(fleet_texts(&panel).join(" ").contains(error));
}

#[test]
fn only_the_owner_whose_job_started_is_told_it_is_starting() {
    let mut panel = fleet_fixture(TestJobsTab::Queue);
    let fleet = panel.snapshot.as_mut().unwrap().fleet.as_mut().unwrap();
    fleet.machines.truncate(1);
    fleet.machines[0].state = Some("grant".to_owned());
    fleet.machines[0].holds.clear();
    fleet.granted = Some(0);
    let lines = fleet_texts(&panel);
    assert!(
        lines.contains(&"Its next job is starting.".to_owned()),
        "{lines:#?}"
    );
    assert!(
        lines.contains(
            &"Its ready jobs wait for room: This computer: another job started first.".to_owned()
        ),
        "{lines:#?}"
    );
}

#[test]
fn online_machine_waiting_for_room_does_not_double_sentence_and_explains_reserved_memory() {
    let mut panel = fleet_fixture(TestJobsTab::Queue);
    let fleet = panel.snapshot.as_mut().unwrap().fleet.as_mut().unwrap();
    for machine in &mut fleet.machines {
        machine.state = Some("online".to_owned());
        machine.holds.clear();
    }
    fleet.owners[0].refusals.clear();
    let builder_venue = fleet.machines[1].venue.clone();
    fleet.owners[2].refusals = vec![
        (
            builder_venue.clone(),
            "resource_fit".to_owned(),
            Some("cpu".to_owned()),
        ),
        (
            builder_venue,
            "resource_fit".to_owned(),
            Some("memory_reserved".to_owned()),
        ),
    ];
    let lines = fleet_texts(&panel);
    assert!(
        lines.contains(&"Its ready jobs wait for room.".to_owned()),
        "online machines without per-machine refusals fall back to one calm sentence: {lines:#?}"
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("Its ready jobs wait for room: This computer: Its ready")),
        "never nest waiting_room inside itself: {lines:#?}"
    );
    assert!(
        lines.contains(
            &"Its ready jobs wait for room: builder: not enough processor time is free, remaining memory is reserved for running jobs."
                .to_owned()
        ),
        "{lines:#?}"
    );
}

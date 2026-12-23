use super::*;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

fn entries() -> Vec<Entry> {
    (0..73)
        .rev()
        .map(|n| {
            let name = format!("{}entry-{n:03}.txt", if n % 9 == 0 { "." } else { "" });
            Entry {
                path: Path::new("/fixture").join(&name),
                name,
                kind: if n % 7 == 0 {
                    files::Kind::Directory
                } else {
                    files::Kind::File
                },
                link: n % 11 == 0,
                size: n * 31,
                total: None,
                modified: Some(n as i64 % 13),
                preview_revision: None,
                executable: false,
                facts: files::Facts::Known,
            }
        })
        .chain([Entry {
            path: Path::new("/fixture").join(OsString::from_vec(b"a-\xff.txt".to_vec())),
            name: "a-�.txt".into(),
            kind: files::Kind::File,
            link: true,
            size: 7,
            total: None,
            modified: None,
            preview_revision: None,
            executable: false,
            facts: files::Facts::Known,
        }])
        .collect()
}

fn configuration() -> Configuration {
    Configuration {
        page_bytes: 1024,
        page_rows: 3,
    }
}

fn model(values: &[Entry], query: Query, previous: Option<&Handle>) -> Handle {
    Handle::from_source(
        values.to_vec(),
        query,
        configuration(),
        previous,
        &mut || false,
    )
    .unwrap()
}

fn row_id(values: &[Entry], path: &Path) -> u64 {
    let mut paths = values
        .iter()
        .map(|value| value.path.as_os_str().as_bytes())
        .collect::<Vec<_>>();
    paths.sort_unstable();
    paths.binary_search(&path.as_os_str().as_bytes()).unwrap() as u64
}

fn paths(handle: &Handle) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut start = 0;
    loop {
        let window = handle.window(start, &mut || false).unwrap();
        assert!(window.rows.len() <= 3);
        if window.rows.is_empty() {
            assert_eq!(start, window.summary.count);
            break;
        }
        start += window.rows.len() as u64;
        paths.extend(window.rows.into_iter().map(|row| row.value.path));
    }
    paths
}

#[test]
fn every_sort_direction_filters_and_counts_the_entire_folder() {
    let values = entries();
    let original = model(&values, Query::default(), None);
    for column in [
        files::Column::Name,
        files::Column::Size,
        files::Column::Modified,
    ] {
        for ascending in [false, true] {
            for show_hidden in [false, true] {
                let query = Query {
                    sort: Sort::new(column, ascending),
                    arrival_order: false,
                    show_hidden,
                    search: crate::search::Query::new("entry"),
                    ..Query::default()
                };
                let queried = original.query(query.clone(), &mut || false).unwrap();
                assert_eq!(
                    queried.window(0, &mut || false).unwrap().source_count,
                    values.len() as u64
                );
                let mut expected = values
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| {
                        (show_hidden || !entry.hidden()) && query.search.matches(&entry.name)
                    })
                    .collect::<Vec<_>>();
                expected.sort_by(|left, right| {
                    files::compare(left.1, right.1, query.sort).then_with(|| left.0.cmp(&right.0))
                });
                assert_eq!(
                    paths(&queried),
                    expected
                        .into_iter()
                        .map(|(_, entry)| entry.path.clone())
                        .collect::<Vec<_>>()
                );
            }
        }
    }
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn directories_among_the_files_keep_one_order_through_queries_and_changes() {
    let values = entries();
    let query = Query {
        directories_first: false,
        show_hidden: true,
        ..Query::default()
    };
    let mixed = model(&values, Query::default(), None)
        .query(query.clone(), &mut || false)
        .unwrap();
    let by_name = |values: &[Entry]| {
        let mut expected = values.iter().collect::<Vec<_>>();
        expected
            .sort_by(|left, right| files::compare_rooms(left, 0, right, 0, Sort::default(), false));
        expected
            .into_iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(paths(&mixed), by_name(&values));
    let first_file = values
        .iter()
        .filter(|entry| !entry.is_directory())
        .map(|entry| entry.path.clone())
        .min_by_key(|path| paths(&mixed).iter().position(|shown| shown == path))
        .unwrap();
    let last_folder = paths(&mixed)
        .iter()
        .rposition(|path| {
            values
                .iter()
                .any(|entry| entry.path == *path && entry.is_directory())
        })
        .unwrap();
    assert!(
        paths(&mixed).iter().position(|path| *path == first_file) < Some(last_folder),
        "a file stands before a folder"
    );
    drop(mixed);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn selection_crosses_windows_survives_sort_and_refresh_and_returns_display_order() {
    let values = entries();
    let handle = model(
        &values,
        Query {
            show_hidden: true,
            ..Query::default()
        },
        None,
    );
    let handle = handle
        .selected(SelectionChange::Only(2), &mut || false)
        .unwrap();
    let handle = handle
        .selected(
            SelectionChange::Range {
                target: 11,
                additive: false,
            },
            &mut || false,
        )
        .unwrap();
    let handle = handle
        .selected(SelectionChange::Toggle(6), &mut || false)
        .unwrap();
    let handle = handle
        .selected(SelectionChange::Toggle(65), &mut || false)
        .unwrap();
    let selected = handle
        .selected_paths(PathFilter::Everything, &mut || false)
        .unwrap();
    assert_eq!(selected.len(), 10);
    let reversed = handle
        .query(
            Query {
                sort: Sort::new(files::Column::Name, false),
                show_hidden: true,
                ..Query::default()
            },
            &mut || false,
        )
        .unwrap();
    let reordered = reversed
        .selected_paths(PathFilter::Everything, &mut || false)
        .unwrap();
    assert_eq!(
        selected.iter().collect::<std::collections::BTreeSet<_>>(),
        reordered.iter().collect()
    );
    let visible = paths(&reversed);
    assert_eq!(
        reordered,
        visible
            .into_iter()
            .filter(|path| selected.contains(path))
            .collect::<Vec<_>>()
    );
    let mut refreshed = values.clone();
    refreshed.reverse();
    let removed = selected[0].clone();
    refreshed.retain(|entry| entry.path != removed);
    let refresh = model(
        &refreshed,
        Query {
            show_hidden: true,
            ..Query::default()
        },
        Some(&reversed),
    );
    let selected_after = refresh
        .selected_paths(PathFilter::Everything, &mut || false)
        .unwrap();
    assert_eq!(selected_after.len(), 9);
    assert!(!selected_after.contains(&removed));
    for path in selected_after {
        assert!(selected.contains(&path));
    }
    drop(refresh);
    drop(reversed);
    drop(handle);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn select_all_and_filtered_selection_never_return_only_the_cached_page() {
    let handle = model(
        &entries(),
        Query {
            show_hidden: true,
            ..Query::default()
        },
        None,
    );
    let handle = handle
        .selected(SelectionChange::All, &mut || false)
        .unwrap();
    assert_eq!(
        handle
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap()
            .len(),
        74
    );
    let filtered = handle
        .query(
            Query {
                search: crate::search::Query::new("entry-06"),
                ..Query::default()
            },
            &mut || false,
        )
        .unwrap();
    let expected = paths(&filtered);
    assert!(expected.len() > 3);
    assert_eq!(
        filtered
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        expected
    );
    let filtered = filtered
        .selected(SelectionChange::Clear, &mut || false)
        .unwrap();
    assert_eq!(
        filtered.window(0, &mut || false).unwrap().summary.selected,
        0
    );
    let filtered = filtered
        .selected(SelectionChange::All, &mut || false)
        .unwrap();
    assert_eq!(
        filtered
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        expected
    );
    drop(filtered);
    drop(handle);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn a_cancelled_range_transaction_keeps_the_original_selection_and_readers_independent() {
    let original = model(
        &entries(),
        Query {
            show_hidden: true,
            ..Query::default()
        },
        None,
    );
    let before = original
        .selected_paths(PathFilter::Everything, &mut || false)
        .unwrap();
    let mut calls = 0;
    let cancelled = original.selected(
        SelectionChange::Range {
            target: 65,
            additive: false,
        },
        &mut || {
            calls += 1;
            calls >= 9
        },
    );
    assert_eq!(cancelled.err().unwrap().kind(), io::ErrorKind::Interrupted);
    assert_eq!(
        original
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        before
    );
    let changed = original
        .selected(SelectionChange::Only(65), &mut || false)
        .unwrap();
    let selected = changed
        .selected_paths(PathFilter::Everything, &mut || false)
        .unwrap();
    assert_eq!(selected, [paths(&original)[65].clone()]);
    assert_eq!(
        original
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        before
    );
    assert_eq!(paths(&changed), paths(&original));
    drop(changed);
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn refresh_keeps_prior_selection_and_empty_folder_fallback_separate_from_new_matches() {
    let values = entries();
    let old = model(&values, Query::default(), None);
    let old = old
        .selected(SelectionChange::Only(0), &mut || false)
        .unwrap();
    let removed = old
        .selected_paths(PathFilter::Everything, &mut || false)
        .unwrap()
        .pop()
        .unwrap();
    let remaining = values
        .iter()
        .filter(|entry| entry.path != removed)
        .cloned()
        .collect::<Vec<_>>();
    let refreshed = model(&remaining, Query::default(), Some(&old));
    assert_eq!(
        refreshed.window(0, &mut || false).unwrap().summary.selected,
        1
    );
    assert_eq!(
        refreshed
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        [paths(&refreshed)[0].clone()]
    );
    let old = old.selected(SelectionChange::Clear, &mut || false).unwrap();
    let intentionally_empty = model(&values, Query::default(), Some(&old));
    assert_eq!(
        intentionally_empty
            .window(0, &mut || false)
            .unwrap()
            .summary
            .selected,
        0
    );
    let empty = model(&[], Query::default(), None);
    let gained = model(&values, Query::default(), Some(&empty));
    assert_eq!(gained.window(0, &mut || false).unwrap().summary.selected, 1);
    drop(gained);
    drop(empty);
    drop(intentionally_empty);
    drop(refreshed);
    drop(old);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn the_first_range_after_clear_installs_a_fixed_anchor() {
    let original = model(&entries(), Query::default(), None);
    let clear = original
        .selected(SelectionChange::Clear, &mut || false)
        .unwrap();
    let first = clear
        .selected(
            SelectionChange::Range {
                target: 2,
                additive: false,
            },
            &mut || false,
        )
        .unwrap();
    let second = first
        .selected(
            SelectionChange::Range {
                target: 5,
                additive: false,
            },
            &mut || false,
        )
        .unwrap();
    assert_eq!(second.window(0, &mut || false).unwrap().anchor, Some(2));
    assert_eq!(
        second
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        paths(&second)[2..=5]
    );
    drop(second);
    drop(first);
    drop(clear);
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn refresh_cancellation_is_checked_inside_an_old_prefix_merge() {
    let old = model(&entries(), Query::default(), None);
    let old = old.selected(SelectionChange::Clear, &mut || false).unwrap();
    let mut last = entries().pop().unwrap();
    last.path = "/fixture/zzzz".into();
    last.name = "zzzz".into();
    let mut calls = 0;
    let result = Handle::from_source(
        vec![last],
        Query::default(),
        configuration(),
        Some(&old),
        &mut || {
            calls += 1;
            calls == 8
        },
    );
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::Interrupted);
    assert_eq!(calls, 8);
    assert_eq!(old.window(0, &mut || false).unwrap().summary.selected, 0);
    drop(old);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn offpage_small_selection_payloads_and_cursor_flags_are_exact() {
    let original = model(&entries(), Query::default(), None);
    let mut chosen = original
        .selected(SelectionChange::Only(50), &mut || false)
        .unwrap();
    for index in [51, 52] {
        chosen = chosen
            .selected(SelectionChange::Toggle(index), &mut || false)
            .unwrap();
    }
    let window = chosen.window(0, &mut || false).unwrap();
    assert!(window.rows.iter().all(|row| !window
        .selected_sample
        .iter()
        .any(|(_, selected)| row.id == selected.id)));
    assert_eq!(
        window
            .selected_sample
            .iter()
            .map(|(index, _)| *index)
            .collect::<Vec<_>>(),
        [50, 51, 52]
    );
    assert!(window.cursor_selected);
    assert!(!window.automatic_selection);
    let cursor = chosen
        .selected(SelectionChange::Cursor(60), &mut || false)
        .unwrap();
    let window = cursor.window(0, &mut || false).unwrap();
    assert!(!window.cursor_selected);
    assert_eq!(window.summary.selected, 3);
    let all = chosen
        .selected(SelectionChange::All, &mut || false)
        .unwrap();
    assert!(all
        .window(0, &mut || false)
        .unwrap()
        .selected_sample
        .is_empty());
    let reduced = all
        .selected(SelectionChange::Only(60), &mut || false)
        .unwrap();
    let window = reduced.window(0, &mut || false).unwrap();
    assert_eq!(window.selected_sample[0].0, 60);
    assert!(window.cursor_selected);
    drop(window);
    drop(reduced);
    drop(all);
    drop(cursor);
    drop(chosen);
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn selected_directory_is_exact_offpage_after_selection_and_view_transactions() {
    fn check(handle: &Handle) {
        let expected = handle
            .selected_paths(PathFilter::Directories, &mut || false)
            .unwrap();
        let ordered = paths(handle);
        let mut page_checks = 0;
        let window = handle
            .window(20, &mut || {
                page_checks += 1;
                false
            })
            .unwrap();
        // No representative search is performed by window production.
        assert_eq!(page_checks, window.rows.len());
        assert_eq!(
            window.selected_directory.as_ref().map(|(index, row)| {
                assert!(row.value.is_directory());
                assert_eq!(ordered[*index as usize], row.value.path);
                row.value.path.clone()
            }),
            expected.first().cloned(),
        );
        assert_eq!(window.summary.selected_folders, expected.len() as u64);
    }

    let values = entries();
    {
        let original = model(&values, Query::default(), None);
        check(&original);
        let mut chosen = original
            .selected(SelectionChange::Only(5), &mut || false)
            .unwrap();
        for index in [15, 16, 17, 18] {
            chosen = chosen
                .selected(SelectionChange::Toggle(index), &mut || false)
                .unwrap();
        }
        let window = chosen.window(20, &mut || false).unwrap();
        assert_eq!(window.summary.selected, 5);
        assert_eq!(window.summary.selected_folders, 1);
        assert!(window.selected_sample.is_empty());
        assert_eq!(window.selected_directory.as_ref().unwrap().0, 5);
        assert_ne!(window.cursor.as_ref().unwrap().0, 5);
        assert!(window.rows.iter().all(|row| !row.value.is_directory()));
        let selected_folder = window
            .selected_directory
            .as_ref()
            .unwrap()
            .1
            .value
            .path
            .clone();
        drop(window);
        check(&chosen);

        let reverse = chosen
            .query(
                Query {
                    sort: Sort::new(files::Column::Name, false),
                    ..Query::default()
                },
                &mut || false,
            )
            .unwrap();
        check(&reverse);
        let observed = chosen.window(5, &mut || false).unwrap();
        let mut desired = crate::listing_intents::DesiredSelection::new(&observed);
        for change in [
            SelectionChange::Toggle(5),
            SelectionChange::Toggle(6),
            SelectionChange::All,
            SelectionChange::Clear,
        ] {
            desired.change(change).unwrap();
            check(&chosen.desired(&desired, &mut || false).unwrap());
        }
        let ordered = paths(&chosen);
        let (revealed, missing) = chosen
            .reveal_paths(
                &[ordered[18].clone(), selected_folder.clone()],
                true,
                &mut || false,
            )
            .unwrap();
        assert!(missing.is_empty());
        assert_eq!(
            revealed.window(20, &mut || false).unwrap().summary.selected,
            2
        );
        check(&revealed);

        let mut changed = chosen.clone();
        for change in [
            SelectionChange::All,
            SelectionChange::Toggle(0),
            SelectionChange::Cursor(30),
            SelectionChange::Range {
                target: 7,
                additive: false,
            },
            SelectionChange::Clear,
            SelectionChange::Only(15),
            SelectionChange::Range {
                target: 5,
                additive: false,
            },
            SelectionChange::Toggle(5),
            SelectionChange::Clear,
        ] {
            changed = changed.selected(change, &mut || false).unwrap();
            check(&changed);
        }
        let refreshed_values = values
            .iter()
            .filter(|entry| entry.path != selected_folder)
            .cloned()
            .collect::<Vec<_>>();
        let refreshed = model(&refreshed_values, Query::default(), Some(&chosen));
        assert_eq!(
            refreshed
                .window(20, &mut || false)
                .unwrap()
                .summary
                .selected,
            4
        );
        check(&refreshed);
        assert!(chosen
            .selected(SelectionChange::Toggle(5), &mut || true)
            .is_err());
        check(&chosen);
    }
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn cumulative_loaded_gestures_match_sequential_transactions_and_bound_overrides() {
    use crate::listing_intents::DesiredSelection;
    let original = model(&entries(), Query::default(), None);
    let window = original.window_range(20, 3, &mut || false).unwrap();
    let loaded = window.rows.len() as u64;
    let mut desired = DesiredSelection::new(&window);
    let mut sequential = original.clone();
    let changes = [
        SelectionChange::Toggle(20),
        SelectionChange::Toggle(21),
        SelectionChange::Toggle(20),
        SelectionChange::Range {
            target: 55,
            additive: true,
        },
        SelectionChange::Toggle(21),
        SelectionChange::Clear,
        SelectionChange::Range {
            target: 20,
            additive: false,
        },
        SelectionChange::Range {
            target: 22,
            additive: false,
        },
        SelectionChange::Toggle(21),
        SelectionChange::Range {
            target: 22,
            additive: true,
        },
    ];
    for change in changes {
        desired.change(change).unwrap();
        sequential = sequential.selected(change, &mut || false).unwrap();
        let prepared = original.desired(&desired, &mut || false).unwrap();
        assert_eq!(
            prepared
                .selected_paths(PathFilter::Everything, &mut || false)
                .unwrap(),
            sequential
                .selected_paths(PathFilter::Everything, &mut || false)
                .unwrap()
        );
        assert!(desired.acknowledged(&prepared.window(0, &mut || false).unwrap()));
    }
    for _ in 0..1001 {
        desired.change(SelectionChange::Toggle(20)).unwrap();
    }
    let (ranges, points, domain) = desired.retained_items();
    assert!(points as u64 <= domain);
    assert!(ranges as u64 <= domain + 1);
    assert!(domain <= loaded + 1);
    let prepared = original.desired(&desired, &mut || false).unwrap();
    let old_ack = prepared.window(0, &mut || false).unwrap();
    desired.change(SelectionChange::Toggle(20)).unwrap();
    assert!(!desired.acknowledged(&old_ack));
    let before = desired.clone();
    assert_eq!(
        desired
            .change(SelectionChange::Toggle(60))
            .unwrap_err()
            .index,
        60
    );
    assert_eq!(desired, before);
    drop(old_ack);
    drop(prepared);
    drop(sequential);
    drop(desired);
    drop(before);
    drop(window);
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn desired_paths_and_query_include_every_intent_and_reject_other_origins() {
    use crate::{
        listing_intents::DesiredSelection,
        listing_worker::{Command, Job, Replies, Reply, SelectionPurpose},
    };
    let original = model(&entries(), Query::default(), None);
    let window = original.window(0, &mut || false).unwrap();
    let mut desired = DesiredSelection::new(&window);
    desired.change(SelectionChange::Toggle(1)).unwrap();
    desired.change(SelectionChange::Toggle(2)).unwrap();
    let expected = original
        .desired(&desired, &mut || false)
        .unwrap()
        .selected_paths(PathFilter::Everything, &mut || false)
        .unwrap();
    let command = Command {
        identity: 9,
        replies: Replies::default(),
        job: Job::AfterDesired {
            desired: desired.clone(),
            job: Box::new(Job::Paths {
                model: original.clone(),
                filter: PathFilter::Everything,
                purpose: SelectionPurpose::Chooser,
                ticket: crate::listing_worker::ExportTicket::new(
                    seeddesk_app_ui::clipboard::ContentRetirement::acquire().unwrap(),
                ),
            }),
        },
    };
    let Reply::Paths { paths, .. } = crate::listing_worker::execute(&command, &|| false)
        .unwrap()
        .into_result()
        .unwrap()
    else {
        panic!("paths");
    };
    assert_eq!(paths, expected);
    let reversed = Query {
        sort: Sort::new(files::Column::Name, false),
        ..Query::default()
    };
    let mut command = command;
    command.job = Job::AfterDesired {
        desired: desired.clone(),
        job: Box::new(Job::Query {
            model: original.clone(),
            query: reversed,
            start: 0,
        }),
    };
    let Reply::Window(reply) = crate::listing_worker::execute(&command, &|| false)
        .unwrap()
        .into_result()
        .unwrap()
    else {
        panic!("window");
    };
    assert!(desired.acknowledged(&reply));
    assert_eq!(reply.summary.selected, expected.len() as u64);
    let unrelated = original
        .selected(SelectionChange::Clear, &mut || false)
        .unwrap();
    command.job = Job::AfterDesired {
        desired: desired.clone(),
        job: Box::new(Job::PageRange {
            model: unrelated.clone(),
            start: 0,
            count: 1,
        }),
    };
    assert!(crate::listing_worker::execute(&command, &|| false)
        .unwrap()
        .result
        .is_err());
    assert!(original.desired(&desired, &mut || true).is_err());
    drop(command);
    drop(unrelated);
    drop(reply);
    drop(desired);
    drop(window);
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn cumulative_all_preserves_sequential_focus_anchor_and_following_range() {
    use crate::listing_intents::DesiredSelection;
    let original = model(&entries(), Query::default(), None);
    let cleared = original
        .selected(SelectionChange::Clear, &mut || false)
        .unwrap();
    for start in [&original, &cleared] {
        for changes in [
            vec![
                SelectionChange::Clear,
                SelectionChange::All,
                SelectionChange::Range {
                    target: 5,
                    additive: false,
                },
            ],
            vec![
                SelectionChange::Range {
                    target: 5,
                    additive: false,
                },
                SelectionChange::All,
                SelectionChange::Range {
                    target: 8,
                    additive: false,
                },
            ],
        ] {
            let window = start.window(0, &mut || false).unwrap();
            let mut desired = DesiredSelection::new(&window);
            let mut sequential = start.clone();
            for change in changes {
                desired.change(change).unwrap();
                sequential = sequential.selected(change, &mut || false).unwrap();
                let prepared = start.desired(&desired, &mut || false).unwrap();
                let prepared = prepared.window(0, &mut || false).unwrap();
                let expected = sequential.window(0, &mut || false).unwrap();
                assert_eq!(prepared.cursor, expected.cursor);
                assert_eq!(prepared.anchor, expected.anchor);
                assert_eq!(prepared.summary, expected.summary);
                assert_eq!(
                    prepared
                        .model
                        .selected_paths(PathFilter::Everything, &mut || false)
                        .unwrap(),
                    expected
                        .model
                        .selected_paths(PathFilter::Everything, &mut || false)
                        .unwrap()
                );
            }
        }
    }
    let empty = model(&[], Query::default(), None);
    let window = empty.window(0, &mut || false).unwrap();
    let mut desired = DesiredSelection::new(&window);
    desired.change(SelectionChange::All).unwrap();
    let prepared = empty
        .desired(&desired, &mut || false)
        .unwrap()
        .window(0, &mut || false)
        .unwrap();
    assert!(prepared.cursor.is_none());
    assert!(prepared.anchor.is_none());
    drop(prepared);
    drop(desired);
    drop(window);
    drop(empty);
    drop(cleared);
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn unseen_cursor_then_absolute_range_uses_that_anchor_and_additive_waits() {
    use crate::listing_intents::DesiredSelection;
    let original = model(&entries(), Query::default(), None);
    let window = original.window(0, &mut || false).unwrap();
    let mut desired = DesiredSelection::new(&window);
    desired.change(SelectionChange::Cursor(50)).unwrap();
    let before = desired.clone();
    assert_eq!(
        desired
            .change(SelectionChange::Range {
                target: 51,
                additive: true
            })
            .unwrap_err()
            .index,
        50
    );
    assert_eq!(desired, before);
    desired
        .change(SelectionChange::Range {
            target: 51,
            additive: false,
        })
        .unwrap();
    let sequential = original
        .selected(SelectionChange::Cursor(50), &mut || false)
        .unwrap()
        .selected(
            SelectionChange::Range {
                target: 51,
                additive: false,
            },
            &mut || false,
        )
        .unwrap();
    let prepared = original.desired(&desired, &mut || false).unwrap();
    let result = prepared.window(0, &mut || false).unwrap();
    let expected = sequential.window(0, &mut || false).unwrap();
    assert_eq!(result.cursor, expected.cursor);
    assert_eq!(result.anchor, expected.anchor);
    assert_eq!(
        prepared
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        sequential
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap()
    );
    desired
        .change(SelectionChange::Range {
            target: 55,
            additive: true,
        })
        .unwrap();
    assert_eq!(desired.retained_items().0, 1);
    drop(expected);
    drop(result);
    drop(prepared);
    drop(sequential);
    drop(before);
    drop(desired);
    drop(window);
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn remembered_totals_of_a_whole_page_order_it_at_once_and_mark_its_totals_as_estimates() {
    let values = entries();
    let original = model(
        &values,
        Query {
            show_hidden: true,
            sort: Sort::new(files::Column::Size, false),
            ..Query::default()
        },
        None,
    );
    let mut folders = values.iter().filter(|row| row.is_directory()).take(2);
    let first = folders.next().unwrap().path.clone();
    let second = folders.next().unwrap().path.clone();
    let value = |path: &PathBuf, bytes: u64, done: bool, remembered: bool| crate::sizes::Measured {
        path: path.clone(),
        bytes,
        items: 1_000,
        done,
        complete: done,
        remembered,
        generation: 3,
    };
    let session = original.facts_session();
    // A page's remembered totals arrive together, before any walk: none of
    // them may be lost to the next, as a running total would be.
    for (path, bytes) in [(&second, 70_000), (&first, 60_000)] {
        session
            .record_measurement(row_id(&values, path), &value(path, bytes, false, true))
            .unwrap();
    }
    assert!(!session.completed(row_id(&values, &first)).unwrap());
    let recalled = original.inputs_updated(&session, &mut || false).unwrap();
    let window = recalled.window(0, &mut || false).unwrap();
    assert_eq!(window.rows[0].value.path, second);
    assert_eq!(window.rows[1].value.path, first);
    assert!(window.measurements[0].as_ref().unwrap().remembered);
    assert!(window.measurements[1].as_ref().unwrap().remembered);
    assert_eq!(window.summary.remembered_folders, 2);
    assert!(window.summary.bytes_remembered() && !window.summary.bytes_complete());

    session
        .record_measurement(
            row_id(&values, &second),
            &value(&second, 50_000, true, false),
        )
        .unwrap();
    let walked = recalled.inputs_updated(&session, &mut || false).unwrap();
    let window = walked.window(0, &mut || false).unwrap();
    assert_eq!(
        window.rows[0].value.path, first,
        "the walk's own total reorders the page"
    );
    let second_row = window
        .rows
        .iter()
        .position(|row| row.value.path == second)
        .unwrap();
    let measurement = window.measurements[second_row].as_ref().unwrap();
    assert!(!measurement.remembered && measurement.done && measurement.complete);
    assert_eq!(window.summary.remembered_folders, 1);
    drop((window, walked, recalled, session, original));
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn worker_measurements_reorder_complete_view_preserve_selection_and_expose_partial_facts() {
    let values = entries();
    let original = model(
        &values,
        Query {
            show_hidden: true,
            sort: Sort::new(files::Column::Size, false),
            ..Query::default()
        },
        None,
    );
    let mut folders = values.iter().filter(|row| row.is_directory()).take(2);
    let first = folders.next().unwrap().path.clone();
    let second = folders.next().unwrap().path.clone();
    let ordered = paths(&original);
    let index = ordered.iter().position(|path| path == &first).unwrap() as u64;
    let selected = original
        .selected(SelectionChange::Only(index), &mut || false)
        .unwrap();
    let changes = [
        crate::sizes::Measured {
            path: first.clone(),
            bytes: 90001,
            items: 91,
            done: true,
            complete: true,
            remembered: false,
            generation: 7,
        },
        crate::sizes::Measured {
            path: second.clone(),
            bytes: 80002,
            items: 81,
            done: true,
            complete: false,
            remembered: false,
            generation: 7,
        },
    ];
    let session = selected.facts_session();
    for change in &changes {
        session
            .record_measurement(row_id(&values, &change.path), change)
            .unwrap();
    }
    assert!(selected.inputs_updated(&session, &mut || true).is_err());
    let measured = selected.inputs_updated(&session, &mut || false).unwrap();
    let window = measured.window(0, &mut || false).unwrap();
    assert_eq!(window.rows[0].value.path, first);
    assert_eq!(window.rows[1].value.path, second);
    assert_eq!(window.rows[0].value.total, Some(90001));
    assert_eq!(window.measurements[0].as_ref().unwrap().items, 91);
    assert!(window.measurements[0].as_ref().unwrap().complete);
    assert!(window.measurements[1].as_ref().unwrap().done);
    assert!(!window.measurements[1].as_ref().unwrap().complete);
    assert!(!window.summary.bytes_complete());
    assert!(window.summary.selected_bytes_complete());
    assert_eq!(window.summary.selected_bytes, 90001);
    assert_eq!(window.selected_measurements[0].as_ref().unwrap().items, 91);
    let offpage = measured.window(50, &mut || false).unwrap();
    assert_eq!(offpage.cursor_measurement.as_ref().unwrap().path, first);
    assert_eq!(offpage.selected_sample[0].1.value.path, first);
    let progress = crate::sizes::Measured {
        path: first.clone(),
        bytes: 91000,
        items: 99,
        done: false,
        complete: false,
        remembered: false,
        generation: 7,
    };
    session
        .record_measurement(row_id(&values, &first), &progress)
        .unwrap();
    let changed = measured.inputs_updated(&session, &mut || false).unwrap();
    assert!(!changed
        .window(0, &mut || false)
        .unwrap()
        .summary
        .selected_bytes_complete());
    assert_eq!(
        measured
            .window(0, &mut || false)
            .unwrap()
            .summary
            .selected_bytes,
        90001
    );
    assert_eq!(
        selected
            .window(index, &mut || false)
            .unwrap()
            .cursor
            .as_ref()
            .unwrap()
            .1
            .value
            .total,
        None
    );
    let fresh = Handle::from_source_with_facts(
        values.clone(),
        window.query.clone(),
        configuration(),
        Some(&measured),
        false,
        &mut || false,
    )
    .unwrap();
    let fresh_window = fresh.window(0, &mut || false).unwrap();
    assert_eq!(
        fresh
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        std::slice::from_ref(&first)
    );
    assert!(fresh_window.cursor_measurement.is_none());
    assert!(fresh_window
        .selected_measurements
        .iter()
        .all(Option::is_none));
    let mut refreshed = values;
    refreshed.reverse();
    refreshed
        .iter_mut()
        .find(|row| row.path == first)
        .unwrap()
        .kind = files::Kind::File;
    let refresh = model(&refreshed, window.query.clone(), Some(&measured));
    let index = paths(&refresh)
        .iter()
        .position(|path| path == &first)
        .unwrap() as u64;
    let all = refresh.window_range(index, 1, &mut || false).unwrap();
    assert_eq!(all.rows[0].value.path, first);
    assert!(all.measurements[0].is_none());
    assert!(all.rows[0].value.total.is_none());
    let before = measured
        .selected_paths(PathFilter::Everything, &mut || false)
        .unwrap();
    assert_eq!(before, [first]);
    drop(all);
    drop(refresh);
    drop(fresh_window);
    drop(fresh);
    drop(offpage);
    drop(window);
    drop(changed);
    drop(measured);
    drop(selected);
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn cut_markers_follow_full_selected_paths_across_windows_refresh_and_aliases() {
    use crate::listing_worker::{Command, Job, Replies, Reply, SelectionPurpose};
    let values = entries();
    let original = model(
        &values,
        Query {
            show_hidden: true,
            ..Query::default()
        },
        None,
    );
    let all = original
        .selected(SelectionChange::All, &mut || false)
        .unwrap();
    let mut command = Command {
        identity: 10,
        replies: Replies::default(),
        job: Job::Paths {
            model: all.clone(),
            filter: PathFilter::Everything,
            purpose: SelectionPurpose::Clipboard { cut: true },
            ticket: crate::listing_worker::ExportTicket::new(
                seeddesk_app_ui::clipboard::ContentRetirement::acquire().unwrap(),
            ),
        },
    };
    let Reply::Paths {
        paths: cut_paths,
        cut_context: Some(cut),
        ..
    } = crate::listing_worker::execute(&command, &|| false)
        .unwrap()
        .into_result()
        .unwrap()
    else {
        panic!("cut context");
    };
    assert_eq!(cut_paths, paths(&all));
    let mut refreshed = values;
    refreshed.reverse();
    for row in &mut refreshed {
        row.path = Path::new("/fixture/.").join(row.path.file_name().unwrap());
    }
    let refresh = model(
        &refreshed,
        Query {
            show_hidden: true,
            ..Query::default()
        },
        None,
    );
    let context = WindowContext {
        cut_generation: 17,
        cut: Some(cut.clone()),
    };
    command.job = Job::WithContext {
        context,
        job: Box::new(Job::PageRange {
            model: refresh.clone(),
            start: 60,
            count: 3,
        }),
    };
    let Reply::Window(window) = crate::listing_worker::execute(&command, &|| false)
        .unwrap()
        .into_result()
        .unwrap()
    else {
        panic!("window");
    };
    assert_eq!(window.cut_generation, 17);
    assert!(window.cut.iter().all(|flag| *flag));
    assert_eq!(window.cut.len(), window.rows.len());
    command.job = Job::WithContext {
        context: WindowContext {
            cut_generation: 18,
            cut: None,
        },
        job: Box::new(Job::PageRange {
            model: refresh.clone(),
            start: 60,
            count: 3,
        }),
    };
    let Reply::Window(cleared) = crate::listing_worker::execute(&command, &|| false)
        .unwrap()
        .into_result()
        .unwrap()
    else {
        panic!("window");
    };
    assert_eq!(cleared.cut_generation, 18);
    assert!(cleared.cut.iter().all(|flag| !*flag));
    drop(cut);
    drop(command);
    drop(cleared);
    drop(window);
    drop(refresh);
    drop(all);
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn requested_paths_prepare_offpage_focus_and_selection_without_fallback_or_omission() {
    use crate::listing_worker::{Command, Job, Replies, Reply};
    let original = model(
        &entries(),
        Query {
            show_hidden: true,
            ..Query::default()
        },
        None,
    );
    let ordered = paths(&original);
    let input = vec![
        ordered[60].clone(),
        "/fixture/absent".into(),
        ordered[10].clone(),
        ordered[60].clone(),
    ];
    let command = Command {
        identity: 31,
        replies: Replies::default(),
        job: Job::SelectPaths {
            model: original.clone(),
            paths: crate::listing_worker::PathsInput::new(
                input.clone(),
                seeddesk_app_ui::clipboard::ContentRetirement::acquire()
                    .unwrap()
                    .into_shared(),
            ),
            multiple: true,
        },
    };
    let Reply::Revealed {
        window,
        missing,
        cleanup,
    } = crate::listing_worker::execute(&command, &|| false)
        .unwrap()
        .into_result()
        .unwrap()
    else {
        panic!("revealed");
    };
    assert_eq!(missing, [input[1].clone()]);
    cleanup.retire(missing);
    assert_eq!(window.start, 60);
    assert_eq!(window.cursor.as_ref().unwrap().0, 60);
    assert_eq!(window.anchor, Some(60));
    assert_eq!(window.summary.selected, 2);
    assert!(!window.automatic_selection);
    assert_eq!(
        window
            .model
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        [ordered[10].clone(), ordered[60].clone()]
    );
    assert_eq!(window.selected_sample.len(), 2);
    let single = Command {
        identity: 32,
        replies: Replies::default(),
        job: Job::SelectPaths {
            model: original.clone(),
            paths: crate::listing_worker::PathsInput::new(
                input,
                seeddesk_app_ui::clipboard::ContentRetirement::acquire()
                    .unwrap()
                    .into_shared(),
            ),
            multiple: false,
        },
    };
    let Reply::Revealed {
        window: one,
        missing,
        cleanup,
    } = crate::listing_worker::execute(&single, &|| false)
        .unwrap()
        .into_result()
        .unwrap()
    else {
        panic!("revealed");
    };
    assert_eq!(missing, [PathBuf::from("/fixture/absent")]);
    cleanup.retire(missing);
    assert_eq!(one.summary.selected, 1);
    assert_eq!(one.selected_sample[0].1.value.path, ordered[60]);
    let absent = Command {
        identity: 33,
        replies: Replies::default(),
        job: Job::SelectPaths {
            model: original.clone(),
            paths: crate::listing_worker::PathsInput::new(
                vec![PathBuf::from("/fixture/absent")],
                seeddesk_app_ui::clipboard::ContentRetirement::acquire()
                    .unwrap()
                    .into_shared(),
            ),
            multiple: true,
        },
    };
    let Reply::Revealed { window: empty, .. } = crate::listing_worker::execute(&absent, &|| false)
        .unwrap()
        .into_result()
        .unwrap()
    else {
        panic!("revealed");
    };
    assert_eq!(empty.summary.selected, 0);
    assert!(empty.cursor.is_none());
    assert!(empty.selected_sample.is_empty());
    assert!(!empty.automatic_selection);
    assert!(crate::listing_worker::execute(&command, &|| true).is_none());
    assert_eq!(
        original.window(0, &mut || false).unwrap().summary.selected,
        1
    );
    drop(empty);
    drop(absent);
    drop(one);
    drop(single);
    drop(window);
    drop(command);
    drop(original);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn canonical_facts_and_unverified_selection_counts_include_offpage_rows() {
    let mut values = entries();
    for (index, row) in values.iter_mut().enumerate() {
        if index % 5 == 0 {
            row.facts = files::Facts::Unreadable(format!("failure-{index}"));
        } else if index % 7 == 0 {
            row.facts = files::Facts::Pending;
        }
    }
    let handle = model(
        &values,
        Query {
            show_hidden: true,
            ..Query::default()
        },
        None,
    );
    let all = handle
        .selected(SelectionChange::All, &mut || false)
        .unwrap();
    let window = all.window(40, &mut || false).unwrap();
    let unreadable = values
        .iter()
        .filter(|row| matches!(row.facts, files::Facts::Unreadable(_)))
        .count() as u64;
    let pending = values
        .iter()
        .filter(|row| row.facts == files::Facts::Pending)
        .count() as u64;
    assert_eq!(window.source.count, values.len() as u64);
    assert_eq!(window.source.unreadable, unreadable);
    assert_eq!(window.source.pending, pending);
    assert!(!window.source.complete());
    assert_eq!(window.summary.selected_unverified, unreadable + pending);
    assert_eq!(window.summary.unverified, unreadable + pending);
    assert!(!window.summary.selected_bytes_complete());
    assert_eq!(window.source.problems.as_ref().unwrap().lines().count(), 8);
    assert!(all
        .selected_paths(PathFilter::Files, &mut || false)
        .is_err());
    let cleared = all.selected(SelectionChange::Clear, &mut || false).unwrap();
    assert_eq!(
        cleared
            .window(0, &mut || false)
            .unwrap()
            .summary
            .selected_unverified,
        0
    );
    drop((window, cleared, all, handle));
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn terminal_export_claims_one_reservation_before_gather_and_replay_fails_explicitly() {
    use crate::listing_worker::{Command, ExportTicket, Job, Replies, Reply, SelectionPurpose};
    let handle = model(&entries(), Query::default(), None);
    let command = Command {
        identity: 1,
        replies: Replies::default(),
        job: Job::Paths {
            model: handle.clone(),
            filter: PathFilter::Everything,
            purpose: SelectionPurpose::Clipboard { cut: false },
            ticket: ExportTicket::new(
                seeddesk_app_ui::clipboard::ContentRetirement::acquire().unwrap(),
            ),
        },
    };
    let replay = command.clone();
    let response = crate::listing_worker::execute(&command, &|| false).unwrap();
    let Reply::Paths {
        paths,
        clipboard_offer,
        cleanup,
        ..
    } = response.into_result().unwrap()
    else {
        panic!("paths");
    };
    assert_eq!(paths, clipboard_offer.as_ref().unwrap().paths);
    assert_eq!(paths.len(), 1);
    assert!(crate::listing_worker::execute(&replay, &|| false)
        .unwrap()
        .into_result()
        .unwrap_err()
        .contains("already collected"));
    cleanup.retire((paths, clipboard_offer));
    drop((command, replay, handle));
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn deferred_link_cursor_and_streamed_fact_update_keep_raw_ids_selection_and_full_counts() {
    let mut values = entries();
    for value in &mut values {
        if value.link {
            value.facts = files::Facts::Pending;
            value.kind = files::Kind::File;
        }
    }
    let original = model(
        &values,
        Query {
            show_hidden: true,
            ..Query::default()
        },
        None,
    );
    let selected = original
        .selected(SelectionChange::All, &mut || false)
        .unwrap();
    let mut pending = selected.pending_links();
    let session = selected.facts_session();
    let mut observed = Vec::new();
    while let Some(path) = pending.next(&mut || false).unwrap() {
        let mut value = values
            .iter()
            .find(|value| value.path == path)
            .unwrap()
            .clone();
        value.facts = files::Facts::Known;
        value.kind = files::Kind::Directory;
        observed.push(path);
        session.record_entry(value).unwrap();
    }
    assert_eq!(
        observed.len(),
        values.iter().filter(|value| value.link).count()
    );
    let refreshed = selected.inputs_updated(&session, &mut || false).unwrap();
    let window = refreshed.window(40, &mut || false).unwrap();
    assert_eq!(window.source.pending, 0);
    assert_eq!(window.summary.selected_unverified, 0);
    assert_eq!(window.summary.selected, values.len() as u64);
    assert_eq!(
        window.source.count,
        selected.window(0, &mut || false).unwrap().source_count
    );
    assert_eq!(
        refreshed
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap()
            .len(),
        values.len()
    );
    assert!(
        selected.window(0, &mut || false).unwrap().source.pending > 0,
        "old displayed model remains immutable"
    );
    let mut next = selected.pending_links();
    assert_eq!(
        next.next(&mut || true).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    drop((
        window, next, pending, session, refreshed, selected, original,
    ));
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn cumulative_inputs_keep_accepted_facts_across_replaced_jobs_and_exact_acknowledgments() {
    let mut values = entries();
    for row in &mut values {
        if row.link {
            row.facts = files::Facts::Pending;
        }
    }
    let original = model(
        &values,
        Query {
            show_hidden: true,
            ..Query::default()
        },
        None,
    );
    let selected = original
        .selected(SelectionChange::All, &mut || false)
        .unwrap();
    let session = selected.facts_session();
    let folders = values
        .iter()
        .filter(|value| value.is_directory())
        .map(|value| (row_id(&values, &value.path), value))
        .collect::<Vec<_>>();
    let (first_id, first) = folders[0];
    let (second_id, second) = folders[1];
    let measured = |row: &Entry, bytes, done| crate::sizes::Measured {
        path: row.path.clone(),
        bytes,
        items: 17,
        done,
        complete: done,
        remembered: false,
        generation: 7,
    };
    assert!(session
        .record_measurement(first_id, &measured(first, 12, true))
        .unwrap());
    assert!(!session
        .record_measurement(second_id, &measured(second, 34, true))
        .unwrap());
    assert!(selected.inputs_updated(&session, &mut || true).is_err());
    assert_eq!(
        session.accepted_measurements(),
        2,
        "a replaced model job leaves accepted facts in the session"
    );
    let prepared = selected.inputs_updated(&session, &mut || false).unwrap();
    let window = prepared.window(0, &mut || false).unwrap();
    assert!(!session.acknowledge(window.inputs_revision));
    assert!(session.completed(first_id).unwrap());
    assert!(session.completed(second_id).unwrap());
    assert_eq!(prepared.window(0, &mut || false).unwrap().inputs, session);
    let mut changed = values.iter().find(|value| value.link).unwrap().clone();
    changed.facts = files::Facts::Known;
    assert!(session.record_entry(changed).unwrap());
    let with_entry = prepared.inputs_updated(&session, &mut || false).unwrap();
    let updated = with_entry.window(0, &mut || false).unwrap();
    assert_eq!(updated.source.pending + 1, window.source.pending);
    assert!(
        session.acknowledge(window.inputs_revision),
        "old ack must rearm newer accepted facts"
    );
    assert!(!session.acknowledge(updated.inputs_revision));
    assert_eq!(updated.summary.selected, values.len() as u64);
    let other = model(&values, Query::default(), None);
    assert!(other.inputs_updated(&session, &mut || false).is_err());
    session.close();
    assert!(with_entry.inputs_updated(&session, &mut || false).is_err());
    drop((
        other, updated, with_entry, window, prepared, session, selected, original,
    ));
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn one_active_progress_slot_coalesces_reports_without_losing_completed_facts() {
    let values = entries();
    let original = model(
        &values,
        Query {
            show_hidden: true,
            ..Query::default()
        },
        None,
    );
    let session = original.facts_session();
    let folder = values.iter().find(|entry| entry.is_directory()).unwrap();
    let id = row_id(&values, &folder.path);
    for bytes in 1..=100 {
        session
            .record_measurement(
                id,
                &crate::sizes::Measured {
                    path: folder.path.clone(),
                    bytes,
                    items: bytes,
                    done: false,
                    complete: false,
                    remembered: false,
                    generation: 1,
                },
            )
            .unwrap();
    }
    assert_eq!(
        session.accepted_measurements(),
        0,
        "progress keeps one latest record, not a history"
    );
    let partial = original.inputs_updated(&session, &mut || false).unwrap();
    assert!(!session.completed(id).unwrap());
    session
        .record_measurement(
            id,
            &crate::sizes::Measured {
                path: folder.path.clone(),
                bytes: 123,
                items: 101,
                done: true,
                complete: false,
                remembered: false,
                generation: 1,
            },
        )
        .unwrap();
    let finished = partial.inputs_updated(&session, &mut || false).unwrap();
    assert!(session.completed(id).unwrap());
    assert_eq!(session.accepted_measurements(), 1);
    let index = paths(&finished)
        .iter()
        .position(|path| path == &folder.path)
        .unwrap() as u64;
    let window = finished.window_range(index, 1, &mut || false).unwrap();
    let fact = window.measurements[0].clone().unwrap();
    assert_eq!(
        (fact.bytes, fact.items, fact.done, fact.complete),
        (123, 101, true, false)
    );
    drop(window);
    drop((finished, partial, session, original));
    crate::owned_work::finish_retirements_for_test();
}

const UNUSABLE_CACHE: &str = "SEEDDESK_LISTING_UNUSABLE_CACHE";

struct ManyNames(u32);
impl files::DirectoryReader for ManyNames {
    fn names(
        &mut self,
        _: &Path,
    ) -> io::Result<Box<dyn Iterator<Item = io::Result<std::ffi::OsString>>>> {
        Ok(Box::new((0..self.0).map(|number| {
            Ok(format!("a fairly long report name, number {number:06}.txt").into())
        })))
    }
    fn lstat(&mut self, _: &Path) -> io::Result<files::Observed> {
        Ok(files::Observed {
            kind: files::Kind::File,
            link: false,
            size: 1,
            modified: None,
            revision: None,
            mode: 0o644,
        })
    }
    fn stat(&mut self, path: &Path) -> io::Result<files::Observed> {
        self.lstat(path)
    }
}

fn open_large_listing_without_cache() {
    let cache = crate::homes::Home::Cache.app_directory("seeddesk-file-browser");
    assert!(cache.as_ref().is_none_or(|cache| !cache.is_dir()));
    let count = 20_000;
    let handle = Handle::read_from(
        ReadSource {
            reader: &mut ManyNames(count),
            links: files::LinkPolicy::Defer,
        },
        Path::new("/large"),
        Query::default(),
        Configuration::browser(),
        None,
        true,
        &mut || false,
    )
    .unwrap();
    let last = handle.window(u64::from(count) - 1, &mut || false).unwrap();
    assert_eq!(last.summary.count, u64::from(count));
    assert_eq!(last.rows.len(), 1);
    let all = handle
        .selected(SelectionChange::All, &mut || false)
        .unwrap();
    let selected = all
        .selected_paths(PathFilter::Everything, &mut || false)
        .unwrap();
    assert_eq!(selected.len(), count as usize);
    assert!(cache.is_none_or(|cache| !cache.exists()));
    println!("LISTING OPENED {}", selected.len());
}

/// A folder past any working budget opens whether the cache location cannot
/// be worked out at all or lies under a file, so nothing can be written there.
/// The test runs itself again as a child with that environment.
#[test]
fn a_large_folder_opens_while_the_cache_location_is_unusable() {
    if std::env::var_os(UNUSABLE_CACHE).is_some() {
        open_large_listing_without_cache();
    } else {
        let scratch = crate::test_scratch_directory("listing-model", "unusable-cache");
        let blocker = scratch.join("cache-is-a-file");
        seeddesk_atomic_file::write(&blocker, b"not a directory").unwrap();
        for (home, cache) in [
            (
                PathBuf::from("relative-home"),
                PathBuf::from("relative-cache"),
            ),
            (blocker.clone(), blocker.clone()),
        ] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "listing_model::tests::a_large_folder_opens_while_the_cache_location_is_unusable",
                    "--nocapture",
                ])
                .env(UNUSABLE_CACHE, "1")
                .env("HOME", &home)
                .env("XDG_CACHE_HOME", &cache)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("LISTING OPENED 20000"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        crate::remove_test_scratch(&scratch);
    }
}

#[test]
fn size_reports_update_their_rows_in_place_without_rebuilding_the_folder() {
    let values = entries();
    let original = model(&values, Query::default(), None);
    let session = original.facts_session();
    let folder = values.iter().find(|entry| entry.is_directory()).unwrap();
    session
        .record_measurement(
            row_id(&values, &folder.path),
            &crate::sizes::Measured {
                path: folder.path.clone(),
                bytes: 4096,
                items: 3,
                done: true,
                complete: true,
                remembered: false,
                generation: 1,
            },
        )
        .unwrap();
    let measured = original.inputs_updated(&session, &mut || false).unwrap();
    // Sorted by name, a size changes no position: the entries and the order
    // are the very ones the earlier model holds.
    assert!(Arc::ptr_eq(&measured.0.source, &original.0.source));
    assert!(Arc::ptr_eq(&measured.0.view, &original.0.view));
    let index = paths(&measured)
        .iter()
        .position(|path| path == &folder.path)
        .unwrap() as u64;
    let window = measured.window_range(index, 1, &mut || false).unwrap();
    assert_eq!(window.rows[0].value.total, Some(4096));
    assert_eq!(
        window.summary.bytes,
        original.window(0, &mut || false).unwrap().summary.bytes + 4096
    );
    let bigger = measured
        .query(
            Query {
                sort: Sort::new(files::Column::Size, false),
                ..Query::default()
            },
            &mut || false,
        )
        .unwrap();
    assert_eq!(paths(&bigger)[0], folder.path);
}

#[test]
fn arrival_order_appends_at_end_keeps_selection_and_supports_location_sort_and_mutations() {
    let make = |path: &str, kind: files::Kind| Entry {
        path: PathBuf::from(path),
        name: Path::new(path)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        kind,
        link: false,
        size: 10,
        total: None,
        modified: Some(100),
        preview_revision: None,
        executable: false,
        facts: files::Facts::Known,
    };
    let query = Query {
        arrival_order: true,
        ..Query::default()
    };
    let first_batch = vec![
        make("/root/zeta.txt", files::Kind::File),
        make("/root/b/alpha.txt", files::Kind::File),
    ];
    let model = Handle::from_arrival(
        first_batch,
        query.clone(),
        Configuration::browser(),
        None,
        &mut || false,
    )
    .unwrap();
    let model = model
        .selected(SelectionChange::Only(1), &mut || false)
        .unwrap();
    // Append a file whose name sorts alphabetically earlier (`aaa.txt`): in
    // arrival_order it must land strictly at the end without shifting rows 0..2.
    let appended = model
        .append_arrival(
            vec![make("/root/a/aaa.txt", files::Kind::File)],
            &mut || false,
        )
        .unwrap();
    assert_eq!(
        paths(&appended),
        [
            PathBuf::from("/root/zeta.txt"),
            PathBuf::from("/root/b/alpha.txt"),
            PathBuf::from("/root/a/aaa.txt"),
        ]
    );
    assert_eq!(
        appended
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        [PathBuf::from("/root/b/alpha.txt")]
    );
    let by_location = appended
        .query(
            Query {
                sort: Sort::new(files::Column::Location, true),
                arrival_order: false,
                ..Query::default()
            },
            &mut || false,
        )
        .unwrap();
    assert_eq!(
        paths(&by_location),
        [
            PathBuf::from("/root/zeta.txt"),
            PathBuf::from("/root/a/aaa.txt"),
            PathBuf::from("/root/b/alpha.txt"),
        ]
    );
    let renamed = make("/root/b/alpha-renamed.txt", files::Kind::File);
    let mutated = appended
        .mutate_entries(
            &[PathBuf::from("/root/zeta.txt")],
            &[(PathBuf::from("/root/b/alpha.txt"), renamed)],
            &mut || false,
        )
        .unwrap();
    assert_eq!(
        paths(&mutated),
        [
            PathBuf::from("/root/b/alpha-renamed.txt"),
            PathBuf::from("/root/a/aaa.txt"),
        ]
    );
    assert_eq!(
        mutated
            .selected_paths(PathFilter::Everything, &mut || false)
            .unwrap(),
        [PathBuf::from("/root/b/alpha-renamed.txt")]
    );
    drop(mutated);
    drop(by_location);
    drop(appended);
    drop(model);
    crate::owned_work::finish_retirements_for_test();
}

/// Neither a search that keeps finding things nor a link being looked up may
/// copy the whole folder for each step, and each step must still be exactly
/// the folder it would be if it were read afresh.
#[test]
fn small_changes_share_the_folder_they_do_not_touch() {
    let make = |index: usize, facts: files::Facts| files::Entry {
        path: format!("/root/{index:06}").into(),
        name: format!("{index:06}"),
        kind: files::Kind::File,
        link: true,
        executable: false,
        size: 1,
        total: None,
        modified: None,
        preview_revision: None,
        facts,
    };
    let shown = |model: &Handle| -> Vec<files::Entry> {
        let entry = |id: &Id| model.0.entry(*id).clone();
        model.0.view.iter().map(entry).collect()
    };
    let query = Query {
        arrival_order: true,
        ..Query::default()
    };
    let facts = |index: usize| match index % 300 {
        7 => files::Facts::Unreadable(format!("no {index}")),
        8 => files::Facts::Pending,
        _ => files::Facts::Known,
    };
    let everything: Vec<_> = (0..4096).map(|index| make(index, facts(index))).collect();
    let mut grown = Handle::from_arrival(
        everything[..64].to_vec(),
        query.clone(),
        Configuration::browser(),
        None,
        &mut || false,
    )
    .unwrap();
    for batch in everything[64..].chunks(64) {
        let next = grown.append_arrival(batch.to_vec(), &mut || false).unwrap();
        let shared = next.0.source.entries.shared_blocks(&grown.0.source.entries);
        let whole = grown.0.source.len() / 256;
        assert!(
            shared >= whole,
            "{shared} of {whole} full blocks are shared"
        );
        grown = next;
    }
    let afresh = Handle::from_arrival(
        everything.clone(),
        query,
        Configuration::browser(),
        None,
        &mut || false,
    )
    .unwrap();
    assert_eq!(shown(&grown), shown(&afresh));
    assert_eq!(grown.0.source.info, afresh.0.source.info);
    assert_eq!(grown.0.summary, afresh.0.summary);

    let folder = Handle::from_arrival(
        everything.clone(),
        Query::default(),
        Configuration::browser(),
        None,
        &mut || false,
    )
    .unwrap();
    // A pending link turns out readable, another one not, and an unreadable
    // one becomes readable.
    for (index, facts) in [
        (8, files::Facts::Known),
        (308, files::Facts::Unreadable("gone".into())),
        (7, files::Facts::Known),
    ] {
        let mut now = everything.clone();
        now[index] = make(index, facts.clone());
        let updated = folder
            .updated(
                &[now[index].clone()],
                &[],
                InputRevision::default(),
                &mut || false,
            )
            .unwrap();
        let blocks = everything.len().div_ceil(256);
        assert_eq!(
            updated
                .0
                .source
                .entries
                .shared_blocks(&folder.0.source.entries),
            blocks - 1
        );
        let afresh = Handle::from_arrival(
            now,
            Query::default(),
            Configuration::browser(),
            None,
            &mut || false,
        )
        .unwrap();
        assert_eq!(updated.0.source.info, afresh.0.source.info, "{facts:?}");
        assert_eq!(updated.0.summary, afresh.0.summary);
        assert_eq!(shown(&updated), shown(&afresh));
    }
    drop((grown, afresh, folder));
    crate::owned_work::finish_retirements_for_test();
}

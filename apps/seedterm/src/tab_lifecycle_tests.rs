use super::*;
use crate::test_support::{click_rect, scrolled_window as window};
use seeddesk_app_storage::test_support::Directory;

#[test]
fn fractional_scroll_belongs_to_the_grid_pane_focus_and_gesture() {
    let mut app = window();
    let row = f64::from(app.metrics.height);
    for _ in 0..10 {
        app.scroll_axis(0, -row / 4.0, false);
    }
    assert_eq!(app.tabs[0].screen.view, 2);
    app.scroll_axis(0, 0.0, true);
    app.scroll_axis(0, -row / 2.0, false);
    assert_eq!(app.tabs[0].screen.view, 2);
    app.focus_changed(false);
    app.focus_changed(true);
    app.scroll_axis(0, -row / 2.0, false);
    assert_eq!(app.tabs[0].screen.view, 2);
    app.pointer_left();
    let grid = layout::compute(&app).grid;
    app.pointer_moved(f64::from(grid.x + 1), f64::from(grid.y + 1));
    app.scroll_axis(0, -row / 2.0, false);
    assert_eq!(app.tabs[0].screen.view, 2);
    app.open_detached_tab();
    app.select_tab(0);
    app.scroll_axis(0, -row / 2.0, false);
    assert_eq!(app.tabs[0].screen.view, 2);
    app.scroll_axis(-1, 0.0, false);
    assert_eq!(app.tabs[0].screen.view, 5);
}

#[test]
fn character_drag_reaches_the_last_cell_on_the_final_row_in_both_directions() {
    for reverse in [false, true] {
        let mut app = App::for_test();
        let placed = layout::compute(&app);
        let columns = placed.columns;
        app.tabs[0]
            .screen
            .feed(format!("\x1b[{};1H{}", placed.rows, "X".repeat(columns)).as_bytes());
        let x0 = f64::from(placed.grid.x + placed.cell.advance * (columns as i32 - 3));
        let x1 = f64::from(placed.grid.x + placed.cell.advance * columns as i32);
        let y = f64::from(placed.grid.y + placed.cell.height * (placed.rows as i32 - 1));
        let (start, end) = if reverse { (x1, x0) } else { (x0, x1) };
        app.start_selection(&placed, start, y, 1);
        app.extend_selection(&placed, end, y);
        assert_eq!(app.selected_text().as_deref(), Some("XXX"));
    }
}

fn shown(app: &mut App) -> Held<u64> {
    app.settle_subjects();
    app.shown.hold().expect("a tab is on show")
}

#[test]
fn a_read_completed_after_return_to_its_original_tab_stays_dropped() {
    let mut app = window();
    app.tabs[0].screen.scroll_view(5);
    let reading = app.tabs[0].screen.view;
    assert!(!app.tabs[0].screen.at_bottom());
    let asked = shown(&mut app);
    app.open_detached_tab();
    app.pasted_bytes(asked, b"hidden".to_vec());
    assert!(!app.tabs[0].screen.at_bottom());
    assert_eq!(app.tabs[0].screen.view, reading);
    app.select_tab(0);
    app.pasted_bytes(asked, b"visible again".to_vec());
    assert_eq!(app.tabs[0].screen.view, reading);
    let fresh = shown(&mut app);
    app.pasted_bytes(fresh, b"asked again".to_vec());
    assert!(app.tabs[0].screen.at_bottom());
}

#[test]
fn already_admitted_typeahead_keeps_its_order_after_the_tab_is_hidden() {
    let mut app = window();
    let asked = shown(&mut app);
    assert!(app.tabs[0].pending.paste(b"accepted".to_vec(), false));
    app.open_detached_tab();
    app.pasted_bytes(asked, b"rejected".to_vec());
    let mut bytes = Vec::new();
    app.tabs[0].pending.flush(|part| {
        bytes.extend_from_slice(part);
        Ok(part.len())
    });
    assert_eq!(bytes, b"accepted");
}

#[test]
fn retained_panes_progress_while_a_start_is_blocked_and_late_completion_keeps_identity() {
    let mut app = window();
    app.tabs[0].capture_input();
    let (entered, arrived) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    assert!(app.begin_start(
        move |_, _, _, _| {
            entered.send(()).unwrap();
            wait.recv().unwrap();
            Err(std::io::Error::other("controlled start failure"))
        },
        false
    ));
    arrived.recv().unwrap();
    let id = app.tab().unwrap().id;
    app.select_tab(0);
    app.tabs[0].hold_output_for_test(b"still responsive");
    app.key(Key::Character, Modifiers::default(), Some("k"));
    app.poll_shells();
    assert_eq!(app.tabs[0].captured_input(), b"k");
    assert!(app.tabs[1].starting());
    release.send(()).unwrap();
    app.tabs[1].start.as_ref().unwrap().wait();
    app.poll_shells();
    assert_eq!(app.active, 0, "late completion must not switch the pane");
    assert_eq!(app.tabs[1].id, id);
    assert!(app.tabs[1]
        .trouble
        .as_deref()
        .unwrap()
        .contains("controlled start failure"));
}

#[test]
fn closed_starts_keep_their_finite_worker_ownership_until_blocking_work_returns() {
    use crate::startup::{Pool, Start};
    let pool = Pool::default();
    let mut starts = Vec::new();
    let mut releases = Vec::new();
    let mut results = Vec::new();
    for _ in 0..4 {
        let (entered, arrived) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (done, result) = std::sync::mpsc::channel();
        starts.push(
            Start::spawn(&pool, move |stop| {
                entered.send(()).unwrap();
                wait.recv().unwrap();
                done.send(stop.load(std::sync::atomic::Ordering::Acquire))
                    .unwrap();
                Err(std::io::Error::other("controlled completion"))
            })
            .unwrap(),
        );
        arrived.recv().unwrap();
        releases.push(release);
        results.push(result);
    }
    drop(starts);
    assert!(Start::spawn(&pool, |_| panic!("exhausted start ran")).is_err());
    for release in releases {
        release.send(()).unwrap();
    }
    for result in results {
        assert!(result.recv().unwrap(), "close did not cancel admission");
    }
}

#[test]
fn posix_file_arguments_preserve_literal_bytes_without_submitting() {
    use std::os::unix::ffi::OsStringExt;
    let paths = [
        PathBuf::from("/tmp/a b"),
        PathBuf::from("/tmp/o'neil"),
        PathBuf::from("/tmp/line\nbreak"),
        PathBuf::from(OsString::from_vec(b"/tmp/\xff".to_vec())),
    ];
    assert_eq!(
        quote_local_paths(&paths[..2]).unwrap(),
        b"'/tmp/a b' '/tmp/o'\\''neil'"
    );
    assert_eq!(
        quote_local_paths(&paths[2..3]).unwrap(),
        b"'/tmp/line''\n''break'"
    );
    assert_eq!(
        quote_local_paths(&paths[3..]).unwrap(),
        b"\"$(printf '\\057\\164\\155\\160\\057\\377')\""
    );
    let controls = quote_local_paths(&[PathBuf::from("/tmp/a\r\x1b\tb")]).unwrap();
    assert!(!controls.iter().any(|b| matches!(b, b'\r' | 0x1b | b'\t')));
    assert!(quote_local_paths(&[PathBuf::from("relative")]).is_err());
    assert!(quote_local_paths(&[PathBuf::from(OsString::from_vec(b"/tmp/\0".to_vec()))]).is_err());
}

#[test]
fn preserving_display_reset_keeps_both_buffers_history_and_reading_position() {
    let mut app = window();
    let rows = |screen: &Screen| {
        (0..screen.total_rows())
            .map(|at| {
                let line = screen.line(at).unwrap();
                line.text(0, line.retained_columns())
            })
            .collect::<Vec<_>>()
    };
    let primary = rows(&app.tabs[0].screen);
    app.tabs[0].screen.scroll_view(7);
    let total = app.tabs[0].screen.total_rows();
    let view = app.tabs[0].screen.view;
    app.tabs[0]
        .screen
        .feed(b"\x1b[?25l\x1b[?2004h\x1b[?1003h\x1b[?1004h\x1b(0");
    assert!(app.run_table_command(crate::commands::RESET_DISPLAY));
    let screen = &app.tabs[0].screen;
    assert_eq!(screen.total_rows(), total);
    assert_eq!(screen.view, view);
    assert_eq!(rows(screen), primary);
    assert!(screen.modes.cursor_visible);
    assert!(!screen.modes.bracketed_paste);
    assert!(!screen.modes.focus_events);
    assert_eq!(screen.modes.mouse(), MouseTracking::Off);
    app.tabs[0].screen.feed(b"\x1b[?1049hALT");
    let alternate = rows(&app.tabs[0].screen);
    assert!(app.run_table_command(crate::commands::RESET_DISPLAY));
    assert!(app.tabs[0].screen.modes.alternate);
    assert_eq!(rows(&app.tabs[0].screen), alternate);
    assert_eq!(
        app.tabs[0].screen.visible_line(0).unwrap().text(0, 3),
        "ALT"
    );
    app.tabs[0].screen.feed(b"\x1b[?1049l");
    assert_eq!(app.tabs[0].screen.total_rows(), total);
    assert_eq!(rows(&app.tabs[0].screen), primary);
}

#[test]
fn completed_command_retention_is_deliberate_and_close_remains_decisive() {
    let mut app = window();
    assert!(!app.run_table_command(crate::commands::HOLD_OUTPUT));
    app.tabs[0].command_start = true;
    assert!(app.run_table_command(crate::commands::HOLD_OUTPUT));
    app.tabs[0].ended_title = Some("completed".into());
    app.poll_shells();
    assert!(app.tabs[0].completed());
    assert_eq!(app.tabs.len(), 1);
    app.request_close_tab(0);
    assert!(app.tabs.is_empty());
    assert!(app.exit);
}

#[test]
fn deliberate_file_input_keeps_exact_bytes_and_brackets_separate_from_text_paste() {
    for bracketed in [false, true] {
        let quoted = quote_local_paths(&[PathBuf::from("/tmp/line\nend\n")]).unwrap();
        let mut pending = InputQueue::default();
        assert!(pending.exact(quoted.clone(), bracketed));
        let mut delivered = Vec::new();
        pending.flush(|part| {
            delivered.extend_from_slice(part);
            Ok(part.len())
        });
        let expected = if bracketed {
            [b"\x1b[200~".as_slice(), &quoted, b"\x1b[201~"].concat()
        } else {
            quoted
        };
        assert_eq!(delivered, expected);
        assert_ne!(delivered.last(), Some(&b'\n'));
        assert_ne!(delivered.last(), Some(&b'\r'));
    }
}

#[test]
fn a_controlled_direct_command_releases_its_pty_and_retains_completed_output() {
    let mut app = App::for_test();
    let command =
        ["/bin/sh", "-c", "read -r finish; printf 'completed-output'"].map(OsString::from);
    assert!(app.open_initial_command(None, &command));
    assert!(app.run_table_command(crate::commands::HOLD_OUTPUT));
    app.tab().unwrap().start.as_ref().unwrap().wait();
    app.receive_starts();
    let pty = app.tab().unwrap().pty.as_ref().unwrap();
    assert_eq!(pty.write(b"finish\n").unwrap(), 7);
    pty.wait_for_exit();
    app.poll_shells();
    assert!(app.tab().unwrap().completed());
    assert!(app.tab().unwrap().pty.is_none());
    assert!(app
        .tab()
        .unwrap()
        .screen
        .line(1)
        .unwrap()
        .text(0, 30)
        .contains("completed-output"));
    let id = app.tab().unwrap().id;
    app.request_close_tab(app.active);
    assert!(!app.tabs.iter().any(|tab| tab.id == id));
}

#[test]
fn an_inspected_shell_job_uses_the_existing_deliberate_close_decision() {
    for keep in [false, true] {
        let mut app = App::for_test();
        let id = app.tabs[0].id;
        let task = crate::startup::Task::spawn(&app.close_pool, move |_| {
            Ok(vec![(id, Some("suspended job".into()))])
        })
        .unwrap();
        task.wait();
        app.close_check = Some(CloseCheck {
            intent: CloseIntent::Tab(id),
            tabs: vec![id],
            task,
        });
        app.receive_close_check();
        assert!(app
            .confirm
            .as_ref()
            .unwrap()
            .detail
            .contains("suspended job"));
        if keep {
            app.cancel_close();
            assert_eq!(app.tabs.len(), 1);
        } else {
            app.confirm_close();
            assert!(app.tabs.is_empty());
        }
    }
}

#[test]
fn ten_four_pixel_events_with_twenty_pixel_rows_reach_two_rows() {
    let mut app = window();
    app.metrics.height = 20;
    for _ in 0..10 {
        app.scroll_axis(0, -4.0, false);
    }
    assert_eq!(app.tabs[0].screen.view, 2);
}

#[test]
fn prelaunch_hold_is_deliberate_and_never_reparses_or_removes_command_arguments() {
    use seeddesk_app_window::shell::Launch;
    let command = "--seeddesk-command-argv=[\"/bin/printf\",\"--hold\",\"a b\"]";
    let (launch, held) = crate::launch::read(["--hold", command].map(OsString::from)).unwrap();
    let Launch::Window(startup) = launch else {
        panic!("window launch");
    };
    assert!(held);
    assert_eq!(
        startup.command.unwrap(),
        ["/bin/printf", "--hold", "a b"].map(OsString::from)
    );
    assert!(crate::launch::read([OsString::from("--hold")]).is_err());
    assert!(crate::launch::read(["--hold", "--seeddesk-build-id"].map(OsString::from)).is_err());
    assert!(matches!(
        crate::launch::read([OsString::from("--seeddesk-build-id")]),
        Ok((Launch::BuildIdentity, false))
    ));
}

#[test]
fn prelaunch_hold_retains_a_command_that_finishes_before_the_first_poll() {
    let mut app = App::for_test();
    let command = ["/bin/sh", "-c", "printf completed-before-poll"].map(OsString::from);
    assert!(app.open_initial_command_held(None, &command));
    app.tab().unwrap().start.as_ref().unwrap().wait();
    app.receive_starts();
    app.tab().unwrap().pty.as_ref().unwrap().wait_for_exit();
    app.poll_shells();
    assert!(app.tab().unwrap().completed());
    assert!(app.tab().unwrap().hold_completed);
    assert!(app.tab().unwrap().pty.is_none());
    assert!(app
        .tab()
        .unwrap()
        .screen
        .line(0)
        .unwrap()
        .text(0, 30)
        .contains("completed-before-poll"));
}

fn failed_start(app: &mut App) -> u64 {
    let command = [OsString::from("/nonexistent/seedterm-start-that-fails")];
    assert!(app.open_initial_command(None, &command));
    app.key(Key::Character, Modifiers::default(), Some("z"));
    app.key(Key::Character, Modifiers::default(), Some("q"));
    app.tab().unwrap().start.as_ref().unwrap().wait();
    settle(app);
    app.tab().unwrap().id
}

fn settle(app: &mut App) {
    for _ in 0..1000 {
        app.poll_shells();
        let tab = app.tab().unwrap();
        if !tab.has_output() && !tab.echo_pending() {
            return;
        }
    }
    panic!("the tab never finished showing what waits in it");
}

fn written(tab: &Tab) -> String {
    (0..tab.screen.rows)
        .filter_map(|row| tab.screen.line(row))
        .map(|line| line.text(0, tab.screen.columns))
        .collect::<Vec<_>>()
        .join("\n")
}

fn press_retry(app: &mut App) {
    let area = layout::compute(app).retry.expect("Retry beside the notice");
    // Retry arrived with the notice; let it settle as a person's look would.
    app.moved_controls.borrow_mut().reset();
    click_rect(app, area);
}

#[test]
fn a_failed_start_shows_why_and_what_was_typed_and_offers_retry_in_its_tab() {
    let mut app = window();
    let id = failed_start(&mut app);
    let tab = app.tab().unwrap();
    assert!(tab.can_retry());
    assert!(tab.has_input(), "what was typed waits for a shell");
    let shown = written(tab);
    assert!(shown.contains("This tab has no command."), "{shown}");
    assert!(shown.contains("Text typed here is kept"), "{shown}");
    assert!(shown.contains("zq"), "{shown}");
    assert_eq!(app.retry_offered(), Some(&RetryOffer::Start(id)));
    assert!(app.status.is_trouble());

    // Typing at the tab keeps both the notice and its Retry, and the text,
    // which is written into the tab after what was typed before.
    app.key(Key::Character, Modifiers::default(), Some("j"));
    assert_eq!(app.retry_offered(), Some(&RetryOffer::Start(id)));
    assert!(app.tab().unwrap().has_input());
    settle(&mut app);
    let shown = written(app.tab().unwrap());
    assert!(shown.contains("zqj"), "{shown}");

    press_retry(&mut app);
    let tab = app.tab().unwrap();
    assert_eq!(tab.id, id, "Retry starts in the same tab");
    assert!(tab.starting());
    assert!(tab.trouble.is_none());
    assert!(tab.has_input(), "the text still waits for the new start");
    assert!(app.status.is_empty());
    assert_eq!(app.retry_offered(), None);

    app.tab().unwrap().start.as_ref().unwrap().wait();
    app.poll_shells();
    assert_eq!(
        app.retry_offered(),
        Some(&RetryOffer::Start(id)),
        "a second failure offers again"
    );
}

#[test]
fn the_retry_offer_follows_the_tab_on_show() {
    let mut app = window();
    let id = failed_start(&mut app);
    app.select_tab(0);
    assert_eq!(app.retry_offered(), None);
    assert!(app.status.is_empty(), "the notice was about the other tab");
    assert!(layout::compute(&app).retry.is_none());
    let index = app.tabs.iter().position(|tab| tab.id == id).unwrap();
    app.select_tab(index);
    assert_eq!(app.retry_offered(), Some(&RetryOffer::Start(id)));
}

#[test]
fn closing_a_tab_whose_typed_text_never_reached_a_shell_asks_first() {
    let mut app = window();
    let id = failed_start(&mut app);
    app.request_close_tab(app.active);
    assert!(
        app.confirm.is_some(),
        "the close asks before discarding text"
    );
    app.cancel_close();
    assert!(app.tabs.iter().any(|tab| tab.id == id));
    app.request_close_tab(app.active);
    app.confirm_close();
    assert!(!app.tabs.iter().any(|tab| tab.id == id));

    // A failed tab nobody typed at closes at once, as before.
    let command = [OsString::from("/nonexistent/seedterm-start-that-fails")];
    assert!(app.open_initial_command(None, &command));
    app.tab().unwrap().start.as_ref().unwrap().wait();
    app.poll_shells();
    let quiet = app.tab().unwrap().id;
    app.request_close_tab(app.active);
    assert!(app.confirm.is_none());
    assert!(!app.tabs.iter().any(|tab| tab.id == quiet));
}

#[test]
fn closing_the_window_asks_when_a_starting_tab_holds_typed_text() {
    let mut app = window();
    failed_start(&mut app);
    app.request_close_window();
    assert!(app.confirm.is_some());
    assert!(!app.exit);
    app.confirm_close();
    assert!(app.exit);
}

#[test]
fn typed_text_is_echoed_with_its_control_characters_made_visible() {
    assert_eq!(echoed("ls\r"), "ls\r\n");
    assert_eq!(echoed("\x1b[A\x7f\x03"), "^[[A^?^C");
    assert_eq!(echoed("tab\there\u{85}"), "tab\there\u{fffd}");
}

#[test]
fn terminal_resets_never_refund_the_output_work_of_their_turn() {
    // Output that keeps arriving faster than a turn can take it: a long run
    // of full resets, then ordinary text.
    let mut app = App::for_test();
    let mut output = b"\x1bc".repeat(4096);
    output.extend_from_slice(b"suffix");
    let tab = &mut app.tabs[0];
    tab.hold_output_for_test(&output);
    let budget = 100;
    let (arrived, _) = tab.poll_within(budget);
    assert!(arrived);
    // A reset also spends the cells it replaces, so a turn of them takes
    // fewer bytes than its allowance, and never more.
    let taken = output.len() - (tab.output.len() - tab.output_offset);
    assert!(
        taken > 0 && taken <= budget,
        "one turn took {taken} bytes of a {budget}-byte allowance"
    );
    assert_eq!(
        &tab.output[tab.output_offset..],
        &output[taken..],
        "one turn keeps the rest in order"
    );
    while tab.has_output() {
        let before = tab.output.len() - tab.output_offset;
        tab.poll_within(budget);
        let after = tab.output.len() - tab.output_offset;
        assert!(
            before - after <= budget,
            "a later turn kept to its allowance"
        );
    }
    assert!(tab.screen.line(0).unwrap().text(0, 6).starts_with("suffix"));
}

#[test]
fn a_link_that_could_not_be_opened_offers_a_retry_that_asks_for_it_again() {
    let mut app = window();
    let address = "https://example.org/page".to_owned();
    app.report_link_failure(
        address.clone(),
        "Nothing on this machine is set to open it.",
    );
    assert_eq!(
        app.retry_offered(),
        Some(&RetryOffer::Link(address.clone()))
    );
    assert!(app.status.text().contains("Nothing on this machine"));
    assert!(
        !app.status.text().contains(&address),
        "the address is on screen"
    );
    app.take_effects();
    press_retry(&mut app);
    assert!(app.status.is_empty());
    assert!(app.take_effects().contains(&Effect::OpenLink(address)));
}

#[test]
fn a_link_failure_notice_goes_with_the_next_key_and_a_failed_start_returns() {
    let mut app = window();
    app.report_link_failure("https://example.org/".into(), "It would not start.");
    app.key(Key::Character, Modifiers::default(), Some("x"));
    assert_eq!(app.retry_offered(), None);
    assert!(layout::compute(&app).retry.is_none());

    // Over a tab whose start failed, the link's notice stands in for a while
    // and the tab's own comes back once it has gone.
    let id = failed_start(&mut app);
    app.report_link_failure("https://example.org/".into(), "It would not start.");
    assert!(matches!(app.retry_offered(), Some(RetryOffer::Link(_))));
    app.key(Key::Character, Modifiers::default(), Some("x"));
    assert_eq!(app.retry_offered(), Some(&RetryOffer::Start(id)));
}

#[test]
fn a_large_paste_at_a_failed_start_is_shown_a_turn_at_a_time_and_kept_whole() {
    let mut app = window();
    failed_start(&mut app);
    let asked = shown(&mut app);
    let paste = "a line of pasted text\n".repeat(200_000).into_bytes();
    app.pasted_bytes(asked, paste.clone());
    let mut turns = 0;
    while app.tab().unwrap().echo_pending() || app.tab().unwrap().has_output() {
        app.poll_shells();
        let tab = app.tab().unwrap();
        assert!(
            tab.output.len() <= 3 * MAX_WORK_PER_TURN,
            "a turn holds one part of the paste, never all of it"
        );
        turns += 1;
        assert!(turns < 10_000);
    }
    assert!(turns > 1, "the paste is shown over several turns");
    let tab = app.tab().unwrap();
    let mut kept = Vec::new();
    let mut from = Shown::default();
    while let Some((part, next)) = tab.pending.waiting_after(from, MAX_WORK_PER_TURN) {
        kept.extend_from_slice(part);
        from = next;
    }
    assert_eq!(
        &kept[2..],
        paste.as_slice(),
        "all of it still waits for a shell"
    );
    assert!(written(tab).contains("a line of pasted text"));
}

#[test]
fn waiting_text_is_shown_in_whole_characters() {
    let mut queue = InputQueue::default();
    assert!(queue.input("é東".as_bytes()));
    let (part, next) = queue.waiting_after(Shown::default(), 2).unwrap();
    assert_eq!(part, "é".as_bytes());
    let (part, next) = queue.waiting_after(next, 2).unwrap();
    // A character longer than the limit is still shown whole.
    assert_eq!(part, "東".as_bytes());
    assert!(queue.waiting_after(next, 8).is_none());
}

#[test]
fn closing_while_typed_text_waits_behind_the_startup_draft_asks_first() {
    let root = Directory::new("close-behind-startup-draft");
    let mut app = window();
    let pty = Pty::open_with_application_commands(
        80,
        24,
        Some(Path::new("/")),
        Path::new("/bin/sh"),
        &root.path,
        Some(b"prepared draft"),
    )
    .expect("a shell with a startup draft");
    let index = app.active;
    app.tabs[index].pty = Some(pty);
    // Nothing has been read from the shell, so its draft still waits for the
    // first prompt, and what is typed now waits behind it.
    assert!(!app.tabs[index].pty.as_ref().unwrap().accepts_input());
    app.key(Key::Character, Modifiers::default(), Some("x"));
    assert!(app.tabs[index].has_input());
    // The shell is known to be at rest, so only the waiting text can ask.
    app.tabs[index].inspected_program = Some(None);

    app.request_close_tab_now(index);
    assert!(app.confirm.is_some(), "closing the tab asks first");
    app.cancel_close();
    assert_eq!(app.tabs.len(), 1);

    app.tabs[index].inspected_program = Some(None);
    app.request_close_window_now();
    assert!(app.confirm.is_some(), "closing the window asks first");
    app.cancel_close();
    assert!(!app.exit);
}

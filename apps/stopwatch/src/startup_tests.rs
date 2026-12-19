use super::*;
use crate::clock::Clock;
use crate::fixture::{connected as view, deliver, finish_save, refresh};

#[test]
fn two_windows_share_commands_without_exclusive_editing_claims() {
    let mut clock = Clock::new(crate::model::Session::default(), 17);
    clock.views = 2;
    let (mut first, outgoing) = view("first-shared-view", &clock);
    let (mut second, other) = view("second-shared-view", &clock);
    second.show(app::Tab::Countdown);
    first.now = 100;
    first.act(app::Action::StartStop);
    deliver(&mut clock, 1, &mut first, &outgoing);
    refresh(&mut second, &clock);
    second.now = 800;
    second.act(app::Action::Lap);
    deliver(&mut clock, 2, &mut second, &other);
    refresh(&mut first, &clock);
    assert_eq!(first.session.stopwatch.laps, [700]);
    assert_eq!(second.session.stopwatch.laps, [700]);
    assert_eq!(first.tab, app::Tab::Stopwatch);
    assert_eq!(second.tab, app::Tab::Countdown);
    let save = clock.begin_save().unwrap();
    clock.saved(save.revision, Ok(()));
    assert!(!clock.dirty());
    assert_eq!(clock.snapshot().session.stopwatch.laps, [700]);
}
#[test]
fn a_failed_save_blocks_close_and_retry_waits_for_an_expiry_revision() {
    let mut clock = Clock::new(crate::model::Session::default(), 17);
    clock.views = 1;
    let (app, requests) = view("failed-save-close", &clock);
    let mut window = crate::fixture::window(app);
    window.app.run_countdown(1000);
    deliver(&mut clock, 1, &mut window.app, &requests);
    finish_save(&mut window.app, &mut clock, Err("not writable"));
    window.ask_to_close();
    assert!(window.app.close_question().is_some());
    window
        .app
        .answer_clock_close(seeddesk_app_documents::document::Unsaved::Cancel);
    assert!(!window.app.clock_exit());
    assert!(window.app.session.countdowns[0].countdown.is_running());
    assert!(window.app.status().text.contains("not writable"));
    window.ask_to_close();
    window
        .app
        .answer_clock_close(seeddesk_app_documents::document::Unsaved::Save);
    deliver(&mut clock, 1, &mut window.app, &requests);
    let retry = clock.begin_save().unwrap();
    clock.settle(1000);
    clock.saved(retry.revision, Ok(()));
    refresh(&mut window.app, &clock);
    assert!(
        !window.app.clock_exit(),
        "expiry is another unsaved revision"
    );
    finish_save(&mut window.app, &mut clock, Ok(()));
    assert!(window.app.clock_exit());
}
#[test]
fn a_dropped_connection_does_not_replay_an_uncertain_lap() {
    let mut clock = Clock::new(crate::model::Session::default(), 17);
    clock.views = 1;
    let (mut app, requests) = view("uncertain-lap", &clock);
    app.now = 10;
    app.act(app::Action::StartStop);
    deliver(&mut clock, 1, &mut app, &requests);
    app.now = 100;
    app.act(app::Action::Lap);
    let request = requests.borrow_mut().remove(0);
    clock.apply(1, request);
    app.clock_event(owner::Event::Unavailable("Connection lost".into()));
    assert!(app.status().text.contains("may have reached"));
    app.retry_clock();
    assert!(requests.borrow().is_empty());
    refresh(&mut app, &clock);
    assert_eq!(app.session.stopwatch.laps, [90]);
    assert!(requests.borrow().is_empty());
}

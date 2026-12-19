use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::network::{follow_bus, reach_of, Bus, Ended, Teller};
use super::{Cadence, Moment, Reach, Record, Schedule};
use crate::dbus::{self, Message, Value, MESSAGE_TYPE_METHOD_RETURN, MESSAGE_TYPE_SIGNAL};

const MINUTE: Duration = Duration::from_secs(60);

fn seconds(count: u64) -> Duration {
    Duration::from_secs(count)
}

#[test]
fn whole_seconds_since_the_epoch_are_a_clock_a_schedule_keeps() {
    assert_eq!(1_000_i64.after(seconds(30)), 1_030);
    assert_eq!(
        1_000_i64.after(Duration::from_millis(1)),
        1_001,
        "a delay is never rounded down to nothing"
    );
    assert_eq!(1_030_i64.since(1_000), seconds(30));
    assert_eq!(1_000_i64.since(1_030), Duration::ZERO);
    assert_eq!(i64::MAX.after(seconds(5)), i64::MAX);
    let start = Instant::now();
    assert_eq!(start.after(seconds(3)).since(start), seconds(3));
    assert_eq!(start.since(start.after(seconds(3))), Duration::ZERO);
}

#[test]
fn a_source_that_keeps_failing_is_asked_less_and_less_often() {
    let interval = seconds(5);
    let cadence = Cadence::every(interval).retrying(interval * 2, MINUTE.max(interval));
    let waits: Vec<Duration> = (1..=6)
        .map(|failures| cadence.retry_after(failures))
        .collect();
    assert_eq!(
        waits,
        vec![
            seconds(10),
            seconds(20),
            seconds(40),
            seconds(60),
            seconds(60),
            seconds(60)
        ]
    );
    assert_eq!(cadence.retry_after(0), Duration::ZERO);
    assert_eq!(
        cadence.retry_after(u32::MAX),
        MINUTE,
        "however many came before"
    );

    let mut schedule: Schedule<&str, i64> = Schedule::new();
    schedule.add("page", cadence);
    let mut asked = Vec::new();
    for now in 0..240 {
        for key in schedule.due(now) {
            asked.push(now);
            schedule.failed(&key, now);
        }
    }
    assert_eq!(asked, vec![0, 10, 30, 70, 130, 190]);

    schedule.succeeded(&"page", 240);
    assert_eq!(schedule.next_for(&"page", 240), Some(245));
    assert_eq!(
        schedule.record(&"page").map(|record| record.failures),
        Some(0)
    );
}

#[test]
fn by_default_a_failure_is_asked_again_sooner_and_never_later_than_an_answer() {
    let cadence = Cadence::every(MINUTE * 30);
    assert_eq!(cadence.first_retry, MINUTE);
    assert_eq!(cadence.longest_retry, MINUTE * 30);
    let waits: Vec<u64> = (1..=7)
        .map(|failures| cadence.retry_after(failures).as_secs() / 60)
        .collect();
    assert_eq!(waits, vec![1, 2, 4, 8, 16, 30, 30]);
    let quick = Cadence::every(seconds(5));
    assert_eq!(quick.first_retry, seconds(5));
    assert_eq!(quick.retry_after(3), seconds(5));
    let odd = Cadence::every(MINUTE).retrying(MINUTE * 2, MINUTE);
    assert_eq!(odd.longest_retry, MINUTE * 2);
}

#[test]
fn a_record_says_when_its_source_is_due() {
    let cadence = Cadence::every(seconds(600)).retrying(seconds(60), seconds(600));
    let mut record: Record<i64> = Record::default();
    assert_eq!(cadence.due(&record), None, "never asked is due at once");
    assert!(cadence.is_due(&record, 0));
    record.asking(100);
    assert_eq!(
        cadence.due(&record),
        Some(700),
        "an answer that never comes does not stop the source for good"
    );
    record.answered(130);
    assert_eq!(cadence.due(&record), Some(730));
    assert!(!cadence.is_due(&record, 729));
    assert!(cadence.is_due(&record, 730));
    record.asking(730);
    record.failed(735);
    assert_eq!(
        cadence.due(&record),
        Some(795),
        "a minute after the failure"
    );
    record.asking(795);
    record.failed(800);
    assert_eq!(
        cadence.due(&record),
        Some(920),
        "two minutes after the next"
    );
    assert_eq!(record.succeeded, Some(130), "the last answer is kept");
    record.forgive();
    assert_eq!(record.failures, 0);
    assert_eq!(
        cadence.due(&record),
        Some(730),
        "forgiven, it is due again from its last answer"
    );
}

#[test]
fn several_sources_come_due_each_at_its_own_rate() {
    let mut schedule: Schedule<&str, i64> = Schedule::new();
    schedule.add("first", Cadence::every(MINUTE * 30));
    schedule.add("second", Cadence::every(MINUTE * 10));
    let opened = 1_000;
    assert_eq!(schedule.due(opened), vec!["first", "second"]);
    assert_eq!(schedule.due(opened), Vec::<&str>::new(), "asked already");
    assert!(schedule.asking(&"first"));
    schedule.succeeded(&"first", opened + 2);
    schedule.succeeded(&"second", opened + 1);
    assert!(!schedule.asking(&"first"));
    assert_eq!(schedule.wait(opened + 1), Some(seconds(600)));
    assert_eq!(schedule.next(opened + 1), Some(opened + 601));
    assert!(schedule.due(opened + 600).is_empty());
    assert_eq!(schedule.due(opened + 601), vec!["second"]);
    schedule.succeeded(&"second", opened + 601);
    assert_eq!(schedule.due(opened + 1_802), vec!["first", "second"]);
    assert_eq!(
        schedule.keys().copied().collect::<Vec<_>>(),
        vec!["first", "second"]
    );
}

#[test]
fn asking_now_forgets_a_sources_failures_but_never_asks_it_twice_at_once() {
    let mut schedule: Schedule<u8, i64> = Schedule::new();
    schedule.add(1, Cadence::every(MINUTE * 15));
    schedule.add(2, Cadence::every(MINUTE * 15));
    assert_eq!(schedule.due(0), vec![1, 2]);
    schedule.failed(&1, 5);
    assert_eq!(schedule.retrying_at(&1), Some(65));
    assert_eq!(schedule.retrying_at(&2), None, "not failing");
    schedule.all_now();
    assert_eq!(
        schedule.due(6),
        vec![1],
        "the failed one at once; the one still being asked is left to answer"
    );
    schedule.succeeded(&2, 7);
    schedule.now(&2);
    assert_eq!(schedule.due(8), vec![2]);
    schedule.remove(&1);
    schedule.succeeded(&1, 9);
    assert_eq!(
        schedule.record(&1),
        None,
        "an answer for a source let go of is ignored"
    );
}

#[test]
fn a_source_the_app_asked_itself_is_due_from_then_and_its_failures_are_forgotten() {
    let mut schedule: Schedule<&str, i64> = Schedule::new();
    schedule.add("fixture-source", Cadence::every(seconds(600)));
    assert_eq!(schedule.due(0), vec!["fixture-source"]);
    schedule.failed(&"fixture-source", 10);
    schedule.failed(&"fixture-source", 10);
    schedule.asked(&"fixture-source", 30);
    assert!(schedule.asking(&"fixture-source"));
    assert_eq!(
        schedule
            .record(&"fixture-source")
            .map(|record| record.failures),
        Some(0)
    );
    assert_eq!(schedule.next_for(&"fixture-source", 30), Some(630));
    schedule.asked(&"fixture-source", 40);
    schedule.failed(&"fixture-source", 45);
    assert_eq!(
        schedule.next_for(&"fixture-source", 45),
        Some(105),
        "one failure since: a minute's wait, not the longer one before"
    );
}

#[test]
fn nothing_is_asked_offline_and_everything_the_moment_the_network_is_back() {
    let mut schedule: Schedule<&str, i64> = Schedule::new();
    schedule.add("news", Cadence::every(MINUTE * 15));
    schedule.add("blog", Cadence::every(MINUTE * 15));
    assert_eq!(schedule.reach(), Reach::Unknown);
    assert_eq!(
        schedule.due(0),
        vec!["news", "blog"],
        "unknown is asked as usual"
    );
    schedule.failed(&"news", 20);
    schedule.succeeded(&"blog", 20);
    assert!(!schedule.set_reach(Reach::Offline));
    assert!(schedule.due(5_000).is_empty(), "nothing while offline");
    assert_eq!(schedule.wait(5_000), None, "and nothing to wait for");
    assert!(
        !schedule.set_reach(Reach::Offline),
        "said again, nothing new"
    );
    assert!(schedule.set_reach(Reach::Online), "the network came back");
    assert_eq!(schedule.due(5_001), vec!["news", "blog"]);
    assert_eq!(
        schedule.record(&"news").map(|record| record.failures),
        Some(0),
        "its failures were the network's"
    );
    assert!(!schedule.set_reach(Reach::Online));
    // Coming back while something was being asked asks it again: its answer
    // went with the network.
    schedule.set_reach(Reach::Offline);
    assert!(schedule.set_reach(Reach::Unknown));
    assert_eq!(schedule.due(5_002), vec!["news", "blog"]);
}

#[test]
fn a_source_added_with_its_remembered_record_is_not_asked_before_its_time() {
    let mut schedule: Schedule<&str, i64> = Schedule::new();
    let record = Record {
        succeeded: Some(1_000),
        asked: Some(1_000),
        failures: 0,
    };
    schedule.add_with("scores", Cadence::every(seconds(3_600)), record);
    assert!(schedule.due(1_500).is_empty());
    assert_eq!(schedule.next_for(&"scores", 1_500), Some(4_600));
    assert_eq!(schedule.next_for(&"elsewhere", 1_500), None);
    schedule.set_cadence(&"scores", Cadence::every(seconds(100)));
    assert_eq!(schedule.due(1_500), vec!["scores"]);
    schedule.clear();
    assert_eq!(schedule.next(1_500), None, "nothing kept, nothing due");
}

#[test]
fn network_managers_states_are_read_as_reach() {
    for (state, reach) in [
        (0, Reach::Unknown),
        (10, Reach::Offline),
        (20, Reach::Offline),
        (30, Reach::Offline),
        (40, Reach::Offline),
        (50, Reach::Offline),
        (60, Reach::Online),
        (70, Reach::Online),
        (80, Reach::Unknown),
    ] {
        assert_eq!(reach_of(state), reach, "state {state}");
    }
}

#[derive(Default)]
struct Scripted {
    answers: VecDeque<dbus::Result<Message>>,
    arriving: VecDeque<dbus::Result<Option<Message>>>,
    asked: Vec<Message>,
}

impl Bus for Scripted {
    fn call(&mut self, request: Message) -> dbus::Result<Message> {
        self.asked.push(request);
        self.answers
            .pop_front()
            .unwrap_or_else(|| Err(dbus::Error::Transport("no answer left".into())))
    }

    fn next(&mut self, _patience: Duration) -> dbus::Result<Option<Message>> {
        self.arriving
            .pop_front()
            .unwrap_or_else(|| Err(dbus::Error::Transport("the bus went away".into())))
    }
}

fn returned(body: Vec<Value>) -> dbus::Result<Message> {
    let mut message = Message::call("", "/", "", "", body);
    message.kind = MESSAGE_TYPE_METHOD_RETURN;
    Ok(message)
}

fn signal(interface: &str, member: &str, body: Vec<Value>) -> dbus::Result<Option<Message>> {
    let mut message = Message::call("", "/", interface, member, body);
    message.kind = MESSAGE_TYPE_SIGNAL;
    Ok(Some(message))
}

fn state_is(state: u32) -> dbus::Result<Message> {
    returned(vec![Value::Variant(Box::new(Value::U32(state)))])
}

fn connected(state: dbus::Result<Message>) -> Scripted {
    Scripted {
        answers: VecDeque::from([returned(Vec::new()), returned(Vec::new()), state]),
        ..Scripted::default()
    }
}

fn owner_changed(new_owner: &str) -> dbus::Result<Option<Message>> {
    signal(
        "org.freedesktop.DBus",
        "NameOwnerChanged",
        vec![
            Value::Str("org.freedesktop.NetworkManager".into()),
            Value::Str(":1.4".into()),
            Value::Str(new_owner.into()),
        ],
    )
}

#[test]
fn the_reach_is_said_as_it_stands_and_again_at_every_change() {
    let mut bus = connected(state_is(20));
    bus.arriving = VecDeque::from([
        signal(
            "org.freedesktop.NetworkManager",
            "StateChanged",
            vec![Value::U32(40)],
        ),
        Ok(None),
        signal(
            "org.freedesktop.NetworkManager",
            "StateChanged",
            vec![Value::U32(70)],
        ),
        signal("org.example.Other", "StateChanged", vec![Value::U32(20)]),
    ]);
    let mut said = Vec::new();
    let mut teller = Teller::new(|reach| {
        said.push(reach);
        true
    });
    assert_eq!(follow_bus(&mut bus, &mut teller), Ended::Lost);
    assert_eq!(
        said,
        vec![
            Reach::Offline,
            // A quiet wait says the last reach again, to learn whether anybody
            // still listens; connecting is still offline and said no more.
            Reach::Offline,
            Reach::Online,
        ]
    );
    let rules: Vec<String> = bus.asked[..2]
        .iter()
        .filter_map(|asked| {
            asked
                .body
                .first()
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert!(rules[0].contains("member='StateChanged'"), "{rules:?}");
    assert!(
        rules[1].contains("arg0='org.freedesktop.NetworkManager'"),
        "{rules:?}"
    );
    assert_eq!(bus.asked[2].member.as_deref(), Some("Get"));
}

#[test]
fn a_manager_that_stops_is_unknown_and_one_that_starts_is_asked_again() {
    let mut bus = connected(state_is(70));
    bus.arriving = VecDeque::from([owner_changed(""), owner_changed(":1.9")]);
    bus.answers.push_back(state_is(50));
    let mut said = Vec::new();
    let mut teller = Teller::new(|reach| {
        said.push(reach);
        true
    });
    assert_eq!(follow_bus(&mut bus, &mut teller), Ended::Lost);
    assert_eq!(said, vec![Reach::Online, Reach::Unknown, Reach::Offline]);
}

#[test]
fn a_machine_without_the_manager_is_unknown_and_a_follower_nobody_hears_stops() {
    let mut bus = connected(Err(dbus::Error::Remote {
        name: "org.freedesktop.DBus.Error.ServiceUnknown".into(),
        text: "The name is not activatable".into(),
    }));
    let mut said = Vec::new();
    let mut teller = Teller::new(|reach| {
        said.push(reach);
        false
    });
    assert_eq!(follow_bus(&mut bus, &mut teller), Ended::Unwanted);
    assert_eq!(said, vec![Reach::Unknown]);

    let mut refusing = Scripted::default();
    let mut teller = Teller::new(|_| true);
    assert_eq!(follow_bus(&mut refusing, &mut teller), Ended::Lost);
}

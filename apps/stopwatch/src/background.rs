//! Background clock owner and alarm/notification sink.
//! Windows send semantic commands to `owner`, which keeps running after the last view closes to
//! settle expiries and persist state.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use seeddesk_app_services::localtime::TimeZone;
use seeddesk_app_window::notifications;

use crate::model::{Countdown, Moment, Session, Timer};
use crate::sound::{Alarm, Notice};
use crate::store::Store;

#[must_use]
pub fn run() -> i32 {
    match crate::owner::run() {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!("stopwatch: {reason}");
            1
        }
    }
}

pub(crate) struct Watch {
    pub(crate) notifications: Option<notifications::Client>,
    zone: TimeZone,
    alarm: Alarm,
    last_finished: Option<Timer>,
    last_complaint: Option<String>,
    /// The line about the ring's sound the finished notification carries.
    last_sound: Option<Notice>,
    reported_complaints: std::collections::BTreeSet<String>,
    /// A finished countdown's notification the desktop never took, by its
    /// slot, with why. Said until that countdown is no longer ringing.
    undelivered: Option<(String, String)>,
    /// Maps each posted finished notification slot to the exact `(timer_id, at)`
    /// occurrence so stale notification buttons never touch a later run.
    notification_targets: std::collections::BTreeMap<String, (u64, Moment)>,
    #[cfg(test)]
    test_complaints: std::collections::VecDeque<String>,
    #[cfg(test)]
    test_notes: Vec<(String, notifications::Notification)>,
    #[cfg(test)]
    test_refuse_notifications: bool,
    #[cfg(test)]
    test_logs: Vec<String>,
    /// Whether this half may make a noise. A test drives every decision in
    /// here and hears none of them; nothing else ever sets this false.
    audible: bool,
}

impl Watch {
    pub(crate) fn new(store: Store, home: PathBuf, zone: TimeZone) -> Self {
        let _ = (store, home);
        Self {
            notifications: None,
            zone,
            alarm: Alarm::new(),
            last_finished: None,
            last_complaint: None,
            last_sound: None,
            reported_complaints: Default::default(),
            undelivered: None,
            notification_targets: Default::default(),
            #[cfg(test)]
            test_complaints: Default::default(),
            #[cfg(test)]
            test_notes: Vec::new(),
            #[cfg(test)]
            test_refuse_notifications: false,
            #[cfg(test)]
            test_logs: Vec::new(),
            audible: true,
        }
    }

    /// Start reading the session's sound settings on their own worker, once
    /// for the owner's whole life, so a ring never reads them itself.
    pub(crate) fn start_sound(&mut self) {
        self.alarm.start_source();
    }
    /// What the owner waits on to hear the sound settings were read.
    pub(crate) fn sound_fd(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.alarm.source_fd()
    }
    /// Whether a ring is actually playing and needs looking at every second.
    /// A ring still waiting for its sound wakes the owner through
    /// [`Watch::sound_fd`] instead.
    pub(crate) fn needs_playback_poll(&self) -> bool {
        self.alarm.needs_playback_poll()
    }
    #[cfg(test)]
    pub(crate) fn sounding_for_test(&mut self, alarm: Alarm) {
        self.alarm = alarm;
        self.audible = true;
    }
    #[cfg(test)]
    pub(crate) fn alarm_for_test(&mut self) -> &mut Alarm {
        &mut self.alarm
    }
    #[cfg(test)]
    pub(crate) fn quiet_for_test(&mut self) {
        self.audible = false;
    }
    #[cfg(test)]
    pub(crate) fn take_notes_for_test(&mut self) -> Vec<(String, notifications::Notification)> {
        std::mem::take(&mut self.test_notes)
    }
    #[cfg(test)]
    pub(crate) fn ringing_for_test(&mut self) -> bool {
        self.alarm.is_ringing()
    }
    #[cfg(test)]
    pub(crate) fn ring_for_test(&mut self) {
        self.alarm.ring_silently();
    }

    #[cfg(test)]
    pub(crate) fn owner_finished(&mut self, session: &Session, timers: &[u64], finished: &[u64]) {
        self.finished(
            finished.iter().filter_map(|id| {
                timers
                    .iter()
                    .position(|timer| timer == id)
                    .map(|index| (*id, &session.countdowns[index]))
            }),
            !session.muted,
        );
    }
    pub(crate) fn owner_completions(&mut self, finished: &[crate::clock::Finished], ringing: bool) {
        self.finished(
            finished
                .iter()
                .map(|finished| (finished.timer, &finished.completed)),
            ringing,
        );
    }
    pub(crate) fn take_notification_target(&mut self, slot: &str) -> Option<(u64, Moment)> {
        self.notification_targets.remove(slot)
    }
    pub(crate) fn forget_notification(&mut self, slot: &str) {
        self.notification_targets.remove(slot);
    }
    fn finished<'a>(&mut self, timers: impl IntoIterator<Item = (u64, &'a Timer)>, ringing: bool) {
        let mut any_finished = false;
        for (id, timer) in timers {
            any_finished = true;
            let (slot, note) = crate::desktop::finished(timer, &self.zone);
            if let Countdown::Ringing(ran_out) = timer.countdown {
                self.notification_targets
                    .insert(slot.clone(), (id, ran_out.at));
            }
            self.show_note((slot, note));
            self.last_finished = Some(timer.clone());
        }
        if any_finished && ringing {
            self.reported_complaints.clear();
            self.last_complaint = None;
            self.last_sound = None;
            if self.audible {
                self.alarm.ring();
            }
            #[cfg(test)]
            if !self.audible {
                self.alarm.ring_silently();
            }
            self.drain_complaint();
            self.drain_notice();
        }
    }
    pub(crate) fn language_changed(&mut self) {
        if let Some(timer) = self.last_finished.clone() {
            let note = match (&self.last_complaint, self.last_sound) {
                (Some(reason), _) => crate::desktop::failed_alarm(&timer, &self.zone, reason),
                (None, Some(notice)) => self.sound_note(&timer, notice),
                (None, None) => crate::desktop::finished(&timer, &self.zone),
            };
            self.show_note(note);
        }
    }
    pub(crate) fn undelivered_note(&mut self, slot: String, reason: String) {
        eprintln!("stopwatch: a notification could not be shown: {reason}");
        self.undelivered = Some((slot, reason));
    }
    pub(crate) fn undelivered(&self) -> Option<&str> {
        self.undelivered.as_ref().map(|(_, reason)| reason.as_str())
    }
    pub(crate) fn owner_follow(&mut self, session: &Session, ringing: bool) -> bool {
        // An announcement that failed matters only while its countdown is
        // still waiting for somebody to deal with it.
        if let Some((slot, _)) = &self.undelivered {
            let waiting = session.countdowns.iter().any(|timer| {
                matches!(timer.countdown, Countdown::Ringing(ran_out)
                    if *slot == crate::desktop::slot(timer, ran_out.at))
            });
            if !waiting {
                self.undelivered = None;
            }
        }
        // Taken on every pass, ringing or not, so a publication that arrives
        // with nothing to ring for does not keep waking the owner.
        self.alarm.observe();
        if ringing && self.last_finished.is_none() {
            self.last_finished = session
                .countdowns
                .iter()
                .filter(|timer| timer.countdown.is_ringing())
                .max_by_key(|timer| match timer.countdown {
                    Countdown::Ringing(ran_out) => ran_out.at,
                    _ => 0,
                })
                .cloned();
        }
        if !ringing {
            self.silence();
        } else {
            self.keep_ringing();
        }
        self.alarm.is_ringing()
    }

    fn keep_ringing(&mut self) {
        // A half that may not make a noise has no round to start either; the
        // ring it is on stays exactly where it is, which is what a test reads.
        if self.audible {
            self.alarm.keep_ringing();
        }
        self.drain_complaint();
        self.drain_notice();
    }

    fn silence(&mut self) {
        self.alarm.silence();
        self.last_finished = None;
        self.last_sound = None;
        self.drain_complaint();
    }

    fn show_note(&mut self, (slot, note): (String, notifications::Notification)) {
        #[cfg(test)]
        {
            self.test_notes.push((slot.clone(), note.clone()));
            if self.test_refuse_notifications {
                self.test_logs
                    .push("stopwatch: notification unavailable".into());
                return;
            }
        }
        if let Some(client) = &self.notifications {
            if let Err(reason) = client.show(slot, note) {
                eprintln!("stopwatch: {reason}");
            }
        }
    }

    /// One distinct consecutive failure per ring, reusing the finished slot.
    fn failure_note(&mut self, reason: String) -> Option<(String, notifications::Notification)> {
        if !self.reported_complaints.insert(reason.clone()) {
            return None;
        }
        self.last_complaint = Some(reason.clone());
        let message = format!("stopwatch: alarm could not sound: {reason}");
        eprintln!("{message}");
        #[cfg(test)]
        self.test_logs.push(message);
        self.last_finished
            .as_ref()
            .map(|timer| crate::desktop::failed_alarm(timer, &self.zone, &reason))
    }

    fn drain_complaint(&mut self) {
        let reason = self.alarm.take_complaint();
        #[cfg(test)]
        let reason = self.test_complaints.pop_front().or(reason);
        if let Some(reason) = reason {
            if let Some(note) = self.failure_note(reason) {
                self.show_note(note);
            }
        }
    }

    fn drain_notice(&mut self) {
        match self.alarm.take_notice() {
            Some(Notice::Settled) => {
                self.last_sound = None;
                self.last_complaint = None;
                if let Some(timer) = self.last_finished.clone() {
                    self.show_note(crate::desktop::finished(&timer, &self.zone));
                }
            }
            Some(notice) => self.sound_line(notice),
            None => {}
        }
    }

    fn sound_line(&mut self, notice: Notice) {
        // A newer state of the sound supersedes a failure said before it, so
        // the same failure is said again if it comes back.
        self.last_complaint = None;
        self.reported_complaints.clear();
        self.last_sound = Some(notice);
        if let Some(timer) = self.last_finished.clone() {
            let note = self.sound_note(&timer, notice);
            self.show_note(note);
        }
    }

    fn sound_note(&self, timer: &Timer, notice: Notice) -> (String, notifications::Notification) {
        let (slot, mut note) = crate::desktop::finished(timer, &self.zone);
        let line = match notice {
            Notice::Waiting => crate::locale::text(
                "The alarm sounds as soon as the sound settings have been read.",
            )
            .to_owned(),
            Notice::Checking { read_at } => crate::locale::message(
                "The sound settings are being checked again; the ones read at {time} are used meanwhile.",
                &[("time", &crate::format::time_of_day(read_at, &self.zone))],
            ),
            Notice::Stale { read_at } => crate::locale::message(
                "The sound settings could not be checked just now, so the ones read at {time} are used.",
                &[("time", &crate::format::time_of_day(read_at, &self.zone))],
            ),
            Notice::Settled => return (slot, note),
        };
        note.body.push('\n');
        note.body.push_str(&line);
        (slot, note)
    }
}

/// Current wall-clock time in milliseconds since the Unix epoch.
/// Pre-epoch clocks clamp to 0 via `moment`, intentionally treating pre-1970 countdowns as expired.
#[must_use]
pub fn now() -> Moment {
    moment(SystemTime::now())
}

/// The moment a time of day is: the window's own clock reads its time of
/// day from the shell ([`seeddesk_app_window::shell::Desk::wall`]).
pub fn moment(at: SystemTime) -> Moment {
    at.duration_since(UNIX_EPOCH).map_or(0, |since| {
        Moment::try_from(since.as_millis()).unwrap_or(Moment::MAX)
    })
}

/// The home directory the desktop reads this app's warning list below.
pub(crate) fn session_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::{now, Watch};
    use crate::format::MINUTE;
    use crate::model::{Countdown, Session};
    use crate::store::{scratch, Store};
    use seeddesk_app_services::localtime::TimeZone;

    /// A half that decides everything a real one decides and makes no noise
    /// doing it, so a gate running this suite is a gate that stays quiet.
    fn watch(name: &str) -> (Watch, Store) {
        let root = scratch(name);
        let store = Store::open(root.join("state")).expect("a store");
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("a home");
        let mut watch = Watch::new(store.clone(), home, TimeZone::utc());
        watch.audible = false;
        (watch, store)
    }

    fn one_minute(name: &str) -> Session {
        let mut session = Session::default();
        session.countdowns[0].name = name.to_owned();
        session.countdowns[0].countdown = Countdown::started(MINUTE, 0);
        session
    }

    #[test]
    fn a_ring_waiting_for_its_sound_says_so_then_settles_on_the_plain_note() {
        use crate::sound::test_support::{settled, sounds, ControlledAlarm};
        let (mut watch, _) = watch("owner-sound-waiting");
        let controlled = ControlledAlarm::blocked();
        watch.sounding_for_test(controlled.alarm);
        let mut session = one_minute("Tea");
        session.settle(MINUTE);
        let ordinary = crate::desktop::finished(&session.countdowns[0], &watch.zone);
        watch.owner_finished(&session, &[42], &[42]);
        let notes = watch.take_notes_for_test();
        assert_eq!(notes.len(), 2, "finished at once, then the sound line");
        assert_eq!(notes[1].0, ordinary.0);
        assert!(notes[1].1.body.starts_with(&ordinary.1.body));
        assert!(notes[1]
            .1
            .body
            .ends_with("The alarm sounds as soon as the sound settings have been read."));
        assert!(
            watch.owner_follow(&session, true),
            "the ring is still wanted"
        );
        assert!(
            !watch.needs_playback_poll(),
            "and needs no beat while it waits"
        );
        assert!(watch.take_notes_for_test().is_empty());

        controlled.answer.send(Ok(sounds(true))).unwrap();
        settled(watch.alarm_for_test(), |state| state.last_valid.is_some());
        assert!(watch.owner_follow(&session, true));
        assert!(watch.needs_playback_poll());
        let notes = watch.take_notes_for_test();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].1.body, ordinary.1.body, "the waiting line is gone");
        assert!(!watch.owner_follow(&session, false));
        assert!(!watch.needs_playback_poll());
    }

    #[test]
    fn owner_start_and_follow_report_distinct_alarm_failures_without_repeating_or_losing_completion(
    ) {
        for refused in [false, true] {
            let (mut watch, _) = watch(if refused {
                "owner-alarm-refused"
            } else {
                "owner-alarm-notes"
            });
            watch.test_refuse_notifications = refused;
            let mut session = one_minute("Tea");
            session.settle(MINUTE);
            let before = session.clone();
            let ordinary = crate::desktop::finished(&session.countdowns[0], &watch.zone);
            watch.test_complaints.push_back("sound unavailable.".into());
            watch.owner_finished(&session, &[42], &[42]);
            assert_eq!(watch.test_notes.len(), 2);
            let note = &watch.test_notes[1];
            assert_eq!(note.0, ordinary.0);
            assert_eq!(note.1.summary, ordinary.1.summary);
            assert_eq!(note.1.icon, ordinary.1.icon);
            assert_eq!(note.1.actions, ordinary.1.actions);
            assert_eq!(note.1.urgency, ordinary.1.urgency);
            assert_eq!(note.1.timeout_ms, ordinary.1.timeout_ms);
            assert!(note
                .1
                .body
                .ends_with("The alarm could not sound.\nsound unavailable."));
            watch.test_complaints.push_back("sound unavailable.".into());
            assert!(watch.owner_follow(&session, true));
            assert_eq!(watch.test_notes.len(), 2);
            watch.test_complaints.push_back("stream stopped".into());
            assert!(watch.owner_follow(&session, true));
            assert_eq!(watch.test_notes.len(), 3);
            watch.test_complaints.push_back("sound unavailable.".into());
            watch.owner_follow(&session, true);
            assert_eq!(
                watch.test_notes.len(),
                3,
                "a prior reason stays reported for this ring"
            );
            watch.owner_follow(&session, true);
            assert_eq!(watch.test_notes.len(), 3, "an empty pass emits nothing");
            assert_eq!(
                watch
                    .test_logs
                    .iter()
                    .filter(|line| line.starts_with("stopwatch: alarm could not sound: "))
                    .count(),
                2
            );
            assert_eq!(
                session, before,
                "completion and missed records remain unchanged"
            );
            assert!(!watch.owner_follow(&session, false));
            watch.owner_finished(&session, &[42], &[42]);
            watch.test_complaints.push_back("sound unavailable.".into());
            watch.owner_follow(&session, true);
            assert_eq!(
                watch.test_notes.len(),
                5,
                "a new ring can report the same failure again"
            );
        }
    }
    #[test]
    fn owner_mute_silence_and_restart_keep_the_finished_notification_contract() {
        let (mut watch, _) = watch("owner-mute-restart");
        let mut session = one_minute("Tea");
        session.settle(MINUTE);
        session.muted = true;
        watch.owner_finished(&session, &[1], &[1]);
        assert_eq!(watch.test_notes.len(), 1);
        assert!(!watch.owner_follow(&session, false));
        assert!(watch.test_logs.is_empty());
        assert_eq!(watch.test_notes.len(), 1);
        session.muted = false;
        watch.test_complaints.push_back("playback stopped".into());
        watch.owner_follow(&session, true);
        assert_eq!(
            watch.test_notes.len(),
            2,
            "a restarted owner reconstructs the ringing timer slot"
        );
        assert_eq!(watch.test_notes[0].0, watch.test_notes[1].0);
        watch.owner_follow(&session, false);
        assert_eq!(watch.test_notes.len(), 2);
    }

    #[test]
    fn the_owner_settles_and_persists_each_named_expiry_once_even_when_muted_or_without_views() {
        for muted in [false, true] {
            for views in [0, 2] {
                let (mut watch, store) = watch("owner-named-expiries");
                let mut session = one_minute("Pasta");
                session.muted = muted;
                session.add().unwrap();
                session.countdowns[1].name = "Tea".into();
                session.countdowns[1].countdown = Countdown::started(3 * MINUTE, 0);
                session.stopwatch.start(10_000);
                let mut clock = crate::clock::Clock::new(session, 3);
                clock.views = views;
                for (now, count) in [
                    (MINUTE - 1, 0),
                    (MINUTE + 1, 1),
                    (MINUTE + 2, 0),
                    (3 * MINUTE + 1, 1),
                ] {
                    let finished = clock.settle(now);
                    assert_eq!(finished.len(), count);
                    watch.owner_finished(&clock.session, &clock.timers, &finished);
                    watch.owner_follow(&clock.session, clock.ringing);
                    if let Some(save) = clock.begin_save() {
                        store.save(&save.session).unwrap();
                        clock.saved(save.revision, Ok(()));
                    }
                }
                let saved = store.load().unwrap();
                assert_eq!(
                    saved
                        .countdowns
                        .iter()
                        .map(|timer| timer.name.as_str())
                        .collect::<Vec<_>>(),
                    vec!["Pasta", "Tea"]
                );
                assert!(saved
                    .countdowns
                    .iter()
                    .all(|timer| timer.countdown.is_ringing()));
                assert_eq!(saved.stopwatch, clock.session.stopwatch);
                assert_eq!(saved.missed.len(), if views == 0 { 2 } else { 0 });
                if views == 0 {
                    assert_eq!(
                        saved
                            .missed
                            .iter()
                            .map(|missed| (missed.name.as_str(), missed.at))
                            .collect::<Vec<_>>(),
                        vec![("Pasta", MINUTE), ("Tea", 3 * MINUTE)]
                    );
                }
                assert_eq!(watch.test_notes.len(), 2);
                assert_eq!(watch.owner_follow(&clock.session, clock.ringing), !muted);
                crate::fixture::clock_apply(
                    &mut clock,
                    1,
                    1,
                    3 * MINUTE + 2,
                    crate::clock::Operation::SetChime(false),
                );
                assert!(!watch.owner_follow(&clock.session, clock.ringing));
            }
        }
    }

    #[test]
    fn the_moment_this_machine_is_at_is_a_real_one() {
        let moment = now();
        // Any moment after this file was written, and before the middle of the
        // next century. This is a clock reading rather than an arithmetic
        // result, so the check is only that it is one at all.
        assert!(moment > 1_750_000_000_000, "{moment}");
        assert!(moment < 4_000_000_000_000, "{moment}");
    }
}

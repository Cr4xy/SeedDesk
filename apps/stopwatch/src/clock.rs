//! The one clock owner. Commands name identities and meanings, never view snapshots.
use crate::format::Millis;
use crate::model::{Countdown, Missed, Moment, RanOut, Session, Timer};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub const LAP_NO_MEMORY: &str =
    "This lap could not be recorded: there is not enough memory. The earlier laps are kept.";
pub(crate) fn lap_outcome(
    outcome: Result<Option<usize>, std::collections::TryReserveError>,
) -> Result<Option<usize>, String> {
    outcome.map_err(|_| LAP_NO_MEMORY.to_owned())
}

pub const PROTOCOL: u32 = 1;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Operation {
    Start,
    Stop,
    Lap,
    Reset,
    StartCountdown {
        timer: u64,
        total: Millis,
    },
    SetCountdown {
        timer: u64,
        total: Millis,
    },
    RememberCountdown {
        timer: u64,
        total: Millis,
    },
    WithNames {
        names: Vec<(u64, String)>,
        then: Box<Operation>,
    },
    Hold(u64),
    Resume(u64),
    Restart(u64),
    Extend {
        timer: u64,
        extra: Millis,
    },
    ExtendOccurrence {
        timer: u64,
        at: Moment,
        extra: Millis,
    },
    RestartOccurrence {
        timer: u64,
        at: Moment,
    },
    Clear(u64),
    Add,
    Remove(u64),
    Swap(u64, u64),
    Rename {
        timer: u64,
        name: String,
    },
    SetChime(bool),
    Silence,
    Retry,
    ConsumeMissed,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub protocol: u32,
    pub epoch: u64,
    pub identity: u64,
    pub moment: Moment,
    pub operation: Operation,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub epoch: u64,
    pub revision: u64,
    pub saved_revision: u64,
    pub session: Session,
    pub timers: Vec<u64>,
    pub ringing: bool,
    pub failure: Option<String>,
    pub saving: bool,
    pub lap_epoch: u64,
    pub warning: Option<String>,
}
/// Presentation provenance for the clock's own refusals; diagnostic/wire text stays fixed.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RefusalReason {
    OwnerChanged,
    ClockChanged,
    TimerRemoved,
    DurationRefused,
    LapMemory,
    AddMemory,
}
impl RefusalReason {
    pub const fn key(self) -> &'static str {
        match self {
        Self::OwnerChanged => "The clock owner changed. Check the current clocks and choose the action again.",
        Self::ClockChanged => "The clock changed before this action reached it. Check it and choose the action again.",
        Self::TimerRemoved => "That countdown was removed. Choose a countdown before trying again.",
        Self::DurationRefused => crate::format::DURATION_REFUSED,
        Self::LapMemory => "This lap could not be recorded: there is not enough memory. The earlier laps are kept.",
        Self::AddMemory => "There is not enough memory to add a countdown.",
    }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Receipt {
    pub identity: u64,
    pub revision: u64,
    pub added: Option<u64>,
    pub refusal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal_reason: Option<RefusalReason>,
}
#[derive(Clone)]
pub struct Save {
    pub revision: u64,
    pub session: Arc<Session>,
}
/// A completion observed while admitting a command. Keep its original content
/// until delivery, even if that command removes or changes the countdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub timer: u64,
    pub completed: Timer,
}
/// The reducer and its ordered, coalesced persistence state are clock-free.
#[derive(Clone)]
pub struct Clock {
    pub epoch: u64,
    pub revision: u64,
    pub saved_revision: u64,
    pub session: Session,
    pub timers: Vec<u64>,
    pub ringing: bool,
    pub failure: Option<String>,
    next_timer: u64,
    active: Option<Save>,
    failed_revision: Option<u64>,
    pub views: usize,
    lap_epoch: u64,
    pub warning: Option<String>,
    /// Why the clocks on the disk could not be read yet, while reading them
    /// again may still succeed. Nothing is saved over them meanwhile.
    pub unread: Option<String>,
    retry_requested: bool,
    finished: Vec<Finished>,
    /// Only this completed occurrence may still sound. Older overdue rows
    /// do not inherit its authority when it is cleared or replaced.
    ringing_occurrence: Option<(u64, RanOut)>,
}
impl Clock {
    pub fn new(mut session: Session, epoch: u64) -> Self {
        session.normalize();
        let next_timer = session.countdowns.len() as u64;
        let timers: Vec<u64> = (0..next_timer).collect();
        Self {
            session,
            timers,
            epoch,
            revision: 0,
            saved_revision: 0,
            failure: None,
            next_timer,
            active: None,
            failed_revision: None,
            ringing: false,
            views: 0,
            lap_epoch: 0,
            warning: None,
            unread: None,
            retry_requested: false,
            finished: Vec::new(),
            ringing_occurrence: None,
        }
    }
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            epoch: self.epoch,
            revision: self.revision,
            saved_revision: self.saved_revision,
            session: self.session.clone(),
            timers: self.timers.clone(),
            ringing: self.ringing,
            failure: self.failure.clone().or_else(|| self.unread_failure()),
            saving: self.saving(),
            lap_epoch: self.lap_epoch,
            warning: self.warning.clone(),
        }
    }
    pub fn dirty(&self) -> bool {
        self.revision != self.saved_revision
    }
    pub fn saving(&self) -> bool {
        self.active.is_some()
    }
    fn index(&self, timer: u64) -> Result<usize, RefusalReason> {
        self.timers
            .iter()
            .position(|id| *id == timer)
            .ok_or(RefusalReason::TimerRemoved)
    }
    pub fn apply(&mut self, _view: u64, request: Request) -> Receipt {
        let mut receipt = Receipt {
            identity: request.identity,
            revision: self.revision,
            added: None,
            refusal: None,
            refusal_reason: None,
        };
        if request.protocol != PROTOCOL || request.epoch != self.epoch {
            receipt.refusal_reason = Some(RefusalReason::OwnerChanged);
            receipt.refusal = Some(RefusalReason::OwnerChanged.key().into());
            return receipt;
        }
        // Input retains the moment at which the person chose the action.
        // Commit elapsed deadlines before the operation's rollback boundary:
        // refusing a late Hold must not undo the completion it just observed.
        for timer in self.settle(request.moment) {
            let index = self.index(timer).expect("a just-completed countdown");
            self.finished.push(Finished {
                timer,
                completed: self.session.countdowns[index].clone(),
            });
        }
        receipt.revision = self.revision;
        if request.operation == Operation::Retry {
            self.failure = None;
            self.retry_requested = true;
            return receipt;
        }
        let before = self.session.clone();
        let timers_before = self.timers.clone();
        let ringing_before = self.ringing;
        match self.reduce(&request.operation, request.moment) {
            Ok(added) => {
                self.retain_ring();
                receipt.added = added;
                if self.session != before {
                    self.warning = None;
                    self.revision = self.revision.saturating_add(1);
                }
                receipt.revision = self.revision;
            }
            Err(reason) => {
                self.session = before;
                self.timers = timers_before;
                self.ringing = ringing_before;
                receipt.refusal = Some(reason.key().into());
                receipt.refusal_reason = Some(reason);
            }
        }
        receipt
    }
    /// Revoke a canceled occurrence without silencing an independent timer.
    fn retain_ring(&mut self) {
        let current = self.ringing_occurrence.is_some_and(|(timer, completed)| {
            self.index(timer).is_ok_and(|index| {
                self.session.countdowns[index].countdown == Countdown::Ringing(completed)
            })
        });
        if !self.ringing || !current {
            self.ringing = false;
            self.ringing_occurrence = None;
        }
    }
    /// Drain admitted completions once, independently of an operation's receipt.
    pub fn take_finished(&mut self) -> Vec<Finished> {
        std::mem::take(&mut self.finished)
    }
    fn reduce(&mut self, operation: &Operation, now: Moment) -> Result<Option<u64>, RefusalReason> {
        let refused = || RefusalReason::ClockChanged;
        let changed = match operation {
            Operation::WithNames { names, then } => {
                for (timer, _) in names {
                    self.index(*timer)?;
                }
                for (timer, name) in names {
                    let index = self.index(*timer)?;
                    self.session.countdowns[index].name.clone_from(name);
                }
                return self.reduce(then, now);
            }
            Operation::RememberCountdown { timer, total } => {
                if *total == 0 || *total > crate::format::LONGEST_COUNTDOWN {
                    return Err(RefusalReason::DurationRefused);
                }
                let index = self.index(*timer)?;
                let changed =
                    self.session.countdowns[index].set != *total || self.session.last_set != *total;
                self.session.countdowns[index].set = *total;
                self.session.last_set = *total;
                changed
            }
            Operation::SetCountdown { timer, total } => {
                if *total == 0 || *total > crate::format::LONGEST_COUNTDOWN {
                    return Err(RefusalReason::DurationRefused);
                }
                let index = self.index(*timer)?;
                let timer = &mut self.session.countdowns[index];
                timer.countdown = Countdown::started(*total, now);
                timer.set = *total;
                self.session.last_set = *total;
                true
            }
            Operation::Start => self.session.stopwatch.start(now),
            Operation::Stop => self.session.stopwatch.stop(now),
            Operation::Lap => lap_outcome(self.session.stopwatch.lap(now))
                .map_err(|_| RefusalReason::LapMemory)?
                .is_some(),
            Operation::Reset => {
                if self.session.stopwatch.is_running() {
                    return Err(refused());
                }
                self.lap_epoch = self.lap_epoch.wrapping_add(1);
                self.session.stopwatch.reset()
            }
            Operation::StartCountdown { timer, total } => {
                if *total == 0 || *total > crate::format::LONGEST_COUNTDOWN {
                    return Err(RefusalReason::DurationRefused);
                }
                let index = self.index(*timer)?;
                if !matches!(self.session.countdowns[index].countdown, Countdown::Idle) {
                    return Err(refused());
                }
                let timer = &mut self.session.countdowns[index];
                timer.countdown = Countdown::started(*total, now);
                timer.set = *total;
                self.session.last_set = *total;
                true
            }
            Operation::Hold(timer) => {
                let index = self.index(*timer)?;
                self.session.countdowns[index].countdown.hold(now)
            }
            Operation::Resume(timer) => {
                let index = self.index(*timer)?;
                self.session.countdowns[index].countdown.resume(now)
            }
            Operation::Restart(timer) => {
                let index = self.index(*timer)?;
                if !self.session.countdowns[index].countdown.is_ringing() {
                    return Err(refused());
                }
                self.session.countdowns[index].restart(now)
            }
            Operation::Extend { timer, extra } => {
                let index = self.index(*timer)?;
                self.session.countdowns[index].countdown.extend(*extra, now)
            }
            Operation::ExtendOccurrence { timer, at, extra } => {
                let index = self.index(*timer)?;
                match self.session.countdowns[index].countdown {
                    Countdown::Ringing(ran_out) if ran_out.at == *at => {
                        self.session.countdowns[index].countdown.extend(*extra, now)
                    }
                    _ => return Err(refused()),
                }
            }
            Operation::RestartOccurrence { timer, at } => {
                let index = self.index(*timer)?;
                match self.session.countdowns[index].countdown {
                    Countdown::Ringing(ran_out) if ran_out.at == *at => {
                        self.session.countdowns[index].restart(now)
                    }
                    _ => return Err(refused()),
                }
            }
            Operation::Clear(timer) => {
                let index = self.index(*timer)?;
                self.session.countdowns[index].countdown.clear()
            }
            Operation::Add => {
                self.timers
                    .try_reserve(1)
                    .map_err(|_| RefusalReason::AddMemory)?;
                self.session.add().map_err(|_| RefusalReason::AddMemory)?;
                let id = self.next_timer;
                self.next_timer = self.next_timer.max(id.saturating_add(1));
                self.timers.push(id);
                return Ok(Some(id));
            }
            Operation::Remove(timer) => {
                let index = self.index(*timer)?;
                self.session.remove(index).ok_or_else(refused)?;
                self.timers.remove(index);
                if self.timers.is_empty() {
                    let id = self.next_timer;
                    self.timers.push(id);
                    self.next_timer = self.next_timer.max(id.saturating_add(1));
                    self.ringing = false;
                    return Ok(Some(id));
                }
                true
            }
            Operation::Swap(one, other) => {
                let one = self.index(*one)?;
                let other = self.index(*other)?;
                self.session.countdowns.swap(one, other);
                self.timers.swap(one, other);
                one != other
            }
            Operation::Rename { timer, name } => {
                let index = self.index(*timer)?;
                self.session.countdowns[index].name.clone_from(name);
                true
            }
            Operation::SetChime(enabled) => {
                self.session.muted = !enabled;
                if !enabled {
                    self.ringing = false;
                }
                true
            }
            Operation::Silence => {
                self.ringing = false;
                return Ok(None);
            }
            Operation::ConsumeMissed => {
                self.session.missed.clear();
                true
            }
            Operation::Retry => {
                self.failure = None;
                return Ok(None);
            }
        };
        if !self.session.any_ringing() {
            self.ringing = false;
        }
        if !changed {
            return Err(refused());
        }
        Ok(None)
    }
    /// One owner settles each expiry, independent of the number of views.
    pub fn settle(&mut self, now: Moment) -> Vec<u64> {
        let missed = self.views == 0;
        let finished = self.settle_session(now, missed);
        if finished.is_empty() {
            return Vec::new();
        }
        self.revision = self.revision.saturating_add(1);
        self.ringing = !self.session.muted;
        let latest = *finished.last().expect("at least one completion");
        self.ringing_occurrence = match self.session.countdowns[latest].countdown {
            Countdown::Ringing(completed) if self.ringing => Some((self.timers[latest], completed)),
            _ => None,
        };
        finished
            .into_iter()
            .map(|index| self.timers[index])
            .collect()
    }
    fn settle_session(&mut self, now: Moment, missed: bool) -> Vec<usize> {
        let finished = self.session.settle(now);
        for &index in &finished {
            if missed {
                let timer = &self.session.countdowns[index];
                if let Countdown::Ringing(out) = timer.countdown {
                    self.session.missed.push(Missed {
                        name: timer.name.clone(),
                        total: out.total,
                        at: out.at,
                    });
                }
            }
        }
        finished
    }
    /// Snapshot only when the writer is free; later edits remain in the owner.
    /// Nothing is saved while the clocks on the disk are unread, so they are
    /// never written over before they have been read.
    pub fn begin_save(&mut self) -> Option<Save> {
        if !self.dirty() || self.active.is_some() || self.unread.is_some() || self.awaiting_retry()
        {
            return None;
        }
        let save = Save {
            revision: self.revision,
            session: Arc::new(self.session.clone()),
        };
        self.active = Some(save.clone());
        Some(save)
    }
    pub fn awaiting_retry(&self) -> bool {
        self.failure.is_some() && self.failed_revision == Some(self.revision)
    }
    /// Try the failed save again. Its failure stays shown until a save
    /// succeeds.
    pub fn retry_failed_save(&mut self) {
        self.failed_revision = None;
    }
    pub fn take_retry(&mut self) -> bool {
        std::mem::take(&mut self.retry_requested)
    }
    fn unread_failure(&self) -> Option<String> {
        self.unread.as_ref().map(|reason| {
            crate::locale::message(
                "The saved clocks could not be read just now, so nothing is saved over them. Stopwatch keeps trying: {reason}",
                &[("reason", reason)],
            )
        })
    }
    /// Merges a late disk read with edits made while unread: new user countdowns are kept,
    /// a user-started stopwatch keeps running if the saved one was stopped, and all missed
    /// countdowns remain listed.
    pub fn adopt_read(&mut self, mut read: Session) {
        self.unread = None;
        read.normalize();
        if self.revision == self.saved_revision {
            // Nothing was done meanwhile; the disk is the whole truth.
            *self = Self {
                epoch: self.epoch,
                views: self.views,
                ringing: self.ringing,
                retry_requested: self.retry_requested,
                ..Self::new(read, self.epoch)
            };
            return;
        }
        let meanwhile = std::mem::replace(&mut self.session, read);
        let interim_timers = std::mem::take(&mut self.timers);
        let base = self.next_timer;
        self.timers = (base..base + self.session.countdowns.len() as u64).collect();
        self.next_timer = base + self.session.countdowns.len() as u64;
        for (timer, id) in meanwhile.countdowns.into_iter().zip(interim_timers) {
            if timer.countdown.is_set() || timer.name != crate::model::DEFAULT_NAME {
                self.session.countdowns.push(timer);
                self.timers.push(id);
            }
        }
        if self.session.stopwatch == crate::model::Stopwatch::default() {
            self.session.stopwatch = meanwhile.stopwatch;
        }
        self.session.missed.extend(meanwhile.missed);
        self.revision = self.revision.saturating_add(1);
        self.warning = Some(crate::locale::text(
            "The saved clocks could be read again. What was changed while they could not be read is kept beside them.",
        ).to_owned());
        self.retain_ring();
    }
    pub fn saved(&mut self, revision: u64, result: Result<(), String>) -> bool {
        let Some(save) = self.active.take() else {
            return false;
        };
        if save.revision != revision {
            self.active = Some(save);
            return false;
        }
        match result {
            Ok(()) => {
                self.saved_revision = revision;
                self.failure = None;
                self.failed_revision = None;
            }
            Err(reason) => {
                self.failure = Some(reason);
                self.failed_revision = Some(revision);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{clock_apply, request};
    fn send(clock: &mut Clock, view: u64, operation: Operation, moment: u64) -> Receipt {
        clock_apply(clock, view, moment, moment, operation)
    }
    #[test]
    fn two_views_merge_semantic_changes_and_only_the_saved_revision_is_acknowledged() {
        let mut clock = Clock::new(Session::default(), 7);
        clock.views = 2;
        send(&mut clock, 1, Operation::Start, 100);
        let first = clock.begin_save().unwrap();
        send(&mut clock, 2, Operation::Lap, 500);
        send(
            &mut clock,
            2,
            Operation::Rename {
                timer: 0,
                name: "A long name".into(),
            },
            600,
        );
        assert!(clock.begin_save().is_none());
        assert_eq!(clock.session.stopwatch.laps, [400]);
        clock.saved(first.revision, Ok(()));
        assert!(clock.dirty());
        let latest = clock.begin_save().unwrap();
        clock.saved(latest.revision, Ok(()));
        assert!(!clock.dirty());
        assert_eq!(latest.session.stopwatch.laps, [400]);
        assert_eq!(latest.session.countdowns[0].name, "A long name");
        send(&mut clock, 1, Operation::Stop, 900);
        assert_eq!(clock.session.stopwatch.counted, 800);
    }
    #[test]
    fn failed_saves_keep_current_clocks_and_retry_latest_without_repeating_a_lap() {
        let mut clock = Clock::new(Session::default(), 7);
        clock.views = 2;
        send(&mut clock, 1, Operation::Start, 10);
        send(&mut clock, 2, Operation::Lap, 100);
        let write = clock.begin_save().unwrap();
        send(
            &mut clock,
            2,
            Operation::Rename {
                timer: 0,
                name: "newer".into(),
            },
            110,
        );
        clock.saved(write.revision, Err("storage unavailable".into()));
        assert!(clock.dirty());
        let retry = clock.begin_save().unwrap();
        assert_eq!(retry.session.countdowns[0].name, "newer");
        assert_eq!(retry.session.stopwatch.laps, [90]);
        clock.saved(retry.revision, Ok(()));
        assert!(!clock.dirty());
        assert_eq!(clock.session.stopwatch.laps, [90]);
    }
    #[test]
    fn remote_reorder_and_removal_never_retarget_a_command_or_an_old_epoch() {
        let mut clock = Clock::new(Session::default(), 7);
        let added = send(&mut clock, 1, Operation::Add, 1).added.unwrap();
        send(&mut clock, 1, Operation::Swap(0, added), 2);
        send(
            &mut clock,
            2,
            Operation::Rename {
                timer: 0,
                name: "first".into(),
            },
            3,
        );
        assert_eq!(clock.session.countdowns[1].name, "first");
        send(&mut clock, 1, Operation::Remove(0), 4);
        assert!(send(&mut clock, 2, Operation::Hold(0), 5).refusal.is_some());
        let reply = clock.apply(2, request(6, 6, 6, Operation::Reset));
        assert!(reply.refusal.is_some());
    }
    #[test]
    fn expiry_is_owned_once_and_subscriptions_decide_missed_records() {
        for views in 0..=2 {
            let mut clock = Clock::new(Session::default(), 7);
            clock.views = views;
            send(
                &mut clock,
                1,
                Operation::StartCountdown {
                    timer: 0,
                    total: 1000,
                },
                100,
            );
            assert_eq!(clock.settle(1100), [0]);
            assert!(clock.settle(2000).is_empty());
            assert_eq!(clock.session.missed.len(), usize::from(views == 0));
            assert!(clock.ringing);
            send(&mut clock, 2, Operation::Silence, 2001);
            assert!(!clock.ringing);
        }
    }
    fn running_countdown(views: usize) -> Clock {
        let mut clock = Clock::new(Session::default(), 7);
        clock.views = views;
        clock.session.countdowns[0].name = "Original name".into();
        assert!(send(
            &mut clock,
            1,
            Operation::StartCountdown {
                timer: 0,
                total: 1_000,
            },
            100,
        )
        .refusal
        .is_none());
        clock
    }
    #[test]
    fn a_late_hold_refuses_without_rolling_back_the_completion_or_its_save() {
        for moment in [1_100, 1_500] {
            for views in [0, 2] {
                let mut clock = running_countdown(views);
                let receipt = send(
                    &mut clock,
                    1,
                    Operation::WithNames {
                        names: vec![(0, "Uncommitted name".into())],
                        then: Box::new(Operation::Hold(0)),
                    },
                    moment,
                );
                assert_eq!(receipt.refusal_reason, Some(RefusalReason::ClockChanged));
                assert_eq!(receipt.revision, 2);
                assert!(clock.ringing);
                assert!(clock.session.countdowns[0].countdown.is_ringing());
                assert_eq!(clock.session.countdowns[0].name, "Original name");
                assert_eq!(clock.session.missed.len(), usize::from(views == 0));
                let finished = clock.take_finished();
                assert_eq!(finished.len(), 1);
                assert_eq!(finished[0].timer, 0);
                assert_eq!(finished[0].completed.name, "Original name");
                assert_eq!(finished[0].completed.countdown.ends_at(), None);
                assert_eq!(finished[0].completed.countdown.overtime_at(1_500), 400);
                assert!(clock.take_finished().is_empty());
                assert!(clock.settle(2_000).is_empty());
                let save = clock.begin_save().unwrap();
                assert_eq!(save.revision, 2);
                assert!(save.session.countdowns[0].countdown.is_ringing());
            }
        }
    }
    #[test]
    fn extending_an_elapsed_countdown_starts_the_extra_duration_at_admission() {
        let mut clock = running_countdown(2);
        let receipt = send(
            &mut clock,
            1,
            Operation::Extend {
                timer: 0,
                extra: 600,
            },
            1_500,
        );
        assert!(receipt.refusal.is_none());
        assert_eq!(clock.session.countdowns[0].countdown.ends_at(), Some(2_100));
        assert_eq!(clock.session.countdowns[0].countdown.total(), 600);
        let finished = clock.take_finished();
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].completed.countdown.total(), 1_000);
        assert_eq!(finished[0].completed.countdown.overtime_at(1_500), 400);
        assert!(clock.take_finished().is_empty());
    }
    #[test]
    fn a_captured_predeadline_hold_or_extend_keeps_its_original_moment() {
        let mut held = running_countdown(2);
        assert!(send(&mut held, 1, Operation::Hold(0), 1_099)
            .refusal
            .is_none());
        assert_eq!(held.session.countdowns[0].countdown.remaining_at(9_000), 1);
        assert!(held.take_finished().is_empty());
        assert!(held.settle(9_000).is_empty());

        let mut extended = running_countdown(2);
        assert!(send(
            &mut extended,
            1,
            Operation::Extend {
                timer: 0,
                extra: 600,
            },
            1_050,
        )
        .refusal
        .is_none());
        assert_eq!(
            extended.session.countdowns[0].countdown.ends_at(),
            Some(1_700)
        );
        assert_eq!(extended.session.countdowns[0].countdown.total(), 1_600);
        assert!(extended.take_finished().is_empty());
    }
    #[test]
    fn an_admitted_completion_keeps_its_content_after_removal() {
        let mut clock = running_countdown(2);
        let receipt = send(&mut clock, 1, Operation::Remove(0), 1_500);
        assert!(receipt.refusal.is_none());
        assert!(!clock.timers.contains(&0));
        assert!(!clock.ringing, "the replacement Idle countdown cannot ring");
        let finished = clock.take_finished();
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].timer, 0);
        assert_eq!(finished[0].completed.name, "Original name");
        assert!(finished[0].completed.countdown.is_ringing());
    }
    #[test]
    fn a_request_for_an_old_owner_cannot_admit_a_completion() {
        let mut clock = running_countdown(2);
        let receipt = clock.apply(1, request(6, 1, 1_500, Operation::Hold(0)));
        assert_eq!(receipt.refusal_reason, Some(RefusalReason::OwnerChanged));
        assert_eq!(clock.revision, 1);
        assert!(clock.take_finished().is_empty());
        assert_eq!(clock.settle(1_500), [0]);
    }
    #[test]
    fn remembering_a_duration_neither_starts_an_idle_countdown_nor_changes_a_running_one() {
        let mut clock = Clock::new(Session::default(), 7);
        let remember = |identity, total| {
            request(
                7,
                identity,
                10,
                Operation::RememberCountdown { timer: 0, total },
            )
        };
        assert!(clock.apply(1, remember(1, 12_000)).refusal.is_none());
        assert_eq!(clock.session.countdowns[0].set, 12_000);
        assert!(matches!(
            clock.session.countdowns[0].countdown,
            Countdown::Idle
        ));
        clock_apply(
            &mut clock,
            1,
            2,
            10,
            Operation::StartCountdown {
                timer: 0,
                total: 12_000,
            },
        );
        let running = clock.session.countdowns[0].countdown;
        assert!(clock.apply(1, remember(3, 24_000)).refusal.is_none());
        assert_eq!(clock.session.countdowns[0].set, 24_000);
        assert_eq!(clock.session.last_set, 24_000);
        assert_eq!(clock.session.countdowns[0].countdown, running);
    }
    #[test]
    fn a_lap_allocation_failure_maps_to_the_one_owner_refusal() {
        let failure = Vec::<u64>::new().try_reserve(usize::MAX).unwrap_err();
        assert_eq!(lap_outcome(Err(failure)), Err(LAP_NO_MEMORY.to_owned()));
        assert_eq!(lap_outcome(Ok(None)), Ok(None));
        assert_eq!(lap_outcome(Ok(Some(619))), Ok(Some(619)));
    }
    #[test]
    fn clocks_that_could_not_be_read_are_never_saved_over_and_what_was_done_meanwhile_is_kept() {
        let mut clock = Clock::new(Session::default(), 7);
        clock.unread = Some("Input/output error".into());
        assert!(clock
            .snapshot()
            .failure
            .is_some_and(|failure| failure.contains("Input/output error")));
        send(&mut clock, 0, Operation::Start, 10);
        send(
            &mut clock,
            0,
            Operation::StartCountdown {
                timer: 0,
                total: 60_000,
            },
            10,
        );
        assert!(clock.begin_save().is_none(), "nothing is saved over them");

        let mut read = Session::default();
        read.countdowns[0].name = "Bread".into();
        read.countdowns[0].countdown = Countdown::started(600_000, 0);
        read.missed.push(Missed {
            name: "Tea".into(),
            total: 1,
            at: 1,
        });
        clock.adopt_read(read);
        assert!(clock.unread.is_none());
        assert!(clock.snapshot().failure.is_none());
        let names: Vec<_> = clock
            .session
            .countdowns
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(names, ["Bread", "Countdown"]);
        assert!(clock.session.countdowns[1].countdown.is_running());
        assert!(clock.session.stopwatch.is_running(), "kept from meanwhile");
        assert_eq!(clock.session.missed.len(), 1);
        assert_eq!(clock.timers.len(), 2);
        assert_ne!(clock.timers[0], clock.timers[1]);
        assert!(clock.warning.is_some(), "it says what it took back in");
        let save = clock.begin_save().expect("the joined clocks are saved");
        assert_eq!(save.session.countdowns.len(), 2);
    }
    #[test]
    fn clocks_read_at_last_with_nothing_done_meanwhile_are_taken_as_they_are() {
        let mut clock = Clock::new(Session::default(), 7);
        clock.unread = Some("Input/output error".into());
        let mut read = Session::default();
        read.stopwatch.start(5);
        clock.adopt_read(read.clone());
        assert_eq!(clock.session, read);
        assert!(!clock.dirty(), "what is on the disk is not written again");
        assert!(clock.warning.is_none());
    }
    #[test]
    fn retry_and_the_owners_retry_try_a_failed_save_again_and_its_failure_stays_shown() {
        let mut clock = Clock::new(Session::default(), 7);
        send(&mut clock, 0, Operation::Start, 10);
        let failed = clock.begin_save().unwrap();
        clock.saved(failed.revision, Err("disk unavailable".into()));
        assert!(clock.awaiting_retry());
        clock.retry_failed_save();
        assert!(!clock.awaiting_retry());
        assert!(clock.failure.is_some(), "still said until a save works");
        let again = clock.begin_save().expect("tried again");
        clock.saved(again.revision, Ok(()));
        assert!(clock.failure.is_none());
        assert!(!clock.take_retry());
        send(&mut clock, 0, Operation::Retry, 20);
        assert!(clock.take_retry(), "the owner hears of the press");
        assert!(!clock.take_retry());
    }
    #[test]
    fn a_new_revision_retries_a_failed_save_with_or_without_views_and_an_unchanged_one_waits() {
        for views in [0, 1, 2] {
            let mut clock = Clock::new(Session::default(), 7);
            clock.views = views;
            send(&mut clock, 0, Operation::Start, 10);
            let failed = clock.begin_save().unwrap();
            clock.saved(failed.revision, Err("disk unavailable".into()));
            assert!(
                clock.begin_save().is_none(),
                "an unchanged failed revision waits for the owner's retry"
            );
            send(&mut clock, 0, Operation::Lap, 100);
            let fresh = clock.begin_save().unwrap();
            assert_eq!(fresh.session.stopwatch.laps, [90]);
            clock.saved(fresh.revision, Err("still unavailable".into()));
            assert!(clock.begin_save().is_none());
            send(&mut clock, 0, Operation::Stop, 110);
            let newest = clock.begin_save().unwrap();
            clock.saved(newest.revision, Ok(()));
            assert!(!clock.dirty());
            assert!(clock.failure.is_none());
        }
    }

    #[test]
    fn reset_is_refused_while_stopwatch_is_running_and_accepted_once_stopped() {
        let mut clock = Clock::new(Session::default(), 7);
        assert!(send(&mut clock, 1, Operation::Start, 100).refusal.is_none());
        assert!(
            send(&mut clock, 1, Operation::Reset, 200).refusal.is_some(),
            "Reset while running must be refused"
        );
        assert!(clock.session.stopwatch.is_running());
        assert!(send(&mut clock, 1, Operation::Stop, 300).refusal.is_none());
        assert!(send(&mut clock, 1, Operation::Reset, 400).refusal.is_none());
        assert!(clock.session.stopwatch.is_clear());
    }

    #[test]
    fn occurrence_fenced_extend_and_restart_reject_stale_notifications_and_restore_set_duration() {
        use crate::format::MINUTE;
        let mut clock = Clock::new(Session::default(), 7);
        assert!(send(
            &mut clock,
            1,
            Operation::StartCountdown {
                timer: 0,
                total: 10 * MINUTE,
            },
            1_000
        )
        .refusal
        .is_none());
        let first_expiry = 1_000 + 10 * MINUTE;
        assert_eq!(clock.settle(first_expiry), [0]);

        // Stale occurrence timestamp is refused.
        assert!(send(
            &mut clock,
            1,
            Operation::ExtendOccurrence {
                timer: 0,
                at: first_expiry - 1,
                extra: MINUTE,
            },
            first_expiry + 10
        )
        .refusal
        .is_some());
        assert!(clock.session.countdowns[0].countdown.is_ringing());

        // Matching occurrence snoozes by 1 minute.
        assert!(send(
            &mut clock,
            1,
            Operation::ExtendOccurrence {
                timer: 0,
                at: first_expiry,
                extra: MINUTE,
            },
            first_expiry + 20
        )
        .refusal
        .is_none());
        assert_eq!(clock.session.countdowns[0].countdown.total(), MINUTE);

        // Old notification's Restart cannot clobber the now-running timer.
        assert!(send(
            &mut clock,
            1,
            Operation::RestartOccurrence {
                timer: 0,
                at: first_expiry,
            },
            first_expiry + 30
        )
        .refusal
        .is_some());
        assert_eq!(clock.session.countdowns[0].countdown.total(), MINUTE);

        // After snooze expires, RestartOccurrence restores the original 10 minutes.
        let second_expiry = first_expiry + 20 + MINUTE;
        assert_eq!(clock.settle(second_expiry), [0]);
        assert!(send(
            &mut clock,
            1,
            Operation::RestartOccurrence {
                timer: 0,
                at: second_expiry,
            },
            second_expiry + 10
        )
        .refusal
        .is_none());
        assert_eq!(clock.session.countdowns[0].countdown.total(), 10 * MINUTE);
    }
}

//! Per entry, a newer unsent choice replaces an older one; sent choices are polled via separate
//! read receipts on a single worker thread without blocking later sends.
//! Answers match exact entry, receipt, and choice identity so stale failures never undo newer
//! choices.

use super::service::{self, Answer, EntryRef, Request, SetCompletion, SetRef, SetState};
use crate::service_locale::DeferredText;
use std::time::Instant;

pub enum Job {
    /// Send one choice, and return its receipt as soon as it is accepted.
    Admit(Request),
    /// Ask once how one accepted choice stands.
    Read {
        request: Request,
        reference: SetRef,
        deadline: Instant,
    },
    Launch(Request),
}

#[derive(Debug)]
pub enum Reply {
    Admitted(Result<SetCompletion, DeferredText>),
    Read(Result<Option<SetCompletion>, DeferredText>),
    Launched(Result<Answer, DeferredText>),
}

impl Job {
    /// Make the exchange. Runs on the worker, never on the window's thread.
    pub fn run(self) -> Reply {
        match self {
            Self::Admit(request) => Reply::Admitted(service::admit_set(&request)),
            Self::Read {
                request,
                reference,
                deadline,
            } => Reply::Read(service::read_set(&request, &reference, deadline)),
            Self::Launch(request) => Reply::Launched(service::call(&request)),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Outcome {
    /// The desktop refused it or it could not be sent: it did not apply.
    Failed(DeferredText),
    /// It may apply, but this window could not confirm it.
    Unconfirmed(DeferredText),
}

impl Outcome {
    pub fn reason(&self) -> &DeferredText {
        match self {
            Self::Failed(reason) | Self::Unconfirmed(reason) => reason,
        }
    }
}

#[derive(Clone, Debug)]
struct Receipt {
    reference: SetRef,
    mode: String,
    revision: u64,
    deadline: Instant,
    next_read: Instant,
}

#[derive(Debug)]
struct Choice {
    entry: EntryRef,
    /// Kept after completion too, so a late older receipt stays older.
    latest: u64,
    queued: Option<(String, u64)>,
    admitting: Option<(String, u64)>,
    receipts: Vec<Receipt>,
    outcome: Option<(String, u64, Outcome)>,
    /// An uncertain save can only be followed again, never admitted again.
    unconfirmed: Option<Receipt>,
}

impl Choice {
    fn newest(&self) -> Option<(&str, u64)> {
        let queued = self.queued.iter().map(|(m, r)| (m.as_str(), *r));
        let admitting = self.admitting.iter().map(|(m, r)| (m.as_str(), *r));
        let receipts = self.receipts.iter().map(|r| (r.mode.as_str(), r.revision));
        queued
            .chain(admitting)
            .chain(receipts)
            .max_by_key(|(_, r)| *r)
    }
    fn working(&self) -> bool {
        self.queued.is_some() || self.admitting.is_some() || !self.receipts.is_empty()
    }
    fn is_newest(&self, revision: u64) -> bool {
        revision == self.latest
    }
    fn settle(&mut self, mode: String, revision: u64, outcome: Option<Outcome>) {
        if !self.is_newest(revision) {
            return;
        }
        if self
            .outcome
            .as_ref()
            .is_some_and(|(_, older, _)| *older > revision)
        {
            return;
        }
        self.outcome = outcome.map(|outcome| (mode, revision, outcome));
    }
    fn mark_unconfirmed(&mut self, receipt: Receipt, reason: DeferredText) {
        if self.is_newest(receipt.revision) {
            self.unconfirmed = Some(receipt.clone());
        }
        self.settle(
            receipt.mode,
            receipt.revision,
            Some(Outcome::Unconfirmed(reason)),
        );
    }
}

#[derive(Debug)]
enum InFlight {
    Admit(EntryRef),
    Read(EntryRef, SetRef),
    Launch,
}

/// One manual start, sent at most once.
#[derive(Debug)]
struct Launch {
    entry: EntryRef,
    revision: u64,
    sent: bool,
}

#[derive(Debug)]
pub enum Settled {
    Quiet,
    /// The desktop accepted a choice; what is on show may now be older.
    Admitted,
    /// A choice was saved. `current` says it is still this entry's latest
    /// intent; its whole overview can still predate other entries' saves.
    Saved {
        completion: SetCompletion,
        current: bool,
    },
    /// A choice did not save. The entry shows it when it is still the newest.
    NotSaved(DeferredText),
    Launched(Result<Answer, DeferredText>),
}

#[derive(Debug, Default)]
pub struct Intents {
    next: u64,
    choices: Vec<Choice>,
    launch: Option<Launch>,
    in_flight: Option<InFlight>,
}

impl Intents {
    fn revision(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn choice_mut(&mut self, entry: &EntryRef) -> &mut Choice {
        let at = match self.choices.iter().position(|c| &c.entry == entry) {
            Some(at) => at,
            None => {
                self.choices.push(Choice {
                    entry: entry.clone(),
                    latest: 0,
                    queued: None,
                    admitting: None,
                    receipts: Vec::new(),
                    outcome: None,
                    unconfirmed: None,
                });
                self.choices.len() - 1
            }
        };
        &mut self.choices[at]
    }

    fn choice(&self, entry: &EntryRef) -> Option<&Choice> {
        self.choices.iter().find(|c| &c.entry == entry)
    }

    /// The person chose `mode` for `entry`. It replaces any choice for that
    /// entry still waiting to be sent, and any failure shown for it.
    pub fn choose(&mut self, entry: &EntryRef, mode: &str) -> u64 {
        let revision = self.revision();
        let choice = self.choice_mut(entry);
        choice.latest = revision;
        choice.queued = Some((mode.to_owned(), revision));
        choice.outcome = None;
        choice.unconfirmed = None;
        revision
    }

    /// The person confirmed starting `id` now. A start already waiting or
    /// under way is never joined by another.
    pub fn launch(&mut self, entry: &EntryRef) -> bool {
        if self.launch.is_some() {
            return false;
        }
        let revision = self.revision();
        self.launch = Some(Launch {
            entry: entry.clone(),
            revision,
            sent: false,
        });
        true
    }

    pub fn launching(&self) -> bool {
        self.launch.is_some()
    }

    /// The choice shown for `entry`: the newest one asked for, while any is
    /// waiting, being sent or being saved.
    pub fn desired(&self, entry: &EntryRef) -> Option<&str> {
        self.choice(entry)
            .filter(|c| c.working())
            .and_then(|c| c.newest().filter(|(_, revision)| *revision == c.latest))
            .map(|(mode, _)| mode)
    }

    pub fn pending(&self, entry: &EntryRef) -> bool {
        self.desired(entry).is_some()
    }

    pub fn outcome(&self, entry: &EntryRef) -> Option<&Outcome> {
        self.choice(entry)
            .and_then(|c| c.outcome.as_ref())
            .map(|(_, _, outcome)| outcome)
    }

    /// Choices still to be sent or still being saved, which a close waits for.
    pub fn saving(&self) -> bool {
        self.choices.iter().any(Choice::working)
            || self.launch.as_ref().is_some_and(|launch| !launch.sent)
    }

    /// Choices that ended without being saved, which a close asks about.
    pub fn unsaved(&self) -> bool {
        self.choices.iter().any(|c| c.outcome.is_some())
    }

    /// Retry known failures, and follow known uncertain receipts. A lost
    /// admission answer is uncertain too, but has no reference to follow:
    /// it remains disclosed until the person checks or discards it.
    pub fn retry_unsaved(&mut self, now: Instant) {
        for choice in &mut self.choices {
            if let Some(mut receipt) = choice.unconfirmed.take() {
                receipt.deadline = now + service::FOLLOW_LIMIT;
                receipt.next_read = now;
                choice.receipts.push(receipt);
                choice.outcome = None;
            }
        }
        let failed: Vec<_> = self
            .choices
            .iter()
            .filter(|c| !c.working())
            .filter_map(|c| {
                c.outcome
                    .as_ref()
                    .filter(|(_, _, outcome)| matches!(outcome, Outcome::Failed(_)))
                    .map(|(m, _, _)| (c.entry.clone(), m.clone()))
            })
            .collect();
        for (entry, mode) in failed {
            self.choose(&entry, &mode);
        }
    }

    /// Forget what was never sent and every failure shown. What the desktop
    /// already accepted is still read to its end; nothing is rolled back.
    pub fn discard(&mut self) {
        for choice in &mut self.choices {
            choice.queued = None;
            choice.outcome = None;
            choice.unconfirmed = None;
        }
        if self.launch.as_ref().is_some_and(|launch| !launch.sent) {
            self.launch = None;
        }
        self.choices.retain(Choice::working);
    }

    /// Prune resolved identities. A missing entry cannot erase an unsaved
    /// choice; the close question still owns its explicit disposition.
    pub fn forget_missing(&mut self, listed: impl Fn(&EntryRef) -> bool) {
        self.choices
            .retain(|c| c.working() || c.outcome.is_some() || listed(&c.entry));
    }

    /// What was asked for longest ago and not yet sent: the entry whose
    /// choice it is, or `None` for the waiting start.
    fn oldest_waiting(&self) -> Option<Option<usize>> {
        let queued = self
            .choices
            .iter()
            .enumerate()
            .filter_map(|(at, c)| c.queued.as_ref().map(|(_, r)| (*r, Some(at))));
        let launch = self
            .launch
            .as_ref()
            .filter(|launch| !launch.sent)
            .map(|launch| (launch.revision, None));
        queued
            .chain(launch)
            .min_by_key(|(r, _)| *r)
            .map(|(_, at)| at)
    }

    /// Returns the next exchange when idle: oldest unsent choice or launch first, else the receipt
    /// longest due to be read.
    /// Choices for entries no longer in `listed` are refused here and never sent.
    pub fn next(
        &mut self,
        now: Instant,
        listed: impl Fn(&EntryRef) -> bool,
    ) -> (Option<Job>, Vec<DeferredText>) {
        let mut refused = Vec::new();
        if self.in_flight.is_some() {
            return (None, refused);
        }
        while let Some(waiting) = self.oldest_waiting() {
            let Some(at) = waiting else {
                let launch = self.launch.as_mut().expect("a start waiting to be sent");
                let request = if listed(&launch.entry) {
                    Request::start(0, &launch.entry)
                } else {
                    Err(crate::service_locale::deferred(
                        "Rescan before starting this startup entry.",
                        &[],
                    ))
                };
                match request {
                    Ok(request) => {
                        launch.sent = true;
                        self.in_flight = Some(InFlight::Launch);
                        return (Some(Job::Launch(request)), refused);
                    }
                    Err(reason) => {
                        self.launch = None;
                        refused.push(reason);
                        continue;
                    }
                }
            };
            let choice = &mut self.choices[at];
            let (mode, revision) = choice.queued.take().expect("a waiting choice");
            if !listed(&choice.entry) {
                let reason = crate::service_locale::deferred(
                    "Rescan before changing this startup entry.",
                    &[],
                );
                choice.settle(mode, revision, Some(Outcome::Failed(reason.clone())));
                refused.push(reason);
                continue;
            }
            match Request::set_entry(0, &choice.entry, &mode) {
                Ok(request) => {
                    choice.admitting = Some((mode, revision));
                    self.in_flight = Some(InFlight::Admit(choice.entry.clone()));
                    return (Some(Job::Admit(request)), refused);
                }
                Err(error) => {
                    choice.settle(mode, revision, Some(Outcome::Failed(error.clone())));
                    refused.push(error);
                }
            }
        }
        let due = self
            .choices
            .iter()
            .flat_map(|c| c.receipts.iter().map(move |r| (c, r)))
            .filter(|(_, r)| r.next_read <= now)
            .min_by_key(|(_, r)| r.next_read);
        if let Some((choice, receipt)) = due {
            let request = Request::set_entry(0, &choice.entry, &receipt.mode)
                .expect("an accepted choice was a valid request");
            let job = Job::Read {
                request,
                reference: receipt.reference.clone(),
                deadline: receipt.deadline,
            };
            self.in_flight = Some(InFlight::Read(
                choice.entry.clone(),
                receipt.reference.clone(),
            ));
            return (Some(job), refused);
        }
        (None, refused)
    }

    /// When a receipt is next due to be read, or runs out of time.
    pub fn next_deadline(&self) -> Option<Instant> {
        if self.in_flight.is_some() {
            return None;
        }
        self.choices
            .iter()
            .flat_map(|c| &c.receipts)
            .map(|r| r.next_read.min(r.deadline))
            .min()
    }

    /// Give up on receipts whose time ran out without an answer. The choice
    /// may still apply, so it is never sent again on its own.
    pub fn expire(&mut self, now: Instant) -> Vec<DeferredText> {
        let mut expired = Vec::new();
        let reading = match &self.in_flight {
            Some(InFlight::Read(_, reference)) => Some(reference.clone()),
            _ => None,
        };
        for choice in &mut self.choices {
            let (late, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut choice.receipts)
                .into_iter()
                .partition(|r| now >= r.deadline && Some(&r.reference) != reading.as_ref());
            choice.receipts = kept;
            for receipt in late {
                let reason = not_confirmed_in_time();
                choice.mark_unconfirmed(receipt, reason.clone());
                expired.push(reason);
            }
        }
        expired
    }

    pub fn answered(&mut self, reply: Option<Reply>, now: Instant) -> Settled {
        let stopped = || {
            crate::service_locale::deferred(
                "The startup request was interrupted. Refresh to try again.",
                &[],
            )
        };
        match (self.in_flight.take(), reply) {
            (Some(InFlight::Launch), reply) => {
                self.launch = None;
                Settled::Launched(match reply {
                    Some(Reply::Launched(result)) => result,
                    _ => Err(stopped()),
                })
            }
            (Some(InFlight::Admit(entry)), reply) => {
                let result = match reply {
                    Some(Reply::Admitted(result)) => result,
                    _ => Err(stopped()),
                };
                let choice = self.choice_mut(&entry);
                let (mode, revision) = choice.admitting.take().expect("the choice being sent");
                match result {
                    Ok(receipt) => {
                        choice.receipts.push(Receipt {
                            reference: receipt.reference,
                            mode,
                            revision,
                            deadline: now + service::FOLLOW_LIMIT,
                            next_read: now + service::FOLLOW_INTERVAL,
                        });
                        Settled::Admitted
                    }
                    Err(error) => {
                        // The exchange may have reached the desktop before
                        // its answer was lost. Never replay that admission.
                        choice.settle(mode, revision, Some(Outcome::Unconfirmed(error.clone())));
                        Settled::NotSaved(error)
                    }
                }
            }
            (Some(InFlight::Read(entry, reference)), reply) => {
                let result = match reply {
                    Some(Reply::Read(result)) => result,
                    // A worker that stopped leaves the save unknown, not failed.
                    _ => Ok(None),
                };
                let choice = self.choice_mut(&entry);
                let Some(at) = choice
                    .receipts
                    .iter()
                    .position(|r| r.reference == reference)
                else {
                    return Settled::Quiet;
                };
                let terminal = match result {
                    Ok(Some(saved)) if saved.state != SetState::Pending => Ok(saved),
                    Ok(_) => {
                        let receipt = &mut choice.receipts[at];
                        if now < receipt.deadline {
                            receipt.next_read = now + service::FOLLOW_INTERVAL;
                            return Settled::Quiet;
                        }
                        Err(Outcome::Unconfirmed(not_confirmed_in_time()))
                    }
                    Err(error) => Err(Outcome::Unconfirmed(error)),
                };
                let receipt = choice.receipts.remove(at);
                match terminal {
                    Ok(saved) if saved.state == SetState::Succeeded => {
                        choice.settle(receipt.mode, receipt.revision, None);
                        Settled::Saved {
                            completion: saved,
                            current: choice.is_newest(receipt.revision),
                        }
                    }
                    Ok(saved) => {
                        let reason = saved.error.clone().map(DeferredText::from).unwrap_or_else(
                            || {
                                crate::service_locale::deferred(
                                    "The startup save was not confirmed. Check the choice before trying again.",
                                    &[],
                                )
                            },
                        );
                        if saved.state == SetState::Failed {
                            choice.settle(
                                receipt.mode,
                                receipt.revision,
                                Some(Outcome::Failed(reason.clone())),
                            );
                        } else {
                            choice.mark_unconfirmed(receipt, reason.clone());
                        }
                        Settled::NotSaved(reason)
                    }
                    Err(outcome) => {
                        let reason = outcome.reason().clone();
                        choice.mark_unconfirmed(receipt, reason.clone());
                        Settled::NotSaved(reason)
                    }
                }
            }
            (None, _) => Settled::Quiet,
        }
    }
}

fn not_confirmed_in_time() -> DeferredText {
    crate::service_locale::deferred(
        "The startup choice may apply, but its save was not confirmed in time. Check it before trying again.",
        &[],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn entry(id: &str) -> EntryRef {
        EntryRef {
            id: id.into(),
            incarnation: "1234567890abcdef1234567890abcdef".into(),
        }
    }

    fn receipt(request: &Request, serial: char, state: SetState) -> SetCompletion {
        SetCompletion {
            reference: SetRef {
                session: "a".repeat(32),
                request: serial.to_string().repeat(32),
            },
            entry: request.entry.clone().unwrap(),
            mode: request.mode.clone().unwrap(),
            page: 0,
            state,
            view: None,
            error: matches!(state, SetState::Failed | SetState::Unconfirmed)
                .then(|| "The desktop refused it.".into()),
        }
    }

    #[track_caller]
    fn admit(job: Option<Job>) -> Request {
        match job {
            Some(Job::Admit(request)) => request,
            other => panic!("expected an admission, got {:?}", other.is_some()),
        }
    }

    #[track_caller]
    fn admit_pending(intents: &mut Intents, now: Instant, serial: char) -> Request {
        let request = admit(intents.next(now, |_| true).0);
        intents.answered(
            Some(Reply::Admitted(Ok(receipt(
                &request,
                serial,
                SetState::Pending,
            )))),
            now,
        );
        request
    }

    #[track_caller]
    fn next_read(intents: &mut Intents, at: Instant) -> SetRef {
        match intents.next(at, |_| true).0 {
            Some(Job::Read { reference, .. }) => reference,
            _ => panic!("expected a due receipt read"),
        }
    }

    fn answer_read(
        intents: &mut Intents,
        request: &Request,
        serial: char,
        state: SetState,
        at: Instant,
    ) -> Settled {
        intents.answered(
            Some(Reply::Read(Ok(Some(receipt(request, serial, state))))),
            at,
        )
    }

    #[test]
    fn choices_are_sent_in_the_order_made_with_only_the_latest_per_entry() {
        let now = Instant::now();
        let mut intents = Intents::default();
        let (a, b) = (entry("a.desktop"), entry("b.desktop"));
        intents.choose(&a, "separate");
        let first = admit(intents.next(now, |_| true).0);
        assert_eq!(first.id, "a.desktop");
        assert!(
            intents.next(now, |_| true).0.is_none(),
            "one exchange at a time"
        );
        intents.choose(&b, "disabled");
        intents.choose(&a, "disabled");
        intents.choose(&a, "once");
        assert_eq!(intents.desired(&a), Some("once"));
        assert_eq!(intents.desired(&b), Some("disabled"));
        intents.answered(
            Some(Reply::Admitted(Ok(receipt(&first, 'b', SetState::Pending)))),
            now,
        );
        let second = admit_pending(&mut intents, now, 'c');
        assert_eq!(
            second.id, "b.desktop",
            "b was chosen before a's newer choice"
        );
        let third = admit(intents.next(now, |_| true).0);
        assert_eq!(third.id, "a.desktop");
        assert_eq!(
            third.mode.as_deref(),
            Some("once"),
            "a replaced choice is never sent"
        );
    }

    #[test]
    fn an_older_receipt_cannot_undo_a_newer_choice_for_its_entry() {
        let now = Instant::now();
        let mut intents = Intents::default();
        let a = entry("a.desktop");
        intents.choose(&a, "separate");
        let old = admit_pending(&mut intents, now, 'b');
        intents.choose(&a, "disabled");
        let new = admit_pending(&mut intents, now, 'c');
        // The older save is read first and fails: the entry still shows its
        // newer choice, still being saved, with no failure of its own.
        let later = now + service::FOLLOW_INTERVAL;
        assert_eq!(next_read(&mut intents, later).request, "b".repeat(32));
        let settled = answer_read(&mut intents, &old, 'b', SetState::Failed, later);
        assert!(matches!(settled, Settled::NotSaved(_)));
        assert_eq!(intents.desired(&a), Some("disabled"));
        assert!(intents.outcome(&a).is_none());
        assert_eq!(next_read(&mut intents, later).request, "c".repeat(32));
        let settled = answer_read(&mut intents, &new, 'c', SetState::Succeeded, later);
        assert!(matches!(settled, Settled::Saved { current: true, .. }));
        assert!(!intents.saving() && !intents.unsaved());
    }

    #[test]
    fn a_receipt_is_read_until_its_deadline_and_then_disclosed_never_resent() {
        let now = Instant::now();
        let mut intents = Intents::default();
        let a = entry("a.desktop");
        intents.choose(&a, "separate");
        let request = admit_pending(&mut intents, now, 'b');
        assert_eq!(
            intents.next_deadline(),
            Some(now + service::FOLLOW_INTERVAL)
        );
        assert!(intents.next(now, |_| true).0.is_none(), "not yet due");
        let mut at = now;
        let mut reads = 0;
        while at < now + service::FOLLOW_LIMIT {
            at += service::FOLLOW_INTERVAL;
            if let Some(job) = intents.next(at, |_| true).0 {
                assert!(matches!(job, Job::Read { .. }), "the save is never resent");
                reads += 1;
                let answer = if reads % 2 == 0 {
                    None
                } else {
                    Some(receipt(&request, 'b', SetState::Pending))
                };
                intents.answered(Some(Reply::Read(Ok(answer))), at);
            }
            intents.expire(at);
        }
        assert!(reads >= 30);
        assert!(!intents.pending(&a));
        assert!(matches!(intents.outcome(&a), Some(Outcome::Unconfirmed(_))));
        assert!(intents.unsaved());
        intents.discard();
        assert!(!intents.unsaved() && intents.outcome(&a).is_none());
        assert!(intents
            .next(at + Duration::from_secs(60), |_| true)
            .0
            .is_none());
    }

    #[test]
    fn a_choice_for_an_entry_no_longer_listed_is_refused_without_sending() {
        let now = Instant::now();
        let mut intents = Intents::default();
        intents.choose(&entry("gone.desktop"), "disabled");
        let (job, refused) = intents.next(now, |_| false);
        assert!(job.is_none());
        assert_eq!(refused.len(), 1);
        assert!(!intents.saving());
        intents.forget_missing(|_| false);
        assert!(
            intents.unsaved(),
            "a missing entry still needs a close disposition"
        );
    }

    #[test]
    fn retry_of_an_uncertain_save_only_follows_its_exact_receipt() {
        let now = Instant::now();
        let mut intents = Intents::default();
        let a = entry("a.desktop");
        intents.choose(&a, "separate");
        let request = admit_pending(&mut intents, now, 'b');
        let reference = receipt(&request, 'b', SetState::Pending).reference;
        let later = now + service::FOLLOW_LIMIT;
        intents.expire(later);
        assert!(intents.unsaved());
        intents.retry_unsaved(later);
        assert_eq!(next_read(&mut intents, later), reference);
    }

    #[test]
    fn a_lost_admission_answer_is_never_replayed_by_close_save() {
        let now = Instant::now();
        let mut intents = Intents::default();
        let a = entry("a.desktop");
        intents.choose(&a, "disabled");
        admit(intents.next(now, |_| true).0);
        intents.answered(None, now);
        assert!(matches!(intents.outcome(&a), Some(Outcome::Unconfirmed(_))));
        intents.retry_unsaved(now);
        assert!(intents.next(now, |_| true).0.is_none());
        assert!(intents.unsaved());
    }

    #[test]
    fn an_older_receipt_stays_obsolete_after_the_latest_choice_completed() {
        let now = Instant::now();
        let mut intents = Intents::default();
        let a = entry("a.desktop");
        intents.choose(&a, "once");
        let old = admit_pending(&mut intents, now, 'b');
        let later = now + service::FOLLOW_INTERVAL;
        next_read(&mut intents, later);
        // Postpone the old receipt so the newer one can complete first.
        intents.answered(Some(Reply::Read(Ok(None))), later);
        intents.choose(&a, "disabled");
        let new = admit_pending(&mut intents, now, 'c');
        next_read(&mut intents, later);
        assert!(matches!(
            answer_read(&mut intents, &new, 'c', SetState::Succeeded, later),
            Settled::Saved { current: true, .. }
        ));
        assert_eq!(
            intents.desired(&a),
            None,
            "an old pending receipt is not current intent"
        );
        next_read(&mut intents, later + service::FOLLOW_INTERVAL);
        assert!(matches!(
            answer_read(&mut intents, &old, 'b', SetState::Succeeded, later),
            Settled::Saved { current: false, .. }
        ));
        assert!(!intents.unsaved());
    }

    #[test]
    fn a_start_is_sent_once_in_its_place_among_the_choices() {
        let now = Instant::now();
        let mut intents = Intents::default();
        let a = entry("a.desktop");
        intents.choose(&a, "separate");
        assert!(intents.launch(&a));
        assert!(!intents.launch(&a), "a waiting start is not joined");
        admit_pending(&mut intents, now, 'b');
        let Some(Job::Launch(request)) = intents.next(now, |_| true).0 else {
            panic!("the start goes next");
        };
        assert_eq!(request.operation, "start");
        assert!(!intents.launch(&a), "a start under way is not joined");
        intents.answered(None, now);
        assert!(!intents.launching());
        assert!(intents.launch(&a));
    }
}

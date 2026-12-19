//! Why a chat's agent was woken, started again or not handed a message, in
//! the fixed classes its journal lines name. The journal carries only these
//! classes and counts: which chat it was is the chat's own notice to say.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// What ended a wait early with something written to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeCause {
    Person,
    /// A chat below asked a question only the person may decide.
    QuestionNotice,
    /// A chat below asked a question this chat now holds.
    HeldQuestion,
    /// The person answered or cancelled this chat's own question.
    QuestionAnswer,
    /// A held question its agent came to rest without answering.
    QuestionReminder,
    ChatMessage,
    /// A child of this coordinator reported, was taken over or came back.
    ChildChange,
    WindowInstruction,
    /// The Merge Manager handed the chat work back: a proposal conflict to
    /// merge or the next step of a repair.
    MergeManager,
    GateResult,
    DiagnosticResult,
    ChildrenResult,
    LandingResult,
    RestartResult,
    TimerResult,
    /// Watched Release Gate run(s) finished.
    ReleaseCheckResult,
    /// The host found the chat's worktree away from the chat's branch.
    CheckoutWarning,
    /// Keep Going reminded an agent that came to rest of its goal.
    KeepGoing,
}

impl WakeCause {
    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [Self; 18] = [
        Self::Person,
        Self::QuestionNotice,
        Self::HeldQuestion,
        Self::QuestionAnswer,
        Self::QuestionReminder,
        Self::ChatMessage,
        Self::ChildChange,
        Self::WindowInstruction,
        Self::MergeManager,
        Self::GateResult,
        Self::DiagnosticResult,
        Self::ChildrenResult,
        Self::LandingResult,
        Self::RestartResult,
        Self::TimerResult,
        Self::ReleaseCheckResult,
        Self::CheckoutWarning,
        Self::KeepGoing,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::QuestionNotice => "question_notice",
            Self::HeldQuestion => "held_question",
            Self::QuestionAnswer => "question_answer",
            Self::QuestionReminder => "question_reminder",
            Self::ChatMessage => "chat_message",
            Self::ChildChange => "child_change",
            Self::WindowInstruction => "window_instruction",
            Self::MergeManager => "merge_manager",
            Self::GateResult => "gate_result",
            Self::DiagnosticResult => "diagnostic_result",
            Self::ChildrenResult => "children_result",
            Self::LandingResult => "landing_result",
            Self::RestartResult => "restart_result",
            Self::TimerResult => "timer_result",
            Self::ReleaseCheckResult => "release_check_result",
            Self::CheckoutWarning => "checkout_warning",
            Self::KeepGoing => "keep_going",
        }
    }

    /// True for wakes that carry actionable news (Person or MergeManager); these are exempt from
    /// empty-wake suppression and do not increment the without-news counter.
    pub const fn brings_news(self) -> bool {
        matches!(self, Self::Person | Self::MergeManager)
    }
}

/// [`WakeCause::as_str`] of every cause, as the journal projection allows.
pub const WAKE_CAUSES: &[&str] = &[
    "person",
    "question_notice",
    "held_question",
    "question_answer",
    "question_reminder",
    "chat_message",
    "child_change",
    "window_instruction",
    "merge_manager",
    "gate_result",
    "diagnostic_result",
    "children_result",
    "landing_result",
    "restart_result",
    "timer_result",
    "release_check_result",
    "checkout_warning",
    "keep_going",
];

/// Every kind of wait a wake can end, as its journal lines name it.
pub const WAIT_KINDS: &[&str] = &[
    "gate",
    "diagnostic",
    "landing",
    "children",
    "coordinator",
    "restart",
    "timer",
    "release_check",
];

/// Why a message the Mutator routes to a chat's agent waits rather than
/// reaching it now. Each refusal leaves the message where it was, and any
/// wait the agent is parked in untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryDeferral {
    NotOpened,
    PersonStopped,
    Stopping,
    ProviderParking,
    AgentResuming,
    TurnRunning,
    HandoverQueued,
    StandingRequest,
    WakesWithoutNews,
}

impl DeliveryDeferral {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotOpened => "not_opened",
            Self::PersonStopped => "person_stopped",
            Self::Stopping => "stopping",
            Self::ProviderParking => "provider_parking",
            Self::AgentResuming => "agent_resuming",
            Self::TurnRunning => "turn_running",
            Self::HandoverQueued => "handover_queued",
            Self::StandingRequest => "standing_request",
            Self::WakesWithoutNews => "wakes_without_news",
        }
    }

    /// The class of whatever kept `error`'s message from its agent: its own
    /// deferral, or `other` for a failure that is not one, such as storage.
    pub fn class_of(error: &anyhow::Error) -> &'static str {
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<Self>())
            .map_or("other", |deferral| deferral.as_str())
    }
}

impl std::fmt::Display for DeliveryDeferral {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::NotOpened => "nobody has opened this chat yet",
            Self::PersonStopped => {
                "the person stopped this chat; the message waits until they resume it"
            }
            Self::Stopping => "Stop is still being settled; the message remains pending.",
            Self::ProviderParking => "The provider is still parking; the message remains pending.",
            Self::AgentResuming => "The agent is still resuming; the message remains pending.",
            Self::TurnRunning => "the mixed-chat turn is still running; the message remains pending",
            Self::HandoverQueued => "another mixed-chat handover is already durable",
            Self::StandingRequest => {
                "a standing request holds this chat's turn for another model; the message waits for it"
            }
            Self::WakesWithoutNews => {
                "the Mutator's last wakes gave this chat's agent nothing new; the message waits for the agent's next turn"
            }
        })
    }
}

impl std::error::Error for DeliveryDeferral {}

pub const DELIVERY_DEFERRALS: &[&str] = &[
    "not_opened",
    "person_stopped",
    "stopping",
    "provider_parking",
    "agent_resuming",
    "turn_running",
    "handover_queued",
    "standing_request",
    "wakes_without_news",
    "other",
];

/// How often the journal hears again of a routed message still held back
/// for the same reason.
pub const DEFERRAL_REPORT_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// How many waits in a row the Mutator may end without the agent being
/// given what it ended them for, before it stops ending them. Each such
/// wake costs the agent a whole turn and a fresh provider process.
pub const WAKES_WITHOUT_NEWS_LIMIT: u32 = 3;

/// Starts of one chat's agent process within [`REPEATED_STARTS_WINDOW`]
/// that make its restarts worth the person's attention: one every thirty
/// seconds, sustained, is more than mixed handovers and wakes ever need.
pub const REPEATED_STARTS: usize = 20;
pub const REPEATED_STARTS_WINDOW: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Default)]
pub struct ProviderStarts {
    total: u64,
    recent: VecDeque<Instant>,
    repeated: bool,
}

impl ProviderStarts {
    /// Count one start at `now`. Answers whether the starts just became
    /// repeated, which is reported once until they calm down again.
    pub fn record(&mut self, now: Instant) -> bool {
        self.total = self.total.saturating_add(1);
        self.recent.push_back(now);
        while self.recent.len() > REPEATED_STARTS
            || self
                .recent
                .front()
                .is_some_and(|start| now.saturating_duration_since(*start) > REPEATED_STARTS_WINDOW)
        {
            self.recent.pop_front();
        }
        let repeated = self.recent.len() >= REPEATED_STARTS;
        let newly = repeated && !self.repeated;
        self.repeated = repeated;
        newly
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn recent(&self) -> usize {
        self.recent.len()
    }

    pub fn recent_span(&self) -> Duration {
        match (self.recent.front(), self.recent.back()) {
            (Some(first), Some(last)) => last.saturating_duration_since(*first),
            _ => Duration::ZERO,
        }
    }
}

/// What one host remembers about the waits it ended and the messages it
/// held back, so a wake that keeps bringing its agent nothing is noticed.
#[derive(Debug, Default)]
pub struct WakeLedger {
    /// The last wait the Mutator ended, by what and of which kind, while its
    /// agent has not yet been handed what the wait was ended for.
    unconfirmed: Option<(WakeCause, &'static str)>,
    without_news: u32,
    without_news_since: Option<Instant>,
    last_ended: Option<Instant>,
    /// The transcript position the person's Stop left, while it may still
    /// hold: nothing written after it has resumed the chat yet.
    pub person_stopped_at: Option<usize>,
    /// The class of what holds a routed message back, since when, and when
    /// the journal last heard of it.
    deferred: Option<(&'static str, Instant, Instant)>,
    /// A delivered wake followed by a fresh park is observable, even when it
    /// carried news. This says nothing about whether the turn did useful work.
    repark: Option<(WakeCause, &'static str, Instant, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WakesWithoutNews {
    pub cause: WakeCause,
    pub wait: &'static str,
    pub repeats: u32,
    pub lasted: Duration,
}

impl WakeLedger {
    pub fn new(person_stopped_at: Option<usize>) -> Self {
        Self {
            person_stopped_at,
            ..Self::default()
        }
    }

    pub fn suppresses_mutator_wakes(&self) -> bool {
        self.without_news >= WAKES_WITHOUT_NEWS_LIMIT
    }

    /// The Mutator is about to end another wait. If the one it ended before
    /// never gave the agent what it was ended for, that one counts as a wake
    /// without news, which this answers.
    pub fn before_mutator_wake(&mut self, now: Instant) -> Option<WakesWithoutNews> {
        let (cause, wait) = self.unconfirmed.take()?;
        self.without_news = self.without_news.saturating_add(1);
        let since = *self.without_news_since.get_or_insert(now);
        Some(WakesWithoutNews {
            cause,
            wait,
            repeats: self.without_news,
            lasted: now.saturating_duration_since(since),
        })
    }

    /// A wait of kind `wait` ended for `cause` at `now`. Answers the time
    /// since this host last ended one, zero for its first.
    pub fn ended(&mut self, cause: WakeCause, wait: &'static str, now: Instant) -> Duration {
        let since = self
            .last_ended
            .replace(now)
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        if cause.brings_news() {
            self.news_delivered();
        } else {
            self.unconfirmed = Some((cause, wait));
        }
        since
    }

    /// The agent was handed what the Mutator wrote, or the person wrote to
    /// it: whatever wake came before brought it news.
    pub fn news_delivered(&mut self) {
        self.unconfirmed = None;
        self.without_news = 0;
        self.without_news_since = None;
    }

    /// Records a deferral for class at now, returning total wait duration only on the initial
    /// occurrence and once per [DEFERRAL_REPORT_INTERVAL] while the same class persists.
    pub fn deferred(&mut self, class: &'static str, now: Instant) -> Option<Duration> {
        match &mut self.deferred {
            Some((current, since, reported)) if *current == class => {
                if now.saturating_duration_since(*reported) < DEFERRAL_REPORT_INTERVAL {
                    return None;
                }
                *reported = now;
                Some(now.saturating_duration_since(*since))
            }
            deferred => {
                *deferred = Some((class, now, now));
                Some(Duration::ZERO)
            }
        }
    }

    pub fn forget_repark(&mut self) {
        self.repark = None;
    }

    pub fn resumed_turn(&mut self, cause: WakeCause, wait: &'static str, now: Instant, turns: u64) {
        self.repark = Some((cause, wait, now, turns));
    }

    pub fn reparked(
        &mut self,
        now: Instant,
        turns: u64,
    ) -> Option<(WakeCause, &'static str, Duration, u64)> {
        self.repark.take().map(|(cause, wait, since, baseline)| {
            (
                cause,
                wait,
                now.saturating_duration_since(since),
                turns.saturating_sub(baseline),
            )
        })
    }

    pub fn delivered(&mut self) {
        self.deferred = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_classes_match_their_enums() {
        assert_eq!(
            WakeCause::ALL.map(WakeCause::as_str).as_slice(),
            WAKE_CAUSES
        );
        for deferral in [
            DeliveryDeferral::NotOpened,
            DeliveryDeferral::PersonStopped,
            DeliveryDeferral::Stopping,
            DeliveryDeferral::ProviderParking,
            DeliveryDeferral::AgentResuming,
            DeliveryDeferral::TurnRunning,
            DeliveryDeferral::HandoverQueued,
            DeliveryDeferral::StandingRequest,
            DeliveryDeferral::WakesWithoutNews,
        ] {
            assert!(DELIVERY_DEFERRALS.contains(&deferral.as_str()));
            let error = anyhow::Error::new(deferral).context("deliver the message");
            assert_eq!(DeliveryDeferral::class_of(&error), deferral.as_str());
        }
        assert_eq!(
            DeliveryDeferral::class_of(&anyhow::anyhow!("disk full")),
            "other"
        );
    }

    #[test]
    fn repeated_starts_are_reported_once_until_they_calm_down() {
        let mut starts = ProviderStarts::default();
        let mut now = seeddesk_core::clock::behaviour();
        let step = REPEATED_STARTS_WINDOW / u32::try_from(REPEATED_STARTS).unwrap();
        for start in 1..REPEATED_STARTS {
            assert!(!starts.record(now), "start {start}");
            now += step / 2;
        }
        assert!(starts.record(now));
        assert!(!starts.record(now));
        assert_eq!(starts.recent(), REPEATED_STARTS);
        assert!(starts.recent_span() <= REPEATED_STARTS_WINDOW);
        now += REPEATED_STARTS_WINDOW * 2;
        assert!(!starts.record(now));
        assert_eq!(starts.recent(), 1);
        assert_eq!(starts.total(), u64::try_from(REPEATED_STARTS).unwrap() + 2);
    }

    #[test]
    fn wakes_without_news_count_until_news_or_the_person_arrives() {
        let mut ledger = WakeLedger::default();
        let mut now = seeddesk_core::clock::behaviour();
        assert_eq!(ledger.before_mutator_wake(now), None);
        assert_eq!(
            ledger.ended(WakeCause::QuestionNotice, "children", now),
            Duration::ZERO
        );
        for repeats in 1..=WAKES_WITHOUT_NEWS_LIMIT {
            now += Duration::from_secs(12);
            assert!(!ledger.suppresses_mutator_wakes());
            let streak = ledger.before_mutator_wake(now).unwrap();
            assert_eq!(streak.repeats, repeats);
            assert_eq!(streak.cause, WakeCause::QuestionNotice);
            assert_eq!(
                ledger.ended(WakeCause::QuestionNotice, "children", now),
                Duration::from_secs(12)
            );
        }
        assert!(ledger.suppresses_mutator_wakes());
        ledger.news_delivered();
        assert!(!ledger.suppresses_mutator_wakes());
        assert_eq!(ledger.before_mutator_wake(now), None);

        ledger.ended(WakeCause::ChatMessage, "landing", now);
        ledger.ended(WakeCause::Person, "landing", now);
        assert_eq!(ledger.before_mutator_wake(now), None);

        ledger.ended(WakeCause::ChatMessage, "landing", now);
        ledger.ended(WakeCause::MergeManager, "landing", now);
        assert_eq!(ledger.before_mutator_wake(now), None);
    }

    #[test]
    fn a_deferral_reports_once_per_class_and_again_while_it_lasts() {
        let mut ledger = WakeLedger::default();
        let now = seeddesk_core::clock::behaviour();
        assert_eq!(ledger.deferred("turn_running", now), Some(Duration::ZERO));
        assert_eq!(
            ledger.deferred("turn_running", now + Duration::from_secs(5)),
            None
        );
        let later = now + DEFERRAL_REPORT_INTERVAL;
        assert_eq!(
            ledger.deferred("turn_running", later),
            Some(DEFERRAL_REPORT_INTERVAL)
        );
        assert_eq!(ledger.deferred("turn_running", later), None);
        assert_eq!(
            ledger.deferred("person_stopped", later),
            Some(Duration::ZERO)
        );
        ledger.delivered();
        assert_eq!(
            ledger.deferred("person_stopped", later),
            Some(Duration::ZERO)
        );
    }
    #[test]
    fn a_delivered_wake_can_still_be_observed_reparking_after_one_turn() {
        let mut ledger = WakeLedger::default();
        let now = seeddesk_core::clock::behaviour();
        ledger.resumed_turn(WakeCause::ChatMessage, "diagnostic", now, 7);
        ledger.news_delivered();
        assert_eq!(
            ledger.reparked(now + Duration::from_secs(2), 8),
            Some((
                WakeCause::ChatMessage,
                "diagnostic",
                Duration::from_secs(2),
                1
            ))
        );
        assert!(
            ledger.reparked(now, 9).is_none(),
            "one episode has one observation"
        );
    }
}

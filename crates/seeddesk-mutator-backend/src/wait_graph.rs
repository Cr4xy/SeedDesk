//! Each host knows only its own wait, so a window tracks all waits to detect closed rings/knots
//! (`WaitingRings`), lend queue standing from parked chats whose gates are refused
//! (`WaitGraph::lent_standings_in_groups`), and detect agents stopped with nothing landing
//! (`AgentsAtRest`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use crate::landing_wait::{reason_text, LandingWaitWire, Standing, WakeOn, MAX_STOP_REASON_BYTES};

/// How the reason a ring gives each of its chats begins, so a host can tell
/// a ring from every other reason a chat cannot land and say what to do.
pub const RING_REASON: &str = "the waits form a ring";

/// The waits chats' agents are parked on, each with the chats it still waits
/// for: those that have neither landed nor stopped being able to land.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaitGraph {
    waits: BTreeMap<String, GraphWait>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GraphWait {
    targets: Vec<String>,
    wake_on: WakeOn,
    /// A report already lets the host end this wait on its own.
    ready: bool,
}

impl WaitGraph {
    /// Includes only parked waits without a submission; unparked requests still have a running
    /// agent turn and resolve before joining.
    pub fn from_waits<'a>(waits: impl IntoIterator<Item = (&'a str, &'a LandingWaitWire)>) -> Self {
        let waits = waits
            .into_iter()
            .filter(|(_, wait)| wait.parked && wait.submission().is_none())
            .map(|(chat, wait)| {
                let open = wait
                    .chats
                    .iter()
                    .filter(|waited| waited.standing() == Standing::Waiting && waited.chat != chat)
                    .map(|waited| waited.chat.clone())
                    .collect::<Vec<_>>();
                let ready = wait.chats.iter().any(|chat| {
                    let final_wake = chat.standing().final_wake();
                    match wait.wake_on {
                        WakeOn::Any => final_wake.is_some(),
                        WakeOn::All => {
                            final_wake == Some(crate::landing_wait::LandingWake::Stopped)
                        }
                    }
                });
                (
                    chat.to_owned(),
                    GraphWait {
                        targets: open,
                        wake_on: wait.wake_on,
                        ready,
                    },
                )
            })
            .collect();
        Self { waits }
    }

    pub fn is_empty(&self) -> bool {
        self.waits.is_empty()
    }

    /// Every chat some parked chat still waits for, each once.
    pub fn waited_chats(&self) -> impl Iterator<Item = &str> {
        self.waits
            .values()
            .flat_map(|wait| &wait.targets)
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            .into_iter()
    }

    pub fn waits_for(&self, chat: &str) -> &[String] {
        self.waits
            .get(chat)
            .map_or(&[], |wait| wait.targets.as_slice())
    }

    /// Least fixed point of chats that can still move: unparked nodes and approved work on its way
    /// can land, any-waits need one movable target, and all-waits need all remaining targets.
    fn movable(&self, on_its_way: &impl Fn(&str) -> bool) -> BTreeSet<&str> {
        let members = self.waits.keys().map(String::as_str).collect();
        self.movable_within(&members, on_its_way)
    }

    /// Treat every chat outside `members` as movable. A component is a
    /// closed knot only if none of its chats can move even with that help.
    fn movable_within(
        &self,
        members: &BTreeSet<&str>,
        on_its_way: &impl Fn(&str) -> bool,
    ) -> BTreeSet<&str> {
        let mut movable: BTreeSet<&str> = self
            .waits
            .iter()
            .filter(|(chat, wait)| {
                members.contains(chat.as_str()) && (on_its_way(chat) || wait.ready)
            })
            .map(|(chat, _)| chat.as_str())
            .collect();
        loop {
            let mut changed = false;
            for (chat, wait) in &self.waits {
                if !members.contains(chat.as_str()) {
                    continue;
                }
                let target_moves = |target: &String| {
                    !members.contains(target.as_str()) || movable.contains(target.as_str())
                };
                let can_move = match wait.wake_on {
                    WakeOn::All => wait.targets.iter().all(target_moves),
                    WakeOn::Any => wait.targets.iter().any(target_moves),
                };
                if can_move && movable.insert(chat.as_str()) {
                    changed = true;
                }
            }
            if !changed {
                return movable;
            }
        }
    }

    /// Only dependencies between stuck chats can close a ring or knot.
    fn ring_links<'a>(
        &'a self,
        on_its_way: &impl Fn(&str) -> bool,
    ) -> impl Fn(&str) -> Vec<&'a str> + 'a {
        let movable = self.movable(on_its_way);
        move |chat: &str| {
            if movable.contains(chat) {
                return Vec::new();
            }
            self.waits_for(chat)
                .iter()
                .filter(|waited| {
                    self.waits.contains_key(*waited) && !movable.contains(waited.as_str())
                })
                .map(String::as_str)
                .collect()
        }
    }

    /// Returns closed stuck components in identity order (stuck even if all outside chats can
    /// move); unlike all-only cycles, an any-wait exit can open a component.
    pub fn rings(&self, on_its_way: impl Fn(&str) -> bool) -> Vec<Vec<String>> {
        let links = self.ring_links(&on_its_way);
        self.ring_sets(&links)
            .into_iter()
            .map(|ring| ring.into_iter().map(str::to_owned).collect())
            .collect()
    }

    fn ring_sets<'a>(&'a self, links: &impl Fn(&str) -> Vec<&'a str>) -> Vec<Vec<&'a str>> {
        let reached: BTreeMap<&str, BTreeSet<&str>> = self
            .waits
            .keys()
            .map(|chat| (chat.as_str(), reachable(chat, links)))
            .collect();
        let mut placed: BTreeSet<&str> = BTreeSet::new();
        let mut rings = Vec::new();
        for chat in self.waits.keys().map(String::as_str) {
            if placed.contains(chat) {
                continue;
            }
            let ring: Vec<&str> = reached[chat]
                .iter()
                .copied()
                .filter(|other| reached.get(other).is_some_and(|back| back.contains(chat)))
                .collect();
            // A chat reaches itself only through another chat, because no
            // wait names its own chat; a chat that reaches nothing back is in
            // no ring.
            if ring.len() > 1 {
                placed.extend(ring.iter().copied());
                let members = ring.iter().copied().collect();
                if self.movable_within(&members, &|_| false).is_empty() {
                    rings.push(ring);
                }
            }
        }
        rings
    }

    /// The reason each link of every ring gives the chat waiting on it, keyed
    /// by that chat and the chat it waits for, naming the whole stuck component.
    pub fn ring_reasons(
        &self,
        on_its_way: impl Fn(&str) -> bool,
    ) -> BTreeMap<(String, String), String> {
        let links = self.ring_links(&on_its_way);
        let mut reasons = BTreeMap::new();
        for ring in self.ring_sets(&links) {
            let members: BTreeSet<&str> = ring.iter().copied().collect();
            for &waiter in &ring {
                for waited in links(waiter) {
                    if !members.contains(waited) {
                        continue;
                    }
                    reasons.insert((waiter.to_owned(), waited.to_owned()), ring_reason(&ring));
                }
            }
        }
        reasons
    }

    /// Propagates the best class and highest row transitively to every waited-for chat (omitting
    /// unwaited chats), defaulting to `own` when no waiter stands better.
    #[cfg(any(test, feature = "test-support"))]
    pub fn lent_standings(
        &self,
        own: impl Fn(&str) -> QueueStanding,
    ) -> BTreeMap<String, QueueStanding> {
        self.lent_standings_in_groups(own, str::to_owned)
    }

    /// Applies standing loans per placement group (e.g. coordinator tree root, lending across the
    /// whole tree); affects placement only, never wait or ring membership.
    pub fn lent_standings_in_groups(
        &self,
        own: impl Fn(&str) -> QueueStanding,
        group: impl Fn(&str) -> String,
    ) -> BTreeMap<String, QueueStanding> {
        let mut grouped: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (waiter, wait) in &self.waits {
            let targets = grouped.entry(group(waiter)).or_default();
            targets.extend(wait.targets.iter().map(|target| group(target)));
        }
        let mut lent: BTreeMap<String, QueueStanding> = BTreeMap::new();
        let links = |chat: &str| {
            grouped
                .get(chat)
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect::<Vec<_>>()
        };
        for waiter in grouped.keys() {
            let lending = own(waiter);
            for waited in reachable(waiter, &links) {
                if waited == waiter.as_str() {
                    continue;
                }
                let standing = lent.entry(waited.to_owned()).or_insert_with(|| own(waited));
                *standing = standing.best_with(lending);
            }
        }
        lent
    }

    /// Keep one ultimate donor's identity and both ranking fields together; never mix category and
    /// row from different chats.
    pub fn coherent_donors_in_groups(
        &self,
        own: impl Fn(&str) -> crate::store::SchedulerDonor,
        group: impl Fn(&str) -> String,
    ) -> BTreeMap<String, crate::store::SchedulerDonor> {
        let mut grouped: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (waiter, wait) in &self.waits {
            grouped
                .entry(group(waiter))
                .or_default()
                .extend(wait.targets.iter().map(|target| group(target)));
        }
        let links = |chat: &str| {
            grouped
                .get(chat)
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect::<Vec<_>>()
        };
        let mut donors = BTreeMap::new();
        for waiter in grouped.keys() {
            let donor = own(waiter);
            for waited in reachable(waiter, &links) {
                let selected = donors
                    .entry(waited.to_owned())
                    .or_insert_with(|| own(waited));
                if donor.key() < selected.key() {
                    *selected = donor;
                }
            }
        }
        donors
    }
}

/// Every chat `start` reaches by following `links`, itself only when a way
/// leads back to it.
fn reachable<'a>(start: &'a str, links: &impl Fn(&str) -> Vec<&'a str>) -> BTreeSet<&'a str> {
    let mut reached = BTreeSet::new();
    let mut queue: VecDeque<&str> = links(start).into_iter().collect();
    while let Some(chat) = queue.pop_front() {
        if reached.insert(chat) {
            queue.extend(links(chat));
        }
    }
    reached
}

pub fn ring_reason(members: &[&str]) -> String {
    let head = format!("{RING_REASON}: stuck behind ");
    let tail = "; Mutator woke every chat in it";
    let mut named = Vec::new();
    for (index, chat) in members.iter().enumerate() {
        let name = format!("chat {}", &chat[..chat.len().min(8)]);
        let rest = members.len() - index - 1;
        let more = if rest == 0 {
            String::new()
        } else {
            format!(" and {rest} more")
        };
        let mut candidate = named.clone();
        candidate.push(name);
        if head.len() + candidate.join(", ").len() + more.len() + tail.len() > MAX_STOP_REASON_BYTES
        {
            break;
        }
        named = candidate;
    }
    let left = members.len() - named.len();
    let more = if left == 0 {
        String::new()
    } else {
        format!(" and {left} more")
    };
    reason_text(&format!("{head}{}{more}{tail}", named.join(", ")))
}

/// The class a chat's work queues in, best first, as the Test Worker Pool
/// serves them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum QueueClass {
    HighPriority,
    /// It carries the merge manager's current repair.
    MergeManager,
    Chat,
}

/// Where a chat's work stands in the Test Worker Pool's queue: its class,
/// and its row in the working list, `None` for a chat the list does not show,
/// which follows every placed one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueStanding {
    pub class: QueueClass,
    pub place: Option<u32>,
}

/// A complete placement lent to a coordinator tree member, beside its own
/// list position, which keeps the person's order within the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LentQueuePlacement {
    pub standing: QueueStanding,
    pub side_queue: bool,
    pub list_place: Option<u32>,
}

/// What the window publishes through a chat's existing lending fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueLoan {
    pub place: Option<u32>,
    pub class: Option<QueueClass>,
    pub placement: Option<LentQueuePlacement>,
    pub authority: Option<crate::store::SchedulerChatStanding>,
}

impl QueueStanding {
    pub fn best_with(self, other: Self) -> Self {
        Self {
            class: self.class.min(other.class),
            place: match (self.place, other.place) {
                (Some(mine), Some(theirs)) => Some(mine.min(theirs)),
                (place, None) | (None, place) => place,
            },
        }
    }
}

/// Retain each link until its waiter stops waiting, so waking one member doesn't drop the rest of
/// the ring before they wake.
#[derive(Debug, Default)]
pub struct WaitingRings {
    links: BTreeMap<(String, String), String>,
}

impl WaitingRings {
    /// Updates tracked ring links (forgetting links that stopped waiting or have approved work
    /// `on_its_way`), adds current rings, and returns newly discovered rings for logging.
    pub fn follow(
        &mut self,
        graph: &WaitGraph,
        on_its_way: impl Fn(&str) -> bool,
    ) -> Vec<Vec<String>> {
        self.links.retain(|(waiter, waited), _| {
            graph.waits_for(waiter).contains(waited) && !on_its_way(waited)
        });
        if graph.is_empty() {
            return Vec::new();
        }
        let mut found = Vec::new();
        for ring in graph.rings(&on_its_way) {
            if ring
                .iter()
                .any(|chat| !self.links.keys().any(|(waiter, _)| waiter == chat))
            {
                found.push(ring);
            }
        }
        for (link, reason) in graph.ring_reasons(&on_its_way) {
            self.links.entry(link).or_insert(reason);
        }
        found
    }

    pub fn reason(&self, waiter: &str, waited: &str) -> Option<&str> {
        self.links
            .get(&(waiter.to_owned(), waited.to_owned()))
            .map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }
}

/// Tracks when each chat's agent came to rest with nothing landing, across all listed chats (not
/// just waited ones) so waits on long-stopped chats answer immediately after the settling window
/// for merge/gate handoffs.
#[derive(Debug, Default)]
pub struct AgentsAtRest {
    since: BTreeMap<String, Instant>,
}

impl AgentsAtRest {
    /// Follow the chats whose agents stand at rest with nothing on its way
    /// to land `now`: each keeps the moment it was first seen so, and every
    /// other chat is forgotten, so an agent that works again starts over.
    pub fn follow<'a>(&mut self, resting: impl IntoIterator<Item = &'a str>, now: Instant) {
        let resting: BTreeSet<&str> = resting.into_iter().collect();
        self.since.retain(|chat, _| resting.contains(chat.as_str()));
        for chat in resting {
            if !self.since.contains_key(chat) {
                self.since.insert(chat.to_owned(), now);
            }
        }
    }

    pub fn deadline(&self, now: Instant, settles_after: Duration) -> Option<Instant> {
        self.since
            .values()
            .map(|since| *since + settles_after)
            .filter(|deadline| *deadline > now)
            .min()
    }

    pub fn stopped(&self, chat: &str, now: Instant, settles_after: Duration) -> bool {
        self.since
            .get(chat)
            .is_some_and(|since| now.saturating_duration_since(*since) >= settles_after)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn resting(&self, chat: &str) -> bool {
        self.since.contains_key(chat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::landing_wait::WaitedChat;

    const A: &str = "aaaaaaaa000000000000000000000001";
    const B: &str = "bbbbbbbb000000000000000000000002";
    const C: &str = "cccccccc000000000000000000000003";
    const D: &str = "dddddddd000000000000000000000004";
    const E: &str = "eeeeeeee000000000000000000000005";

    fn parked(chats: &[&str]) -> LandingWaitWire {
        LandingWaitWire {
            coordinator: false,
            children: false,
            parked: true,
            wake_on: crate::landing_wait::WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: chats.iter().map(|chat| WaitedChat::waiting(chat)).collect(),
        }
    }

    fn graph(waits: &[(&str, LandingWaitWire)]) -> WaitGraph {
        WaitGraph::from_waits(waits.iter().map(|(chat, wait)| (*chat, wait)))
    }

    fn nothing_on_its_way(_: &str) -> bool {
        false
    }

    #[test]
    fn scheduler_loans_retain_raw_ultimate_donor_across_transitive_groups() {
        let graph = graph(&[(A, parked(&[B])), (B, parked(&[C]))]);
        let raw = |chat: &str| crate::store::SchedulerDonor {
            category: if chat == A { 0 } else { 2 },
            row: Some(if chat == A { 99 } else { 0 }),
            origin: chat.as_bytes().try_into().unwrap(),
            arrived_unix_ms: Some(if chat == A { 7 } else { 8 }),
        };
        let donors = graph.coherent_donors_in_groups(raw, str::to_owned);
        assert_eq!(donors[B], raw(A));
        assert_eq!(donors[C], raw(A));
        assert_eq!(
            donors[C].row,
            Some(99),
            "a lower category chat's row is not donated separately"
        );
    }

    #[test]
    fn scheduler_unlisted_loans_use_actual_donor_arrival_then_identity() {
        let graph = graph(&[(A, parked(&[C])), (B, parked(&[C]))]);
        let raw = |chat: &str| crate::store::SchedulerDonor {
            category: 2,
            row: None,
            origin: chat.as_bytes().try_into().unwrap(),
            arrived_unix_ms: Some(if chat == B { 1 } else { 2 }),
        };
        let donors = graph.coherent_donors_in_groups(raw, str::to_owned);
        assert_eq!(donors[C], raw(B));
    }

    #[test]
    fn a_wait_counts_while_parked_and_only_for_chats_still_to_land() {
        let mut landed = parked(&[B, C, D]);
        landed.chats[0] = WaitedChat::with_standing(B, &Standing::Landed("d".repeat(40)));
        landed.chats[1] = WaitedChat::with_standing(C, &Standing::Stopped("archived".to_owned()));
        let mut asking = parked(&[A]);
        asking.parked = false;
        let graph = graph(&[(A, landed), (E, asking)]);
        assert_eq!(graph.waits_for(A), [D.to_owned()]);
        assert!(
            graph.waits_for(E).is_empty(),
            "a request still being answered"
        );
        assert!(graph.waits_for(B).is_empty());
    }

    #[test]
    fn a_ring_is_every_chat_that_waits_for_every_other_through_the_rest() {
        let pair = graph(&[(A, parked(&[B])), (B, parked(&[A]))]);
        assert_eq!(
            pair.rings(nothing_on_its_way),
            vec![vec![A.to_owned(), B.to_owned()]]
        );

        let three = graph(&[
            (A, parked(&[B])),
            (B, parked(&[C])),
            (C, parked(&[A])),
            (D, parked(&[A, E])),
        ]);
        assert_eq!(
            three.rings(nothing_on_its_way),
            vec![vec![A.to_owned(), B.to_owned(), C.to_owned()]]
        );

        // C is waited for but not parked: its agent can still land its work.
        let chain = graph(&[(A, parked(&[B])), (B, parked(&[C]))]);
        assert!(chain.rings(nothing_on_its_way).is_empty());
    }

    fn any(chats: &[&str]) -> LandingWaitWire {
        LandingWaitWire {
            coordinator: false,
            children: false,
            wake_on: WakeOn::Any,
            ..parked(chats)
        }
    }

    #[test]
    fn an_any_cycle_with_a_movable_exit_wakes_nobody() {
        let exit = graph(&[(A, any(&[B, E])), (B, parked(&[A]))]);
        assert!(exit.rings(nothing_on_its_way).is_empty());
        assert!(exit.ring_reasons(nothing_on_its_way).is_empty());
        // A landing is an exit even if the landed chat is itself parked.
        let mut wait = any(&[B, E]);
        wait.chats[1] = WaitedChat::with_standing(E, &Standing::Landed("d".repeat(40)));
        let landed = graph(&[(A, wait), (B, parked(&[A])), (E, parked(&[B]))]);
        assert!(landed.rings(nothing_on_its_way).is_empty());
        assert!(
            graph(&[(A, any(&[B, C])), (B, parked(&[A])), (C, parked(&[A]))])
                .rings(|chat| chat == C)
                .is_empty()
        );
    }

    #[test]
    fn a_closed_any_knot_wakes_every_member() {
        let knot = graph(&[(A, any(&[B, C])), (B, any(&[A, C])), (C, parked(&[A]))]);
        assert_eq!(
            knot.rings(nothing_on_its_way),
            vec![vec![A.to_owned(), B.to_owned(), C.to_owned()]]
        );
        let reasons = knot.ring_reasons(nothing_on_its_way);
        for chat in [A, B, C] {
            assert!(reasons.keys().any(|(waiter, _)| waiter == chat));
        }
        for reason in reasons.values() {
            for member in ["aaaaaaaa", "bbbbbbbb", "cccccccc"] {
                assert!(reason.contains(member), "{reason}");
            }
            assert_eq!(&reason_text(reason), reason);
        }
    }

    #[test]
    fn a_closed_any_knot_keeps_every_wake_after_its_first_member_leaves() {
        let mut rings = WaitingRings::default();
        let knot = graph(&[(A, any(&[B, C])), (B, parked(&[A])), (C, any(&[A, B]))]);
        assert_eq!(rings.follow(&knot, nothing_on_its_way).len(), 1);
        let after_a = graph(&[(B, parked(&[A])), (C, any(&[A, B]))]);
        assert!(rings.follow(&after_a, nothing_on_its_way).is_empty());
        assert!(rings.reason(A, B).is_none());
        assert!(rings.reason(B, A).is_some());
        assert!(rings.reason(C, A).is_some());
        rings.follow(&WaitGraph::default(), nothing_on_its_way);
        assert!(rings.is_empty());
    }

    #[test]
    fn mixed_modes_need_all_dependencies_or_one_escape_as_their_mode_says() {
        let mixed = graph(&[(A, parked(&[B, E])), (B, any(&[A, C])), (C, parked(&[B]))]);
        assert_eq!(
            mixed.rings(nothing_on_its_way),
            vec![vec![A.to_owned(), B.to_owned(), C.to_owned()]]
        );
        let escape = graph(&[(A, parked(&[B, E])), (B, any(&[A, E]))]);
        assert!(escape.rings(nothing_on_its_way).is_empty());
    }

    #[test]
    fn upstream_waiters_stay_parked_but_every_linked_all_ring_wakes() {
        let upstream = graph(&[(D, parked(&[A])), (A, parked(&[B])), (B, parked(&[A]))]);
        assert_eq!(
            upstream.rings(nothing_on_its_way),
            vec![vec![A.to_owned(), B.to_owned()]]
        );
        let linked = graph(&[
            (A, parked(&[B, C])),
            (B, parked(&[A])),
            (C, parked(&[D])),
            (D, parked(&[C])),
        ]);
        assert_eq!(
            linked.rings(nothing_on_its_way),
            vec![
                vec![A.to_owned(), B.to_owned()],
                vec![C.to_owned(), D.to_owned()]
            ]
        );
    }

    #[test]
    fn an_any_waiter_feeding_a_knot_only_wakes_in_its_own_closed_component() {
        let knot = [(A, parked(&[B])), (B, parked(&[A]))];
        let exit = graph(&[knot[0].clone(), knot[1].clone(), (C, any(&[A, E]))]);
        let feeding = graph(&[knot[0].clone(), knot[1].clone(), (C, any(&[A]))]);
        let expected = vec![vec![A.to_owned(), B.to_owned()]];
        assert_eq!(exit.rings(nothing_on_its_way), expected);
        assert_eq!(feeding.rings(nothing_on_its_way), expected);
        let joined = graph(&[(A, parked(&[B, C])), (B, parked(&[A])), (C, any(&[A]))]);
        assert_eq!(
            joined.rings(nothing_on_its_way),
            vec![vec![A.to_owned(), B.to_owned(), C.to_owned()]]
        );
        // An exit to another stuck component is still an exit for this
        // component: only the independent closed knot is woken first.
        let linked = graph(&[
            (A, any(&[B, C])),
            (B, parked(&[A])),
            (C, parked(&[D])),
            (D, parked(&[C])),
        ]);
        assert_eq!(
            linked.rings(nothing_on_its_way),
            vec![vec![C.to_owned(), D.to_owned()]]
        );
    }

    #[test]
    fn an_any_wait_lends_to_every_target_and_through_every_chain() {
        let graph = graph(&[(A, any(&[B, C])), (C, any(&[D, E]))]);
        let lent = graph.lent_standings(|chat| {
            standing(
                if chat == A {
                    QueueClass::HighPriority
                } else {
                    QueueClass::Chat
                },
                Some(if chat == A { 1 } else { 5 }),
            )
        });
        for chat in [B, C, D, E] {
            assert_eq!(lent[chat], standing(QueueClass::HighPriority, Some(1)));
        }
    }

    #[test]
    fn approved_work_on_its_way_breaks_a_ring_by_itself() {
        let three = graph(&[(A, parked(&[B])), (B, parked(&[C])), (C, parked(&[A]))]);
        assert!(three.rings(|chat| chat == B).is_empty());
        assert!(three.ring_reasons(|chat| chat == B).is_empty());
    }

    /// Every link names the whole component, including members on another
    /// cycle, while an edge leaving the component gives no ring reason.
    #[test]
    fn each_link_of_a_ring_names_every_member_of_its_stuck_component() {
        let pair = graph(&[(A, parked(&[B])), (B, parked(&[A]))]);
        let reasons = pair.ring_reasons(nothing_on_its_way);
        assert_eq!(reasons.len(), 2);
        let direct = &reasons[&(A.to_owned(), B.to_owned())];
        assert_eq!(
            direct,
            "the waits form a ring: stuck behind chat aaaaaaaa, chat bbbbbbbb; Mutator woke every chat in it"
        );

        let three = graph(&[
            (A, parked(&[B, D])),
            (B, parked(&[C])),
            (C, parked(&[A])),
            (D, parked(&[E])),
        ]);
        let reasons = three.ring_reasons(nothing_on_its_way);
        assert_eq!(
            reasons.keys().cloned().collect::<Vec<_>>(),
            vec![
                (A.to_owned(), B.to_owned()),
                (B.to_owned(), C.to_owned()),
                (C.to_owned(), A.to_owned()),
            ],
            "a link out of the ring is no link of it"
        );
        assert_eq!(
            reasons[&(A.to_owned(), B.to_owned())],
            "the waits form a ring: stuck behind chat aaaaaaaa, chat bbbbbbbb, chat cccccccc; Mutator woke every chat in it"
        );
        // A shortest cycle through A and B would omit C, which is still a
        // member of the same stuck component.
        let branched = graph(&[(A, parked(&[B, C])), (B, parked(&[A])), (C, parked(&[A]))]);
        for reason in branched.ring_reasons(nothing_on_its_way).values() {
            for member in ["aaaaaaaa", "bbbbbbbb", "cccccccc"] {
                assert!(reason.contains(member), "{reason}");
            }
        }
        for reason in reasons.values() {
            assert!(reason.starts_with(RING_REASON), "{reason}");
            assert_eq!(&reason_text(reason), reason, "one bounded line");
        }
    }

    #[test]
    fn a_long_ring_names_what_fits_and_counts_the_rest() {
        let chats: Vec<String> = (0..16).map(|n| format!("{n:08x}{:024x}", n)).collect();
        let through: Vec<&str> = chats.iter().map(String::as_str).collect();
        let reason = ring_reason(&through);
        assert!(reason.len() <= MAX_STOP_REASON_BYTES, "{reason}");
        assert!(reason.contains("chat 00000000"), "{reason}");
        assert!(
            reason.contains(" more; Mutator woke every chat in it"),
            "{reason}"
        );
        assert!(!reason.ends_with('…'), "{reason}");
        let named = reason.matches("chat 0000").count();
        assert!(
            reason.contains(&format!(" and {} more", 16 - named)),
            "{reason}"
        );
    }

    /// The first chat of a ring to be woken leaves it; every other chat of it
    /// is still told, and a link is forgotten once its own chat stopped
    /// waiting on it.
    #[test]
    fn a_ring_is_remembered_until_every_chat_of_it_was_woken() {
        let mut rings = WaitingRings::default();
        let three = graph(&[(A, parked(&[B])), (B, parked(&[C])), (C, parked(&[A]))]);
        let found = rings.follow(&three, nothing_on_its_way);
        assert_eq!(found, vec![vec![A.to_owned(), B.to_owned(), C.to_owned()]]);
        assert!(rings.reason(A, B).is_some());
        assert!(
            rings.follow(&three, nothing_on_its_way).is_empty(),
            "found once"
        );

        let after_a = graph(&[(B, parked(&[C])), (C, parked(&[A]))]);
        assert!(rings.follow(&after_a, nothing_on_its_way).is_empty());
        assert!(rings.reason(A, B).is_none());
        assert!(rings.reason(B, C).is_some() && rings.reason(C, A).is_some());

        let after = graph(&[(C, parked(&[D]))]);
        rings.follow(&after, nothing_on_its_way);
        assert!(rings.is_empty());

        // A link whose chat waited for gets approved work on its way is
        // forgotten: that work can land and resume its waiter.
        rings.follow(&three, nothing_on_its_way);
        rings.follow(&three, |chat| chat == C);
        assert!(rings.reason(B, C).is_none());
        assert!(rings.reason(A, B).is_some());
    }

    #[test]
    fn an_agent_has_stopped_once_it_stood_at_rest_for_the_settling_time() {
        let settles = Duration::from_secs(180);
        let start = seeddesk_core::clock::behaviour();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut agents = AgentsAtRest::default();
        agents.follow([A, B], at(0));
        assert!(agents.resting(A) && agents.resting(B));
        assert!(!agents.stopped(A, at(179), settles));
        // Following again keeps the moment each was first seen at rest.
        agents.follow([A, B], at(100));
        assert!(agents.stopped(A, at(180), settles));
        assert!(agents.stopped(B, at(180), settles));
        assert!(!agents.stopped(C, at(1_000), settles), "never seen at rest");

        agents.follow([A], at(200));
        assert!(!agents.resting(B));
        assert!(!agents.stopped(B, at(200), settles));
        agents.follow([A, B], at(210));
        assert!(!agents.stopped(B, at(389), settles));
        assert!(agents.stopped(B, at(390), settles));
        assert!(agents.stopped(A, at(390), settles));

        agents.follow([], at(400));
        assert!(!agents.stopped(A, at(1_000), settles));
    }

    fn standing(class: QueueClass, place: Option<u32>) -> QueueStanding {
        QueueStanding { class, place }
    }

    #[test]
    fn a_chat_waited_for_takes_the_best_standing_of_the_chats_waiting_for_it() {
        let own: BTreeMap<&str, QueueStanding> = BTreeMap::from([
            (A, standing(QueueClass::Chat, Some(1))),
            (B, standing(QueueClass::HighPriority, Some(6))),
            (C, standing(QueueClass::Chat, Some(9))),
            (D, standing(QueueClass::Chat, Some(4))),
            (E, standing(QueueClass::MergeManager, None)),
        ]);
        let own = |chat: &str| own[chat];
        let chain = graph(&[(A, parked(&[C])), (B, parked(&[C])), (C, parked(&[D]))]);
        let lent = chain.lent_standings(own);
        assert_eq!(
            lent,
            BTreeMap::from([
                (C.to_owned(), standing(QueueClass::HighPriority, Some(1))),
                // D keeps its own row 4 beside C's 9, and takes row 1 and the
                // Priority class from A and B through C.
                (D.to_owned(), standing(QueueClass::HighPriority, Some(1))),
            ])
        );

        // A chat placed higher than every chat waiting for it keeps its row.
        let below = graph(&[(C, parked(&[A]))]);
        assert_eq!(
            below.lent_standings(own)[A],
            standing(QueueClass::Chat, Some(1))
        );
        // The merge manager's class is lent like a Priority mark, and a chat
        // the list does not show lends no row.
        let manager = graph(&[(E, parked(&[C]))]);
        assert_eq!(
            manager.lent_standings(own)[C],
            standing(QueueClass::MergeManager, Some(9))
        );
        // A ring lends round itself and ends.
        let ring = graph(&[(A, parked(&[C])), (C, parked(&[A]))]);
        let lent = ring.lent_standings(own);
        assert_eq!(lent[A], standing(QueueClass::Chat, Some(1)));
        assert_eq!(lent[C], standing(QueueClass::Chat, Some(1)));
        assert!(WaitGraph::default().lent_standings(own).is_empty());
    }
}

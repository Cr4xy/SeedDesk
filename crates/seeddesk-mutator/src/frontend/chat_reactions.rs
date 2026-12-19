//! Decorative sidebar row reactions via seeddesk_ui::appearance::theme/skin; suppressed under
//! reduced motion, high contrast, disabled screen effects, or Original.
//! Initial observation records baseline state without firing, so window open, transcript restore,
//! or scroll-back never replays historical reactions.

use super::*;
use crate::conversation::gate_bubble_kind;
use crate::GateBubbleKind;
use seeddesk_ui::appearance::skin::reaction as library;
use seeddesk_ui::appearance::theme::reactions::{MutatorEvent, Reaction};
use std::collections::HashMap;

/// The most reactions playing at once: a burst of gates finishing together
/// plays the newest.
const MAX_PLAYING: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Standing {
    /// Dirty-check key (message count and last item_id) used to skip re-scanning unchanged
    /// transcripts.
    messages: usize,
    last_item: Option<String>,
    /// The item of its latest finished gate verdict, and whether it passed.
    verdict: Option<(String, bool)>,
    /// The item of its latest flaky-test declaration.
    flake: Option<String>,
    landed: Option<String>,
    asks: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatReaction {
    pub(crate) chat: String,
    pub(crate) event: MutatorEvent,
    pub(crate) since: Instant,
    pub(crate) seed: u64,
}

#[derive(Debug, Default)]
pub(crate) struct ChatReactions {
    standing: HashMap<String, Standing>,
    playing: Vec<ChatReaction>,
    seeds: u64,
    /// The moment the frame being drawn is drawn at, which both of its
    /// passes measure every reaction from.
    drawn_at: Option<Instant>,
}

impl ChatReactions {
    pub(crate) fn draw_at(&mut self, at: Instant) {
        self.drawn_at = Some(at);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RowReaction {
    pub(crate) chat: String,
    pub(crate) event: MutatorEvent,
    pub(crate) reaction: Reaction,
    pub(crate) elapsed_micros: u64,
    pub(crate) seed: u64,
}

pub(crate) fn reaction_to(event: MutatorEvent) -> Option<Reaction> {
    if !library::plays() {
        return None;
    }
    seeddesk_ui::appearance::theme::with(|theme| theme.reactions.mutator.get(event).cloned())
}

pub(crate) fn stamp_word(event: MutatorEvent) -> &'static str {
    match event {
        MutatorEvent::GatePassed => "APPROVED",
        MutatorEvent::GateFailed => "REJECTED",
        MutatorEvent::Merged => "LANDED",
        MutatorEvent::Question => "QUESTION",
        MutatorEvent::Flaky => "FLAKY",
    }
}

/// Where `entry` stands now, reading its transcript again only when it
/// changed since `before`.
fn standing_of(entry: &ChatEntry, before: Option<&Standing>) -> Standing {
    let messages = &entry.chat.core.messages;
    let last_item = messages.last().and_then(|message| message.item_id.clone());
    let (verdict, flake) = match before {
        Some(before) if before.messages == messages.len() && before.last_item == last_item => {
            (before.verdict.clone(), before.flake.clone())
        }
        _ => {
            let verdict = messages.iter().rev().find_map(|message| {
                let passed = match gate_bubble_kind(message)? {
                    GateBubbleKind::Succeeded | GateBubbleKind::SucceededWithWarnings => true,
                    GateBubbleKind::Failed => false,
                    _ => return None,
                };
                Some((message.item_id.clone()?, passed))
            });
            let flake = messages.iter().rev().find_map(|message| {
                message
                    .item_id
                    .as_deref()
                    .filter(|item| {
                        item.starts_with(crate::flake_declaration::FLAKE_CLAIM_ITEM_PREFIX)
                    })
                    .map(str::to_owned)
            });
            (verdict, flake)
        }
    };
    Standing {
        messages: messages.len(),
        last_item,
        verdict,
        flake,
        landed: entry.chat.merged.clone(),
        asks: entry
            .shared
            .questions
            .iter()
            .any(crate::questions::QuestionCard::waits_for_person),
    }
}

fn happened(before: &Standing, now: &Standing) -> Vec<MutatorEvent> {
    let mut events = Vec::new();
    if let Some((item, passed)) = &now.verdict {
        if before.verdict.as_ref().map(|(seen, _)| seen) != Some(item) {
            events.push(if *passed {
                MutatorEvent::GatePassed
            } else {
                MutatorEvent::GateFailed
            });
        }
    }
    if now.landed.is_some() && now.landed != before.landed {
        events.push(MutatorEvent::Merged);
    }
    if now.asks && !before.asks {
        events.push(MutatorEvent::Question);
    }
    if now.flake.is_some() && now.flake != before.flake {
        events.push(MutatorEvent::Flaky);
    }
    events
}

impl Mutator {
    /// Updates chat standings, starts/expires reactions, and requests redraws while active plus one
    /// final redraw as the last reaction ends so no artifact remains.
    pub(super) fn react_to_chats(&mut self) {
        let _appearance = self.card_appearance();
        let now = seeddesk_core::clock::behaviour();
        let reactions = &mut self.chat_reactions;
        // Skip scanning when the theme has no reactions and clear standing so enabling a reactive
        // theme later baselines fresh instead of diffing stale state.
        let reacts = library::plays()
            && seeddesk_ui::appearance::theme::with(|theme| !theme.reactions.mutator.is_empty());
        if !reacts {
            reactions.standing.clear();
            if !reactions.playing.is_empty() {
                reactions.playing.clear();
                self.invalidate_presentation();
            }
            return;
        }
        let mut known = HashMap::with_capacity(self.chats.len());
        for entry in &self.chats {
            let identity = entry.identity().to_owned();
            let before = reactions.standing.remove(&identity);
            let standing = standing_of(entry, before.as_ref());
            if let Some(before) = &before {
                for event in happened(before, &standing) {
                    if reaction_to(event).is_some() {
                        reactions.seeds = reactions.seeds.wrapping_add(1);
                        reactions.playing.push(ChatReaction {
                            chat: identity.clone(),
                            event,
                            since: now,
                            seed: reactions.seeds,
                        });
                    }
                }
            }
            known.insert(identity, standing);
        }
        reactions.standing = known;
        let before = reactions.playing.len();
        reactions.playing.retain(|playing| {
            reaction_to(playing.event).is_some_and(|reaction| {
                library::playing(
                    &reaction,
                    duration_micros(now.saturating_duration_since(playing.since)),
                )
            })
        });
        let excess = reactions.playing.len().saturating_sub(MAX_PLAYING);
        reactions.playing.drain(..excess);
        if !reactions.playing.is_empty() || reactions.playing.len() != before {
            self.invalidate_presentation();
        }
    }

    pub(super) fn chat_reaction_playing(&self) -> bool {
        !self.chat_reactions.playing.is_empty()
    }

    pub(super) fn chat_reaction_frame(&self) -> Vec<RowReaction> {
        let reactions = &self.chat_reactions;
        let Some(at) = reactions.drawn_at else {
            return Vec::new();
        };
        reactions
            .playing
            .iter()
            .filter_map(|playing| {
                let reaction = reaction_to(playing.event)?;
                let elapsed_micros = duration_micros(at.saturating_duration_since(playing.since));
                library::playing(&reaction, elapsed_micros).then(|| RowReaction {
                    chat: playing.chat.clone(),
                    event: playing.event,
                    reaction,
                    elapsed_micros,
                    seed: playing.seed,
                })
            })
            .collect()
    }
}

pub(crate) fn duration_micros(span: Duration) -> u64 {
    u64::try_from(span.as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standing(verdict: Option<(&str, bool)>, landed: Option<&str>, asks: bool) -> Standing {
        Standing {
            verdict: verdict.map(|(item, passed)| (item.to_owned(), passed)),
            landed: landed.map(str::to_owned),
            asks,
            ..Standing::default()
        }
    }

    #[test]
    fn a_chat_reacts_only_to_what_changed_since_it_was_last_seen() {
        let before = standing(Some(("gate-a", true)), None, false);
        assert!(happened(&before, &before).is_empty());
        assert_eq!(
            happened(&before, &standing(Some(("gate-b", false)), None, false)),
            [MutatorEvent::GateFailed]
        );
        assert_eq!(
            happened(
                &before,
                &standing(Some(("gate-b", true)), Some("abc"), true)
            ),
            [
                MutatorEvent::GatePassed,
                MutatorEvent::Merged,
                MutatorEvent::Question
            ]
        );
        // A question answered, or a landing forgotten, plays nothing.
        assert!(happened(
            &standing(Some(("gate-a", true)), Some("abc"), true),
            &standing(Some(("gate-a", true)), None, false)
        )
        .is_empty());
    }

    #[test]
    fn a_flaky_test_declared_is_reacted_to_once() {
        let before = Standing::default();
        let declared = Standing {
            flake: Some("seeddesk-flake-claim:1".to_owned()),
            ..Standing::default()
        };
        assert_eq!(happened(&before, &declared), [MutatorEvent::Flaky]);
        assert!(happened(&declared, &declared).is_empty());
    }
}

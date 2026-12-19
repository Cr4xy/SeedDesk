//! Builds the open chat's plan card from store records (Finish steps from gate/offer/report facts,
//! never agent claims). Because Mutator::transcript_top queries the card many times per frame and
//! hit-test, Mutator::hold_plan_card caches one build per pass via a single crate::plan_bound_chats
//! walk.

use super::*;
use crate::plan::finish::{EarlierFact, FinishFacts, FlakeFact, GateFact, OfferFact, ReportFact};
use crate::plan::ChildView;
use crate::{
    chat_child_view, plan_bound_chats, plan_card, plan_card_capacity, plan_card_hover_text,
    plan_card_lines, plan_card_press, plan_card_selected_text, plan_card_text_position, CardChild,
    PlanCard, PlanCardChrome, PlanCardLine, PlanCardOptions, PlanCardPress, PlanCardRow,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

pub(super) fn plan_clock(at_unix_ms: u64) -> String {
    match (
        crate::local_civil_time(at_unix_ms),
        crate::local_civil_time(crate::now_unix_ms()),
    ) {
        (Some(at), Some(now)) => crate::message_time_label(at, now),
        _ => "at an unknown time".to_owned(),
    }
}

/// Builds a bound child chat's view from chats; when with_plan is true, its own bound children are
/// read without their plans so no reading walks a whole tree.
pub(super) fn plan_child_view(
    chats: &HashMap<&str, &ChatEntry>,
    identity: &str,
    with_plan: bool,
) -> Option<ChildView> {
    let entry = chats.get(identity)?;
    let plan = with_plan
        .then_some(entry.chat.plan.as_ref())
        .flatten()
        .map(|plan| plan.summary(&|grandchild| plan_child_view(chats, grandchild, false)));
    Some(chat_child_view(entry, plan))
}

#[derive(Default)]
pub(crate) struct PlanCardHold {
    holders: Cell<usize>,
    card: RefCell<Option<Option<PlanCard>>>,
    pub(crate) builds: Cell<u64>,
}

/// RAII guard for a read pass (hit-test, hover, or frame paint) that builds the plan card at most
/// once; borrowing &Mutator prevents state changes until the last holder drops and clears the card.
pub(super) struct HeldPlanCard<'a> {
    mutator: &'a Mutator,
}

impl Drop for HeldPlanCard<'_> {
    fn drop(&mut self) {
        let hold = &self.mutator.plan_card_hold;
        let holders = hold.holders.get().saturating_sub(1);
        hold.holders.set(holders);
        if holders == 0 {
            hold.card.take();
        }
    }
}

impl Mutator {
    pub(super) fn hold_plan_card(&self) -> HeldPlanCard<'_> {
        let hold = &self.plan_card_hold;
        hold.holders.set(hold.holders.get().saturating_add(1));
        HeldPlanCard { mutator: self }
    }

    fn read_plan_card<T>(&self, read: impl FnOnce(Option<&PlanCard>) -> T) -> T {
        let hold = &self.plan_card_hold;
        if hold.holders.get() == 0 {
            return read(self.build_plan_card().as_ref());
        }
        if hold.card.borrow().is_none() {
            let card = self.build_plan_card();
            *hold.card.borrow_mut() = Some(card);
        }
        read(hold.card.borrow().as_ref().and_then(Option::as_ref))
    }

    pub(super) fn plan_finish_facts(&self, entry: &ChatEntry) -> FinishFacts {
        let shared = &entry.shared;
        let flake_gate = shared.flake_gate.as_ref().map(|gate| {
            if gate.running.is_some() {
                FlakeFact::Running
            } else if gate.remaining() > 0 {
                FlakeFact::Owed {
                    remaining: gate.remaining(),
                }
            } else {
                FlakeFact::Satisfied
            }
        });
        // Only a live host's word that its gate runs is taken, as everywhere
        // else this window shows a running gate.
        let gate = match entry
            .live_build_progress()
            .filter(|progress| progress.authoritative)
        {
            Some(progress) => GateFact::Running {
                finished: progress.jobs.map(|jobs| {
                    let finished = jobs.passed + jobs.proven + jobs.failed;
                    (finished, finished + jobs.running + jobs.pending)
                }),
            },
            None => GateFact::NotYet,
        };
        match &entry.chat.child {
            Some(setting) => {
                let report = match &entry.chat.child_report {
                    None => ReportFact::Nothing,
                    Some(report) if report.is_findings_only() => ReportFact::Reviewed,
                    Some(report) => match report.commit.as_ref() {
                        Some(commit) if report.is_integrated(setting) => ReportFact::Merged {
                            commit: commit.clone(),
                        },
                        Some(commit) => ReportFact::Reported {
                            commit: commit.clone(),
                            current: *commit == shared.workspace_head_oid,
                        },
                        None => ReportFact::Nothing,
                    },
                };
                let gate = match (&gate, &entry.chat.child_report) {
                    (GateFact::NotYet, Some(report))
                        if report.accepted
                            && report.commit.as_deref()
                                == Some(shared.workspace_head_oid.as_str()) =>
                    {
                        GateFact::Accepted
                    }
                    _ => gate,
                };
                FinishFacts::Child {
                    gate_mode: setting.gate_mode,
                    flake_gate,
                    gate,
                    report,
                }
            }
            None => {
                let (offer, earlier) = self.plan_root_offer(entry, &gate);
                // Only the host's word about this exact commit says its gate
                // accepted it; the offer, a manager holding it and its landing
                // stand for that word while no host gives it.
                let gate = match gate {
                    GateFact::NotYet if shared.build_ready => GateFact::Accepted,
                    gate => gate,
                };
                FinishFacts::Root {
                    flake_gate,
                    gate,
                    offer,
                    earlier,
                }
            }
        }
    }

    /// Match offers only by exact commit OIDs; chat-level manager/landing records belong to
    /// EarlierFact.
    fn plan_root_offer(
        &self,
        entry: &ChatEntry,
        gate: &GateFact,
    ) -> (OfferFact, Option<EarlierFact>) {
        let shared = &entry.shared;
        let identity = entry.identity();
        let head = shared.workspace_head_oid.as_str();
        let app_heads = shared.workspace_app_heads.as_slice();
        let snapshot = self.merge_manager_model.snapshot.as_deref();
        let offered = entry
            .candidate_action()
            .or_else(|| entry.unreviewed_candidate_action())
            .filter(|action| *action != CandidateAction::CancelMerge);
        let landed_marker = entry.chat.merged.as_deref().filter(|landed| {
            head.is_empty()
                || !(matches!(gate, GateFact::Running { .. })
                    || offered.is_some()
                    || snapshot.is_some_and(|snapshot| {
                        crate::chat_landing_carried_other_revision(
                            snapshot, identity, landed, head, app_heads,
                        )
                    }))
        });
        let exact = snapshot.map_or(crate::RevisionAtManager::Absent, |snapshot| {
            crate::chat_revision_at_manager(snapshot, identity, head, app_heads)
        });
        let offer = match (exact, landed_marker) {
            (crate::RevisionAtManager::Landed { canonical_oid }, _) => OfferFact::Landed {
                commit: canonical_oid,
            },
            (crate::RevisionAtManager::Held, _) => OfferFact::WithManager,
            (crate::RevisionAtManager::Absent, Some(landed)) => OfferFact::Landed {
                commit: landed.to_owned(),
            },
            (crate::RevisionAtManager::Absent, None) => match offered {
                Some(action) => OfferFact::Offered {
                    press: action.label().to_owned(),
                },
                None => OfferFact::Nothing,
            },
        };
        let earlier = match offer {
            OfferFact::Landed { .. } => None,
            OfferFact::WithManager => entry
                .chat
                .merged
                .clone()
                .map(|commit| EarlierFact::Landed { commit }),
            // Only the chat's own proposal is a version of its work; a repair
            // it carries for the manager is offered as a press of its own.
            OfferFact::Nothing | OfferFact::Offered { .. } => {
                if snapshot.is_some_and(|snapshot| crate::chat_has_queued_merge(snapshot, identity))
                {
                    Some(EarlierFact::WithManager)
                } else {
                    entry
                        .chat
                        .merged
                        .clone()
                        .map(|commit| EarlierFact::Landed { commit })
                }
            }
        };
        (offer, earlier)
    }

    pub(crate) fn plan_card(&self) -> Option<PlanCard> {
        self.read_plan_card(|card| card.cloned())
    }

    fn build_plan_card(&self) -> Option<PlanCard> {
        if self.content_panel_open() || self.multi_selection_shown() {
            return None;
        }
        let entry = self.active_entry()?;
        let plan = entry
            .chat
            .plan
            .as_ref()
            .filter(|plan| !plan.sections.is_empty())?;
        let hold = &self.plan_card_hold;
        hold.builds.set(hold.builds.get().wrapping_add(1));
        let chats = plan_bound_chats(&|identity| self.chats.by_identity(identity), plan, 2);
        let child = |identity: &str| {
            Some(CardChild {
                view: plan_child_view(&chats, identity, true)?,
                label: chats.get(identity)?.chat.title(),
            })
        };
        let room = i32::try_from(self.height)
            .unwrap_or(i32::MAX)
            .saturating_sub(self.content_top());
        let finish = crate::plan_finish_display_steps(&self.plan_finish_facts(entry));
        Some(plan_card(
            plan,
            &child,
            finish,
            &plan_clock,
            PlanCardOptions {
                folded: entry.chat.plan_folded,
                capacity: plan_card_capacity(room, true),
                sections: &entry.chat.plan_sections,
                marks_since: entry.chat.plan_marks_since,
            },
        ))
    }

    pub(crate) fn plan_band(&self) -> i32 {
        self.read_plan_card(|card| card.map_or(0, PlanCard::band))
    }

    pub(super) fn find_bar_top(&self) -> i32 {
        self.content_top().saturating_add(self.plan_band())
    }

    pub(super) fn plan_card_fold_control(&self) -> Option<BandControl> {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let header = self.read_plan_card(|card| {
            Some(card?.header(self.sidebar_width, width, self.content_top()))
        })?;
        Some(BandControl {
            drawn: header,
            shown: header,
        })
    }

    pub(super) fn plan_card_fold_at(&self, position: (f64, f64)) -> bool {
        let (x, y) = position;
        x.is_finite()
            && y.is_finite()
            && self
                .plan_card_fold_control()
                .is_some_and(|control| control.shown.contains(x, y))
    }

    /// Fold the open chat's plan card to its header, or unfold it. Only
    /// this window's view changes: the plan and every other window stay.
    pub(super) fn toggle_plan_card(&mut self) {
        if let Some(index) = self.active_chat {
            let chat = &mut self.chats[index].chat;
            chat.plan_folded = !chat.plan_folded;
            chat.invalidate_geometry();
            chat.selection = None;
            chat.plan_selection = None;
            self.frames.invalidate();
        }
    }

    pub(super) fn plan_card_lines_now(&self) -> Vec<PlanCardLine> {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        self.read_plan_card(|card| {
            card.map(|card| {
                plan_card_lines(
                    &self.font,
                    card,
                    self.sidebar_width,
                    width,
                    self.content_top(),
                )
            })
        })
        .unwrap_or_default()
    }

    pub(super) fn plan_card_target(&self, position: (f64, f64)) -> Option<ClickTarget> {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.read_plan_card(|card| {
            let card = card.filter(|card| !card.folded)?;
            let top = self.content_top();
            let area = card.area(self.sidebar_width, width, top);
            if !area.contains(x, y) || card.header(self.sidebar_width, width, top).contains(x, y) {
                return None;
            }
            let lines = plan_card_lines(&self.font, card, self.sidebar_width, width, top);
            Some(match plan_card_press(card, &lines, position) {
                Some(PlanCardPress::Chat(row)) => ClickTarget::PlanCardChat(row),
                Some(PlanCardPress::Section(row) | PlanCardPress::Item(row)) => {
                    ClickTarget::PlanCardRow(row)
                }
                Some(PlanCardPress::More) => ClickTarget::PlanCardRow(card.rows.len() - 1),
                None => ClickTarget::PlanCardText,
            })
        })
    }

    pub(super) fn plan_card_chrome(&self) -> PlanCardChrome {
        let position = self.pointer_position;
        let header_hovered = position.is_some_and(|position| self.plan_card_fold_at(position));
        let (hovered_row, link_hovered) = match self.hovered.plan_card {
            Some(ClickTarget::PlanCardRow(row)) => (Some(row), false),
            Some(ClickTarget::PlanCardChat(row)) => (Some(row), true),
            _ => (None, false),
        };
        PlanCardChrome {
            header_hovered,
            hovered_row,
            link_hovered,
            selection: self
                .active_chat
                .and_then(|index| self.chats[index].chat.plan_selection),
        }
    }

    pub(super) fn plan_card_hover_card(&self) -> Option<(Area, String, Vec<String>)> {
        if self.pointer_drag.is_some() {
            return None;
        }
        let row = match self.hovered.plan_card? {
            ClickTarget::PlanCardRow(row) | ClickTarget::PlanCardChat(row) => row,
            _ => return None,
        };
        let lines = self.plan_card_lines_now();
        let (heading, detail) =
            self.read_plan_card(|card| plan_card_hover_text(card?, &lines, row))?;
        let (area, wrapped) = crate::hover_detail_card_layout(
            &self.font,
            self.width,
            self.height,
            &detail,
            lines.get(row)?.area,
        );
        Some((area, heading, wrapped))
    }

    pub(super) fn begin_plan_card_selection(
        &mut self,
        position: (f64, f64),
        press: Option<PlanCardPress>,
    ) {
        let lines = self.plan_card_lines_now();
        let position = self.question_logical_position(position);
        let at = plan_card_text_position(&self.font, &lines, position);
        let Some(index) = self.active_chat else {
            return;
        };
        // At most one selection stands at a time, a question card's own
        // included.
        if let Some(panel) = self.active_question_panel_mut() {
            panel.selection = None;
            panel.field_mut().input.collapse_selection();
        }
        let chat = &mut self.chats[index].chat;
        chat.selection = None;
        chat.input.collapse_selection();
        chat.plan_selection = at.map(LineSelection::begin);
        self.worktree_path_selection = None;
        self.pointer_drag = Some(DragTarget::PlanCardText(press));
        self.frames.invalidate();
    }

    pub(super) fn plan_card_press_of(&self, target: ClickTarget) -> Option<PlanCardPress> {
        self.read_plan_card(|card| {
            let card = card?;
            match target {
                ClickTarget::PlanCardChat(row) => Some(PlanCardPress::Chat(row)),
                ClickTarget::PlanCardRow(row) => match card.rows.get(row)? {
                    PlanCardRow::Section { .. } => Some(PlanCardPress::Section(row)),
                    PlanCardRow::Item { .. } => Some(PlanCardPress::Item(row)),
                    PlanCardRow::More { .. } => Some(PlanCardPress::More),
                },
                _ => None,
            }
        })
    }

    pub(super) fn drag_plan_card_selection(&mut self, position: (f64, f64)) {
        let lines = self.plan_card_lines_now();
        let position = self.question_logical_position(position);
        let Some(at) = plan_card_text_position(&self.font, &lines, position) else {
            return;
        };
        let Some(index) = self.active_chat else {
            return;
        };
        if let Some(selection) = self.chats[index].chat.plan_selection.as_mut() {
            if selection.drag_to(at) {
                self.frames.invalidate();
            }
        }
    }

    /// End a press on the card: one that swept nothing is the click on the
    /// row it landed on.
    pub(super) fn end_plan_card_selection(&mut self, press: Option<PlanCardPress>, released: bool) {
        let swept = self.active_chat.is_some_and(|index| {
            self.chats[index]
                .chat
                .plan_selection
                .is_some_and(|selection| !selection.is_empty())
        });
        if swept || !released {
            return;
        }
        if let Some(index) = self.active_chat {
            self.chats[index].chat.plan_selection = None;
        }
        if let Some(press) = press {
            self.press_plan_card(press);
        }
    }

    pub(super) fn press_plan_card(&mut self, press: PlanCardPress) {
        let Some(card) = self.plan_card() else {
            return;
        };
        match press {
            PlanCardPress::Section(row) => {
                if let Some(PlanCardRow::Section { id, folded, .. }) = card.rows.get(row) {
                    self.choose_plan_section(id.clone(), *folded);
                }
            }
            PlanCardPress::Item(row) => {
                if let Some(PlanCardRow::Item { id, .. }) = card.rows.get(row) {
                    self.open_plan_view(Some(id.clone()));
                }
            }
            PlanCardPress::Chat(row) => {
                if let Some(PlanCardRow::Item {
                    child: Some(identity),
                    ..
                }) = card.rows.get(row)
                {
                    if let Err(error) = self.select_linked_chat(identity) {
                        self.notice = Some(Notice::raw(error.to_string()));
                        self.frames.invalidate();
                    }
                }
            }
            PlanCardPress::More => self.open_plan_view(None),
        }
    }

    /// List section `id`'s items on the open chat's card, or fold them away,
    /// in this window alone.
    pub(super) fn choose_plan_section(&mut self, id: String, open: bool) {
        if let Some(index) = self.active_chat {
            let chat = &mut self.chats[index].chat;
            chat.plan_sections.insert(id, open);
            chat.invalidate_geometry();
            chat.selection = None;
            chat.plan_selection = None;
            self.frames.invalidate();
        }
    }

    pub(super) fn plan_card_selection_text(&self) -> Option<Result<String>> {
        let index = self.active_chat?;
        let selection = self.chats[index]
            .chat
            .plan_selection
            .filter(|selection| !selection.is_empty())?;
        let lines = self.plan_card_lines_now();
        Some(plan_card_selected_text(&lines, selection))
    }
}

impl Mutator {
    pub(super) fn read_plan_card_area(&self, width: i32) -> Option<Area> {
        self.read_plan_card(|card| Some(card?.area(self.sidebar_width, width, self.content_top())))
    }
}

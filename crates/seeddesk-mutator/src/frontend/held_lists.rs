//! Lists that other work changes while the person uses them. Each keeps its
//! rows where they are while the pointer is on it or a press is held, and takes
//! what arrived meanwhile once both have ended. What a list is drawn from is
//! never held back: only its rows wait.

use super::state::{ChatRowPart, SearchResultPart};
use super::*;
use crate::{ChatSearchAction, HeldManagerRows, ManagerBanner, ReleaseGateAction};

#[derive(Default)]
pub(super) struct HeldLists {
    pub(super) manager: Option<HeldManagerRows>,
    /// Chats whose removal waits for the pointer to leave their rows. A row
    /// kept this way answers no press.
    pub(super) removed_chats: BTreeSet<String>,
}

impl Mutator {
    fn press_is_held(&self) -> bool {
        self.buttons.armed().is_some() || self.pointer_drag.is_some()
    }

    /// Whether the pointer is on the content page, or a press that began
    /// there is still held.
    fn content_page_in_use(&self) -> bool {
        self.press_is_held()
            || self.pointer_position.is_some_and(|(x, y)| {
                x >= f64::from(self.sidebar_width) && y >= f64::from(self.content_top())
            })
    }

    fn manager_list_in_use(&self) -> bool {
        self.manager_open && self.manager_detail.is_none() && self.content_page_in_use()
    }

    fn sidebar_in_use(&self) -> bool {
        // Until the first reading of the store ends the list is still being
        // filled in, which nobody aims at.
        self.chat_catalog_pass.finished_once()
            && self.vm_screen_window.is_none()
            && (matches!(self.pointer_drag, Some(DragTarget::ChatRow(_)))
                || self.pointer_position.is_some_and(|(x, y)| {
                    x >= 0.0 && x < f64::from(self.sidebar_width) && y >= 0.0
                }))
    }

    /// Take what arrived for every list the person has let go of.
    pub(super) fn settle_held_lists(&mut self) {
        if self.readiness.held.manager.is_some() && !self.manager_list_in_use() {
            self.readiness.held.manager = None;
            self.clamp_manager_scroll();
            self.frames.invalidate();
        }
        if (self.chats.sidebar_is_held() || !self.readiness.held.removed_chats.is_empty())
            && !self.sidebar_in_use()
        {
            self.release_held_sidebar();
        }
        self.settle_held_release_gate();
    }

    /// Called before the manager's feed changes the entries.
    pub(super) fn hold_manager_rows(&mut self) {
        if self.readiness.held.manager.is_none() && self.manager_list_in_use() {
            self.readiness.held.manager = Some(HeldManagerRows::of(&self.merge_manager_model));
        }
    }

    pub(super) fn manager_row_count(&self) -> usize {
        crate::manager_row_count(
            &self.merge_manager_model,
            self.readiness.held.manager.as_ref(),
        )
    }

    /// The entry the list shows in `row`, counted from the first on screen.
    pub(super) fn manager_row(&self, row: usize) -> Option<&crate::ManagerEntry> {
        crate::manager_rows(
            &self.merge_manager_model,
            self.readiness.held.manager.as_ref(),
        )
        .get(self.manager_scroll.saturating_add(row))
        .copied()
        .flatten()
    }

    pub(super) fn shown_manager_banner(&self) -> Option<ManagerBanner> {
        crate::shown_manager_banner(
            &self.merge_manager_model,
            self.readiness.held.manager.as_ref(),
        )
    }

    pub(super) fn manager_card_stands(&self) -> bool {
        crate::manager_card_stands(
            &self.merge_manager_model,
            self.readiness.held.manager.as_ref(),
        )
    }

    pub(super) fn clamp_manager_scroll(&mut self) {
        self.manager_scroll = self
            .manager_scroll
            .min(self.manager_row_count().saturating_sub(1));
    }

    /// Make a change to the chat list that the person did not ask for. While
    /// they use the sidebar its rows stay as they were; a change of their own
    /// shows at once and brings what waited with it.
    pub(super) fn change_sidebar_unasked<R>(&mut self, change: impl FnOnce(&mut Self) -> R) -> R {
        let holds = self.sidebar_in_use()
            && self
                .chats
                .begin_unasked_change(self.archive_open, self.archive_workspaces_only);
        let result = change(self);
        if holds {
            self.chats
                .end_unasked_change(self.archive_open, self.archive_workspaces_only);
        }
        result
    }

    /// Whether the chat at `index` is deleted and only its row still stands.
    pub(super) fn chat_is_gone(&self, index: usize) -> bool {
        self.chats
            .get(index)
            .is_some_and(|entry| self.readiness.held.removed_chats.contains(entry.identity()))
    }

    /// Show the chat list as it is now, with the row at the top of the view
    /// kept there.
    pub(super) fn release_held_sidebar(&mut self) {
        let anchor = self.sidebar_scroll_anchor();
        self.chats.release_sidebar();
        for identity in std::mem::take(&mut self.readiness.held.removed_chats) {
            self.remove_chat_entry_by_identity(&identity);
        }
        self.restore_sidebar_scroll(anchor);
        self.frames.invalidate();
    }

    /// Name what a press at `target` is on by its identity, so it stays on
    /// that wherever its list moves it.
    pub(super) fn named_press(&self, target: ClickTarget) -> PressKey {
        let named = match target {
            ClickTarget::ManagerEvent(row) => self
                .manager_row(row)
                .map(|entry| PressKey::ManagerEvent(entry.key)),
            ClickTarget::ChatSearch(action) => self.search_result_key(action),
            ClickTarget::ReleaseGate(action) => self.release_gate_layout().and_then(|layout| {
                Some(PressKey::ReleaseGate(
                    action.at(0),
                    layout.subject(action)?.to_owned(),
                ))
            }),
            _ => None,
        };
        named.unwrap_or_else(|| PressKey::of(target, &self.chats))
    }

    /// Where what was pressed stands now; `None` once it is gone.
    pub(super) fn pressed_target(&self, key: &PressKey) -> Option<ClickTarget> {
        match key {
            PressKey::Target(_) => key.target(&self.chats),
            PressKey::ChatRow(part, identity) => {
                let archived = self.chats.by_identity(identity)?.chat.archived;
                let offered = match part {
                    ChatRowPart::Row => true,
                    ChatRowPart::Archive => !archived,
                    ChatRowPart::Unarchive => archived,
                };
                (offered && !self.readiness.held.removed_chats.contains(identity))
                    .then(|| key.target(&self.chats))
                    .flatten()
            }
            PressKey::ManagerEvent(entry) => crate::manager_rows(
                &self.merge_manager_model,
                self.readiness.held.manager.as_ref(),
            )
            .iter()
            .position(|row| row.is_some_and(|row| row.key == *entry))?
            .checked_sub(self.manager_scroll)
            .map(ClickTarget::ManagerEvent),
            PressKey::SearchResult(identity, part) => self
                .search_result_at(identity, *part)
                .map(ClickTarget::ChatSearch),
            PressKey::ReleaseGate(action, subject) => self
                .release_gate_layout()?
                .action_on(*action, subject)
                .map(ClickTarget::ReleaseGate),
        }
    }

    fn search_result_key(&self, action: ChatSearchAction) -> Option<PressKey> {
        let panel = self.chat_search.as_ref()?;
        let (listed, part) = match action {
            ChatSearchAction::Chat(listed) => (listed, SearchResultPart::Heading),
            ChatSearchAction::Snippet(listed, row) => {
                let (entry, hit) = panel.result(listed)?;
                let part = match entry.quote_row(hit, row) {
                    Some(quote) => SearchResultPart::Quote(quote.ordinal, quote.byte),
                    None => SearchResultPart::Name,
                };
                (listed, part)
            }
            ChatSearchAction::Strip(listed, bin) => {
                let (_, hit) = panel.result(listed)?;
                let first = hit.strip.get(bin)?.first?;
                (listed, SearchResultPart::Strip(first))
            }
            _ => return None,
        };
        let (_, hit) = panel.result(listed)?;
        Some(PressKey::SearchResult(hit.identity.clone(), part))
    }

    fn search_result_at(&self, identity: &str, part: SearchResultPart) -> Option<ChatSearchAction> {
        let panel = self.chat_search.as_ref()?;
        let listed = (0..panel.listed.len()).find(|&listed| {
            panel
                .result(listed)
                .is_some_and(|(_, hit)| hit.identity == identity)
        })?;
        let (entry, hit) = panel.result(listed)?;
        Some(match part {
            SearchResultPart::Heading => ChatSearchAction::Chat(listed),
            SearchResultPart::Name => {
                let named = entry.worktree_row(0).is_some() || entry.title_row(hit, 0).is_some();
                return named.then_some(ChatSearchAction::Snippet(listed, 0));
            }
            SearchResultPart::Quote(ordinal, byte) => {
                let row = (0..entry.rows(hit)).find(|&row| {
                    entry
                        .quote_row(hit, row)
                        .is_some_and(|quote| (quote.ordinal, quote.byte) == (ordinal, byte))
                })?;
                ChatSearchAction::Snippet(listed, row)
            }
            SearchResultPart::Strip(first) => {
                let bin = hit.strip.iter().position(|bin| bin.first == Some(first))?;
                ChatSearchAction::Strip(listed, bin)
            }
        })
    }

    /// Whether results still arriving have to wait: a press must land on what
    /// it was aimed at. A resting pointer holds nothing back, because the
    /// person asked for these results by typing.
    pub(super) fn chat_search_waits(&self) -> bool {
        self.press_is_held()
    }

    /// Whether the Release Gate page is being used, and whether by a press.
    pub(super) fn release_gate_use(&self) -> (bool, bool) {
        let open = self.release_gate_open;
        (
            open && self.content_page_in_use(),
            open && self.press_is_held(),
        )
    }
}

/// Everything on the Release Gate page that answers a press, with what it acts
/// on and where it stands.
pub(super) type ReleaseGateTargets = (
    Vec<(ReleaseGateAction, String, Area, String)>,
    Vec<(ReleaseGateAction, bool)>,
);

pub(super) fn release_gate_targets(layout: &crate::ReleaseGateLayout) -> ReleaseGateTargets {
    (
        layout
            .buttons
            .iter()
            .map(|(action, area, label)| {
                let subject = layout.subject(*action).unwrap_or_default().to_owned();
                (*action, subject, *area, label.clone())
            })
            .collect(),
        layout
            .switches
            .iter()
            .map(|(action, _, on)| (*action, *on))
            .collect(),
    )
}

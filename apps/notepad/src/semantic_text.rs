//! Semantic text belongs to the exact live document, never a copied inventory.
use super::*;
use seeddesk_app_window::accessibility::{
    Action, TextAnswer, TextError, TextQuery, TextUpdate, WindowSnapshot,
};

#[derive(Default)]
pub(super) struct Access {
    enabled: bool,
    advertised: Vec<String>,
}

fn set_tab_text_access(tab: &mut Tab, enabled: bool) {
    tab.document.enable_text_access(enabled);
    if let Some(view) = &mut tab.comparison {
        view.left.enable_text_access(enabled);
    }
}

impl App {
    fn active_ready_tab(&self) -> Option<&Tab> {
        self.active_tab()
            .filter(|tab| tab.content_state == ContentState::Ready && !tab.rendering())
    }

    pub fn semantic_text_enabled(&mut self, enabled: bool) {
        self.semantic_text.enabled = enabled;
        self.semantic_text.advertised.clear();
        for tab in &mut self.tabs {
            set_tab_text_access(tab, false);
        }
    }
    /// Whether a screen reader is being told about this window.
    pub fn reader_listens(&self) -> bool {
        self.semantic_text.enabled
    }
    pub fn semantic_text_inventory(
        &self,
        layout: &crate::view::Layout,
        inventory: &mut seeddesk_app_ui::inventory::Inventory,
    ) {
        let Some(tab) = self.active_ready_tab() else {
            return;
        };
        for node in &mut inventory.nodes {
            if node.role != "text-area" {
                continue;
            }
            let same = |area: seeddesk_app_drawing::geom::Rect| {
                node.is_device_rect(area.x, area.y, area.width, area.height, self.scale.max(1))
            };
            if same(layout.text) {
                node.control_id = Some(tab.document.text_control_id());
            } else if let (Some(view), Some(panes)) = (&tab.comparison, layout.comparison) {
                if same(panes.left_text) {
                    node.control_id = Some(view.left.text_control_id());
                }
            }
        }
        inventory.bound();
    }
    pub fn semantic_text_snapshot(&mut self, snapshot: &mut WindowSnapshot) {
        self.semantic_text.advertised.clear();
        if !self.semantic_text.enabled {
            return;
        }
        let active = self.active;
        let visible = !self.print.active();
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let live = visible
                && index == active
                && tab.content_state == ContentState::Ready
                && !tab.rendering();
            set_tab_text_access(tab, live);
        }
        let blocked = self
            .active_tab()
            .is_some_and(|tab| self.local_note_deletion_blocks(&tab.record.id));
        let editable = !self.active_tab().is_some_and(|tab| tab.snapshot.is_some())
            && visible
            && !blocked
            && self.modal.is_none()
            && !self.spelling_panel_open()
            && !self.choosing();
        let Some(tab) = self
            .tabs
            .get_mut(active)
            .filter(|tab| tab.content_state == ContentState::Ready && !tab.rendering())
        else {
            return;
        };
        let advertised = &mut self.semantic_text.advertised;
        let mut advertise = |document: &Document, editable: bool| {
            let id = document.text_control_id();
            if let Some(state) = document.text_state(editable) {
                if snapshot.owner_text(&id, state) {
                    advertised.push(id);
                }
            }
        };
        advertise(&tab.document, editable);
        if let Some(view) = &tab.comparison {
            advertise(&view.left, false);
        }
    }
    pub fn semantic_text_updates(&mut self) -> Vec<TextUpdate> {
        let mut result = Vec::new();
        if !self.semantic_text.enabled {
            return result;
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let advertised = &self.semantic_text.advertised;
            let mut take = |document: &mut Document| {
                if advertised.contains(&document.text_control_id()) {
                    if let Some(update) = document.take_text_update() {
                        result.push(update);
                    }
                }
            };
            take(&mut tab.document);
            if let Some(view) = &mut tab.comparison {
                take(&mut view.left);
            }
        }
        result
    }
    pub fn semantic_text_query(
        &self,
        id: &str,
        query: &TextQuery,
    ) -> Result<TextAnswer, TextError> {
        if !self.semantic_text.enabled
            || self.print.active()
            || !self
                .semantic_text
                .advertised
                .iter()
                .any(|owner| owner == id)
        {
            return Err(TextError::Unavailable);
        }
        let tab = self.active_ready_tab().ok_or(TextError::Unavailable)?;
        let document = if id == tab.document.text_control_id() {
            &tab.document
        } else {
            &tab.comparison
                .as_ref()
                .filter(|view| id == view.left.text_control_id())
                .ok_or(TextError::Unavailable)?
                .left
        };
        query.answer(document.text_revision(), document.text())
    }
    /// The bridge reconfirms the current control before dispatch. Check its
    /// live owner again here; reference controls accept navigation only.
    pub fn semantic_text_action(&mut self, id: &str, action: &Action) -> Option<bool> {
        let tab = self.active_tab()?;
        let reference = tab
            .comparison
            .as_ref()
            .is_some_and(|view| id == view.left.text_control_id());
        if id != tab.document.text_control_id() && !reference {
            return None;
        }
        if !self.semantic_text.enabled
            || self.print.active()
            || self.modal.is_some()
            || self.spelling_panel_open()
            || self.choosing()
            || tab.content_state != ContentState::Ready
            || tab.rendering()
        {
            return Some(false);
        }
        let byte = |text: &str, offset: i32| -> Option<usize> {
            let offset = usize::try_from(offset).ok()?;
            text.char_indices()
                .map(|(at, _)| at)
                .chain(std::iter::once(text.len()))
                .nth(offset)
        };
        let document = if reference {
            &tab.comparison.as_ref().unwrap().left
        } else {
            &tab.document
        };
        let selection = match action {
            Action::Focus => Some((document.selection_anchor(), document.caret())),
            Action::Caret(offset) => match byte(document.text(), *offset) {
                Some(at) => Some((at, at)),
                None => return Some(false),
            },
            Action::Selection(anchor, cursor) => match (
                byte(document.text(), *anchor),
                byte(document.text(), *cursor),
            ) {
                (Some(a), Some(c)) => Some((a, c)),
                _ => return Some(false),
            },
            _ => None,
        };
        if let Some((anchor, cursor)) = selection {
            self.cancel_composition();
            self.find.give_keys(false);
            self.forget_caret_geometry();
            let tab = self.tabs.get_mut(self.active).unwrap();
            let document = if reference {
                let view = tab.comparison.as_mut().unwrap();
                view.reference_focus = true;
                &mut view.left
            } else {
                if let Some(view) = &mut tab.comparison {
                    view.reference_focus = false;
                }
                &mut tab.document
            };
            document.place_caret(anchor, false);
            document.place_caret(cursor, true);
            self.relook();
            self.ensure_caret_visible();
            self.redraw = true;
            return Some(true);
        }
        if reference {
            return Some(false);
        }
        let range = match action {
            Action::Replace(_) => 0..document.text().len(),
            Action::Insert(offset, _) => match byte(document.text(), *offset) {
                Some(at) => at..at,
                None => return Some(false),
            },
            Action::Delete(start, end) if start <= end => {
                match (byte(document.text(), *start), byte(document.text(), *end)) {
                    (Some(a), Some(b)) => a..b,
                    _ => return Some(false),
                }
            }
            _ => return Some(false),
        };
        let version = document.version();
        if self.editing_blocked() {
            return Some(false);
        }
        let replacement = match action {
            Action::Replace(text) | Action::Insert(_, text) => text.clone(),
            _ => String::new(),
        };
        let plan = crate::authoring::EditPlan {
            scope: range.clone(),
            affected: 1,
            edits: vec![crate::authoring::Edit { range, replacement }],
        };
        let tab = self.tabs.get_mut(self.active).unwrap();
        let accepted = tab.document.apply_authoring(version, plan).is_ok();
        if accepted {
            tab.touched(Instant::now());
            self.after_edit();
        }
        Some(accepted)
    }
}

#[cfg(test)]
#[path = "semantic_text_tests.rs"]
mod tests;

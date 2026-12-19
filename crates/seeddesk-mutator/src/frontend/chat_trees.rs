//! Window-side sidebar coordinator tree state (`crate::ui::view::sidebar::tree`): visible rows,
//! folding/unfolding, and revealing hidden target chats.

use super::*;

impl Mutator {
    pub(super) fn visible_chat_rows(&self) -> Vec<ListedChatRow> {
        self.sidebar_rows().as_ref().clone()
    }

    /// Every row in the selected list, retained until its structure changes.
    pub(super) fn sidebar_rows(&self) -> Arc<Vec<ListedChatRow>> {
        self.chats
            .sidebar_rows(self.archive_open, self.archive_workspaces_only)
    }

    pub(super) fn sidebar_slots(&self) -> Vec<usize> {
        self.sidebar_rows().iter().map(|row| row.index).collect()
    }

    pub(super) fn chat_row_indent(&self, index: usize) -> i32 {
        self.visible_chat_rows()
            .into_iter()
            .find(|row| row.index == index)
            .map_or(0, |row| chat_tree_indent(row.depth, self.sidebar_width))
    }

    pub(super) fn painted_chat_row_area(&self, index: usize) -> Option<Area> {
        let band = crate::chat_list_row_band(self.sidebar_width, self.chat_row_top(index)?);
        let indent = self.chat_row_indent(index);
        Some(Area {
            x: band.x + indent,
            width: band.width - indent,
            ..band
        })
    }

    /// Whether a press at `position` on the row of the chat at `index` lands
    /// on the part of it that folds or opens the chats under it. A row with
    /// nothing under it has no such part.
    pub(super) fn chat_tree_toggle_at(&self, index: usize, position: (f64, f64)) -> bool {
        let Some(row) = self
            .visible_chat_rows()
            .into_iter()
            .find(|row| row.index == index)
        else {
            return false;
        };
        if !row.has_children {
            return false;
        }
        let Some(row_top) = self.chat_row_top(index) else {
            return false;
        };
        let left = SIDEBAR_PADDING + chat_tree_indent(row.depth, self.sidebar_width);
        chat_tree_toggle_band(left, row_top).contains(position.0, position.1)
    }

    /// Applies collapse state optimistically and persists it beside the chat across windows and
    /// restarts; rolls back and reports an error if the store refuses.
    pub(super) fn set_chat_subtree_collapsed(&mut self, index: usize, collapsed: bool) {
        let Some(entry) = self.chats.get_mut(index) else {
            return;
        };
        if entry.chat.subtree_collapsed == collapsed {
            return;
        }
        entry.chat.subtree_collapsed = collapsed;
        entry.chat.bump_sidecar_revision();
        let identity = entry.identity().to_owned();
        self.clamp_sidebar_scroll();
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_chat_tree_{} chat={identity}\n",
            if collapsed { "folded" } else { "opened" }
        ));
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("subtree-collapsed:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving the chat list…",
            ),
            move || store.write_chat_subtree_collapsed(&target, collapsed),
            move |window, result| {
                let Err(error) = result else {
                    return;
                };
                if let Some(entry) = window.chats.by_identity_mut(&identity) {
                    entry.chat.subtree_collapsed = !collapsed;
                    entry.chat.bump_sidecar_revision();
                }
                window.notice = Some(Notice::navigation_detail(
                    "notice.could_not_store_whether_the_chats_under_this_one_7334f6",
                    format!("{error:#}"),
                ));
                window.clamp_sidebar_scroll();
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn place_new_children(&mut self) {
        let unplaced: Vec<String> = self
            .chats
            .iter()
            .filter(|entry| entry.chat.child.is_some() && entry.chat.order.is_none())
            .map(|entry| entry.identity().to_owned())
            .filter(|identity| !self.placed_children.contains(identity))
            .collect();
        self.place_children_under_their_coordinators(unplaced);
    }

    /// Places each unplaced child below its coordinator's existing children (matching
    /// `place_below_their_parent`) and persists the order across windows and Test Worker Pool.
    /// Placed once only under visible coordinators, preserving later user moves and archived-parent
    /// positions.
    pub(super) fn place_children_under_their_coordinators(&mut self, children: Vec<String>) {
        let shown = |entry: &ChatEntry| !entry.chat.archived && !entry.chat.deleting;
        let mut by_parent: Vec<(String, Vec<String>)> = Vec::new();
        for identity in children {
            if self.placed_children.contains(&identity) {
                continue;
            }
            let Some(entry) = self.chats.by_identity(&identity) else {
                continue;
            };
            let Some(parent) = entry.chat.child.as_ref().map(|child| child.parent.clone()) else {
                continue;
            };
            let parent_shown = self
                .chats
                .iter()
                .any(|entry| entry.identity() == parent && shown(entry));
            if !shown(entry) || !parent_shown {
                continue;
            }
            self.placed_children.insert(identity.clone());
            match by_parent.iter_mut().find(|(listed, _)| *listed == parent) {
                Some((_, placed)) => placed.push(identity),
                None => by_parent.push((parent, vec![identity])),
            }
        }
        for (parent, children) in by_parent {
            self.place_below_their_parent(&parent, &children);
        }
    }

    /// Open every folded tree of the list on screen that hides the chat at
    /// `index`, so the chat the person reached for — from the attention
    /// sign, a search result or a link — has its row to stand on.
    pub(super) fn reveal_chat_row(&mut self, index: usize) {
        if index >= self.chats.len() || self.visible_chats().contains(&index) {
            return;
        }
        let listed: BTreeSet<usize> =
            listed_chat_positions(&self.chats, self.archive_open, self.archive_workspaces_only)
                .into_iter()
                .collect();
        if !listed.contains(&index) {
            return;
        }
        let mut folded = Vec::new();
        let mut current = index;
        // Bounded by the list, so records naming each other in a ring end
        // the walk.
        for _ in 0..self.chats.len() {
            let Some(parent) = self.chats[current]
                .chat
                .child
                .as_ref()
                .map(|child| child.parent.as_str())
                .and_then(|parent| self.chats.index_of(parent))
            else {
                break;
            };
            if listed.contains(&parent) && self.chats[parent].chat.subtree_collapsed {
                folded.push(parent);
            }
            current = parent;
        }
        for parent in folded {
            self.set_chat_subtree_collapsed(parent, false);
        }
    }
}

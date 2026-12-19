//! Entry-owned comment editors and their independently versioned recovery.
use super::*;
#[cfg(test)]
pub(crate) use crate::harness_wishlist::wishlist_recovery_path;
pub(crate) use crate::harness_wishlist::{
    read_wishlist_recovery, write_wishlist_recovery, Entry, SavedWishlistComment, WishlistRecovery,
};

pub(super) struct WishlistCommentDraft {
    pub(super) editor: Editor,
    pub(super) revision: uuid::Uuid,
    pub(super) entry: Entry,
}

pub(super) fn wishlist_recovery_into_drafts(
    recovery: WishlistRecovery,
) -> BTreeMap<String, WishlistCommentDraft> {
    recovery
        .drafts
        .into_iter()
        .map(|(identity, saved)| {
            let mut editor = Editor::with_text(saved.text);
            editor.place_caret(saved.anchor, false);
            editor.place_caret(saved.caret, true);
            (
                identity,
                WishlistCommentDraft {
                    editor,
                    revision: saved.revision,
                    entry: saved.entry,
                },
            )
        })
        .collect()
}

fn saved_comment(
    entry: &Entry,
    editor: &Editor,
    revision: uuid::Uuid,
) -> Result<SavedWishlistComment> {
    let mut text = String::new();
    text.try_reserve_exact(editor.text().len())?;
    text.push_str(editor.text());
    let anchor = editor.selection().map_or(editor.caret(), |selection| {
        if selection.start == editor.caret() {
            selection.end
        } else {
            selection.start
        }
    });
    Ok(SavedWishlistComment {
        entry: entry.draft_owner_snapshot(),
        text,
        caret: editor.caret(),
        anchor,
        revision,
    })
}

impl Mutator {
    pub(super) fn wishlist_comment_changed(&mut self) {
        if let Some(panel) = &mut self.wishlist {
            panel.comment_revision = uuid::Uuid::new_v4();
        }
        self.wishlist_draft_revision = self.wishlist_draft_revision.saturating_add(1);
    }

    pub(super) fn retain_wishlist_comment(&mut self) {
        let Some(panel) = &mut self.wishlist else {
            return;
        };
        let Some(identity) = panel.comment_owner.take() else {
            return;
        };
        let editor = std::mem::take(&mut panel.comment);
        let Some(entry) = panel.comment_owner_entry.take() else {
            return;
        };
        if editor.text().is_empty() {
            self.wishlist_comment_drafts.remove(&identity);
        } else {
            self.wishlist_comment_drafts.insert(
                identity,
                WishlistCommentDraft {
                    editor,
                    revision: panel.comment_revision,
                    entry,
                },
            );
        }
        panel.comment_focused = false;
    }

    pub(super) fn close_wishlist(&mut self) {
        self.retain_wishlist_comment();
        self.wishlist = None;
    }

    pub(super) fn select_wishlist_comment_owner(&mut self, identity: Option<String>) {
        self.retain_wishlist_comment();
        let Some(panel) = &mut self.wishlist else {
            return;
        };
        panel.paste_session = uuid::Uuid::new_v4();
        panel.selected = identity.clone();
        panel.comment_focused = false;
        panel.comment_revision = uuid::Uuid::new_v4();
        let Some(identity) = identity else {
            return;
        };
        let draft = self.wishlist_comment_drafts.remove(&identity);
        if let Some(draft) = draft {
            panel.comment = draft.editor;
            panel.comment_revision = draft.revision;
            panel.comment_owner_entry = Some(draft.entry);
        } else {
            panel.comment_owner_entry = panel
                .entries
                .iter()
                .find(|entry| entry.id == identity)
                .map(Entry::draft_owner_snapshot);
        }
        panel.comment_owner = Some(identity);
        panel.detail_scroll = 0;
        self.prepare_wishlist_detail();
    }

    /// Keep unavailable owners in the requested snapshot while their comment
    /// exists. They cannot be posted and survive until explicit Discard.
    pub(super) fn augment_wishlist_entries(
        &mut self,
        entries: &mut Vec<Entry>,
    ) -> BTreeSet<String> {
        let mut removed = BTreeSet::new();
        for (identity, draft) in &self.wishlist_comment_drafts {
            if !entries.iter().any(|entry| &entry.id == identity) {
                removed.insert(identity.clone());
                entries.push(draft.entry.draft_owner_snapshot());
            }
        }
        if let Some(panel) = &self.wishlist {
            if !panel.comment.text().is_empty() {
                if let Some(entry) = &panel.comment_owner_entry {
                    if !entries.iter().any(|candidate| candidate.id == entry.id) {
                        removed.insert(entry.id.clone());
                        entries.push(entry.draft_owner_snapshot());
                    }
                }
            }
        }
        removed
    }

    pub(super) fn discard_wishlist_comment(&mut self) {
        let Some(identity) = self
            .wishlist
            .as_ref()
            .and_then(|panel| panel.comment_owner.clone())
        else {
            return;
        };
        self.wishlist_comment_drafts.remove(&identity);
        if let Some(panel) = &mut self.wishlist {
            panel.comment = Editor::default();
            panel.comment_owner_entry = None;
            panel.comment_owner = None;
            panel.comment_focused = false;
            panel.paste_session = uuid::Uuid::new_v4();
            if panel.removed.remove(&identity) {
                panel.entries.retain(|entry| entry.id != identity);
                panel.selected = None;
            }
        }
        self.wishlist_comment_changed();
    }

    pub(super) fn finish_wishlist_comment(&mut self, identity: &str, revision: uuid::Uuid) {
        if self.wishlist.as_ref().is_some_and(|panel| {
            panel.comment_owner.as_deref() == Some(identity) && panel.comment_revision == revision
        }) {
            let panel = self.wishlist.as_mut().unwrap();
            panel.comment = Editor::default();
            panel.paste_session = uuid::Uuid::new_v4();
            self.wishlist_comment_changed();
        }
        if self
            .wishlist_comment_drafts
            .get(identity)
            .is_some_and(|draft| draft.revision == revision)
        {
            self.wishlist_comment_drafts.remove(identity);
            self.wishlist_draft_revision = self.wishlist_draft_revision.saturating_add(1);
        }
    }

    pub(super) fn current_wishlist_recovery(&self) -> Result<WishlistRecovery> {
        let mut drafts = BTreeMap::new();
        for (identity, draft) in &self.wishlist_comment_drafts {
            drafts.insert(
                identity.clone(),
                saved_comment(&draft.entry, &draft.editor, draft.revision)?,
            );
        }
        if let Some(panel) = &self.wishlist {
            if !panel.comment.text().is_empty() {
                if let (Some(identity), Some(entry)) =
                    (&panel.comment_owner, &panel.comment_owner_entry)
                {
                    drafts.insert(
                        identity.clone(),
                        saved_comment(entry, &panel.comment, panel.comment_revision)?,
                    );
                }
            }
        }
        Ok(WishlistRecovery {
            schema: 1,
            frontend: self.draft_checkpoint.frontend.clone(),
            revision: self.wishlist_draft_revision,
            drafts,
        })
    }

    pub(super) fn request_wishlist_checkpoint(&mut self) {
        if !self.draft_ownership_ready
            && !self.workers.filesystem.close_requested
            && self.wishlist_ownership_attempted_revision == self.wishlist_draft_revision
        {
            return;
        }
        if self.draft_checkpoint_pending
            || (!self.workers.filesystem.close_requested
                && seeddesk_core::clock::behaviour() < self.next_draft_retry)
            || self.wishlist_saved_revision == self.wishlist_draft_revision
        {
            return;
        }
        if self.wishlist_recovery_unreadable {
            self.workers.filesystem.close_requested = false;
            self.notice = Some(Notice::navigation_text(
                "notice.the_wishlist_comment_recovery_file_is_unreadable_472759",
            ));
            return;
        }
        let saved = match self.current_wishlist_recovery() {
            Ok(saved) => saved,
            Err(error) => {
                self.workers.filesystem.close_requested = false;
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_save_the_wishlist_comment_recovery_the_00888a",
                    format!("{error:#}"),
                ));
                return;
            }
        };
        match self
            .workers
            .draft_operation_sender
            .try_send(FrontendDraftOperation::WishlistCheckpoint(saved))
        {
            Ok(()) => {
                self.draft_checkpoint_pending = true;
                self.wishlist_ownership_attempted_revision = self.wishlist_draft_revision;
            }
            Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.workers.filesystem.close_requested = false;
                self.notice = Some(Notice::navigation_text(
                    "notice.the_draft_worker_stopped_the_wishlist_comment_st_449730",
                ));
            }
        }
    }

    pub(super) fn wishlist_close_fenced(&mut self) -> bool {
        if self.wishlist_saved_revision == self.wishlist_draft_revision {
            return true;
        }
        self.request_wishlist_checkpoint();
        false
    }
}

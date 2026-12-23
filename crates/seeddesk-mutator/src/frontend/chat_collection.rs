//! Historical records and the independently indexed set needing maintenance.
use super::*;
use crate::ChatSpend;
use std::ops::{Deref, DerefMut, Index, IndexMut};

#[derive(Default)]
struct Membership {
    rebuild: bool,
    dirty: BTreeSet<usize>,
    live: BTreeSet<usize>,
    drafts: BTreeSet<usize>,
    transcripts: BTreeSet<usize>,
    cold_bytes: BTreeMap<usize, (usize, usize)>,
    cold_projection_bytes: usize,
    cold_draft_bytes: usize,
    unreadable: BTreeSet<usize>,
    controlled_windows: BTreeSet<usize>,
    controlled_windows_revision: u64,
    retry_candidates: BTreeSet<usize>,
    probe_requested: BTreeSet<usize>,
    resting_active_storage: BTreeSet<usize>,
    identities: Arc<BTreeMap<String, usize>>,
    sidebar_keys: Vec<SidebarKey>,
    sidebar_rows: Option<SidebarRows>,
    sidebar_hold: Option<SidebarHold>,
    spend_sources: Vec<SpendSource>,
    tree_spends: Arc<BTreeMap<usize, crate::TreeSpend>>,
    spend_models: BTreeMap<usize, BTreeMap<String, usize>>,
    /// The coordinator trees changed shape, so their totals are summed again
    /// whole the next time somebody asks for them, rather than once for every
    /// chat a catalog slice adds.
    spends_stale: bool,
    #[cfg(test)]
    examined: usize,
    #[cfg(test)]
    full_visits: usize,
}

#[derive(Clone, PartialEq, Eq)]
struct SidebarKey {
    parent: Option<String>,
    archived: bool,
    deleting: bool,
    workspace: bool,
    collapsed: bool,
    created: u64,
}
impl SidebarKey {
    fn of(entry: &ChatEntry) -> Self {
        Self {
            parent: entry.chat.child.as_ref().map(|child| child.parent.clone()),
            archived: entry.chat.archived,
            deleting: entry.chat.deleting,
            workspace: entry.shared.workspace_present,
            collapsed: entry.chat.subtree_collapsed,
            created: entry.shared.created_unix_ms,
        }
    }
}
struct SidebarRows {
    archived: bool,
    workspaces: bool,
    rows: Arc<Vec<crate::ListedChatRow>>,
}

/// A row by its chat, with everything about it but the chat's place in the
/// collection.
type HeldRow = (String, crate::ListedChatRow);

/// The sidebar as it stood when a change nobody asked for would have moved
/// its rows under the pointer.
struct SidebarHold {
    archived: bool,
    workspaces: bool,
    rows: Vec<HeldRow>,
    /// What the list would show instead as of the last such change. Any other
    /// list was changed by the person and ends the hold.
    awaited: Option<Vec<HeldRow>>,
    /// `rows` at their chats' present places, until the collection changes.
    placed: Option<Arc<Vec<crate::ListedChatRow>>>,
}

fn held_rows(entries: &[ChatEntry], rows: &[crate::ListedChatRow]) -> Vec<HeldRow> {
    rows.iter()
        .map(|row| {
            (
                entries[row.index].identity().to_owned(),
                crate::ListedChatRow { index: 0, ..*row },
            )
        })
        .collect()
}

#[derive(Clone, PartialEq)]
struct SpendSource {
    parent: Option<usize>,
    spend: ChatSpend,
    unreadable: bool,
}

impl Membership {
    fn source(&self, entry: &ChatEntry) -> SpendSource {
        SpendSource {
            parent: entry
                .chat
                .child
                .as_ref()
                .and_then(|child| self.identities.get(&child.parent).copied()),
            spend: ChatSpend::sum([&entry.chat.spend]),
            unreadable: entry.chat.spend_availability.unreadable(),
        }
    }

    fn settle_spends(&mut self, entries: &[ChatEntry]) {
        if !std::mem::take(&mut self.spends_stale) {
            return;
        }
        self.spend_sources = entries.iter().map(|entry| self.source(entry)).collect();
        self.spend_models.clear();
        let mut totals = BTreeMap::new();
        for at in 0..entries.len() {
            let mut counted = BTreeSet::from([at]);
            let mut up = self.spend_sources[at].parent;
            while let Some(coordinator) = up.filter(|up| counted.insert(*up)) {
                let own = &self.spend_sources[coordinator];
                let total = totals.entry(coordinator).or_insert_with(|| {
                    self.spend_models.insert(
                        coordinator,
                        own.spend
                            .codex_usd
                            .keys()
                            .map(|model| (model.clone(), 1))
                            .collect(),
                    );
                    crate::TreeSpend {
                        spend: own.spend.clone(),
                        chats_below: 0,
                        unreadable: usize::from(own.unreadable),
                    }
                });
                let source = &self.spend_sources[at];
                total.spend.add(&source.spend);
                total.chats_below += 1;
                total.unreadable += usize::from(source.unreadable);
                for model in source.spend.codex_usd.keys() {
                    *self
                        .spend_models
                        .get_mut(&coordinator)
                        .expect("tree model counts")
                        .entry(model.clone())
                        .or_default() += 1;
                }
                up = self.spend_sources[coordinator].parent;
            }
        }
        self.tree_spends = Arc::new(totals);
    }

    fn update_sidebar(&mut self, entries: &[ChatEntry], dirty: &[usize], rebuilding: bool) {
        let mut graph_changed = rebuilding;
        if rebuilding {
            self.sidebar_keys = entries.iter().map(SidebarKey::of).collect();
            self.sidebar_rows = None;
        } else {
            for &index in dirty {
                let key = SidebarKey::of(&entries[index]);
                if self.sidebar_keys[index] != key {
                    graph_changed |= self.sidebar_keys[index].parent != key.parent;
                    self.sidebar_keys[index] = key;
                    self.sidebar_rows = None;
                }
            }
        }
        self.spends_stale |= graph_changed;
        if self.spends_stale {
            return;
        }
        for &index in dirty {
            let next = self.source(&entries[index]);
            if self.spend_sources[index] == next {
                continue;
            }
            let previous = std::mem::replace(&mut self.spend_sources[index], next.clone());
            let mut affected = BTreeSet::from([index]);
            let mut up = next.parent;
            while let Some(parent) = up.filter(|up| affected.insert(*up)) {
                up = self.spend_sources[parent].parent;
            }
            for parent in affected {
                let Some(total) = Arc::make_mut(&mut self.tree_spends).get_mut(&parent) else {
                    continue;
                };
                total.spend.claude_usd = (total.spend.claude_usd - previous.spend.claude_usd
                    + next.spend.claude_usd)
                    .max(0.0);
                let models = self
                    .spend_models
                    .get_mut(&parent)
                    .expect("tree model counts");
                for (model, usd) in &previous.spend.codex_usd {
                    let count = models.get_mut(model).expect("retained contribution");
                    *count -= 1;
                    if *count == 0 {
                        models.remove(model);
                        total.spend.codex_usd.remove(model);
                    } else if let Some(total) = total.spend.codex_usd.get_mut(model) {
                        *total = (*total - usd).max(0.0);
                    }
                }
                for (model, usd) in &next.spend.codex_usd {
                    *models.entry(model.clone()).or_default() += 1;
                    *total.spend.codex_usd.entry(model.clone()).or_default() += usd;
                }
                total.unreadable = total.unreadable - usize::from(previous.unreadable)
                    + usize::from(next.unreadable);
            }
        }
    }
}

/// Mutations invalidate membership automatically. Normal maintenance visits
/// only live indices; historical ordering changes rebuild the index once.
#[derive(Default)]
pub(crate) struct ChatCollection {
    entries: Vec<ChatEntry>,
    membership: RefCell<Membership>,
}

impl ChatCollection {
    pub(crate) fn iter(&self) -> CatalogIter<'_> {
        CatalogIter {
            entries: self.entries.iter(),
            #[cfg(test)]
            membership: &self.membership,
        }
    }
    fn invalidate(&mut self) {
        self.membership.get_mut().rebuild = true;
    }

    /// Append one chat, indexing it alone instead of rebuilding the index
    /// over every chat already listed, as any other change to the list does:
    /// a catalog of thousands of chats arrives a slice at a time.
    pub(crate) fn push(&mut self, entry: ChatEntry) {
        let index = self.entries.len();
        let members = self.membership.get_mut();
        if !members.rebuild {
            Arc::make_mut(&mut members.identities).insert(entry.identity().to_owned(), index);
            members.sidebar_keys.push(SidebarKey::of(&entry));
            members.sidebar_rows = None;
            members.spends_stale = true;
            members.dirty.insert(index);
        }
        self.entries.push(entry);
    }

    fn refresh(&self) {
        let mut members = self.membership.borrow_mut();
        let rebuilding = members.rebuild;
        if !rebuilding && members.dirty.is_empty() {
            return;
        }
        if members.rebuild {
            members.live.clear();
            members.drafts.clear();
            members.transcripts.clear();
            members.cold_bytes.clear();
            members.cold_projection_bytes = 0;
            members.cold_draft_bytes = 0;
            members.unreadable.clear();
            members.controlled_windows.clear();
            members.controlled_windows_revision =
                members.controlled_windows_revision.wrapping_add(1);
            members.retry_candidates.clear();
            members.probe_requested.clear();
            members.resting_active_storage.clear();
            members.identities = Arc::new(
                self.entries
                    .iter()
                    .enumerate()
                    .map(|(index, entry)| (entry.identity().to_owned(), index))
                    .collect(),
            );
            members.dirty = (0..self.entries.len()).collect();
            members.rebuild = false;
        }
        let dirty: Vec<usize> = std::mem::take(&mut members.dirty).into_iter().collect();
        members.update_sidebar(&self.entries, &dirty, rebuilding);
        for index in dirty {
            #[cfg(test)]
            {
                members.examined += 1;
            }
            let entry = &self.entries[index];
            let maintained = entry.needs_maintenance();
            if let Some((projection, draft)) = members.cold_bytes.remove(&index) {
                members.cold_projection_bytes -= projection;
                members.cold_draft_bytes -= draft;
            }
            if maintained {
                members.live.insert(index);
            } else {
                members.live.remove(&index);
                let bytes = (
                    entry.chat.retained_projection_bytes(),
                    entry.chat.retained_draft_projection_bytes(),
                );
                members.cold_projection_bytes += bytes.0;
                members.cold_draft_bytes += bytes.1;
                members.cold_bytes.insert(index, bytes);
            }
            let draft = !entry.chat.input.text().is_empty()
                || !entry.chat.pictures.is_empty()
                || !entry.chat.prepared.is_empty()
                || entry.shared.pending_submission.is_some()
                || entry.shared.liveness.is_provisional();
            if draft {
                members.drafts.insert(index);
            } else {
                members.drafts.remove(&index);
            }
            if entry
                .chat
                .messages
                .iter()
                .any(|message| message.text.capacity() != 0)
            {
                members.transcripts.insert(index);
            } else {
                members.transcripts.remove(&index);
            }
            if entry.reports_unreadable_spending() {
                members.unreadable.insert(index);
            } else {
                members.unreadable.remove(&index);
            }
            let controlled = entry
                .shared
                .window_control
                .as_ref()
                .is_some_and(|status| status.holds_a_grant() && !status.label.is_empty());
            let was_controlled = members.controlled_windows.contains(&index);
            if controlled {
                members.controlled_windows.insert(index);
            } else {
                members.controlled_windows.remove(&index);
            }
            if controlled || was_controlled {
                members.controlled_windows_revision =
                    members.controlled_windows_revision.wrapping_add(1);
            }
            let retry_candidate = maintained
                && (matches!(
                    entry.shared.liveness,
                    SharedLiveness::PublicationPending { .. }
                ) || (entry.shared.host.is_some()
                    && entry.chat.archived
                    && !entry.shared.host_retirement_in_flight)
                    || matches!(entry.chat.excuse, Some(crate::ChatExcuse::Until(_)))
                    || !entry.shared.pending_host_operations.is_empty()
                    || entry.shared.pending_submission.is_some()
                    || !entry.shared.busy_decisions.is_empty()
                    || entry.chat.auto_merge
                    || entry.shared.auto_merge_held);
            if retry_candidate {
                members.retry_candidates.insert(index);
            } else {
                members.retry_candidates.remove(&index);
            }
            if maintained && entry.shared.probe_requested {
                members.probe_requested.insert(index);
            } else {
                members.probe_requested.remove(&index);
            }
            if maintained
                && entry.shared.storage.is_resting()
                && super::operations::chat_storage_may_change(entry)
            {
                members.resting_active_storage.insert(index);
            } else {
                members.resting_active_storage.remove(&index);
            }
        }
    }

    pub(super) fn maintenance_indices(&self) -> Vec<usize> {
        self.refresh();
        self.membership.borrow().live.iter().copied().collect()
    }

    pub(super) fn maintained(&self) -> impl DoubleEndedIterator<Item = &ChatEntry> {
        self.maintenance_entries().map(|(_, entry)| entry)
    }

    pub(super) fn maintenance_entries(
        &self,
    ) -> impl DoubleEndedIterator<Item = (usize, &ChatEntry)> {
        self.maintenance_indices()
            .into_iter()
            .map(|index| (index, &self.entries[index]))
    }

    /// Returns write-tracking wrappers so read-only reconciliation passes do not mark chats dirty.
    pub(super) fn maintained_mut(&mut self) -> impl Iterator<Item = MaintainedEntryMut<'_>> {
        let indices = self.maintenance_indices();
        MaintainedMut {
            remaining: &mut self.entries,
            membership: &self.membership,
            indices: indices.into_iter(),
            passed: 0,
        }
    }

    pub(super) fn draft_indices(&self) -> Vec<usize> {
        self.refresh();
        let members = self.membership.borrow();
        members.drafts.union(&members.live).copied().collect()
    }

    pub(super) fn draft_entries(&self) -> impl Iterator<Item = &ChatEntry> {
        self.draft_indices()
            .into_iter()
            .map(|index| &self.entries[index])
    }

    pub(super) fn transcript_indices(&self) -> Vec<usize> {
        self.refresh();
        self.membership
            .borrow()
            .transcripts
            .iter()
            .copied()
            .collect()
    }

    /// Count only records eligible for the spending notice; totals retain all
    /// unreadable records independently of their age.
    pub(super) fn unreadable_spending_count(&self) -> usize {
        self.refresh();
        self.membership.borrow().unreadable.len()
    }

    pub(super) fn has_controlled_windows(&self) -> bool {
        self.refresh();
        !self.membership.borrow().controlled_windows.is_empty()
    }

    pub(super) fn controlled_windows_revision(&self) -> u64 {
        self.refresh();
        self.membership.borrow().controlled_windows_revision
    }

    pub(super) fn controlled_window_indices(&self) -> Vec<usize> {
        self.refresh();
        self.membership
            .borrow()
            .controlled_windows
            .iter()
            .copied()
            .collect()
    }

    pub(super) fn has_retry_candidates(&self) -> bool {
        self.refresh();
        !self.membership.borrow().retry_candidates.is_empty()
    }

    pub(super) fn retry_candidate_indices(&self) -> Vec<usize> {
        self.refresh();
        self.membership
            .borrow()
            .retry_candidates
            .iter()
            .copied()
            .collect()
    }

    pub(super) fn has_probe_requested(&self) -> bool {
        self.refresh();
        !self.membership.borrow().probe_requested.is_empty()
    }

    pub(super) fn probe_requested_indices(&self) -> Vec<usize> {
        self.refresh();
        self.membership
            .borrow()
            .probe_requested
            .iter()
            .copied()
            .collect()
    }

    pub(super) fn has_resting_active_storage(&self) -> bool {
        self.refresh();
        !self.membership.borrow().resting_active_storage.is_empty()
    }

    pub(super) fn resting_active_storage_indices(&self) -> Vec<usize> {
        self.refresh();
        self.membership
            .borrow()
            .resting_active_storage
            .iter()
            .copied()
            .collect()
    }

    pub(super) fn sidebar_rows(
        &self,
        archived: bool,
        workspaces: bool,
    ) -> Arc<Vec<crate::ListedChatRow>> {
        let mut live = self.live_sidebar_rows(archived, workspaces);
        let mut members = self.membership.borrow_mut();
        let members = &mut *members;
        let Some(hold) = &mut members.sidebar_hold else {
            return live;
        };
        if let Some(placed) = &hold.placed {
            if hold.archived == archived && hold.workspaces == workspaces {
                return Arc::clone(placed);
            }
        }
        let stands = hold.archived == archived
            && hold.workspaces == workspaces
            && hold
                .awaited
                .as_ref()
                .is_none_or(|awaited| *awaited == held_rows(&self.entries, &live));
        let placed = stands.then(|| {
            hold.rows
                .iter()
                .map(|(identity, row)| {
                    let index = *members.identities.get(identity)?;
                    Some(crate::ListedChatRow { index, ..*row })
                })
                .collect::<Option<Vec<_>>>()
        });
        match placed.flatten() {
            Some(placed) => {
                live = Arc::new(placed);
                hold.placed = Some(Arc::clone(&live));
            }
            None => members.sidebar_hold = None,
        }
        live
    }

    /// Keep the rows shown now through changes nobody asked for. False when
    /// such a change is already being made.
    pub(super) fn begin_unasked_change(&mut self, archived: bool, workspaces: bool) -> bool {
        let shown = self.sidebar_rows(archived, workspaces);
        let members = self.membership.get_mut();
        match &mut members.sidebar_hold {
            Some(hold) if hold.awaited.is_none() => false,
            Some(hold) => {
                hold.awaited = None;
                true
            }
            None => {
                members.sidebar_hold = Some(SidebarHold {
                    archived,
                    workspaces,
                    rows: held_rows(&self.entries, &shown),
                    awaited: None,
                    placed: None,
                });
                true
            }
        }
    }

    pub(super) fn end_unasked_change(&mut self, archived: bool, workspaces: bool) {
        let live = held_rows(&self.entries, &self.live_sidebar_rows(archived, workspaces));
        let members = self.membership.get_mut();
        if let Some(hold) = &mut members.sidebar_hold {
            if hold.rows == live {
                members.sidebar_hold = None;
            } else {
                hold.awaited = Some(live);
                hold.placed = None;
            }
        }
    }

    /// Whether a change nobody asked for is being made right now to a list
    /// that keeps the row of the chat `identity`.
    pub(super) fn unasked_change_keeps(&self, identity: &str) -> bool {
        self.membership
            .borrow()
            .sidebar_hold
            .as_ref()
            .is_some_and(|hold| {
                hold.awaited.is_none() && hold.rows.iter().any(|(held, _)| held == identity)
            })
    }

    pub(super) fn sidebar_is_held(&self) -> bool {
        self.membership.borrow().sidebar_hold.is_some()
    }

    pub(super) fn release_sidebar(&mut self) {
        self.membership.get_mut().sidebar_hold = None;
    }

    fn live_sidebar_rows(
        &self,
        archived: bool,
        workspaces: bool,
    ) -> Arc<Vec<crate::ListedChatRow>> {
        self.refresh();
        let mut members = self.membership.borrow_mut();
        if let Some(cache) = &members.sidebar_rows {
            if cache.archived == archived && cache.workspaces == workspaces {
                return Arc::clone(&cache.rows);
            }
        }
        if let Some(hold) = &mut members.sidebar_hold {
            hold.placed = None;
        }
        let rows = Arc::new(crate::sidebar_rows(&self.entries, archived, workspaces));
        members.sidebar_rows = Some(SidebarRows {
            archived,
            workspaces,
            rows: Arc::clone(&rows),
        });
        rows
    }

    pub(super) fn tree_spends(&self) -> Arc<BTreeMap<usize, crate::TreeSpend>> {
        self.refresh();
        let mut members = self.membership.borrow_mut();
        members.settle_spends(&self.entries);
        Arc::clone(&members.tree_spends)
    }

    pub(super) fn projection_bytes(&self, shown: &[usize], drafts_only: bool) -> usize {
        self.refresh();
        let members = self.membership.borrow();
        let bytes = |entry: &ChatEntry| {
            if drafts_only {
                entry.chat.retained_draft_projection_bytes()
            } else {
                entry.chat.retained_projection_bytes()
            }
        };
        let mut total = if drafts_only {
            members.cold_draft_bytes
        } else {
            members.cold_projection_bytes
        };
        for &index in &members.live {
            total = total.saturating_add(bytes(&self.entries[index]));
        }
        // Visible historical conversations can grow interior layout caches.
        for &index in shown {
            if let Some(&(projection, draft)) = members.cold_bytes.get(&index) {
                total = total
                    .saturating_sub(if drafts_only { draft } else { projection })
                    .saturating_add(bytes(&self.entries[index]));
            }
        }
        total
    }

    pub(super) fn index_of(&self, identity: &str) -> Option<usize> {
        self.refresh();
        self.membership.borrow().identities.get(identity).copied()
    }

    /// Do not hold the returned Arc across mutations (causes Arc::make_mut copy of the map on
    /// push).
    pub(super) fn identities(&self) -> Arc<BTreeMap<String, usize>> {
        self.refresh();
        Arc::clone(&self.membership.borrow().identities)
    }

    pub(super) fn by_identity(&self, identity: &str) -> Option<&ChatEntry> {
        self.index_of(identity).map(|index| &self.entries[index])
    }

    pub(super) fn by_identity_mut(&mut self, identity: &str) -> Option<&mut ChatEntry> {
        let index = self.index_of(identity)?;
        self.get_mut(index)
    }

    pub(super) fn get_mut(&mut self, index: usize) -> Option<&mut ChatEntry> {
        if index >= self.entries.len() {
            return None;
        }
        self.membership.get_mut().dirty.insert(index);
        self.entries.get_mut(index)
    }

    #[cfg(test)]
    pub(super) fn membership_examinations(&self) -> usize {
        self.refresh();
        self.membership.borrow().examined
    }

    #[cfg(test)]
    pub(super) fn full_catalog_visits(&self) -> usize {
        self.membership.borrow().full_visits
    }
}

#[derive(Clone)]
pub(crate) struct CatalogIter<'a> {
    entries: std::slice::Iter<'a, ChatEntry>,
    #[cfg(test)]
    membership: &'a RefCell<Membership>,
}
impl<'a> Iterator for CatalogIter<'a> {
    type Item = &'a ChatEntry;
    fn next(&mut self) -> Option<Self::Item> {
        let entry = self.entries.next()?;
        #[cfg(test)]
        {
            self.membership.borrow_mut().full_visits += 1;
        }
        Some(entry)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.entries.size_hint()
    }
}
impl DoubleEndedIterator for CatalogIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        let entry = self.entries.next_back()?;
        #[cfg(test)]
        {
            self.membership.borrow_mut().full_visits += 1;
        }
        Some(entry)
    }
}
impl ExactSizeIterator for CatalogIter<'_> {}

struct MaintainedMut<'a> {
    remaining: &'a mut [ChatEntry],
    membership: &'a RefCell<Membership>,
    indices: std::vec::IntoIter<usize>,
    passed: usize,
}
impl<'a> Iterator for MaintainedMut<'a> {
    type Item = MaintainedEntryMut<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        let index = self.indices.next()?;
        let remaining = std::mem::take(&mut self.remaining);
        let (_, suffix) = remaining.split_at_mut(index - self.passed);
        let (entry, rest) = suffix.split_first_mut()?;
        self.remaining = rest;
        self.passed = index + 1;
        Some(MaintainedEntryMut {
            entry,
            index,
            membership: self.membership,
            marked: false,
        })
    }
}

/// One maintained chat, read freely and marked for re-examination by the
/// first write through it.
pub(super) struct MaintainedEntryMut<'a> {
    entry: &'a mut ChatEntry,
    index: usize,
    membership: &'a RefCell<Membership>,
    marked: bool,
}
impl Deref for MaintainedEntryMut<'_> {
    type Target = ChatEntry;
    fn deref(&self) -> &ChatEntry {
        self.entry
    }
}
impl DerefMut for MaintainedEntryMut<'_> {
    fn deref_mut(&mut self) -> &mut ChatEntry {
        if !self.marked {
            self.membership.borrow_mut().dirty.insert(self.index);
            self.marked = true;
        }
        self.entry
    }
}

impl From<Vec<ChatEntry>> for ChatCollection {
    fn from(entries: Vec<ChatEntry>) -> Self {
        Self {
            entries,
            membership: RefCell::new(Membership {
                rebuild: true,
                ..Default::default()
            }),
        }
    }
}
impl FromIterator<ChatEntry> for ChatCollection {
    fn from_iter<T: IntoIterator<Item = ChatEntry>>(entries: T) -> Self {
        Vec::from_iter(entries).into()
    }
}
impl Deref for ChatCollection {
    type Target = Vec<ChatEntry>;
    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}
impl DerefMut for ChatCollection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.invalidate();
        &mut self.entries
    }
}
impl Index<usize> for ChatCollection {
    type Output = ChatEntry;
    fn index(&self, index: usize) -> &ChatEntry {
        &self.entries[index]
    }
}
impl IndexMut<usize> for ChatCollection {
    fn index_mut(&mut self, index: usize) -> &mut ChatEntry {
        let entry = &mut self.entries[index];
        self.membership.get_mut().dirty.insert(index);
        entry
    }
}

macro_rules! slice_index {
    ($($range:ty),* $(,)?) => { $(
        impl Index<$range> for ChatCollection {
            type Output = [ChatEntry];
            fn index(&self, range: $range) -> &Self::Output { &self.entries[range] }
        }
        impl IndexMut<$range> for ChatCollection {
            fn index_mut(&mut self, range: $range) -> &mut Self::Output {
                self.invalidate();
                &mut self.entries[range]
            }
        }
    )* };
}
slice_index!(
    std::ops::Range<usize>,
    std::ops::RangeFrom<usize>,
    std::ops::RangeFull
);
impl<'a> IntoIterator for &'a ChatCollection {
    type Item = &'a ChatEntry;
    type IntoIter = CatalogIter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl<'a> IntoIterator for &'a mut ChatCollection {
    type Item = &'a mut ChatEntry;
    type IntoIter = std::slice::IterMut<'a, ChatEntry>;
    fn into_iter(self) -> Self::IntoIter {
        self.invalidate();
        self.entries.iter_mut()
    }
}
impl IntoIterator for ChatCollection {
    type Item = ChatEntry;
    type IntoIter = std::vec::IntoIter<ChatEntry>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

use crate::{
    utils::{
        hook::{Hook, HookId},
        Serial,
    },
    wayland::compositor::SUBSURFACE_ROLE,
};

use super::{
    cache::MultiCache,
    handlers::{is_effectively_sync, SurfaceUserData},
    transaction::{Blocker, PendingTransaction, TransactionQueue},
    BufferAssignment, CompositorHandler, SubsurfaceCachedState, SurfaceAttributes, SurfaceData,
};
use std::{
    any::Any,
    collections::HashMap,
    fmt,
    sync::{atomic::Ordering, Arc, Mutex, MutexGuard},
};
use wayland_server::{
    backend::ObjectId,
    protocol::{wl_output::Transform, wl_surface::WlSurface},
    DisplayHandle, Resource,
};

type CommitHook = dyn Fn(&mut dyn Any, &DisplayHandle, &WlSurface) + Send + Sync;
type DestructionHook = dyn Fn(&mut dyn Any, &WlSurface) + Send + Sync;

/// Node of a subsurface tree, holding some user specified data type U
/// at each node
///
/// This type is internal to Smithay, and should not appear in the
/// public API
///
/// It is a bidirectional tree, meaning we can move along it in both
/// direction (top-bottom or bottom-up). We are taking advantage of the
/// fact that lifetime of objects are decided by Wayland-server to ensure
/// the cleanup will be done properly, and we won't leak anything.
///
/// Each node also appears within its children list, to allow relative placement
/// between them.
pub struct PrivateSurfaceData {
    parent: Option<WlSurface>,
    children: ChildList,
    public_data: SurfaceData,
    pending_transaction: PendingTransaction,
    current_txid: Serial,
    pre_commit_hooks: Vec<Hook<CommitHook>>,
    post_commit_hooks: Vec<Hook<CommitHook>>,
    destruction_hooks: Vec<Hook<DestructionHook>>,
}

impl fmt::Debug for PrivateSurfaceData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrivateSurfaceData")
            .field("parent", &self.parent)
            .field("children", &self.children)
            .field("public_data", &self.public_data)
            .field("pending_transaction", &"...")
            .field("current_txid", &self.current_txid)
            .field("commit_hooks", &"...")
            .field("pre_commit_hooks.len", &self.pre_commit_hooks.len())
            .field("post_commit_hooks.len", &self.post_commit_hooks.len())
            .field("destruction_hooks.len", &self.destruction_hooks.len())
            .finish()
    }
}

/// An error type signifying that the surface already has a role and
/// cannot be assigned an other
///
/// Generated if you attempt a role operation on a surface that does
/// not have the role you asked for.
#[derive(Debug)]
pub struct AlreadyHasRole;

impl std::fmt::Display for AlreadyHasRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Surface already has a role.")
    }
}

impl std::error::Error for AlreadyHasRole {}

pub enum Location {
    Before,
    After,
}

/// A surface's children, itself included, in stacking order.
///
/// SeedDesk patch: removing a child scanned the whole list, so a parent with
/// N subsurfaces cost about N²/2 comparisons when its client disconnected or
/// destroyed them one by one. Each attachment now gets a token, and a child is
/// current only while `live` maps it to that token. Removal forgets the token
/// in constant time and readers skip the stale entry, which keeps the
/// stacking order of the rest. Stale entries are dropped in one pass once
/// they outnumber the current ones, and before a reorder, which already walks
/// the list. No child is locked to decide whether its entry is current.
#[derive(Debug, Default, Clone, PartialEq)]
struct ChildList {
    entries: Vec<(WlSurface, u64)>,
    live: HashMap<ObjectId, u64>,
    next_token: u64,
}

impl ChildList {
    fn push(&mut self, surface: WlSurface) {
        let token = self.next_token;
        self.next_token += 1;
        self.live.insert(surface.id(), token);
        self.entries.push((surface, token));
    }

    fn remove(&mut self, id: &ObjectId) {
        #[cfg(test)]
        crate::utils::object_map::test_counters::count_removal();
        if self.live.remove(id).is_some() && self.entries.len() > 2 * self.live.len() {
            self.compact();
        }
    }

    fn compact(&mut self) {
        if self.entries.len() == self.live.len() {
            return;
        }
        #[cfg(test)]
        crate::utils::object_map::test_counters::count_visits(self.entries.len());
        let live = &self.live;
        self.entries
            .retain(|(surface, token)| live.get(&surface.id()) == Some(token));
    }

    fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    /// Current children in stacking order, bottom first.
    fn iter(&self) -> impl DoubleEndedIterator<Item = &WlSurface> + '_ {
        // Without stale entries every entry is current.
        let all_live = self.entries.len() == self.live.len();
        self.entries
            .iter()
            .filter(move |(surface, token)| all_live || self.live.get(&surface.id()) == Some(token))
            .map(|(surface, _)| surface)
    }

    fn drain(&mut self) -> Vec<WlSurface> {
        let children = self.iter().cloned().collect();
        self.entries.clear();
        self.live.clear();
        children
    }

    fn reorder(&mut self, surface: &WlSurface, to: Location, relative_to: &WlSurface) -> Result<(), ()> {
        self.compact();
        let index_of = |entries: &[(WlSurface, u64)], surface: &WlSurface| {
            entries.iter().position(|(s, _)| s.id() == surface.id())
        };
        let my_index = index_of(&self.entries, surface).ok_or(())?;
        let mut other_index = index_of(&self.entries, relative_to).ok_or(())?;
        let me = self.entries.remove(my_index);
        if my_index < other_index {
            other_index -= 1;
        }
        let new_index = match to {
            Location::Before => other_index,
            Location::After => other_index + 1,
        };
        self.entries.insert(new_index, me);
        Ok(())
    }
}

/// Possible actions to do after handling a node during tree traversal
#[derive(Debug)]
pub enum TraversalAction<T> {
    /// Traverse its children as well, providing them the data T
    DoChildren(T),
    /// Skip its children
    SkipChildren,
    /// Stop traversal completely
    Break,
}

impl PrivateSurfaceData {
    // Recursive lifecycle and render walks retain an ancestor frame and lock.
    // Refuse excessive depth before it enters the tree; a larger native stack
    // would only move the failure. An upstream report would make sense.
    pub(super) fn exceeds_subsurface_depth(child: &WlSurface, parent: &WlSurface) -> bool {
        const MAX_DEPTH: usize = 256;
        let mut depth = 1;
        let mut ancestor = Self::get_parent(parent);
        while let Some(surface) = ancestor {
            depth += 1;
            if depth > MAX_DEPTH {
                return true;
            }
            ancestor = Self::get_parent(&surface);
        }
        let mut remaining = vec![(child.clone(), depth)];
        while let Some((surface, depth)) = remaining.pop() {
            if depth > MAX_DEPTH {
                return true;
            }
            remaining.extend(
                Self::get_children(&surface)
                    .into_iter()
                    .map(|child| (child, depth + 1)),
            );
        }
        false
    }

    pub fn new() -> Mutex<PrivateSurfaceData> {
        Mutex::new(PrivateSurfaceData {
            parent: None,
            children: ChildList::default(),
            public_data: SurfaceData {
                role: Default::default(),
                data_map: Default::default(),
                cached_state: MultiCache::new(),
            },
            pending_transaction: Default::default(),
            current_txid: Serial(0),
            pre_commit_hooks: Vec::new(),
            post_commit_hooks: Vec::new(),
            destruction_hooks: Vec::new(),
        })
    }

    /// Initializes the surface, must be called at creation for state coherence
    pub fn init(surface: &WlSurface) {
        let mut my_data = Self::lock_user_data(surface);
        debug_assert!(my_data.children.is_empty());
        my_data.children.push(surface.clone());
    }

    /// Cleans the `as_ref().user_data` of that surface, must be called when it is destroyed
    pub fn cleanup<D: 'static>(state: &mut D, surface_data: &SurfaceUserData, surface: &WlSurface) {
        // Don't hold the lock on `surface_data.inner`, while also locking the parent
        let old_parent = surface_data.inner.lock().unwrap().parent.take();
        if let Some(old_parent) = old_parent {
            // We had a parent, lets unregister ourselves from it
            let old_parent_mutex = &old_parent.data::<SurfaceUserData>().unwrap().inner;
            let mut old_parent_guard = old_parent_mutex.lock().unwrap();
            old_parent_guard.children.remove(&surface.id());
        }

        let my_data_mutex = &surface_data.inner;
        let mut my_data = my_data_mutex.lock().unwrap();
        // orphan all our children
        for child in my_data.children.drain() {
            let child_mutex = &child.data::<SurfaceUserData>().unwrap().inner;
            if std::ptr::eq(child_mutex, my_data_mutex) {
                // This child is ourselves, don't do anything.
                continue;
            }

            let mut child_guard = child_mutex.lock().unwrap();
            child_guard.parent = None;
        }
        // Cached synchronized commits never reached the renderer and plain
        // WlBuffer handles do not release on drop. Retire every assignment,
        // coalescing identities and preserving retained renderer ownership.
        // An upstream report would make sense.
        let renderer = my_data
            .public_data
            .data_map
            .get::<crate::backend::renderer::utils::RendererSurfaceStateUserData>()
            .map(|renderer| renderer.lock().unwrap());
        let mut guard = my_data.public_data.cached_state.get::<SurfaceAttributes>();
        let mut committed = guard.take_committed();
        let assignments = std::iter::once(guard.current().buffer.take())
            .chain(std::iter::once(guard.pending().buffer.take()))
            .chain(
                committed
                    .iter_mut()
                    .map(|(_, attributes)| attributes.buffer.take()),
            );
        let mut seen = std::collections::HashSet::new();
        let buffers = assignments
            .filter_map(|assignment| {
                let Some(BufferAssignment::NewBuffer(buffer)) = assignment else {
                    return None;
                };
                if renderer
                    .as_ref()
                    .and_then(|renderer| renderer.buffer())
                    .is_some_and(|owner| owner == buffer)
                    || !seen.insert(buffer.id())
                {
                    return None;
                }
                Some(buffer)
            })
            .collect::<Vec<_>>();

        let hooks = my_data.destruction_hooks.clone();
        // don't hold the mutex while the hooks are invoked
        drop(guard);
        drop(renderer);
        drop(my_data);
        for buffer in buffers {
            buffer.release();
        }
        for hook in hooks {
            (hook.cb)(state, surface)
        }
    }

    pub fn lock_user_data(surface: &WlSurface) -> MutexGuard<'_, PrivateSurfaceData> {
        surface.data::<SurfaceUserData>().unwrap().inner.lock().unwrap()
    }

    pub fn set_role(surface: &WlSurface, role: &'static str) -> Result<(), AlreadyHasRole> {
        let mut my_data = Self::lock_user_data(surface);
        if my_data.public_data.role.is_some() && my_data.public_data.role != Some(role) {
            return Err(AlreadyHasRole);
        }
        my_data.public_data.role = Some(role);
        Ok(())
    }

    pub fn get_role(surface: &WlSurface) -> Option<&'static str> {
        Self::lock_user_data(surface).public_data.role
    }

    pub fn with_states<T, F: FnOnce(&SurfaceData) -> T>(surface: &WlSurface, f: F) -> T {
        let guard = Self::lock_user_data(surface);
        f(&guard.public_data)
    }

    pub fn add_blocker(surface: &WlSurface, blocker: impl Blocker + Send + 'static) {
        Self::lock_user_data(surface)
            .pending_transaction
            .add_blocker(blocker)
    }

    pub fn remove_pre_commit_hook(surface: &WlSurface, hook_id: HookId) {
        Self::lock_user_data(surface)
            .pre_commit_hooks
            .retain(|hook| hook.id != hook_id);
    }

    pub fn remove_post_commit_hook(surface: &WlSurface, hook_id: HookId) {
        Self::lock_user_data(surface)
            .post_commit_hooks
            .retain(|hook| hook.id != hook_id);
    }

    pub fn remove_destruction_hook(surface: &WlSurface, hook_id: HookId) {
        Self::lock_user_data(surface)
            .destruction_hooks
            .retain(|hook| hook.id != hook_id);
    }

    pub fn add_pre_commit_hook(
        surface: &WlSurface,
        hook: impl Fn(&mut dyn Any, &DisplayHandle, &WlSurface) + Send + Sync + 'static,
    ) -> HookId {
        let hook: Hook<CommitHook> = Hook::new(Arc::new(hook));
        let id = hook.id.clone();
        Self::lock_user_data(surface).pre_commit_hooks.push(hook);
        id
    }

    pub fn add_post_commit_hook(
        surface: &WlSurface,
        hook: impl Fn(&mut dyn Any, &DisplayHandle, &WlSurface) + Send + Sync + 'static,
    ) -> HookId {
        let hook: Hook<CommitHook> = Hook::new(Arc::new(hook));
        let id = hook.id.clone();
        Self::lock_user_data(surface).post_commit_hooks.push(hook);
        id
    }

    pub fn add_destruction_hook(
        surface: &WlSurface,
        hook: impl Fn(&mut dyn Any, &WlSurface) + Send + Sync + 'static,
    ) -> HookId {
        let hook: Hook<DestructionHook> = Hook::new(Arc::new(hook));
        let id = hook.id.clone();
        Self::lock_user_data(surface).destruction_hooks.push(hook);
        id
    }

    pub fn invoke_pre_commit_hooks<D: 'static>(state: &mut D, dh: &DisplayHandle, surface: &WlSurface) {
        // don't hold the mutex while the hooks are invoked
        let hooks = Self::lock_user_data(surface).pre_commit_hooks.clone();
        for hook in hooks {
            (hook.cb)(state, dh, surface);
        }
    }

    pub fn invoke_post_commit_hooks<D: 'static>(state: &mut D, dh: &DisplayHandle, surface: &WlSurface) {
        // don't hold the mutex while the hooks are invoked
        let hooks = Self::lock_user_data(surface).post_commit_hooks.clone();
        for hook in hooks {
            (hook.cb)(state, dh, surface);
        }
    }

    fn commit_sync_surface_tree(
        surface: &WlSurface,
        parent_transaction: &PendingTransaction,
        dh: &DisplayHandle,
    ) {
        let children = PrivateSurfaceData::get_children(surface);
        let mut my_data = Self::lock_user_data(surface);

        for child in children {
            Self::commit_sync_surface_tree(&child, &my_data.pending_transaction, dh);
        }

        let current_txid = my_data.current_txid;
        my_data
            .public_data
            .cached_state
            .commit_only::<SubsurfaceCachedState>(Some(current_txid), dh);
        my_data
            .pending_transaction
            .insert_state(surface.clone(), current_txid);

        let child_tx = std::mem::take(&mut my_data.pending_transaction);
        child_tx.merge_into(parent_transaction);
        my_data.current_txid.0 = my_data.current_txid.0.wrapping_add(1);
    }

    pub fn commit<C: CompositorHandler + 'static>(surface: &WlSurface, dh: &DisplayHandle, state: &mut C) {
        let is_sync = is_effectively_sync(surface);
        let children = PrivateSurfaceData::get_children(surface);
        let mut my_data = Self::lock_user_data(surface);
        // commit our state
        let current_txid = my_data.current_txid;
        my_data.public_data.cached_state.commit(Some(current_txid), dh);
        // take all our children state into our pending transaction
        for child in children {
            // if the child is effectively sync, take its state
            // this is the case if either we are effectively sync, or the child is explicitly sync
            let mut child_data = Self::lock_user_data(&child);
            let is_child_sync = child_data
                .public_data
                .data_map
                .get::<super::handlers::SubsurfaceState>()
                .map(|s| s.sync.load(Ordering::Acquire))
                .unwrap_or(false);

            // if we are not sync, but the child is we also have to commit the complete child surface tree
            if !is_sync && is_child_sync {
                std::mem::drop(child_data);
                Self::commit_sync_surface_tree(&child, &my_data.pending_transaction, dh);
            } else if is_sync || is_child_sync {
                let child_tx = std::mem::take(&mut child_data.pending_transaction);
                child_tx.merge_into(&my_data.pending_transaction);
                child_data.current_txid.0 = child_data.current_txid.0.wrapping_add(1);
            }
        }
        my_data
            .pending_transaction
            .insert_state(surface.clone(), current_txid);
        my_data.current_txid.0 = my_data.current_txid.0.wrapping_add(1);
        if !is_sync {
            let tx = std::mem::take(&mut my_data.pending_transaction);
            drop(my_data);
            Self::submit_transactions(surface, vec![tx], dh, state);
        }
    }

    /// Queue committed state without making a new commit. Both ordinary
    /// commits and synchronization changes release every lock before apply.
    fn submit_transactions<C: CompositorHandler + 'static>(
        surface: &WlSurface,
        transactions: Vec<PendingTransaction>,
        dh: &DisplayHandle,
        state: &mut C,
    ) {
        let Some(client) = surface.client() else {
            return;
        };
        let ready = {
            let mut guard = state.client_compositor_state(&client).queue.lock().unwrap();
            let queue = guard.get_or_insert_with(TransactionQueue::default);
            for tx in transactions {
                queue.append(tx.finalize());
            }
            queue.take_ready()
        };
        for tx in ready {
            tx.apply(dh, state);
        }
    }

    /// Release only updates already committed while inherited synchronization
    /// was active. Pending cache state, hooks and commit serials are untouched.
    pub fn release_desynchronized<C: CompositorHandler + 'static>(
        surface: &WlSurface,
        dh: &DisplayHandle,
        state: &mut C,
    ) {
        fn collect(surface: &WlSurface, transactions: &mut Vec<PendingTransaction>) {
            let children = PrivateSurfaceData::get_children(surface);
            {
                let mut data = PrivateSurfaceData::lock_user_data(surface);
                if !data.pending_transaction.is_empty() {
                    transactions.push(std::mem::take(&mut data.pending_transaction));
                }
            }
            for child in children {
                let explicit_sync = PrivateSurfaceData::with_states(&child, |states| {
                    states
                        .data_map
                        .get::<super::handlers::SubsurfaceState>()
                        .is_some_and(|state| state.sync.load(Ordering::Acquire))
                });
                if !explicit_sync {
                    collect(&child, transactions);
                }
            }
        }
        let mut transactions = Vec::new();
        collect(surface, &mut transactions);
        if !transactions.is_empty() {
            Self::submit_transactions(surface, transactions, dh, state);
        }
    }

    /// Checks if the first surface is an ancestor of the second
    pub fn is_ancestor(a: &WlSurface, b: &WlSurface) -> bool {
        let b_guard = Self::lock_user_data(b);
        if let Some(ref parent) = b_guard.parent {
            if parent.id() == a.id() {
                true
            } else {
                let parent = parent.clone();
                std::mem::drop(b_guard);
                Self::is_ancestor(a, &parent)
            }
        } else {
            false
        }
    }

    /// Sets the parent of a surface
    ///
    /// if this surface already has a role, does nothing and fails, otherwise
    /// its role is now to be a subsurface
    pub fn set_parent(child: &WlSurface, parent: &WlSurface) -> Result<(), AlreadyHasRole> {
        // debug_assert!(child.as_ref().is_alive());
        // debug_assert!(parent.as_ref().is_alive());
        Self::check_parent(child, parent)?;

        // change child's parent
        {
            let mut child_guard = Self::lock_user_data(child);
            child_guard.public_data.role = Some(SUBSURFACE_ROLE);
            child_guard.parent = Some(parent.clone());
        }
        // register child to new parent
        Self::lock_user_data(parent).children.push(child.clone());

        Ok(())
    }

    /// Whether `child` may become a subsurface of `parent`, changing nothing.
    ///
    /// Refuses a child that is the parent itself or one of its ancestors, has
    /// another role, or already has a parent. Requests are dispatched on one
    /// thread, so [`Self::set_parent`] right after it sees the same answer.
    pub(super) fn check_parent(child: &WlSurface, parent: &WlSurface) -> Result<(), AlreadyHasRole> {
        // ensure the child is not the parent itself or its ancestor
        if child == parent || Self::is_ancestor(child, parent) {
            return Err(AlreadyHasRole);
        }
        let child_guard = Self::lock_user_data(child);
        // if surface already has a role, it cannot become a subsurface
        if child_guard.public_data.role.is_some() && child_guard.public_data.role != Some(SUBSURFACE_ROLE) {
            return Err(AlreadyHasRole);
        }
        // ensure the child doesn't have a parent already set by a previous
        // wl_subcompositor.get_subsurface request
        if child_guard.parent.is_some() {
            return Err(AlreadyHasRole);
        }
        Ok(())
    }

    /// Remove a pre-existing parent of this child
    ///
    /// Does nothing if it has no parent
    pub fn unset_parent(child: &WlSurface) {
        let old_parent = Self::lock_user_data(child).parent.take();
        // unregister from our parent
        if let Some(old_parent) = old_parent {
            Self::lock_user_data(&old_parent).children.remove(&child.id());
        }
    }

    /// Retrieve the parent surface (if any) of this surface
    pub fn get_parent(child: &WlSurface) -> Option<WlSurface> {
        Self::lock_user_data(child).parent.clone()
    }

    /// Retrieve the children surface (if any) of this surface
    pub fn get_children(parent: &WlSurface) -> Vec<WlSurface> {
        Self::lock_user_data(parent)
            .children
            .iter()
            .filter(|s| s.id() != parent.id())
            .cloned()
            .collect()
    }

    /// Reorders a surface relative to one of its sibling
    ///
    /// Fails if `relative_to` is not a sibling or parent of `surface`.
    pub fn reorder(surface: &WlSurface, to: Location, relative_to: &WlSurface) -> Result<(), ()> {
        if surface == relative_to {
            return Err(());
        }
        let parent = Self::get_parent(surface).ok_or(())?;
        let reordered = Self::lock_user_data(&parent)
            .children
            .reorder(surface, to, relative_to);
        reordered
    }
}

impl PrivateSurfaceData {
    /// Access sequentially the attributes associated with a surface tree,
    /// in a depth-first order.
    ///
    /// Note that an internal lock is taken during access of this data,
    /// so the tree cannot be manipulated at the same time.
    ///
    /// The first callback determines if this node children should be processed or not.
    ///
    /// The second actually does the processing, being called on children in display depth
    /// order.
    ///
    /// The third is called once all the children of a node has been processed (including itself), only if the first
    /// returned `DoChildren`, and gives an opportunity to early stop
    pub fn map_tree<F1, F2, F3, T>(
        surface: &WlSurface,
        initial: &T,
        mut filter: F1,
        mut processor: F2,
        mut post_filter: F3,
        reverse: bool,
    ) where
        F1: FnMut(&WlSurface, &SurfaceData, &T) -> TraversalAction<T>,
        F2: FnMut(&WlSurface, &SurfaceData, &T),
        F3: FnMut(&WlSurface, &SurfaceData, &T) -> bool,
    {
        Self::map(
            surface,
            initial,
            &mut filter,
            &mut processor,
            &mut post_filter,
            reverse,
        );
    }

    // helper function for map_tree
    fn map<F1, F2, F3, T>(
        surface: &WlSurface,
        initial: &T,
        filter: &mut F1,
        processor: &mut F2,
        post_filter: &mut F3,
        reverse: bool,
    ) -> bool
    where
        F1: FnMut(&WlSurface, &SurfaceData, &T) -> TraversalAction<T>,
        F2: FnMut(&WlSurface, &SurfaceData, &T),
        F3: FnMut(&WlSurface, &SurfaceData, &T) -> bool,
    {
        let data_guard = &mut *Self::lock_user_data(surface);
        // call the filter on ourselves
        match filter(surface, &data_guard.public_data, initial) {
            TraversalAction::DoChildren(t) => {
                // loop over children
                if reverse {
                    for c in data_guard.children.iter().rev() {
                        if c.id() == surface.id() {
                            processor(surface, &data_guard.public_data, initial);
                        } else if !Self::map(c, &t, filter, processor, post_filter, true) {
                            return false;
                        }
                    }
                } else {
                    for c in data_guard.children.iter() {
                        if c.id() == surface.id() {
                            processor(surface, &data_guard.public_data, initial);
                        } else if !Self::map(c, &t, filter, processor, post_filter, false) {
                            return false;
                        }
                    }
                }
                post_filter(surface, &data_guard.public_data, initial)
            }
            TraversalAction::SkipChildren => {
                // still process ourselves
                processor(surface, &data_guard.public_data, initial);
                true
            }
            TraversalAction::Break => false,
        }
    }
}

/// The latest surface state suggest by wl_compositor `v6` events.
#[derive(Debug)]
pub struct SuggestedSurfaceState {
    /// Latest scale sent via `wl_surface::preferred_buffer_scale`.
    pub scale: i32,
    /// Latest transform sent via `wl_surface::preferred_buffer_transform`.
    pub transform: Transform,
}

impl Default for SuggestedSurfaceState {
    fn default() -> Self {
        Self {
            scale: 1,
            transform: Transform::Normal,
        }
    }
}

#[cfg(test)]
mod robustness_tests {
    use super::*;
    use crate::wayland::test_support::Fixture;
    fn synchronized_child(f: &mut Fixture) -> (WlSurface, WlSurface, u32) {
        let manager = f.bind_global::<wayland_server::protocol::wl_subcompositor::WlSubcompositor>(1);
        let parent = f.surface();
        let child = f.surface();
        let role = f.new_id();
        f.request(
            manager.id().protocol_id(),
            1,
            &[role, child.id().protocol_id(), parent.id().protocol_id()],
        );
        (parent, child, role)
    }

    fn attach_commit(
        f: &mut Fixture,
        surface: &WlSurface,
        buffer: &wayland_server::protocol::wl_buffer::WlBuffer,
    ) -> u32 {
        f.request(surface.id().protocol_id(), 1, &[buffer.id().protocol_id(), 0, 0]);
        let callback = f.new_id();
        f.request(surface.id().protocol_id(), 3, &[callback]);
        f.request(surface.id().protocol_id(), 6, &[]);
        callback
    }

    #[test]
    fn destroyed_synchronized_commits_release_each_unused_buffer_once_without_applying() {
        let mut f = Fixture::new();
        let (parent, child, role) = synchronized_child(&mut f);
        let first = f.shm_buffer();
        let second = f.shm_buffer();
        let mut callbacks = Vec::new();
        for buffer in [&first, &second, &first] {
            callbacks.push(attach_commit(&mut f, &child, buffer));
        }
        assert!(!f.state.commits.contains(&child));
        assert!(!f.events().iter().any(
            |event| event.object == first.id().protocol_id() || event.object == second.id().protocol_id()
        ));
        f.request(role, 0, &[]);
        f.request(child.id().protocol_id(), 0, &[]);
        let events = f.events();
        for buffer in [&first, &second] {
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.object == buffer.id().protocol_id() && event.opcode == 0)
                    .count(),
                1
            );
        }
        assert!(!events.iter().any(|event| callbacks.contains(&event.object)));
        f.request(parent.id().protocol_id(), 6, &[]);
        assert!(!f.state.commits.contains(&child));
        assert!(!f
            .events()
            .iter()
            .any(|event| event.object == first.id().protocol_id()
                || event.object == second.id().protocol_id()
                || callbacks.contains(&event.object)));
    }

    #[test]
    fn abandoned_assignment_aliases_wait_for_the_retained_renderer_owner() {
        use crate::backend::renderer::utils::{on_commit_buffer_handler, RendererSurfaceStateUserData};
        let mut f = Fixture::new();
        let (parent, child, role) = synchronized_child(&mut f);
        let buffer = f.shm_buffer();
        attach_commit(&mut f, &child, &buffer);
        f.request(parent.id().protocol_id(), 6, &[]);
        on_commit_buffer_handler::<crate::wayland::test_support::State>(&parent);
        let retained = PrivateSurfaceData::with_states(&child, |states| {
            states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .unwrap()
                .lock()
                .unwrap()
                .buffer()
                .unwrap()
                .clone()
        });
        attach_commit(&mut f, &child, &buffer);
        f.events();
        f.request(role, 0, &[]);
        f.request(child.id().protocol_id(), 0, &[]);
        assert!(!f
            .events()
            .iter()
            .any(|event| event.object == buffer.id().protocol_id()));
        drop(retained);
        assert_eq!(
            f.events()
                .iter()
                .filter(|event| event.object == buffer.id().protocol_id() && event.opcode == 0)
                .count(),
            1
        );
    }

    #[test]
    fn subsurface_admission_bounds_every_tree_walk_on_a_small_stack() {
        std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                use wayland_server::protocol::wl_subcompositor::WlSubcompositor;
                let mut f = Fixture::new();
                let subcompositor = f.bind_global::<WlSubcompositor>(1);
                let root = f.surface();
                let mut parent = root.clone();
                let mut roles = Vec::new();
                for _ in 0..256 {
                    let child = f.surface();
                    let id = f.new_id();
                    f.request(
                        subcompositor.id().protocol_id(),
                        1,
                        &[id, child.id().protocol_id(), parent.id().protocol_id()],
                    );
                    assert_eq!(PrivateSurfaceData::get_parent(&child), Some(parent));
                    roles.push(id);
                    parent = child;
                }
                for reverse in [false, true] {
                    let mut count = 0;
                    PrivateSurfaceData::map_tree(
                        &root,
                        &(),
                        |_, _, _| TraversalAction::DoChildren(()),
                        |_, _, _| count += 1,
                        |_, _, _| true,
                        reverse,
                    );
                    assert_eq!(count, 257);
                }
                assert!(PrivateSurfaceData::is_ancestor(&root, &parent));
                f.request(root.id().protocol_id(), 6, &[]);
                for role in roles {
                    f.request(role, 5, &[]);
                }
                assert!(!is_effectively_sync(&parent));
                PrivateSurfaceData::release_desynchronized(&root, &f.handle(), &mut f.state);
                f.request(parent.id().protocol_id(), 6, &[]);

                let child = f.surface();
                let id = f.new_id();
                f.events();
                f.request(
                    subcompositor.id().protocol_id(),
                    1,
                    &[id, child.id().protocol_id(), parent.id().protocol_id()],
                );
                let error = f
                    .events()
                    .into_iter()
                    .find(|event| event.object == 1 && event.opcode == 0)
                    .expect("one excessive level disconnects the requesting client");
                assert_eq!(u32::from_ne_bytes(error.payload[4..8].try_into().unwrap()), 0);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn admission_counts_the_height_of_an_existing_detached_subtree() {
        let mut f = Fixture::new();
        let root = f.surface();
        let mut parent = root.clone();
        for _ in 0..255 {
            let child = f.surface();
            PrivateSurfaceData::set_parent(&child, &parent).unwrap();
            parent = child;
        }
        let detached = f.surface();
        assert!(!PrivateSurfaceData::exceeds_subsurface_depth(&detached, &parent));
        let grandchild = f.surface();
        PrivateSurfaceData::set_parent(&grandchild, &detached).unwrap();
        assert!(PrivateSurfaceData::exceeds_subsurface_depth(&detached, &parent));
        PrivateSurfaceData::unset_parent(&parent);
        assert!(!PrivateSurfaceData::exceeds_subsurface_depth(&detached, &parent));
    }

    #[test]
    fn a_cyclic_subsurface_on_a_deep_tree_is_refused_as_a_role_error() {
        use wayland_server::protocol::wl_subcompositor::WlSubcompositor;
        let mut f = Fixture::new();
        let subcompositor = f.bind_global::<WlSubcompositor>(1);
        let root = f.surface();
        let mut parent = root.clone();
        for _ in 0..200 {
            let child = f.surface();
            PrivateSurfaceData::set_parent(&child, &parent).unwrap();
            parent = child;
        }
        // Counted alone, the cycle would pass for excessive nesting.
        assert!(PrivateSurfaceData::exceeds_subsurface_depth(&root, &parent));
        f.events();
        let id = f.new_id();
        f.request(
            subcompositor.id().protocol_id(),
            1,
            &[id, root.id().protocol_id(), parent.id().protocol_id()],
        );
        let error = f
            .events()
            .into_iter()
            .find(|event| event.object == 1 && event.opcode == 0)
            .expect("a cyclic request disconnects the requesting client");
        assert_eq!(u32::from_ne_bytes(error.payload[4..8].try_into().unwrap()), 0);
        let length = u32::from_ne_bytes(error.payload[8..12].try_into().unwrap()) as usize;
        assert_eq!(&error.payload[12..12 + length - 1], b"Surface already has a role.");
        assert_eq!(f.state.subsurface_nesting_refusals, 0);
        assert_eq!(PrivateSurfaceData::get_parent(&root), None);
    }

    #[test]
    fn destroying_a_region_set_elsewhere_copies_none_of_its_rectangles() {
        let mut f = Fixture::new();
        let region = f.region();
        f.request(region.id().protocol_id(), 1, &[0, 0, 10, 10]);
        let shared = crate::wayland::compositor::get_region_attributes(&region);
        f.request(region.id().protocol_id(), 0, &[]);
        let data = region.data::<crate::wayland::compositor::RegionUserData>().unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &shared.rects,
            &data.inner.lock().unwrap().rects
        ));
        assert!(f.events().iter().all(|event| event.object != 1));
    }

    #[test]
    fn self_relative_subsurface_ordering_is_rejected_without_mutation() {
        let mut f = Fixture::new();
        let parent = f.surface();
        let child = f.surface();
        PrivateSurfaceData::set_parent(&child, &parent).unwrap();
        let before = PrivateSurfaceData::lock_user_data(&parent).children.clone();
        for to in [Location::Before, Location::After] {
            assert_eq!(PrivateSurfaceData::reorder(&child, to, &child), Err(()));
            assert_eq!(PrivateSurfaceData::lock_user_data(&parent).children, before);
        }
        PrivateSurfaceData::lock_user_data(&parent)
            .children
            .remove(&child.id());
        assert_eq!(
            PrivateSurfaceData::reorder(&child, Location::After, &parent),
            Err(())
        );
    }
}

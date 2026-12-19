/// Common iterator types
use wayland_server::{backend::ClientId, Resource, Weak};

use std::{fmt, sync::MutexGuard};

use super::object_map::ObjectMap;

/// Iterator helper over a mutex of client objects
///
/// SeedDesk patch: the objects live in an [`ObjectMap`], walked by position
/// while the guard is held, instead of a vector slice iterator transmuted to
/// a static lifetime.
pub struct LockedClientObjsIter<'a, T: 'static, G> {
    guard: MutexGuard<'a, G>,
    objects: fn(&G) -> &ObjectMap<Weak<T>>,
    client: ClientId,
    next: usize,
}

pub(crate) fn new_locked_obj_iter_from_map<T: Resource + 'static>(
    guard: MutexGuard<'_, ObjectMap<Weak<T>>>,
    client: ClientId,
) -> impl Iterator<Item = T> + '_ {
    new_locked_obj_iter(guard, client, |guard| guard)
}

pub(crate) fn new_locked_obj_iter<T: Resource + 'static, G>(
    guard: MutexGuard<'_, G>,
    client: ClientId,
    objects: fn(&G) -> &ObjectMap<Weak<T>>,
) -> impl Iterator<Item = T> + '_ {
    LockedClientObjsIter {
        guard,
        objects,
        client,
        next: 0,
    }
}

impl<T: Resource + 'static, G> Iterator for LockedClientObjsIter<'_, T, G> {
    type Item = T;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let slot = (self.objects)(&self.guard).slot(self.next)?;
            self.next += 1;
            if let Some(object) = slot
                .and_then(|object| object.upgrade().ok())
                .filter(|object| object.client().is_some_and(|c| c.id() == self.client))
            {
                return Some(object);
            }
        }
    }
}

impl<T, G: fmt::Debug> fmt::Debug for LockedClientObjsIter<'_, T, G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LockedClientObjsIter")
            .field("inner", &*self.guard)
            .finish()
    }
}

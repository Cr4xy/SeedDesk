//! Lazy projection for visible owned menu rows. One worker/store reads the
//! exact owned revision; drawing receives pixels, never a filesystem path.
use super::super::dynamic_launcher_activation::Selection;
use super::*;
use crate::dynamic_launcher::invocation;

const ENTRIES: usize = 64;
const SCALED: usize = 32;
const VISIBLE: usize = 32;
// Worker images are <=128*128 RGBA (64 KiB), so decoded cache <=4 MiB.
// Scaled images <=128*128 and <=1024 runs: <=2 MiB raster +640 KiB runs.
type Key = (String, String);
#[derive(Default)]
pub(super) struct Cache {
    revision: u64,
    entries: BTreeMap<Key, Option<Arc<seeddesk_core::icon::Bitmap>>>,
    order: VecDeque<Key>,
    scaled: BTreeMap<(Key, u32), Option<Rc<ProgramPicture>>>,
    scaled_order: VecDeque<(Key, u32)>,
}
impl Cache {
    fn fresh(&mut self) {
        if self.revision != program::catalog_revision() || program::catalog_refresh_pending() {
            *self = Self {
                revision: program::catalog_revision(),
                ..Self::default()
            };
        }
    }
    fn touch(&mut self, key: &Key) {
        self.order.retain(|held| held != key);
        self.order.push_back(key.clone());
    }
    fn insert(&mut self, key: Key, bitmap: Option<Arc<seeddesk_core::icon::Bitmap>>) {
        if self.entries.len() >= ENTRIES && !self.entries.contains_key(&key) {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
                self.scaled.retain(|(key, _), _| *key != old);
                self.scaled_order.retain(|(key, _)| *key != old);
            }
        }
        self.touch(&key);
        self.entries.insert(key, bitmap);
    }
    pub(super) fn picture(
        &mut self,
        id: &str,
        path: &str,
        size: u32,
    ) -> Option<Rc<ProgramPicture>> {
        self.fresh();
        if program::catalog_refresh_pending() {
            return None;
        }
        let key = (id.to_owned(), path.to_owned());
        let bitmap = Arc::clone(self.entries.get(&key)?.as_ref()?);
        self.touch(&key);
        let scaled_key = (key, size.min(128));
        if let Some(cached) = self.scaled.get(&scaled_key) {
            return cached.clone();
        }
        let built = fitted_picture(&bitmap, scaled_key.1).map(Rc::new);
        if self.scaled.len() >= SCALED {
            if let Some(old) = self.scaled_order.pop_front() {
                self.scaled.remove(&old);
            }
        }
        self.scaled_order.push_back(scaled_key.clone());
        self.scaled.insert(scaled_key, built.clone());
        built
    }
}
pub(super) struct Request {
    selector: invocation::Selector,
    selection: Selection,
    deadline: u64,
}
pub(super) struct Active {
    id: u64,
    key: Key,
    selection: Selection,
    deadline: u64,
}
pub(super) fn read(
    request: Request,
    worker: &worker::Worker,
) -> Option<Arc<seeddesk_core::icon::Bitmap>> {
    if clock()? >= request.deadline {
        return None;
    }
    let bitmap = worker
        .project_icon(&request.selector, &request.selection)
        .ok()?;
    (clock()? < request.deadline).then_some(bitmap)
}
/// Only currently visible Start rows request IO. Catalog construction, search
/// and drawing do no decoding and do not walk arbitrary Icon paths.
pub(super) fn visible(state: &DesktopState) -> Vec<program::Application> {
    let Some((_, output)) = open_menu_output(state) else {
        return Vec::new();
    };
    let (catalog, items) = menu_list();
    let Some(layout) = menu_layout_of(output, &items, &menu_session()) else {
        return Vec::new();
    };
    layout
        .rows
        .iter()
        .filter_map(|row| {
            let item = items.get(*layout.matched.get(row.matched)?)?;
            let MenuAction::LaunchEntry(index) = item.action else {
                return None;
            };
            catalog
                .get(index)
                .filter(|app| {
                    Path::new(&app.icon).is_absolute()
                        && app.command.len() == 5
                        && app.command[1] == seeddesk_core::activation_exports::EXEC_ARGUMENT
                        && app.command[3] == invocation::EXPORT_RECIPE
                })
                .cloned()
        })
        .take(VISIBLE)
        .collect()
}
impl Runtime {
    pub(super) fn dispatch_icon(
        &mut self,
        state: &mut DesktopState,
        visible: &[program::Application],
        now: u64,
    ) {
        self.icon_cache.fresh();
        if self.reading.is_some()
            || !self.pending.is_empty()
            || !self.activations.is_empty()
            || !self.deferred.is_empty()
            || program::catalog_refresh_pending()
        {
            return;
        }
        let (Some(frontend), Some(root)) = (&self.frontend, &self.data_root) else {
            return;
        };
        for application in visible {
            let Some(selector) = activations::selector(application, frontend) else {
                continue;
            };
            let key = (application.desktop_id.clone(), application.icon.clone());
            if self.icon_cache.entries.contains_key(&key) {
                self.icon_cache.touch(&key);
                continue;
            }
            let Some(selection) = Selection::capture(root, selector.desktop_file_id()) else {
                continue;
            };
            let Some(id) = super::super::desktop_intent::allocate_request() else {
                return;
            };
            let Some(deadline) = now.checked_add(SOURCE_MICROS) else {
                return;
            };
            let active = Active {
                id,
                key: key.clone(),
                selection: selection.clone(),
                deadline,
            };
            let job = SourceJob {
                request: JobKey::Icon(id),
                preparation: None,
                icons: Vec::new(),
                data_root: self.data_root.clone(),
                stage: None,
                discard: Vec::new(),
                pictures: Vec::new(),
                install: None,
                owned: None,
                activation: None,
                icon: Some(Request {
                    selector,
                    selection,
                    deadline,
                }),
            };
            if self.submit(job) {
                self.reading = Some(JobKey::Icon(id));
                self.icon_read = Some(active);
                request_wake(state, 50_000);
            }
            return;
        }
    }
    pub(super) fn adopt_icon(
        &mut self,
        id: u64,
        bitmap: Option<Arc<seeddesk_core::icon::Bitmap>>,
        now: u64,
    ) {
        let Some(active) = self.icon_read.take() else {
            return;
        };
        if active.id != id || !active.selection.current() {
            return;
        }
        self.icon_cache.fresh();
        // Cache None on expired read to prevent an idle retry loop.
        self.icon_cache.insert(
            active.key,
            bitmap.filter(|bitmap| {
                now < active.deadline
                    && bitmap.width <= 128
                    && bitmap.height <= 128
                    && bitmap.pixels.len() <= 128 * 128
            }),
        );
    }
    pub(super) fn icon_waiting(&self, now: u64) -> bool {
        self.icon_read
            .as_ref()
            .is_some_and(|active| now < active.deadline)
    }
}
pub(in crate::desktop) fn picture(id: &str, path: &str, size: u32) -> Option<Rc<ProgramPicture>> {
    RUNTIME.with(|held| {
        held.borrow_mut()
            .as_mut()?
            .icon_cache
            .picture(id, path, size)
    })
}

#[cfg(test)]
#[path = "dynamic_launcher_icons_tests.rs"]
mod tests;

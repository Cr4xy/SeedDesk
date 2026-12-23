//! The **Pinned** section of the sidebar: the folders a person keeps at hand, how they are pinned,
//! ordered, called and let go of, and what a folder that is not there right now still offers.
use super::*;
use crate::pinned::{Ask, At, Change, Found, Id, Pin, Store, Trouble};
use crate::remote_places::FileRequestPolicy;
use crate::stable_list::StableList;

/// Stands for the sidebar in a [`DropTarget`], as Trash's own name stands for
/// Trash: a drop there pins folders and moves nothing.
pub(super) const VIEW: &str = "pinned:";

#[derive(Default)]
pub(super) struct Pinned {
    store: Option<Store>,
    shown: Vec<Pin>,
    /// What other windows changed waits while the sidebar is in use.
    stable: StableList<Vec<Pin>>,
    /// What was found of each folder; nothing is said of one until then.
    found: HashMap<PathBuf, Result<bool, String>>,
    /// The row the keys stand on.
    keys: Option<Id>,
    /// Something that can be pinned is being carried over the window.
    offered: bool,
    /// What was dropped there is still being read or written down.
    taking: bool,
    /// What is being carried out of this window holds no folder.
    carrying_no_folder: bool,
}

/// Whether `path` is a folder a pin can lead to another day: not Trash, and
/// not one that stands only while a connection or a device does.
pub(super) fn lasting(policy: &FileRequestPolicy, path: &Path) -> bool {
    path.is_absolute()
        && !managed_session_path(path)
        && !policy.projected(path)
        && policy.changeable_object(path).is_none()
}

fn says_nothing_is_there(reason: &str) -> bool {
    [rustix::io::Errno::NOENT, rustix::io::Errno::NOTDIR]
        .iter()
        .any(|errno| std::io::Error::from(*errno).to_string() == reason)
}

impl App {
    pub const PINNED_ACTION: WidgetSource = widget_source!(Action);

    /// Show the folders pinned in `store`, and keep there what is pinned from
    /// now on. Looking whether they are there waits for the worker.
    pub fn remember_pinned_in(&mut self, store: &Store) {
        self.pinned.store = Some(store.clone());
        match store.recall() {
            Ok(pins) => self.show_pins(pins),
            Err(trouble) => self.say_pinned_trouble(trouble),
        }
        self.look_for_pins();
    }

    /// The document the pinned folders are kept in, for the window to follow.
    pub fn pinned_document(&self) -> Option<&Path> {
        self.pinned.store.as_ref().map(Store::path)
    }

    /// Another window may have pinned something, and a drive may have come or
    /// gone.
    pub fn refresh_pinned(&mut self) {
        if let Some(store) = self.pinned.store.clone() {
            self.requests.push(Request::Pinned(Ask::Read(store)));
            self.look_for_pins();
        }
    }

    pub(super) fn look_for_pins(&mut self) {
        let paths: Vec<_> = self
            .pinned
            .shown
            .iter()
            .map(|pin| pin.path.clone())
            .collect();
        if !paths.is_empty() {
            self.requests.push(Request::Pinned(Ask::Probe(paths)));
        }
    }

    pub fn pins(&self) -> &[Pin] {
        &self.pinned.shown
    }

    pub(super) fn pin_of(&self, id: Id) -> Option<&Pin> {
        self.pinned.shown.iter().find(|pin| pin.id == id)
    }

    fn pin_to(&self, path: &Path) -> Option<&Pin> {
        self.pinned.shown.iter().find(|pin| pin.path == path)
    }

    /// Whether a pinned folder can be opened as far as is known. One that has
    /// not been looked at yet is not called missing.
    pub(crate) fn pin_available(&self, pin: &Pin) -> bool {
        !matches!(self.pinned.found.get(&pin.path), Some(Ok(false) | Err(_)))
    }

    pub(crate) fn pin_has_keys(&self, id: Id) -> bool {
        self.pinned.keys == Some(id) && self.focus == Focus::List
    }

    /// Whether the section stands in the sidebar: with something pinned, or
    /// while a folder that could be is carried over the window.
    pub(crate) fn pinned_section(&self) -> bool {
        !self.pinned.shown.is_empty() || self.pinned.offered || self.pinned.taking
    }

    /// Whether a folder can be pinned from a menu: it is none yet, and it can
    /// be there another day.
    pub(super) fn can_pin(&self, path: &Path) -> bool {
        self.pinned.store.is_some() && self.pin_to(path).is_none() && self.lasting_folder(path)
    }

    pub(super) fn can_pin_open_folder(&self) -> bool {
        !self.searching() && self.can_pin(&self.directory)
    }

    pub(super) fn is_pinned(&self, path: &Path) -> bool {
        self.pin_to(path).is_some()
    }

    pub(super) fn pin_folder(&mut self, path: PathBuf) {
        if self.can_pin(&path) {
            self.change_pins(Change::Pin {
                paths: vec![path],
                at: At::Anywhere,
            });
        }
    }

    pub(super) fn unpin_folder(&mut self, path: &Path) {
        if let Some(id) = self.pin_to(path).map(|pin| pin.id) {
            self.change_pins(Change::Unpin { id });
        }
    }

    pub(super) fn change_pins(&mut self, change: Change) {
        if let Some(store) = self.pinned.store.clone() {
            self.requests
                .push(Request::Pinned(Ask::Change(store, change)));
        }
    }

    /// Whether a pin can go one place up or down.
    pub(super) fn can_move_pin(&self, id: Id, up: bool) -> bool {
        let end = if up {
            self.pinned.shown.first()
        } else {
            self.pinned.shown.last()
        };
        self.pin_of(id).is_some() && end.is_some_and(|end| end.id != id)
    }

    pub(crate) fn pinned_found(&mut self, found: Found) -> bool {
        match found {
            Found::Pins { pins, own } => {
                let stood = self.pinned_section();
                if own {
                    self.pinned.taking = false;
                }
                let pins = match pins {
                    Ok(pins) => pins,
                    Err(trouble) => {
                        self.say_pinned_trouble(trouble);
                        return true;
                    }
                };
                // What the person just did shows at once, though a held press
                // still lands on what it was pressed on.
                if own && self.press.armed().is_none() {
                    self.pinned.stable.discard_pending();
                    self.show_pins(pins);
                    return true;
                }
                let in_use = self.pins_in_use();
                self.pinned.stable.pointer(in_use);
                match self.pinned.stable.offer(pins) {
                    Some(pins) if pins != self.pinned.shown => {
                        self.show_pins(pins);
                        true
                    }
                    _ => stood != self.pinned_section(),
                }
            }
            Found::Probed { path, present } => {
                if self.pinned.found.get(&path) == Some(&present) || !self.is_pinned(&path) {
                    return false;
                }
                self.pinned.found.insert(path, present);
                true
            }
        }
    }

    /// A row stays where it is while the pointer is in the sidebar, and what a
    /// menu says about pinning stays while the menu is open.
    fn pins_in_use(&self) -> bool {
        self.sidebar_pointed_at() || self.context_menu.is_some()
    }

    /// `over` is whether the pointer is in the sidebar.
    pub(super) fn settle_pins(&mut self, over: bool) -> bool {
        let in_use = over || self.context_menu.is_some();
        match self.pinned.stable.pointer(in_use) {
            Some(pins) if pins != self.pinned.shown => {
                self.show_pins(pins);
                true
            }
            _ => false,
        }
    }

    pub(super) fn hold_pins(&mut self) {
        self.pinned.stable.press(());
    }

    pub(super) fn release_pins(&mut self) {
        self.pinned.stable.release();
    }

    fn show_pins(&mut self, pins: Vec<Pin>) {
        let new: Vec<_> = pins
            .iter()
            .filter(|pin| !self.is_pinned(&pin.path))
            .map(|pin| pin.path.clone())
            .collect();
        self.pinned.shown = pins;
        let shown = &self.pinned.shown;
        self.pinned
            .found
            .retain(|path, _| shown.iter().any(|pin| pin.path == *path));
        if self.pinned.keys.is_some_and(|id| self.pin_of(id).is_none()) {
            self.pinned.keys = None;
        }
        if !new.is_empty() {
            self.requests.push(Request::Pinned(Ask::Probe(new)));
        }
        self.sidebar_scroll.clamp(layout::sidebar_extent(self));
    }

    fn say_pinned_trouble(&mut self, trouble: Trouble) {
        match trouble {
            Trouble::Unreadable(reason) => {
                self.say_trouble_detail(ui::key("pinned.unreadable"), reason);
            }
            Trouble::Unwritable(reason) => {
                self.say_trouble_detail(ui::key("pinned.unwritten"), reason);
            }
        }
    }

    /// Open a pinned folder. Whether it is there now is found out on the way,
    /// so one that has come back opens however it was last seen.
    pub(super) fn open_pin(&mut self, id: Id) {
        if let Some(path) = self.pin_of(id).map(|pin| pin.path.clone()) {
            self.go(&path);
        }
    }

    /// The folder a navigation could not open, when it is a pinned one: say
    /// why it may be gone, and that the pin stays.
    pub(super) fn pin_could_not_open(&mut self, path: &Path, reason: Option<&str>) -> bool {
        let Some(name) = self.pin_to(path).map(Pin::name) else {
            return false;
        };
        // That nothing is there is what the sentence says already; any other
        // reason stands behind it.
        let reason = reason.filter(|reason| !says_nothing_is_there(reason));
        self.pinned.found.insert(
            path.to_path_buf(),
            reason.map_or(Ok(false), |reason| Err(reason.to_owned())),
        );
        let message = ui::owned("pinned.missing", &[("name", &name)]);
        match reason {
            Some(reason) => self.say_trouble_detail(message, reason.to_owned()),
            None => self.say_trouble(message),
        }
        true
    }

    /// A pinned folder was opened, so it is there.
    pub(super) fn pin_opened(&mut self, path: &Path) {
        if let Some(found) = self.pinned.found.get_mut(path) {
            *found = Ok(true);
        }
    }

    /// The middle button on a pinned folder that is not there.
    pub(super) fn explain_missing_pin(&mut self, target: Target) -> bool {
        let Target::Pinned(id) = target else {
            return false;
        };
        let Some(pin) = self.pin_of(id).filter(|pin| !self.pin_available(pin)) else {
            return false;
        };
        let path = pin.path.clone();
        let reason = match self.pinned.found.get(&path) {
            Some(Err(reason)) => Some(reason.clone()),
            _ => None,
        };
        self.pin_could_not_open(&path, reason.as_deref())
    }

    /// Ask what a pinned folder is to be called here. Nothing on the disk is
    /// renamed by it.
    pub(super) fn begin_pin_label(&mut self, id: Id) {
        let Some(name) = self.pin_of(id).map(Pin::name) else {
            return;
        };
        self.raise_question(
            Dialog::new(
                DialogKind::PinLabel { id },
                ui::key("pinned.rename.title"),
                ui::key("pinned.rename.message"),
            )
            .with_selected_field(Field::new(name))
            .confirming(ui::key("Rename")),
        );
    }

    pub(super) fn label_pin(&mut self, id: Id, label: &str) {
        // A name shown on one line can differ from the folder's own; left as
        // it was offered, it chooses nothing.
        let unchanged = self.pin_of(id).is_some_and(|pin| pin.name() == label);
        if !unchanged {
            self.change_pins(Change::Label {
                id,
                label: Some(label.to_owned()),
            });
        }
    }

    pub(super) fn focus_pin(&mut self, id: Option<Id>) {
        self.pinned.keys = id;
    }

    /// The keys while they stand on a pinned folder. Up from the first goes
    /// back to the folders above.
    pub(super) fn pinned_key(&mut self, key: Key) -> bool {
        let Some(at) = self
            .pinned
            .keys
            .and_then(|id| self.pinned.shown.iter().position(|pin| pin.id == id))
        else {
            return false;
        };
        let last = self.pinned.shown.len() - 1;
        let to = match key {
            Key::Up if at == 0 => {
                self.pinned.keys = None;
                self.folder_keys = true;
                return true;
            }
            Key::Up => at - 1,
            Key::Down => (at + 1).min(last),
            Key::Home | Key::PageUp => 0,
            Key::End | Key::PageDown => last,
            Key::Enter => {
                self.open_pin(self.pinned.shown[at].id);
                return true;
            }
            _ => return false,
        };
        self.pinned.keys = Some(self.pinned.shown[to].id);
        self.reveal_pin(to);
        true
    }

    /// Down from the last folder above goes on to the first pinned one.
    pub(super) fn key_into_pins(&mut self, key: Key) -> bool {
        let at_end = self
            .folder_tree
            .navigation_index()
            .is_some_and(|index| index + 1 == self.folder_tree.row_count());
        if key != Key::Down || !at_end || self.pinned.shown.is_empty() {
            return false;
        }
        self.folder_keys = false;
        self.pinned.keys = Some(self.pinned.shown[0].id);
        self.reveal_pin(0);
        true
    }

    fn reveal_pin(&mut self, index: usize) {
        let sidebar = layout::compute(self).sidebar;
        let Some(row) = sidebar.pinned.get(index) else {
            return;
        };
        let offset = self.sidebar_scroll.offset();
        let above = sidebar.content.y - row.area.y;
        let below = row.area.bottom() - sidebar.content.bottom();
        let to = if above > 0 {
            offset.saturating_sub(above.unsigned_abs() as usize)
        } else if below > 0 {
            offset.saturating_add(below.unsigned_abs() as usize)
        } else {
            return;
        };
        self.sidebar_scroll.set(to, layout::sidebar_extent(self));
    }

    /// The row the keys stand on and where it is, for its menu.
    pub(super) fn keyed_pin(&self) -> Option<(Id, Rect)> {
        let id = self.pinned.keys?;
        let row = layout::compute(self)
            .sidebar
            .pinned
            .into_iter()
            .find(|row| row.id == id)?;
        Some((id, row.area))
    }

    // ---- Carrying folders there ----

    /// What this window is about to carry: whether there can be a folder in
    /// it, which the window it comes to cannot know before it is dropped.
    pub(super) fn note_carried(&mut self, entry: &Entry) {
        self.pinned.carrying_no_folder = self.selection_count() < 2 && !entry.is_directory();
    }

    /// Whatever was carried out of this window has been let go of.
    pub fn drag_ended(&mut self) {
        self.pinned.carrying_no_folder = false;
    }

    fn pins_taken(&self) -> bool {
        self.pinned.store.is_some() && !self.pinned.carrying_no_folder
    }

    /// Something is carried over the window. The empty section appears as it
    /// comes in and stays until it leaves, so nothing moves on the way to it.
    pub(super) fn offer_pinning(&mut self, over: bool) -> bool {
        let stood = self.pinned_section();
        self.pinned.offered = over
            && self.pins_taken()
            && self.dialog.is_none()
            && !self.network.panel_open()
            && !self.projected_root();
        stood != self.pinned_section()
    }

    /// A drop there is being read; the section stays until that is done.
    pub(super) fn take_pins(&mut self, taking: bool) {
        self.pinned.taking = taking;
    }

    /// Where a drop on the section would go: between two rows it pins, and on
    /// a row it goes into that folder. Nothing when the pointer is elsewhere.
    pub(super) fn pinned_drop_at(
        &self,
        layout: &layout::Layout,
        x: f64,
        y: f64,
    ) -> Option<Option<DropTarget>> {
        let sidebar = &layout.sidebar;
        if !sidebar.content.holds(x, y) {
            return None;
        }
        let gap = |index: usize| {
            let before = self.pinned.shown.get(index).map(|pin| pin.id);
            self.pins_taken().then(|| DropTarget {
                into: PathBuf::from(VIEW),
                name: ui::text("pinned.heading").to_owned(),
                mark: Some(Target::PinnedGap(before)),
            })
        };
        if sidebar.pinned_heading.holds(x, y) || sidebar.pinned_hint.holds(x, y) {
            return Some(gap(0));
        }
        let (index, row) = sidebar
            .pinned
            .iter()
            .enumerate()
            .find(|(_, row)| row.area.holds(x, y))?;
        let pin = self.pin_of(row.id)?;
        let into = self.pin_available(pin).then(|| DropTarget {
            into: pin.path.clone(),
            name: pin.name(),
            mark: Some(Target::Pinned(row.id)),
        });
        // The outer quarters of a row are the gaps beside it. One that takes
        // no files is all gap.
        let edge = if into.is_some() {
            row.area.height / 4
        } else {
            row.area.height / 2
        };
        let down = crate::geom::whole_pixel(y) - row.area.y;
        let beside = if down < edge {
            gap(index)
        } else if down >= row.area.height - edge {
            gap(index + 1)
        } else {
            None
        };
        Some(beside.or(into))
    }
}

#[cfg(test)]
#[path = "pinned_flow_tests.rs"]
mod tests;

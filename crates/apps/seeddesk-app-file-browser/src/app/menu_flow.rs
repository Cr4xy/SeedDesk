//! The menus over the file list, the sidebar and the **Actions** button: which rows each offers,
//! where the keyboard opens one, and how a clipboard row reaches the owning window.
use super::*;
use crate::menu::MenuStyle;
use seeddesk_app_ui::clipboard::ContentRetirement;

/// One sidebar row as its menu opened, so a menu never acts on whatever row
/// takes that place later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SidebarSubject {
    path: PathBuf,
    name: String,
    /// The pinned folder it is, when it is one: what is done to the pin is
    /// done to this one.
    pin: Option<crate::pinned::Id>,
}

impl SidebarSubject {
    fn trash(&self) -> bool {
        self.path == Path::new(crate::trash::VIEW)
    }
}

/// A clipboard request a menu row made, with the cleanup reserved before any
/// path was collected for it.
pub(super) struct MenuClipboard {
    wanted: WindowClipboard,
    cleanup: Option<ContentRetirement>,
}

impl App {
    /// The rows of the open menu, or none while no menu is open.
    pub fn menu_rows(&self) -> Vec<ContextMenuAction> {
        self.context_menu
            .map_or_else(Vec::new, |menu| self.context_menu_rows(menu.about))
    }

    /// Every row a menu about `about` offers now. A row that only sometimes
    /// makes sense is left out; one that merely cannot run at the moment
    /// stays and is greyed ([`App::menu`]).
    pub fn context_menu_rows(&self, about: MenuAbout) -> Vec<ContextMenuAction> {
        use ContextMenuAction as Row;
        if about == MenuAbout::Sidebar {
            return self.sidebar_menu_rows();
        }
        let searching = self.searching();
        if !searching && self.projected_root() {
            return match about {
                MenuAbout::Entry(_) | MenuAbout::Selection => vec![Row::Open, Row::Import],
                MenuAbout::Directory | MenuAbout::Sidebar => Vec::new(),
            };
        }
        if !searching && self.in_trash() {
            // A trashed item is put back before it is opened or renamed.
            let item = [Row::Restore, Row::RestoreTo, Row::PermanentDelete];
            let whole = [Row::EmptyTrash, Row::Undo];
            return match about {
                MenuAbout::Entry(_) => item.to_vec(),
                MenuAbout::Directory | MenuAbout::Sidebar => whole.to_vec(),
                MenuAbout::Selection => {
                    let mut rows = [item.as_slice(), &whole].concat();
                    rows.push(Row::DirectoriesFirst);
                    rows
                }
            };
        }
        let (entry, actions) = match about {
            MenuAbout::Entry(index) => (Some(index), false),
            MenuAbout::Selection => (self.chosen_index(), true),
            MenuAbout::Directory | MenuAbout::Sidebar => {
                return if searching {
                    Vec::new()
                } else {
                    let mut rows =
                        vec![Row::NewFolder, Row::NewFile, Row::Paste, Row::OpenTerminal];
                    if self.can_pin_open_folder() {
                        rows.push(Row::PinHere);
                    }
                    rows
                };
            }
        };
        let about_choice = actions || entry.is_some_and(|index| self.is_selected(index));
        let pair = about_choice && self.picture_pair().is_some();
        let image = entry.is_some_and(|index| self.disk_image(index));
        let background = entry.is_some_and(|index| self.background_image(index));
        let folder = entry
            .filter(|_| self.menu_is_about_one(about))
            .and_then(|index| self.row(index))
            .filter(|entry| entry.is_directory())
            .map(|entry| entry.path.as_path());
        let pin = folder.is_some_and(|path| self.can_pin(path));
        let unpin = folder.is_some_and(|path| self.is_pinned(path));
        let folder = folder.is_some();

        let mut rows = Vec::with_capacity(20);
        let mut offer = |offered: bool, offers: &[Row]| {
            if offered {
                rows.extend_from_slice(offers);
            }
        };
        // What the choice is leads the Actions menu, which has no row of its
        // own under the pointer to say so.
        offer(actions && pair, &[Row::ComparePictures]);
        offer(actions && image, &[Row::MountImage]);
        offer(!actions || searching, &[Row::Open]);
        offer(searching, &[Row::OpenContaining]);
        offer(folder, &[Row::OpenInNewTab]);
        offer(true, &[Row::OpenWith]);
        offer(!actions && pair, &[Row::ComparePictures]);
        offer(background, &[Row::SetBackground]);
        offer(!actions && image, &[Row::MountImage]);
        offer(actions && !searching, &[Row::NewFolder, Row::NewFile]);
        offer(true, &[Row::Cut, Row::Copy]);
        offer(actions && !searching, &[Row::Paste]);
        offer(true, &[Row::Rename, Row::CopyPath]);
        offer(pin, &[Row::Pin]);
        // Search results lie in many folders, so they are unpacked where they
        // lie but never packed together.
        offer(
            !searching || self.menu_archive_action(about) == ArchiveAction::Extract,
            &[Row::Archive],
        );
        offer(unpin, &[Row::Unpin]);
        offer(true, &[Row::Trash, Row::PermanentDelete]);
        offer(actions, &[Row::Undo]);
        offer(actions && !searching, &[Row::OpenTerminal]);
        offer(actions && self.can_pin_open_folder(), &[Row::PinHere]);
        offer(actions && !searching, &[Row::DirectoriesFirst]);
        offer(true, &[Row::Properties]);
        rows
    }

    fn sidebar_menu_rows(&self) -> Vec<ContextMenuAction> {
        use ContextMenuAction as Row;
        let Some(subject) = &self.sidebar_menu else {
            return Vec::new();
        };
        if subject.trash() {
            return vec![Row::OpenInNewTab, Row::EmptyTrash];
        }
        let mut rows = vec![Row::OpenInNewTab];
        // A phone or camera read only through its owner is no folder a
        // terminal could stand in.
        if !self.remote.projected(&subject.path) {
            rows.push(Row::OpenTerminal);
        }
        rows.push(Row::CopyPath);
        if subject.pin.is_some() {
            rows.extend([Row::Rename, Row::MovePinUp, Row::MovePinDown, Row::Unpin]);
        }
        rows
    }

    /// The single folder a menu or a command is about: the entry the menu was
    /// opened on, or the one that is chosen.
    pub(super) fn menu_folder(&self, entry: Option<usize>) -> Option<PathBuf> {
        entry
            .and_then(|index| self.row(index))
            .or_else(|| self.single_selection())
            .filter(|entry| entry.is_directory())
            .map(|entry| entry.path.clone())
    }

    /// Whether a menu acts on a single entry. A right click on a row that was
    /// not chosen chooses it alone, before the listing has said so.
    fn menu_is_about_one(&self, about: MenuAbout) -> bool {
        self.selection_count() == 1
            || matches!(about, MenuAbout::Entry(index) if self.is_selected(index))
                && self.choice_pending()
    }

    fn menu_archive_action(&self, about: MenuAbout) -> ArchiveAction {
        let entry = match about {
            MenuAbout::Entry(index) => Some(index),
            _ => self.chosen_index(),
        };
        if self.menu_is_about_one(about)
            && entry
                .and_then(|index| self.row(index))
                .is_some_and(|entry| !entry.is_directory() && archive::is_archive(&entry.path))
        {
            ArchiveAction::Extract
        } else {
            ArchiveAction::Compress
        }
    }

    pub fn menu(&self) -> Vec<crate::menu::Row<ContextMenuAction>> {
        let Some(about) = self.context_menu.map(|menu| menu.about) else {
            return Vec::new();
        };
        let table = self.context_commands();
        let commands = self.command_table();
        let mut group = None;
        crate::menu::grouped(
            self.context_menu_rows(about)
                .into_iter()
                .filter_map(|action| {
                    let row = table.menu([action]).into_iter().next()?;
                    let crate::menu::Row::Item(mut item) = row else {
                        return None;
                    };
                    if let Some(enabled) = self.menu_row_enabled(about, action, &commands) {
                        item.enabled = enabled;
                    }
                    if action == ContextMenuAction::Archive {
                        item.label = ui::text(match self.menu_archive_action(about) {
                            ArchiveAction::Compress => "Compress",
                            ArchiveAction::Extract => "Extract",
                        })
                        .to_owned();
                    }
                    let begins = group.replace(action.group()) != Some(action.group());
                    Some((item, begins))
                }),
        )
    }

    /// Whether a row can run now, where the menu knows more than the row's
    /// own command does.
    fn menu_row_enabled(
        &self,
        about: MenuAbout,
        action: ContextMenuAction,
        commands: &crate::commands::Table<u32>,
    ) -> Option<bool> {
        use ContextMenuAction as Row;
        let command = |id: u32| commands.get(id).is_some_and(|command| command.enabled);
        if about == MenuAbout::Sidebar {
            let pin = self.sidebar_menu.as_ref().and_then(|subject| subject.pin);
            // A folder that is not there can be renamed, moved and let go of
            // here, and opened once it is back.
            let there = pin.is_none_or(|id| {
                self.pin_of(id)
                    .is_some_and(|pinned| self.pin_available(pinned))
            });
            return Some(match action {
                Row::OpenInNewTab => there && self.tabs_available(),
                Row::OpenTerminal => there && self.can_launch(),
                Row::EmptyTrash => there && self.busy.is_none() && self.pending_work.is_none(),
                Row::MovePinUp | Row::MovePinDown => {
                    pin.is_some_and(|id| self.can_move_pin(id, action == Row::MovePinUp))
                }
                _ => true,
            });
        }
        // One operation changes files at a time; looking, opening and copying names go on.
        if (self.busy.is_some() || self.pending_work.is_some())
            && matches!(
                action,
                Row::NewFolder
                    | Row::NewFile
                    | Row::Rename
                    | Row::Trash
                    | Row::PermanentDelete
                    | Row::Restore
                    | Row::RestoreTo
                    | Row::EmptyTrash
                    | Row::Undo
                    | Row::MountImage
                    | Row::SetBackground
                    | Row::Import
            )
        {
            return Some(false);
        }
        match action {
            Row::Cut => Some(command(commands::id::CUT)),
            Row::Copy => Some(command(commands::id::COPY)),
            Row::Paste => Some(command(commands::id::PASTE)),
            Row::Archive => Some(command(commands::id::ARCHIVE)),
            // The entry of an entry menu is there to be acted on; the Actions
            // menu also opens with nothing chosen.
            Row::OpenWith | Row::SetBackground | Row::Rename | Row::CopyPath
                if about == MenuAbout::Selection =>
            {
                Some(command(action as u32))
            }
            _ => None,
        }
    }

    pub fn menu_choice(&self) -> Option<ContextMenuAction> {
        let row = self.context_menu.and_then(|menu| menu.selected)?;
        self.menu().get(row).and_then(crate::menu::Row::action)
    }

    /// What the menu of a sidebar row is about, for **Point at...**.
    pub(crate) fn sidebar_menu_name(&self) -> Option<&str> {
        self.sidebar_menu
            .as_ref()
            .map(|subject| subject.name.as_str())
    }

    pub(super) fn context_menu_key(&mut self, key: Key, modifiers: TextFieldModifiers) -> bool {
        // The key that opens a menu puts it away again, with or without the
        // Shift of Shift+F10.
        if key == Key::Escape && modifiers == TextFieldModifiers::default() || key == Key::Menu {
            self.context_menu = None;
            self.settle_file_rows();
            return true;
        }
        if modifiers.control || modifiers.alt || modifiers.logo || modifiers.shift {
            return false;
        }
        match key {
            Key::Down | Key::Up => {
                let rows = self.menu();
                if let Some(menu) = &mut self.context_menu {
                    menu.selected = crate::menu::step(&rows, menu.selected, key == Key::Down);
                    if let Some(selected) = menu.selected {
                        let window = layout::menu_area(self);
                        self.menu_view
                            .reveal(&rows, selected, window, &MenuStyle::standard());
                    }
                }
                true
            }
            Key::Enter => {
                if let Some(action) = self.menu_choice() {
                    self.activate_context_menu(action);
                }
                true
            }
            _ => false,
        }
    }

    pub(super) fn wheel_menu(&mut self, wheel: crate::scroll_view::Wheel) -> bool {
        let rows = self.menu();
        let window = layout::menu_area(self);
        self.menu_view
            .wheel(&rows, window, &MenuStyle::standard(), wheel)
    }

    /// Take hold of the open menu's scrollbar, where the pointer is on it.
    pub(super) fn press_menu_bar(&mut self) -> bool {
        self.with_menu_bar(|view, placed, rows, window, (x, y)| {
            view.press(placed, rows, window, &MenuStyle::standard(), x, y)
        })
    }

    pub(super) fn drag_menu(&mut self, x: f64, y: f64) -> bool {
        self.with_menu_bar(|view, placed, rows, window, _| {
            view.drag(placed, rows, window, &MenuStyle::standard(), x, y)
        })
    }

    fn with_menu_bar(
        &mut self,
        act: impl FnOnce(
            &mut crate::menu::Viewport,
            &crate::menu::Placed,
            &[crate::menu::Row<ContextMenuAction>],
            Rect,
            (f64, f64),
        ) -> bool,
    ) -> bool {
        let (Some((x, y)), Some(menu)) = (self.pointer, layout::compute(self).context_menu) else {
            return false;
        };
        let window = layout::menu_area(self);
        act(
            &mut self.menu_view,
            &menu.placed,
            &menu.rows,
            window,
            (f64::from(x), f64::from(y)),
        )
    }

    fn open_menu(&mut self, about: MenuAbout, at: (i32, i32)) -> bool {
        self.menu_view.reset();
        self.context_menu = Some(ContextMenu {
            about,
            at,
            selected: None,
        });
        if self.menu_rows().is_empty() {
            self.context_menu = None;
            return false;
        }
        self.capture_trash_menu();
        true
    }

    /// The keyboard's right click: the menu of what is chosen, beside it, or
    /// of the open folder when nothing is. With the keys in the sidebar it is
    /// the menu of the folder they stand on.
    pub(super) fn open_keyboard_menu(&mut self) -> bool {
        if !self.file_manager_deferred() {
            self.note_file_manager_input();
        }
        let opened = if let Some((id, area)) = self.keyed_pin() {
            let at = (area.x + theme::role_padding(), area.bottom());
            self.pin_subject(id)
                .is_some_and(|subject| self.open_sidebar_menu(subject, at))
        } else if self.folder_keys {
            self.open_keyboard_sidebar_menu()
        } else {
            self.open_keyboard_list_menu()
        };
        if opened {
            let first = crate::menu::step(&self.menu(), None, true);
            if let Some(menu) = &mut self.context_menu {
                menu.selected = first;
            }
        }
        opened
    }

    fn open_keyboard_sidebar_menu(&mut self) -> bool {
        let Some((role, path)) = self.folder_tree.selected().cloned() else {
            return false;
        };
        let layout = layout::compute(self);
        let Some((name, area)) = layout.sidebar.folders.as_ref().and_then(|folders| {
            let (at, row) = folders
                .rows
                .iter()
                .enumerate()
                .find(|(_, row)| row.id == (role, path.clone()))?;
            let index = *layout.sidebar.folder_indices.get(at)?;
            let node = self.folder_tree.row_at(index)?.node?;
            Some((node.label.clone(), row.visible))
        }) else {
            return false;
        };
        let at = (area.x + theme::role_padding(), area.bottom());
        self.open_sidebar_menu(
            SidebarSubject {
                path,
                name,
                pin: None,
            },
            at,
        )
    }

    fn open_keyboard_list_menu(&mut self) -> bool {
        let chosen = self
            .file_navigation_index()
            .filter(|index| self.is_selected(*index))
            .or_else(|| {
                let path = self.selections().next()?.path.clone();
                self.row_index(&path)
            });
        if chosen.is_some_and(|index| !self.file_row_available(index)) {
            return false;
        }
        if chosen.is_some() {
            self.scroll_to_selection();
        }
        let list = layout::compute(self).list;
        let corner = (
            list.body.x + theme::role_padding(),
            list.body.y + theme::role_padding(),
        );
        let at = chosen
            .and_then(|index| list.rows.iter().find(|(_, row)| *row == index))
            .map(|(cell, _)| list.label(*cell).intersect(list.body))
            .filter(|name| !name.is_empty())
            .map_or(corner, |name| (name.x, name.bottom()));
        self.open_menu(chosen.map_or(MenuAbout::Directory, MenuAbout::Entry), at)
    }

    /// The folder a sidebar row leads to now: a place, a folder below one, a
    /// mounted volume or a connected location. Nothing for a row that would
    /// first have to be mounted or connected.
    pub(super) fn sidebar_folder(&self, target: Target) -> Option<(PathBuf, String)> {
        match target {
            Target::Place(role) => {
                let place = self.place_of(role)?;
                Some((place.path.clone(), place.name.clone()))
            }
            Target::Folder(index, _) => {
                let node = self.folder_tree.row_at(index)?.node?;
                Some((node.id.1.clone(), node.label.clone()))
            }
            Target::Pinned(id) => {
                let pin = self.pin_of(id).filter(|pin| self.pin_available(pin))?;
                Some((pin.path.clone(), pin.name()))
            }
            Target::Volume(index) => {
                let volume = self
                    .volumes
                    .get(index)
                    .filter(|volume| self.device_row_available(volume))?;
                Some((PathBuf::from(volume.open_path()?), volume.title.clone()))
            }
            Target::NetworkLocation(index) => {
                let connection = self.network.connections.get(index)?;
                (self.network.connection_enabled(index)
                    && connection.state == crate::network_locations_protocol::State::Connected
                    && !connection.local_path.as_os_str().is_empty())
                .then(|| {
                    (
                        connection.local_path.clone(),
                        connection.location.name.clone(),
                    )
                })
            }
            _ => None,
        }
    }

    pub(super) fn sidebar_subject_at(
        &self,
        layout: &layout::Layout,
        x: f64,
        y: f64,
    ) -> Option<SidebarSubject> {
        // The buttons on a row stand on the row they are about.
        let target = match layout.target_at(x, y)? {
            Target::VolumeAction(index) | Target::VolumeSecondary(index) => Target::Volume(index),
            Target::NetworkDisconnect(index) => Target::NetworkLocation(index),
            // Its menu stands whether or not the folder is there.
            Target::Pinned(id) => return self.pin_subject(id),
            target => target,
        };
        let (path, name) = self.sidebar_folder(target)?;
        Some(SidebarSubject {
            path,
            name,
            pin: None,
        })
    }

    fn pin_subject(&self, id: crate::pinned::Id) -> Option<SidebarSubject> {
        let pin = self.pin_of(id)?;
        Some(SidebarSubject {
            path: pin.path.clone(),
            name: pin.name(),
            pin: Some(id),
        })
    }

    /// Opening a menu there says nothing about what is chosen in the list.
    pub(super) fn open_sidebar_menu(&mut self, subject: SidebarSubject, at: (i32, i32)) -> bool {
        self.sidebar_menu = Some(subject);
        self.open_menu(MenuAbout::Sidebar, at)
    }

    pub(super) fn activate_sidebar_menu(&mut self, action: ContextMenuAction) {
        self.context_menu = None;
        self.last_click = None;
        let Some(subject) = self.sidebar_menu.take() else {
            return;
        };
        match action {
            ContextMenuAction::OpenInNewTab => self.open_tab(subject.path, false),
            ContextMenuAction::OpenTerminal => {
                self.open_terminal_in(subject.path);
            }
            ContextMenuAction::CopyPath => match crate::drag::try_path_text(&[subject.path]) {
                Ok(text) => self.copied_paths = Some(text),
                Err(error) => self.path_copy_failed(error),
            },
            ContextMenuAction::EmptyTrash => self.empty_trash_from_sidebar(),
            action => {
                if let Some(id) = subject.pin {
                    self.run_pin_row(id, action);
                }
            }
        }
        self.settle_file_rows();
    }

    fn run_pin_row(&mut self, id: crate::pinned::Id, action: ContextMenuAction) {
        use crate::pinned::Change;
        match action {
            ContextMenuAction::Rename => self.begin_pin_label(id),
            ContextMenuAction::MovePinUp => self.change_pins(Change::Move { id, up: true }),
            ContextMenuAction::MovePinDown => self.change_pins(Change::Move { id, up: false }),
            ContextMenuAction::Unpin => self.change_pins(Change::Unpin { id }),
            _ => {}
        }
    }

    /// Emptying Trash names what it erases, so from elsewhere Trash is shown
    /// first and the question follows its list.
    fn empty_trash_from_sidebar(&mut self) {
        if self.working() {
            return;
        }
        if !self.in_trash() {
            self.go(Path::new(crate::trash::VIEW));
        }
        if self.in_trash() && !self.trash_loading {
            self.begin_permanent(true);
        } else {
            self.empty_trash_when_listed = Some(self.intent_revision);
        }
    }

    /// Trash has been listed: ask what was waiting for it, unless somebody
    /// has done something else since.
    pub(super) fn empty_listed_trash(&mut self) {
        let Some(asked) = self.empty_trash_when_listed.take() else {
            return;
        };
        if asked == self.intent_revision && self.dialog.is_none() && !self.network.panel_open() {
            self.begin_permanent(true);
        }
    }

    /// Run a clipboard row as its key would. The cleanup a long list needs is
    /// reserved before its paths are collected, as the window does for a key.
    pub(super) fn run_menu_clipboard(&mut self, command: u32) {
        if command != commands::id::PASTE {
            let cleanup = self
                .take_unused_listing_copy_cleanup()
                .or_else(ContentRetirement::acquire);
            self.set_listing_copy_cleanup(cleanup);
        }
        let (_, wanted) = self.run_command(command, true);
        let cleanup = self.take_unused_listing_copy_cleanup();
        if let Some(wanted) = wanted {
            self.menu_clipboard = Some(MenuClipboard { wanted, cleanup });
        }
    }

    /// What the menu row just chosen asks of the window's clipboard. Copied
    /// files come with the cleanup reserved for them.
    pub fn take_menu_clipboard(&mut self) -> Option<(WindowClipboard, Option<ContentRetirement>)> {
        self.menu_clipboard
            .take()
            .map(|asked| (asked.wanted, asked.cleanup))
    }

    /// Taken before rows are replaced, for [`Self::keep_menu`] afterwards.
    pub(super) fn menu_subject(&self) -> Option<MenuSubject> {
        let menu = self.context_menu?;
        Some(MenuSubject {
            entry: match menu.about {
                MenuAbout::Entry(index) => self.row(index).map(|entry| entry.path.clone()),
                MenuAbout::Directory | MenuAbout::Selection | MenuAbout::Sidebar => None,
            },
            chosen: self.chosen(),
            choosing: self.choice_pending(),
            rows: self.menu_rows(),
        })
    }

    /// Other programs change a folder at any moment, so new rows alone never
    /// take an open menu away. It closes when it would now act on something
    /// else, or when its own rows would change under the pointer.
    pub(super) fn keep_menu(&mut self, before: Option<MenuSubject>) {
        let (Some(before), Some(mut menu)) = (before, self.context_menu.take()) else {
            return;
        };
        if let MenuAbout::Entry(_) = menu.about {
            let Some(index) = before
                .entry
                .as_deref()
                .and_then(|path| self.row_index(path))
            else {
                return;
            };
            menu.about = MenuAbout::Entry(index);
        }
        let chosen = self.chosen();
        let stands = menu.about == MenuAbout::Sidebar
            || chosen == before.chosen
            || before.choosing && before.entry.is_some() && chosen.paths.iter().eq(&before.entry);
        self.context_menu = Some(menu);
        if !stands || self.menu_rows() != before.rows {
            self.context_menu = None;
        }
    }
}

#[cfg(test)]
#[path = "menu_flow_tests.rs"]
mod tests;

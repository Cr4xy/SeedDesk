//! Browser commands retain file-clipboard effects for their owning window.
use super::*;
use crate::explorer_locale as ui;
use crate::{
    commands::{Command, Shortcut, Table},
    icon::{CommandIcon, Common},
};

/// Stable command-table IDs for browser commands outside [`ContextMenuAction`].
pub(crate) mod id {
    pub const COPY: u32 = 100;
    pub const CUT: u32 = 101;
    pub const PASTE: u32 = 102;
    pub const SELECT_ALL: u32 = 103;
    pub const TOGGLE_SELECTED: u32 = 104;
    pub const HIDDEN: u32 = 105;
    pub const PATH: u32 = 106;
    pub const FIND: u32 = 107;
    pub const ARCHIVE: u32 = 108;
    pub const REFRESH: u32 = 109;
    pub const ACTIONS: u32 = 110;
    pub const STOP: u32 = 111;
    pub const BACK: u32 = 113;
    pub const FORWARD: u32 = 114;
    pub const UP: u32 = 115;
    pub const NETWORK_RETRY: u32 = 116;
    pub const SEARCH_CONTENTS: u32 = 117;
    pub const LOOK: u32 = 118;
    pub const NEW_TAB: u32 = 119;
    pub const CLOSE_TAB: u32 = 120;
    pub const REOPEN_TAB: u32 = 121;
    pub const VIEW_BASE: u32 = 200;
    pub const VIEW_END: u32 = 202;
}
const CONTEXT: [ContextMenuAction; 24] = [
    ContextMenuAction::Import,
    ContextMenuAction::NewFolder,
    ContextMenuAction::NewFile,
    ContextMenuAction::OpenTerminal,
    ContextMenuAction::Open,
    ContextMenuAction::OpenWith,
    ContextMenuAction::SetBackground,
    ContextMenuAction::Rename,
    ContextMenuAction::Properties,
    ContextMenuAction::Trash,
    ContextMenuAction::PermanentDelete,
    ContextMenuAction::Restore,
    ContextMenuAction::RestoreTo,
    ContextMenuAction::EmptyTrash,
    ContextMenuAction::Undo,
    ContextMenuAction::MountImage,
    ContextMenuAction::CopyPath,
    ContextMenuAction::OpenInNewTab,
    ContextMenuAction::OpenContaining,
    ContextMenuAction::ComparePictures,
    ContextMenuAction::DirectoriesFirst,
    ContextMenuAction::Pin,
    ContextMenuAction::Unpin,
    ContextMenuAction::PinHere,
];
/// Menu rows whose commands the window's table holds under [`id`] instead, or
/// that only a menu about one sidebar row can mean.
const MENU_ONLY: [ContextMenuAction; 6] = [
    ContextMenuAction::Cut,
    ContextMenuAction::Copy,
    ContextMenuAction::Paste,
    ContextMenuAction::Archive,
    ContextMenuAction::MovePinUp,
    ContextMenuAction::MovePinDown,
];

fn context_action(id: u32) -> Option<ContextMenuAction> {
    CONTEXT.iter().copied().find(|action| *action as u32 == id)
}

impl App {
    fn can_import_selection(&self) -> bool {
        self.single_selection()
            .is_some_and(|entry| entry.kind == files::Kind::File)
            && self
                .remote_place(&self.directory)
                .is_some_and(|place| place.mount.capabilities.native_pull)
    }

    pub fn context_commands(&self) -> Table<ContextMenuAction> {
        Table::new(CONTEXT.into_iter().chain(MENU_ONLY).map(|action| {
            let icon = match action {
                ContextMenuAction::Open
                | ContextMenuAction::OpenWith
                | ContextMenuAction::OpenContaining => Common::Open,
                // A new directory is a folder with something added to it and
                // a new file a blank sheet, so the two are told apart at a
                // glance wherever they stand.
                ContextMenuAction::NewFolder => Common::Command(CommandIcon::NewFolder),
                ContextMenuAction::NewFile => Common::New,
                ContextMenuAction::Trash
                | ContextMenuAction::PermanentDelete
                | ContextMenuAction::EmptyTrash => Common::Delete,
                ContextMenuAction::Undo => Common::Undo,
                ContextMenuAction::Cut => Common::Cut,
                ContextMenuAction::Copy => Common::Copy,
                ContextMenuAction::Paste => Common::Paste,
                ContextMenuAction::Archive => Common::Command(CommandIcon::Archive),
                ContextMenuAction::MovePinUp => Common::ChevronUp,
                ContextMenuAction::MovePinDown => Common::ChevronDown,
                _ => Common::Grip,
            };
            let mut c = Command::new(action, action.label(), icon);
            match action {
                ContextMenuAction::ComparePictures => {
                    c.enabled = self.can_launch() && self.picture_pair().is_some()
                }
                ContextMenuAction::Properties => {
                    c.enabled = self.properties_available();
                    c = c.shortcut(Shortcut::named(Key::Enter).alt());
                }
                ContextMenuAction::OpenContaining => {
                    c.enabled = self.searching() && self.single_selection().is_some();
                    c = c.shortcut(Shortcut::letter('o').ctrl().shift());
                }
                ContextMenuAction::NewFolder => c = c.shortcut(Shortcut::letter('n').ctrl()),
                // Ctrl+T is every browser's new tab, so a new file takes
                // Ctrl+Alt+N beside Ctrl+N's new directory.
                ContextMenuAction::NewFile => c = c.shortcut(Shortcut::letter('n').ctrl().alt()),
                ContextMenuAction::Rename => c = c.shortcut(Shortcut::function(2)),
                // Inside Trash nothing can be moved to Trash, so Delete there
                // asks to delete the chosen items permanently, as Shift+Delete
                // does everywhere.
                ContextMenuAction::Trash if !self.in_trash() => {
                    c = c.shortcut(Shortcut::named(Key::Delete))
                }
                ContextMenuAction::PermanentDelete => {
                    if self.in_trash() {
                        c = c.shortcut(Shortcut::named(Key::Delete));
                    }
                    c = c.shortcut(Shortcut::named(Key::Delete).shift());
                }
                ContextMenuAction::Undo => c = c.shortcut(Shortcut::letter('z').ctrl()),
                ContextMenuAction::OpenTerminal => c = c.shortcut(Shortcut::function(4)),
                ContextMenuAction::Cut => c = c.shortcut(Shortcut::letter('x').ctrl()),
                ContextMenuAction::Copy => c = c.shortcut(Shortcut::letter('c').ctrl()),
                ContextMenuAction::Paste => c = c.shortcut(Shortcut::letter('v').ctrl()),
                ContextMenuAction::Archive => c = c.shortcut(Shortcut::letter('e').ctrl()),
                ContextMenuAction::DirectoriesFirst => c = c.checked(self.directories_first),
                _ => {}
            }
            if matches!(
                action,
                ContextMenuAction::Restore
                    | ContextMenuAction::RestoreTo
                    | ContextMenuAction::PermanentDelete
            ) {
                // A Trash row whose payload could not be looked at is shown
                // and can be opened for its details, but is never restored or
                // deleted.
                c.enabled = self.trash_menu_available()
                    && (!self.in_trash() || self.trash_choice_modifiable());
            }
            if self.projected_root() {
                c.enabled = matches!(action, ContextMenuAction::Open | ContextMenuAction::Import);
            }
            if action == ContextMenuAction::Import {
                c.enabled = self.can_import_selection();
            }
            c
        }))
    }
    pub fn command_table(&self) -> Table<u32> {
        self.browser_commands(false)
    }

    /// A name edit temporarily captures input. Keep the rest of the window's
    /// appearance while dispatch still checks the actual command table.
    pub(crate) fn painted_commands(&self) -> Table<u32> {
        self.browser_commands(self.renaming())
    }

    fn browser_commands(&self, editing_name: bool) -> Table<u32> {
        let operations = !self.projected_root()
            && (editing_name || (self.busy.is_none() && self.pending_work.is_none()));
        // Opening something changes no file, so it goes on beside a copy or a move.
        let launches = !self.projected_root() && (editing_name || self.can_launch());
        let dir_operations = operations && !self.searching();
        let selected = self.selection_count() > 0
            || (self.uses_listing_model() && self.listing_selection_pending());
        let normal = !self.in_trash();
        let mut table = self.context_commands().map(|a| a as u32);
        table
            .commands
            .retain(|command| context_action(command.action).is_some());
        for c in &mut table.commands {
            let a = context_action(c.action).unwrap();
            c.enabled = match a {
                ContextMenuAction::NewFolder | ContextMenuAction::NewFile => {
                    dir_operations && normal
                }
                ContextMenuAction::OpenTerminal => launches && !self.searching() && normal,
                ContextMenuAction::EmptyTrash => dir_operations && !normal,
                ContextMenuAction::Restore | ContextMenuAction::RestoreTo => {
                    dir_operations && !normal && selected && self.trash_choice_modifiable()
                }
                ContextMenuAction::ComparePictures => launches && c.enabled,
                ContextMenuAction::Open => selected,
                ContextMenuAction::OpenContaining => {
                    self.searching() && self.single_selection().is_some()
                }
                ContextMenuAction::OpenInNewTab => {
                    normal
                        && self.tabs_available()
                        && self
                            .single_selection()
                            .is_some_and(files::Entry::is_directory)
                }
                // Copying where something is changes nothing, so it needs
                // neither the right to change files nor an idle window.
                ContextMenuAction::CopyPath => selected && normal && !self.projected_root(),
                ContextMenuAction::Import => selected && self.can_import_selection(),
                ContextMenuAction::PermanentDelete => {
                    operations
                        && selected
                        && if normal {
                            self.selection_verified()
                        } else {
                            self.trash_choice_modifiable()
                        }
                }
                ContextMenuAction::Rename | ContextMenuAction::Trash => {
                    operations && normal && selected && self.selection_verified()
                }
                ContextMenuAction::OpenWith => launches && normal && self.chosen_index().is_some(),
                ContextMenuAction::SetBackground => {
                    operations
                        && normal
                        && self
                            .chosen_index()
                            .is_some_and(|index| self.background_image(index))
                }
                ContextMenuAction::MountImage => {
                    operations && normal && self.chosen_disk_image().is_some()
                }
                ContextMenuAction::Properties => self.properties_available(),
                ContextMenuAction::Undo => operations && self.undo_available,
                ContextMenuAction::DirectoriesFirst => !self.projected_root(),
                ContextMenuAction::Pin => {
                    normal
                        && self
                            .menu_folder(None)
                            .is_some_and(|path| self.can_pin(&path))
                }
                ContextMenuAction::Unpin => {
                    normal
                        && self
                            .menu_folder(None)
                            .is_some_and(|path| self.is_pinned(&path))
                }
                ContextMenuAction::PinHere => self.can_pin_open_folder(),
                ContextMenuAction::Cut
                | ContextMenuAction::Copy
                | ContextMenuAction::Paste
                | ContextMenuAction::Archive
                | ContextMenuAction::MovePinUp
                | ContextMenuAction::MovePinDown => unreachable!("a menu-only row has no number"),
            };
        }
        table.commands.extend([
            Command::new(id::COPY, ui::text("Copy files"), Common::Copy)
                .shortcut(Shortcut::letter('c').ctrl())
                .enabled(selected && !self.projected_root()),
            Command::new(id::CUT, ui::text("Cut files"), Common::Cut)
                .shortcut(Shortcut::letter('x').ctrl())
                .enabled(selected && operations && normal),
            Command::new(id::PASTE, ui::text("Paste files"), Common::Paste)
                .shortcut(Shortcut::letter('v').ctrl())
                .enabled(dir_operations && normal),
            Command::new(id::SELECT_ALL, ui::text("Select all"), Common::Grip)
                .shortcut(Shortcut::letter('a').ctrl()),
            Command::new(
                id::TOGGLE_SELECTED,
                ui::text("Toggle selected file"),
                Common::Grip,
            )
            .shortcut(Shortcut::letter(' ').ctrl())
            .enabled(self.file_navigation_index().is_some()),
            Command::new(
                id::HIDDEN,
                ui::text("Show hidden files"),
                Common::Command(CommandIcon::Hidden),
            )
            .shortcut(Shortcut::letter('h').ctrl())
            .checked(self.show_hidden),
            Command::new(id::PATH, ui::text("Go to a path"), Common::Open)
                .shortcut(Shortcut::letter('l').ctrl()),
            Command::new(
                id::SEARCH_CONTENTS,
                ui::text("Search file contents"),
                Common::Search,
            )
            .shortcut(Shortcut::letter('f').ctrl().shift())
            .enabled(self.can_search_subfolders()),
            Command::new(id::FIND, ui::text("Find files"), Common::Search)
                .shortcut(Shortcut::letter('f').ctrl()),
            Command::new(id::LOOK, ui::text("look.command"), Common::Open)
                .shortcut(Shortcut::letter(' '))
                .enabled(self.look_available()),
            Command::new(id::NEW_TAB, ui::text("tabs.new"), Common::New)
                .shortcut(Shortcut::letter('t').ctrl())
                .enabled(self.tabs_available()),
            Command::new(id::CLOSE_TAB, ui::text("tabs.close"), Common::Close)
                .shortcut(Shortcut::letter('w').ctrl())
                .enabled(self.tab_count() > 1 && self.tabs_available()),
            Command::new(id::REOPEN_TAB, ui::text("tabs.reopen"), Common::Undo)
                .shortcut(Shortcut::letter('t').ctrl().shift())
                .enabled(self.can_reopen_tab()),
            Command::new(
                id::ARCHIVE,
                self.archive_action_label(),
                Common::Command(CommandIcon::Archive),
            )
            .shortcut(Shortcut::letter('e').ctrl())
            .enabled(
                self.archive_action_enabled() || (editing_name && self.archive_action().is_some()),
            )
            // Whether what is chosen would be packed or unpacked is what the
            // button says, so it keeps its name, and one width as it changes.
            .labelled()
            .room_for(ui::archive_room_label(&self.text)),
            Command::new(
                id::REFRESH,
                ui::text("Refresh"),
                Common::Command(CommandIcon::Refresh),
            )
            .shortcut(Shortcut::function(5)),
            Command::new(id::BACK, ui::text("Back"), Common::ChevronLeft)
                .enabled(self.can_go_back())
                .shortcut(Shortcut::named(Key::Left).alt()),
            Command::new(id::FORWARD, ui::text("Forward"), Common::ChevronRight)
                .enabled(self.can_go_forward())
                .shortcut(Shortcut::named(Key::Right).alt()),
            Command::new(id::UP, ui::text("Parent directory"), Common::ChevronUp)
                .enabled(self.can_go_up())
                .shortcut(Shortcut::named(Key::Backspace)),
            // Named for what would stop, which is not always a transfer.
            Command::new(id::STOP, crate::paint::stop_label(self), Common::Close)
                .enabled(self.cancel_transfer_enabled()),
            Command::new(
                id::NETWORK_RETRY,
                ui::text("Retry network location save"),
                Common::Command(CommandIcon::Refresh),
            )
            .enabled(self.network_retry_enabled()),
            // A menu says what is in it by its name.
            Command::new(id::ACTIONS, ui::text("Actions"), Common::TriangleDown)
                .shortcut(Shortcut::letter('a').alt())
                .enabled(editing_name || self.can_launch())
                .labelled(),
        ]);
        table
            .commands
            .extend(View::ALL.into_iter().enumerate().map(|(i, v)| {
                let icon = match v {
                    View::List => CommandIcon::List,
                    View::Preview => CommandIcon::Previews,
                    View::Grid => CommandIcon::Grid,
                };
                Command::new(
                    id::VIEW_BASE + i as u32,
                    ui::view_label(v),
                    Common::Command(icon),
                )
                .shortcut(Shortcut::letter(char::from(b'1' + i as u8)).ctrl())
                .checked(self.view == v)
            }));
        table
            .commands
            .extend(self.holder_controls().map(|(identity, volume)| {
                Command::new(identity, self.holder_command_label(volume), Common::Grip)
                    .enabled(self.holder_target_ready(u64::from(identity)))
            }));
        let mut toolbar = vec![id::BACK, id::FORWARD, id::UP, id::ACTIONS]; // theme-ratchet: content
        if normal && !self.projected_root() {
            toolbar.extend([
                ContextMenuAction::NewFolder as u32,
                ContextMenuAction::NewFile as u32,
                id::ARCHIVE,
            ]);
        }
        toolbar.extend([
            id::REFRESH,
            id::VIEW_BASE,
            id::VIEW_BASE + 1,
            id::VIEW_END,
            id::HIDDEN,
        ]);
        for entry in &mut table.commands {
            entry.toolbar = toolbar.contains(&entry.action);
        }
        table.commands.sort_by_key(|entry| {
            toolbar
                .iter()
                .position(|id| *id == entry.action)
                .unwrap_or(usize::MAX)
        });
        for c in &mut table.commands {
            c.enabled &= (editing_name || self.dialog.is_none()) && !self.network.panel_open();
        }
        crate::commands::divider(table, self.divider_reachable())
    }
    pub fn window_command(&mut self, action: u32) -> (bool, Option<WindowClipboard>) {
        self.run_command(action, true)
    }
    pub(super) fn run_command(
        &mut self,
        action: u32,
        window_clipboard: bool,
    ) -> (bool, Option<WindowClipboard>) {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return (false, None);
        }
        if self.holder_control_volume(u64::from(action)).is_some() {
            self.begin_volume_holders(u64::from(action));
            return (true, None);
        }
        match action {
            crate::commands::DIVIDER_COMMAND => return (self.divider_key(Key::F8, false), None),
            id::COPY | id::CUT => {
                if window_clipboard && !self.window_file_copy_admitted {
                    self.say_trouble_key(
                        "Those files could not be put on the clipboard. Try copying them again.",
                    );
                    return (true, None);
                }
                let (handled, clip) = self.clip_selection(action == id::CUT);
                return (
                    handled,
                    if window_clipboard {
                        clip.map(WindowClipboard::Files)
                    } else {
                        None
                    },
                );
            }
            id::PASTE => {
                if window_clipboard {
                    self.window_file_paste = Some(self.directory.clone());
                    return (true, Some(WindowClipboard::WantedFiles));
                }
                return (self.paste(), None);
            }
            id::SELECT_ALL => self.select_all(),
            id::TOGGLE_SELECTED => {
                if let Some(i) = self.file_navigation_index() {
                    self.toggle_selection(i);
                }
            }
            id::HIDDEN => self.toggle_hidden(),
            id::PATH => {
                self.focus = Focus::Path;
                self.path.select_all();
            }
            id::FIND => self.focus_search(false),
            id::SEARCH_CONTENTS => self.focus_search(true),
            id::LOOK => {
                self.begin_look();
            }
            id::NEW_TAB => self.new_tab(),
            id::CLOSE_TAB => self.close_shown_tab(),
            id::REOPEN_TAB => self.reopen_tab(),
            id::ARCHIVE => self.begin_archive_action(),
            id::REFRESH => self.activate(Target::Refresh, false),
            id::ACTIONS => self.activate(Target::Actions, false),
            id::STOP => self.activate(Target::CancelTransfer, false),
            id::NETWORK_RETRY => self.activate(Target::NetworkRetry, false),
            id::BACK => self.go_back(),
            id::FORWARD => self.go_forward(),
            id::UP => self.go_up(),
            id::VIEW_BASE..=id::VIEW_END => {
                self.set_view(View::ALL[(action - id::VIEW_BASE) as usize])
            }
            _ => {
                let Some(a) = context_action(action) else {
                    return (false, None);
                };
                match a {
                    ContextMenuAction::Open => {
                        self.open_selection();
                    }
                    ContextMenuAction::Rename => self.begin_rename(),
                    _ => {
                        // A command run by its key or from the command list
                        // is about whatever is chosen, as the **Actions** menu
                        // is, never about the cursor row alone.
                        if self.context_menu.is_none() {
                            self.context_menu = Some(ContextMenu {
                                about: MenuAbout::Selection,
                                at: (0, 0),
                                selected: None,
                            });
                        }
                        self.activate_context_menu(a);
                    }
                }
            }
        };
        (true, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{control, raw_app, Directory};

    /// Guards default-window toolbar layout: every command fits unfolded, the two text-labelled
    /// buttons keep names, icons are unique, and space remains for path and filter.
    #[test]
    fn the_browser_toolbar_shows_every_button_by_a_picture_of_its_own() {
        let home = Directory::new("browser-command-pictures");
        let mut app = raw_app(&home.path, &home.path);
        app.resized(crate::theme::INITIAL_WIDTH, crate::theme::INITIAL_HEIGHT);
        let layout = app.layout_now();
        let table = app.command_table();
        let bar = table.toolbar_with(layout.toolbar.commands, &app.text, true);
        assert!(
            bar.overflow.is_empty() && bar.more.is_none(),
            "folded away: {:?}",
            bar.overflow
        );
        let shown: Vec<_> = bar
            .buttons
            .iter()
            .map(|(action, area)| (table.get(*action).unwrap(), *area))
            .collect();
        let pictures: std::collections::HashSet<_> =
            shown.iter().map(|(command, _)| command.icon).collect();
        assert_eq!(pictures.len(), shown.len(), "two buttons share a picture");
        let named: Vec<_> = shown
            .iter()
            .filter(|(_, area)| area.width > 36)
            .map(|(command, _)| command.action)
            .collect();
        assert_eq!(named, [110, 108]);
        assert!(
            layout.toolbar.path.width >= 240,
            "{:?}",
            layout.toolbar.path
        );
        assert!(
            layout.toolbar.filter.width >= 80,
            "{:?}",
            layout.toolbar.filter
        );
    }
    #[test]
    fn undo_needs_history_and_an_idle_window_but_no_selection() {
        let home = Directory::new("browser-command-undo");
        for path in [home.path.clone(), PathBuf::from(crate::trash::VIEW)] {
            let mut app = raw_app(&home.path, &path);
            app.take_requests();
            app.selected = None;
            assert_eq!(app.selection_count(), 0);
            let undo = ContextMenuAction::Undo as u32;
            assert!(!app.command_table().get(undo).unwrap().enabled);
            app.undo_available = true;
            assert!(app.command_table().get(undo).unwrap().enabled);
            app.busy = Some("Working".into());
            assert!(!app.command_table().get(undo).unwrap().enabled);
            app.busy = None;
            app.press_char(control(), "z");
            let mut requests = app.take_requests();
            assert_eq!(requests.len(), 1);
            let Request::FileOperation(operation) = requests.pop().unwrap() else {
                panic!("Undo must dispatch a file operation");
            };
            assert_eq!(operation.into_parts().1, Request::Undo);
            assert!(!app.command_table().get(undo).unwrap().enabled);
        }
    }
    #[test]
    fn a_narrow_browser_keeps_view_and_file_actions_in_overflow_and_the_path_usable() {
        let home = Directory::new("browser-command-overflow");
        let mut app = raw_app(&home.path, &home.path);
        app.resized(560, 420);
        let layout = app.layout_now();
        assert!(layout.toolbar.path.width >= 120);
        let table = app.command_table();
        let bar = table.toolbar_with(layout.toolbar.commands, &app.text, true);
        assert!(bar.more.is_some());
        for action in [108, 109, 200, 201, 202, 105] {
            assert!(
                bar.buttons.iter().any(|(id, _)| *id == action) || bar.overflow.contains(&action)
            );
        }
        assert!(app.window_command(201).0);
        assert_eq!(app.view, View::ALL[1]);
        assert!(app.command_table().get(201).unwrap().checked);
    }
}

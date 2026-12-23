use super::*;

pub(super) const BAR_MENU_MIN_WIDTH: i32 = 190;
pub(super) const BAR_MENU_MAX_WIDTH: i32 = 320;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BarMenuAction {
    /// Whether the window strip keeps every chip at its full width, carrying
    /// the name of what it stands for, instead of resting each one at its mark
    /// and opening the one under the pointer.
    FullWindowButtons,
    CopyText,
    Arrange {
        desktop: usize,
        arrangement: DesktopArrangement,
    },
    AddDesktop,
    /// Keep one desktop fewer; the last one's windows join the one before.
    RemoveDesktop,
    SeparateDisplays,
}

pub(super) const ADD_DESKTOP_LABEL: &str = "Add a desktop";
pub(super) const REMOVE_DESKTOP_LABEL: &str = "Remove the last desktop";
pub(super) const SEPARATE_DISPLAYS_LABEL: &str = "Each display switches its own desktop";

pub(super) type BarMenuItem = PanelItem<BarMenuAction>;
pub(super) type BarMenuLayout = MenuPanel<BarMenuAction>;

pub(super) const FULL_WINDOW_BUTTONS_LABEL: &str = "Full-Size Window Buttons";

pub(super) fn bar_menu_items(state: &DesktopState) -> Vec<BarMenuItem> {
    let mut items = vec![PanelItem::Check {
        action: BarMenuAction::FullWindowButtons,
        label: FULL_WINDOW_BUTTONS_LABEL.to_owned(),
        checked: full_window_buttons(state),
    }];
    if bar_menu_state(state).is_some_and(|menu| shown_text::offered_at(menu.at).is_some()) {
        items.push(PanelItem::Separator);
        items.push(PanelItem::Row {
            action: BarMenuAction::CopyText,
            label: ui_text(shown_text::COPY_TEXT_LABEL),
        });
    }
    let Some(desktop) = bar_menu_state(state).and_then(|menu| {
        let output = shell_outputs(state).get(menu.output).copied()?;
        virtual_desktop_buttons(output, output.desktops)
            .into_iter()
            .find(|(_, rectangle)| rectangle.contains(menu.at))
            .map(|(desktop, _)| desktop)
    }) else {
        return items;
    };
    let current = desktop_arrangement(state, desktop);
    items.push(PanelItem::Separator);
    for (arrangement, label) in [
        (DesktopArrangement::Free, "Free windows on desktop"),
        (DesktopArrangement::Split, "Split windows on desktop"),
        (DesktopArrangement::Scroll, "Scrolling windows on desktop"),
    ] {
        items.push(PanelItem::Check {
            action: BarMenuAction::Arrange {
                desktop,
                arrangement,
            },
            label: format!("{} {}", ui_text(label), desktop + 1),
            checked: current == arrangement,
        });
    }
    items.push(PanelItem::Separator);
    let count = desktop_count(state);
    if count < VIRTUAL_DESKTOP_COUNT {
        items.push(PanelItem::Row {
            action: BarMenuAction::AddDesktop,
            label: ui_text(ADD_DESKTOP_LABEL).to_owned(),
        });
    }
    if count > 1 {
        items.push(PanelItem::Row {
            action: BarMenuAction::RemoveDesktop,
            label: ui_text(REMOVE_DESKTOP_LABEL).to_owned(),
        });
    }
    if state
        .displays
        .iter()
        .filter(|display| display.mirror_of.is_none())
        .count()
        > 1
    {
        items.push(PanelItem::Check {
            action: BarMenuAction::SeparateDisplays,
            label: ui_text(SEPARATE_DISPLAYS_LABEL).to_owned(),
            checked: desktop_switching(state) == DesktopSwitching::Separately,
        });
    }
    items
}

pub(super) fn bar_menu_state(state: &DesktopState) -> Option<BarMenu> {
    generation_state(state).bar_menu
}

/// Returns the bar display index for a secondary press, excluding window buttons (window menu) and
/// app tray icons/embeds (app-handled); both are queried dynamically because their bounds shift as
/// the bar fills.
pub(super) fn bar_menu_output_at(state: &DesktopState) -> Option<usize> {
    let (index, _) = bar_at_pointer(state)?;
    let program_icon = tray_item_boxes_on(state)
        .into_iter()
        .any(|(_, rectangle, _)| rectangle.contains(state.pointer))
        || tray_inlay_slots(state)
            .into_iter()
            .any(|slot| slot.contains(state.pointer));
    (!program_icon && window_button_at(state).is_none()).then_some(index)
}

pub(super) fn open_bar_menu(state: &DesktopState) -> Option<(usize, BarMenuLayout)> {
    let menu = bar_menu_state(state)?;
    let output = shell_outputs(state).get(menu.output).copied()?;
    if !output.shows_bar() {
        return None;
    }
    let items = bar_menu_items(state);
    hung_menu_layout(
        output,
        menu.at,
        &items,
        BAR_MENU_MIN_WIDTH,
        BAR_MENU_MAX_WIDTH,
    )
    .map(|layout| (menu.output, layout))
}

pub(super) fn open_bar_menu_at(state: &mut DesktopState, output: usize) -> DesktopAction {
    reset_panel_scroll();
    let at = state.pointer;
    update_generation_state(state, |generation| {
        // Every other panel a bar opens goes away, exactly as opening one of
        // those puts away the rest: one thing at a time stands over a bar.
        generation.menu_output = None;
        generation.settings = None;
        generation.calendar = None;
        generation.time_settings = None;
        generation.warning_window = None;
        generation.notification_center = None;
        generation.desktop_menu = None;
        generation.bar_menu = Some(BarMenu {
            output,
            at,
            selected: None,
        });
    });
    DesktopAction::None
}

pub(super) fn bar_menu_lit(state: &DesktopState, layout: &BarMenuLayout) -> Option<usize> {
    bar_menu_state(state)
        .and_then(|menu| menu.selected)
        .filter(|row| *row < layout.logical_rows.len())
        .or_else(|| {
            layout
                .logical_rows
                .iter()
                .position(|row| row.rectangle.contains(state.pointer))
        })
}

/// A press on panel padding does nothing and keeps the menu open rather than dismissing it.
pub(super) fn handle_bar_menu_press(
    state: &mut DesktopState,
    layout: &BarMenuLayout,
    button: u32,
) -> DesktopAction {
    let Some(action) = menu_row_at(layout, state.pointer)
        .map(|row| row.action)
        .filter(|_| button == PRIMARY_POINTER_BUTTON)
    else {
        return DesktopAction::None;
    };
    activate_bar_menu(state, action)
}

pub(super) fn handle_bar_menu_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    const TAKEN: Option<(DesktopAction, bool)> = Some((DesktopAction::None, true));
    let modifiers = key.modifiers;
    if modifiers.ctrl || modifiers.alt || modifiers.logo {
        return None;
    }
    let (_, layout) = open_bar_menu(state)?;
    let lit = bar_menu_lit(state, &layout);
    match key.evdev_code {
        ESCAPE_EVDEV_CODE => {
            update_generation_state(state, |generation| generation.bar_menu = None);
            TAKEN
        }
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => match lit {
            Some(row) => Some((
                activate_bar_menu(state, layout.logical_rows[row].action),
                true,
            )),
            None => TAKEN,
        },
        UP_EVDEV_CODE | DOWN_EVDEV_CODE => {
            let rows = layout.logical_rows.len();
            let downward = key.evdev_code == DOWN_EVDEV_CODE;
            let next = match (lit, downward) {
                (Some(row), true) if row + 1 == rows => 0,
                (Some(row), true) => row + 1,
                (Some(0), false) => rows - 1,
                (Some(row), false) => row - 1,
                (None, true) => 0,
                (None, false) => rows - 1,
            };
            update_generation_state(state, |generation| {
                if let Some(menu) = generation.bar_menu.as_mut() {
                    menu.selected = Some(next);
                }
            });
            reveal_menu_row(state, &layout, next);
            TAKEN
        }
        _ => None,
    }
}

pub(super) fn activate_bar_menu(state: &mut DesktopState, action: BarMenuAction) -> DesktopAction {
    let at = bar_menu_state(state).map(|menu| menu.at);
    update_generation_state(state, |generation| generation.bar_menu = None);
    match action {
        BarMenuAction::CopyText => {
            return at
                .and_then(shown_text::offered_at)
                .map_or(DesktopAction::None, copy_text_action);
        }
        BarMenuAction::Arrange {
            desktop,
            arrangement,
        } => set_desktop_arrangement(state, desktop, arrangement),
        BarMenuAction::AddDesktop => {
            let count = desktop_count(state);
            set_desktop_count(state, count + 1);
        }
        BarMenuAction::RemoveDesktop => {
            let count = desktop_count(state);
            set_desktop_count(state, count.saturating_sub(1));
        }
        BarMenuAction::SeparateDisplays => {
            let switching = match desktop_switching(state) {
                DesktopSwitching::Separately => DesktopSwitching::Together,
                DesktopSwitching::Together => DesktopSwitching::Separately,
            };
            set_desktop_switching(state, switching);
        }
        BarMenuAction::FullWindowButtons => {
            update_persistent_state(state, |persistent| {
                persistent.full_window_buttons = !persistent.full_window_buttons;
            });
            // Clear `bar_open` because toggling `full_window_buttons` changes every chip's width,
            // so hover state must be re-evaluated against the new strip layout.
            update_generation_state(state, |generation| generation.bar_open = None);
        }
    }
    DesktopAction::None
}

// Desktop file ops (create, rename, trash) run directly as the session user; the broker supplies
// only session identity and launches. Paste is intentionally omitted because generations can set
// the clipboard but never read from it.

/// Desktop menu width bounds; the lower bound (190) prevents short menus from opening as a narrow
/// stub easy for the pointer to miss.
pub(super) const DESKTOP_MENU_MIN_WIDTH: i32 = 190;
pub(super) const DESKTOP_MENU_MAX_WIDTH: i32 = 320;

/// Offset (2 px) from the pointer press so the menu does not open directly under the cursor, where
/// post-click jitter would immediately highlight a row for Return.
pub(super) const DESKTOP_MENU_OFFSET: i32 = 2;

/// What the two things this menu makes are called before they are named. The
/// file carries a suffix because the desktop opens a file through the system's
/// own association table, and a name with nothing to associate opens nothing.
pub(super) const NEW_FOLDER_NAME: &str = "New Folder";
pub(super) const NEW_FILE_NAME: &str = "New File.txt";

pub(super) const TRASH_DIRECTORY: &str = ".local/share/Trash";
pub(super) const TRASH_FILES_DIRECTORY: &str = "files";
pub(super) const TRASH_INFO_DIRECTORY: &str = "info";
pub(super) const TRASH_INFO_SUFFIX: &str = ".trashinfo";

/// The caret in the name being typed on the grid, and the room left for it at
/// the field's right edge so that a caret at the end of a full name is drawn
/// inside the field rather than on its border.
pub(super) const DESKTOP_RENAME_CARET_WIDTH: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DesktopMenuAction {
    NewFolder,
    NewFile,
    Open,
    OpenTerminal,
    OpenDesktop,
    Rename,
    CopyLocation,
    /// Move the entry into the home trash. Nothing this menu offers deletes
    /// anything.
    Trash,
    DisplaySettings,
    ChangeBackground,
    CopyText,
    /// Save every window on the desktop the menu stands on to start again as
    /// it stands each time a session begins, or forget that desktop's saved
    /// windows.
    StartDesktopAutomatically,
}

pub(super) type DesktopMenuItem = PanelItem<DesktopMenuAction>;
pub(super) type DesktopMenuLayout = MenuPanel<DesktopMenuAction>;

/// Skip Rename on non-UTF-8 names so U+FFFD replacement chars are not written back.
pub(super) fn desktop_menu_items(entry: Option<&DesktopEntry>) -> Vec<DesktopMenuItem> {
    let row = |action, label: &str| PanelItem::Row {
        action,
        label: ui_text(label),
    };
    let Some(entry) = entry else {
        return vec![
            row(DesktopMenuAction::NewFolder, "New Folder"),
            row(DesktopMenuAction::NewFile, "New File"),
            PanelItem::Separator,
            row(DesktopMenuAction::OpenTerminal, "Open Terminal Here"),
            row(DesktopMenuAction::OpenDesktop, "Open Desktop Folder"),
            PanelItem::Separator,
            row(DesktopMenuAction::ChangeBackground, "Change background"),
            row(DesktopMenuAction::DisplaySettings, "Displays & Power"),
        ];
    };
    let mut items = vec![row(DesktopMenuAction::Open, "Open")];
    if entry.directory {
        items.push(row(DesktopMenuAction::OpenTerminal, "Open Terminal Here"));
    }
    items.push(PanelItem::Separator);
    if entry.label.as_bytes() == entry.name {
        items.push(row(DesktopMenuAction::Rename, "Rename"));
    }
    items.push(row(DesktopMenuAction::CopyLocation, "Copy Location"));
    items.push(PanelItem::Separator);
    items.push(row(DesktopMenuAction::Trash, "Move to Trash"));
    items
}

pub(super) fn desktop_menu_state(state: &DesktopState) -> Option<DesktopMenu> {
    generation_state(state).desktop_menu.clone()
}

/// Withdraw a menu whose held entry has lost its live authority. A directory
/// read can finish on the clock path, which does not run state migration.
pub(super) fn retire_unavailable_desktop_menu(state: &mut DesktopState) {
    let withdrawn = generation_state(state)
        .desktop_menu
        .as_ref()
        .is_some_and(|menu| {
            menu.entry
                .as_ref()
                .is_some_and(|name| desktop_entry_named(name).is_none())
        });
    if withdrawn {
        update_generation_state(state, |generation| generation.desktop_menu = None);
    }
}

pub(super) fn desktop_entry_named(name: &[u8]) -> Option<DesktopEntry> {
    let (entries, _) = desktop_listing();
    let available = desktop_availability();
    entries
        .iter()
        .enumerate()
        .find(|(index, entry)| {
            entry.name == name && available.get(*index).copied().unwrap_or(false)
        })
        .map(|(_, entry)| entry.clone())
}

/// Returns the open desktop menu and output index; a held grid keeps the entry anchored, a vanished
/// or kind-changed entry withdraws it immediately, and a lost output closes it during migration.
pub(super) fn open_desktop_menu(state: &DesktopState) -> Option<(usize, DesktopMenuLayout)> {
    let menu = desktop_menu_state(state)?;
    let output = shell_outputs(state).get(menu.output).copied()?;
    let entry = match &menu.entry {
        Some(name) => Some(desktop_entry_named(name)?),
        None => None,
    };
    let mut items = desktop_menu_items(entry.as_ref());
    if entry.is_none() {
        if let Some(checked) = startup_desktop_row(state, desktop_shown_at(state, menu.at)) {
            items.push(PanelItem::Separator);
            items.push(PanelItem::Check {
                action: DesktopMenuAction::StartDesktopAutomatically,
                label: ui_text(START_DESKTOP_LABEL),
                checked,
            });
        }
    }
    if shown_text::offered_at(menu.at).is_some() {
        items.push(PanelItem::Separator);
        items.push(PanelItem::Row {
            action: DesktopMenuAction::CopyText,
            label: ui_text(shown_text::COPY_TEXT_LABEL),
        });
    }
    desktop_menu_layout(output, menu.at, &items).map(|layout| (menu.output, layout))
}

pub(super) fn desktop_menu_layout(
    output: ShellOutput,
    at: Point,
    items: &[DesktopMenuItem],
) -> Option<DesktopMenuLayout> {
    hung_menu_layout(
        output,
        at,
        items,
        DESKTOP_MENU_MIN_WIDTH,
        DESKTOP_MENU_MAX_WIDTH,
    )
}

/// Positions a pointer menu down-right of the press (flipping back if clipped), clamped to the work
/// area rather than full screen so rows never lie behind the bar.
pub(super) fn hung_menu_layout<A: Clone>(
    output: ShellOutput,
    at: Point,
    items: &[PanelItem<A>],
    minimum: i32,
    maximum: i32,
) -> Option<MenuPanel<A>> {
    let area = work_area(output);
    let width = menu_items_width(items, minimum, maximum).min(area.width);
    let height = menu_items_height(items).min(area.height);
    if width <= 2 || height <= menu_padding() * 2 {
        return None;
    }
    let panel = Rect {
        x: menu_corner(pixel_at(at.x), width, area.x, area.right()),
        y: menu_corner(pixel_at(at.y), height, area.y, area.bottom()),
        width,
        height,
    };
    Some(place_menu_items(panel, items, PanelEdge::Top, None))
}

pub(super) fn menu_corner(at: i32, extent: i32, low: i32, high: i32) -> i32 {
    let past = at + DESKTOP_MENU_OFFSET;
    let chosen = if past + extent <= high {
        past
    } else {
        at - DESKTOP_MENU_OFFSET - extent
    };
    chosen.clamp(low, (high - extent).max(low))
}

/// Converts a pointer coordinate to pixels, clamping to ±i32::MAX/4 so downstream
/// menu-offset/extent arithmetic cannot overflow before work-area clamping.
pub(super) fn pixel_at(coordinate: f64) -> i32 {
    const REACH: f64 = (i32::MAX / 4) as f64;
    coordinate.floor().clamp(-REACH, REACH) as i32
}

pub(super) fn pointer_shell_output(state: &DesktopState) -> Option<(usize, ShellOutput)> {
    shell_outputs(state)
        .into_iter()
        .enumerate()
        .find(|(_, output)| output.rectangle.contains(state.pointer))
}

/// Opens the desktop menu for the clicked entry or bare desktop; clicking the overflow tile opens
/// the bare-desktop menu rather than an entry menu.
pub(super) fn open_desktop_menu_at(state: &mut DesktopState) -> DesktopAction {
    reset_panel_scroll();
    let Some((output, _)) = pointer_shell_output(state) else {
        return DesktopAction::None;
    };
    let tile = desktop_tile_at(state);
    if tile.is_some_and(|tile| !desktop_tile_available(tile)) {
        return DesktopAction::None;
    }
    let entry = tile
        .and_then(desktop_target)
        .map(|target| target.name)
        .filter(|name| !name.is_empty());
    let at = state.pointer;
    update_generation_state(state, |generation| {
        generation.desktop_menu = Some(DesktopMenu {
            output,
            at,
            entry,
            selected: None,
        });
    });
    DesktopAction::None
}

/// Single source of truth for both the highlighted row and Return activation (valid keyboard
/// selection until pointer moves, else hovered row).
pub(super) fn desktop_menu_lit(state: &DesktopState, layout: &DesktopMenuLayout) -> Option<usize> {
    desktop_menu_state(state)
        .and_then(|menu| menu.selected)
        .filter(|row| *row < layout.logical_rows.len())
        .or_else(|| {
            layout
                .logical_rows
                .iter()
                .position(|row| row.rectangle.contains(state.pointer))
        })
}

/// Activates and closes on a row press; presses on padding or separators are no-ops that keep the
/// menu open.
pub(super) fn handle_desktop_menu_press(
    state: &mut DesktopState,
    layout: &DesktopMenuLayout,
    button: u32,
) -> DesktopAction {
    let Some(action) = menu_row_at(layout, state.pointer)
        .map(|row| row.action)
        .filter(|_| button == PRIMARY_POINTER_BUTTON)
    else {
        return DesktopAction::None;
    };
    activate_desktop_menu(state, action)
}

/// Handles arrows, Return, and Escape; returns `None` for other keys so the caller dismisses the
/// menu and lets global shortcuts pass through.
pub(super) fn handle_desktop_menu_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    const TAKEN: Option<(DesktopAction, bool)> = Some((DesktopAction::None, true));
    let modifiers = key.modifiers;
    if modifiers.ctrl || modifiers.alt || modifiers.logo {
        return None;
    }
    let (_, layout) = open_desktop_menu(state)?;
    let lit = desktop_menu_lit(state, &layout);
    match key.evdev_code {
        ESCAPE_EVDEV_CODE => {
            update_generation_state(state, |generation| generation.desktop_menu = None);
            TAKEN
        }
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => match lit {
            Some(row) => Some((
                activate_desktop_menu(state, layout.logical_rows[row].action),
                true,
            )),
            // A menu standing with nothing lit has nothing to pick, and it
            // stays open on the keystroke rather than closing on one that did
            // nothing.
            None => TAKEN,
        },
        UP_EVDEV_CODE | DOWN_EVDEV_CODE => {
            let rows = layout.logical_rows.len();
            let downward = key.evdev_code == DOWN_EVDEV_CODE;
            let next = match (lit, downward) {
                (Some(row), true) if row + 1 == rows => 0,
                (Some(row), true) => row + 1,
                (Some(0), false) => rows - 1,
                (Some(row), false) => row - 1,
                (None, true) => 0,
                (None, false) => rows - 1,
            };
            update_generation_state(state, |generation| {
                if let Some(menu) = generation.desktop_menu.as_mut() {
                    menu.selected = Some(next);
                }
            });
            reveal_menu_row(state, &layout, next);
            TAKEN
        }
        _ => None,
    }
}

pub(super) fn activate_desktop_menu(
    state: &mut DesktopState,
    action: DesktopMenuAction,
) -> DesktopAction {
    if desktop_menu_action_busy(state, action) {
        return DesktopAction::None;
    }
    let menu = desktop_menu_state(state);
    update_generation_state(state, |generation| generation.desktop_menu = None);
    let Some(menu) = menu else {
        return DesktopAction::None;
    };
    let entry = menu.entry.as_deref();
    if entry.is_some_and(|name| desktop_entry_named(name).is_none()) {
        return DesktopAction::None;
    }
    match action {
        DesktopMenuAction::NewFolder => make_desktop_entry(state, NewEntry::Folder),
        DesktopMenuAction::NewFile => make_desktop_entry(state, NewEntry::File),
        DesktopMenuAction::Open => {
            entry
                .and_then(desktop_entry_named)
                .map_or(DesktopAction::None, |entry| {
                    open_desktop_target(
                        state,
                        &DesktopTarget {
                            name: entry.name,
                            directory: entry.directory,
                        },
                    )
                })
        }
        DesktopMenuAction::OpenTerminal => open_terminal_in(state, menu.output, entry),
        DesktopMenuAction::OpenDesktop => open_desktop_target(
            state,
            &DesktopTarget {
                name: Vec::new(),
                directory: true,
            },
        ),
        DesktopMenuAction::Rename => {
            begin_desktop_rename(state, entry);
            DesktopAction::None
        }
        DesktopMenuAction::CopyLocation => copy_desktop_location(entry),
        DesktopMenuAction::StartDesktopAutomatically => {
            let desktop = desktop_shown_at(state, menu.at);
            toggle_startup_desktop(state, desktop)
        }
        DesktopMenuAction::CopyText => {
            shown_text::offered_at(menu.at).map_or(DesktopAction::None, copy_text_action)
        }
        DesktopMenuAction::Trash => {
            if let Some(name) = entry {
                if !trash_desktop_entry(state, name) {
                    report_desktop_trash_notice(state, true);
                }
            }
            DesktopAction::None
        }
        DesktopMenuAction::ChangeBackground => activation::reach_application(
            state,
            SETTINGS_APPLICATION_ID,
            Some(activation::SECTION_BACKGROUND),
            None,
        ),
        DesktopMenuAction::DisplaySettings => {
            let opened = open_settings(state, menu.output);
            update_generation_state(state, |generation| generation.settings = opened);
            DesktopAction::None
        }
    }
}

/// A worker failure may arrive after a filesystem side effect. Do not promise
/// that the item stayed put when the operation's outcome is uncertain.
pub(super) fn report_desktop_trash_failure(state: &mut DesktopState, uncertain: bool) {
    report_desktop_trash_notice(state, !uncertain);
}

fn report_desktop_trash_notice(state: &mut DesktopState, not_started: bool) {
    let stayed = if not_started {
        "The item stayed in place. "
    } else {
        ""
    };
    let body = if not_started {
        format!("{stayed}Open its folder in File Explorer to retry and see the reason. Delete Permanently is a separate choice there.")
    } else {
        "Open its folder in File Explorer to check the item and see the reason before retrying. Delete Permanently is a separate choice there.".into()
    };
    report_operational_notice(
        state,
        "Could not move the desktop item to Trash".into(),
        body,
        Some("file-explorer".into()),
    );
}

/// Launches SeedTerm directly (ignoring `xdg-terminals.list`), passing the folder as raw
/// launch-parameter bytes so non-UTF-8 directory names work.
pub(super) fn open_terminal_in(
    state: &DesktopState,
    output: usize,
    entry: Option<&[u8]>,
) -> DesktopAction {
    let (Some(path), Some(output)) = (
        desktop_path(entry),
        shell_outputs(state).get(output).copied(),
    ) else {
        return DesktopAction::None;
    };
    let Some(seedterm) = seedterm(TerminalNeed::Directory) else {
        return DesktopAction::None;
    };
    // Oversized paths are ignored by `open_terminal_at` rather than sending a launch the broker
    // would refuse.
    open_terminal_at(
        &ChosenTerminal::App(Box::new(seedterm)),
        &path.into_os_string().into_vec(),
        |width, height| Some(centered_in_work_area(output, width, height)),
        output,
        LaunchActivationSource::Desktop,
        None,
    )
    .unwrap_or(DesktopAction::None)
}

/// Copies both a `file:` URI (for apps/drops) and plain path (for shells), using a byte-exact URI
/// in both forms for non-UTF-8 names.
pub(super) fn copy_desktop_location(entry: Option<&[u8]>) -> DesktopAction {
    let Some(path) = desktop_path(entry) else {
        return DesktopAction::None;
    };
    let uri = program::file_uri(path.as_os_str().as_bytes());
    // Fall back to file: URI for control chars so escapes/newlines aren't pasted as commands.
    let text = path
        .to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .map_or_else(|| uri.clone(), str::to_owned);
    let contents = vec![
        ClipboardContent {
            mime_types: vec![URI_LIST_MIME_TYPE.to_owned()],
            source: ClipboardSource::Text {
                text: format!("{uri}\r\n"),
            },
        },
        ClipboardContent {
            mime_types: PLAIN_TEXT_MIME_TYPES.map(ToOwned::to_owned).to_vec(),
            source: ClipboardSource::Text { text },
        },
    ];
    if validate_clipboard_contents(&contents).is_err() {
        return DesktopAction::None;
    }
    DesktopAction::SetClipboard {
        contents,
        remember: true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NewEntry {
    Folder,
    File,
}

impl NewEntry {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Folder => NEW_FOLDER_NAME,
            Self::File => NEW_FILE_NAME,
        }
    }
}

/// Atomically claims the first unused numbered name (preventing overwrites) and opens inline rename
/// with only the stem selected, leaving any extension unselected.
pub(super) fn make_desktop_entry(state: &DesktopState, kind: NewEntry) -> DesktopAction {
    if let Some(directory) = desktop_path(None) {
        if let Ok(id) = submit_desktop_mutation(DesktopMutation::Create { directory, kind }, None) {
            bind_desktop_creation_keyboard(id, state);
        }
    }
    DesktopAction::None
}

/// Inserts ` {attempt}` before the extension (attempt 0 is unchanged), operating on raw bytes
/// because Linux filenames need not be UTF-8.
pub(super) fn numbered_name(name: &[u8], attempt: u64) -> Vec<u8> {
    if attempt == 0 {
        return name.to_vec();
    }
    let (stem, suffix) = split_extension(name);
    let mut numbered = stem.to_vec();
    numbered.extend_from_slice(format!(" {}", u128::from(attempt) + 1).as_bytes());
    numbered.extend_from_slice(suffix);
    numbered
}

/// Splits `(stem, extension)` at the last dot, treating leading-dot names like `.bashrc` as having
/// no extension.
pub(super) fn split_extension(name: &[u8]) -> (&[u8], &[u8]) {
    match name
        .iter()
        .rposition(|byte| *byte == b'.')
        .filter(|dot| *dot > 0)
    {
        Some(dot) => name.split_at(dot),
        None => (name, &[]),
    }
}

/// Returns `~/.local/share/Trash/{files,info}` per the freedesktop Trash spec, deriving home from
/// `desktop_path(None)?.parent()` instead of the handshake so both share one authority.
pub(super) fn trash_directories() -> Option<(PathBuf, PathBuf)> {
    let trash = desktop_path(None)?.parent()?.join(TRASH_DIRECTORY);
    Some((
        trash.join(TRASH_FILES_DIRECTORY),
        trash.join(TRASH_INFO_DIRECTORY),
    ))
}

/// Moves an entry to freedesktop home trash: creates the `.trashinfo` file exclusively first to
/// claim the unique name without overwrites, and removes it if the move fails.
pub(super) fn trash_desktop_entry(state: &DesktopState, name: &[u8]) -> bool {
    let (Some((files, notes)), Some(path), Some(went)) = (
        trash_directories(),
        desktop_path(Some(name)),
        generation_state(state).clock,
    ) else {
        return false;
    };
    submit_desktop_mutation(
        DesktopMutation::Trash {
            path,
            files,
            notes,
            name: name.to_vec(),
            went,
        },
        None,
    )
    .is_ok()
}

/// Formats a `.trashinfo` entry: percent-escapes `Path` as a URI (preventing
/// spaces/newlines/non-ASCII from breaking the line) and uses broker session civil time per spec.
pub(super) fn trash_note(path: &Path, went: WallClockTime) -> String {
    format!(
        "[Trash Info]\nPath={}\nDeletionDate={:04}-{:02}-{:02}T{:02}:{:02}:{:02}\n",
        percent_escaped(path.as_os_str().as_bytes()),
        went.year,
        went.month,
        went.day,
        went.hour,
        went.minute,
        went.second,
    )
}

/// Atomically renames `from` to `to` via the kernel without replacing an existing target, avoiding
/// the TOCTOU overwrite race of check-then-rename.
pub(super) fn rename_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    let terminated = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
    };
    let (from, to) = (terminated(from)?, terminated(to)?);
    // SAFETY: both paths are NUL-terminated and outlive the call, and the
    // kernel reads nothing else through it.
    let renamed = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if renamed == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

thread_local! {
    /// Intentionally stored in thread-local state outside `GenerationState` (like Start query /
    /// lock input) so in-progress rename drafts do not migrate across generation reloads.
    pub(super) static DESKTOP_RENAME: RefCell<Option<DesktopRename>> = const { RefCell::new(None) };
    static NEXT_DESKTOP_RENAME: Cell<u64> = const { Cell::new(0) };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DesktopRename {
    /// The entry being renamed, under the name the directory holds it by. What
    /// has been typed is not that name until the field is finished with.
    pub(super) name: Vec<u8>,
    pub(super) editor: Editor,
    pub(super) active: bool,
    pub(super) error: Option<RenameRefusal>,
    pub(super) identity: u64,
    pub(super) pending: Option<u64>,
}

/// Recomputed on demand rather than cached so relayouts (display/scale/order changes) keep the
/// field on the entry's tile; returns `None` if the entry leaves the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DesktopRenameField {
    pub(super) output: usize,
    pub(super) rectangle: Rect,
    pub(super) text: Rect,
    pub(super) reason: Option<Rect>,
}

pub(super) fn desktop_rename_epoch() -> u64 {
    NEXT_DESKTOP_RENAME.with(Cell::get)
}

pub(super) fn desktop_rename() -> Option<DesktopRename> {
    DESKTOP_RENAME.with(|rename| rename.borrow().clone())
}

pub(super) fn set_desktop_rename(rename: Option<DesktopRename>) {
    DESKTOP_RENAME.with(|open| *open.borrow_mut() = rename);
}

pub(super) fn update_desktop_rename(update: impl FnOnce(&mut Editor)) {
    DESKTOP_RENAME.with(|rename| {
        if let Some(renaming) = rename.borrow_mut().as_mut() {
            update(&mut renaming.editor);
        }
    });
}

pub(super) fn retire_unshown_desktop_rename(state: &DesktopState) {
    if desktop_rename().is_some() && desktop_rename_field(state).is_none() {
        set_desktop_rename(None);
    }
}

pub(super) fn begin_desktop_rename(state: &DesktopState, name: Option<&[u8]>) {
    retire_unshown_desktop_rename(state);
    if desktop_rename().is_some_and(|rename| rename.error.is_some() || rename.pending.is_some()) {
        activate_desktop_rename();
        return;
    }
    let Some(name) = name else {
        return;
    };
    let Ok(text) = std::str::from_utf8(name) else {
        return;
    };
    let (stem, _) = split_extension(name);
    let mut editor = Editor::with_text(text.to_owned());
    editor.move_to_start(false);
    editor.place_caret(stem.len(), true);
    set_desktop_rename(Some(DesktopRename {
        name: name.to_vec(),
        editor,
        active: true,
        error: None,
        identity: NEXT_DESKTOP_RENAME.with(|next| {
            let id = next
                .get()
                .checked_add(1)
                .expect("rename identity exhausted");
            next.set(id);
            id
        }),
        pending: None,
    }));
}

pub(super) fn desktop_rename_field(state: &DesktopState) -> Option<DesktopRenameField> {
    // Fast-path check on every key/IME event: test the thread-local before reading
    // `generation_state`.
    let renaming = desktop_rename()?;
    if generation_state(state).locked() {
        return None;
    }
    let (index, output) = desktop_output(state)?;
    let (entries, total) = desktop_listing();
    let shown = entries
        .iter()
        .position(|entry| entry.name == renaming.name)?;
    let tile = desktop_grid(output, &entries, total)
        .into_iter()
        .find(|tile| tile.entry == Some(shown))?;
    let top = tile.rectangle.y + DESKTOP_ICON_TOP + DESKTOP_ICON_HEIGHT + DESKTOP_LABEL_GAP;
    let rectangle = Rect {
        x: tile.rectangle.x,
        y: top,
        width: tile.rectangle.width,
        height: tile.rectangle.bottom() - top,
    };
    let reason = renaming.error.as_ref().map(|error| {
        let area = work_area(output);
        let width = area.width.clamp(1, 480);
        let lines = rename_reason_lines(error, renaming.active, width);
        let height = (body_font().line_height * lines.len() as i32 + 12)
            .min(area.height)
            .max(1);
        Rect {
            x: rectangle
                .x
                .clamp(area.x, (area.right() - width).max(area.x)),
            y: if rectangle.bottom() + height <= area.bottom() {
                rectangle.bottom()
            } else {
                rectangle.y - height
            }
            .clamp(area.y, (area.bottom() - height).max(area.y)),
            width,
            height,
        }
    });
    Some(DesktopRenameField {
        output: index,
        rectangle,
        reason,
        text: Rect {
            x: rectangle.x + DESKTOP_LABEL_PADDING,
            y: rectangle.y + (rectangle.height - body_font().line_height) / 2,
            width: rectangle.width - DESKTOP_LABEL_PADDING * 2 - DESKTOP_RENAME_CARET_WIDTH,
            height: body_font().line_height,
        },
    })
}

pub(super) fn place_rename_caret(field: DesktopRenameField, pointer: Point) {
    let Some(renaming) = desktop_rename() else {
        return;
    };
    let caret = desktop_rename_text_hit_test(&renaming.editor, field, pointer);
    cancel_shell_composition();
    update_desktop_rename(|editor| editor.place_caret_position(caret, false));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RenameRefusal {
    InvalidName,
    DesktopUnreachable,
    AlreadyExists,
    PermissionDenied,
    NotFound,
    WorkerStopped,
    System(String),
}

impl RenameRefusal {
    pub(super) fn from_io(error: io::Error) -> Self {
        eprintln!("desktop_rename_refused error={error}");
        match error.kind() {
            io::ErrorKind::AlreadyExists => Self::AlreadyExists,
            io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::WouldBlock => {
                Self::System("Wait for the current change to finish, then try again.".into())
            }
            _ => {
                let description = error.to_string();
                let reason = description
                    .rsplit_once(" (os error ")
                    .filter(|(_, suffix)| {
                        suffix
                            .strip_suffix(')')
                            .is_some_and(|code| code.parse::<i32>().is_ok())
                    })
                    .map_or(description.as_str(), |(reason, _)| reason);
                Self::System(format!("The rename failed: {reason}"))
            }
        }
    }
    fn message(&self) -> String {
        match self {
            Self::InvalidName => "A name cannot be empty, “.” or “..”, or contain “/”.".into(),
            Self::DesktopUnreachable => "The Desktop folder cannot be reached.".into(),
            Self::AlreadyExists => "A file or folder with this name already exists.".into(),
            Self::PermissionDenied => "You do not have permission to rename this.".into(),
            Self::NotFound => "It no longer exists.".into(),
            Self::WorkerStopped => "SeedDesk lost track of the rename before it finished. Check the item in File Explorer before trying again.".into(),
            Self::System(reason) => reason.clone(),
        }
    }
}

pub(super) fn rename_reason_lines(error: &RenameRefusal, active: bool, width: i32) -> Vec<String> {
    let instruction = if active {
        "Enter tries again, Escape cancels."
    } else {
        "Click the name to try again."
    };
    wrapped_words(
        body_font(),
        &format!("{} {instruction}", error.message()),
        (width - 12).max(1),
        usize::MAX,
    )
}

pub(super) fn activate_desktop_rename() {
    DESKTOP_RENAME.with(|held| {
        if let Some(rename) = held.borrow_mut().as_mut() {
            rename.active = true;
        }
    });
}

pub(super) fn desktop_rename_has_keys(state: &DesktopState) -> bool {
    desktop_rename().is_some_and(|rename| rename.active) && desktop_rename_field(state).is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RenameEnd {
    Confirmed,
    /// Transfer keys to the pressed target while keeping any refused draft.
    LeftBehind,
    Cancelled,
}

pub(super) fn end_desktop_rename(end: RenameEnd) {
    let Some(renaming) = desktop_rename().filter(|rename| rename.active) else {
        return;
    };
    if end == RenameEnd::Cancelled {
        set_desktop_rename(None);
        return;
    }
    if end == RenameEnd::LeftBehind {
        DESKTOP_RENAME.with(|held| {
            if let Some(rename) = held.borrow_mut().as_mut() {
                rename.active = false;
            }
        });
        if renaming.error.is_some() {
            return;
        }
    }
    if renaming.pending.is_some() {
        return;
    }
    if renaming.name == renaming.editor.text().as_bytes() {
        set_desktop_rename(None);
        return;
    }
    let result = validate_rename_text(renaming.editor.text()).and_then(|()| {
        let directory = desktop_path(None).ok_or(RenameRefusal::DesktopUnreachable)?;
        let directory_kind = desktop_listing()
            .0
            .iter()
            .find(|entry| entry.name == renaming.name)
            .is_some_and(|entry| entry.directory);
        submit_desktop_mutation(
            DesktopMutation::Rename {
                directory,
                name: renaming.name.clone(),
                wanted: renaming.editor.text().to_owned(),
                directory_kind,
            },
            Some(renaming.identity),
        )
        .map_err(RenameRefusal::from_io)
    });
    DESKTOP_RENAME.with(|held| {
        if let Some(rename) = held
            .borrow_mut()
            .as_mut()
            .filter(|rename| rename.identity == renaming.identity)
        {
            match result {
                Ok(job) => {
                    rename.pending = Some(job);
                    rename.error = None;
                }
                Err(error) => rename.error = Some(error),
            }
        }
    });
}

fn validate_rename_text(typed: &str) -> std::result::Result<(), RenameRefusal> {
    if typed.trim().is_empty()
        || typed == "."
        || typed == ".."
        || typed.contains('/')
        || typed.contains('\0')
    {
        Err(RenameRefusal::InvalidName)
    } else {
        Ok(())
    }
}

/// Consumes keys handled by the inline rename editor (blocking underlying windows) and returns
/// `None` for others so desktop shortcuts still work.
pub(super) fn handle_desktop_rename_key(
    state: &DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    if !desktop_rename().is_some_and(|rename| rename.active) {
        return None;
    }
    const TAKEN: Option<(DesktopAction, bool)> = Some((DesktopAction::None, true));
    let modifiers = key.modifiers;
    match key.evdev_code {
        ESCAPE_EVDEV_CODE if !modifiers.ctrl && !modifiers.alt && !modifiers.logo => {
            end_desktop_rename(RenameEnd::Cancelled);
            return TAKEN;
        }
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE
            if !modifiers.ctrl && !modifiers.alt && !modifiers.logo =>
        {
            end_desktop_rename(RenameEnd::Confirmed);
            return TAKEN;
        }
        _ => {}
    }
    if desktop_rename().is_some_and(|rename| rename.pending.is_some()) {
        return None;
    }
    if let Some(TextFieldCommand::Edit(edit)) = desktop_text_field_command(key) {
        cancel_shell_composition();
        if let TextFieldEdit::Move {
            direction,
            word: false,
            extend,
        } = edit
        {
            if let (Some(rename), Some(field)) = (desktop_rename(), desktop_rename_field(state)) {
                let caret = desktop_rename_text_visual_move(
                    &rename.editor,
                    field,
                    direction == seeddesk_ui::text_edit::TextDirection::Forward,
                    extend,
                );
                update_desktop_rename(|editor| editor.place_caret_position(caret, extend));
            }
        } else {
            update_desktop_rename(|editor| editor.apply(edit));
        }
        return TAKEN;
    }
    if modifiers.ctrl || modifiers.alt || modifiers.logo {
        return None;
    }
    let typed = key.text.filter(|character| !character.is_control())?;
    // Swallow `/` rather than inserting it (path separator) or letting it pass through as a
    // shortcut while typing a name.
    if typed != '/' {
        cancel_shell_composition();
        update_desktop_rename(|editor| editor.insert(typed));
    }
    TAKEN
}

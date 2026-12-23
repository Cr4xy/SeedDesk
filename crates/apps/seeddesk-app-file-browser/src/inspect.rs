//! Point-at inspection reads directly from `crate::layout` (shared with painting and hit-testing)
//! so geometry cannot drift. Source locations are stamped at each widget/painter site rather than
//! here so following a hit lands on the actual implementation.

use crate::app::{App, DialogKind, Focus};
use crate::devices::VOLUME_DEFINITION;
use crate::explorer_locale as ui;
use crate::files;
use crate::geom::Rect;
use crate::layout::{
    self, Layout, Target, CONTEXT_MENU_DEFINITION, CRUMBS_DEFINITION, DIALOG_DEFINITION,
    LIST_DEFINITION, SIDEBAR_DEFINITION, SPACE_DEFINITION, STATUS_DEFINITION, TOOLBAR_DEFINITION,
    WINDOW_DEFINITION,
};
use crate::paint::{
    self, CHOOSER_DRAW, CONTEXT_MENU_DRAW, DIALOG_DRAW, LIST_DRAW, PERMISSIONS_DRAW, SIDEBAR_DRAW,
    SPACE_DRAW, STATUS_DRAW, TOOLBAR_DRAW, WINDOW_DRAW,
};
use crate::preview::{Preview, PREVIEW_DEFINITION};
use crate::removable_devices_protocol::Removal;
use crate::sizes::SIZE_DEFINITION;
use crate::table;
use crate::views::View;
use crate::widget::{Hierarchy, WidgetInspectionPayload, WidgetSource};
use seeddesk_app_ui::inventory::{
    self, Interaction, Inventory, ModalState, PointNode, Value, WorkSnapshot,
};
use seeddesk_app_ui::inventory_is_rect as is_rect;

const fn hit(def: WidgetSource, draw: WidgetSource, action: WidgetSource) -> [WidgetSource; 4] {
    [def, draw, Layout::HIT_TEST, action]
}

pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    payload_in(app, &layout::compute(app), x, y)
}

/// Reuses a precomputed `Layout` across the ~100 point queries in a window inventory; recomputing
/// layout per query costs tens of milliseconds on the draw thread.
fn payload_in(app: &App, layout: &Layout, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    if !layout.window.holds(x, y) {
        return None;
    }
    let mut hierarchy = Hierarchy::new();
    hierarchy.push_rect(
        format!(
            "{} — {}",
            ui::text("File Explorer"),
            app.directory.display()
        ),
        "window",
        false,
        layout.window,
        &[WINDOW_DEFINITION, WINDOW_DRAW],
    );
    browser_nodes_in(app, layout, &mut hierarchy, x, y);
    hierarchy.finish(x, y)
}

/// Appends the browser hierarchy into an existing `Hierarchy` so both File Explorer and
/// file-chooser dialogs (which wrap it in outer window/frame levels) share the same node builder.
pub fn browser_nodes(app: &App, hierarchy: &mut Hierarchy, x: f64, y: f64) {
    browser_nodes_in(app, &layout::compute(app), hierarchy, x, y);
}

pub fn browser_nodes_in(app: &App, layout: &Layout, hierarchy: &mut Hierarchy, x: f64, y: f64) {
    if app.network.panel_open() {
        let (card, controls) = crate::network::panel_controls(app);
        hierarchy.push_rect(
            ui::text("Network Locations"),
            "dialog",
            false,
            card,
            &[crate::network::DEFINITION],
        );
        for (control, area, label) in controls {
            if area.holds(x, y) {
                hierarchy.push_rect(
                    label,
                    control.role(),
                    app.network.control_enabled(control),
                    area,
                    &[crate::network::DEFINITION],
                );
                break;
            }
        }
        return;
    }
    if let Some(dialog) = &layout.dialog {
        dialog_nodes(app, dialog, hierarchy, x, y);
        return;
    }
    if let Some(menu) = &layout.context_menu {
        if menu.placed.holds(x, y) {
            let label = match app.context_menu.map(|open| open.about) {
                Some(crate::app::MenuAbout::Entry(index)) => app.row(index).map_or_else(
                    || ui::text("Menu for one entry").to_owned(),
                    |entry| ui::format("Menu for {name}", &[("name", &(entry.name).to_string())]),
                ),
                Some(crate::app::MenuAbout::Selection) => {
                    ui::text("Menu for the chosen items").to_owned()
                }
                Some(crate::app::MenuAbout::Sidebar) => ui::format(
                    "Menu for {name}",
                    &[("name", app.sidebar_menu_name().unwrap_or_default())],
                ),
                Some(crate::app::MenuAbout::Directory) | None => {
                    ui::text("Menu for this directory").to_owned()
                }
            };
            context_menu_nodes(menu, label, hierarchy, x, y);
            return;
        }
    }
    // The divider's grip reaches over the edges of both panes, and there it
    // is the divider that a press takes hold of.
    let divider = crate::split_pane::Described {
        first: ui::text("Sidebar"),
        second: ui::text("File list"),
        placed: layout::SIDEBAR_SPLIT,
    };
    if layout.split.inspect(hierarchy, divider, x, y) {
        return;
    }
    if let Some(strip) = layout.tabs.as_ref().filter(|strip| strip.area.holds(x, y)) {
        let titles = app.tab_titles();
        let words = crate::tabs::Described {
            list: ui::text("tabs.list"),
            new_tab: ui::text("tabs.new"),
            empty: None,
            placed: layout::TABS_DEFINITION,
            select: App::TAB_ACTION,
            close: Some(App::TAB_ACTION),
            open: Some(App::TAB_ACTION),
        };
        strip.inspect(hierarchy, &app.strip_tabs(&titles), &words, x, y);
    } else if layout.toolbar.area.holds(x, y) {
        toolbar_nodes(app, layout, hierarchy, x, y);
    } else if layout.sidebar.area.holds(x, y) {
        sidebar_nodes(app, layout, hierarchy, x, y);
    } else if layout.list.area.holds(x, y) {
        list_nodes(app, layout, hierarchy, x, y);
    } else if layout
        .status
        .line
        .inspect(hierarchy, x, y, &[STATUS_DEFINITION])
    {
        if layout.status.retry.holds(x, y) {
            hierarchy.push_rect(
                ui::text("Retry"),
                "button",
                app.network_retry_enabled(),
                layout.status.retry,
                &[STATUS_DEFINITION, STATUS_DRAW],
            );
        } else if layout.status.holders.holds(x, y) && layout.status.holders_target.is_some() {
            hierarchy.push_rect(
                ui::text("holders.offer"),
                "button",
                app.holder_offer_enabled(),
                layout.status.holders,
                &hit(STATUS_DEFINITION, STATUS_DRAW, App::HOLDERS_ACTION),
            );
        } else if layout.status.cancel.holds(x, y) {
            hierarchy.push_rect(
                paint::stop_label(app),
                "button",
                app.cancel_transfer_enabled(),
                layout.status.cancel,
                &[STATUS_DEFINITION, STATUS_DRAW],
            );
        }
    }
}

fn context_menu_nodes(
    menu: &layout::ContextMenu,
    label: String,
    hierarchy: &mut Hierarchy,
    x: f64,
    y: f64,
) {
    crate::menu::inspect(
        hierarchy,
        &menu.placed,
        &menu.rows,
        label,
        x,
        y,
        &[CONTEXT_MENU_DEFINITION, CONTEXT_MENU_DRAW],
        |_| {
            hit(
                CONTEXT_MENU_DEFINITION,
                CONTEXT_MENU_DRAW,
                App::CONTEXT_MENU_ACTION,
            )
            .to_vec()
        },
    );
}

fn toolbar_nodes(app: &App, layout: &Layout, hierarchy: &mut Hierarchy, x: f64, y: f64) {
    use crate::app::command_id as cmd;
    hierarchy.push_rect(
        ui::text("Toolbar"),
        "toolbar",
        false,
        layout.toolbar.area,
        &[TOOLBAR_DEFINITION, TOOLBAR_DRAW],
    );
    if let Some(&(action, rect)) = layout
        .toolbar
        .buttons
        .iter()
        .find(|(_, rect)| rect.holds(x, y))
    {
        let (label, role, enabled, action_source) = match action {
            cmd::ARCHIVE => {
                let (key, enabled) = match app.archive_action() {
                    Some(crate::app::ArchiveAction::Compress) => (
                        "Compress the selection into a ZIP, 7z, tar, or compressed tar archive",
                        app.archive_action_enabled(),
                    ),
                    Some(crate::app::ArchiveAction::Extract) => (
                        "Extract this archive into a new directory",
                        app.archive_action_enabled(),
                    ),
                    None => ("Archive — choose something first", false),
                };
                (
                    ui::text(key).to_owned(),
                    "button",
                    enabled,
                    App::ARCHIVE_ACTION,
                )
            }
            cmd::VIEW_BASE..=cmd::VIEW_END => {
                let view = View::ALL[(action - cmd::VIEW_BASE) as usize];
                let key = if app.view == view {
                    "{view} view, which is the one shown"
                } else {
                    "Show the files as a {view}"
                };
                (
                    ui::format(key, &[("view", ui::view_label(view))]),
                    crate::choice::ROLE,
                    true,
                    App::VIEW_ACTION,
                )
            }
            cmd::HIDDEN => {
                let key = if app.show_hidden {
                    "Hide the files whose names start with a dot"
                } else {
                    "Show the files whose names start with a dot"
                };
                (ui::text(key).to_owned(), "button", true, App::HIDDEN_ACTION)
            }
            _ => {
                let (name, enabled) = match action {
                    cmd::ACTIONS => (ui::text("Actions"), true),
                    cmd::BACK => (ui::text("Back"), app.can_go_back()),
                    cmd::FORWARD => (ui::text("Forward"), app.can_go_forward()),
                    cmd::UP => (ui::text("Up one directory"), app.can_go_up()),
                    id if id == crate::app::ContextMenuAction::NewFolder as u32 => {
                        (ui::text("New directory"), true)
                    }
                    id if id == crate::app::ContextMenuAction::NewFile as u32 => {
                        (ui::text("New file"), true)
                    }
                    cmd::REFRESH => (ui::text("Refresh"), true),
                    _ => return,
                };
                let label = if enabled {
                    name.to_owned()
                } else {
                    ui::format("{label} (nothing to go to)", &[("label", name)])
                };
                (label, "button", enabled, App::NAVIGATE_ACTION)
            }
        };
        hierarchy.push_rect(
            label,
            role,
            enabled,
            rect,
            &hit(TOOLBAR_DEFINITION, TOOLBAR_DRAW, action_source),
        );
        return;
    }
    if layout.toolbar.path.holds(x, y) {
        hierarchy.push_rect(
            if app.focus == Focus::Path {
                format!("{}: {}", ui::text("Path being typed"), app.path.text())
            } else {
                ui::detail("Path", app.directory.display())
            },
            "text-field",
            true,
            layout.toolbar.path,
            &hit(TOOLBAR_DEFINITION, TOOLBAR_DRAW, App::TYPING_ACTION),
        );
        for (rect, path, name) in &layout.toolbar.crumbs {
            if rect.holds(x, y) {
                hierarchy.push_rect(
                    format!("{name} — {}", path.display()),
                    "breadcrumb",
                    true,
                    *rect,
                    &hit(CRUMBS_DEFINITION, TOOLBAR_DRAW, App::NAVIGATE_ACTION),
                );
                return;
            }
        }
        return;
    }
    if layout.toolbar.search_contents.holds(x, y) {
        hierarchy.push_rect(
            ui::text("Search file contents"),
            "button",
            app.can_search_subfolders(),
            layout.toolbar.search_contents,
            &hit(TOOLBAR_DEFINITION, TOOLBAR_DRAW, App::SEARCH_ACTION),
        );
        return;
    }
    let search_words = crate::find_bar::BoxWords {
        label: ui::text("Search"),
        placed: TOOLBAR_DEFINITION,
        action: App::TYPING_ACTION,
    };
    crate::find_bar::inspect_box(
        hierarchy,
        &layout.toolbar.search,
        &app.filter,
        &search_words,
        x,
        y,
    );
}

fn sidebar_nodes(app: &App, layout: &Layout, hierarchy: &mut Hierarchy, x: f64, y: f64) {
    // Omits rows scrolled outside `layout.sidebar.content` so inspection matches painting and
    // hit-testing.
    let scrolls = !layout.sidebar.content.is_empty();
    let inside = !scrolls || layout.sidebar.content.holds(x, y);
    if inside {
        for (area, label) in [
            (
                layout.sidebar.network_heading,
                ui::text("Network Locations"),
            ),
            (
                layout.sidebar.network_add,
                ui::text("Add network location…"),
            ),
        ] {
            if area.holds(x, y) {
                hierarchy.push_rect(label, "button", true, area, &[crate::network::DEFINITION]);
                return;
            }
        }
        if sidebar_network_nodes(app, layout, hierarchy, x, y) {
            return;
        }
    }
    sidebar_place_nodes(app, layout, hierarchy, x, y, inside);
}

fn sidebar_network_nodes(
    app: &App,
    layout: &Layout,
    hierarchy: &mut Hierarchy,
    x: f64,
    y: f64,
) -> bool {
    for (index, (row, connection)) in layout
        .sidebar
        .network
        .iter()
        .zip(&app.network.connections)
        .enumerate()
    {
        if !row.area.holds(x, y) {
            continue;
        }
        // The button is named with its location, the way a volume's is. Two
        // rows both offering a bare "Disconnect" would be two controls with
        // one name, and whatever chose between them would not be the person.
        if row.action.holds(x, y) {
            if let Some(label) = crate::network::sidebar_action(connection) {
                hierarchy.push_rect(
                    format!("{label} {}", connection.location.name),
                    "button",
                    app.network.can_disconnect(index),
                    row.action,
                    &[crate::network::DEFINITION],
                );
                return true;
            }
        }
        let available = app.network.connection_enabled(index);
        hierarchy.push_rect(
            format!(
                "{} — {}",
                connection.location.name,
                if available {
                    connection.state.label()
                } else {
                    ui::text("Unavailable")
                }
            ),
            "button",
            available,
            row.area,
            &[crate::network::DEFINITION],
        );
        return true;
    }
    false
}

fn pinned_nodes(app: &App, layout: &Layout, hierarchy: &mut Hierarchy, x: f64, y: f64) -> bool {
    let sidebar = &layout.sidebar;
    let passive = &[crate::pinned::PINNED_DEFINITION, SIDEBAR_DRAW];
    for (area, label, role) in [
        (
            sidebar.pinned_heading,
            ui::text("pinned.heading"),
            "heading",
        ),
        (sidebar.pinned_hint, ui::text("pinned.hint"), "text"),
    ] {
        if area.holds(x, y) {
            hierarchy.push_rect(label, role, false, area, passive);
            return true;
        }
    }
    let Some((row, pin)) = sidebar
        .pinned
        .iter()
        .zip(app.pins())
        .find(|(row, _)| row.area.holds(x, y))
    else {
        return false;
    };
    let name = pin.name();
    hierarchy.push_rect(
        if app.pin_available(pin) {
            name
        } else {
            format!("{name} — {}", ui::text("Unavailable"))
        },
        // One that is not there can still be pressed, to hear why.
        "list-item",
        true,
        row.area,
        &hit(
            crate::pinned::PINNED_DEFINITION,
            SIDEBAR_DRAW,
            App::PINNED_ACTION,
        ),
    );
    true
}

fn sidebar_place_nodes(
    app: &App,
    layout: &Layout,
    hierarchy: &mut Hierarchy,
    x: f64,
    y: f64,
    inside: bool,
) {
    hierarchy.push_rect(
        ui::text("Sidebar"),
        "sidebar",
        false,
        layout.sidebar.area,
        &[SIDEBAR_DEFINITION, SIDEBAR_DRAW],
    );
    if layout.sidebar.bar.track.holds(x, y) {
        hierarchy.push_rect(
            ui::text("Sidebar scrollbar"),
            "scrollbar",
            false,
            layout.sidebar.bar.track,
            &[SIDEBAR_DEFINITION, SIDEBAR_DRAW],
        );
        return;
    }
    if layout.sidebar.space.area.holds(x, y) {
        if let Some(space) = &app.space {
            hierarchy.push_rect(
                ui::detail(
                    "Disk information",
                    format!("{}\n{}", space.mount, space.summary()),
                ),
                "meter",
                false,
                layout.sidebar.space.area,
                &[SPACE_DEFINITION, SPACE_DRAW],
            );
            if layout.sidebar.space.meter.holds(x, y) {
                hierarchy.push_rect(
                    ui::format(
                        "{percent}% used",
                        &[(
                            "percent",
                            &(crate::regional::decimal(space.used_fraction() * 100.0, 0))
                                .to_string(),
                        )],
                    ),
                    "meter-bar",
                    false,
                    layout.sidebar.space.meter,
                    &[SPACE_DRAW],
                );
            }
        }
        return;
    }
    if !inside {
        return;
    }
    if layout.sidebar.places_heading.holds(x, y) {
        hierarchy.push_rect(
            ui::text("Places"),
            "heading",
            false,
            layout.sidebar.places_heading,
            &[SIDEBAR_DRAW],
        );
        if layout.sidebar.places_checking.holds(x, y) {
            hierarchy.push_rect(
                ui::text("Checking…"),
                "indicator",
                false,
                layout.sidebar.places_checking,
                &[crate::places::PLACES_DEFINITION, SIDEBAR_DRAW],
            );
        }
        return;
    }
    if layout.sidebar.places_line.holds(x, y) {
        // The line stays laid out until the sidebar is left alone, saying
        // nothing once everything has been found again.
        if let Some(trouble) = app.places_trouble() {
            hierarchy.push_rect(
                format!("{}\n{}", trouble.message(), trouble.detail()),
                "status",
                false,
                layout.sidebar.places_line,
                &[crate::places::PLACES_DEFINITION, SIDEBAR_DRAW],
            );
            if layout.sidebar.places_retry.holds(x, y) {
                hierarchy.push_rect(
                    ui::text("Retry"),
                    "button",
                    true,
                    layout.sidebar.places_retry,
                    &hit(
                        crate::places::PLACES_DEFINITION,
                        SIDEBAR_DRAW,
                        App::PLACES_ACTION,
                    ),
                );
            }
        }
        return;
    }
    if pinned_nodes(app, layout, hierarchy, x, y) {
        return;
    }
    if let Some(folders) = &layout.sidebar.folders {
        if app
            .folder_tree
            .inspect(hierarchy, folders, ui::text("Folders"), x, y)
        {
            return;
        }
    }
    if transfer_point(app, layout, hierarchy, x, y) {
        return;
    }
    if layout.sidebar.volumes_heading.holds(x, y) {
        // The heading is a control once the session's device service has
        // answered what it would change.
        let control = app.removable.is_some();
        hierarchy.push_rect(
            ui::text("Devices"),
            if control { "button" } else { "heading" },
            control,
            layout.sidebar.volumes_heading,
            &[
                SIDEBAR_DRAW,
                Layout::HIT_TEST,
                App::DEVICE_PREFERENCES_ACTION,
            ],
        );
        return;
    }
    for (index, row) in layout.sidebar.volumes.iter().enumerate() {
        if !row.area.holds(x, y) {
            continue;
        }
        let Some(volume) = app.volumes.get(index) else {
            return;
        };
        let passive = &[VOLUME_DEFINITION, SIDEBAR_DRAW];
        let available = app.device_row_available(volume);
        hierarchy.push_rect(
            format!(
                "{} — {}",
                volume.title,
                app.live_device_row(volume)
                    .map_or(ui::text("Unavailable"), |live| live.detail.as_str())
            ),
            "list-item",
            // A whole-drive row has nothing to open, so pressing it does
            // nothing and it does not promise a press. Its one button, which
            // is the drive's own removal, is reported below.
            !volume.whole_drive && available,
            row.area,
            &hit(VOLUME_DEFINITION, SIDEBAR_DRAW, App::VOLUME_ACTION),
        );
        // While something is being done to a volume, the button that would
        // start another is a mark saying to wait.
        if let Some(busy) = app
            .live_device_row(volume)
            .and_then(|live| live.busy_line())
        {
            if row.action.holds(x, y) || row.secondary.holds(x, y) {
                let area = if row.action.holds(x, y) {
                    row.action
                } else {
                    row.secondary
                };
                hierarchy.push_rect(busy, "indicator", false, area, passive);
                return;
            }
        }
        if row.secondary.holds(x, y) {
            if let Some(label) = app.removal_label(volume) {
                hierarchy.push_rect(
                    format!("{label} {}", volume.title),
                    "button",
                    available,
                    row.secondary,
                    &hit(
                        VOLUME_DEFINITION,
                        SIDEBAR_DRAW,
                        App::VOLUME_SECONDARY_ACTION,
                    ),
                );
            }
        } else if row.action.holds(x, y) {
            if let Some(label) = app.volume_action(volume) {
                hierarchy.push_rect(
                    format!("{label} {}", volume.title),
                    "button",
                    available,
                    row.action,
                    &hit(VOLUME_DEFINITION, SIDEBAR_DRAW, App::VOLUME_ACTION),
                );
            }
        } else if row.mark.holds(x, y) {
            let label = if volume.state == crate::devices::State::Locked {
                ui::text("Locked")
            } else {
                ui::text("Unlocked")
            };
            hierarchy.push_rect(label, "indicator", false, row.mark, passive);
        } else if row.title.holds(x, y) {
            hierarchy.push_rect(&volume.title, "text", false, row.title, passive);
        } else if row.detail.holds(x, y) {
            hierarchy.push_rect(&volume.detail, "text", false, row.detail, passive);
        }
        return;
    }
}

fn list_nodes(app: &App, layout: &Layout, hierarchy: &mut Hierarchy, x: f64, y: f64) {
    let list = &layout.list;
    let table = ui::format(
        "File list, {view} — {summary}",
        &[
            ("view", ui::view_label(app.view)),
            ("summary", &(app.summary()).to_string()),
        ],
    );
    let words = table::Described {
        // Always reports role `"list"` regardless of view mode so selectors finding the file list
        // by role do not break when switching views.
        role: "list",
        placed: &[LIST_DEFINITION, LIST_DRAW],
        sort: Some(App::SORT_ACTION),
        resize: Some(App::COLUMN_WIDTH_ACTION),
        scroll: Some(App::SCROLL_ACTION),
        ..table::Described::new(&table, ui::text("Files and directories"))
    };
    let sorted = if app.searching() && !app.search_sorted() {
        None
    } else {
        app.sort.sorted(list.active_columns)
    };
    let part = list
        .table
        .inspect(hierarchy, &list.columns, sorted, &words, x, y);
    let Some(table::Part::Row(index)) = part else {
        return;
    };
    let rect = list.table.row(index);
    let Some(entry) = app.row(index) else {
        hierarchy.push_rect(
            ui::text("listing.row.loading"),
            "text",
            false,
            rect.intersect(list.body),
            &[LIST_DEFINITION, LIST_DRAW],
        );
        return;
    };
    hierarchy.push_rect(
        app.entry_display_name(entry),
        if entry.is_directory() {
            "folder"
        } else {
            "file"
        },
        app.entry_available(entry),
        rect.intersect(list.body),
        &hit(LIST_DEFINITION, LIST_DRAW, App::OPEN_ACTION),
    );
    if let Some(area) = layout.rename.filter(|area| area.holds(x, y)) {
        if let Some(edit) = &app.dialog {
            let field = edit.field.as_ref().expect("rename field");
            hierarchy.push_rect(
                if field.is_empty() {
                    ui::text("Empty field")
                } else {
                    field.text()
                },
                "text-field",
                !edit.busy(),
                area,
                &hit(LIST_DEFINITION, LIST_DRAW, App::TYPING_ACTION),
            );
        }
        return;
    }
    if app.view == View::List {
        let column_cell = |want| {
            list.active_columns
                .iter()
                .position(|column| *column == want)
                .map(|column| list.table.cell(column, rect))
        };
        let trash = app.in_trash();
        let location = column_cell(if trash {
            crate::files::Column::Original
        } else {
            crate::files::Column::Location
        });
        let size =
            column_cell(crate::files::Column::Size).unwrap_or_else(|| list.table.cell(1, rect));
        let modified = column_cell(if trash {
            crate::files::Column::Deleted
        } else {
            crate::files::Column::Modified
        })
        .unwrap_or_else(|| list.table.cell(2, rect));
        if modified.holds(x, y) {
            hierarchy.push_rect(
                if trash {
                    let deleted = app.deleted_text(entry);
                    if deleted.is_empty() {
                        ui::text("trash.deleted.unknown").to_owned()
                    } else {
                        deleted
                    }
                } else {
                    entry.modified.map_or_else(
                        || ui::text("no modification time").to_owned(),
                        |at| crate::localtime::format(at, &app.zone),
                    )
                },
                "text",
                false,
                modified,
                &[LIST_DRAW],
            );
        } else if size.holds(x, y) {
            hierarchy.push_rect(
                size_said(app, entry),
                "text",
                false,
                size,
                &[SIZE_DEFINITION, LIST_DRAW],
            );
        } else if let Some(location) = location.filter(|area| area.holds(x, y)) {
            hierarchy.push_rect(
                if trash {
                    app.original_location_text(entry)
                } else {
                    app.entry_location(entry)
                },
                "text",
                false,
                location,
                &[LIST_DRAW],
            );
        } else if list.mark(rect).holds(x, y) {
            hierarchy.push_rect(
                with_git(app, entry, mark_said(app, entry)),
                "image",
                false,
                list.mark(rect),
                &[LIST_DRAW],
            );
        } else if list.label(rect).holds(x, y) {
            hierarchy.push_rect(
                app.entry_display_name(entry),
                "text",
                false,
                list.label(rect),
                &[LIST_DRAW],
            );
        }
        return;
    }
    let art = list.art(rect);
    if art.holds(x, y) {
        hierarchy.push_rect(
            with_git(app, entry, preview_said(app, entry)),
            "image",
            false,
            art,
            &[PREVIEW_DEFINITION, LIST_DRAW],
        );
    } else if list.detail(rect).holds(x, y) {
        hierarchy.push_rect(
            size_said(app, entry),
            "text",
            false,
            list.detail(rect),
            &[SIZE_DEFINITION, LIST_DRAW],
        );
    } else if list.label(rect).holds(x, y) {
        hierarchy.push_rect(
            app.entry_display_name(entry),
            "text",
            false,
            list.label(rect),
            &[LIST_DRAW],
        );
    }
}

fn size_said(app: &App, entry: &crate::files::Entry) -> String {
    if let Some(said) = crate::app::unknown_details(entry) {
        return said.to_owned();
    }
    if !entry.is_directory() {
        return files::format_size(entry.size);
    }
    match app.folder_size(&entry.path) {
        Some(measured) if measured.done && measured.complete => ui::render(&ui::counted(
            "measured.items",
            usize::try_from(measured.items).unwrap_or(usize::MAX),
            &[("size", &files::format_size(measured.bytes))],
        )),
        Some(measured) if measured.remembered => ui::format(
            "about {size}, as last measured; being checked again",
            &[("size", &(files::format_size(measured.bytes)).to_string())],
        ),
        Some(measured) if measured.done => ui::format(
            "at least {size}; part of this directory could not be read",
            &[("size", &(files::format_size(measured.bytes)).to_string())],
        ),
        Some(measured) => ui::format(
            "at least {size} so far; still being added up",
            &[("size", &(files::format_size(measured.bytes)).to_string())],
        ),
        None if app.measuring(&entry.path) => ui::text("still being added up").to_owned(),
        None => ui::text("not measured").to_owned(),
    }
}

fn with_git(app: &App, entry: &crate::files::Entry, said: String) -> String {
    match app.git_entry_description(entry) {
        Some(git) => format!("{said} · {git}"),
        None => said,
    }
}

/// Reports only the visual badge shown in the row (e.g., `"File"` even if text preview lines are
/// cached) to match what a user sees on screen.
fn mark_said(app: &App, entry: &crate::files::Entry) -> String {
    if entry.is_directory() {
        return ui::text("Directory").to_owned();
    }
    if crate::preview::withheld(&entry.path) {
        return ui::text(
            "A file, marked with a lock because its name says it holds a key or a secret",
        )
        .to_owned();
    }
    match app.preview_of(entry) {
        Some(Preview::Picture(picture)) => ui::format(
            "A picture of it, {width} by {height}",
            &[
                (
                    "width",
                    &(crate::regional::integer(picture.width())).to_string(),
                ),
                (
                    "height",
                    &(crate::regional::integer(picture.height())).to_string(),
                ),
            ],
        ),
        _ => ui::text("File").to_owned(),
    }
}

fn preview_said(app: &App, entry: &crate::files::Entry) -> String {
    if entry.is_directory() {
        return ui::text("Directory").to_owned();
    }
    match app.preview_of(entry) {
        Some(Preview::Picture(picture)) => ui::format(
            "A picture of it, {width} by {height}",
            &[
                ("width", &(picture.width()).to_string()),
                ("height", &(picture.height()).to_string()),
            ],
        ),
        Some(Preview::Lines(lines)) => ui::render(&ui::counted("preview.lines", lines.len(), &[])),
        Some(Preview::Withheld) => {
            ui::text("Not shown: the name says this file holds a key or a secret").to_owned()
        }
        Some(Preview::Nothing) => ui::text("Nothing this window can show of it").to_owned(),
        None if app.awaiting_preview(entry) => ui::text("Still being read").to_owned(),
        None => ui::text("Not read yet").to_owned(),
    }
}

fn dialog_nodes(app: &App, layout: &layout::Dialog, hierarchy: &mut Hierarchy, x: f64, y: f64) {
    let Some(view) = layout::DialogView::of(app, true) else {
        return;
    };
    let dialog = view.dialog;
    let mut button_sources = hit(DIALOG_DEFINITION, DIALOG_DRAW, App::DIALOG_ACTION).to_vec();
    if view.holders.is_some() {
        button_sources.push(App::HOLDERS_ACTION);
    } else if view.properties.is_some() {
        button_sources.extend([App::PERMISSIONS_ACTION, App::PROPERTIES_ACTION]);
    } else if dialog.conflict().is_some() {
        button_sources.push(App::CONFLICT_ACTION);
    }
    if crate::dialog::inspect(
        hierarchy,
        &layout.frame,
        &view.spec(app),
        x,
        y,
        &[DIALOG_DEFINITION, DIALOG_DRAW],
        &button_sources,
    ) {
        return;
    }
    if let (Some(grid), Some(words)) = (&layout.permissions, &view.permissions) {
        let sources = &[DIALOG_DEFINITION, PERMISSIONS_DRAW];
        for (area, fact) in grid.facts.iter().zip(&words.facts) {
            if area.holds(x, y) {
                hierarchy.push_rect(fact, "text", false, *area, sources);
                return;
            }
        }
        for (area, key) in grid
            .columns
            .iter()
            .zip(crate::app::PERMISSION_COLUMNS)
            .chain(grid.classes.iter().zip(crate::app::PERMISSION_CLASSES))
        {
            if area.holds(x, y) {
                hierarchy.push_rect(ui::text(key), "heading", false, *area, sources);
                return;
            }
        }
        for (area, bit) in &grid.cells {
            if area.holds(x, y) {
                let place = crate::app::PERMISSION_BITS
                    .iter()
                    .position(|held| held == bit)
                    .expect("permission grid bit");
                hierarchy.push_rect(
                    format!(
                        "{}: {}",
                        ui::text(crate::app::PERMISSION_CLASSES[place / 3]),
                        ui::text(crate::app::PERMISSION_COLUMNS[place % 3])
                    ),
                    "checkbox",
                    app.dialog_control_enabled(Target::PermissionBit(*bit)),
                    *area,
                    &hit(DIALOG_DEFINITION, PERMISSIONS_DRAW, App::PERMISSIONS_ACTION),
                );
                return;
            }
        }
        if grid.draft.holds(x, y) && !words.draft.is_empty() {
            hierarchy.push_rect(&words.draft, "text", false, grid.draft, sources);
            return;
        }
    }
    if let Some(chooser) = &dialog.chooser {
        for (rect, row) in &layout.rows {
            if !rect.holds(x, y) {
                continue;
            }
            let Some(program) = chooser
                .shown
                .get(*row)
                .and_then(|index| chooser.programs.get(*index))
            else {
                return;
            };
            let key = match (
                program.default,
                program.takes_file,
                *row == chooser.selected,
            ) {
                (true, _, false) => "program.default",
                (true, _, true) => "program.default.chosen",
                (false, false, false) => "program.standalone",
                (false, false, true) => "program.standalone.chosen",
                (false, true, false) => "program.plain",
                (false, true, true) => "program.plain.chosen",
            };
            let label = ui::format_presented(
                key,
                &[("name", &program.name)],
                "Program information",
                program.name.clone(),
            )
            .text;
            hierarchy.push_rect(
                label,
                "list-item",
                true,
                *rect,
                &hit(DIALOG_DEFINITION, CHOOSER_DRAW, App::OPEN_WITH_ACTION),
            );
            return;
        }
        if layout.list.holds(x, y) {
            hierarchy.push_rect(
                if chooser.loading {
                    ui::text("Programs, still being asked for").to_owned()
                } else {
                    ui::format(
                        "Programs: {shown} shown of {total}",
                        &[
                            ("shown", &(chooser.shown.len()).to_string()),
                            (
                                "total",
                                &(chooser.programs.len() + chooser.omitted).to_string(),
                            ),
                        ],
                    )
                },
                "list",
                false,
                layout.list,
                &[DIALOG_DEFINITION, CHOOSER_DRAW],
            );
            return;
        }
        if layout.checkbox.holds(x, y) || layout.checkbox_label.holds(x, y) {
            hierarchy.push_rect(
                ui::text(if !chooser.can_remember() {
                    "always.unavailable"
                } else if chooser.always {
                    "always.on"
                } else {
                    "always.off"
                }),
                "checkbox",
                true,
                layout.checkbox_union(),
                &hit(DIALOG_DEFINITION, CHOOSER_DRAW, App::OPEN_WITH_ACTION),
            );
            return;
        }
    }
    if let Some(label) = dialog.apply_all_label() {
        if layout.checkbox_union().holds(x, y) {
            hierarchy.push_rect(
                label,
                "checkbox",
                app.dialog_control_enabled(Target::DialogCheckbox),
                layout.checkbox_union(),
                &hit(DIALOG_DEFINITION, DIALOG_DRAW, App::DIALOG_ACTION),
            );
            return;
        }
    }
    if let Some(index) = crate::choice::hit(&layout.formats, x, y) {
        hierarchy.push_rect(
            crate::archive::CREATION_PRESETS[index],
            "radio",
            app.dialog_control_enabled(Target::ArchiveFormat(index)),
            layout.formats[index],
            &hit(DIALOG_DEFINITION, DIALOG_DRAW, App::ARCHIVE_FORMAT_ACTION),
        );
        return;
    }
    if layout.auto_lock.holds(x, y) {
        hierarchy.push_rect(
            ui::text("auto-lock.label"),
            "text-field",
            !dialog.busy(),
            layout.auto_lock,
            &hit(DIALOG_DEFINITION, DIALOG_DRAW, App::DIALOG_ACTION),
        );
        return;
    }
    if layout.auto_lock_label.holds(x, y) {
        hierarchy.push_rect(
            ui::text("auto-lock.label"),
            "label",
            false,
            layout.auto_lock_label,
            &[DIALOG_DEFINITION, DIALOG_DRAW],
        );
        return;
    }
    if layout.field.holds(x, y) {
        let field = dialog.passphrase_field();
        hierarchy.push_rect(
            match field {
                Some(field) if field.is_secret() => {
                    ui::text("Passphrase field (hidden)").to_owned()
                }
                Some(field) if field.is_empty() => ui::text("Empty field").to_owned(),
                Some(field) => field.text().to_owned(),
                None => ui::text("Field").to_owned(),
            },
            "text-field",
            !dialog.busy(),
            layout.field,
            &hit(DIALOG_DEFINITION, DIALOG_DRAW, App::DIALOG_ACTION),
        );
    }
}

/// Visible browser controls, including modal questions and folder menus.
/// The window answering a file question reuses this list for its browser.
pub fn inventory_points(app: &App) -> Vec<(f64, f64)> {
    inventory_points_in(app, &layout::compute(app))
}

pub fn inventory_points_in(app: &App, layout: &Layout) -> Vec<(f64, f64)> {
    use seeddesk_app_ui::inventory_probe as probe;
    let window = layout.window;
    let mut points = Vec::new();
    if app.network.panel_open() {
        for (_, area, _) in crate::network::controls(app) {
            probe!(&mut points, window, area);
        }
        return points;
    }
    probe!(
        &mut points,
        window,
        layout.sidebar.network_heading,
        layout.sidebar.network_add
    );
    if let Some(strip) = &layout.tabs {
        for area in strip.probes() {
            probe!(&mut points, window, area);
        }
    }
    for row in &layout.sidebar.network {
        probe!(&mut points, window, row.area, row.action);
    }
    if let Some(dialog) = &layout.dialog {
        for area in dialog.frame.areas() {
            probe!(&mut points, window, area);
        }
        probe!(
            &mut points,
            window,
            dialog.field,
            dialog.auto_lock,
            dialog.auto_lock_label
        );
        // Unconditionally probes open-with dialog controls (list and checkbox); other dialogs emit
        // `Rect::EMPTY`, which `probe!` skips, keeping them in the inventory.
        probe!(
            &mut points,
            window,
            dialog.list,
            dialog.checkbox,
            dialog.checkbox_label
        );
        for (area, _) in &dialog.rows {
            probe!(&mut points, window, *area);
        }
        for area in &dialog.formats {
            probe!(&mut points, window, *area);
        }
        if let Some(grid) = &dialog.permissions {
            for area in grid
                .facts
                .iter()
                .chain(&grid.columns)
                .chain(&grid.classes)
                .chain(std::iter::once(&grid.draft))
            {
                probe!(&mut points, window, *area);
            }
            for (area, _) in &grid.cells {
                probe!(&mut points, window, *area);
            }
        }
        return points;
    }
    let bar = &layout.toolbar;
    probe!(
        &mut points,
        window,
        window,
        bar.area,
        bar.path,
        bar.search.text,
        bar.search.clear.unwrap_or(Rect::EMPTY),
        bar.search_contents,
        // Probes all status-bar elements unconditionally; inactive ones are `Rect::EMPTY` and
        // skipped by `probe!`, ensuring active indicators appear in the inventory.
        layout.status.cancel,
        layout.status.retry,
        layout.status.holders
    );
    for &(_, area) in &bar.buttons {
        probe!(&mut points, window, area);
    }
    for area in layout.status.line.areas() {
        probe!(&mut points, window, area);
    }
    for (area, _, _) in &bar.crumbs {
        probe!(&mut points, window, *area);
    }
    probe!(&mut points, window, layout.split.grip);
    let side = &layout.sidebar;
    probe!(
        &mut points,
        window,
        side.area,
        side.places_heading,
        side.places_checking,
        side.places_line,
        side.places_retry,
        side.pinned_heading,
        side.pinned_hint,
        side.volumes_heading,
        side.volumes_empty,
        side.transfers_heading,
        side.transfers_status,
        side.bar.track,
        side.bar.thumb,
        side.space.area,
        side.space.mount,
        side.space.meter,
        side.space.used,
        side.space.detail
    );
    if let Some(tree) = &side.folders {
        for row in &tree.rows {
            probe!(&mut points, window, row.visible, row.disclosure);
        }
    }
    for row in &side.pinned {
        probe!(&mut points, window, row.area);
    }
    for row in &side.volumes {
        probe!(
            &mut points,
            window,
            row.area,
            row.title,
            row.detail,
            row.action,
            row.secondary,
            row.mark
        );
    }
    for row in &side.transfers {
        probe!(
            &mut points,
            window,
            row.area,
            row.title,
            row.detail,
            row.action,
            row.import,
            row.disconnect
        );
    }
    if let Some(area) = layout.rename {
        probe!(&mut points, window, area);
    }
    for area in layout.list.table.probes() {
        probe!(&mut points, window, area);
    }
    if let Some(menu) = &layout.context_menu {
        for area in menu.placed.areas() {
            probe!(&mut points, window, area);
        }
    }
    points
}

pub fn inventory_interaction(app: &App, node: &PointNode) -> Interaction {
    inventory_interaction_in(app, &layout::compute(app), node)
}

pub fn inventory_interaction_in(app: &App, layout: &Layout, node: &PointNode) -> Interaction {
    let mut state = node.interaction();
    if app.network.panel_open() {
        for (control, area, _) in crate::network::controls(app) {
            if is_rect!(node, area) && state.interactive {
                if let Some(focused) = app.network.field_focused(control) {
                    state.focused = Some(focused);
                }
                if let Some(selected) = app.network.row_selected(control) {
                    state.selected = Some(selected);
                }
            }
        }
        return state;
    }
    if node.role == "tree-item" {
        if let Some(tree) = &layout.sidebar.folders {
            for row in &tree.rows {
                if is_rect!(node, row.visible) {
                    let facts = app.folder_tree.interaction(&row.id);
                    state.selected = facts.selected;
                    state.expanded = facts.expanded;
                    state.focused = Some(app.folder_keys && facts.selected == Some(true));
                }
            }
        }
    }
    if node.role == "list-item" {
        for (row, pin) in layout.sidebar.pinned.iter().zip(app.pins()) {
            if is_rect!(node, row.area) {
                state.selected = Some(pin.path == app.directory);
                state.focused = Some(app.pin_has_keys(row.id));
            }
        }
    }
    if node.role == crate::split_pane::ROLE && is_rect!(node, layout.split.grip) {
        return crate::split_pane::interaction(app.sidebar_split.has_keys());
    }
    if let (Some(open), Some(menu)) = (&app.context_menu, &layout.context_menu) {
        for (index, area) in menu.placed.rows.iter().enumerate() {
            if is_rect!(node, *area) && node.role == "menu-item" {
                state.selected = Some(open.selected == Some(index));
                state.focused = Some(open.selected == Some(index));
            }
        }
    }
    for &(action, area) in &layout.toolbar.buttons {
        use crate::app::command_id as cmd;
        if !is_rect!(node, area) {
            continue;
        }
        match action {
            cmd::ACTIONS if node.role == "button" => {
                state.expanded = Some(app.context_menu.is_some());
            }
            cmd::HIDDEN if state.interactive => state.checked = Some(app.show_hidden),
            cmd::VIEW_BASE..=cmd::VIEW_END if state.interactive => {
                let view = View::ALL[(action - cmd::VIEW_BASE) as usize];
                state.checked = Some(app.view == view);
            }
            _ => {}
        }
    }
    if is_rect!(node, layout.toolbar.path) && node.role == "text-field" {
        state.focused = Some(app.focus == Focus::Path);
        // Breadcrumb children own clicks in display mode. The window's
        // keyboard shortcut acquires the editor without pretending its
        // entire parent rectangle is one directly pressable target.
        state.supports_press = app.focus == Focus::Path;
    }
    if is_rect!(node, layout.toolbar.filter) && node.role == "text-field" {
        state.focused = Some(app.focus == Focus::Filter);
    }
    if is_rect!(node, layout.toolbar.search_contents) && node.role == "button" {
        let enabled = app.can_search_subfolders();
        state.enabled(enabled);
        state.checked = Some(enabled && app.search_contents);
    }
    for (area, index) in &layout.list.rows {
        if is_rect!(node, area.intersect(layout.list.body)) && state.interactive {
            state.enabled(app.file_row_available(*index));
            state.selected = Some(app.is_selected(*index));
            state.focused = Some(app.focus == Focus::List && app.selected == Some(*index));
        }
    }
    if node.role == "list" && is_rect!(node, layout.list.area) {
        state.focused = Some(app.focus == Focus::List && app.context_menu.is_none());
    }
    if let Some(dialog) = &layout.dialog {
        if let Some(grid) = &dialog.permissions {
            for (area, bit) in &grid.cells {
                if node.role == "checkbox" && is_rect!(node, *area) {
                    state.enabled(app.dialog_control_enabled(Target::PermissionBit(*bit)));
                    state.checked = Some(app.permission_bit_on(*bit));
                    state.focused = Some(
                        app.file_permissions_editable() && app.permission_focus() == Some(*bit),
                    );
                }
            }
        }
        if app.dialog.as_ref().is_some_and(|open| {
            matches!(
                open.kind,
                DialogKind::Properties | DialogKind::VolumeHolders | DialogKind::Conflict { .. }
            )
        }) {
            for (index, area) in dialog.frame.buttons.iter().enumerate() {
                if node.role == "button" && is_rect!(node, *area) {
                    state.enabled(app.dialog_control_enabled(Target::DialogButton(index)));
                }
            }
        }
        let stop = app.dialog.as_ref().and_then(crate::app::Dialog::key_stop);
        if let Some(open) = &app.dialog {
            for (index, area) in dialog.frame.buttons.iter().enumerate() {
                if node.role == "button" && is_rect!(node, *area) {
                    state.focused = Some(open.focused_answer() == Some(index));
                }
            }
        }
        for (index, area) in dialog.formats.iter().enumerate() {
            if node.role == "radio" && is_rect!(node, *area) {
                state.enabled(app.dialog_control_enabled(Target::ArchiveFormat(index)));
                state.checked = Some(app.archive_format() == Some(index));
                state.focused = Some(
                    stop == Some(crate::app::DialogStop::ArchiveFormat)
                        && app.archive_format().unwrap_or(0) == index,
                );
            }
        }
        if is_rect!(node, dialog.field) && state.interactive {
            state.focused = Some(
                stop.is_none()
                    && !app
                        .dialog
                        .as_ref()
                        .is_some_and(|dialog| dialog.auto_lock_focused),
            );
        }
        if is_rect!(node, dialog.auto_lock) && state.interactive {
            state.focused = Some(
                app.dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.auto_lock_focused),
            );
        }
        if let Some(open) = app
            .dialog
            .as_ref()
            .filter(|open| open.apply_all_label().is_some())
        {
            if node.role == "checkbox" && is_rect!(node, dialog.checkbox_union()) {
                state.enabled(app.dialog_control_enabled(Target::DialogCheckbox));
                state.checked = Some(open.apply_all);
                state.focused = Some(stop == Some(crate::app::DialogStop::Checkbox));
            }
        }
        if let Some(chooser) = app.dialog.as_ref().and_then(|open| open.chooser.as_ref()) {
            for (area, row) in &dialog.rows {
                if is_rect!(node, *area) && state.interactive {
                    state.selected = Some(*row == chooser.selected);
                }
            }
            // Recognizes the checkbox by `checkbox_union()` (box + label), and disables interaction
            // when `chooser.can_remember()` is false so a no-op press is never advertised.
            if is_rect!(node, dialog.checkbox_union()) && state.interactive {
                state.enabled(chooser.can_remember());
                state.checked = Some(chooser.always);
                state.focused = Some(stop == Some(crate::app::DialogStop::Checkbox));
            }
        }
    }
    if let Some(area) = layout.rename {
        if node.role == "text-field" && is_rect!(node, area) {
            state.focused = Some(state.enabled);
        } else {
            state.supports_press = false;
            if state.focused.is_some() {
                state.focused = Some(false);
            }
        }
    }
    state
}

/// During rename, omit file/folder from leaf roles so the inline rename text field stays reachable.
pub fn leaf_roles(layout: &Layout) -> &'static [&'static str] {
    if layout.rename.is_some() {
        &["image", "preview"]
    } else {
        crate::chooser::inspect::INVENTORY_LEAF_ROLES
    }
}

pub fn inventory(app: &App, max_nodes: u32) -> Inventory {
    let layout = layout::compute(app);
    let mut answer = inventory::collect(
        crate::widget::build_id(),
        max_nodes,
        inventory_points_in(app, &layout),
        |x, y| payload_in(app, &layout, x, y),
        leaf_roles(&layout),
        |node| inventory_interaction_in(app, &layout, node),
    );
    for node in &mut answer.nodes {
        if node.parent.is_none() && node.role == "window" {
            // The canonical window owns this container. Its displayed title
            // changes with location without replacing its controls.
            node.control_id = Some("file-explorer-window".to_owned());
            // Network panel takes modal precedence over any dialog behind it for pointer and key
            // input, while browser foreground work (e.g., a running copy) stays observable
            // underneath.
            let modal = app
                .network
                .panel_control_id()
                .map(|identity| ModalState {
                    identity,
                    title: app.network.panel_title().to_owned(),
                })
                .or_else(|| {
                    app.dialog
                        .as_ref()
                        .filter(|_| layout.dialog.is_some())
                        .map(|dialog| ModalState {
                            identity: if matches!(dialog.kind, DialogKind::ImportDestination { .. })
                            {
                                format!("transfer-import-destination-{}", dialog.identity())
                            } else {
                                format!("dialog-{}", dialog.identity())
                            },
                            title: dialog.title.clone(),
                        })
                });
            node.value = Some(Value::scope(
                modal,
                app.foreground_work_state()
                    .map(|(identity, state)| WorkSnapshot {
                        identity: identity.to_string(),
                        state,
                    }),
            ));
        }
    }
    attach_all_inventory_in(app, &layout, &mut answer);
    answer.bound();
    answer
}

/// Names and values every control of the browser that was collected with
/// `layout`, whichever window it stands in.
pub fn attach_all_inventory_in(app: &App, layout: &Layout, answer: &mut Inventory) {
    attach_entry_and_dialog_inventory_in(app, layout, answer);
    attach_browser_inventory_in(app, layout, answer);
    attach_device_inventory_in(app, layout, answer);
    attach_transfer_inventory_in(app, layout, answer);
    attach_network_inventory_in(app, Some(layout), answer);
    attach_permission_holder_inventory_in(app, layout, answer);
}

/// The rows by their exact paths, and the browser's own question with its
/// fields. A host's own dialogs and fields around the browser stay the host's.
fn attach_entry_and_dialog_inventory_in(app: &App, layout: &Layout, answer: &mut Inventory) {
    // In front of the browser the network panel owns every node, and
    // attach_network_inventory names each by what it is. Nothing here may
    // claim one for the dialog the panel stands in front of.
    if app.network.panel_open() {
        return;
    }
    for node in &mut answer.nodes {
        if inventory::is_semantic() && matches!(node.role.as_str(), "file" | "folder") {
            for (area, index) in &layout.list.rows {
                if is_rect!(node, area.intersect(layout.list.body)) {
                    if let Some(entry) = app.row(*index) {
                        // Exact owner path bytes survive non-UTF-8 names and
                        // layout/reordering. This is identity, never authority;
                        // the shell still reconfirms the current point/action.
                        use std::fmt::Write;
                        let mut id = String::from("file-entry-");
                        for byte in entry.path.as_os_str().as_encoded_bytes() {
                            let _ = write!(id, "{byte:02x}");
                        }
                        node.control_id = Some(id);
                    }
                    break;
                }
            }
            continue;
        }
        let (Some(dialog), Some(placed)) = (&app.dialog, &layout.dialog) else {
            continue;
        };
        if node.role == "dialog" && is_rect!(node, placed.frame.panel) {
            node.control_id = Some(format!("dialog-{}", dialog.identity()));
        } else if node.role == "text-field" {
            let auto_lock = is_rect!(node, placed.auto_lock);
            let field = if auto_lock {
                dialog.auto_lock_field()
            } else if is_rect!(node, placed.field) {
                dialog.passphrase_field()
            } else {
                None
            };
            if let Some(field) = field {
                let id = if auto_lock {
                    "dialog-auto-lock"
                } else {
                    "dialog-field"
                };
                node.control_id = Some(id.to_owned());
                node.value = field.inventory_value();
            }
        }
    }
}

/// Enriches shared browser controls (path, filter, list, status) for File Explorer and both file
/// choosers while each host keeps its own root scope, modal, and work.
pub fn attach_browser_inventory(app: &App, answer: &mut Inventory) {
    if !app.network.panel_open() {
        attach_browser_inventory_in(app, &layout::compute(app), answer);
    }
}

fn attach_browser_inventory_in(app: &App, layout: &Layout, answer: &mut Inventory) {
    if app.network.panel_open() {
        return;
    }
    for node in &mut answer.nodes {
        if node.role == "text-field" && layout.rename.is_some_and(|area| is_rect!(node, area)) {
            node.control_id = Some("browser-rename".to_owned());
            node.value = app
                .dialog
                .as_ref()
                .and_then(|edit| edit.field.as_ref())
                .and_then(|field| field.inventory_value());
        } else if node.role == "text" && is_rect!(node, layout.status.line.message) {
            node.control_id = Some("browser-status-message".to_owned());
        } else if layout.dialog.is_none()
            && node.role == "text-field"
            && is_rect!(node, layout.toolbar.path)
        {
            node.control_id = Some("browser-path".to_owned());
            node.value = app.path.inventory_value();
        } else if layout.dialog.is_none()
            && node.role == "text-field"
            && is_rect!(node, layout.toolbar.filter)
        {
            node.control_id = Some("browser-filter".to_owned());
            node.value = app.filter.inventory_value();
        } else if layout.dialog.is_none() && node.role == "list" && is_rect!(node, layout.list.area)
        {
            node.control_id = Some("browser-location".to_owned());
            // Keep non-UTF-8 paths as None rather than emitting a lossy display string as identity.
            node.value = app
                .directory
                .to_str()
                .filter(|address| address.starts_with('/') || *address == crate::trash::VIEW)
                .map(|address| Value::location(address, app.location_state()));
        }
    }
}

/// Name only nodes emitted from the actual permission/holder layouts. No
/// diagnostic receipt is turned into a control or readable text here.
pub fn attach_permission_holder_inventory(app: &App, answer: &mut Inventory) {
    if !app.network.panel_open() {
        attach_permission_holder_inventory_in(app, &layout::compute(app), answer);
    }
}

fn attach_permission_holder_inventory_in(app: &App, geometry: &Layout, answer: &mut Inventory) {
    if app.network.panel_open() {
        return;
    }
    let Some(open) = &app.dialog else {
        if let (Some(Target::InspectHolders(identity)), Some(volume)) =
            (geometry.status.holders_target, app.holder_offer())
        {
            for node in &mut answer.nodes {
                if node.role == "button" && is_rect!(node, geometry.status.holders) {
                    node.control_id = Some(format!("holder-offer-{identity}"));
                    node.value = Some(Value::resource(
                        "removable.volume",
                        &volume.hardware,
                        &format!("{}:{}", volume.service, volume.arrival),
                    ));
                }
            }
        }
        return;
    };
    if !matches!(
        open.kind,
        DialogKind::Properties | DialogKind::VolumeHolders
    ) {
        return;
    }
    let Some(placed) = &geometry.dialog else {
        return;
    };
    let prefix = format!("dialog-{}", open.identity());
    for node in &mut answer.nodes {
        if node.role == "button" {
            for (index, area) in placed.frame.buttons.iter().enumerate() {
                if is_rect!(node, *area) {
                    let action = if Some(index) == open.confirm_index() {
                        if open.kind == DialogKind::Properties {
                            "apply"
                        } else {
                            "close"
                        }
                    } else if Some(index) == open.alternative_index() {
                        match open.kind {
                            DialogKind::Properties if app.properties_lead_on() => "open-target",
                            DialogKind::Properties => "refresh",
                            _ => "stop",
                        }
                    } else {
                        "close"
                    };
                    node.control_id = Some(format!("{prefix}-{action}"));
                }
            }
        }
        if let Some(grid) = &placed.permissions {
            for (area, bit) in &grid.cells {
                if node.role == "checkbox" && is_rect!(node, *area) {
                    node.control_id = Some(format!("{prefix}-permission-{bit:03o}"));
                }
            }
            for (index, area) in grid.facts.iter().enumerate() {
                if node.role == "text" && is_rect!(node, *area) {
                    node.control_id = Some(format!("{prefix}-fact-{index}"));
                }
            }
            if node.role == "text" && is_rect!(node, grid.draft) {
                node.control_id = Some(format!("{prefix}-draft"));
            }
        }
        if node.role == "text" && is_rect!(node, placed.frame.complaint) {
            node.control_id = Some(format!("{prefix}-complaint"));
        }
        for (index, (area, _)) in placed.frame.note_lines.iter().enumerate() {
            if node.role == "status" && is_rect!(node, *area) {
                node.control_id = Some(format!("{prefix}-status-{index}"));
            }
        }
        for (index, (area, _)) in placed.frame.lines.iter().enumerate() {
            if node.role == "text" && is_rect!(node, *area) {
                node.control_id = Some(format!("{prefix}-message-{index}"));
            }
        }
    }
}

/// Attach identities to the actual collected sidebar rows and their direct
/// action children. Hosts of the shared browser use this same enrichment;
/// no point-provider label, geometry, drawing or input routing is changed.
fn transfer_point(
    app: &App,
    layout: &layout::Layout,
    hierarchy: &mut Hierarchy,
    x: f64,
    y: f64,
) -> bool {
    let sidebar = &layout.sidebar;
    if sidebar.transfers_heading.holds(x, y) || sidebar.transfers_status.holds(x, y) {
        let heading = sidebar.transfers_heading.holds(x, y);
        hierarchy.push_rect(
            if heading {
                ui::text("Phones and cameras").to_owned()
            } else {
                app.remote.status_text()
            },
            "list-item",
            false,
            if heading {
                sidebar.transfers_heading
            } else {
                sidebar.transfers_status
            },
            &[SIDEBAR_DRAW],
        );
        return true;
    }
    for (index, geometry) in sidebar.transfers.iter().enumerate() {
        if !geometry.area.holds(x, y) {
            continue;
        }
        let row = &app.remote.rows[index];
        let live = app.remote.live(index);
        hierarchy.push_rect(
            format!(
                "{} — {}",
                row.title,
                live.as_ref().map_or(
                    ui::text("Unavailable"),
                    crate::remote_places::transfer_status
                )
            ),
            "list-item",
            live.is_some(),
            geometry.area,
            &[SIDEBAR_DRAW, Layout::HIT_TEST],
        );
        let control = if geometry.import.holds(x, y) {
            Some((
                ui::text("Import"),
                geometry.import,
                Target::TransferImport(index),
            ))
        } else if geometry.disconnect.holds(x, y) {
            Some((
                ui::text("Disconnect"),
                geometry.disconnect,
                Target::TransferDisconnect(index),
            ))
        } else if geometry.action.holds(x, y) {
            app.transfer_label(index)
                .map(|name| (ui::text(name), geometry.action, Target::Transfer(index)))
        } else {
            None
        };
        if let Some((name, area, target)) = control {
            hierarchy.push_rect(
                format!("{name} {}", row.title),
                "button",
                app.transfer_enabled(target),
                area,
                &[SIDEBAR_DRAW, Layout::HIT_TEST, App::NAVIGATE_ACTION],
            );
        } else if geometry.title.holds(x, y) || geometry.detail.holds(x, y) {
            hierarchy.push_rect(
                if geometry.title.holds(x, y) {
                    row.title.as_str()
                } else {
                    crate::remote_places::transfer_status(row)
                },
                "text",
                false,
                if geometry.title.holds(x, y) {
                    geometry.title
                } else {
                    geometry.detail
                },
                &[SIDEBAR_DRAW],
            );
        }
        return true;
    }
    false
}

pub fn attach_transfer_inventory(app: &App, answer: &mut Inventory) {
    attach_transfer_inventory_in(app, &layout::compute(app), answer);
}

fn attach_transfer_inventory_in(app: &App, geometry: &Layout, answer: &mut Inventory) {
    if let Some(dialog) = &app.dialog {
        if let DialogKind::ImportDestination { source, .. } = &dialog.kind {
            for node in &mut answer.nodes {
                if node.role == "dialog" {
                    node.control_id =
                        Some(format!("transfer-import-destination-{}", dialog.identity()));
                } else if node.role == "text-field"
                    && geometry
                        .dialog
                        .as_ref()
                        .is_some_and(|d| is_rect!(node, d.field))
                {
                    node.control_id = Some("transfer-import-destination-field".into());
                    node.value = dialog
                        .field
                        .as_ref()
                        .and_then(|field| field.inventory_value());
                } else if node.role == "button" {
                    if let Some(placed) = &geometry.dialog {
                        if dialog.confirm_index().is_some_and(|i| {
                            placed
                                .frame
                                .buttons
                                .get(i)
                                .is_some_and(|area| is_rect!(node, *area))
                        }) {
                            node.control_id = Some("transfer-import-confirm".into());
                            node.value = Some(Value::resource(
                                "transfer.object",
                                &serde_json::to_string(source).unwrap_or_default(),
                                &format!("{}:{}", source.mount.service, source.mount.epoch),
                            ));
                        }
                    }
                }
            }
        }
        return;
    }
    if app.network.panel_open() {
        return;
    }
    for node in &mut answer.nodes {
        if node.role == "list-item" && is_rect!(node, geometry.sidebar.transfers_heading) {
            node.control_id = Some("transfer-device-observer".into());
            node.value = Some(app.remote.observer_value());
        } else if node.role == "list-item" && is_rect!(node, geometry.sidebar.transfers_status) {
            if let Some(status) = &app.remote.last_import {
                node.control_id = Some("transfer-import-receipt".into());
                node.value = Some(Value::resource(
                    "transfer.import",
                    &serde_json::to_string(status).unwrap_or_default(),
                    &format!("{}:{}", status.handle.service, status.handle.epoch),
                ));
            }
        } else if node.control_id.as_deref() == Some("browser-location")
            && app.natively_listed_root()
        {
            node.value = Some(Value::location(
                &app.directory.display().to_string(),
                app.location_state(),
            ));
        }
    }
    for (index, row) in geometry.sidebar.transfers.iter().enumerate() {
        let Some(id) = app.remote.row_id(index) else {
            continue;
        };
        let device = &app.remote.rows[index].native;
        let Some(parent) = answer
            .nodes
            .iter()
            .position(|n| n.role == "list-item" && is_rect!(n, row.area))
        else {
            continue;
        };
        let value = Value::resource(
            "transfer.device",
            &serde_json::json!({"handle": device.handle, "usb": device.usb}).to_string(),
            &format!("{}:{}", device.handle.service, device.handle.epoch),
        );
        answer.nodes[parent].control_id = Some(format!("transfer-row-{id}"));
        answer.nodes[parent].value = Some(value.clone());
        for node in &mut answer.nodes {
            if node.parent != Some(parent) || node.role != "button" {
                continue;
            }
            let action = if is_rect!(node, row.import) {
                "import"
            } else if is_rect!(node, row.disconnect) {
                "disconnect"
            } else if is_rect!(node, row.action) {
                match app.transfer_label(index) {
                    Some("Open") => "open",
                    Some("Import") => "import",
                    Some("Retry") => "retry",
                    _ => "connect",
                }
            } else {
                continue;
            };
            node.control_id = Some(format!("transfer-row-{id}-{action}"));
            node.value = Some(value.clone());
        }
    }
}

pub fn attach_device_inventory(app: &App, answer: &mut Inventory) {
    if app.dialog.is_none() && !app.network.panel_open() {
        attach_device_inventory_in(app, &layout::compute(app), answer);
    }
}

fn attach_device_inventory_in(app: &App, layout: &Layout, answer: &mut Inventory) {
    if app.dialog.is_some() || app.network.panel_open() {
        return;
    }
    for (index, geometry) in layout.sidebar.volumes.iter().enumerate() {
        let Some(identity) = app.device_row_identity(index) else {
            continue;
        };
        let row = &app.volumes[index];
        let Some(attachment) = row.attachment.as_ref() else {
            continue;
        };
        let Some(parent) = answer
            .nodes
            .iter()
            .position(|node| node.role == "list-item" && is_rect!(node, geometry.area))
        else {
            continue;
        };
        let resource = Value::resource(
            if row.whole_drive {
                "removable.drive"
            } else {
                "removable.volume"
            },
            &attachment.hardware,
            &format!("{}:{}", attachment.service, attachment.arrival),
        );
        answer.nodes[parent].control_id = Some(format!("removable-row-{identity}"));
        answer.nodes[parent].value = Some(resource);
        for node in &mut answer.nodes {
            if node.parent != Some(parent) || node.role != "button" {
                continue;
            }
            let ask = if is_rect!(node, geometry.action) {
                crate::removable::primary(row)
            } else if is_rect!(node, geometry.secondary) {
                crate::removable::secondary(row)
            } else {
                None
            };
            if let Some(ask) = ask {
                let action = crate::removable::action_identity(&ask);
                // Planning is itself distinct for each supported physical
                // removal, even though the server computes the full scope.
                let plan = if matches!(ask, crate::removable::Ask::Plan(_)) {
                    row.removal.map(|removal| match removal {
                        Removal::Unmount => "unmount",
                        Removal::Lock => "lock",
                        Removal::Eject => "eject",
                        Removal::SafelyRemove => "safely",
                        Removal::Disconnect => "disconnect",
                    })
                } else {
                    None
                };
                node.control_id = Some(format!(
                    "removable-row-{identity}-{action}{}",
                    plan.map(|kind| format!("-{kind}")).unwrap_or_default()
                ));
            }
        }
    }
}

/// Attaches modal-matching panel ID and `Network::control_id` values to network panel nodes for all
/// shared-browser hosts without altering labels, geometry, or input routing.
pub fn attach_network_inventory(app: &App, answer: &mut Inventory) {
    attach_network_inventory_in(app, None, answer);
}

fn attach_network_inventory_in(app: &App, layout: Option<&Layout>, answer: &mut Inventory) {
    let Some(identity) = app.network.panel_control_id() else {
        if app.dialog.is_none() {
            let computed;
            let layout = match layout {
                Some(layout) => layout,
                None => {
                    computed = layout::compute(app);
                    &computed
                }
            };
            for (index, row) in layout.sidebar.network.iter().enumerate() {
                let Some(connection) = app.network.connections.get(index) else {
                    continue;
                };
                let Some(value) = app.network.native_value(connection) else {
                    continue;
                };
                for node in &mut answer.nodes {
                    if is_rect!(node, row.area) {
                        node.control_id =
                            Some(format!("network-connection-{}", connection.location.id));
                        node.value = Some(value.clone());
                    } else if is_rect!(node, row.action) {
                        node.control_id =
                            Some(format!("network-disconnect-{}", connection.location.id));
                        node.value = Some(value.clone());
                    }
                }
            }
        }
        return;
    };
    let (card, controls) = crate::network::panel_controls(app);
    let Some(panel) = answer
        .nodes
        .iter()
        .position(|node| node.role == "dialog" && is_rect!(node, card))
    else {
        return;
    };
    answer.nodes[panel].control_id = Some(identity);
    // Dialogs and masked fields carry stable IDs, never resource values.
    // The exact challenge resource belongs to its Continue/Cancel buttons.
    answer.nodes[panel].value = None;
    for (control, area, _) in controls {
        let Some(identity) = app.network.control_id(control.id()) else {
            continue;
        };
        // An identity is unique within one inventory. A second control that
        // would repeat one stays anonymous rather than making the whole
        // inventory invalid.
        if answer
            .nodes
            .iter()
            .any(|node| node.control_id.as_deref() == Some(identity.as_str()))
        {
            continue;
        }
        if let Some(node) = answer
            .nodes
            .iter_mut()
            .find(|node| node.parent == Some(panel) && is_rect!(node, area))
        {
            node.control_id = Some(identity);
            node.value = app.network.control_value(control);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::payload;
    use crate::app::{App, Focus};
    use crate::keys::Key;
    use crate::layout;
    use crate::removable_devices_protocol as wire;
    use crate::test_helpers::{
        alt, connection, control, control_node as cid, device_snapshot, entry_of,
        open_with_program, plain, rebind_device_service, rect_centre as mid, seeded_app,
        sweep_grid, test_drive, test_volume, Directory,
    };
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::widget::{
        shared_build_id, SceneRect, WidgetInspectionPayload as Payload, WidgetNode,
        WidgetSourcePurpose as P, MAX_NODES,
    };
    use seeddesk_app_ui::inventory::{
        ContentState as CS, Inventory, ModalState, Node, TextSelection, Value, WorkSnapshot,
        WorkState as WS,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    const SVC: &str = "11111111111111111111111111111111";
    const SELF: &str = "crates/apps/seeddesk-app-file-browser/src/inspect.rs";
    const SHOW: &str = "Show the files whose names start with a dot";
    const HIDE: &str = "Hide the files whose names start with a dot";

    fn window(name: &str) -> (Directory, App) {
        let (s, mut a) = seeded_app(name, &["Bilder"], &[("notes.txt", b"hello")]);
        let r = crate::test_support::device_service_reply(&[(
            "Test Disk (sda1)",
            wire::VolumeState::Locked,
            None,
        )]);
        a.removable_read(Ok(r));
        a.take_requests();
        (s, a)
    }
    fn res_win(name: &str) -> (Directory, App) {
        let (s, mut a) = seeded_app(name, &["Bilder"], &[("notes.txt", b"hello")]);
        (a.width, a.height) = (1100, 1400);
        (s, a)
    }
    fn rem_model() -> wire::Snapshot {
        let drive = wire::Drive {
            detail: "96 MiB USB".into(),
            size: 96 << 20,
            ..test_drive(SVC, "drive/owned", "Fixture disk")
        };
        let v = |hw: &str| wire::Volume {
            detail: "48 MiB ext4".into(),
            filesystem: Some("ext4".into()),
            size: 48 << 20,
            ..test_volume(SVC, hw, &drive.attachment, "SAME", wire::VolumeState::Idle)
        };
        let vols = vec![v("volume/one"), v("volume/two")];
        device_snapshot(SVC, 1, vec![drive], vols)
    }
    fn no_self(a: &Payload) {
        assert!(
            a.nodes
                .iter()
                .flat_map(|n| &n.sources)
                .all(|s| s.path() != SELF),
            "source named inspect.rs"
        );
    }
    fn run(app: &App, probes: &[Probe<'_>]) -> Vec<Payload> {
        let out = check_probes(1, probes, |x, y| payload(app, x, y));
        out.iter().for_each(no_self);
        out
    }
    fn one(app: &App, r: crate::geom::Rect, sp: &str, w: &str, inter: bool) -> Payload {
        run(app, &[(mid(r), sp, w, inter)]).pop().unwrap()
    }
    fn last(p: &Payload) -> &WidgetNode {
        p.nodes.last().unwrap()
    }
    fn pt(x: i32, y: i32) -> (f64, f64) {
        (f64::from(x), f64::from(y))
    }
    fn inv(app: &App) -> Inventory {
        let i = super::inventory(app, 128);
        assert_inventory(&i, |x, y| payload(app, x, y));
        i
    }
    fn raw(app: &App) -> Inventory {
        super::inventory(app, 128)
    }
    fn cbtn(i: &Inventory, p: usize) -> &Node {
        i.nodes
            .iter()
            .find(|n| n.parent == Some(p) && n.role == "button")
            .unwrap()
    }
    fn rrow<'a>(obs: &'a Inventory, hw: &str) -> (usize, &'a Node) {
        obs.nodes.iter().enumerate().find(|(_, n)| {
            matches!(&n.value, Some(Value::Resource { identity, complete: true, .. }) if identity == hw)
        }).unwrap()
    }
    fn scope(app: &App, lim: u32) -> Value {
        cid(&super::inventory(app, lim), "file-explorer-window")
            .value
            .clone()
            .unwrap()
    }
    fn mval(id: &str, t: &str, w: Option<WorkSnapshot>) -> Value {
        Value::scope(
            Some(ModalState {
                identity: id.into(),
                title: t.into(),
            }),
            w,
        )
    }
    fn tval(t: &str, a: usize, c: usize) -> Option<Value> {
        Some(Value::text(
            t,
            Some(TextSelection {
                anchor: a,
                cursor: c,
            }),
        ))
    }
    fn loc_of(app: &App) -> Value {
        let i = raw(app);
        let list = cid(&i, "browser-location");
        assert_eq!(list.role, "list");
        list.value.clone().unwrap()
    }
    fn chk_loc(app: &App, p: &Path, s: CS) {
        assert_eq!(loc_of(app), Value::location(p.to_str().unwrap(), s));
    }
    fn list_req(app: &mut App) -> u64 {
        let ids: Vec<_> = app
            .take_requests()
            .into_iter()
            .filter_map(|r| match r {
                crate::app::Request::ListDirectory { request, .. }
                | crate::app::Request::TrashList { request } => Some(request),
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), 1);
        ids[0]
    }
    fn open_with(app: &mut App) {
        use crate::open_with::{ProgramKind::Entry, Programs};
        let programs = vec![
            open_with_program(Entry, "editor.desktop", "Editor", true, true),
            open_with_program(Entry, "clock.desktop", "Clock", false, false),
        ];
        app.open_with_dialog_with(
            "notes.txt",
            Programs {
                mime_type: "text/plain".into(),
                programs,
                omitted: 0,
            },
        );
    }

    #[test]
    fn removable_inventory_identities_replacement_and_rejections() {
        let (_s, mut app) = res_win("resource-device-rows");
        let mut model = rem_model();
        assert!(app.deliver_removable(model.clone()));
        app.take_requests();
        let before = layout::compute(&app);
        let p = mid(before.sidebar.volumes[2].action);
        let p0 = payload(&app, p.0, p.1).unwrap();
        let obs = raw(&app);
        let ((r1, n1), (r2, n2)) = (rrow(&obs, "volume/one"), rrow(&obs, "volume/two"));
        let (dr, dn) = rrow(&obs, "drive/owned");
        let inc1 = format!("{SVC}:1");
        let s_rem = cbtn(&obs, dr).control_id.clone();
        assert!(n1.control_id != n2.control_id && n1.label == n2.label);
        assert_eq!(
            dn.value,
            Some(Value::resource("removable.drive", "drive/owned", &inc1))
        );
        assert_eq!(
            n2.value,
            Some(Value::resource("removable.volume", "volume/two", &inc1))
        );
        assert!(s_rem.as_deref().unwrap().ends_with("-plan-safely"));
        for parent in [r1, r2] {
            let b = cbtn(&obs, parent);
            let (it, id) = (b.interaction, b.control_id.as_deref().unwrap());
            assert!(
                b.label == "Mount SAME"
                    && id.ends_with("-mount")
                    && it.supports_press
                    && it.enabled
            );
        }
        assert!(layout::compute(&app) == before && payload(&app, p.0, p.1).unwrap() == p0);
        let tgt = before.target_at(p.0, p.1).unwrap();
        assert_eq!(tgt, layout::Target::VolumeAction(2));
        app.activate(tgt, false);
        let req = wire::Request::Mount {
            volume: model.volumes[1].attachment.clone(),
        };
        assert_eq!(app.take_device_op().into_parts().1, req);

        let (s_row, s_drv, s_btn) = (
            n1.control_id.clone(),
            dn.control_id.clone(),
            cbtn(&obs, r1).control_id.clone(),
        );
        model.revision += 1;
        model.volumes.reverse();
        (model.drives[0].can_power_off, model.drives[0].ejectable) = (false, true);
        let ch = &mut model.volumes[1];
        (ch.title, ch.state, ch.mount_point) = (
            "Renamed".into(),
            wire::VolumeState::Mounted,
            Some("/media/owned".into()),
        );
        assert!(app.deliver_removable(model.clone()));
        let m = raw(&app);
        let ((ri, rn), (di, dn)) = (rrow(&m, "volume/one"), rrow(&m, "drive/owned"));
        let has = |id: &Option<String>| m.nodes.iter().any(|n| &n.control_id == id);
        let eject = cbtn(&m, di).control_id.as_deref().unwrap();
        let op = m
            .nodes
            .iter()
            .find(|n| n.parent == Some(ri) && n.label == "Open Renamed")
            .unwrap();
        assert!(rn.control_id == s_row && dn.control_id == s_drv && eject.ends_with("-plan-eject"));
        assert!(
            !has(&s_rem) && !has(&s_btn) && op.control_id.as_deref().unwrap().ends_with("-open")
        );

        model.revision += 1;
        model.volumes[1].attachment.arrival += 1;
        assert!(app.deliver_removable(model.clone()));
        let i2 = raw(&app);
        let (_, rep) = rrow(&i2, "volume/one");
        let inc2 = format!("{SVC}:2");
        assert!(rep.control_id != s_row);
        assert!(
            matches!(&rep.value, Some(Value::Resource { incarnation, .. }) if *incarnation == inc2)
        );
        let rep_id = rep.control_id.clone();
        rebind_device_service(&mut model, "22222222222222222222222222222222");
        model.revision = 0;
        assert!(app.deliver_removable(model));
        assert_ne!(rrow(&raw(&app), "volume/one").1.control_id, rep_id);

        let no_disk = |obs: &Inventory| {
            let res: Vec<_> = obs
                .nodes
                .iter()
                .filter(|n| matches!(n.value, Some(Value::Resource { .. })))
                .collect();
            assert!(
                res.len() == 1 && res[0].control_id.as_deref() == Some("transfer-device-observer")
            );
            assert!(
                res[0].role == "list-item" && res[0].value == Some(Value::resource("", "", ""))
            );
            assert!(!obs.nodes.iter().any(|n| n
                .control_id
                .as_deref()
                .is_some_and(|s| s.starts_with("removable-row-"))));
        };
        let (_s2, mut app) = res_win("resource-device-unknown");
        no_disk(&raw(&app));
        let mut pend = rem_model();
        pend.drives.clear();
        pend.volumes.clear();
        pend.images.push(wire::Image {
            attachment: None,
            path: "/tmp/pending.iso".into(),
            mount_point: None,
            failure: None,
            activity: Some(wire::Activity::Mounting),
        });
        assert!(app.deliver_removable(pend));
        no_disk(&raw(&app));
        let mut long = rem_model();
        long.revision = 2;
        long.volumes.truncate(1);
        let big = "x".repeat(4096);
        long.volumes[0].attachment.hardware = big.clone();
        assert!(app.deliver_removable(long));
        let idx = app
            .volumes
            .iter()
            .position(|r| r.attachment.as_ref().is_some_and(|a| a.hardware == big))
            .unwrap();
        let id = format!("removable-row-{}", app.device_row_identity(idx).unwrap());
        let i3 = raw(&app);
        let ov = cid(&i3, &id);
        assert!(ov.role == "list-item" && ov.value == Some(Value::resource("", "", "")));
        assert_eq!(super::inventory(&app, 1).nodes.len(), 1);
    }

    #[test]
    fn modal_scope_network_panel_identities_and_menu_cursor() {
        use crate::network_locations_protocol::{Question, State};
        use crate::worker::Event;

        let (_s, mut app) = window("scope-covered-dialog");
        assert_eq!(scope(&app, 128), Value::scope(None, None));
        app.press_key(Key::End);
        app.press_key(Key::F2);
        let before = layout::compute(&app);
        let p = mid(before.rename.unwrap());
        let pb = payload(&app, p.0, p.1).unwrap();
        let obs = raw(&app);
        assert!(!obs.nodes.iter().any(|n| n.role == "dialog"));
        let fld = cid(&obs, "browser-rename");
        let fval = app
            .dialog
            .as_ref()
            .unwrap()
            .field
            .as_ref()
            .unwrap()
            .inventory_value();
        let parent = &obs.nodes[fld.parent.unwrap()];
        assert_eq!(parent.role, "file");
        assert_eq!(parent.interaction.selected, Some(true));
        assert!(fld.interaction.enabled);
        assert!(fld.interaction.focused == Some(true) && fld.value == fval);
        assert_eq!(scope(&app, 1), Value::scope(None, None));
        assert!(layout::compute(&app) == before && payload(&app, p.0, p.1).unwrap() == pb);
        app.press_char(plain(), "renamed");
        app.press_key(Key::Enter);
        let (work, st) = app.foreground_work_state().unwrap();
        let ws = |state| {
            Some(WorkSnapshot {
                identity: work.to_string(),
                state,
            })
        };
        assert!(st == WS::Pending && scope(&app, 1) == Value::scope(None, ws(WS::Pending)));
        app.file_operation_event(work, Event::Done(crate::app::Outcome::default()));
        assert_eq!(scope(&app, 1), Value::scope(None, ws(WS::Succeeded)));

        let (_s2, mut app) = window("scope-network-panel");
        let nid = |n: u64| format!("network-{n}");
        assert!(
            scope(&app, 128) == Value::scope(None, None) && app.network.panel_identity().is_none()
        );
        app.network.show();
        let id1 = app.network.panel_identity().unwrap();
        let (n1, exp) = (nid(id1), mval(&nid(id1), "Network Locations", None));
        assert!(scope(&app, 128) == exp && scope(&app, 1) == exp);
        assert!(matches!(
            scope(&app, 1),
            Value::Scope {
                complete: true,
                modal: Some(_),
                work: None
            }
        ));
        let obs = raw(&app);
        let pn = find(&obs, "dialog", "Network Locations");
        assert!(obs.nodes_complete && pn.control_id.as_deref() == Some(n1.as_str()));
        assert!(app.network.panel_identity() == Some(id1) && scope(&app, 128) == exp);
        app.network.edit(false);
        assert_eq!(
            scope(&app, 1),
            mval(&n1, "Add / edit network location", None)
        );
        app.network.click(17);
        assert_eq!(
            scope(&app, 1),
            mval(&n1, "Choose a configured SSH host", None)
        );
        app.network.click(17);
        assert_eq!(
            scope(&app, 1),
            mval(&n1, "Add / edit network location", None)
        );
        app.press_key(Key::Escape);
        assert!(
            app.network.panel_identity().is_none() && scope(&app, 128) == Value::scope(None, None)
        );
        app.network.show();
        let id2 = app.network.panel_identity().unwrap();
        assert!(id2 > id1 && scope(&app, 1) == mval(&nid(id2), "Network Locations", None));
        app.press_key(Key::Escape);
        app.press_key(Key::End);
        app.press_key(Key::F2);
        app.press_char(plain(), "renamed");
        app.press_key(Key::Enter);
        let (work, st) = app.foreground_work_state().unwrap();
        let ws = |state| {
            Some(WorkSnapshot {
                identity: work.to_string(),
                state,
            })
        };
        assert_eq!(st, WS::Pending);
        app.network.show();
        let id3 = app.network.panel_identity().unwrap();
        assert!(
            id3 > id2 && scope(&app, 1) == mval(&nid(id3), "Network Locations", ws(WS::Pending))
        );
        app.file_operation_event(work, Event::Done(crate::app::Outcome::default()));
        assert!(
            app.network.panel_open()
                && scope(&app, 1) == mval(&nid(id3), "Network Locations", ws(WS::Succeeded))
        );

        let (_s3, mut app) = window("network-panel-identities");
        app.resized(1100, 900);
        let (a_id, b_id) = ("a".repeat(32), "b".repeat(32));
        let proj = connection(a_id.clone(), "Fixture projects", State::Disconnected);
        let logs = connection(b_id.clone(), "Fixture logs", State::Connected);
        app.network.show();
        app.deliver_network_settled(vec![proj.clone(), logs.clone()]);
        let ids_of = |a: &App| -> BTreeMap<String, Option<String>> {
            let i = raw(a);
            assert!(i.nodes_complete);
            let p = i.nodes.iter().position(|n| n.role == "dialog").unwrap();
            i.nodes
                .iter()
                .filter(|n| n.parent == Some(p))
                .map(|n| (n.label.clone(), n.control_id.clone()))
                .collect()
        };
        let crows = |a: &App| -> Vec<String> {
            raw(a)
                .nodes
                .into_iter()
                .filter_map(|n| n.control_id)
                .filter(|id| id.starts_with("network-connection-"))
                .collect()
        };
        let chk = |m: &BTreeMap<String, Option<String>>, l: &str, id: &str| {
            assert_eq!(m.get(l).and_then(|v| v.as_deref()), Some(id), "{l}");
        };
        let list = ids_of(&app);
        let lnames = [
            "Close",
            "Add network location…",
            "Open / Connect",
            "Disconnect",
            "Edit",
            "Forget",
            "Copy local path",
            "Copy remote address",
            "Open terminal here",
        ];
        for (c, l) in lnames.into_iter().enumerate() {
            chk(&list, l, &format!("network-control-{c}"));
        }
        let (pr, lr) = (
            format!("network-connection-{a_id}"),
            format!("network-connection-{b_id}"),
        );
        chk(&list, "Fixture projects — Disconnected", &pr);
        chk(&list, "Fixture logs — Connected", &lr);
        assert!(
            list.values().all(Option::is_some)
                && ids_of(&app) == list
                && crows(&app) == [pr.clone(), lr.clone()]
        );
        app.deliver_network_settled(vec![logs.clone(), proj.clone()]);
        assert!(ids_of(&app) == list && crows(&app) == [lr, pr]);

        app.network.edit(false);
        app.network.assume_settled();
        let form = ids_of(&app);
        let fnames = [
            "Server or address",
            "Remote folder (optional)",
            "Saved name",
            "Read only",
            "Connect when this SeedDesk session starts",
            "Connect",
            "Save disconnected",
            "Choose configured host",
            "Refresh SSH hosts",
        ];
        for (i, l) in fnames.into_iter().enumerate() {
            chk(&form, l, &format!("network-control-{}", i + 10));
        }
        let obs = raw(&app);
        let tfs: Vec<_> = obs
            .nodes
            .iter()
            .filter(|n| n.role == "text-field")
            .collect();
        assert!(
            tfs.len() == 3
                && tfs
                    .iter()
                    .all(|n| n.control_id.is_some() && n.value.is_none())
        );

        app.network.hosts = vec!["alpha".into(), "beta".into()];
        app.network.click(17);
        app.network.assume_settled();
        let h = ids_of(&app);
        for (l, id) in [
            ("alpha", "network-host-alpha"),
            ("beta", "network-host-beta"),
            ("Back to location", "network-control-17"),
        ] {
            chk(&h, l, id);
        }
        (app.network.editor, app.network.selected) = (None, Some(a_id.clone()));
        let mut ask = proj;
        ask.state = State::NeedsAuthentication;
        ask.question = Some(Question {
            serial: 7,
            text: "Passphrase for the key".into(),
            confirmation: false,
        });
        app.deliver_network_settled(vec![ask, logs]);
        let secret = "fixture-secret-731";
        app.press_char(plain(), secret);
        assert_eq!(app.network.answer.text(), secret);
        let obs = raw(&app);
        let pw = find(&obs, "password-field", "");
        let qpre = format!("network-question-{a_id}-7");
        assert!(
            obs.nodes_complete
                && pw.value.is_none()
                && pw.control_id.as_deref() == Some(format!("{qpre}-23").as_str())
        );
        assert!(!serde_json::to_string(&obs).unwrap().contains(secret));
        let q = ids_of(&app);
        chk(&q, "Continue", &format!("{qpre}-19"));
        chk(&q, "Cancel", &format!("{qpre}-20"));

        let (_s4, mut app) = window("network-panel-over-dialog");
        app.resized(1100, 900);
        app.press_key(Key::End);
        app.activate(layout::Target::NewFile, false);
        let did = format!("dialog-{}", app.dialog.as_ref().unwrap().identity());
        assert_eq!(scope(&app, 1), mval(&did, "New file", None));
        app.network.edit(false);
        app.network.assume_settled();
        let pid = app.network.panel_control_id().unwrap();
        assert!(
            app.dialog.is_some()
                && scope(&app, 1) == mval(&pid, "Add / edit network location", None)
        );
        let obs = raw(&app);
        let cids: Vec<&str> = obs
            .nodes
            .iter()
            .filter_map(|n| n.control_id.as_deref())
            .collect();
        let uniq: BTreeSet<&str> = cids.iter().copied().collect();
        assert!(
            obs.nodes_complete
                && cids.len() == uniq.len()
                && cids.iter().all(|id| !id.starts_with("dialog-"))
        );
        assert_eq!(
            find(&obs, "dialog", "").control_id.as_deref(),
            Some(pid.as_str())
        );
        let tfs: Vec<_> = obs
            .nodes
            .iter()
            .filter(|n| n.role == "text-field")
            .collect();
        assert_eq!(tfs.len(), 3);
        for (f, c) in tfs.iter().zip(10..) {
            assert!(
                f.control_id.as_deref() == Some(format!("network-control-{c}").as_str())
                    && f.value.is_none()
            );
        }
        app.press_key(Key::Escape);
        assert!(!app.network.panel_open() && scope(&app, 1) == mval(&did, "New file", None));

        app.dialog.as_mut().unwrap().title = "x".repeat(97);
        assert_eq!(
            scope(&app, 1),
            Value::Scope {
                complete: false,
                modal: None,
                work: None
            }
        );
        app.press_key(Key::Escape);
        app.press_char(alt(), "a");
        let op = raw(&app);
        assert_eq!(find(&op, "", "Actions").interaction.expanded, Some(true));
        assert!(op
            .nodes
            .iter()
            .filter(|n| n.role == "menu-item")
            .all(|n| n.interaction.selected == Some(false)));
        app.press_key(Key::Down);
        let mv = raw(&app);
        let sel: Vec<_> = mv
            .nodes
            .iter()
            .filter(|n| n.role == "menu-item" && n.interaction.selected == Some(true))
            .collect();
        assert!(
            sel.len() == 1
                && sel[0].interaction.focused == Some(true)
                && app.context_menu.unwrap().selected == Some(0)
        );
    }

    #[test]
    fn filter_path_and_listing_incarnation_inventory() {
        let (_s, mut app) = window("filter-observation");
        let filt = |a: &App| cid(&raw(a), "browser-filter").clone();
        let f0 = filt(&app).interaction;
        assert!(f0.focused == Some(false) && f0.supports_press);
        app.press_char(control(), "l");
        app.press_key(Key::Tab);
        assert_eq!(filt(&app).interaction.focused, Some(true));
        app.press_char(plain(), "notes.txt");
        assert!(app.row_count() == 1 && app.row(0).unwrap().name == "notes.txt");
        assert_eq!(filt(&app).value, tval("notes.txt", 9, 9));
        app.press_char(control(), "a");
        assert_eq!(filt(&app).value, tval("notes.txt", 0, 9));
        let typed = "é".repeat(100);
        app.press_char(plain(), &typed);
        let ed = filt(&app);
        assert!(app.row_count() == 0 && ed.label.chars().count() <= 96);
        assert_eq!(ed.value, tval(&typed, typed.len(), typed.len()));
        app.press_key(Key::Enter);
        assert!(
            filt(&app).interaction.focused == Some(false)
                && app.focus == Focus::List
                && filt(&app).value == ed.value
        );
        let _ = inv(&app);

        let (scratch, mut app) = window("path-observation");
        let bl = layout::compute(&app);
        let crumb = bl.toolbar.crumbs.last().unwrap().0;
        let bhit = bl.target_at(mid(crumb).0, mid(crumb).1);
        let pf0 = cid(&raw(&app), "browser-path").interaction;
        assert!(pf0.focused == Some(false) && !pf0.supports_press);
        let ca = one(&app, crumb, "", "", true);
        let n = ca.nodes.len();
        assert!(ca.nodes[n - 2].role == "text-field" && ca.nodes[n - 1].role == "breadcrumb");
        assert!(layout::compute(&app) == bl && bl.target_at(mid(crumb).0, mid(crumb).1) == bhit);
        app.press_char(control(), "l");
        let pf = cid(&raw(&app), "browser-path").clone();
        let sp = scratch.path.to_str().unwrap();
        assert!(pf.interaction.focused == Some(true) && pf.interaction.supports_press);
        assert_eq!(pf.value, tval(sp, 0, sp.len()));
        let typed = format!("/home/{}", "é".repeat(90));
        app.press_char(plain(), &typed);
        let ti = inv(&app);
        let pf = cid(&ti, "browser-path");
        assert!(
            pf.label.chars().count() <= 96 && pf.value == tval(&typed, typed.len(), typed.len())
        );
        chk_loc(&app, &scratch.path, CS::Ready);

        let rpath = |ch| {
            PathBuf::from(format!(
                "/run/seeddesk-filesystems/fixture/{}",
                std::iter::repeat_n(ch, 32).collect::<String>()
            ))
        };
        let (_s3, mut app) = window("listing-incarnation");
        let (a, b, c) = (rpath('a'), rpath('b'), rpath('c'));
        app.go(&a);
        let r1 = list_req(&mut app);
        app.go(&b);
        let r2 = list_req(&mut app);
        app.go(&a);
        let r3 = list_req(&mut app);
        assert!(r1 != r2 && r2 != r3 && r1 != r3);
        app.directory_listed(r1, a.clone(), Ok(Vec::new()));
        app.directory_listed(r2, b, Err("old failure".into()));
        chk_loc(&app, &a, CS::Pending);
        assert!(app.reading_directory());
        app.directory_listed(r3, a.clone(), Ok(Vec::new()));
        chk_loc(&app, &a, CS::Ready);
        app.reload();
        let r4 = list_req(&mut app);
        app.directory_listed(r3, a.clone(), Ok(Vec::new()));
        chk_loc(&app, &a, CS::Pending);
        app.directory_listed(r4, a.clone(), Err("current failure".into()));
        chk_loc(&app, &a, CS::Failed);
        assert_eq!(
            app.notice.text(),
            "Directory unreadable. The last read is still shown.\ncurrent failure"
        );

        app.go(&c);
        let f1 = list_req(&mut app);
        app.directory_listed(f1, c.clone(), Ok(Vec::new()));
        chk_loc(&app, &c, CS::Ready);
        app.press_char(control(), "l");
        assert_eq!(app.focus, Focus::Path);
        app.press_key(Key::Enter);
        let pend = raw(&app);
        assert_eq!(cid(&pend, "browser-path").interaction.focused, Some(false));
        assert_eq!(
            cid(&pend, "browser-location").value,
            Some(Value::location(c.to_str().unwrap(), CS::Pending))
        );
        let f2 = list_req(&mut app);
        assert_ne!(f1, f2);
        app.directory_listed(f1, c.clone(), Ok(Vec::new()));
        chk_loc(&app, &c, CS::Pending);
        app.directory_listed(f2, c.clone(), Ok(Vec::new()));
        chk_loc(&app, &c, CS::Ready);

        let (scratch, mut app) = window("trash-listing-incarnation");
        let tv = Path::new(crate::trash::VIEW);
        app.go(tv);
        let old = list_req(&mut app);
        app.go(&scratch.path);
        app.take_requests();
        app.go(tv);
        let cur = list_req(&mut app);
        let empty = crate::trash::Listing::default;
        app.trash_listed(old, empty());
        chk_loc(&app, tv, CS::Pending);
        let st = crate::trash::tests::Fixture::new("observed-partial-trash");
        let src = st.root.join("kept");
        seeddesk_atomic_file::write(&src, b"actual partial content").unwrap();
        let item = st.put(&src).unwrap();
        app.trash_listed(
            cur,
            crate::trash::Listing {
                items: vec![item],
                failures: vec!["one volume refused".into()],
                ..empty()
            },
        );
        chk_loc(&app, tv, CS::Failed);
        assert!(app.row_count() == 1 && app.notice.text().contains("one volume refused"));
        app.reload();
        let latest = list_req(&mut app);
        app.trash_listed(cur, empty());
        chk_loc(&app, tv, CS::Pending);
        app.trash_listed(latest, empty());
        chk_loc(&app, tv, CS::Ready);
    }

    #[test]
    fn browser_chrome_point_probes_sources_and_wire_schema() {
        let (scratch, mut app) = window("chrome-probes");
        app.clear_selection();
        let l = layout::compute(&app);
        let ((r0, _), (r1, i1)) = (l.list.rows[0], l.list.rows[1]);
        assert_eq!(app.row(i1).unwrap().name, "notes.txt");
        let (vol, grip) = (l.sidebar.volumes[0], l.split.grip);
        let gy = grip.bottom() - 2;
        let (fc, fp, fnm) = l.toolbar.crumbs.first().cloned().unwrap();
        let (lc, _, lnm) = l.toolbar.crumbs.last().cloned().unwrap();
        assert_eq!((fnm.as_str(), fp.as_path()), ("/", Path::new("/")));
        let tog = l.toolbar.rect(layout::Target::HiddenToggle);
        let views: Vec<_> = l.toolbar.views().collect();
        assert!(views.len() == 3 && !tog.is_empty() && tog.x >= views[2].0.right());
        let (sum, ln_p) = (app.summary(), format!("{lnm}*"));
        let div_r = format!("window/{}", crate::split_pane::ROLE);
        const DIV: &str = "Divider between Sidebar and File list";
        const BACK: &str = "Back (nothing to go to)";
        const ARCH: &str = "Archive — choose something first";
        let tb = |t| mid(l.toolbar.rect(t));
        let a = run(
            &app,
            &[
                (mid(r1), "", "", false),
                (mid(r0), "", "", false),
                (pt(l.split.divider.x, gy), &div_r, DIV, true),
                (pt(grip.x, gy), &div_r, "", true),
                (pt(grip.right() - 1, gy), &div_r, "", true),
                (pt(grip.x - 1, gy), "", "", false),
                (pt(grip.right(), gy), "", "", false),
                (mid(vol.action), "", "Unlock Test Disk (sda1)", true),
                (mid(vol.mark), "", "Locked", false),
                (mid(tog), "!", SHOW, true),
                (
                    mid(l.status.line.area),
                    "window/status-bar/text",
                    &sum,
                    false,
                ),
                (
                    pt(l.list.body.x + 10, l.list.body.bottom() - 2),
                    "window/list/list",
                    "",
                    false,
                ),
                (tb(layout::Target::Back), "", BACK, false),
                (tb(layout::Target::Refresh), "", "Refresh", true),
                (tb(layout::Target::Archive), "", ARCH, false),
                (mid(fc), "", "/ — /", true),
                (mid(lc), "", &ln_p, true),
                (mid(l.list.table.headings[0]), "", "Name (A to Z)", true),
                (mid(l.list.table.headings[1]), "", "Size", true),
            ],
        );
        let r1n = &a[0].nodes;
        assert!(r1n.len() >= 4 && r1n.len() <= MAX_NODES && !r1n[0].interactive);
        assert!(r1n[0].label.starts_with("File Explorer — ") && r1n[1].role == "list");
        assert!(r1n[1].label.starts_with("File list, List — ") && r1n[2].role == "list");
        assert!(
            r1n[2].label == "Files and directories" && !r1n[1].interactive && !r1n[2].interactive
        );
        assert!(r1n[3].label == "notes.txt" && r1n[3].role == "file" && r1n[3].interactive);
        assert_nested(&a[0]);
        for s in a[1].nodes.iter().flat_map(|n| &n.sources) {
            assert!(
                s.build_id() == shared_build_id()
                    && crate::source_location::in_shared_crate(&s.path())
            );
        }
        let fld = a[1].nodes.iter().find(|n| n.role == "folder").unwrap();
        let sp = |p: P| fld.sources.iter().find(|s| s.purpose == p).unwrap().path();
        const PKG: &str = "crates/apps/seeddesk-app-file-browser/src/";
        assert_eq!(
            [P::Definition, P::Draw, P::HitTest, P::Action].map(sp),
            ["layout.rs", "paint.rs", "layout.rs", "app.rs"].map(|f| format!("{PKG}{f}"))
        );
        let enc = assert_wire_schema(&a[1], 3, SceneRect::from_logical(r0), 256 * 1024);
        let (j3, s0) = (&enc["nodes"][3], &enc["nodes"][3]["sources"][0]);
        assert!(j3["label"] == "Bilder" && j3["role"] == "folder" && s0["purpose"] == "definition");
        assert!(s0["build_id"].is_string() && s0["line"].is_u64());
        assert!(
            a[2].nodes[1].sources[0] == layout::SIDEBAR_SPLIT && a[5].nodes[1].label == "Sidebar"
        );
        assert!(a[6].nodes[1].label.starts_with("File list, List — "));
        let sb = a[7]
            .nodes
            .iter()
            .any(|n| n.role == "sidebar" && !n.interactive);
        assert!(
            sb && last(&a[7]).role == "button"
                && last(&a[8]).role == "indicator"
                && last(&a[9]).role == "button"
        );
        assert!(
            a[10].nodes.iter().all(|n| !n.interactive)
                && a[11].nodes[1].label.starts_with("File list, List — ")
        );
        assert!(
            last(&a[12]).role == "button"
                && last(&a[15]).role == "breadcrumb"
                && last(&a[17]).role == "column-header"
        );
        assert_oob(app.width, app.height, |x, y| payload(&app, x, y));

        let sep = |a: &App| find(&raw(a), crate::split_pane::ROLE, "").interaction;
        assert!(!sep(&app).supports_press && sep(&app).focused == Some(false));
        assert!(app.press_key(Key::F8) && sep(&app).focused == Some(true));

        for (rect, v) in &views {
            let n = one(&app, *rect, "!", "", true);
            let nm = format!("{v:?}");
            assert!(
                last(&n).role == crate::choice::ROLE
                    && (last(&n).label.contains(&nm)
                        || last(&n).label.contains(&nm.to_lowercase()))
            );
        }
        app.set_view(crate::views::View::Grid);
        one(
            &app,
            layout::compute(&app).toolbar.views().nth(2).unwrap().0,
            "",
            "*the one shown*",
            true,
        );
        app.set_view(crate::views::View::List);
        app.toggle_hidden();
        one(&app, tog, "", HIDE, true);

        for (col, idx, want) in [
            (crate::files::Column::Size, 1, "Size (largest first)"),
            (crate::files::Column::Modified, 2, "Modified (newest first)"),
            (crate::files::Column::Modified, 2, "Modified (oldest first)"),
        ] {
            app.sort_by(col);
            one(
                &app,
                layout::compute(&app).list.table.headings[idx],
                "",
                want,
                true,
            );
        }
        app.set_view(crate::views::View::Grid);
        one(
            &app,
            layout::compute(&app).list.table.headings[2],
            "",
            "Modified (oldest first)",
            true,
        );
        app.set_view(crate::views::View::List);

        app.busy = Some("Extracting archive.tar…".into());
        app.busy_progress = Some(37);
        let ml = layout::compute(&app).status.line;
        assert_eq!(
            last(&one(&app, ml.meter, "", "37% done", false)).role,
            "meter"
        );
        one(&app, ml.message, "", "Extracting archive.tar… 37%", false);
        app.busy_progress = None;
        let ml = layout::compute(&app).status.line;
        assert!(
            ml.meter.is_empty()
                && last(&one(&app, ml.mark, "", "Extracting archive.tar…", false)).role == "mark"
        );
        app.busy = None;

        scratch.write("id_rsa", "hunter2");
        scratch.write("bundle.zip", "an archive fixture");
        app.sort_by(crate::files::Column::Name);
        app.reload();
        app.finish_fixture_listing();
        let l = layout::compute(&app);
        let (fb, nb, kb) = (
            app.row_of_name("Bilder").1,
            app.row_of_name("notes.txt").1,
            app.row_of_name("id_rsa").1,
        );
        app.select(app.row_of_name("bundle.zip").0);
        let arch = layout::compute(&app).toolbar.rect(layout::Target::Archive);
        let rm = run(
            &app,
            &[
                (mid(l.list.mark(fb)), "", "Directory", false),
                (mid(l.list.label(fb)), "", "Bilder", false),
                (mid(l.list.mark(nb)), "", "File", false),
                (mid(l.list.mark(kb)), "", "*key or a secret*", false),
                (
                    mid(arch),
                    "!",
                    "Extract this archive into a new directory",
                    true,
                ),
            ],
        );
        assert_eq!(
            [0, 1, 2, 3].map(|i| last(&rm[i]).role),
            ["image", "text", "image", "image"]
        );

        let list = layout::compute(&app).list;
        app.pointer_moved(
            f64::from(list.body.right() - 12),
            f64::from(list.body.bottom() - 12),
        );
        assert!(app.secondary_press());
        let menu = layout::compute(&app).context_menu.unwrap();
        let term = menu
            .choices()
            .into_iter()
            .find(|(_, a, _)| *a == crate::app::ContextMenuAction::OpenTerminal)
            .unwrap()
            .0;
        let cm = one(
            &app,
            term,
            "window/menu/menu-item",
            "Open Terminal Here",
            true,
        );
        assert!(
            cm.nodes[0].label.starts_with("File Explorer — ")
                && cm.nodes[1].label == "Menu for this directory"
        );
    }

    #[test]
    fn tiles_withheld_preview_folder_size_and_scrolled_sidebar_probes() {
        let (scratch, mut app) = window("tiles-and-size");
        let l = layout::compute(&app);
        let (row, idx) = l.list.rows[0];
        assert!(app.row(idx).unwrap().is_directory());
        let sc = crate::geom::Rect::new(l.list.size.x, row.y, l.list.size.width, row.height);
        one(&app, sc, "", "not measured", false);
        app.queue_visible_work();
        one(&app, sc, "", "still being added up", false);
        app.work_now();
        assert!(last(&one(&app, sc, "", "* in *", false))
            .label
            .contains("item"));

        app.set_view(crate::views::View::Grid);
        app.work_now();
        let l = layout::compute(&app);
        let (cell, idx) = l.list.rows[1];
        assert_eq!(app.row(idx).unwrap().name, "notes.txt");
        let ta = one(&app, l.list.art(cell), "", "*first*", false);
        one(&app, l.list.label(cell), "", "notes.txt", false);
        assert!(ta.nodes[1].label.starts_with("File list, Grid — ") && ta.nodes[1].role == "list");
        assert!(ta.nodes[3].label == "notes.txt" && ta.nodes[4].role == "image");

        scratch.write("secret.txt", "hunter2");
        app.reload();
        app.finish_fixture_listing();
        app.set_view(crate::views::View::Preview);
        app.work_now();
        let (idx, cell) = app.row_of_name("secret.txt");
        assert_eq!(app.row(idx).unwrap().name, "secret.txt");
        one(
            &app,
            layout::compute(&app).list.art(cell),
            "",
            "*key or a secret*",
            false,
        );

        let (_s2, mut app) = window("scrolled-sidebar-report");
        app.resized(700, 260);
        let l = layout::compute(&app);
        let sb_bot = l.sidebar.content.bottom();
        let ov = l
            .sidebar
            .places
            .iter()
            .copied()
            .chain(l.sidebar.volumes.iter().map(|r| r.area))
            .find(|r| r.bottom() > sb_bot)
            .unwrap();
        app.resized(700, app.area().height + ov.centre_y() - sb_bot);
        let l = layout::compute(&app);
        assert!(!l.sidebar.bar.track.is_empty());
        let vi = l.sidebar.volumes.len() - 1;
        let dy = l.sidebar.volumes[vi].area.centre_y() - l.sidebar.content.bottom();
        app.sidebar_scroll
            .set(usize::try_from(dy).unwrap(), layout::sidebar_extent(&app));
        let l = layout::compute(&app);
        let (below, bot) = (l.sidebar.volumes[vi].area, l.sidebar.content.bottom());
        let x = f64::from(below.x + crate::theme::role_padding() + 2);
        let (vis, out) = ((x, f64::from(bot) - 1.0), (x, f64::from(bot) + 1.0));
        assert!(below.y < bot && below.bottom() > bot + 1 && below.holds(out.0, out.1));
        assert!(below.holds(vis.0, vis.1) && l.sidebar.content.holds(vis.0, vis.1));
        assert!(payload(&app, vis.0, vis.1)
            .unwrap()
            .nodes
            .iter()
            .any(|n| n.role == "list-item"));
        assert_eq!(l.target_at(vis.0, vis.1), Some(layout::Target::Volume(vi)));
        assert!(payload(&app, out.0, out.1)
            .unwrap()
            .nodes
            .iter()
            .all(|n| n.role != "list-item"));
        assert_eq!(l.target_at(out.0, out.1), None);
        let bar = mid(l.sidebar.bar.track);
        assert!(payload(&app, bar.0, bar.1)
            .unwrap()
            .nodes
            .iter()
            .any(|n| n.label == "Sidebar scrollbar"));
    }

    #[test]
    fn dialogs_open_with_hidden_passphrase_and_overlay_probes() {
        let (_s, mut app) = window("open-with-dialog");
        open_with(&mut app);
        let l = layout::compute(&app);
        let dlg = l.dialog.as_ref().unwrap();
        assert_eq!(dlg.rows.len(), 2);
        const ED: &str = "Editor (default) — chosen";
        const CK: &str = "Clock (opens without the file)";
        const OFF: &str = "Always open with this application (off)";
        const ON: &str = "Always open with this application (on)";
        const NA: &str = "Always open with this application (not available for this program)";
        let p = run(
            &app,
            &[
                (mid(dlg.rows[0].0), "", ED, true),
                (mid(dlg.rows[1].0), "", CK, true),
                (mid(dlg.checkbox), "", OFF, true),
            ],
        );
        assert!(last(&p[0]).role == "list-item" && last(&p[2]).role == "checkbox");
        let i0 = inv(&app);
        let cb = find(&i0, "checkbox", "").interaction;
        assert!(i0.nodes_complete && find(&i0, "list-item", ED).interaction.selected == Some(true));
        assert!(find(&i0, "list-item", CK).interaction.selected == Some(false));
        assert!(cb.checked == Some(false) && cb.enabled && cb.supports_press);
        app.activate(layout::Target::DialogCheckbox, false);
        one(&app, dlg.checkbox, "", ON, true);
        assert_eq!(
            find(&raw(&app), "checkbox", "").interaction.checked,
            Some(true)
        );
        app.activate(layout::Target::DialogRow(1), false);
        one(&app, dlg.checkbox, "", NA, true);
        let ic = raw(&app);
        let cbc = find(&ic, "checkbox", "").interaction;
        assert!(!cbc.enabled && !cbc.supports_press);
        let _ = find(&ic, "list-item", "Clock (opens without the file) — chosen");

        let (_s2, mut app) = window("dialog-overlay");
        app.press_char(control(), "n");
        let l = layout::compute(&app);
        assert_eq!(
            last(&one(
                &app,
                l.dialog.as_ref().unwrap().field,
                "",
                "New directory",
                true
            ))
            .role,
            "text-field"
        );
        run(
            &app,
            &[(pt(4, l.window.bottom() - 4), "window/overlay", "", false)],
        );

        let (_s3, mut app) = window("secret");
        app.volume_primary(0);
        app.type_text("zqjxv");
        let fld = layout::compute(&app).dialog.as_ref().unwrap().field;
        let s = one(&app, fld, "", "Passphrase field (hidden)", true);
        assert!(!serde_json::to_string(&s).unwrap().contains("zqjxv"));
    }

    #[test]
    fn browser_inventory_controls_status_and_dense_semantic_grid() {
        let (_s, mut app) = window("inventory-browser");
        let b0 = inv(&app);
        let bk = find(&b0, "", "Back*").interaction;
        assert!(b0.nodes_complete && !bk.enabled && !bk.supports_press);
        assert!(find_opt(&b0, "meter", "").is_none() && find_opt(&b0, "mark", "").is_none());

        app.busy = Some("Extracting archive.tar…".into());
        app.busy_progress = Some(37);
        let cnt = raw(&app);
        assert!(cnt.nodes_complete && find_opt(&cnt, "mark", "").is_none());
        let _ = find(&cnt, "meter", "37% done");
        app.busy_progress = None;
        let unc = raw(&app);
        assert!(unc.nodes_complete && find_opt(&unc, "meter", "").is_none());
        let _ = find(&unc, "mark", "Extracting archive.tar…");
        app.busy = None;

        for (lbl, chk) in [(SHOW, false), (HIDE, true), (SHOW, false)] {
            let obs = raw(&app);
            let n = find(&obs, "", lbl);
            let it = n.interaction;
            let sh = n
                .sources
                .iter()
                .all(|s| crate::source_location::in_shared_crate(&s.file));
            assert!(
                it.checked == Some(chk)
                    && it.enabled
                    && it.supports_press
                    && !n.sources.is_empty()
                    && sh
            );
            let (x, y) = node_center(n);
            app.pointer_moved(x, y);
            app.press();
            app.release(1);
        }
        app.toggle_hidden();
        app.set_view(crate::views::View::Grid);
        app.select(0);
        let a1 = raw(&app);
        assert!(a1.nodes.iter().any(|n| n.interaction.checked == Some(true)));
        assert!(a1
            .nodes
            .iter()
            .any(|n| matches!(n.role.as_str(), "file" | "folder")
                && n.interaction.selected == Some(true)));
        assert!(a1
            .nodes
            .iter()
            .any(|n| n.role == crate::choice::ROLE && n.interaction.checked == Some(true)));
        assert_truncation(&a1, &super::inventory(&app, 3), 3);

        const N: usize = 144;
        const LIM: u32 = 128;
        let (scratch, mut app) = window("semantic-dense-grid");
        app.reload();
        let req = list_req(&mut app);
        let tname = format!("file-143-{}尾", "é".repeat(120));
        let entries = (0..N)
            .map(|i| {
                let nm = if i == N - 1 {
                    tname.clone()
                } else {
                    format!("file-{i:03}")
                };
                entry_of(scratch.path.join(&nm), crate::files::Kind::File, 0)
            })
            .collect();
        app.directory_listed(req, scratch.path.clone(), Ok(entries));
        app.resized(2400, 1300);
        app.set_view(crate::views::View::Grid);
        let tbl = layout::table(&app);
        let dh = app.area().height - tbl.body.height
            + i32::try_from(tbl.lines()).unwrap() * tbl.row_height;
        app.resized(app.area().width, dh);
        app.select(0);
        app.focus = Focus::List;
        assert!(app.press_key_mod(Key::End, control()));
        assert!(app.selected == Some(N - 1) && !app.is_selected(N - 1) && app.is_selected(0));
        let l = layout::compute(&app);
        assert!(l.list.rows.len() == N && l.list.rows.len() > LIM as usize);
        assert!(l
            .list
            .rows
            .iter()
            .all(|(a, _)| a.intersect(l.list.body) == *a));
        let diag = super::inventory(&app, LIM);
        assert!(diag.nodes.len() == LIM as usize && !diag.nodes_complete);
        let sem = seeddesk_app_ui::inventory::semantic(|| super::inventory(&app, u32::MAX));
        let vis: BTreeSet<_> = l
            .list
            .rows
            .iter()
            .map(|(_, i)| app.row(*i).unwrap().name.as_str())
            .collect();
        let rep: BTreeSet<_> = sem
            .nodes
            .iter()
            .filter(|n| n.role == "file")
            .map(|n| n.label.as_str())
            .collect();
        assert_eq!(rep, vis);
        let tgt = find(&sem, "", &tname);
        let id = tgt.control_id.clone().unwrap();
        assert!(tgt.interaction.focused == Some(true) && tgt.interaction.selected == Some(false));
        assert!(!diag
            .nodes
            .iter()
            .any(|n| n.role == "file" && n.region == tgt.region));
        app.resized(2500, dh + tbl.row_height);
        let rsem = seeddesk_app_ui::inventory::semantic(|| super::inventory(&app, u32::MAX));
        assert_eq!(find(&rsem, "", &tname).control_id.as_ref(), Some(&id));
        let nm = format!("{}尾", "é".repeat(120));
        assert!(crate::widget::label_of(&nm).chars().count() <= crate::widget::MAX_LABEL_CHARS);
        assert_eq!(
            seeddesk_app_ui::inventory::semantic(|| crate::widget::label_of(&nm)),
            nm
        );
        assert_eq!(super::inventory(&app, 3).nodes.len(), 3);
    }

    #[test]
    fn grid_sweep_covers_every_view_size_dialog_and_source_location() {
        let (_s1, plain_app) = window("sweep");
        let (_s2, mut asking) = window("sweep-dialog");
        asking.activate(layout::Target::NewFolder, false);
        for app in [&plain_app, &asking] {
            let w = layout::compute(app).window;
            sweep_grid(w.width, w.height, 13, 13, |x, y| {
                if let Some(a) = payload(app, x, y) {
                    assert_payload(&a, (x, y));
                    no_self(&a);
                }
            });
        }
        let (_s3, mut app) = window("every-point");
        let min = (
            crate::theme::MINIMUM_WIDTH as i32,
            crate::theme::MINIMUM_HEIGHT as i32,
        );
        let mut answered = 0;
        for view in crate::views::View::ALL {
            app.set_view(view);
            for dlg in [false, true] {
                if dlg {
                    app.select(0);
                    app.press_key(Key::Delete);
                    assert!(app.dialog.is_some());
                } else {
                    app.dialog = None;
                }
                for (w, h) in [min, (1000, 640), (1920, 1080)] {
                    app.resized(w, h);
                    sweep_grid(w, h, 23, 17, |x, y| {
                        let a = payload(&app, x, y).unwrap_or_else(|| panic!("({x},{y}) {w}x{h}"));
                        assert_payload(&a, (x, y));
                        no_self(&a);
                        answered += 1;
                    });
                }
            }
        }
        assert!(answered > 5_000, "only {answered} points");
    }
}

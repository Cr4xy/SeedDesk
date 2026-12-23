//! Painting never decides geometry: all boxes come from crate::layout, which hit-testing and "Point
//! at..." also use, so painting only selects colours and draws inside them.

use crate::explorer_locale as ui;
use seeddesk_ui::appearance::skin;
use seeddesk_ui::ButtonState;

use crate::app::{App, DialogStop, Focus, CRUMB_SEPARATOR};
use crate::canvas::Canvas;
use crate::controls::{self, ButtonStyle};
use crate::devices::State;
use crate::drag::Drag;
use crate::files::{self, Entry, Kind};
use crate::geom::Rect;
use crate::git::Mark;
use crate::layout::{self, Layout, Target};
use crate::looks;
use crate::preview::{self, Preview};
use crate::scrollbar::Look as ScrollLook;
use crate::split_pane::SplitStyle;
use crate::status_line::Words;
use crate::table::{self, CellAt, Part, Pointer, RowLook, TableStyle};
use crate::text::{Align, Text};
use crate::theme;
use crate::views::View;
use crate::widget::WidgetSource;
use crate::widget_source;

/// Sort/step directional marks; every mark drawn here is checked against the compiled-in font by a
/// test so missing glyphs cannot silently render as empty buttons.
pub use seeddesk_app_widgets::icon_labels::{ICON_ASCENDING, ICON_DESCENDING};
pub const LINK_ARROW: &str = " \u{2192}";

pub use crate::controls::Look;

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);

pub fn frame(canvas: &mut Canvas, app: &App) {
    let layout = layout::compute(app);
    let hovered = app.hovered_in(&layout);
    canvas.clear(theme::role_background());
    sidebar(canvas, app, &layout, hovered);
    list(canvas, app, &layout, hovered);
    // After both panes, because the band that says the divider is in use
    // lies over their edges, and before anything that stands in front.
    layout
        .split
        .paint(canvas, app.sidebar_split.look(), &SplitStyle::standard());
    toolbar(canvas, app, &layout, hovered);
    tab_strip(canvas, app, &layout, hovered);
    status(canvas, app, &layout, hovered);
    if let Some(menu) = &layout.context_menu {
        context_menu(canvas, app, menu, hovered);
    }
    if let Some(dialog) = &layout.dialog {
        self::dialog(canvas, app, dialog, hovered);
    }
    if app.network.panel_open() {
        crate::network::draw(canvas, app);
    }
}

/// Every waiting mark [`frame`] turns, where it turns it: the mark in the
/// status bar, on a volume at work in the sidebar, and in a look still being
/// read. Nothing else in the window moves by itself.
pub fn spinners(app: &App) -> Vec<Rect> {
    // Most turns of the loop have nothing to wait for, so nothing is laid
    // out to find that out.
    let devices = app.volumes.iter().any(|volume| {
        app.live_device_row(volume)
            .is_some_and(|live| live.activity.is_some())
    });
    let counted = app.busy.is_some() && app.busy_progress.is_some();
    let working = !counted && (app.busy.is_some() || app.search_running());
    if app.network.panel_open() || !(devices || working || app.look_loading()) {
        return Vec::new();
    }
    let layout = layout::compute(app);
    let sidebar = layout
        .sidebar
        .volumes
        .iter()
        .zip(&app.volumes)
        .filter(|(_, volume)| {
            app.live_device_row(volume)
                .is_some_and(|live| live.activity.is_some())
        })
        .map(|(row, _)| {
            let mark = volume_spinner(row);
            if layout.sidebar.content.is_empty() {
                mark
            } else {
                mark.intersect(layout.sidebar.content)
            }
        });
    let look = layout
        .dialog
        .as_ref()
        .filter(|_| app.look_loading())
        .map(|dialog| look_spinner(dialog.frame.content));
    sidebar
        .chain([layout.status.line.mark])
        .chain(look)
        .filter(|area| !area.is_empty())
        .collect()
}

fn volume_spinner(row: &layout::VolumeRow) -> Rect {
    let side = row.action.height.min(row.action.width);
    Rect::new(
        row.action.right() - side,
        row.action.centre_y() - side / 2,
        side,
        side,
    )
}

fn look_spinner(content: Rect) -> Rect {
    let side = theme::button_height().min(content.height);
    Rect::centred_in(content, side, side)
}

/// Drag icon surface size in logical pixels. Computed here rather than in crate::layout because it
/// is a separate non-interactive surface whose dimensions must exactly match what drag_icon draws.
pub fn drag_icon_size(app: &App, drag: &Drag) -> (i32, i32) {
    let (label, _) = drag_icon_boxes(app, drag);
    (label.right() + theme::role_padding(), drag_icon_height())
}

fn drag_icon_height() -> i32 {
    theme::role_drag_art() + theme::role_padding() * 2
}

fn drag_icon_boxes(app: &App, drag: &Drag) -> (Rect, Rect) {
    let art = Rect::new(
        theme::role_padding(),
        theme::role_padding(),
        theme::role_drag_art(),
        theme::role_drag_art(),
    );
    let wanted = app
        .text
        .measure(&drag_label(drag), theme::text_size())
        .clamp(0, theme::role_drag_label_width());
    let label = Rect::new(art.right() + theme::role_gap(), art.y, wanted, art.height);
    (label, art)
}

fn drag_label(drag: &Drag) -> String {
    if drag.len() == 1 {
        drawn_name(&drag.entry)
    } else {
        ui::items(drag.len())
    }
}

/// Draws the drag icon surface with transparent (alpha 0) pixels outside its rounded shape so it
/// floats cleanly over other windows without a rectangular background.
pub fn drag_icon(canvas: &mut Canvas, app: &App, drag: &Drag) {
    let (label, art) = drag_icon_boxes(app, drag);
    let (width, height) = drag_icon_size(app, drag);
    canvas.clear(0);
    card(
        canvas,
        Rect::new(0, 0, width, height),
        looks::widget()
            .rest(looks::colour(theme::role_chrome()))
            .edge(1, looks::colour(theme::role_button_edge())),
        skin::State::REST,
    );
    mark(canvas, app, art, &drag.entry);
    app.text.draw_in(
        canvas,
        label,
        Align::Left,
        &drag_label(drag),
        theme::text_size(),
        name_colour(&drag.entry, false),
    );
}

pub const TABS_DRAW: WidgetSource = widget_source!(Draw);

fn tab_strip(canvas: &mut Canvas, app: &App, layout: &Layout, hovered: Option<Target>) {
    let Some(strip) = &layout.tabs else {
        return;
    };
    let pressed = app.press.armed().copied();
    let state = |target: Target| {
        ButtonState::from_pointer(
            app.tabs_available() || app.renaming(),
            hovered == Some(target),
            pressed == Some(target),
        )
    };
    let titles = app.tab_titles();
    let tabs: Vec<_> = app
        .strip_tabs(&titles)
        .into_iter()
        .enumerate()
        .map(|(index, tab)| {
            tab.state(state(Target::Tab(index)))
                .close_state(state(Target::TabClose(index)))
        })
        .collect();
    crate::tabs::paint(
        canvas,
        &app.text,
        strip,
        &tabs,
        &layout::tab_style(),
        state(Target::NewTab),
    );
    strip.paint_reorder(canvas, &app.tab_reorder);
    // Edged rather than filled, so the tab keeps saying which folder it is.
    if let Some(Target::Tab(index)) = app.drop_target().and_then(|target| target.mark) {
        if let Some(slot) = strip.slot(index) {
            canvas.stroke(
                slot.visible.inset(1),
                theme::drop_edge_width(),
                theme::drop_edge(),
            );
        }
    }
}

/// What a drop would go to, drawn as the list and the sidebar draw theirs.
fn drop_mark(canvas: &mut Canvas, area: Rect) {
    canvas.fill_rounded(area, theme::role_radius(), theme::drop_target());
    canvas.stroke(area, theme::drop_edge_width(), theme::drop_edge());
}

pub const TOOLBAR_DRAW: WidgetSource = widget_source!(Draw);

/// One step of the path bar's trail, and the mark that another follows it.
fn crumb(canvas: &mut Canvas, app: &App, area: Rect, name: &str, colour: u32, followed: bool) {
    let (name_area, separator) = area.split_right(
        app.text
            .measure(CRUMB_SEPARATOR, theme::text_size())
            .min(area.width),
    );
    app.text.draw_in(
        canvas,
        name_area.inset_xy(4, 0),
        Align::Left,
        name,
        theme::text_size(),
        colour,
    );
    if followed {
        app.text.draw_in(
            canvas,
            separator,
            Align::Centre,
            CRUMB_SEPARATOR,
            theme::text_size(),
            theme::role_text_muted(),
        );
    }
}

fn toolbar(canvas: &mut Canvas, app: &App, layout: &Layout, hovered: Option<Target>) {
    let bar = layout.toolbar.area;
    canvas.fill(bar, theme::role_chrome());
    canvas.fill(
        Rect::new(bar.x, bar.bottom() - 1, bar.width, 1),
        theme::role_divider(),
    );

    if !app.host_paints_commands {
        let table = app.painted_commands();
        table
            .toolbar_with(layout.toolbar.commands, &app.text, true)
            .paint(
                canvas,
                &app.text,
                &table,
                app.pointer.map(|(x, y)| (f64::from(x), f64::from(y))),
            );
    }

    let path = layout.toolbar.path;
    let editing = app.focus == Focus::Path;
    controls::field_frame(
        canvas,
        path,
        &controls::FieldStyle::standard(),
        editing,
        false,
        1.0,
    );
    if editing {
        crate::controls::field(
            canvas,
            &app.text,
            path.inset_xy(crate::app::FIELD_TEXT_INSET, 0),
            &app.path,
            true,
        );
    } else {
        // The sign for steps left out is drawn like a step that leads nowhere.
        if let Some(rect) = layout.toolbar.crumbs_left_out {
            let _control = canvas.control_area(rect);
            crumb(
                canvas,
                app,
                rect,
                layout::CRUMBS_LEFT_OUT,
                theme::role_text_muted(),
                true,
            );
        }
        let landing = app.drop_target().and_then(|target| target.mark);
        for (index, (rect, _, name)) in layout.toolbar.crumbs.iter().enumerate() {
            let _control = canvas.control_area(*rect);
            let last = index + 1 == layout.toolbar.crumbs.len();
            let on = hovered == Some(Target::Crumb(index));
            let colour = if last {
                theme::role_text_strong()
            } else if on {
                theme::role_text()
            } else {
                theme::role_text_muted()
            };
            let landing = landing == Some(Target::Crumb(index));
            if landing {
                drop_mark(canvas, rect.inset_xy(0, 4));
            } else if on && !last {
                card(
                    canvas,
                    rect.inset_xy(0, 4),
                    looks::widget().hover(looks::colour(theme::role_row_hovered())),
                    skin::State::REST.hovered(true),
                );
            }
            crumb(canvas, app, *rect, name, colour, !last);
        }
    }

    if !layout.toolbar.search.area.is_empty() {
        let clear_state = ButtonState::from_pointer(
            !app.filter.is_empty(),
            hovered == Some(Target::FilterClear),
            app.press.armed() == Some(&Target::FilterClear),
        );
        crate::find_bar::paint_box(
            canvas,
            &app.text,
            &layout.toolbar.search,
            &app.filter,
            app.focus == Focus::Filter,
            ui::text("Search"),
            &controls::FieldStyle::standard(),
            clear_state,
        );
    }
    if !layout.toolbar.search_contents.is_empty() {
        let enabled = app.can_search_subfolders();
        let on = enabled && app.search_contents;
        let state = ButtonState::from_pointer(
            enabled,
            hovered == Some(Target::SearchContents),
            app.press.armed() == Some(&Target::SearchContents),
        );
        controls::marked_button(
            canvas,
            layout.toolbar.search_contents,
            &controls::ButtonStyle::choice(on),
            state,
            |canvas, inside, ink| {
                let side = inside.height.min(inside.width) * 3 / 5;
                crate::icon::draw(
                    canvas,
                    Rect::centred_in(inside, side, side),
                    &crate::icon::Common::Command(crate::icon::CommandIcon::Text),
                    ink,
                );
            },
        );
    }
}

pub const SIDEBAR_DRAW: WidgetSource = widget_source!(Draw);

fn sidebar(canvas: &mut Canvas, app: &App, layout: &Layout, hovered: Option<Target>) {
    let area = layout.sidebar.area;
    canvas.fill(area, theme::role_chrome());
    space(canvas, app, &layout.sidebar.space);
    // Everything above the disk band scrolls, so everything above it is drawn
    // inside the band it scrolls in and nowhere else.
    let clip = if layout.sidebar.content.is_empty() {
        area
    } else {
        layout.sidebar.content
    };
    canvas.clipped(clip, |canvas| sidebar_rows(canvas, app, layout, hovered));
    let bar = layout.sidebar.bar;
    let pointed_at = app
        .pointer
        .is_some_and(|(x, y)| bar.thumb.holds(f64::from(x), f64::from(y)));
    bar.paint(
        canvas,
        app.sidebar_scroll.look(ScrollLook::standard(), pointed_at),
    );
}

fn places_state(canvas: &mut Canvas, app: &App, layout: &Layout, hovered: Option<Target>) {
    let sidebar = &layout.sidebar;
    if !sidebar.places_checking.is_empty() {
        app.text.draw_in(
            canvas,
            sidebar.places_checking,
            Align::Right,
            ui::text("Checking…"),
            theme::small_text_size(),
            theme::role_text_muted(),
        );
    }
    if sidebar.places_line.is_empty() {
        return;
    }
    let Some(trouble) = app.places_trouble() else {
        // Everything has been found again; the line goes once the sidebar
        // is left alone, and says nothing meanwhile.
        return;
    };
    let inner = sidebar.places_line.inset_xy(theme::role_padding() + 4, 0);
    let (words, _) = inner.split_right(sidebar.places_retry.width + 4);
    app.text.draw_in(
        canvas,
        words,
        Align::Left,
        &trouble.message(),
        theme::small_text_size(),
        theme::role_text(),
    );
    sidebar_chip(
        canvas,
        app,
        sidebar.places_retry,
        ui::text("Retry"),
        Look::Plain,
        Target::PlacesRetry,
        true,
        hovered,
    );
}

fn sidebar_rows(canvas: &mut Canvas, app: &App, layout: &Layout, hovered: Option<Target>) {
    if let Some(error) = layout.sidebar.folder_error {
        app.text.draw_in(
            canvas,
            layout.sidebar.area.inset(theme::role_padding()),
            Align::Left,
            error,
            theme::text_size(),
            theme::role_text_muted(),
        );
        return;
    }
    // Only what can be pressed is a control: what a section says, such as why
    // no device could be listed, is selected like any other text.
    // Which saved location the window is standing in decides two marks at
    // once: that location is the one drawn as where this is, and no disk of
    // this machine is. A remote filesystem is not on any of them.
    let current_location = crate::network::location_of(app, &app.directory);
    let landing = app.drop_target().and_then(|target| target.mark);
    heading(
        canvas,
        &app.text,
        layout.sidebar.places_heading,
        ui::text("Places"),
    );
    pinned_rows(canvas, app, layout, hovered);
    pressable_heading(
        canvas,
        app,
        layout.sidebar.network_heading,
        ui::text("Network Locations"),
        Target::NetworkManager,
        true,
        hovered,
    );
    {
        let _control = canvas.control_area(layout.sidebar.network_add);
        if hovered == Some(Target::NetworkAdd) {
            sidebar_row_card(canvas, layout.sidebar.network_add, false, true);
        }
        app.text.draw_in(
            canvas,
            layout
                .sidebar
                .network_add
                .inset_xy(theme::role_padding(), 0),
            Align::Left,
            ui::text("Add network location…"),
            theme::text_size(),
            theme::text_directory(),
        );
    }
    for (index, row) in layout.sidebar.network.iter().enumerate() {
        let Some(c) = app.network.connections.get(index) else {
            break;
        };
        let _control = canvas.control_area(row.area);
        let here = current_location == Some(index);
        let lit = matches!(
            hovered,
            Some(Target::NetworkLocation(at) | Target::NetworkDisconnect(at)) if at == index
        );
        if landing == Some(Target::NetworkLocation(index)) {
            drop_mark(canvas, row.area.inset_xy(4, 1));
        } else {
            sidebar_row_card(canvas, row.area, here, lit);
        }
        canvas.fill_rounded(
            row.mark,
            theme::role_mark_radius(),
            // A native mount exists before it is signed in to, and none of its
            // kind has an SSHFS mount identity: the state alone says it.
            if c.state == crate::network_locations_protocol::State::Connected {
                theme::role_unlocked()
            } else {
                theme::role_locked()
            },
        );
        let available = app.network.connection_enabled(index);
        app.text.draw_in(
            canvas,
            row.title,
            Align::Left,
            &c.location.name,
            theme::text_size(),
            if !available {
                theme::role_text_disabled()
            } else if here {
                theme::role_text_strong()
            } else {
                theme::role_text()
            },
        );
        app.text.draw_in(
            canvas,
            row.detail,
            Align::Left,
            if available {
                c.state.label()
            } else {
                ui::text("Unavailable")
            },
            theme::small_text_size(),
            theme::role_text_muted(),
        );
        if let Some(label) = crate::network::sidebar_action(c) {
            sidebar_chip(
                canvas,
                app,
                row.action,
                label,
                Look::Plain,
                Target::NetworkDisconnect(index),
                app.network.can_disconnect(index),
                hovered,
            );
        }
    }
    if let Some(folders) = &layout.sidebar.folders {
        let hover = folders
            .at(
                app.pointer.map_or(-1., |p| f64::from(p.0)),
                app.pointer.map_or(-1., |p| f64::from(p.1)),
            )
            .map(|r| &r.id);
        app.folder_tree.paint(
            canvas,
            &app.text,
            folders,
            &app.folder_style(),
            hover,
            app.folder_keys,
        );
        let style = app.folder_style();
        let landing_style = crate::tree::Style {
            chosen: theme::drop_target(),
            chosen_text: style.text,
            chosen_muted: style.muted,
            ..style
        };
        for (index, row) in folders.rows.iter().enumerate() {
            let taking = layout
                .sidebar
                .folder_indices
                .get(index)
                .is_some_and(|index| landing == Some(Target::Folder(*index, false)))
                || (row.depth == 0 && landing == Some(Target::Place(row.id.0)));
            if taking {
                let Some(node) = layout
                    .sidebar
                    .folder_indices
                    .get(index)
                    .and_then(|index| app.folder_tree.row_at(*index))
                    .and_then(|row| row.node)
                else {
                    continue;
                };
                crate::tree::paint_row(
                    canvas,
                    &app.text,
                    &crate::tree::Row {
                        node,
                        depth: row.depth,
                    },
                    row,
                    &landing_style,
                    crate::tree::RowState {
                        selected: true,
                        ..Default::default()
                    },
                );
                canvas.stroke(
                    row.visible.inset_xy(4, 1),
                    theme::drop_edge_width(),
                    theme::drop_edge(),
                );
            }
        }
    }

    places_state(canvas, app, layout, hovered);

    if !layout.sidebar.transfers_heading.is_empty() {
        heading(
            canvas,
            &app.text,
            layout.sidebar.transfers_heading,
            ui::text("Phones and cameras"),
        );
        app.text.draw_in(
            canvas,
            layout
                .sidebar
                .transfers_status
                .inset_xy(theme::role_padding(), 0),
            Align::Left,
            &app.remote.status_text(),
            theme::small_text_size(),
            theme::role_text_muted(),
        );
        for (index, row) in layout.sidebar.transfers.iter().enumerate() {
            let _control = canvas.control_area(row.area);
            let device = &app.remote.rows[index];
            let live = app.remote.live(index);
            let lit = matches!(hovered, Some(Target::Transfer(at) | Target::TransferImport(at) | Target::TransferDisconnect(at)) if at == index);
            sidebar_row_card(canvas, row.area, false, lit);
            app.text.draw_in(
                canvas,
                row.title,
                Align::Left,
                &device.title,
                theme::text_size(),
                theme::role_text(),
            );
            app.text.draw_in(
                canvas,
                row.detail,
                Align::Left,
                live.as_ref().map_or(
                    ui::text("Unavailable"),
                    crate::remote_places::transfer_status,
                ),
                theme::small_text_size(),
                theme::role_text_muted(),
            );
            for (area, label, target) in [
                (
                    row.action,
                    app.transfer_label(index).map(ui::text),
                    Target::Transfer(index),
                ),
                (
                    row.import,
                    (!row.import.is_empty()).then(|| ui::text("Import")),
                    Target::TransferImport(index),
                ),
                (
                    row.disconnect,
                    (!row.disconnect.is_empty()).then(|| ui::text("Disconnect")),
                    Target::TransferDisconnect(index),
                ),
            ] {
                if let Some(label) = label {
                    sidebar_chip(
                        canvas,
                        app,
                        area,
                        label,
                        Look::Plain,
                        target,
                        app.transfer_enabled(target),
                        hovered,
                    );
                }
            }
        }
    }
    if layout.sidebar.volumes_heading.is_empty() {
        return;
    }
    pressable_heading(
        canvas,
        app,
        layout.sidebar.volumes_heading,
        ui::text("Devices"),
        Target::DevicePreferences,
        app.removable.is_some(),
        hovered,
    );
    if app.volumes.is_empty() {
        app.text.draw_in(
            canvas,
            layout
                .sidebar
                .volumes_empty
                .inset_xy(theme::role_padding() + 4, 0),
            Align::Left,
            &app.device_note()
                .unwrap_or_else(|| ui::text("No removable or encrypted volumes").to_owned()),
            theme::small_text_size(),
            theme::role_text_muted(),
        );
        return;
    }

    let current_volume = marked_volume(app);
    for (index, row) in layout.sidebar.volumes.iter().enumerate() {
        let Some(volume) = app.volumes.get(index) else {
            break;
        };
        let _control = canvas.control_area(row.area);
        let available = app.device_row_available(volume);
        let live = app.live_device_row(volume);
        let here = current_volume == Some(index);
        let lit = matches!(
            hovered,
            Some(Target::Volume(at) | Target::VolumeAction(at) | Target::VolumeSecondary(at)) if at == index
        );
        if landing == Some(Target::Volume(index)) {
            drop_mark(canvas, row.area.inset_xy(4, 1));
        } else {
            sidebar_row_card(canvas, row.area, here, lit);
        }
        canvas.fill_rounded(
            row.mark,
            theme::role_mark_radius(),
            if volume.state == State::Locked {
                theme::role_locked()
            } else {
                theme::role_unlocked()
            },
        );
        app.text.draw_in(
            canvas,
            row.title,
            Align::Left,
            &volume.title,
            theme::text_size(),
            theme::role_text(),
        );
        app.text.draw_in(
            canvas,
            row.detail,
            Align::Left,
            live.map_or(ui::text("Unavailable"), |live| live.detail.as_str()),
            theme::small_text_size(),
            theme::role_text_muted(),
        );
        // A volume that is being opened or closed shows it where it is
        // happening, rather than only in the status bar at the far corner.
        if live.is_some_and(|live| live.activity.is_some()) {
            canvas.spinner(
                volume_spinner(row),
                2,
                app.spinner_phase(),
                theme::role_locked(),
            );
            continue;
        }
        if let Some(label) = app.volume_action(volume) {
            sidebar_chip(
                canvas,
                app,
                row.action,
                label,
                if volume.state == State::Locked {
                    Look::Primary
                } else {
                    Look::Plain
                },
                Target::VolumeAction(index),
                available,
                hovered,
            );
        }
        if let Some(label) = app.removal_label(volume) {
            sidebar_chip(
                canvas,
                app,
                row.secondary,
                label,
                Look::Plain,
                Target::VolumeSecondary(index),
                available,
                hovered,
            );
        }
    }
}

/// Returns the index of the deepest mounted local volume containing app.directory (nested mounts
/// share ancestor paths, so only the deepest matches). Returns None for mounted network locations
/// so the local mount-point disk underneath is not highlighted.
pub fn marked_volume(app: &App) -> Option<usize> {
    if crate::network::location_of(app, &app.directory).is_some() {
        return None;
    }
    closest_mounted_volume(app)
}

fn closest_mounted_volume(app: &App) -> Option<usize> {
    app.volumes
        .iter()
        .enumerate()
        .filter_map(|(index, volume)| {
            let mount = std::path::Path::new(volume.open_path()?);
            files::contains(mount, &app.directory).then_some((index, mount.components().count()))
        })
        .max_by_key(|(_, depth)| *depth)
        .map(|(index, _)| index)
}

pub const SPACE_DRAW: WidgetSource = widget_source!(Draw);

/// Formats the mount point line ("Mount point: <path>") on one line with control characters in the
/// path escaped rather than rendered as replacement boxes.
fn drawn_mount_point(space: &crate::devices::Space) -> String {
    format!(
        "{}: {}",
        ui::text("Mount point"),
        crate::hidden_characters::on_one_line(&space.mount)
    )
}

fn space(canvas: &mut Canvas, app: &App, band: &layout::SpaceBand) {
    let Some(space) = &app.space else { return };
    if band.area.is_empty() {
        return;
    }
    canvas.fill(
        Rect::new(band.area.x, band.area.y, band.area.width, 1),
        theme::role_divider(),
    );
    app.text.draw_in(
        canvas,
        band.mount,
        Align::Left,
        &drawn_mount_point(space),
        theme::small_text_size(),
        theme::role_text_muted(),
    );
    canvas.fill_rounded(
        band.meter,
        theme::role_mark_radius(),
        theme::role_scroll_track(),
    );
    let full = space.used_fraction();
    let colour = if full >= 0.95 {
        theme::role_text_error()
    } else if full >= 0.85 {
        theme::role_locked()
    } else {
        theme::role_unlocked()
    };
    canvas.fill_rounded(band.used, theme::role_mark_radius(), colour);
    app.text.draw_in(
        canvas,
        band.detail,
        Align::Left,
        &space.summary(),
        theme::small_text_size(),
        theme::role_text(),
    );
}

/// The folders the person pinned, as the places above them are drawn, and the
/// line between two of them where carried folders would be pinned.
fn pinned_rows(canvas: &mut Canvas, app: &App, layout: &Layout, hovered: Option<Target>) {
    let sidebar = &layout.sidebar;
    if sidebar.pinned_heading.is_empty() {
        return;
    }
    heading(
        canvas,
        &app.text,
        sidebar.pinned_heading,
        ui::text("pinned.heading"),
    );
    let landing = app.drop_target().and_then(|target| target.mark);
    let style = app.folder_style();
    for (row, pin) in sidebar.pinned.iter().zip(app.pins()) {
        let available = app.pin_available(pin);
        let here = pin.path == app.directory;
        let taking = landing == Some(Target::Pinned(row.id));
        let style = crate::tree::Style {
            text: if available {
                style.text
            } else {
                theme::role_text_disabled()
            },
            chosen: if taking {
                theme::drop_target()
            } else {
                style.chosen
            },
            chosen_text: if taking || !available {
                style.text
            } else {
                style.chosen_text
            },
            ..style
        };
        let node = crate::tree::Node::leaf(row.id, pin.name());
        crate::tree::paint_row(
            canvas,
            &app.text,
            &crate::tree::Row {
                node: &node,
                depth: 0,
            },
            &crate::tree::Placed {
                id: row.id,
                area: row.area,
                visible: row.area.intersect(sidebar.content),
                disclosure: Rect::EMPTY,
                icon: Rect::EMPTY,
                label: row.label,
                depth: 0,
            },
            &style,
            crate::tree::RowState {
                selected: here || taking,
                hovered: hovered == Some(Target::Pinned(row.id)),
                focused: false,
            },
        );
        if app.pin_has_keys(row.id) {
            canvas.stroke(row.area.inset(1), 1, theme::field_edge_focused());
        }
        if taking {
            canvas.stroke(
                row.area.inset_xy(4, 1),
                theme::drop_edge_width(),
                theme::drop_edge(),
            );
        }
        if !row.missing.is_empty() {
            let _control = canvas.control_area(row.area);
            app.text.draw_in(
                canvas,
                row.missing,
                Align::Right,
                ui::text("Unavailable"),
                theme::small_text_size(),
                theme::role_text_muted(),
            );
        }
    }
    if !sidebar.pinned_hint.is_empty() {
        app.text.draw_in(
            canvas,
            sidebar.pinned_hint.inset_xy(theme::role_padding() + 4, 0),
            Align::Left,
            ui::text("pinned.hint"),
            theme::small_text_size(),
            theme::role_text_muted(),
        );
    }
    if let Some(Target::PinnedGap(before)) = landing {
        if sidebar.pinned_hint.is_empty() {
            let rows: Vec<_> = sidebar.pinned.iter().map(|row| row.area).collect();
            let at = before
                .and_then(|id| sidebar.pinned.iter().position(|row| row.id == id))
                .unwrap_or(rows.len());
            if let Some(line) = seeddesk_app_widgets::reorder::marker(
                seeddesk_app_widgets::reorder::Axis::Vertical,
                sidebar.content,
                &rows,
                at,
            ) {
                canvas.fill(line.inset_xy(theme::role_padding(), 0), theme::drop_edge());
            }
        } else {
            canvas.stroke(
                sidebar.pinned_hint.inset_xy(4, 1),
                theme::drop_edge_width(),
                theme::drop_edge(),
            );
        }
    }
}

/// A section's heading that opens something when it is pressed: it lights up
/// under the pointer as the rows below it do, and its words stand out.
fn pressable_heading(
    canvas: &mut Canvas,
    app: &App,
    area: Rect,
    label: &str,
    target: Target,
    enabled: bool,
    hovered: Option<Target>,
) {
    let lit = enabled && hovered == Some(target);
    if !lit {
        heading(canvas, &app.text, area, label);
        return;
    }
    let _control = canvas.control_area(area);
    sidebar_row_card(canvas, area, app.press.armed() == Some(&target), true);
    app.text.draw_in(
        canvas,
        area.inset_xy(theme::role_padding() + 4, 0),
        Align::Left,
        label,
        theme::small_text_size(),
        theme::role_text(),
    );
}

fn heading(canvas: &mut Canvas, text: &Text, area: Rect, label: &str) {
    text.draw_in(
        canvas,
        area.inset_xy(theme::role_padding() + 4, 0),
        Align::Left,
        label,
        theme::small_text_size(),
        theme::role_text_muted(),
    );
}

pub const LIST_DRAW: WidgetSource = widget_source!(Draw);

/// How much of the names under it the selection box covers. With high contrast on they keep all
/// but a trace of theirs, and the edge alone says where it is.
fn marquee_wash() -> f64 {
    if seeddesk_ui::appearance::high_contrast() {
        0.06
    } else {
        0.16
    }
}

/// The box drawn over the list to choose what it touches, inside `body`.
fn marquee(canvas: &mut Canvas, body: Rect, area: Rect) {
    canvas.clipped(body, |canvas| {
        canvas.fill_blended(area, theme::drop_edge(), marquee_wash());
        canvas.stroke(area, theme::drop_edge_width(), theme::drop_edge());
    });
}

fn list(canvas: &mut Canvas, app: &App, layout: &Layout, hovered: Option<Target>) {
    let list = &layout.list;
    let table = &list.table;
    let style = layout::style(list.view);
    // Where a drop would land, when the pointer is carrying one: a row of
    // this list, or the open folder itself, which is the list as a whole.
    let landing = app.drop_target().map(|target| target.mark);
    let landing_here = landing == Some(None);
    let look = |index: usize| RowLook {
        selected: app.row(index).is_some() && app.drawn_selected(index),
        focused: app.row(index).is_some()
            && app.focus == Focus::List
            && app.selected == Some(index),
        hovered: hovered == Some(Target::Row(index))
            || (hovered == Some(Target::DialogField) && app.renaming() && app.is_selected(index)),
        landing: landing == Some(Some(Target::Row(index))),
    };
    let on_thumb = app
        .pointer
        .is_some_and(|(x, y)| table.bar.thumb.holds(f64::from(x), f64::from(y)));
    let pointer = Pointer {
        hovered: match hovered {
            Some(Target::Heading(column)) => list
                .active_columns
                .iter()
                .position(|each| *each == column)
                .map(Part::Heading),
            Some(Target::ColumnDivider(index)) => Some(Part::Divider(index)),
            Some(Target::Scrollbar) if on_thumb => Some(Part::Thumb),
            _ => None,
        },
        pressed: app.scroll.held().then_some(Part::Thumb),
        resizing: app.column_widths.resizing(),
    };
    let sorted = if app.searching() && !app.search_sorted() {
        None
    } else {
        app.sort.sorted(list.active_columns)
    };
    table::paint_header(
        canvas,
        &app.text,
        table,
        &list.columns,
        &style,
        sorted,
        pointer,
    );

    match list.view {
        View::List => table::paint_rows(
            canvas,
            table,
            &list.columns,
            &style,
            look,
            |canvas, cell| {
                if let Some(entry) = app.row(cell.row) {
                    row_cell(canvas, app, layout, &style, cell, entry);
                } else if cell.column == 0 {
                    cell.write(
                        canvas,
                        &app.text,
                        &style,
                        ui::text("listing.row.loading"),
                        theme::role_text_muted(),
                    );
                }
            },
        ),
        View::Preview | View::Grid => canvas.clipped(list.body, |canvas| {
            for (cell, index) in &list.rows {
                if !canvas.reaches(*cell) {
                    continue;
                }
                let Some(entry) = app.row(*index) else {
                    app.text.draw_in(
                        canvas,
                        cell.inset_xy(style.padding, 0),
                        Align::Centre,
                        ui::text("listing.row.loading"),
                        style.text_size,
                        theme::role_text_muted(),
                    );
                    continue;
                };
                if list.view == View::Grid {
                    tile(canvas, app, layout, &style, *cell, entry, look(*index));
                } else {
                    table::paint_row(canvas, *cell, *index, look(*index), &style);
                    preview_row(canvas, app, layout, *cell, entry);
                }
            }
        }),
    }

    if let Some(area) = app.marquee_box(table) {
        marquee(canvas, list.body, area);
    }

    if let (Some(area), Some(edit)) = (layout.rename, app.dialog.as_ref()) {
        if let Some(field) = &edit.field {
            let mut style = controls::FieldStyle::standard();
            if edit.complaint.is_some() {
                style.focused_edge = theme::role_text_error();
            }
            canvas.clipped(area, |canvas| {
                controls::styled_field_box(
                    canvas,
                    &app.text,
                    area,
                    controls::field_text_area(area),
                    field,
                    !edit.busy(),
                    "",
                    &style,
                );
            });
        }
    }

    if list.rows.is_empty() {
        app.text.draw_in(
            canvas,
            Rect::new(
                list.body.x,
                list.body.y + seeddesk_ui::appearance::metric(20),
                list.body.width,
                app.text
                    .line_height(theme::text_size())
                    .max(theme::row_height()),
            ),
            Align::Centre,
            &empty_list_message(app),
            theme::text_size(),
            theme::role_text_muted(),
        );
    }

    table::paint_bar(canvas, table, &style, pointer);

    if landing_here {
        outline(
            canvas,
            list.area,
            theme::drop_edge_width(),
            theme::drop_edge(),
        );
    }
}

/// Returns the placeholder message for an empty list view. Unread directories (e.g. slow network
/// mounts) must show a waiting state rather than falsely claiming the folder is empty.
pub fn empty_list_message(app: &App) -> String {
    if let Some(search) = &app.file_search {
        if let Some(error) = &search.error {
            return error.display();
        }
        return ui::text(if app.search_running() {
            "Searching…"
        } else {
            "No matches found."
        })
        .to_owned();
    }
    if app.reading_directory() && app.unread() {
        return if app.in_trash() {
            ui::text("Reading Trash…").to_owned()
        } else if app.listing_waiting_capacity() {
            ui::text("listing.waiting").to_owned()
        } else {
            ui::text("Reading this directory…").to_owned()
        };
    }
    if app.filter.is_empty() {
        ui::text("This directory is empty.").to_owned()
    } else {
        ui::text("Nothing here matches the filter.").to_owned()
    }
}

/// A line drawn just inside `area`, leaving what is already there alone.
fn outline(canvas: &mut Canvas, area: Rect, thickness: i32, colour: u32) {
    if area.is_empty() {
        return;
    }
    let thickness = thickness.clamp(1, area.width.min(area.height) / 2);
    canvas.fill(Rect::new(area.x, area.y, area.width, thickness), colour);
    canvas.fill(
        Rect::new(area.x, area.bottom() - thickness, area.width, thickness),
        colour,
    );
    canvas.fill(Rect::new(area.x, area.y, thickness, area.height), colour);
    canvas.fill(
        Rect::new(area.right() - thickness, area.y, thickness, area.height),
        colour,
    );
}

fn is_cut(app: &App, entry: &Entry) -> bool {
    if let Some(cut) = app.listing_cut(&entry.path) {
        return cut;
    }
    app.clip
        .as_ref()
        .is_some_and(|clip| clip.cut && clip.paths.contains(&entry.path))
}

fn muted(app: &App, entry: &Entry) -> bool {
    is_cut(app, entry)
        || !app.entry_available(entry)
        || app
            .git_mark(entry)
            .is_some_and(|marked| marked.mark == Mark::Ignored)
}

fn name_colour(entry: &Entry, cut: bool) -> u32 {
    if cut {
        theme::role_text_muted()
    } else if entry.is_directory() {
        theme::text_directory()
    } else if matches!(entry.kind, Kind::Other) {
        theme::role_text_muted()
    } else {
        theme::role_text()
    }
}

/// Formats an entry name for display via marked_name, escaping bidi-override and invisible
/// characters to prevent spoofing and appending / for directories or LINK_ARROW for symlinks.
fn drawn_name(entry: &Entry) -> String {
    marked_name(&entry.name, entry).0
}

/// [`drawn_name`] for `name`, and where its suffix begins: its last dot,
/// in its last component and not leading it.
fn marked_name(name: &str, entry: &Entry) -> (String, Option<usize>) {
    let mut label = crate::hidden_characters::on_one_line(name).into_owned();
    let last = label.rfind('/').map_or(0, |slash| slash + 1);
    let suffix = label.rfind('.').filter(|&dot| dot > last);
    if entry.is_directory() {
        label.push('/');
    }
    if entry.link {
        label.push_str(LINK_ARROW);
    }
    (label, suffix)
}

/// Returns the display label and the start index of the preserved tail (real extension plus status
/// suffixes) so truncation keeps the true extension visible against spoofing (e.g. "holiday.png...
/// .jar").
fn drawn_available_name(app: &App, entry: &Entry) -> (String, Option<usize>) {
    if app.rename_path() == Some(entry.path.as_path()) {
        return (String::new(), None);
    }
    let (mut label, suffix) = if app.searching() {
        marked_name(&app.entry_display_name(entry), entry)
    } else {
        marked_name(&entry.name, entry)
    };
    if !app.entry_available(entry) {
        label = format!("{} — {}", label, ui::text("Unavailable"));
    } else if app.trash_entry_read_only(entry) {
        // Still the row it was listed as, so it can be opened for what is
        // known about it; it just cannot be restored or deleted.
        label = format!("{} — {}", label, ui::text("Details unreadable"));
    }
    (label, suffix)
}

/// An entry's name, with the words that were searched for lit up in it.
fn name(
    canvas: &mut Canvas,
    app: &App,
    entry: &Entry,
    (area, align): (Rect, Align),
    (label, suffix): (&str, Option<usize>),
    size: f32,
) {
    let own = crate::hidden_characters::on_one_line(&entry.name).len();
    // What is written behind a name, as an arrow or that it is unavailable, is not searched.
    let found = label
        .get(..own)
        .map_or_else(Vec::new, |name| app.found_in_name(name));
    app.text.draw_in_keeping_end_marked(
        canvas,
        area,
        align,
        label,
        suffix,
        size,
        name_colour(entry, muted(app, entry)),
        &crate::text::Marks {
            ranges: &found,
            fill: crate::find_bar::role_match(),
            ink: theme::role_text(),
        },
    );
}

fn row_cell(
    canvas: &mut Canvas,
    app: &App,
    layout: &Layout,
    style: &TableStyle,
    cell: &CellAt,
    entry: &Entry,
) {
    let _control = crate::shown_text::control();
    match layout.list.active_columns.get(cell.column) {
        Some(crate::files::Column::Name) => {
            let row = Rect::new(
                layout.list.body.x,
                cell.area.y,
                layout.list.body.width,
                cell.area.height,
            );
            mark(canvas, app, layout.list.mark(row), entry);
            let (label, suffix) = drawn_available_name(app, entry);
            name(
                canvas,
                app,
                entry,
                (layout.list.label(row), Align::Left),
                (&label, suffix),
                style.text_size,
            );
        }
        Some(column @ (crate::files::Column::Location | crate::files::Column::Original)) => {
            let raw = if *column == crate::files::Column::Original {
                app.original_location_text(entry)
            } else {
                app.entry_location(entry)
            };
            let location = crate::hidden_characters::on_one_line(&raw);
            // The folder a match lies in stands last, so a long path gives
            // way at its start.
            app.text.draw_in_from_the_end(
                canvas,
                cell.inner(style),
                cell.align,
                &location,
                style.text_size,
                theme::role_text_muted(),
            );
        }
        Some(crate::files::Column::Size) => cell.write(
            canvas,
            &app.text,
            style,
            &app.size_text(entry),
            theme::role_text_muted(),
        ),
        Some(crate::files::Column::Deleted) => cell.write(
            canvas,
            &app.text,
            style,
            &app.deleted_text(entry),
            theme::role_text_muted(),
        ),
        Some(crate::files::Column::Modified) | None => cell.write(
            canvas,
            &app.text,
            style,
            &entry
                .modified
                .map_or_else(String::new, |at| crate::localtime::format(at, &app.zone)),
            theme::role_text_muted(),
        ),
    }
}

fn preview_row(canvas: &mut Canvas, app: &App, layout: &Layout, cell: Rect, entry: &Entry) {
    let _control = crate::shown_text::control();
    art(canvas, app, layout.list.art(cell), entry);
    let (label, suffix) = drawn_available_name(app, entry);
    name(
        canvas,
        app,
        entry,
        (layout.list.label(cell), Align::Left),
        (&label, suffix),
        theme::text_size(),
    );
    app.text.draw_in(
        canvas,
        layout.list.detail(cell),
        Align::Left,
        &detail_of(app, entry),
        theme::small_text_size(),
        theme::role_text_muted(),
    );
}

fn tile(
    canvas: &mut Canvas,
    app: &App,
    layout: &Layout,
    style: &TableStyle,
    cell: Rect,
    entry: &Entry,
    look: RowLook,
) {
    let _control = crate::shown_text::control();
    let face = layout.list.face(cell);
    let colour = if look.landing {
        style.landing
    } else if look.selected {
        style.selected
    } else if look.hovered {
        theme::role_tile_hovered()
    } else {
        theme::role_tile()
    };
    let tile = looks::widget().rest(looks::colour(colour));
    let tile = if let Some((edge, thickness)) = style.edge(look) {
        tile.edge(thickness, looks::colour(edge))
    } else if look.selected {
        tile
    } else {
        tile.edge(1, looks::colour(theme::role_tile_edge()))
    };
    card(canvas, face, tile, skin::State::REST);
    art(canvas, app, layout.list.art(cell), entry);
    let (label, suffix) = drawn_available_name(app, entry);
    name(
        canvas,
        app,
        entry,
        (layout.list.label(cell), Align::Centre),
        (&label, suffix),
        theme::text_size(),
    );
    let tile_detail = if app.searching() {
        crate::hidden_characters::on_one_line(&app.entry_location(entry)).into_owned()
    } else {
        app.size_text(entry)
    };
    app.text.draw_in(
        canvas,
        layout.list.detail(cell),
        Align::Centre,
        &tile_detail,
        theme::small_text_size(),
        theme::role_text_muted(),
    );
}

fn detail_of(app: &App, entry: &Entry) -> String {
    let mut parts = Vec::new();
    if app.searching() {
        let raw = app.entry_location(entry);
        let location = crate::hidden_characters::on_one_line(&raw);
        if !location.is_empty() {
            parts.push(location.into_owned());
        }
    }
    if app.in_trash() {
        let raw = app.original_location_text(entry);
        parts.push(crate::hidden_characters::on_one_line(&raw).into_owned());
    }
    let size = app.size_text(entry);
    if !size.is_empty() {
        parts.push(size);
    }
    if app.in_trash() {
        let deleted = app.deleted_text(entry);
        if !deleted.is_empty() {
            parts.push(deleted);
        }
    } else if let Some(at) = entry.modified {
        parts.push(crate::localtime::format(at, &app.zone));
    }
    parts.join(&format!(" {} ", crate::text::BULLET))
}

/// Draws an entry's preview art without blocking the frame: renders a type mark immediately while
/// the thumbnail is pending and replaces it once ready.
fn art(canvas: &mut Canvas, app: &App, area: Rect, entry: &Entry) {
    if area.is_empty() {
        return;
    }
    let mut drawn = square_in(area);
    if entry.is_directory() {
        folder_mark(canvas, area, folder_colour(app, entry));
    } else {
        match app.preview_of(entry) {
            Some(Preview::Picture(picture)) => {
                drawn = layout::look_picture(area, picture);
                thumbnail(canvas, app, drawn, picture);
            }
            Some(Preview::Lines(lines)) => {
                drawn = area;
                quoted(canvas, app, area, lines);
            }
            Some(Preview::Withheld) => locked_mark(canvas, area),
            Some(Preview::Nothing) | None => page_mark(canvas, app, area, entry),
        }
    }
    git_badge(canvas, app, area, drawn, entry);
}

/// Draws the small row mark (or cached thumbnail for quick scanning). Intentionally omits extension
/// text and quoted text lines (unreadable at row size); checks folder and key-file marks from entry
/// metadata first so sensitive files are never opened.
fn mark(canvas: &mut Canvas, app: &App, area: Rect, entry: &Entry) {
    if area.is_empty() {
        return;
    }
    let mut drawn = square_in(area);
    if entry.is_directory() {
        folder_mark(canvas, area, folder_colour(app, entry));
    } else if preview::withheld(&entry.path) {
        locked_mark(canvas, area);
    } else if let Some(Preview::Picture(picture)) = app.preview_of(entry) {
        drawn = layout::look_picture(area, picture);
        thumbnail(canvas, app, drawn, picture);
    } else {
        paper(canvas, area);
    }
    git_badge(canvas, app, area, drawn, entry);
}

/// Draw a made preview, reduced to the pixels it takes here once and kept
/// that way: a page of photographs is repainted on every step of scrolling.
fn thumbnail(
    canvas: &mut Canvas,
    app: &App,
    area: Rect,
    picture: &std::sync::Arc<crate::picture::Picture>,
) {
    let size = canvas.device(area);
    app.thumbnails
        .drawn(picture, size.width, size.height, |picture| {
            canvas.picture(area, picture);
        });
}

/// The box a drawn mark stands in, in the middle of `area`.
fn square_in(area: Rect) -> Rect {
    let side = area.width.min(area.height);
    Rect::centred_in(area, side, side)
}

fn folder_colour(app: &App, entry: &Entry) -> u32 {
    if app
        .git_mark(entry)
        .is_some_and(|marked| marked.mark == Mark::Ignored)
    {
        theme::role_text_muted()
    } else {
        theme::text_directory()
    }
}

/// How far across a Git badge is at most, before the screen's scale: in a
/// tile it stays a badge on the picture rather than a second picture.
const GIT_BADGE_MOST: i32 = 22;

/// Draws the Git status badge using distinct shapes as well as colours for accessibility.
/// Intentionally omits a badge for Git-ignored entries (indicated via muted name/folder styling
/// instead). It hangs on the corner of what was `drawn`, so it lies on a wide or tall picture
/// rather than in the room beside it, and stays inside `area`.
fn git_badge(canvas: &mut Canvas, app: &App, area: Rect, drawn: Rect, entry: &Entry) {
    let Some(marked) = app.git_mark(entry) else {
        return;
    };
    let colour = match marked.mark {
        Mark::Ignored => return,
        Mark::Changed => theme::role_locked(),
        Mark::Staged => theme::role_link(),
        Mark::New => theme::role_text_success(),
        Mark::Conflicted => theme::role_text_error(),
    };
    let side = area.width.min(area.height);
    if side < 12 {
        return;
    }
    // Three quarters of a row's little mark, and hung over its corner so the
    // mark still shows beside it; on a tile's picture it lies inside.
    let chip = git_chip(area, drawn);
    let across = chip.width;
    // The disc is the colour and the shape is cut in it in the colour of the
    // page, which also rings it, so it reads on any row or picture.
    canvas.fill_outlined(chip, across / 2, 1, theme::role_paper(), colour);
    crate::icon::draw(canvas, chip, &GitBadge(marked.mark), theme::role_paper());
}

fn git_chip(area: Rect, drawn: Rect) -> Rect {
    let side = area.width.min(area.height);
    let across = (side * 3 / 4).min(seeddesk_ui::appearance::metric(GIT_BADGE_MOST));
    let over = if across * 2 > side { across / 5 } else { 0 };
    Rect::new(
        (drawn.right() - across + over).max(area.x),
        (drawn.bottom() - across + over).max(area.y),
        across,
        across,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GitBadge(Mark);

impl crate::icon::Picture for GitBadge {
    fn sketch(&self, sketch: &mut crate::icon::Sketch) {
        const LINE: f64 = 0.15;
        match self.0 {
            Mark::Changed => {
                sketch.disc((0.5, 0.5), 0.16);
            }
            Mark::Staged => {
                sketch.stroke(&[(0.28, 0.52), (0.44, 0.68), (0.72, 0.36)], LINE);
            }
            Mark::New => {
                sketch.stroke(&[(0.5, 0.28), (0.5, 0.72)], LINE);
                sketch.stroke(&[(0.28, 0.5), (0.72, 0.5)], LINE);
            }
            Mark::Conflicted => {
                sketch.stroke(&[(0.5, 0.26), (0.5, 0.54)], LINE);
                sketch.disc((0.5, 0.73), 0.085);
            }
            Mark::Ignored => {}
        }
    }
}

/// Draws a withheld/uninspected file using the standard page background with only the padlock
/// tinted in role_locked(), signalling a locked regular file rather than a distinct file type.
fn locked_mark(canvas: &mut Canvas, area: Rect) {
    let page = paper(canvas, area);
    if page.is_empty() {
        return;
    }
    canvas.padlock(
        Rect::centred_in(page, page.width * 2 / 3, page.height),
        theme::role_locked(),
    );
}

/// How large the first lines of a file are drawn on the page that stands for
/// it. Small enough that a preview reads as a shape of text rather than as
/// something to be read at arm's length.
const QUOTED_TEXT_SIZE: f32 = 8.0;

fn quoted(canvas: &mut Canvas, app: &App, area: Rect, lines: &[String]) {
    canvas.fill_outlined(area, 3, 1, theme::role_page_mark(), theme::role_paper());
    let inner = area.inset(4);
    let line_height = app.text.line_height(QUOTED_TEXT_SIZE).max(1);
    canvas.clipped(inner, |canvas| {
        for (index, line) in lines.iter().enumerate() {
            let top = inner.y + i32::try_from(index).unwrap_or(0) * line_height;
            if top + line_height > inner.bottom() {
                break;
            }
            app.text.draw_in(
                canvas,
                Rect::new(inner.x, top, inner.width, line_height),
                Align::Left,
                line,
                QUOTED_TEXT_SIZE,
                theme::role_text_muted(),
            );
        }
    });
}

fn folder_mark(canvas: &mut Canvas, area: Rect, colour: u32) {
    let side = area.width.min(area.height);
    if side < 8 {
        return;
    }
    let body = Rect::centred_in(area, side * 3 / 4, side / 2);
    let tab = Rect::new(body.x, body.y - side / 8, body.width * 2 / 5, side / 6);
    // The tab is a couple of pixels tall even in a tile, so its own radius is
    // already all the curve that fits and needs no reduction.
    canvas.fill_rounded(tab, 2, colour);
    canvas.fill_rounded(body, corner(body.width), colour);
}

fn page_mark(canvas: &mut Canvas, app: &App, area: Rect, entry: &Entry) {
    let page = paper(canvas, area);
    if page.is_empty() {
        return;
    }
    if let Some(suffix) = suffix_of(&entry.name) {
        app.text.draw_in(
            canvas,
            page,
            Align::Centre,
            &suffix,
            theme::small_text_size(),
            theme::role_text_muted(),
        );
    }
}

fn paper(canvas: &mut Canvas, area: Rect) -> Rect {
    let side = area.width.min(area.height);
    if side < 8 {
        return Rect::EMPTY;
    }
    let page = Rect::centred_in(area, side * 5 / 9, side * 3 / 4);
    canvas.fill_outlined(
        page,
        corner(page.width),
        1,
        theme::role_page_mark(),
        theme::role_paper(),
    );
    page
}

/// Computes corner radius for file/folder marks as (across / 9).clamp(1, 3): preserves the standard
/// 3px radius on tiles while preventing tiny (~8px) list-row marks from turning into lozenges.
fn corner(across: i32) -> i32 {
    (across / 9).clamp(1, 3)
}

/// Extracts a short (1-4 alphanumeric chars) trailing extension after the last dot so multi-dot
/// archives use the final suffix and dated/hyphenated names are ignored.
fn suffix_of(name: &str) -> Option<String> {
    let (stem, suffix) = name.rsplit_once('.')?;
    if stem.is_empty() || suffix.is_empty() || suffix.len() > 4 {
        return None;
    }
    suffix
        .chars()
        .all(|character| character.is_ascii_alphanumeric())
        .then(|| suffix.to_uppercase())
}

pub const STATUS_DRAW: WidgetSource = widget_source!(Draw);

fn status(canvas: &mut Canvas, app: &App, layout: &Layout, hovered: Option<Target>) {
    layout.status.line.paint(canvas, &app.text);
    for (area, label, enabled, target) in [
        (
            layout.status.retry,
            ui::text("Retry"),
            app.network_retry_enabled(),
            Some(Target::NetworkRetry),
        ),
        (
            layout.status.holders,
            ui::text("holders.offer"),
            app.holder_offer_enabled(),
            layout.status.holders_target,
        ),
        (
            layout.status.cancel,
            stop_label(app),
            app.cancel_transfer_enabled(),
            Some(Target::CancelTransfer),
        ),
    ] {
        if !area.is_empty() {
            button(
                canvas,
                &app.text,
                area,
                label,
                Look::Plain,
                enabled,
                target.is_some() && hovered == target,
                target.is_some() && app.press.armed().copied() == target,
            );
        }
    }
}

pub fn stop_label(app: &App) -> &'static str {
    use crate::app::FileOperationKind as Kind;
    ui::text(match app.file_operation_kind() {
        Some(Kind::Copy) => "Stop copy",
        Some(Kind::ArchiveCreation) => "stop.archive.create",
        Some(Kind::ArchiveExtraction) => "stop.archive.extract",
        Some(Kind::Import) => "stop.import",
        Some(Kind::CrossVolumeMove) => "stop.move",
        Some(Kind::PermanentDeletion) => "stop.delete",
        Some(Kind::Other) | None => "stop.other",
    })
}

pub(crate) fn stop_room(app: &App) -> i32 {
    [
        "Stop copy",
        "stop.archive.create",
        "stop.archive.extract",
        "stop.import",
        "stop.move",
        "stop.delete",
        "stop.other",
    ]
    .iter()
    .map(|key| app.label_button_width(ui::text(key)))
    .max()
    .unwrap_or(0)
}

/// Returns the status message key while cancelling an operation: archives stage privately so early
/// cancellation leaves no destination output, copies leave already-copied items, and workers stop
/// only after the current filesystem call finishes.
pub(crate) fn stopping_key(kind: Option<crate::app::FileOperationKind>) -> &'static str {
    use crate::app::FileOperationKind as Kind;
    match kind {
        Some(Kind::ArchiveCreation) => "stopping.archive.create",
        Some(Kind::ArchiveExtraction) => "stopping.archive.extract",
        Some(Kind::Copy | Kind::Import | Kind::CrossVolumeMove) => {
            "Stopping after the current filesystem request. Any partial copy will remain."
        }
        Some(Kind::PermanentDeletion) => "stopping.delete",
        Some(Kind::Other) | None => "stopping.other",
    }
}

/// What the line says while a Close waits for the work in front of it: that
/// it is stopping, and what that leaves, or that it cannot be stopped safely
/// and is being let finish. The window never closes by itself afterwards.
fn close_waiting(app: &App) -> Option<String> {
    app.file_close_waiting()?;
    Some(if app.transfer_cancel_requested {
        ui::format(
            "close.waiting.stopping",
            &[(
                "stopping",
                ui::text(stopping_key(app.file_operation_kind())),
            )],
        )
    } else {
        ui::text("close.waiting.finishing").to_owned()
    })
}

/// Selects the status bar text in priority order: active/stopping work first, then hover-drag
/// destination preview, then the latest operation outcome, and finally the open folder summary.
pub fn status_message(app: &App) -> Words {
    status_message_or(app, || app.summary())
}

/// [`status_message`], saying `summary` when there is nothing else to say:
/// for a caller that has [`App::summary`], which walks every entry, in hand.
pub(crate) fn status_message_or(app: &App, summary: impl FnOnce() -> String) -> Words {
    if let Some(reason) = app
        .dialog
        .as_ref()
        .filter(|edit| app.renaming() && !edit.busy())
        .and_then(|edit| edit.complaint.as_deref())
    {
        return Words::trouble(reason);
    }
    if let Some(reason) = app.network.hidden_failure() {
        return Words::trouble(reason);
    }
    let closing = close_waiting(app);
    if let Some(busy) = closing.as_ref().or(app.busy.as_ref()) {
        // The percentage is written beside the sentence as well as drawn in
        // the meter: a number is what somebody reads to tell a stuck
        // operation from a slow one.
        let entry = app.transfer_entry().filter(|_| closing.is_none());
        let gap = if entry.is_some() { " · " } else { " " };
        let mut words = match app.busy_progress {
            Some(percent) => format!("{busy}{gap}{}%", crate::regional::integer(percent)),
            None => busy.clone(),
        };
        // The entry comes last, so shortening a long name takes neither the
        // amount nor the percentage away.
        if let Some(entry) = entry {
            words.push_str(gap);
            words.push_str(entry);
        }
        return Words::plain(words);
    }
    if app.drop_target().is_some_and(|target| target.pins()) {
        return Words::plain(ui::text("pinned.drop"));
    }
    if let Some(target) = app.drop_target() {
        return Words::plain(ui::format_or_detail(
            match app.drop_action() {
                crate::app::DropAction::Move => "Move into {name}",
                crate::app::DropAction::Copy => "Copy into {name}",
            },
            &[("name", &target.name)],
            "File operation information",
            target.name.clone(),
        ));
    }
    // Cached rows from earlier visits remain usable while unconfirmed. Both directory readers may
    // still be busy on earlier slow directories, so new navigations wait for capacity rather than
    // claiming those reads were cancelled.
    let waiting = app.listing_waiting_capacity() && app.reading_directory() && !app.in_trash();
    if app.showing_remembered() {
        return Words::plain(ui::text(if waiting {
            "listing.waiting.remembered"
        } else {
            "Showing this directory as it was. Reading it again…"
        }));
    }
    if waiting {
        return Words::plain(ui::text("listing.waiting.status"));
    }
    // A Close that waited for its work keeps the window open with how that
    // work ended; the next Close closes it.
    if let Some((identity, outcome)) = app.file_close_receipt() {
        if !app.foreground_pending()
            && app
                .foreground_work_state()
                .is_some_and(|(latest, _)| latest == identity)
        {
            let ended = app.notice.or_else(|| {
                if outcome.failed {
                    Words::trouble(outcome.display_message())
                } else {
                    Words::plain(outcome.display_message())
                }
            });
            return Words::new(
                format!("{} {}", ended.text, ui::text("close.ready")),
                ended.tone,
            );
        }
    }
    app.notice.or_else(|| {
        if app.file_search.as_ref().is_some_and(|s| s.error.is_some()) {
            Words::trouble(summary())
        } else {
            Words::quiet(summary())
        }
    })
}

pub const CONTEXT_MENU_DRAW: WidgetSource = widget_source!(Draw);

fn context_menu(
    canvas: &mut Canvas,
    app: &App,
    layout: &layout::ContextMenu,
    hovered: Option<Target>,
) {
    let Some(open) = app.context_menu else {
        return;
    };
    let row_of = |target: Option<Target>| {
        let Some(Target::ContextMenu(action)) = target else {
            return None;
        };
        layout
            .rows
            .iter()
            .position(|row| row.item().is_some_and(|item| item.action == action))
    };
    // The pointer's row is lit while the pointer is on the menu; the keys'
    // row only while it is not, so the two never light two rows at once.
    let lit = row_of(hovered).or(if hovered.is_none() {
        open.selected
    } else {
        None
    });
    crate::menu::paint(
        canvas,
        &app.text,
        &layout.placed,
        &layout.rows,
        lit,
        row_of(app.press.armed().copied()),
        &crate::menu::MenuStyle::standard(),
        1.0,
    );
}

pub const DIALOG_DRAW: WidgetSource = widget_source!(Draw);

fn dialog(canvas: &mut Canvas, app: &App, layout: &layout::Dialog, hovered: Option<Target>) {
    let Some(view) = layout::DialogView::of(app, true) else {
        return;
    };
    let state = view.dialog;
    let pressed = app.press.armed().copied();
    crate::dialog::paint(
        canvas,
        &app.text,
        &layout.frame,
        &view.spec(app),
        &crate::dialog::DialogStyle::standard(),
        |index| {
            let target = Some(Target::DialogButton(index));
            ButtonState::from_pointer(
                app.dialog_control_enabled(Target::DialogButton(index)),
                hovered == target,
                pressed == target,
            )
        },
    );
    if let Some(state_field) = state.passphrase_field() {
        dialog_field(
            canvas,
            &app.text,
            layout.field,
            state_field,
            !state.busy() && !state.auto_lock_focused && state.key_stop().is_none(),
        );
    }
    let labels = match state.kind {
        crate::app::DialogKind::RenameMany { .. } => {
            Some(("rename_many.find", "rename_many.replace"))
        }
        _ => None,
    };
    if let Some((first, _)) = labels {
        dialog_field_label(canvas, &app.text, layout.field_label, ui::text(first));
    }
    if let Some(field) = state.auto_lock_field() {
        dialog_field_label(
            canvas,
            &app.text,
            layout.auto_lock_label,
            ui::text(labels.map_or("auto-lock.label", |(_, second)| second)),
        );
        dialog_field(
            canvas,
            &app.text,
            layout.auto_lock,
            field,
            !state.busy() && state.auto_lock_focused,
        );
    }
    if app.look_loading() {
        canvas.spinner(
            look_spinner(layout.frame.content),
            2,
            app.spinner_phase(),
            theme::role_locked(),
        );
    }
    if let Some(picture) = app.look_picture() {
        let content = layout.frame.content;
        canvas.picture(layout::look_picture(content, picture), picture);
    }
    if let Some(chooser) = &state.chooser {
        program_chooser(canvas, app, layout, chooser, state.key_stop(), hovered);
    }
    if let Some(label) = state.apply_all_label() {
        controls::styled_check_box(
            canvas,
            &app.text,
            layout.checkbox_union(),
            label,
            state.apply_all,
            ButtonState::from_pointer(
                app.dialog_control_enabled(Target::DialogCheckbox),
                hovered == Some(Target::DialogCheckbox),
                pressed == Some(Target::DialogCheckbox),
            ),
            &controls::CheckBoxStyle::standard()
                .focused(state.key_stop() == Some(DialogStop::Checkbox)),
        );
    }
    if !layout.formats.is_empty() {
        crate::choice::segmented_in(
            canvas,
            &app.text,
            layout.formats_area,
            &layout.formats,
            &crate::archive::CREATION_PRESETS,
            app.archive_format(),
            |index| {
                let target = Some(Target::ArchiveFormat(index));
                ButtonState::from_pointer(
                    app.dialog_control_enabled(Target::ArchiveFormat(index)),
                    hovered == target,
                    pressed == target,
                )
            },
            &crate::choice::SegmentedStyle::standard()
                .focused(state.key_stop() == Some(DialogStop::ArchiveFormat)),
        );
    }
    if let (Some(grid), Some(words)) = (&layout.permissions, &view.permissions) {
        permission_grid(canvas, app, grid, words, hovered, pressed);
    }
}

fn dialog_field(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    field: &crate::field::Field,
    focused: bool,
) {
    controls::field_frame(
        canvas,
        area,
        &controls::FieldStyle::standard(),
        focused,
        false,
        1.0,
    );
    controls::field(
        canvas,
        text,
        area.inset_xy(crate::app::DIALOG_FIELD_TEXT_INSET, 0),
        field,
        focused,
    );
}

fn dialog_field_label(canvas: &mut Canvas, text: &Text, area: Rect, label: &str) {
    text.draw_in(
        canvas,
        area,
        Align::Left,
        label,
        theme::text_size(),
        theme::role_text(),
    );
}

pub const PERMISSIONS_DRAW: WidgetSource = widget_source!(Draw);

fn permission_grid(
    canvas: &mut Canvas,
    app: &App,
    grid: &layout::PermissionGrid,
    words: &crate::app::PermissionPresentation,
    hovered: Option<Target>,
    pressed: Option<Target>,
) {
    let size = theme::text_size();
    let line = crate::dialog::DialogStyle::standard().line_height;
    for (area, fact) in grid.facts.iter().zip(&words.facts) {
        let _value = crate::shown_text::value();
        let lines = crate::text::wrap(&app.text, fact, area.width.max(1), size);
        for (index, said) in lines.iter().enumerate() {
            let row = Rect::new(area.x, area.y + index as i32 * line, area.width, line);
            if row.bottom() > area.bottom() {
                break;
            }
            app.text
                .draw_in(canvas, row, Align::Left, said, size, theme::role_text());
        }
    }
    for (area, key) in grid.columns.iter().zip(crate::app::PERMISSION_COLUMNS) {
        app.text.draw_in(
            canvas,
            *area,
            Align::Centre,
            ui::text(key),
            size,
            theme::role_text_muted(),
        );
    }
    for (area, key) in grid.classes.iter().zip(crate::app::PERMISSION_CLASSES) {
        app.text.draw_in(
            canvas,
            *area,
            Align::Left,
            ui::text(key),
            size,
            theme::role_text(),
        );
    }
    let focus = app
        .permission_focus()
        .filter(|_| app.file_permissions_editable());
    for (area, bit) in &grid.cells {
        let target = Some(Target::PermissionBit(*bit));
        let state = ButtonState::from_pointer(
            app.dialog_control_enabled(Target::PermissionBit(*bit)),
            hovered == target,
            pressed == target,
        );
        let side = controls::check_box_side(area.height);
        controls::check_box_square(
            canvas,
            Rect::new(
                area.centre_x() - side / 2,
                area.centre_y() - side / 2,
                side,
                side,
            ),
            app.permission_bit_on(*bit),
            state,
            &controls::CheckBoxStyle::standard().focused(focus == Some(*bit)),
        );
    }
    let _value = crate::shown_text::value();
    app.text.draw_in(
        canvas,
        grid.draft,
        Align::Left,
        &words.draft,
        size,
        theme::role_text(),
    );
}

pub const CHOOSER_DRAW: WidgetSource = widget_source!(Draw);

pub const ALWAYS_OPEN_WITH_LABEL: &str = "Always open with this application";

fn program_chooser(
    canvas: &mut Canvas,
    app: &App,
    layout: &layout::Dialog,
    chooser: &crate::app::ProgramChooser,
    stop: Option<DialogStop>,
    hovered: Option<Target>,
) {
    controls::field_frame(
        canvas,
        layout.list,
        &controls::FieldStyle::standard(),
        false,
        false,
        1.0,
    );
    if chooser.loading || chooser.shown.is_empty() {
        let said = if chooser.loading {
            ui::text("Asking which programs open this file…")
        } else if chooser.failed {
            ui::text("Could not find out which programs open this file. Press Retry to ask again.")
        } else if chooser.programs.is_empty() {
            ui::text("No program on this machine is offered for this file.")
        } else {
            ui::text("No program matches what you typed.")
        };
        app.text.draw_in(
            canvas,
            layout.list.inset_xy(theme::role_padding(), 0),
            Align::Centre,
            said,
            theme::text_size(),
            theme::role_text_muted(),
        );
    }
    canvas.clipped(layout.list.inset(1), |canvas| {
        for (rect, row) in &layout.rows {
            let _control = canvas.control_area(*rect);
            let Some(program) = chooser
                .shown
                .get(*row)
                .and_then(|index| chooser.programs.get(*index))
            else {
                continue;
            };
            let chosen = *row == chooser.selected;
            if chosen {
                canvas.fill(*rect, theme::row_selected());
            } else if hovered == Some(Target::DialogRow(*row)) {
                canvas.fill(*rect, theme::role_row_hovered());
            }
            let inner = rect.inset_xy(theme::role_padding(), 0);
            let tag = if program.default {
                Some((ui::text("Default"), theme::role_text_success()))
            } else if !program.takes_file {
                Some((ui::text("Opens without the file"), theme::role_text_muted()))
            } else {
                None
            };
            let mut room = inner;
            if let Some((tag, colour)) = tag {
                let tag_width = app.text.measure(tag, theme::small_text_size());
                let (left, tag_area) = inner.split_right(tag_width);
                app.text.draw_in(
                    canvas,
                    tag_area,
                    Align::Right,
                    tag,
                    theme::small_text_size(),
                    colour,
                );
                room = Rect::new(
                    left.x,
                    left.y,
                    (left.width - theme::role_gap()).max(0),
                    left.height,
                );
            }
            let name_width = app
                .text
                .measure(&program.name, theme::text_size())
                .min(room.width);
            let (name_area, rest) = room.split_left(name_width);
            app.text.draw_in(
                canvas,
                name_area,
                Align::Left,
                &program.name,
                theme::text_size(),
                if chosen {
                    theme::role_text_strong()
                } else {
                    theme::role_text()
                },
            );
            if !program.detail.is_empty() && rest.width > theme::role_gap() * 3 {
                let detail_area = rest.inset_xy(theme::role_gap(), 0);
                app.text.draw_in(
                    canvas,
                    detail_area,
                    Align::Left,
                    &program.detail,
                    theme::small_text_size(),
                    theme::role_text_muted(),
                );
            }
        }
    });
    let remembers = chooser.can_remember();
    let checked = chooser.always && remembers;
    controls::styled_check_box(
        canvas,
        &app.text,
        layout.checkbox_union(),
        ui::text(ALWAYS_OPEN_WITH_LABEL),
        checked,
        ButtonState::from_pointer(
            remembers,
            hovered == Some(Target::DialogCheckbox),
            app.press.armed() == Some(&Target::DialogCheckbox),
        ),
        &controls::CheckBoxStyle::standard().focused(stop == Some(DialogStop::Checkbox)),
    );
}

// --------------------------------------------------------------- the pieces

/// One button with a label in the middle of it: the shared
/// [`controls::button`] in the standard style `look` names, as the browser
/// states a button's state — whether it can be pressed, and what the pointer
/// is doing.
#[allow(clippy::too_many_arguments)]
pub fn button(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    label: &str,
    look: Look,
    enabled: bool,
    hovered: bool,
    pressed: bool,
) {
    controls::button(
        canvas,
        text,
        area,
        label,
        &ButtonStyle::standard(look),
        ButtonState::from_pointer(enabled, hovered, pressed),
    );
}

/// A smaller button, for a sidebar row. A chip is never drawn as destroying
/// anything: it is plain or primary.
#[allow(clippy::too_many_arguments)]
fn sidebar_chip(
    canvas: &mut Canvas,
    app: &App,
    area: Rect,
    label: &str,
    look: Look,
    target: Target,
    enabled: bool,
    hovered: Option<Target>,
) {
    let look = match look {
        Look::Primary => Look::Primary,
        Look::Danger | Look::Plain => Look::Plain,
    };
    controls::button(
        canvas,
        &app.text,
        area,
        label,
        &ButtonStyle {
            label_size: theme::small_text_size(),
            ..ButtonStyle::standard(look)
        },
        ButtonState::from_pointer(
            enabled,
            hovered == Some(target),
            app.press.armed().copied() == Some(target),
        ),
    );
}

fn sidebar_row_card(canvas: &mut Canvas, area: Rect, selected: bool, hovered: bool) {
    card(
        canvas,
        area.inset_xy(4, 1),
        looks::widget()
            .selected(looks::colour(theme::row_selected()))
            .hover(looks::colour(theme::role_row_hovered())),
        skin::State::REST.selected(selected).hovered(hovered),
    );
}

fn card(canvas: &mut Canvas, area: Rect, look: skin::Look, state: skin::State) {
    let look = look.corners(looks::rounded(theme::role_radius()));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(canvas, theme, looks::area(area), &look, state);
    });
}

#[cfg(test)]
mod tests {
    use super::{
        corner, drawn_available_name, drawn_mount_point, frame, paper, suffix_of, ICON_ASCENDING,
        ICON_DESCENDING, LINK_ARROW,
    };
    use crate::app::{App, ContextMenuAction};
    use crate::canvas::Canvas;
    use crate::drag::Drag;
    use crate::geom::Rect;
    use crate::keys::Key;
    use crate::layout;
    use crate::test_helpers::{
        carries_colour as carries, control, fixture_app, ink_count as ink, open_with_program,
        outcome, payload_at, pixel_at as pixel, pixel_patch as patch, plain, render_pixels,
        seeded_app, shift, Directory,
    };
    use crate::text::{Align, Text};
    use crate::theme;
    use crate::views::View;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[track_caller]
    fn window(name: &str) -> (Directory, App) {
        let scratch = Directory::new(name);
        fs::create_dir_all(scratch.path.join("Bilder")).expect("a scratch directory");
        for index in 0..40 {
            scratch.write(format!("file{index:02}.txt"), "x");
        }
        let mut app = fixture_app(&scratch.path);
        app.removable_read(Ok(crate::test_support::device_service_reply(&[(
            "Test Disk (sda1)",
            crate::removable_devices_protocol::VolumeState::Locked,
            None,
        )])));
        app.take_requests();
        (scratch, app)
    }

    #[test]
    fn a_name_is_drawn_as_it_really_is_and_keeps_its_real_suffix() {
        let disguised = "cute-cat-\u{202E}gnp.jar";
        let invisible = "report\u{200B}.pdf";
        let plain_name = "README";
        let (_scratch, mut app) = seeded_app(
            "disguised-names",
            &[],
            &[(disguised, b"x"), (invisible, b"x"), (plain_name, b"x")],
        );
        app.finish_fixture_listing();

        let (label, suffix) = drawn_available_name(&app, app.entry_named(disguised));
        assert_eq!(label, "cute-cat-\\u{202e}gnp.jar");
        assert_eq!(&label[suffix.expect("a suffix")..], ".jar");
        let (label, suffix) = drawn_available_name(&app, app.entry_named(invisible));
        assert_eq!(label, "report\\u{200b}.pdf");
        assert_eq!(&label[suffix.expect("a suffix")..], ".pdf");
        let (label, suffix) = drawn_available_name(&app, app.entry_named(plain_name));
        assert_eq!(
            (label.as_str(), suffix),
            ("README", None),
            "no dot, no suffix"
        );

        let width = app.text.measure(&label, theme::text_size());
        let long = "a-very-long-name-that-looks-like-a-holiday-photo.png-but-is.jar";
        let shortened = app.text.ellipsize_keeping_end(
            long,
            long.rfind('.').unwrap(),
            theme::text_size(),
            width * 3,
        );
        assert!(
            shortened.ends_with(".jar"),
            "the drawn end is the real suffix: {shortened}"
        );
    }

    /// The disk band names its mount point on its one line: heading and
    /// path side by side, with no line break between them for the band to
    /// draw as a missing glyph, and a line break inside a path written out.
    #[test]
    fn the_disk_band_names_its_mount_point_on_one_line() {
        let space = |mount: &str| crate::devices::Space {
            path: "/tmp/x".into(),
            mount: mount.to_owned(),
            total: 100,
            available: 40,
        };
        assert_eq!(drawn_mount_point(&space("/tmp")), "Mount point: /tmp");
        let broken = drawn_mount_point(&space("/media/two\nlines"));
        assert!(!broken.chars().any(char::is_control), "{broken:?}");
        assert_eq!(broken, "Mount point: /media/two\\u{a}lines");
    }

    #[track_caller]
    fn drawn(app: &App) -> Vec<u32> {
        render_pixels(app, true)
    }

    fn behind(app: &App, index: usize) -> u32 {
        if app.is_selected(index) {
            theme::row_selected()
        } else if index % 2 == 1 {
            theme::role_row_alternate()
        } else {
            theme::role_background()
        }
    }

    #[test]
    fn a_window_draws_its_four_regions_and_nothing_is_left_unpainted() {
        let (_scratch, app) = window("regions");
        let pixels = drawn(&app);
        assert!(
            pixels.iter().all(|colour| colour >> 24 == 0xff),
            "every pixel of the window is opaque"
        );
        let layout = layout::compute(&app);
        assert!(
            ink(&pixels, &app, layout.toolbar.area, theme::role_chrome()) > 0,
            "the toolbar"
        );
        assert!(
            ink(&pixels, &app, layout.sidebar.area, theme::role_chrome()) > 0,
            "the sidebar"
        );
        assert!(
            ink(&pixels, &app, layout.list.body, theme::role_background()) > 0,
            "the list"
        );
        assert!(
            ink(&pixels, &app, layout.status.line.area, theme::role_chrome()) > 0,
            "the status bar"
        );
        // The sidebar and the list part at the divider: a line of its own
        // between them, no longer the sidebar's last column.
        let divider = layout.split.divider;
        assert_eq!(divider.width, 1);
        assert_eq!(divider.x, layout.sidebar.area.right());
        assert_eq!(layout.list.area.x, divider.right());
        assert_eq!(
            ink(&pixels, &app, divider, theme::role_divider()),
            0,
            "the divider is one line of the divider colour from top to bottom"
        );
        assert_eq!(
            pixel(
                &pixels,
                &app,
                layout.sidebar.area.right() - 1,
                layout.sidebar.area.bottom() - 2
            ),
            theme::role_chrome(),
            "the sidebar is sidebar to its edge"
        );
    }

    #[test]
    fn the_divider_is_lit_while_the_pointer_is_on_it_or_it_has_the_keys() {
        let (_scratch, mut app) = window("divider-lit");
        let layout = layout::compute(&app);
        let (divider, grip) = (layout.split.divider, layout.split.grip);
        let y = divider.centre_y();
        assert_eq!(
            pixel(&drawn(&app), &app, divider.x, y),
            theme::role_divider()
        );

        assert!(app.pointer_moved(f64::from(grip.centre_x()), f64::from(y)));
        let hovered = drawn(&app);
        assert_eq!(pixel(&hovered, &app, divider.x, y), theme::progress());
        assert_eq!(
            pixel(&hovered, &app, divider.x - 1, y),
            theme::progress(),
            "the band is wider than the line, so it can be seen"
        );

        assert!(app.pointer_left());
        assert!(app.press_key(Key::F8));
        let focused = drawn(&app);
        assert_eq!(pixel(&focused, &app, divider.x, y), theme::row_focused());
        assert_eq!(
            layout::compute(&app).split.divider,
            divider,
            "taking the keys moved nothing"
        );
    }

    #[test]
    fn work_that_counts_itself_fills_a_meter_a_person_can_watch() {
        let (_scratch, mut app) = window("status-meter");
        app.busy = Some("Extracting holiday-photos.zip…".to_owned());
        app.busy_progress = Some(0);

        let layout = layout::compute(&app);
        let meter = layout.status.line.meter;
        assert!(!meter.is_empty(), "the meter is there from the start");
        assert!(layout.status.line.mark.is_empty(), "and the mark is not");
        let pixels = drawn(&app);
        assert!(
            carries(&pixels, &app, meter, theme::role_progress_track()),
            "an empty meter still shows how far there is to go"
        );
        assert!(!carries(&pixels, &app, meter, theme::progress()));

        app.busy_progress = Some(50);
        let half = layout::compute(&app).status.line.done;
        let pixels = drawn(&app);
        assert!(carries(&pixels, &app, half, theme::progress()));
        assert!(
            carries(&pixels, &app, meter, theme::role_progress_track()),
            "and half of it is still to go"
        );

        app.busy_progress = Some(100);
        let whole = layout::compute(&app).status.line.done;
        assert!(whole.width > half.width, "the meter fills as work is done");
        assert_eq!(whole.width, meter.width, "and ends full");
        let pixels = drawn(&app);
        assert!(!carries(&pixels, &app, meter, theme::role_progress_track()));
    }

    #[test]
    fn the_status_bar_says_the_percentage_beside_the_meter() {
        let (_scratch, mut app) = window("status-percentage");
        app.busy = Some("Extracting archive.zip…".to_owned());
        app.busy_progress = Some(43);
        assert_eq!(
            super::status_message(&app).text,
            "Extracting archive.zip… 43%"
        );
        app.busy_progress = None;
        assert_eq!(super::status_message(&app).text, "Extracting archive.zip…");
    }

    #[test]
    fn the_stop_button_answers_the_pointer_like_every_other_button() {
        let (scratch, mut app) = window("status-stop");
        app.busy = Some("Copying".to_owned());
        app.transfer_active = true;
        app.ask(crate::app::Request::Copy {
            from: scratch.path.join("notes.txt"),
            into: scratch.path.clone(),
        });
        assert!(app.cancel_transfer_enabled());
        let stop = layout::compute(&app).status.cancel;
        let patch = |app: &App| crate::test_helpers::pixel_patch(&drawn(app), app, stop);
        let resting = patch(&app);
        assert!(app.hover_rect(stop));
        let hovered = patch(&app);
        assert!(resting != hovered, "the pointer lights it");
        app.press();
        assert!(hovered != patch(&app), "and a press pushes it in");
    }

    #[test]
    fn a_network_rows_dot_says_connected_for_every_kind_of_share() {
        use crate::network_locations_protocol::State;
        let (_scratch, mut app) = window("network-dot");
        app.resized(1000, 900);
        // A share signed in to through the desktop has no SSHFS mount of its own.
        for (state, colour) in [
            (State::Connected, theme::role_unlocked()),
            (State::Disconnected, theme::role_locked()),
            (State::NeedsAuthentication, theme::role_locked()),
        ] {
            let mut share = crate::test_helpers::connection("a".repeat(32), "Share", state.clone());
            share.location.server = "smb://nas/share".into();
            app.deliver_network_settled(vec![share]);
            let mark = layout::compute(&app).sidebar.network[0].mark;
            assert_eq!(
                pixel(&drawn(&app), &app, mark.centre_x(), mark.centre_y()),
                colour,
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_wait_that_cannot_be_counted_turns_a_mark_where_the_meter_would_be() {
        let (_scratch, mut app) = window("status-mark");
        app.busy = Some("Unlocking Test Disk (sda1)…".to_owned());
        app.busy_progress = None;

        let layout = layout::compute(&app);
        assert!(layout.status.line.meter.is_empty());
        assert!(!layout.status.line.mark.is_empty());
        let pixels = drawn(&app);
        assert!(
            ink(&pixels, &app, layout.status.line.mark, theme::role_chrome()) > 0,
            "the mark is drawn"
        );
    }

    /// A meter nobody can read a quarter from a half on is not worth the room
    /// it would take out of the sentence beside it.
    #[test]
    fn a_window_too_narrow_for_both_keeps_the_sentence_and_drops_the_meter() {
        let (_scratch, mut app) = window("status-narrow");
        app.busy = Some("Extracting holiday-photos.zip…".to_owned());
        app.busy_progress = Some(50);
        assert!(!layout::compute(&app).status.line.meter.is_empty());

        app.resized(300, 320);
        let layout = layout::compute(&app);
        assert!(layout.status.line.meter.is_empty());
        assert!(layout.status.line.mark.is_empty());
        assert!(layout.status.line.message.width >= theme::status_least_message());
        assert!(
            ink(
                &drawn(&app),
                &app,
                layout.status.line.area,
                theme::role_chrome()
            ) > 0
        );
    }

    #[test]
    fn where_a_drop_would_land_is_drawn_where_it_would_land() {
        let (_scratch, mut app) = window("drop-highlight");
        let folder = app.row_of_name("Bilder").1;
        let file = app.row_of_name("file00.txt").1;
        let plain = drawn(&app);
        assert!(!carries(&plain, &app, folder, theme::drop_target()));

        app.drag_moved(f64::from(folder.x + 40), f64::from(folder.centre_y()));
        let pixels = drawn(&app);
        assert!(carries(&pixels, &app, folder, theme::drop_target()));
        assert!(
            carries(&pixels, &app, folder, theme::drop_edge()),
            "with a line round it, so it is not mistaken for the selection"
        );
        assert!(!carries(&pixels, &app, file, theme::drop_target()));

        app.drag_moved(f64::from(file.x + 40), f64::from(file.centre_y()));
        let list = layout::compute(&app).list.area;
        let pixels = drawn(&app);
        assert!(!carries(&pixels, &app, folder, theme::drop_target()));
        assert!(carries(&pixels, &app, list, theme::drop_edge()));

        let place = layout::compute(&app).sidebar.places[0];
        app.drag_moved(f64::from(place.x + 6), f64::from(place.centre_y()));
        let pixels = drawn(&app);
        assert!(carries(&pixels, &app, place, theme::drop_target()));
        assert!(carries(&pixels, &app, place, theme::drop_edge()));

        app.drag_left();
        let pixels = drawn(&app);
        assert!(!carries(
            &pixels,
            &app,
            layout::compute(&app).window,
            theme::drop_edge()
        ));
    }

    #[track_caller]
    fn open_with_dialog(app: &mut App) {
        use crate::open_with::{ProgramKind, Programs};
        let first_file = app
            .rows()
            .find(|entry| !entry.is_directory())
            .expect("a file is drawn")
            .name
            .clone();
        app.open_with_dialog_with(
            &first_file,
            Programs {
                mime_type: "text/plain".to_owned(),
                programs: vec![
                    open_with_program(ProgramKind::Entry, "editor.desktop", "Editor", true, true),
                    open_with_program(ProgramKind::Entry, "clock.desktop", "Clock", false, false),
                ],
                omitted: 0,
            },
        );
    }

    #[test]
    fn the_open_with_dialog_draws_its_list_and_its_box() {
        let (_scratch, mut app) = window("open-with-dialog");
        open_with_dialog(&mut app);
        let layout = layout::compute(&app);
        let dialog = layout.dialog.as_ref().expect("a dialog");
        assert_eq!(dialog.rows.len(), 2);
        let pixels = drawn(&app);
        assert!(carries(
            &pixels,
            &app,
            dialog.frame.panel,
            theme::role_dialog()
        ));
        assert!(carries(
            &pixels,
            &app,
            dialog.list,
            theme::role_field_edge()
        ));
        assert!(
            carries(&pixels, &app, dialog.rows[0].0, theme::row_selected()),
            "the chosen row is lit"
        );
        assert!(
            ink(&pixels, &app, dialog.rows[1].0, theme::role_field()) > 0,
            "the other row was laid out but not drawn"
        );
        assert!(carries(
            &pixels,
            &app,
            dialog.checkbox,
            theme::role_field_edge()
        ));
        assert!(!carries(
            &pixels,
            &app,
            dialog.checkbox,
            theme::button_primary()
        ));
        assert!(ink(&pixels, &app, dialog.checkbox_label, theme::role_dialog()) > 0);

        app.activate(layout::Target::DialogCheckbox, false);
        let pixels = drawn(&app);
        assert!(
            carries(&pixels, &app, dialog.checkbox, theme::button_primary()),
            "a box that is on wears the primary face"
        );

        let (_scratch, mut waiting) = window("open-with-dialog-waiting");
        let first_file = waiting
            .rows()
            .find(|entry| !entry.is_directory())
            .unwrap()
            .name
            .clone();
        waiting.open_entry_menu(&first_file);
        waiting.press_menu_row(ContextMenuAction::OpenWith);
        let layout = layout::compute(&waiting);
        let dialog = layout.dialog.as_ref().expect("a dialog");
        assert!(dialog.rows.is_empty());
        let pixels = drawn(&waiting);
        assert!(ink(&pixels, &waiting, dialog.list, theme::role_field()) > 0);
    }

    #[test]
    fn the_context_menu_draws_every_choice_over_the_list() {
        let (_scratch, mut app) = window("directory-menu");
        // This fixture deliberately fills the ordinary window with rows. Give
        // it some genuine directory background for the secondary press.
        app.resized(app.width, 2_000);
        let list = layout::compute(&app).list;
        app.pointer_moved(
            f64::from(list.body.right() - 12),
            f64::from(list.body.bottom() - 12),
        );
        assert!(app.secondary_press());
        let layout = layout::compute(&app);
        let menu = layout.context_menu.as_ref().expect("a menu");
        let pixels = drawn(&app);
        assert!(carries(
            &pixels,
            &app,
            menu.placed.panel,
            theme::role_dialog_edge()
        ));
        assert!(carries(
            &pixels,
            &app,
            menu.placed.panel,
            theme::role_dialog()
        ));
        assert!(!menu.rules().is_empty(), "the menu has groups to part");
        for rule in menu.rules() {
            assert!(carries(&pixels, &app, rule, theme::role_divider()));
        }
        for (row, _, label) in &menu.choices() {
            assert!(
                ink(&pixels, &app, *row, theme::role_dialog()) > 0,
                "{label} was laid out but not drawn"
            );
        }
    }

    /// How many different colours one box holds. A control that was drawn has
    /// at least an edge, a face, and a label; a box that was laid out and
    /// never painted is one flat colour, whatever is behind it.
    fn colours(pixels: &[u32], app: &App, area: Rect) -> usize {
        let mut seen = Vec::new();
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let colour = pixel(pixels, app, x, y);
                if !seen.contains(&colour) {
                    seen.push(colour);
                }
            }
        }
        seen.len()
    }

    fn controls(app: &App) -> Vec<(String, Rect)> {
        let layout = layout::compute(app);
        let bar = &layout.toolbar;
        let mut found = vec![
            ("back".to_owned(), bar.rect(layout::Target::Back)),
            ("forward".to_owned(), bar.rect(layout::Target::Forward)),
            ("up".to_owned(), bar.rect(layout::Target::Up)),
            ("new folder".to_owned(), bar.rect(layout::Target::NewFolder)),
            ("new file".to_owned(), bar.rect(layout::Target::NewFile)),
            ("archive".to_owned(), bar.rect(layout::Target::Archive)),
            ("refresh".to_owned(), bar.rect(layout::Target::Refresh)),
            (
                "hidden files".to_owned(),
                bar.rect(layout::Target::HiddenToggle),
            ),
            ("path".to_owned(), bar.path),
            ("filter".to_owned(), bar.filter),
        ];
        for (rect, view) in bar.views() {
            found.push((format!("{view:?} view button"), rect));
        }
        for (index, (rect, _, _)) in layout.toolbar.crumbs.iter().enumerate() {
            found.push((format!("breadcrumb {index}"), *rect));
        }
        for (index, rect) in layout.sidebar.places.iter().enumerate() {
            found.push((format!("place {index}"), *rect));
        }
        for (index, row) in layout.sidebar.volumes.iter().enumerate() {
            found.push((format!("volume {index}"), row.action));
            if !row.secondary.is_empty() {
                found.push((format!("volume {index} second button"), row.secondary));
            }
        }
        for (rect, column) in layout.list.table.headings.iter().zip(&layout.list.columns) {
            found.push((format!("{} heading", column.heading), *rect));
        }
        if let Some(dialog) = &layout.dialog {
            found.push(("dialog field".to_owned(), dialog.field));
            for (index, button) in dialog.frame.buttons.iter().enumerate() {
                found.push((format!("dialog button {index}"), *button));
            }
        }
        found
            .into_iter()
            .filter(|(_, rect)| !rect.is_empty())
            .collect()
    }

    /// Guards against invisible clickable controls: any interactive control present in layout must
    /// actually be painted.
    #[test]
    fn everything_that_can_be_pressed_was_drawn() {
        let (_scratch, mut app) = window("drawn-controls");
        app.removable_read(Ok(crate::test_support::device_service_reply(&[
            (
                "Test Disk (sda1)",
                crate::removable_devices_protocol::VolumeState::Locked,
                None,
            ),
            (
                "STICK",
                crate::removable_devices_protocol::VolumeState::Mounted,
                Some(std::path::Path::new("/mnt/stick")),
            ),
        ])));
        app.space_read(Some(crate::devices::Space {
            path: app.directory.clone(),
            mount: "/".to_owned(),
            total: 1000,
            available: 400,
        }));
        app.select(1);

        for with_dialog in [false, true] {
            if with_dialog {
                app.press_key(Key::Delete);
                assert!(app.dialog.is_some());
            }
            let pixels = drawn(&app);
            for (name, rect) in controls(&app) {
                assert!(
                    colours(&pixels, &app, rect) > 1,
                    "the {name} was laid out at {rect:?} and never drawn"
                );
            }
        }
    }

    #[test]
    fn a_scrolled_sidebar_draws_nothing_outside_the_band_it_scrolls_in() {
        let (_scratch, mut app) = window("sidebar-clip");
        app.resized(700, 260);
        let layout = layout::compute(&app);
        assert!(
            !layout.sidebar.bar.track.is_empty(),
            "this test needs a sidebar that does not fit"
        );
        let pixels = drawn(&app);
        let below = Rect::new(
            layout.sidebar.area.x,
            layout.sidebar.content.bottom(),
            layout.sidebar.bar.track.x - layout.sidebar.area.x,
            (layout.sidebar.area.bottom() - layout.sidebar.content.bottom()).max(0),
        );
        if !below.is_empty() {
            assert_eq!(
                ink(&pixels, &app, below, theme::role_chrome()),
                0,
                "a scrolled row was drawn below the band it scrolls in"
            );
        }
        assert!(
            carries(
                &pixels,
                &app,
                layout.sidebar.bar.thumb,
                theme::role_scroll_thumb()
            ),
            "the sidebar's scrollbar has no thumb to take hold of"
        );

        app.scroll_sidebar_by(1000);
        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        let last = layout.sidebar.volumes.last().expect("a volume row").area;
        assert!(last.bottom() <= layout.sidebar.content.bottom());
        assert!(
            ink(&pixels, &app, last, theme::role_chrome()) > 0,
            "scrolling to the end drew nothing where the last row now stands"
        );
    }

    #[track_caller]
    fn mixed(name: &str) -> (Directory, App) {
        let scratch = Directory::new(name);
        scratch.write("Bilder/inside.bin", vec![0_u8; 4000]);
        scratch.write("notes.txt", "first line\nsecond line\nthird\n");
        scratch.write("thing.bin", [0_u8, 1, 2, 3, 0]);
        let app = fixture_app(&scratch.path);
        (scratch, app)
    }

    #[test]
    fn a_folder_draws_how_much_it_holds_where_a_file_draws_its_size() {
        let (_scratch, mut app) = mixed("folder-size");
        let layout = layout::compute(&app);
        let (row, _) = layout.list.rows[0];
        let cell = Rect::new(
            layout.list.size.x,
            row.y,
            layout.list.size.width,
            row.height,
        );
        assert!(
            !carries(&drawn(&app), &app, cell, theme::role_text_muted()),
            "a folder claims nothing before it has been added up"
        );

        app.work_now();
        assert_eq!(app.row(0).expect("the folder").total, Some(4000));
        assert!(
            carries(&drawn(&app), &app, cell, theme::role_text_muted()),
            "and says what it holds once it has"
        );
    }

    #[test]
    fn every_row_of_the_list_carries_the_mark_that_says_what_it_is() {
        let (_scratch, app) = mixed("row-marks");
        assert_eq!(app.view, View::List, "the list is what a window opens on");
        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        for (cell, index) in &layout.list.rows {
            let entry = app.row(*index).expect("an entry");
            let mark = layout.list.mark(*cell);
            assert!(!mark.is_empty(), "{} has nowhere to be marked", entry.name);
            assert!(
                ink(&pixels, &app, mark, behind(&app, *index)) > 0,
                "{} was drawn without a mark",
                entry.name
            );
            assert!(
                mark.right() <= layout.list.label(*cell).x,
                "{}'s mark stands on its own name",
                entry.name
            );
            assert!(
                mark.y >= cell.y && mark.bottom() <= cell.bottom(),
                "{}'s mark was drawn outside its row",
                entry.name
            );
        }

        let folder = layout.list.mark(layout.list.rows[0].0);
        assert!(app.row(0).expect("the first row").is_directory());
        assert!(
            carries(&pixels, &app, folder, theme::text_directory()),
            "a folder is drawn as a folder"
        );
        assert!(
            !carries(&pixels, &app, folder, theme::role_paper()),
            "and never on a page"
        );
        let file = layout.list.mark(layout.list.rows[1].0);
        assert_eq!(app.row(1).expect("the second row").name, "notes.txt");
        assert!(
            carries(&pixels, &app, file, theme::role_page_mark())
                && carries(&pixels, &app, file, theme::role_paper()),
            "a file is drawn as a page"
        );
        assert!(
            !carries(&pixels, &app, file, theme::text_directory()),
            "and never as a folder"
        );
    }

    #[test]
    fn a_file_whose_name_says_it_holds_a_key_is_marked_with_a_lock_in_the_list_too() {
        let (scratch, mut app) = mixed("row-mark-locks");
        scratch.write("id_rsa", "not a real key\n");
        app.reload();
        app.finish_fixture_listing();

        let layout = layout::compute(&app);
        let mark_of = |name: &str| layout.list.mark(app.row_of_name(name).1);
        let key = mark_of("id_rsa");
        let plain = mark_of("notes.txt");

        // The lock is drawn from the name, so it is there in the first frame,
        // before anything on this disk has been opened at all.
        let pixels = drawn(&app);
        assert_eq!(app.preview_of(app.row(0).expect("a row")), None);
        assert!(
            carries(&pixels, &app, key, theme::role_locked()),
            "a name that says the file holds a key is enough to draw the lock"
        );

        // And it stays the lock once the window has done everything it had to
        // do, because what that came back with is that the file was not read.
        app.work_now();
        assert_eq!(
            app.preview_of(app.entry_named("id_rsa")),
            Some(&crate::preview::Preview::Withheld),
            "the list view opened a file it was supposed to leave alone"
        );
        let pixels = drawn(&app);
        assert!(carries(&pixels, &app, key, theme::role_locked()));
        assert!(
            carries(&pixels, &app, key, theme::role_paper()),
            "and the lock stands on the page every other file gets"
        );
        assert!(
            !carries(&pixels, &app, plain, theme::role_locked()),
            "the file beside it is left unlocked"
        );
    }

    #[test]
    fn a_mark_small_enough_for_a_row_leaves_the_letters_off() {
        // Tests three files differing only by extension: row marks must render identically (no
        // unreadable shrunk extension letters), whereas grid tiles must differ.
        let bytes = [0_u8, 1, 2, 3, 0];
        let (_scratch, mut app) = seeded_app(
            "row-mark-letters",
            &[],
            &[
                ("same.aaa", &bytes),
                ("same.bbb", &bytes),
                ("same.ccc", &bytes),
            ],
        );
        // Nothing is selected, so the first and third rows stand on the same
        // background and only what is drawn on them can differ.
        app.clear_selection();
        // With every preview made, so that what is left is what a row draws
        // rather than what it has not got round to drawing yet.
        app.work_now();

        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        let marks: Vec<Vec<u32>> = [0, 2]
            .into_iter()
            .map(|row| patch(&pixels, &app, layout.list.mark(layout.list.rows[row].0)))
            .collect();
        assert_eq!(app.row(0).expect("a row").name, "same.aaa");
        assert_eq!(app.row(2).expect("a row").name, "same.ccc");
        assert!(
            marks[0]
                .iter()
                .any(|colour| *colour != theme::role_background()),
            "both rows were marked in the first place"
        );
        assert_eq!(marks[0], marks[1], "a row's mark spells nothing out");

        app.set_view(View::Grid);
        assert_eq!(app.selected, None, "and the same two tiles stand alone");
        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        let tiles: Vec<Vec<u32>> = [0, 2]
            .into_iter()
            .map(|row| patch(&pixels, &app, layout.list.art(layout.list.rows[row].0)))
            .collect();
        assert_ne!(
            tiles[0], tiles[1],
            "a tile has room to say which kind of file it is"
        );
    }

    #[test]
    fn a_picture_is_drawn_as_that_picture_in_a_list_row_too() {
        let (scratch, mut app) = mixed("row-mark-pictures");
        let made = std::process::Command::new(crate::preview::CONVERTER)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=red:size=64x64:duration=1")
            .args(["-frames:v", "1"])
            .arg(scratch.path.join("red.png"))
            .status()
            .expect("the converter runs");
        assert!(made.success());
        app.reload();
        app.finish_fixture_listing();
        assert_eq!(app.view, View::List, "and the list is what it is shown in");

        let layout = layout::compute(&app);
        let mark = layout.list.mark(app.row_of_name("red.png").1);

        let pixels = drawn(&app);
        assert!(carries(&pixels, &app, mark, theme::role_page_mark()));

        app.work_now();
        assert!(
            matches!(
                app.preview_of(app.entry_named("red.png")),
                Some(crate::preview::Preview::Picture(_))
            ),
            "the list view asked for the picture"
        );
        let pixels = drawn(&app);
        let red = (mark.y..mark.bottom())
            .flat_map(|y| (mark.x..mark.right()).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let colour = pixel(&pixels, &app, *x, *y);
                (colour >> 16) & 0xff > 0xc0 && colour & 0xff < 0x40
            })
            .count();
        assert!(
            red > 100,
            "the red picture was drawn as {red} red pixels of a {}-pixel mark",
            mark.width * mark.height
        );
    }

    #[test]
    fn a_text_file_keeps_its_page_in_a_row_and_is_quoted_only_where_it_can_be_read() {
        // Two distinct text files placed on same-shaded rows must render identically in list rows
        // (page mark only) and differently in preview/grid views (quoted text).
        let (_scratch, mut app) = seeded_app(
            "row-mark-quotations",
            &[],
            &[
                ("a.txt", b"alpha alpha alpha\nalpha\nalpha\n"),
                ("b.txt", b"in between\n"),
                ("c.txt", b"W\nWWWWWWWWWWWWWWWWWW\n\nW W W W W\n"),
            ],
        );
        app.clear_selection();
        app.work_now();

        assert_eq!(
            app.preview_of(app.entry_named("a.txt")),
            None,
            "a row has no room for words, so none are read for it"
        );

        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        let mark = |row: usize| layout.list.mark(layout.list.rows[row].0);
        assert_eq!(app.row(0).expect("a row").name, "a.txt");
        assert_eq!(app.row(2).expect("a row").name, "c.txt");
        assert!(
            carries(&pixels, &app, mark(0), theme::role_page_mark()),
            "a text file in a row is drawn as a page"
        );
        assert_eq!(
            patch(&pixels, &app, mark(0)),
            patch(&pixels, &app, mark(2)),
            "a row quoted what it has no room to be read from"
        );

        app.set_view(View::Preview);
        app.work_now();
        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        let art = |row: usize| layout.list.art(layout.list.rows[row].0);
        assert_ne!(
            patch(&pixels, &app, art(0)),
            patch(&pixels, &app, art(2)),
            "a preview row has the room to read them in and does not use it"
        );
    }

    #[test]
    fn only_a_mark_too_small_for_the_window_s_corner_is_drawn_with_a_smaller_one() {
        let mut bytes = vec![0_u8; 128 * 128 * 4];
        let mut canvas = Canvas::new(&mut bytes, 128, 128, 1);
        let radius_at =
            |canvas: &mut Canvas, side| corner(paper(canvas, Rect::new(0, 0, side, side)).width);
        // The two boxes that already had room for the corner these marks are
        // drawn with keep exactly what they had: giving the list a mark of its
        // own must not quietly redraw the tile beside it.
        assert_eq!(radius_at(&mut canvas, theme::role_preview_row_art()), 3);
        assert_eq!(radius_at(&mut canvas, theme::role_tile_art_height()), 3);
        assert!(
            radius_at(&mut canvas, theme::row_mark()) < 3,
            "a page the size of a list row cannot afford that corner"
        );
        assert!(
            radius_at(&mut canvas, theme::row_mark()) >= 1,
            "and is still drawn as a page rather than as a rectangle"
        );
    }

    #[test]
    fn a_preview_row_draws_what_is_in_the_file_beside_its_name() {
        let (_scratch, mut app) = mixed("preview-rows");
        app.set_view(View::Preview);
        app.work_now();
        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        for (cell, index) in &layout.list.rows {
            let entry = app.row(*index).expect("an entry");
            let art = layout.list.art(*cell);
            assert!(!art.is_empty(), "{} has nowhere to be shown", entry.name);
            let background = if app.is_selected(*index) {
                theme::row_selected()
            } else if index % 2 == 1 {
                theme::role_row_alternate()
            } else {
                theme::role_background()
            };
            assert!(
                ink(&pixels, &app, art, background) > 0,
                "nothing was drawn for {}",
                entry.name
            );
            assert!(
                ink(&pixels, &app, layout.list.label(*cell), background) > 0,
                "{} was drawn without its name",
                entry.name
            );
            assert!(
                art.right() <= cell.right() && art.bottom() <= cell.bottom(),
                "{} was drawn outside its row",
                entry.name
            );
        }

        // The text file is quoted on a page of its own, which is a colour
        // nothing else in the list is drawn in.
        let quoted = layout.list.art(layout.list.rows[1].0);
        assert_eq!(app.row(1).expect("the file").name, "notes.txt");
        assert!(
            carries(&pixels, &app, quoted, theme::role_paper()),
            "the first lines of a text file are drawn on a page"
        );
    }

    #[test]
    fn a_grid_draws_a_tile_for_every_entry_inside_its_own_cell() {
        let (_scratch, mut app) = mixed("grid-tiles");
        app.set_view(View::Grid);
        app.work_now();
        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        assert!(layout.list.table.across > 1);
        for (cell, index) in &layout.list.rows {
            let entry = app.row(*index).expect("an entry");
            let face = layout.list.face(*cell);
            assert!(
                face.x >= cell.x && face.right() <= cell.right(),
                "{} spilled out of its cell",
                entry.name
            );
            assert!(
                colours(&pixels, &app, face) > 1,
                "the tile for {} was never drawn",
                entry.name
            );
            assert!(
                ink(&pixels, &app, layout.list.art(*cell), theme::role_tile()) > 0,
                "{} has a tile with nothing in it",
                entry.name
            );
        }
    }

    #[test]
    fn a_file_whose_name_says_it_holds_a_key_is_drawn_as_a_locked_one() {
        let (scratch, mut app) = mixed("withheld");
        scratch.write("id_rsa", "not a real key\n");
        app.reload();
        app.finish_fixture_listing();
        app.set_view(View::Grid);
        app.work_now();

        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        let (index, cell) = app.row_of_name("id_rsa");
        assert_eq!(
            app.preview_of(app.row(index).expect("the key")),
            Some(&crate::preview::Preview::Withheld),
            "and it was never read"
        );
        let art = layout.list.art(cell);
        let marked = (art.y..art.bottom())
            .flat_map(|y| (art.x..art.right()).map(move |x| (x, y)))
            .filter(|(x, y)| pixel(&pixels, &app, *x, *y) == theme::role_locked())
            .count();
        assert!(
            marked > 20,
            "a withheld file is drawn with the mark for something shut, not \
             with its own first lines: {marked} pixels of it"
        );
    }

    #[test]
    fn the_tile_under_the_pointer_is_drawn_as_the_one_under_the_pointer() {
        let (_scratch, mut app) = mixed("tile-hover");
        app.set_view(View::Grid);
        app.work_now();
        let layout = layout::compute(&app);
        let (cell, index) = layout.list.rows[1];
        assert_ne!(app.selected, Some(index), "and not because it is chosen");
        let face = layout.list.face(cell);
        let corner = (face.x + 2, face.bottom() - 2);
        let resting = pixel(&drawn(&app), &app, corner.0, corner.1);

        app.pointer_moved(f64::from(face.x + 4), f64::from(face.centre_y()));
        assert_eq!(app.hovered(), Some(layout::Target::Row(index)));
        let hovered = pixel(&drawn(&app), &app, corner.0, corner.1);
        assert_ne!(
            hovered, resting,
            "a tile already stands out of the window, so being pointed at has \
             to stand out further"
        );
    }

    #[test]
    fn a_file_this_window_can_show_nothing_of_is_drawn_as_what_it_is() {
        let (_scratch, mut app) = mixed("page-marks");
        app.set_view(View::Grid);
        app.work_now();
        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        let (cell, index) = layout.list.rows[2];
        assert_eq!(app.row(index).expect("the file").name, "thing.bin");
        let art = layout.list.art(cell);
        assert!(
            carries(&pixels, &app, art, theme::role_page_mark()),
            "a file with nothing to show is drawn as a page"
        );
        assert_eq!(suffix_of("thing.bin"), Some("BIN".to_owned()));
        assert_eq!(suffix_of("archive.tar.gz"), Some("GZ".to_owned()));
        assert_eq!(suffix_of("notes"), None);
        assert_eq!(suffix_of(".hidden"), None, "a dot file is not a suffix");
        assert_eq!(suffix_of("notes.2026-08-16"), None);
    }

    #[test]
    fn a_picture_file_is_drawn_as_the_picture_it_holds() {
        let (scratch, mut app) = mixed("pictures");
        let made = std::process::Command::new(crate::preview::CONVERTER)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=red:size=64x64:duration=1")
            .args(["-frames:v", "1"])
            .arg(scratch.path.join("red.png"))
            .status()
            .expect("the converter runs");
        assert!(made.success());
        app.reload();
        app.finish_fixture_listing();
        app.set_view(View::Grid);
        app.work_now();

        let layout = layout::compute(&app);
        let pixels = drawn(&app);
        let (index, cell) = app.row_of_name("red.png");
        assert_eq!(app.row(index).expect("the file").name, "red.png");
        let art = layout.list.art(cell);
        let red = (art.y..art.bottom())
            .flat_map(|y| (art.x..art.right()).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let colour = pixel(&pixels, &app, *x, *y);
                (colour >> 16) & 0xff > 0xc0 && colour & 0xff < 0x40
            })
            .count();
        assert!(red > 100, "the red picture was drawn as {red} red pixels");
    }

    fn drag_mark(app: &App, drag: &Drag) -> (Rect, Vec<u32>) {
        let (width, height) = super::drag_icon_size(app, drag);
        let count = usize::try_from(width * height).expect("a mark size");
        let mut bytes = vec![0_u8; count * 4];
        {
            let mut canvas = Canvas::new(&mut bytes, width, height, 1);
            super::drag_icon(&mut canvas, app, drag);
        }
        let pixels = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        (Rect::new(0, 0, width, height), pixels)
    }

    fn at(pixels: &[u32], area: Rect, x: i32, y: i32) -> u32 {
        let width = usize::try_from(area.width).expect("a mark width");
        pixels[usize::try_from(y).expect("a row") * width + usize::try_from(x).expect("a column")]
    }

    #[test]
    fn the_carried_mark_says_what_is_being_carried_and_nothing_around_it() {
        let (_scratch, app) = window("drag-mark");
        let folder = app.row(0).expect("a row").clone();
        assert!(folder.is_directory(), "the first row is the folder");
        let drag = Drag::of(folder);
        let (area, pixels) = drag_mark(&app, &drag);

        assert_eq!(
            at(&pixels, area, 0, 0),
            0,
            "the corner outside the mark's own shape is nothing at all, so \
             what follows the pointer is a shape rather than a rectangle"
        );
        assert_eq!(
            at(&pixels, area, area.width / 2, area.height / 2) >> 24,
            0xff,
            "and the middle of it is solid"
        );
        let art = Rect::new(
            theme::role_padding(),
            theme::role_padding(),
            theme::role_drag_art(),
            theme::role_drag_art(),
        );
        assert!(
            (art.y..art.bottom())
                .flat_map(|y| (art.x..art.right()).map(move |x| (x, y)))
                .any(|(x, y)| at(&pixels, area, x, y) == theme::text_directory()),
            "the folder was drawn as a folder"
        );
        // The box the name is written in, which stops short of the outline
        // around the whole mark, so only ink can answer this.
        let label = Rect::new(
            art.right() + theme::role_gap(),
            art.y,
            area.width - art.right() - theme::role_gap() - theme::role_padding(),
            art.height,
        );
        let written = (label.y..label.bottom())
            .flat_map(|y| (label.x..label.right()).map(move |x| (x, y)))
            .filter(|(x, y)| at(&pixels, area, *x, *y) != theme::role_chrome())
            .count();
        assert!(
            written > 20,
            "its name was written beside it in {written} pixels"
        );
    }

    #[test]
    fn a_long_name_makes_the_carried_mark_wider_but_only_so_far() {
        let (scratch, mut app) = window("drag-mark-width");
        scratch.write("a-longer-name.txt", "x");
        scratch.write(format!("{}.txt", "n".repeat(160)), "x");
        app.reload();
        app.finish_fixture_listing();
        let entry = |name: &str| {
            app.rows()
                .find(|entry| entry.name.starts_with(name))
                .expect("the file")
                .clone()
        };
        let short = super::drag_icon_size(&app, &Drag::of(entry("file00"))).0;
        let longer = super::drag_icon_size(&app, &Drag::of(entry("a-longer-name"))).0;
        let absurd = super::drag_icon_size(&app, &Drag::of(entry("nnn"))).0;
        assert!(short < longer, "{short} is not narrower than {longer}");
        assert!(
            longer < absurd,
            "a name that still fits is still drawn whole"
        );
        assert_eq!(
            absurd,
            theme::role_padding() * 2
                + theme::role_drag_art()
                + theme::role_gap()
                + theme::role_drag_label_width(),
            "and a name nobody could read at a glance stops at the width it is given"
        );
    }

    #[test]
    fn the_selected_row_is_drawn_as_the_selected_one() {
        let (_scratch, mut app) = window("selection");
        app.select(3);
        let pixels = drawn(&app);
        let layout = layout::compute(&app);
        let (row, _) = layout.list.rows[3];
        assert_eq!(
            pixel(&pixels, &app, row.right() - 2, row.centre_y()),
            theme::row_selected()
        );
        let (other, _) = layout.list.rows[4];
        assert_ne!(
            pixel(&pixels, &app, other.right() - 2, other.centre_y()),
            theme::row_selected()
        );
    }

    #[test]
    fn every_row_in_a_multiple_selection_is_drawn_as_selected() {
        let (_scratch, mut app) = window("multiple-selection");
        app.select(3);
        app.press_key_mod(Key::Down, shift());
        let pixels = drawn(&app);
        let layout = layout::compute(&app);
        for row_number in [3, 4] {
            let (row, _) = layout.list.rows[row_number];
            assert_eq!(
                pixel(&pixels, &app, row.right() - 2, row.centre_y()),
                theme::row_selected(),
                "row {row_number} has the selected background"
            );
        }
        let (other, _) = layout.list.rows[5];
        assert_ne!(
            pixel(&pixels, &app, other.right() - 2, other.centre_y()),
            theme::row_selected()
        );
    }

    #[test]
    fn ctrl_navigation_draws_the_keyboard_cursor_without_moving_the_selection() {
        let (_scratch, mut app) = window("selection-cursor");
        app.press_key_mod(Key::Down, control());

        let pixels = drawn(&app);
        let layout = layout::compute(&app);
        let (selected, _) = layout.list.rows[0];
        let (cursor, _) = layout.list.rows[1];
        assert_eq!(
            pixel(&pixels, &app, selected.right() - 2, selected.centre_y()),
            theme::row_selected(),
            "the original selection stays selected"
        );
        assert_eq!(
            pixel(&pixels, &app, cursor.right() - 1, cursor.centre_y()),
            theme::row_focused(),
            "the independently moved keyboard cursor has a visible edge"
        );
    }

    /// Partially visible bottom rows must be clipped and drawn by the shared table rather than
    /// omitted into a blank strip at the foot of the list.
    #[test]
    fn the_row_the_bottom_of_the_list_cuts_through_is_drawn_as_far_as_it_shows() {
        let (_scratch, mut app) = window("cut-row");
        let row_height = theme::row_height();
        let height = (400..400 + row_height)
            .find(|height| {
                app.resized(800, *height);
                layout::compute(&app).list.body.height % row_height >= row_height * 2 / 3
            })
            .expect("a height that cuts a row");
        app.resized(800, height);
        let layout = layout::compute(&app);
        let table = &layout.list.table;
        let cut = table.first + table.visible;
        let (row, index) = layout.list.rows.last().copied().expect("drawn rows");
        assert_eq!(index, cut, "the last row drawn is the one cut through");
        assert!(row.y < table.body.bottom() && row.bottom() > table.body.bottom());
        let shown = row.intersect(table.body);
        let face = layout::style(View::List)
            .face(index, crate::table::RowLook::default())
            .unwrap_or(theme::role_background());
        let pixels = drawn(&app);
        assert!(
            ink(&pixels, &app, shown, face) > 0,
            "the part of the cut row that shows has its name on it"
        );
        let (x, y) = shown.middle();
        assert_eq!(layout.target_at(x, y), Some(layout::Target::Row(cut)));
    }

    #[test]
    fn the_list_scrollbar_lights_under_the_pointer_and_while_it_is_held() {
        let (_scratch, mut app) = window("scrollbar-lit");
        let thumb = layout::compute(&app).list.table.bar.thumb;
        let colour = |app: &App| {
            let thumb = layout::compute(app).list.table.bar.thumb;
            pixel(&drawn(app), app, thumb.centre_x(), thumb.centre_y())
        };
        let look = crate::scrollbar::Look::standard();
        assert_eq!(colour(&app), look.thumb, "at rest");
        app.pointer_moved(f64::from(thumb.centre_x()), f64::from(thumb.centre_y()));
        assert_eq!(colour(&app), look.lit().thumb, "under the pointer");
        app.press();
        app.pointer_moved(0.0, f64::from(thumb.centre_y() + 40));
        assert!(app.scroll.held());
        assert_eq!(
            colour(&app),
            look.lit().thumb,
            "held, wherever the pointer went"
        );
        app.release(0);
        assert!(!app.scroll.held());
        assert_eq!(colour(&app), look.thumb, "let go");
    }

    #[test]
    fn a_list_longer_than_the_window_is_drawn_with_a_scrollbar() {
        let (_scratch, mut app) = window("scrollbar");
        let layout = layout::compute(&app);
        assert!(
            !layout.list.table.bar.track.is_empty(),
            "41 rows do not fit"
        );
        let pixels = drawn(&app);
        assert!(
            ink(
                &pixels,
                &app,
                layout.list.table.bar.thumb,
                theme::role_scroll_track()
            ) > 0
        );

        app.scroll_by(1000);
        let scrolled = layout::compute(&app);
        assert!(
            scrolled.list.table.bar.thumb.y > layout.list.table.bar.thumb.y,
            "the thumb moves down with the list"
        );
        assert!(scrolled.list.table.bar.thumb.bottom() <= scrolled.list.table.bar.track.bottom());
    }

    #[test]
    fn inline_rename_keeps_every_other_pixel_in_place() {
        for view in View::ALL {
            let (_scratch, mut app) = window("inline-rename");
            app.resized(720, 440);
            app.open_tab(app.directory.join("Bilder"), false);
            app.set_view(view);
            app.select(app.row_index_of("file28.txt"));
            app.finish_fixture_listing();
            let original = layout::compute(&app);
            let label = original
                .list
                .label(original.list.table.row(app.selected.unwrap()));
            app.pointer_moved(f64::from(label.centre_x()), f64::from(label.centre_y()));
            let before = drawn(&app);
            let check = |app: &App, status: bool, error: bool| {
                let placed = layout::compute(app);
                assert!(placed.dialog.is_none());
                assert_eq!(placed.rename, Some(label));
                assert_eq!(placed.list, original.list);
                let after = drawn(app);
                assert_ne!(patch(&before, app, label), patch(&after, app, label));
                if error {
                    assert!(carries(&after, app, label, theme::role_text_error()));
                    assert!(super::status_message(app).is_trouble());
                }
                for (i, (old, new)) in before.iter().zip(&after).enumerate() {
                    if old == new {
                        continue;
                    }
                    let x = (i % app.width as usize) as f64;
                    let y = (i / app.width as usize) as f64;
                    assert!(
                        label.holds(x, y) || (status && original.status.line.area.holds(x, y)),
                        "{view:?}: unexpected change at ({x}, {y})"
                    );
                }
            };
            app.press_key(Key::F2);
            check(&app, false, false);
            app.press_char(plain(), &"ü".repeat(100));
            check(&app, false, false);
            app.press_char(control(), "a");
            app.press_char(plain(), "file00.txt");
            app.press_key(Key::Enter);
            let identity = app.take_file_op().into_parts().0;
            check(&app, true, false);
            app.file_operation_event(
                identity,
                crate::worker::Event::Done(outcome("Name already taken", true)),
            );
            check(&app, true, true);
            app.press_char(control(), "a");
            app.press_key(Key::Backspace);
            app.press_key(Key::Enter);
            check(&app, true, true);
            app.press_key(Key::Escape);
            assert!(
                drawn(&app) == before,
                "{view:?}: Escape should restore the view"
            );
        }
    }

    #[test]
    fn a_name_field_stays_painted_enabled_during_its_pointer_guard() {
        let (_scratch, mut app) = window("dialog-field-pointer-guard");
        let now = std::time::Instant::now();
        app.set_control_clock_for_test(now);
        let index = app.row_index_of("file00.txt");
        app.select(index);
        app.activate(layout::Target::NewFile, false);
        app.dialog
            .as_mut()
            .unwrap()
            .field
            .as_mut()
            .unwrap()
            .select_all();
        app.press_char(plain(), "renamed.txt");
        app.confirm_dialog();
        let identity = app.take_file_op().into_parts().0;
        assert!(app.dialog.as_ref().unwrap().busy());
        let busy_field = layout::compute(&app).dialog.unwrap().field;
        assert_eq!(
            pixel(&drawn(&app), &app, busy_field.centre_x(), busy_field.y),
            theme::role_field_edge()
        );

        assert!(app.file_operation_event(
            identity,
            crate::worker::Event::Done(outcome("The drive refused this name.", true))
        ));
        app.finish_fixture_listing();
        assert!(!app.dialog.as_ref().unwrap().busy());
        assert!(!app.dialog_control_enabled(crate::layout::Target::DialogField));
        assert!(layout::guarded_dialog_answers(&app)
            .iter()
            .all(|answer| !answer.enabled));
        let field = layout::compute(&app).dialog.unwrap().field;
        assert_eq!(
            pixel(&drawn(&app), &app, field.centre_x(), field.y),
            theme::field_edge_focused()
        );
        let inspected = payload_at(&app, field);
        assert!(inspected
            .nodes
            .iter()
            .any(|node| node.label == "renamed.txt" && node.interactive));
        app.expire_status_controls(now + seeddesk_ui::appearance::TARGET_SETTLE);
        assert_eq!(
            pixel(&drawn(&app), &app, field.centre_x(), field.y),
            theme::field_edge_focused()
        );
        assert!(layout::guarded_dialog_answers(&app)
            .iter()
            .all(|answer| answer.enabled));
    }

    #[test]
    fn a_dialog_dims_the_window_behind_it_and_draws_its_own_panel() {
        let (_scratch, mut app) = window("dialog");
        let before = drawn(&app);
        app.press_char(control(), "n");
        let after = drawn(&app);
        let layout = layout::compute(&app);
        let dialog = layout.dialog.as_ref().expect("a dialog");

        let corner = (2, 2);
        assert_ne!(
            pixel(&before, &app, corner.0, corner.1),
            pixel(&after, &app, corner.0, corner.1),
            "the window behind the dialog is dimmed"
        );
        assert_eq!(
            pixel(
                &after,
                &app,
                dialog.frame.panel.x + dialog.frame.panel.width / 2,
                dialog.frame.panel.y + 4
            ),
            theme::role_dialog(),
            "and the dialog itself is not"
        );
        assert!(
            ink(&after, &app, dialog.frame.title, theme::role_dialog()) > 0,
            "its title"
        );
        assert!(
            ink(&after, &app, dialog.field, theme::role_dialog()) > 0,
            "its field"
        );
        for button in &dialog.frame.buttons {
            assert!(
                ink(&after, &app, *button, theme::role_dialog()) > 0,
                "its buttons"
            );
        }
    }

    #[test]
    fn a_locked_volume_is_drawn_with_the_mark_that_says_so() {
        let (_scratch, app) = window("volume");
        let pixels = drawn(&app);
        let layout = layout::compute(&app);
        let row = layout.sidebar.volumes[0];
        assert_eq!(
            pixel(&pixels, &app, row.mark.x + 3, row.mark.centre_y()),
            theme::role_locked()
        );
        assert!(
            ink(&pixels, &app, row.title, theme::role_chrome()) > 0,
            "its name"
        );
        assert!(
            ink(&pixels, &app, row.detail, theme::role_chrome()) > 0,
            "its size"
        );
        assert!(
            ink(&pixels, &app, row.action, theme::role_chrome()) > 0,
            "its button"
        );
    }

    #[test]
    fn only_the_innermost_mounted_volume_is_highlighted() {
        let (scratch, mut app) = window("nested-volume-highlights");
        let inner = scratch.path.join("Bilder");
        app.removable_read(Ok(crate::test_support::device_service_reply(&[
            (
                "Outer",
                crate::removable_devices_protocol::VolumeState::Mounted,
                Some(&scratch.path),
            ),
            (
                "Inner",
                crate::removable_devices_protocol::VolumeState::Mounted,
                Some(&inner),
            ),
        ])));
        app.go(&inner);

        let layout = layout::compute(&app);
        assert_eq!(layout.sidebar.volumes.len(), 2);
        let pixels = drawn(&app);
        let background = |row: crate::layout::VolumeRow| {
            pixel(&pixels, &app, row.area.x + 5, row.area.centre_y())
        };
        assert_eq!(
            background(layout.sidebar.volumes[0]),
            theme::role_chrome(),
            "the containing outer filesystem is not the one being browsed"
        );
        assert_eq!(
            background(layout.sidebar.volumes[1]),
            theme::row_selected(),
            "the filesystem mounted closest to the open directory is highlighted"
        );
    }

    #[test]
    fn how_full_the_disk_is_is_drawn_along_the_foot_of_the_sidebar() {
        let (_scratch, mut app) = window("space");
        let reserved = layout::compute(&app).sidebar.space.area;
        assert!(
            !reserved.is_empty(),
            "the band keeps its room before a reading"
        );
        assert_eq!(
            ink(&drawn(&app), &app, reserved, theme::role_chrome()),
            0,
            "nothing is claimed before it is measured"
        );

        app.space_read(Some(crate::devices::Space {
            path: app.directory.clone(),
            mount: "/".to_owned(),
            total: 1_000_000_000_000,
            available: 250_000_000_000,
        }));
        let layout = layout::compute(&app);
        let band = layout.sidebar.space;
        assert_eq!(band.area, reserved, "the reading does not move the rows");
        assert!(band.area.bottom() <= layout.sidebar.area.bottom());
        assert!(
            (band.used.width * 4 - band.meter.width * 3).abs() <= 4,
            "{} of {}",
            band.used.width,
            band.meter.width
        );

        let pixels = drawn(&app);
        assert!(
            ink(&pixels, &app, band.mount, theme::role_chrome()) > 0,
            "which disk"
        );
        assert!(
            ink(&pixels, &app, band.detail, theme::role_chrome()) > 0,
            "how much"
        );
        assert_eq!(
            pixel(&pixels, &app, band.used.x + 2, band.used.centre_y()),
            theme::role_unlocked(),
            "a quarter free is drawn as room to spare"
        );
        assert_ne!(
            pixel(&pixels, &app, band.meter.right() - 2, band.meter.centre_y()),
            theme::role_unlocked(),
            "and the part that is free is not"
        );

        app.space_read(None);
        assert_eq!(layout::compute(&app).sidebar.space.area, reserved);
        assert_eq!(
            ink(&drawn(&app), &app, reserved, theme::role_chrome()),
            0,
            "an unavailable reading leaves the reserved band blank"
        );
    }

    #[test]
    fn a_disk_with_almost_nothing_left_says_so_in_the_colour_for_that() {
        let (_scratch, mut app) = window("space-full");
        app.space_read(Some(crate::devices::Space {
            path: app.directory.clone(),
            mount: "/".to_owned(),
            total: 1_000_000_000,
            available: 10_000_000,
        }));
        let band = layout::compute(&app).sidebar.space;
        let pixels = drawn(&app);
        assert_eq!(
            pixel(&pixels, &app, band.used.x + 2, band.used.centre_y()),
            theme::role_text_error()
        );
    }

    #[test]
    fn a_volume_being_worked_on_shows_a_turning_mark_where_its_button_was() {
        let (_scratch, mut app) = window("spinner");

        let row = layout::compute(&app).sidebar.volumes[0];
        let resting = ink(&drawn(&app), &app, row.action, theme::role_chrome());
        assert!(
            resting > 0,
            "the button is drawn while nothing is happening"
        );

        app.volume_primary(0);
        app.press_char(plain(), "x");
        app.confirm_dialog();
        assert!(app.spinning());
        let mut unlocking = crate::test_support::device_service_reply(&[(
            "Test Disk (sda1)",
            crate::removable_devices_protocol::VolumeState::Locked,
            None,
        )]);
        unlocking.snapshot.volumes[0].activity =
            Some(crate::removable_devices_protocol::Activity::Unlocking);
        app.removable_read(Ok(unlocking));

        let turning = drawn(&app);
        assert!(
            ink(&turning, &app, row.action, theme::role_chrome()) > 0,
            "and a mark is drawn while something is"
        );
        let first = turning;
        for _ in 0..6 {
            app.advance_spinner();
        }
        let second = drawn(&app);
        let differs = (row.action.y..row.action.bottom())
            .flat_map(|y| (row.action.x..row.action.right()).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let width = usize::try_from(app.width).expect("a width");
                let at = usize::try_from(*y).expect("a row") * width
                    + usize::try_from(*x).expect("a column");
                first[at] != second[at]
            })
            .count();
        assert!(differs > 0, "the mark is not turning");
    }

    #[test]
    fn a_window_on_a_high_resolution_screen_paints_every_one_of_its_pixels() {
        let (_scratch, mut app) = window("scaled-frame");
        app.resized(700, 500);
        for scale in [1, 2, 3] {
            let width = usize::try_from(700 * scale).expect("a width");
            let height = usize::try_from(500 * scale).expect("a height");
            let mut bytes = vec![0_u8; width * height * 4];
            {
                let mut canvas = Canvas::new(&mut bytes, 700 * scale, 500 * scale, scale);
                frame(&mut canvas, &app);
            }
            assert!(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| pixel[3] == 0xff),
                "a scale of {scale} left a pixel unpainted"
            );
        }
    }

    #[test]
    fn every_size_a_window_can_be_draws_without_running_off_it() {
        let (_scratch, mut app) = window("sizes");
        for view in View::ALL {
            app.set_view(view);
            for (width, height) in [
                (
                    i32::try_from(theme::MINIMUM_WIDTH).expect("the minimum width"),
                    i32::try_from(theme::MINIMUM_HEIGHT).expect("the minimum height"),
                ),
                (640, 400),
                (1000, 640),
                (2560, 1440),
                (3840, 2160),
            ] {
                app.resized(width, height);
                let pixels = drawn(&app);
                assert_eq!(
                    pixels.len(),
                    usize::try_from(width * height).expect("a window")
                );
                assert!(
                    pixels.iter().all(|colour| colour >> 24 == 0xff),
                    "a {width}x{height} window left a pixel unpainted"
                );
                let layout = layout::compute(&app);
                assert!(
                    layout.list.body.width > 0,
                    "a {width}x{height} window has no list"
                );
                // The line the bottom of the list cuts through is drawn as far
                // as it shows; every other one stands wholly inside it.
                let last_line = layout.list.rows.iter().map(|(entry, _)| entry.y).max();
                for (entry, _) in &layout.list.rows {
                    assert!(
                        entry.right() <= layout.list.body.right()
                            && entry.y < layout.list.body.bottom()
                            && (entry.bottom() <= layout.list.body.bottom()
                                || Some(entry.y) == last_line),
                        "an entry ran past the list in a {width}x{height} window in the {view:?} view"
                    );
                }
                for volume in &layout.sidebar.volumes {
                    assert!(volume.area.right() <= layout.sidebar.area.right());
                    assert!(volume.action.right() <= volume.area.right());
                }
            }
        }
    }

    #[test]
    fn a_window_with_a_dialog_draws_it_at_every_size() {
        let (scratch, mut app) = window("dialog-sizes");
        scratch.write("run-me", "#!/bin/sh\nexit 0\n");
        let program = scratch.path.join("run-me");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("the mode");
        app.reload();
        app.finish_fixture_listing();

        // Both shapes a question comes in: two answers, and the three that
        // asking about running a program offers.
        let asked: [&dyn Fn(&mut App); 2] = [
            &|app: &mut App| {
                app.select(1);
                app.press_key(Key::Delete);
            },
            &|app: &mut App| {
                let index = app.row_index_of("run-me");
                app.select(index);
                app.press_key(Key::Enter);
                let path = app.row(index).expect("the program").path.clone();
                app.worker_event(crate::worker::Event::AskBeforeOpening {
                    path,
                    question: crate::open_file::Question::Run {
                        usual_program_runs_it: false,
                    },
                });
            },
        ];
        for ask in asked {
            ask(&mut app);
            for (width, height) in [
                (
                    i32::try_from(theme::MINIMUM_WIDTH).expect("the minimum width"),
                    i32::try_from(theme::MINIMUM_HEIGHT).expect("the minimum height"),
                ),
                (1000, 640),
                (2560, 1440),
            ] {
                app.resized(width, height);
                let layout = layout::compute(&app);
                let dialog = layout.dialog.as_ref().expect("a dialog");
                assert_eq!(
                    dialog.frame.buttons.len(),
                    app.dialog.as_ref().expect("a dialog").buttons().len(),
                    "every answer the question offers has somewhere to be pressed"
                );
                assert!(
                    dialog.frame.panel.x >= 0
                        && dialog.frame.panel.y >= 0
                        && dialog.frame.panel.right() <= width
                        && dialog.frame.panel.bottom() <= height,
                    "the dialog escaped a {width}x{height} window: {:?}",
                    dialog.frame.panel
                );
                let mut left = dialog.frame.panel.right();
                for button in dialog.frame.buttons.iter().rev() {
                    assert!(
                        button.right() <= left && button.x >= dialog.frame.panel.x,
                        "a button escaped the dialog or its neighbour in a                          {width}x{height} window"
                    );
                    left = button.x;
                }
                drawn(&app);
            }
            app.cancel_dialog();
        }
    }

    /// Every mark this window draws has to exist in the font it draws with.
    /// A missing glyph rasterizes to nothing, which would leave a button that
    /// looks empty and reads as broken.
    #[test]
    fn every_mark_this_window_draws_is_in_its_font() {
        let text = Text::new().expect("the font loads");
        let mut bytes = vec![0_u8; 60 * 30 * 4];
        for mark in [
            ICON_ASCENDING,
            ICON_DESCENDING,
            LINK_ARROW.trim(),
            View::List.icon(),
            View::Preview.icon(),
            View::Grid.icon(),
            crate::app::AT_LEAST.trim(),
            crate::app::APPROXIMATELY.trim(),
            crate::app::CRUMB_SEPARATOR,
            &crate::text::BULLET.to_string(),
            &crate::text::ELLIPSIS.to_string(),
        ] {
            let mut canvas = Canvas::new(&mut bytes, 60, 30, 1);
            canvas.clear(0xff000000);
            let area = Rect::new(0, 0, 60, 30);
            text.draw_in(&mut canvas, area, Align::Centre, mark, 20.0, 0xffffffff);
            let ink = (0..30)
                .flat_map(|y| (0..60).map(move |x| (x, y)))
                .filter(|(x, y)| canvas.pixel(*x, *y) != 0xff000000)
                .count();
            assert!(ink > 0, "the font has no glyph for {mark:?}");
        }
    }

    #[test]
    fn every_colour_this_window_uses_is_fully_opaque() {
        // A window drawn into an ARGB buffer with a transparent colour shows
        // whatever the compositor put behind it, which is never what was meant
        // here.
        for colour in [
            theme::role_background(),
            theme::role_chrome(),
            theme::role_divider(),
            theme::role_row_hovered(),
            theme::row_selected(),
            theme::row_focused(),
            theme::role_row_alternate(),
            theme::role_text(),
            theme::role_text_muted(),
            theme::role_text_strong(),
            theme::text_directory(),
            theme::role_text_error(),
            theme::role_text_success(),
            theme::role_button_idle(),
            seeddesk_ui::hover_tint_argb(theme::role_button_idle()),
            theme::button_pressed(),
            theme::role_button_disabled(),
            theme::role_button_edge(),
            theme::button_primary(),
            theme::role_button_danger(),
            theme::role_field(),
            theme::role_field_edge(),
            theme::field_edge_focused(),
            theme::role_caret(),
            theme::field_selection(),
            theme::role_scroll_track(),
            theme::role_scroll_thumb(),
            theme::role_dialog(),
            theme::role_dialog_edge(),
            theme::role_locked(),
            theme::role_unlocked(),
            theme::role_tile(),
            theme::role_tile_edge(),
            theme::role_tile_hovered(),
            theme::role_paper(),
            theme::role_page_mark(),
            theme::progress(),
            theme::role_progress_track(),
            theme::drop_target(),
            theme::drop_edge(),
        ] {
            assert_eq!(colour >> 24, 0xff, "{colour:#010x} is not opaque");
        }
    }
}

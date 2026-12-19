use super::*;
use seeddesk_ui::appearance::skin;

/// Draws the Start menu; every interactive box and active row highlight is drawn at every detail
/// level while labels and icons drop first so the menu stays operable under budget cuts.
pub(super) fn push_menu(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    output: ShellOutput,
    pointer: Point,
    detail: SceneDetail,
) {
    let theme = shell_theme();
    let panel = menu_panel_rect(output);
    skin::menu_panel(
        &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
        &theme,
        area(panel),
        &menu_look(),
    );
    let items = menu_items();
    let session = menu_session();
    let Some(layout) = menu_layout_of(output, &items, &session) else {
        return;
    };
    let with_text = detail.draws_controls();
    push_menu_search(scene.solids, grid, &layout, &session, with_text);
    push_menu_rail(scene.solids, grid, &layout, &session, pointer, with_text);
    // Call before push_menu_rows so the two changing elements sit adjacent in the reversed scene
    // diff; otherwise status-length changes shift the whole menu.
    push_menu_status(scene, grid, &layout, &items, detail);
    push_menu_rows(scene, grid, &layout, &items, detail);
    push_menu_scrollbar(scene.solids, grid, &layout, pointer);
    push_menu_footer(
        scene.solids,
        grid,
        &layout,
        pointer,
        with_text,
        scene.images,
    );
    if with_text {
        push_menu_account_picture(scene, grid, &layout);
    }
    if menu_catalog_layout_settling() {
        for settling in [Some(layout.list), layout.rail, layout.scrollbar_reach()]
            .into_iter()
            .flatten()
        {
            push_veil(scene.solids, grid, settling, settling_veil_rgba(), true);
        }
    } else {
        for row in &layout.rows {
            if layout
                .matched
                .get(row.matched)
                .is_some_and(|item| menu_action_pending(items[*item].action))
            {
                push_veil(
                    scene.solids,
                    grid,
                    row.rectangle,
                    settling_veil_rgba(),
                    true,
                );
            }
        }
    }
}

pub(super) const MENU_SCROLLBAR_DRAW: WidgetSite = widget_site!(Draw);

/// Draws the menu scrollbar; the thumb highlights across the full hit-test reach, which is wider
/// than the drawn track, giving hover feedback before a press.
pub(super) fn push_menu_scrollbar(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    layout: &MenuLayout,
    pointer: Point,
) {
    let held = menu_scroll_drag().is_some()
        || layout
            .scrollbar_reach()
            .is_some_and(|reach| reach.contains(pointer));
    push_shell_scrollbar(elements, grid, layout.scrollbar, held);
}

pub(super) fn push_shell_scrollbar(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    scrollbar: Option<(Rect, Rect)>,
    held: bool,
) {
    let Some((track, thumb)) = scrollbar else {
        return;
    };
    skin::scrollbar(
        &mut ScenePainter::solids(elements, grid),
        &shell_theme(),
        area(track),
        area(thumb),
        &scrollbar_look(),
        skin::State::REST.pressed(held),
    );
}

pub(super) fn push_panel_scrollbar(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    panel: Rect,
    viewport: &PanelViewport,
) {
    let held = PANEL_SCROLL_DRAG.with(|drag| drag.borrow().is_some_and(|(_, at, _)| at == panel));
    push_shell_scrollbar(elements, grid, viewport.scrollbar, held);
}

/// Render as a raster image when rows are images so variable text solids do not shift solid indices
/// of preceding raster placements.
pub(super) fn push_menu_status(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    layout: &MenuLayout,
    items: &[MenuItem],
    detail: SceneDetail,
) {
    let Some(status) = layout.status.filter(|_| detail.draws_program_detail()) else {
        return;
    };
    let Some(item) = layout.selected_item().and_then(|index| items.get(index)) else {
        return;
    };
    if item.detail.is_empty() {
        return;
    }
    push_label(
        scene,
        grid,
        detail_font(),
        &fitted_text(detail_font(), &item.detail, status.width),
        status.x,
        status.y + (status.height - detail_font().line_height) / 2,
        start_detail_rgba(),
    );
}

/// The exact logical geometry used by the Start painter, pointer handling
/// and composition anchor. The endpoint subtracts the owning output origin.
pub(super) fn menu_text_geometry(layout: &MenuLayout, editor: &Editor) -> ShellTextGeometry {
    let preedit = menu_preedit_for(editor);
    let target = menu_preedit_target_for(editor);
    let s = shell_spacing();
    let caret_inset = shell_px(s.start_caret_inset);
    ShellTextGeometry::composing(
        body_font(),
        editor.text(),
        editor.caret_position(),
        editor.selection(),
        preedit.as_ref().zip(target),
        layout.search_text,
        Rect {
            y: layout.search.y + caret_inset,
            width: shell_px(s.start_caret_width),
            height: layout.search.height - caret_inset * 2,
            ..layout.search_text
        },
    )
}

pub(super) fn menu_text_cursor(layout: &MenuLayout, editor: &Editor) -> Rect {
    menu_text_geometry(layout, editor).anchor
}
pub(super) fn menu_text_hit_test(
    layout: &MenuLayout,
    editor: &Editor,
    pointer: Point,
) -> seeddesk_ui::text_layout::Caret {
    menu_text_geometry(layout, editor).hit_test(pointer.x)
}
pub(super) fn menu_text_visual_move(
    _layout: &MenuLayout,
    editor: &Editor,
    right: bool,
    extend: bool,
) -> seeddesk_ui::text_layout::Caret {
    shell_text_visual_move(editor, right, extend)
}

pub(super) fn shell_text_visual_move(
    editor: &Editor,
    right: bool,
    extend: bool,
) -> seeddesk_ui::text_layout::Caret {
    use seeddesk_ui::text_layout::{Affinity, Caret};
    let line = shell_line(body_font(), editor.text());
    if !extend {
        if let Some(selected) = editor.selection() {
            return line
                .selection_edge(selected.clone(), right)
                .unwrap_or_else(|| Caret {
                    byte: if right {
                        seeddesk_ui::text_layout::ceil_grapheme_boundary(
                            editor.text(),
                            selected.end,
                        )
                    } else {
                        seeddesk_ui::text_layout::floor_grapheme_boundary(
                            editor.text(),
                            selected.start,
                        )
                    },
                    affinity: if right {
                        Affinity::Trailing
                    } else {
                        Affinity::Leading
                    },
                });
        }
    }
    line.visual_move(editor.caret_position(), right)
}

fn desktop_rename_text_geometry(editor: &Editor, field: DesktopRenameField) -> ShellTextGeometry {
    let preedit = desktop_rename_preedit_for(editor);
    let target = desktop_rename_preedit_target_for(editor);
    ShellTextGeometry::composing(
        body_font(),
        editor.text(),
        editor.caret_position(),
        editor.selection(),
        preedit.as_ref().zip(target),
        field.text,
        Rect {
            width: DESKTOP_RENAME_CARET_WIDTH,
            ..field.text
        },
    )
}

pub(super) fn desktop_rename_text_cursor(editor: &Editor, field: DesktopRenameField) -> Rect {
    desktop_rename_text_geometry(editor, field).anchor
}
pub(super) fn desktop_rename_text_hit_test(
    editor: &Editor,
    field: DesktopRenameField,
    pointer: Point,
) -> seeddesk_ui::text_layout::Caret {
    desktop_rename_text_geometry(editor, field).hit_test(pointer.x)
}
pub(super) fn desktop_rename_text_visual_move(
    editor: &Editor,
    _field: DesktopRenameField,
    right: bool,
    extend: bool,
) -> seeddesk_ui::text_layout::Caret {
    shell_text_visual_move(editor, right, extend)
}

pub(super) const MENU_SEARCH_DRAW: WidgetSite = widget_site!(Draw);

/// Draws the Start search field, showing placeholder text when empty and always drawing the caret
/// to signal that the menu continuously accepts keystrokes.
pub(super) fn push_menu_search(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    layout: &MenuLayout,
    session: &MenuSession,
    with_text: bool,
) {
    let theme = shell_theme();
    let look = field_look();
    skin::field(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(layout.search),
        &look,
        skin::State::REST,
    );
    if !with_text {
        return;
    }
    let (mark, _) = menu_search_boxes(layout.search);
    push_menu_icon(elements, grid, mark, MenuIcon::Search, start_detail_rgba());
    // The very box a press is measured against, so a caret lands under the
    // pointer that placed it.
    let text = layout.search_text;
    let editor = &session.editor;
    let geometry = menu_text_geometry(layout, editor);
    for rectangle in &geometry.selection {
        skin::field::selection(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(*rectangle),
            &look,
        );
    }
    geometry.paint(elements, grid, body_font(), text_rgba());
    for rectangle in &geometry.preedit {
        skin::field::caret(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(Rect {
                y: rectangle.bottom() - 1,
                height: 1,
                ..*rectangle
            }),
            &look,
        );
    }
    if let Some(caret) = geometry.caret {
        skin::field::caret(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(caret),
            &look,
        );
    }
    let caret = geometry.anchor.x;
    if session.query().is_empty() && geometry.preedit.is_empty() {
        let s = &theme.spacing.shell;
        let placeholder = caret + shell_px(s.start_caret_width) + shell_px(s.start_search_icon_gap);
        push_text(
            elements,
            grid,
            body_font(),
            &fitted_text(
                body_font(),
                ui_static("Search programs"),
                layout.search.right() - shell_px(s.start_search_padding) - placeholder,
            ),
            placeholder,
            text.y,
            theme.palette.shell.start_placeholder.premultiplied(),
        );
    }
}

pub(super) const MENU_RAIL_DRAW: WidgetSite = widget_site!(Draw);

pub(super) fn push_menu_rail(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    layout: &MenuLayout,
    session: &MenuSession,
    pointer: Point,
    with_text: bool,
) {
    if layout.rail.is_none() {
        return;
    }
    let theme = shell_theme();
    let look = rail_look();
    let row_padding = shell_px(theme.spacing.shell.start_row_padding);
    for (rectangle, filter) in &layout.rail_rows {
        let chosen = *filter == session.filter;
        skin::tab(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(*rectangle),
            &look,
            skin::State::REST
                .selected(chosen)
                .hovered(rectangle.contains(pointer)),
        );
        if !with_text {
            continue;
        }
        // Use `detail_font()` for rail headings to keep visual focus on the app list and avoid a
        // second large pile of anti-aliased glyph rasterization.
        let label = fitted_text(
            detail_font(),
            menu_filter_label(*filter),
            rectangle.width - row_padding * 2,
        );
        push_text(
            elements,
            grid,
            detail_font(),
            &label,
            rectangle.x + row_padding,
            rectangle.y + (rectangle.height - detail_font().line_height) / 2,
            if chosen {
                text_rgba()
            } else {
                start_detail_rgba()
            },
        );
    }
}

pub(super) const MENU_ROW_DRAW: WidgetSite = widget_site!(Draw);

/// Draws Start menu program rows, explicitly rendering an empty-search message so zero matches are
/// not mistaken for an unresponsive menu.
pub(super) fn push_menu_rows(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    layout: &MenuLayout,
    items: &[MenuItem],
    detail: SceneDetail,
) {
    if layout.matched.is_empty() {
        if detail.draws_controls() {
            let session = menu_session();
            let empty = if session.filter == MenuFilter::Clipboard {
                clipboard_menu_empty_text(session.query())
            } else if session.filter == MenuFilter::Emoji {
                emoji_menu_empty_text()
            } else if session.filter == MenuFilter::Shortcuts {
                if session.query().trim().is_empty() {
                    ui_static("No shortcut is set. Choose them in Settings, Keyboard.")
                } else {
                    ui_static("No shortcut answers that")
                }
            } else {
                ui_static("No program answers that")
            };
            push_centered_label(
                scene,
                grid,
                body_font(),
                &fitted_text(body_font(), empty, layout.list.width),
                layout.list,
                layout.list.y + start_row_height() / 2,
                start_detail_rgba(),
            );
        }
        return;
    }
    let theme = shell_theme();
    let separator_look = menu_separator_look();
    for separator in &layout.separators {
        skin::menu_separator(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(*separator),
            &separator_look,
        );
    }
    // Draw the selection highlight before all rows so moving selection does not shift subsequent
    // rows in the broker's positional diff.
    if let Some(standing) = layout.rows.iter().find(|row| {
        row.matched == layout.selected
            && layout
                .matched
                .get(row.matched)
                .and_then(|index| items.get(*index))
                .is_some()
    }) {
        let accent_width = shell_px(theme.spacing.shell.start_accent_width);
        let look = start_row_look();
        let mut painter = ScenePainter::solids(scene.solids, grid);
        skin::menu_item(
            &mut painter,
            &theme,
            area(standing.rectangle),
            &look,
            skin::State::REST.selected(true),
        );
        skin::menu_marker(
            &mut painter,
            &theme,
            area(Rect {
                width: accent_width,
                ..standing.rectangle
            }),
            &look,
        );
    }
    let row_padding = shell_px(theme.spacing.shell.start_row_padding);
    let icon_gap = shell_px(theme.spacing.shell.start_row_icon_gap);
    for row in &layout.rows {
        let Some(item) = layout
            .matched
            .get(row.matched)
            .and_then(|index| items.get(*index))
        else {
            continue;
        };
        if !detail.draws_entry_names() {
            continue;
        }
        let square = menu_row_icon_square(row.rectangle);
        if detail.draws_program_detail() {
            push_menu_item_mark(scene, grid, square, item);
        }
        let left = square.right() + icon_gap;
        let mut room = row.rectangle.right() - row_padding - left;
        if let Some(keys) = menu_row_edge_text(item) {
            let keys = fitted_text(detail_font(), keys, room / 2);
            let width = text_width(detail_font(), &keys);
            push_label(
                scene,
                grid,
                detail_font(),
                &keys,
                row.rectangle.right() - row_padding - width,
                row.rectangle.y + (row.rectangle.height - detail_font().line_height) / 2,
                start_detail_rgba(),
            );
            room -= width + icon_gap;
        }
        push_label(
            scene,
            grid,
            body_font(),
            &fitted_text(body_font(), &item.name, room),
            left,
            row.rectangle.y + (row.rectangle.height - body_font().line_height) / 2,
            text_rgba(),
        );
    }
}

/// Single source of truth for a Start row's icon square, shared between icon drawing and callers
/// querying whether a row carries one.
pub(super) fn menu_row_icon_square(row: Rect) -> Rect {
    let s = shell_spacing();
    Rect {
        x: row.x + shell_px(s.start_row_padding) + shell_px(s.start_accent_width),
        y: row.y + (row.height - START_ROW_ICON_SIZE) / 2,
        width: START_ROW_ICON_SIZE,
        height: START_ROW_ICON_SIZE,
    }
}

/// Draws a Start item's icon using the system icon, built-in generation art, or a boxed initial
/// when no readable icon is installed.
pub(super) fn push_menu_item_mark(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    square: Rect,
    item: &MenuItem,
) {
    if let Some(emoji) = menu_emoji(item.action) {
        let font = ShellFont {
            size: START_ROW_ICON_SIZE as f32 * 0.75,
            line_height: START_ROW_ICON_SIZE,
            ..body_font()
        };
        push_centered_label(scene, grid, font, emoji, square, square.y, text_rgba());
        return;
    }
    match &item.mark {
        WindowMark::Picture(_) | WindowMark::Embedded { .. } | WindowMark::Owned { .. } => {
            if let Some(picture) = mark_picture(&item.mark, mark_device_size(grid, square)) {
                push_program_picture(scene, grid, square, &picture);
                return;
            }
            push_mark_frame(scene.solids, grid, square, start_detail_rgba());
            let initial = item
                .name
                .chars()
                .find(|letter| letter.is_alphanumeric())
                .map_or_else(
                    || "?".to_owned(),
                    |letter| letter.to_uppercase().to_string(),
                );
            push_centered_label(
                scene,
                grid,
                body_font(),
                &initial,
                square,
                square.y + (square.height - body_font().line_height) / 2,
                start_detail_rgba(),
            );
        }
        WindowMark::Art(icon) => push_window_icon(
            scene.solids,
            grid,
            Rect {
                x: square.x + (square.width - window_icon_width()) / 2,
                y: square.y + (square.height - window_icon_height()) / 2,
                width: window_icon_width(),
                height: window_icon_height(),
            },
            *icon,
            text_rgba(),
        ),
    }
}

pub(super) const MENU_FOOTER_DRAW: WidgetSite = widget_site!(Draw);

pub(super) fn push_menu_footer(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    layout: &MenuLayout,
    pointer: Point,
    with_text: bool,
    images: bool,
) {
    let Some(footer) = layout.footer else {
        return;
    };
    let theme = shell_theme();
    skin::menu_separator(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(Rect {
            height: 1,
            ..footer
        }),
        &menu_separator_look(),
    );
    let look = footer_button_look();
    for (rectangle, index) in &layout.footer_buttons {
        let hovered = rectangle.contains(pointer);
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(*rectangle),
            &look,
            skin::State::REST.hovered(hovered),
        );
        if !with_text {
            continue;
        }
        let button = &SESSION_BUTTONS[*index];
        let marked = button
            .icon
            .map_or(0, |_| START_FOOTER_ICON_SIZE + start_footer_icon_gap());
        let left = rectangle.x + start_footer_button_padding();
        if let Some(icon) = button.icon {
            push_menu_icon(
                elements,
                grid,
                Rect {
                    x: left,
                    y: rectangle.y + (rectangle.height - START_FOOTER_ICON_SIZE) / 2,
                    width: START_FOOTER_ICON_SIZE,
                    height: START_FOOTER_ICON_SIZE,
                },
                icon,
                text_rgba(),
            );
        }
        push_text(
            elements,
            grid,
            body_font(),
            ui_static(button.label),
            left + marked,
            rectangle.y + (rectangle.height - body_font().line_height) / 2,
            text_rgba(),
        );
    }
    if !with_text {
        return;
    }
    let Some(account) = layout.account else {
        return;
    };
    let user = account_display_name();
    let mut left = account.x;
    if account_picture_shown(grid, menu_account_picture_area(account), images) {
        left += account.height + MENU_PICTURE_GAP;
    }
    let room = account.right() - left;
    if user.is_empty() || room <= 0 {
        return;
    }
    push_text(
        elements,
        grid,
        body_font(),
        &fitted_text(body_font(), &user, room),
        left,
        account.y + (account.height - body_font().line_height) / 2,
        start_detail_rgba(),
    );
}

const MENU_PICTURE_GAP: i32 = 8;

fn menu_account_picture_area(account: Rect) -> Rect {
    Rect {
        width: account.height,
        ..account
    }
}

fn push_menu_account_picture(scene: &mut SceneLayers<'_>, grid: OutputGrid, layout: &MenuLayout) {
    if let Some(account) = layout.account {
        push_account_picture(scene, grid, menu_account_picture_area(account));
    }
}

pub(super) const WINDOW_LIST_DRAW: WidgetSite = widget_site!(Draw);

/// Draws a taskbar chip's window list; keeps the highlighted row visible at every detail level
/// while marks and titles drop under lower detail budgets.
pub(super) fn push_window_list(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    layout: &WindowListLayout,
    pointer: Point,
    detail: SceneDetail,
) {
    let theme = shell_theme();
    skin::menu_panel(
        &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &menu_look(),
    );
    let elements = &mut *scene.solids;
    push_panel_scrollbar(elements, grid, layout.panel, &layout.viewport);
    let row_look = menu_row_look();
    for row in &layout.rows {
        skin::menu_item(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(row.rectangle),
            &row_look,
            skin::State::REST.hovered(row.available && row.rectangle.contains(pointer)),
        );
        if detail.draws_mark() {
            push_window_mark(
                elements,
                grid,
                row.icon,
                &row.mark,
                if row.available {
                    text_rgba()
                } else {
                    menu_disabled_text_rgba()
                },
                if row.available { 100 } else { 50 },
            );
        }
        if detail.draws_controls() {
            let icon_gap = shell_px(theme.spacing.shell.window_icon_gap);
            let title = fitted_text(
                body_font(),
                &row.title,
                row.rectangle.right()
                    - shell_px(theme.spacing.shell.menu_row_padding)
                    - (row.icon.right() + icon_gap),
            );
            push_text(
                elements,
                grid,
                body_font(),
                &title,
                row.icon.right() + icon_gap,
                row.rectangle.y + (row.rectangle.height - body_font().line_height) / 2,
                if row.available {
                    text_rgba()
                } else {
                    menu_disabled_text_rgba()
                },
            );
        }
    }
}

pub(super) const MENU_PANEL_DRAW: WidgetSite = widget_site!(Draw);

/// Draws a menu panel: rows stay drawn at every detail level as click targets while labels drop
/// first; oversized contributed labels are truncated with an ellipsis.
pub(super) fn push_menu_panel<A>(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    layout: &MenuPanel<A>,
    lit: Option<Rect>,
    with_text: bool,
) {
    let theme = shell_theme();
    skin::menu_panel(
        &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &menu_look(),
    );
    let elements = &mut *scene.solids;
    push_panel_scrollbar(elements, grid, layout.panel, &layout.viewport);
    let separator_look = menu_separator_look();
    for separator in &layout.separators {
        skin::menu_separator(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(*separator),
            &separator_look,
        );
    }
    if let Some(lit) = lit {
        skin::menu_item(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(lit),
            &menu_row_look(),
            skin::State::REST.hovered(true),
        );
    }
    // Draw setting checkboxes at every detail level alongside their rows so toggle state stays
    // readable even when labels are omitted.
    let check_look = check_box_look();
    for row in &layout.rows {
        let Some(checked) = row.checked else {
            continue;
        };
        skin::check_box(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(menu_row_checkbox(row.rectangle)),
            &check_look,
            skin::State::REST.selected(checked),
        );
    }
    if !with_text {
        return;
    }
    for row in &layout.rows {
        // A setting's label stops where its box begins, so a name too long for
        // the row is cut rather than drawn under the box.
        let room = match row.checked {
            Some(_) => {
                row.rectangle.width
                    - menu_row_padding() * 2
                    - menu_checkbox_gap()
                    - SETTINGS_CHECKBOX
            }
            None => row.rectangle.width - menu_row_padding() * 2,
        };
        let label = fitted_text(body_font(), &row.label, room);
        push_text(
            elements,
            grid,
            body_font(),
            &label,
            row.rectangle.x + menu_row_padding(),
            row.rectangle.y + (menu_entry_height() - body_font().line_height) / 2,
            text_rgba(),
        );
    }
}

/// The box one setting row of a menu draws its state in: the same square the
/// settings panel uses, at the row's right-hand end inside the panel's own
/// padding.
pub(super) fn menu_row_checkbox(row: Rect) -> Rect {
    Rect {
        x: row.right() - menu_row_padding() - SETTINGS_CHECKBOX,
        y: row.y + (row.height - SETTINGS_CHECKBOX) / 2,
        width: SETTINGS_CHECKBOX,
        height: SETTINGS_CHECKBOX,
    }
}

pub(super) const RENAME_DRAW: WidgetSite = widget_site!(Draw);

/// Draws the desktop-entry rename field at every detail level, claiming pointer input.
/// Must be filled opaquely rather than outlined because the underlying desktop-grid composition is
/// not recomposed while typing and would otherwise show the old label underneath.
pub(super) fn push_desktop_rename(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    field: DesktopRenameField,
    editor: &Editor,
    with_text: bool,
) {
    let theme = shell_theme();
    let rename = desktop_rename();
    let active = rename
        .as_ref()
        .is_some_and(|rename| rename.active && rename.pending.is_none());
    let look = if active {
        rename_field_look()
    } else {
        field_look()
    };
    skin::field(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(field.rectangle),
        &look,
        skin::State::REST,
    );
    if let Some(reason) = field.reason {
        skin::menu_panel(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &theme,
            area(reason),
            &menu_look(),
        );
        if with_text {
            if let Some(error) = rename.as_ref().and_then(|rename| rename.error.as_ref()) {
                for (index, line) in rename_reason_lines(error, active, reason.width)
                    .iter()
                    .enumerate()
                {
                    if 6 + (index as i32 + 1) * body_font().line_height > reason.height {
                        break;
                    }
                    push_text(
                        elements,
                        grid,
                        body_font(),
                        line,
                        reason.x + 6,
                        reason.y + 6 + index as i32 * body_font().line_height,
                        text_rgba(),
                    );
                }
            }
        }
    }
    if !with_text {
        return;
    }
    let geometry = desktop_rename_text_geometry(editor, field);
    if active {
        for rectangle in &geometry.selection {
            skin::field::selection(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(*rectangle),
                &look,
            );
        }
    }
    let rgba = if rename
        .as_ref()
        .is_some_and(|rename| rename.pending.is_some())
    {
        menu_disabled_text_rgba()
    } else {
        text_rgba()
    };
    geometry.paint(elements, grid, body_font(), rgba);
    if active {
        for rectangle in &geometry.preedit {
            skin::field::caret(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(Rect {
                    y: rectangle.bottom() - 1,
                    height: 1,
                    ..*rectangle
                }),
                &look,
            );
        }
        if let Some(caret) = geometry.caret {
            skin::field::caret(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(caret),
                &look,
            );
        }
    }
}

pub(super) const TRAY_MENU_DRAW: WidgetSite = widget_site!(Draw);

/// Draws open tray menus, using the shell's dimmed text color for disabled rows so non-interactive
/// entries are visibly distinguishable.
pub(super) fn push_tray_menu(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    layout: &TrayMenuLayout,
    pointer: Point,
    with_text: bool,
) {
    let theme = shell_theme();
    let (plate, separator_look, row_look) = (menu_look(), menu_separator_look(), menu_row_look());
    for panel in &layout.panels {
        skin::menu_panel(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &theme,
            area(panel.panel),
            &plate,
        );
        push_panel_scrollbar(elements, grid, panel.panel, &panel.viewport);
        for separator in &panel.separators {
            skin::menu_separator(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(*separator),
                &separator_look,
            );
        }
        for row in &panel.rows {
            skin::menu_item(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(row.rectangle),
                &row_look,
                skin::State::REST.hovered(row.enabled && row.rectangle.contains(pointer)),
            );
            let marked = panel.rows.iter().any(|row| row.checked.is_some());
            let opens = panel.rows.iter().any(|row| row.opens);
            let gutter = if marked { TRAY_MENU_MARK_WIDTH } else { 0 };
            if row.checked == Some(true) {
                push_tray_menu_mark(elements, grid, row.rectangle);
            }
            if row.opens {
                push_tray_menu_arrow(elements, grid, row.rectangle);
            }
            if with_text {
                let room = row.rectangle.width
                    - menu_row_padding() * 2
                    - gutter
                    - if opens { TRAY_MENU_ARROW_WIDTH } else { 0 };
                let label = fitted_text(body_font(), &row.label, room);
                push_text(
                    elements,
                    grid,
                    body_font(),
                    &label,
                    row.rectangle.x + menu_row_padding() + gutter,
                    row.rectangle.y + (menu_entry_height() - body_font().line_height) / 2,
                    if row.enabled {
                        text_rgba()
                    } else {
                        menu_disabled_text_rgba()
                    },
                );
            }
        }
    }
}

pub(super) fn push_tray_menu_mark(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    row: Rect,
) {
    let (_, side) = PatchMark::MenuCheck.size();
    push_patch_mark(
        elements,
        grid,
        PatchMark::MenuCheck,
        row.x + menu_row_padding(),
        row.y + (row.height - side) / 2,
        text_rgba(),
    );
}
pub(super) fn push_tray_menu_arrow(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    row: Rect,
) {
    let (_, height) = PatchMark::Submenu.size();
    push_patch_mark(
        elements,
        grid,
        PatchMark::Submenu,
        row.right() - menu_row_padding() - height / 2,
        row.y + (row.height - height) / 2,
        text_rgba(),
    );
}

/// Draws one of the shell's own pictograms centered in the square reserved for
/// it, as pointer-transparent decoration inside whatever claimed the press.
pub(super) fn push_menu_icon(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    column: Rect,
    icon: MenuIcon,
    rgba: [u8; 4],
) {
    let center_x = grid.device_x(column.x + column.width / 2);
    let center_y = grid.device_y(column.y + column.height / 2);
    for run in menu_icon_runs(icon, grid.scale_percent).iter() {
        push_device_run(
            elements,
            grid,
            center_x + run.x,
            center_y + run.y,
            run.width,
            run.height,
            premultiplied_rgba(rgba, run.sample),
        );
    }
}

/// Prefers displaying the app's Asset Repository origin over shortcut keys at the row's far edge to
/// disambiguate similarly named apps; bound keys stay visible on Start's shortcut sheet.
pub(super) fn menu_row_edge_text(item: &MenuItem) -> Option<&Rc<str>> {
    item.repository.as_ref().or(item.keys.as_ref())
}

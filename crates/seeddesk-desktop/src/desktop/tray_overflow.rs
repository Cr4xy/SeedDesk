//! Finite viewport over TrayControls that holds still on hover or held press and dispatches via
//! dispatch_tray_control.
//! Never polls or asks program menus to refresh; rows follow the last observation.

use super::*;
use seeddesk_ui::appearance::skin;

pub(super) const TRAY_OVERFLOW_DRAW: WidgetSite = widget_site!(Draw);

/// The most rows the panel shows at once. Every further item scrolls into
/// view; none is ever left out.
const TRAY_OVERFLOW_MAX_ROWS: usize = 10;
const TRAY_OVERFLOW_SCROLL_ROWS: f64 = 3.0;
const MENU_EVDEV_CODE: u32 = 127;
const F10_EVDEV_CODE: u32 = 68;

struct TrayOverflowView {
    output: usize,
    /// Where the overflow button stood when the person opened the panel. The
    /// panel keeps this place for as long as it is open, so it never moves
    /// under the pointer because the bar gained or lost room.
    anchor: Rect,
    controls: TrayControls,
    /// The keyboard selection, by identity rather than by row.
    focus: Option<String>,
}

thread_local! {
    static TRAY_OVERFLOW: RefCell<Option<TrayOverflowView>> = const { RefCell::new(None) };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TrayOverflowRowLayout {
    pub(super) rectangle: Rect,
    pub(super) icon: Rect,
    pub(super) title: Rect,
    pub(super) detail: Rect,
    pub(super) item: PublishedIcon,
    pub(super) available: bool,
}

/// Every box of the open panel. Drawing, inspection, presses, the wheel and
/// the keyboard all read this one answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TrayOverflowLayout {
    pub(super) panel: Rect,
    pub(super) title: Rect,
    pub(super) list: Rect,
    pub(super) rows: Vec<TrayOverflowRowLayout>,
    pub(super) scrollbar: Option<(Rect, Rect)>,
    pub(super) first: usize,
    pub(super) shown: usize,
    pub(super) total: usize,
    pub(super) focus: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TrayOverflowPress {
    pub(super) output: usize,
    pub(super) key: String,
    pub(super) rectangle: Rect,
}

pub(super) fn tray_overflow_button(state: &DesktopState) -> Option<(usize, Rect)> {
    if tray_is_covered(state) {
        return None;
    }
    let (index, output) = tray_strip_output(state)?;
    tray_overflow_box_of(output).map(|rectangle| (index, rectangle))
}

pub(super) fn tray_overflow_button_at(state: &DesktopState) -> Option<(usize, Rect)> {
    tray_overflow_button(state).filter(|(_, rectangle)| rectangle.contains(state.pointer))
}

pub(super) fn tray_overflow_output() -> Option<usize> {
    TRAY_OVERFLOW.with(|view| view.borrow().as_ref().map(|view| view.output))
}

pub(super) fn close_tray_overflow() {
    TRAY_OVERFLOW.with(|view| view.borrow_mut().take());
}

/// Opens the panel from the overflow button of one bar. Like every panel the
/// bar opens, it puts the others away.
pub(super) fn open_tray_overflow_on(state: &mut DesktopState, output: usize) {
    let Some((index, anchor)) = tray_overflow_button(state).filter(|(index, _)| *index == output)
    else {
        return;
    };
    if generation_state(state).notification_center.is_some() {
        close_notification_center(state);
    }
    update_generation_state(state, |generation| {
        generation.menu_output = None;
        generation.settings = None;
        generation.calendar = None;
        generation.time_settings = None;
        generation.warning_window = None;
        generation.window_menu = None;
        generation.desktop_menu = None;
        generation.bar_menu = None;
        generation.status_menu = None;
    });
    set_tray_menu(None);
    let mut controls = TrayControls::default();
    controls.observe(tray_items(), false);
    TRAY_OVERFLOW.with(|view| {
        *view.borrow_mut() = Some(TrayOverflowView {
            output: index,
            anchor,
            controls,
            focus: None,
        })
    });
}

/// Another bar panel, a menu, the lock or a covering tool ends the panel: one
/// bar panel stands at a time, and nothing of the tray is offered behind them.
fn tray_overflow_displaced(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    generation.locked()
        || tray_is_covered(state)
        || generation.notification_center.is_some()
        || generation.settings.is_some()
        || generation.calendar.is_some()
        || generation.time_settings.is_some()
        || generation.warning_window.is_some()
        || generation.menu_output.is_some()
        || generation.window_menu.is_some()
        || generation.desktop_menu.is_some()
        || generation.bar_menu.is_some()
        || generation.status_menu.is_some()
        || tray_menu_state().is_some()
}

/// The open panel and its layout, after offering it the newest observation of
/// the tray. A panel whose display went away, or that another surface
/// displaced, is closed here.
pub(super) fn open_tray_overflow(state: &DesktopState) -> Option<(usize, TrayOverflowLayout)> {
    let (index, anchor) = TRAY_OVERFLOW.with(|view| {
        view.borrow()
            .as_ref()
            .map(|view| (view.output, view.anchor))
    })?;
    let output = shell_outputs(state)
        .get(index)
        .copied()
        .filter(|output| output.shows_bar());
    let Some(output) = output.filter(|_| !tray_overflow_displaced(state)) else {
        close_tray_overflow();
        return None;
    };
    // The pointer resting on the rows it is about to press holds them still;
    // the observation waits until it leaves, exactly as the bar's own list does.
    let over = TRAY_OVERFLOW.with(|view| {
        view.borrow()
            .as_ref()
            .and_then(|view| tray_overflow_layout(output, anchor, view))
            .is_some_and(|layout| layout.panel.contains(state.pointer))
    });
    TRAY_OVERFLOW.with(|view| {
        let mut view = view.borrow_mut();
        let view = view.as_mut()?;
        view.controls.observe(tray_items(), over);
        tray_overflow_layout(output, anchor, view).map(|layout| (index, layout))
    })
}

fn tray_overflow_layout(
    output: ShellOutput,
    anchor: Rect,
    view: &TrayOverflowView,
) -> Option<TrayOverflowLayout> {
    let s = shell_spacing();
    let padding = shell_px(s.warning_window_padding);
    let title_height = shell_px(s.warning_window_title_height);
    let title_gap = shell_px(s.warning_window_title_gap);
    let area = clear_of_bar(output);
    let width = shell_px(s.warning_window_width)
        .min(area.width.saturating_sub(shell_px(s.clock_margin) * 2));
    if width < shell_px(s.warning_window_min_width) {
        return None;
    }
    let row_height = shell_px(s.warning_window_row_height);
    let chrome = padding * 2 + title_height + title_gap;
    let room = area.height.saturating_sub(chrome);
    let total = view.controls.len();
    let capacity = usize::try_from(room / row_height)
        .unwrap_or(0)
        .min(TRAY_OVERFLOW_MAX_ROWS);
    if capacity == 0 {
        return None;
    }
    let shown = total.min(capacity);
    // An empty tray keeps one row's room for saying so, rather than a panel
    // with nothing below its title.
    let rows_height = i32::try_from(shown.max(1)).unwrap_or(1) * row_height;
    let height = chrome + rows_height;
    let panel = panel_on_bar(
        output,
        width,
        height,
        PanelAlong::End(output.edge.end(anchor)),
    );
    let title = Rect {
        x: panel.x + padding,
        y: panel.y + padding,
        width: panel.width - padding * 2,
        height: title_height,
    };
    let list = Rect {
        x: title.x,
        y: title.bottom() + title_gap,
        width: title.width,
        height: rows_height,
    };
    let scrolls = total > shown;
    let row_width = if scrolls {
        list.width - start_scrollbar_width() - start_scrollbar_gap()
    } else {
        list.width
    };
    let first = view.controls.first();
    let rows = view
        .controls
        .visible(shown)
        .into_iter()
        .enumerate()
        .map(|(offset, row)| {
            let rectangle = Rect {
                x: list.x,
                y: list.y + i32::try_from(offset).unwrap_or(0) * row_height,
                width: row_width,
                height: row_height,
            };
            let icon = Rect {
                x: rectangle.x + warning_window_row_text_gap(),
                y: rectangle.y + (rectangle.height - TRAY_INLAY_SIZE) / 2,
                width: TRAY_INLAY_SIZE,
                height: TRAY_INLAY_SIZE,
            };
            let text_x = icon.right() + warning_window_row_text_gap();
            let text_width = (rectangle.right() - warning_window_row_text_gap() - text_x).max(0);
            TrayOverflowRowLayout {
                rectangle,
                icon,
                title: Rect {
                    x: text_x,
                    y: rectangle.y + 5,
                    width: text_width,
                    height: body_font().line_height,
                },
                detail: Rect {
                    x: text_x,
                    y: rectangle.bottom() - 5 - detail_font().line_height,
                    width: text_width,
                    height: detail_font().line_height,
                },
                item: row.item,
                available: row.available,
            }
        })
        .collect::<Vec<_>>();
    let scrollbar = scrolls.then(|| {
        let track = Rect {
            x: list.right() - start_scrollbar_width(),
            y: list.y,
            width: start_scrollbar_width(),
            height: list.height,
        };
        let all = i64::try_from(total).unwrap_or(i64::MAX).max(1);
        let visible = i64::try_from(shown).unwrap_or(0);
        let thumb_height = i32::try_from(i64::from(track.height) * visible / all)
            .unwrap_or(track.height)
            .clamp(START_SCROLLBAR_MIN_THUMB.min(track.height), track.height);
        let travel = i64::from(track.height - thumb_height);
        let offset =
            i32::try_from(travel * i64::try_from(first).unwrap_or(0) / (all - visible).max(1))
                .unwrap_or(0);
        (
            track,
            Rect {
                y: track.y + offset.clamp(0, track.height - thumb_height),
                height: thumb_height,
                ..track
            },
        )
    });
    Some(TrayOverflowLayout {
        panel,
        title,
        list,
        rows,
        scrollbar,
        first,
        shown,
        total,
        focus: view.focus.clone(),
    })
}

pub(super) fn tray_overflow_press_at(state: &DesktopState) -> Option<TrayOverflowPress> {
    let (output, layout) = open_tray_overflow(state)?;
    layout
        .rows
        .iter()
        .find(|row| row.available && row.rectangle.contains(state.pointer))
        .map(|row| TrayOverflowPress {
            output,
            key: row.item.key.clone(),
            rectangle: row.rectangle,
        })
}

/// Records the identity a primary press started on, before anything the tray
/// publishes meanwhile can change the panel.
pub(super) fn hold_tray_overflow_press(press: &TrayOverflowPress) {
    TRAY_OVERFLOW.with(|view| {
        if let Some(view) = view.borrow_mut().as_mut() {
            view.controls.press(&press.key, tray::PressKind::Activate);
        }
    });
}

/// Lets a held press go without acting on anything. Every primary release
/// ends here, so a press released elsewhere never stays held.
pub(super) fn end_tray_overflow_press() {
    TRAY_OVERFLOW.with(|view| {
        if let Some(view) = view.borrow_mut().as_mut() {
            let _ = view.controls.release(None);
        }
    });
}

/// The release of a primary press on a row: it acts only on the item the press
/// started on, and only while that item still offers the same action.
pub(super) fn release_tray_overflow_press(
    state: &mut DesktopState,
    press: TrayOverflowPress,
) -> DesktopAction {
    let over = tray_overflow_press_at(state).map(|row| row.key);
    let released = TRAY_OVERFLOW.with(|view| {
        view.borrow_mut()
            .as_mut()
            .and_then(|view| view.controls.release(over.as_deref()))
    });
    let Some(released) = released.filter(|released| released.key == press.key) else {
        return DesktopAction::None;
    };
    close_tray_overflow();
    dispatch_tray_control(state, press.output, press.rectangle, released)
}

/// Presses inside the panel that the shell's button route does not carry: the
/// secondary and middle buttons on a row, and a press on the scrollbar.
pub(super) fn handle_tray_overflow_press(
    state: &mut DesktopState,
    output: usize,
    layout: &TrayOverflowLayout,
    button: u32,
) -> DesktopAction {
    let pointer = state.pointer;
    if let Some(row) = layout
        .rows
        .iter()
        .find(|row| row.rectangle.contains(pointer))
    {
        let kind = match button {
            CONTEXT_MENU_BUTTON => tray::PressKind::ContextMenu,
            TRAY_SECONDARY_BUTTON => tray::PressKind::SecondaryActivate,
            _ => return DesktopAction::None,
        };
        if !row.available {
            return DesktopAction::None;
        }
        return act_on_row(state, output, &row.item.key, row.rectangle, kind);
    }
    let page = i64::try_from(layout.shown).unwrap_or(1);
    press_row_scrollbar(
        RowScrollView::TrayOverflow,
        layout.scrollbar,
        pointer,
        button,
        |direction| scroll_tray_overflow_by(layout, direction * page),
    );
    DesktopAction::None
}

pub(super) fn drag_tray_overflow_thumb(state: &DesktopState, thumb_y: f64) -> bool {
    let Some((_, layout)) = open_tray_overflow(state) else {
        return false;
    };
    let hidden = layout.total.saturating_sub(layout.shown);
    let target = layout
        .scrollbar
        .and_then(|(track, thumb)| row_at_thumb(track, thumb, hidden, thumb_y));
    if let Some(first) = target {
        scroll_tray_overflow_by(
            &layout,
            i64::try_from(first).unwrap_or(i64::MAX) - i64::try_from(layout.first).unwrap_or(0),
        );
    }
    true
}

/// One whole press and release on the same row, for input that has no
/// separate release: the other buttons and the keyboard.
fn act_on_row(
    state: &mut DesktopState,
    output: usize,
    key: &str,
    anchor: Rect,
    kind: tray::PressKind,
) -> DesktopAction {
    let released = TRAY_OVERFLOW.with(|view| {
        let mut view = view.borrow_mut();
        let view = view.as_mut()?;
        if !view.controls.press(key, kind) {
            return None;
        }
        view.controls.release(Some(key))
    });
    let Some(released) = released else {
        return DesktopAction::None;
    };
    close_tray_overflow();
    dispatch_tray_control(state, output, anchor, released)
}

/// Brings `rows` further rows into view, in either direction. Scrolling is the
/// person's own change, so it takes the newest observation with it.
fn scroll_tray_overflow_by(layout: &TrayOverflowLayout, rows: i64) {
    if rows == 0 || layout.shown == 0 {
        return;
    }
    let live = tray_items();
    let Some(last) = live.len().checked_sub(1) else {
        return;
    };
    let steps = usize::try_from(rows.unsigned_abs()).unwrap_or(usize::MAX);
    let target = if rows < 0 {
        layout.first.saturating_sub(steps)
    } else {
        (layout.first + layout.shown - 1).saturating_add(steps)
    }
    .min(last);
    let key = live[target].key.clone();
    TRAY_OVERFLOW.with(|view| {
        if let Some(view) = view.borrow_mut().as_mut() {
            view.controls.reveal(&key, layout.shown);
        }
    });
}

pub(super) fn scroll_tray_overflow(state: &mut DesktopState, vertical: f64) -> bool {
    let Some((_, layout)) = open_tray_overflow(state) else {
        return false;
    };
    if !layout.panel.contains(state.pointer) {
        return false;
    }
    let rows = (vertical * TRAY_OVERFLOW_SCROLL_ROWS).round() as i64;
    let page = i64::try_from(layout.shown).unwrap_or(i64::MAX);
    scroll_tray_overflow_by(&layout, rows.clamp(-page, page));
    true
}

/// Handles arrows, Home/End, Page keys, Return/Space, Menu/Shift+F10, and Escape inside the open
/// panel.
/// Returns None for all other keys so they pass through.
pub(super) fn handle_tray_overflow_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    let (output, layout) = open_tray_overflow(state)?;
    if key.modifiers.ctrl || key.modifiers.alt || key.modifiers.logo {
        return None;
    }
    let live = tray_items();
    let last = live.len().checked_sub(1);
    let current = layout
        .focus
        .as_deref()
        .and_then(|focus| live.iter().position(|item| item.key == focus));
    let shown = layout.shown.max(1);
    let target = match key.evdev_code {
        ESCAPE_EVDEV_CODE => {
            close_tray_overflow();
            return Some((DesktopAction::None, true));
        }
        UP_EVDEV_CODE => current.map_or(layout.first, |index| index.saturating_sub(1)),
        DOWN_EVDEV_CODE => current.map_or(layout.first, |index| index + 1),
        HOME_EVDEV_CODE => 0,
        END_EVDEV_CODE => last.unwrap_or(0),
        PAGE_UP_EVDEV_CODE => current.unwrap_or(layout.first).saturating_sub(shown),
        PAGE_DOWN_EVDEV_CODE => current.unwrap_or(layout.first).saturating_add(shown),
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE | SPACE_EVDEV_CODE => {
            return Some((act_on_focus(state, output, tray::PressKind::Activate), true));
        }
        MENU_EVDEV_CODE => {
            return Some((
                act_on_focus(state, output, tray::PressKind::ContextMenu),
                true,
            ));
        }
        F10_EVDEV_CODE if key.modifiers.shift => {
            return Some((
                act_on_focus(state, output, tray::PressKind::ContextMenu),
                true,
            ));
        }
        _ => return None,
    };
    if let Some(last) = last {
        let key = live[target.min(last)].key.clone();
        TRAY_OVERFLOW.with(|view| {
            if let Some(view) = view.borrow_mut().as_mut() {
                // A held press keeps its view; the selection waits with it.
                if view.controls.reveal(&key, shown) {
                    view.focus = Some(key);
                }
            }
        });
    }
    Some((DesktopAction::None, true))
}

fn act_on_focus(state: &mut DesktopState, output: usize, kind: tray::PressKind) -> DesktopAction {
    let Some((_, layout)) = open_tray_overflow(state) else {
        return DesktopAction::None;
    };
    let Some(row) = layout
        .rows
        .iter()
        .find(|row| row.available && layout.focus.as_deref() == Some(row.item.key.as_str()))
    else {
        return DesktopAction::None;
    };
    let key = row.item.key.clone();
    act_on_row(state, output, &key, row.rectangle, kind)
}

/// The panel's actual hit-test layout, for the shell's inventory: one probe
/// per row rather than one per glyph of a long program title.
pub(super) fn tray_overflow_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let (_, layout) = open_tray_overflow(state)?;
    let mut regions = state.outputs.clone();
    regions.push(layout.title);
    regions.extend(layout.rows.iter().map(|row| row.rectangle));
    regions.extend(layout.scrollbar.map(|(track, _)| track));
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    Some((layout.panel, regions))
}

pub(super) fn tray_overflow_row_name(item: &PublishedIcon) -> String {
    widget_label_text(&item.title).unwrap_or_else(|| ui_static("Program status").to_owned())
}

pub(super) fn push_tray_overflow(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    layout: &TrayOverflowLayout,
    pointer: Point,
    detail: SceneDetail,
) {
    let theme = shell_theme();
    skin::dialog(
        &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    if detail.draws_controls() {
        let label = ui_format(
            "Tray icons ({count})",
            &[("count", &layout.total.to_string())],
        );
        push_label(
            scene,
            grid,
            heading_font(),
            &fitted_text(heading_font(), &label, layout.title.width),
            layout.title.x,
            layout.title.y + (layout.title.height - heading_font().line_height) / 2,
            text_rgba(),
        );
    }
    if layout.rows.is_empty() && detail.draws_entry_names() {
        let label = ui_static("No program has a tray icon");
        push_label(
            scene,
            grid,
            body_font(),
            &fitted_text(body_font(), label, layout.list.width),
            layout.list.x,
            layout.list.y + (warning_window_row_height() - body_font().line_height) / 2,
            calendar_heading_rgba(),
        );
    }
    let row_look = menu_row_look();
    let rule_look = shell_look().rest(ink(panel_edge_rgba()));
    for row in &layout.rows {
        let begin = scene.solids.len();
        let mut painter = ScenePainter::solids(scene.solids, grid);
        skin::menu_item(
            &mut painter,
            &theme,
            area(row.rectangle),
            &row_look,
            skin::State::REST
                .hovered(row.available && row.rectangle.contains(pointer))
                .selected(row.available && layout.focus.as_deref() == Some(row.item.key.as_str()))
                .disabled(!row.available),
        );
        skin::menu_separator(
            &mut painter,
            &theme,
            area(Rect {
                y: row.rectangle.bottom() - 1,
                height: 1,
                ..row.rectangle
            }),
            &rule_look,
        );
        push_published_icon(scene.solids, grid, row.icon, &row.item, detail);
        if detail.draws_entry_names() {
            push_label(
                scene,
                grid,
                body_font(),
                &fitted_text(
                    body_font(),
                    &tray_overflow_row_name(&row.item),
                    row.title.width,
                ),
                row.title.x,
                row.title.y,
                if row.available {
                    text_rgba()
                } else {
                    panel_disabled_rgba()
                },
            );
            // The program's own description, when it says more than the
            // title, on the second line. Many programs publish the same title
            // for several icons, and this is what tells them apart.
            let tooltip = row.item.tooltip.trim();
            let detail_line = if !row.available {
                ui_static("No longer offered")
            } else if !tooltip.is_empty() && tooltip != row.item.title.trim() {
                tooltip
            } else {
                ""
            };
            if !detail_line.is_empty() {
                push_label(
                    scene,
                    grid,
                    detail_font(),
                    &fitted_text(detail_font(), detail_line, row.detail.width),
                    row.detail.x,
                    row.detail.y,
                    calendar_heading_rgba(),
                );
            }
        }
        if !row.available {
            for element in &mut scene.solids[begin..] {
                for channel in &mut element.rgba {
                    *channel /= 2;
                }
            }
        }
    }
    if let Some((track, thumb)) = layout.scrollbar {
        skin::scrollbar(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(track),
            area(thumb),
            &scrollbar_look(),
            skin::State::REST.pressed(row_scroll_thumb_held(RowScrollView::TrayOverflow)),
        );
    }
}

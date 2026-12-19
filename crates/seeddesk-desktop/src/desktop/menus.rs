use super::*;

// Shared menu panel model used by all shell menus (differing only in items, action type A, and
// anchor corner) so hit-testing always uses the exact laid-out rows that were drawn.

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PanelItem<A> {
    Separator,
    Row {
        action: A,
        label: String,
    },
    /// Toggleable setting row: the checkbox is read-only visual state, not a separate hit target;
    /// clicking anywhere on the row toggles it.
    Check {
        action: A,
        label: String,
        checked: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PanelRow<A> {
    pub(super) rectangle: Rect,
    pub(super) action: A,
    pub(super) label: String,
    pub(super) checked: Option<bool>,
}

/// Everything an open menu draws and answers to. Drawing and hit testing share
/// one layout, so what the panel shows is exactly what it answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MenuPanel<A> {
    pub(super) panel: Rect,
    pub(super) rows: Vec<PanelRow<A>>,
    pub(super) separators: Vec<Rect>,
    pub(super) logical_rows: Vec<PanelRow<A>>,
    pub(super) viewport: PanelViewport,
}

/// Which edge of a panel its items are laid out from, which is also the edge a
/// panel with less room than its whole list keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PanelEdge {
    /// The initial top view of a panel hung from a press.
    Top,
    /// The initial bottom view of a panel resting on a bar.
    Bottom,
}

pub(super) fn menu_item_height<A>(item: &PanelItem<A>) -> i32 {
    match item {
        PanelItem::Separator => shell_metric(|s| s.menu_separator_height),
        PanelItem::Row { .. } | PanelItem::Check { .. } => menu_entry_height(),
    }
}

/// Computes panel width from the widest label plus padding and insets, clamped to [minimum,
/// maximum] so labels are neither needlessly truncated nor stretched across the screen.
pub(super) fn menu_items_width<A>(items: &[PanelItem<A>], minimum: i32, maximum: i32) -> i32 {
    let widest = items
        .iter()
        .filter_map(|item| match item {
            PanelItem::Row { label, .. } => Some(text_width(body_font(), label)),
            // Reserve space for the trailing checkbox column past the label so the box never
            // overlaps the longest label.
            PanelItem::Check { label, .. } => {
                Some(text_width(body_font(), label) + menu_checkbox_gap() + SETTINGS_CHECKBOX)
            }
            PanelItem::Separator => None,
        })
        .max()
        .unwrap_or(0);
    (widest + menu_row_padding() * 2 + menu_row_inset() * 2).clamp(minimum, maximum)
}

pub(super) fn menu_items_height<A>(items: &[PanelItem<A>]) -> i32 {
    menu_padding() * 2 + items.iter().map(menu_item_height).sum::<i32>()
}

/// Pixel geometry shared by all shell panel menus, including uneven dividers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PanelViewport {
    pub(super) content: i32,
    pub(super) extent: i32,
    pub(super) offset: i32,
    pub(super) scrollbar: Option<(Rect, Rect)>,
}

pub(super) const PANEL_SCROLL_GUTTER: i32 = 16;

thread_local! {
    pub(super) static PANEL_OFFSETS: RefCell<Vec<(Rect, f64)>> = const { RefCell::new(Vec::new()) };
    pub(super) static PANEL_SCROLL_DRAG: RefCell<Option<(u32, Rect, f64)>> = const { RefCell::new(None) };
    /// The thumb of a shell view that scrolls by whole rows, while a press
    /// holds it. A reload that forgets it leaves the view where the drag had
    /// got it to.
    pub(super) static ROW_SCROLL_DRAG: RefCell<Option<RowScrollDrag>> = const { RefCell::new(None) };
}

/// A shell view that scrolls by whole rows and draws its own scrollbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowScrollView {
    NotificationDetail,
    TrayOverflow,
    WarningWindow,
}

/// The thumb of one such view being dragged: the button holding it, and how
/// far below the thumb's top edge the press took hold of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RowScrollDrag {
    pub(super) button: u32,
    pub(super) view: RowScrollView,
    pub(super) grip: f64,
}

pub(super) fn row_scroll_drag() -> Option<RowScrollDrag> {
    ROW_SCROLL_DRAG.with(|drag| *drag.borrow())
}

pub(super) fn row_scroll_thumb_held(view: RowScrollView) -> bool {
    row_scroll_drag().is_some_and(|drag| drag.view == view)
}

/// Handles a press on view's scrollbar (track, thumb), returning whether it hit: pressing the thumb
/// starts a drag, while pressing track above/below pages one step via page.
pub(super) fn press_row_scrollbar(
    view: RowScrollView,
    scrollbar: Option<(Rect, Rect)>,
    pointer: Point,
    button: u32,
    page: impl FnOnce(i64),
) -> bool {
    let Some((_, thumb)) = scrollbar.filter(|(track, _)| track.contains(pointer)) else {
        return false;
    };
    if pointer.y < f64::from(thumb.y) {
        page(-1);
    } else if pointer.y >= f64::from(thumb.bottom()) {
        page(1);
    } else {
        ROW_SCROLL_DRAG.with(|drag| {
            *drag.borrow_mut() = Some(RowScrollDrag {
                button,
                view,
                grip: pointer.y - f64::from(thumb.y),
            });
        });
    }
    true
}

/// Updates an active scrollbar thumb drag (returning true if active): follows pointer Y regardless
/// of horizontal drift until release, or ends if the view closes.
pub(super) fn continue_row_scroll_drag(state: &mut DesktopState) -> bool {
    let Some(drag) = row_scroll_drag() else {
        return false;
    };
    let thumb_y = state.pointer.y - drag.grip;
    let standing = match drag.view {
        RowScrollView::NotificationDetail => drag_notification_detail_thumb(state, thumb_y),
        RowScrollView::TrayOverflow => drag_tray_overflow_thumb(state, thumb_y),
        RowScrollView::WarningWindow => drag_warning_window_thumb(state, thumb_y),
    };
    if !standing {
        ROW_SCROLL_DRAG.with(|drag| *drag.borrow_mut() = None);
    }
    standing
}

pub(super) fn end_row_scroll_drag(button: u32) {
    ROW_SCROLL_DRAG.with(|drag| {
        if drag.borrow().is_some_and(|held| held.button == button) {
            *drag.borrow_mut() = None;
        }
    });
}

pub(super) fn reset_panel_scroll() {
    PANEL_OFFSETS.with(|offsets| offsets.borrow_mut().clear());
    PANEL_SCROLL_DRAG.with(|drag| *drag.borrow_mut() = None);
}

pub(super) fn panel_offset(panel: Rect, initial: f64) -> f64 {
    PANEL_OFFSETS.with(|offsets| {
        offsets
            .borrow()
            .iter()
            .find(|(at, _)| *at == panel)
            .map_or_else(
                || {
                    if offsets.borrow().len() == 1 {
                        offsets.borrow()[0].1
                    } else {
                        initial
                    }
                },
                |(_, offset)| *offset,
            )
    })
}

pub(super) fn panel_viewport(
    panel: Rect,
    content: i32,
    edge: PanelEdge,
    offset: Option<f64>,
) -> PanelViewport {
    let extent = (panel.height - menu_padding() * 2).max(1);
    let maximum = (content - extent).max(0);
    let initial = if edge == PanelEdge::Bottom {
        f64::from(maximum)
    } else {
        0.0
    };
    let offset = offset.unwrap_or_else(|| panel_offset(panel, initial));
    let offset = if offset.is_finite() {
        offset.clamp(0.0, f64::from(maximum)).round() as i32
    } else {
        initial as i32
    };
    let scrollbar = (maximum > 0).then(|| {
        let track = Rect {
            x: panel.right() - PANEL_SCROLL_GUTTER + 5,
            y: panel.y + menu_padding(),
            width: 6,
            height: extent,
        };
        let height = (extent * extent / content)
            .max(START_SCROLLBAR_MIN_THUMB)
            .min(extent);
        let thumb = Rect {
            y: track.y + (extent - height) * offset / maximum,
            height,
            ..track
        };
        (track, thumb)
    });
    PanelViewport {
        content,
        extent,
        offset,
        scrollbar,
    }
}

/// Keep the whole logical sequence; only complete visible rows are targets.
pub(super) fn place_menu_items<A: Clone>(
    panel: Rect,
    items: &[PanelItem<A>],
    edge: PanelEdge,
    offset: Option<f64>,
) -> MenuPanel<A> {
    let content = items.iter().map(menu_item_height).sum::<i32>();
    let viewport = panel_viewport(panel, content, edge, offset);
    let gutter = if viewport.scrollbar.is_some() {
        PANEL_SCROLL_GUTTER
    } else {
        0
    };
    let mut pen = panel.y + menu_padding() - viewport.offset;
    let mut logical_rows = Vec::new();
    let mut rows = Vec::new();
    let mut separators = Vec::new();
    for item in items {
        let rectangle = Rect {
            x: panel.x + menu_row_inset(),
            y: pen,
            width: (panel.width - menu_row_inset() * 2 - gutter).max(1),
            height: menu_item_height(item),
        };
        pen += rectangle.height;
        let visible = rectangle.y >= panel.y + menu_padding()
            && rectangle.bottom() <= panel.bottom() - menu_padding();
        let (action, label, checked) = match item {
            PanelItem::Separator => {
                if visible {
                    separators.push(Rect {
                        x: rectangle.x + 9,
                        y: rectangle.y + (rectangle.height - 1) / 2,
                        width: (rectangle.width - 18).max(1),
                        height: 1,
                    });
                }
                continue;
            }
            PanelItem::Row { action, label } => (action, label, None),
            PanelItem::Check {
                action,
                label,
                checked,
            } => (action, label, Some(*checked)),
        };
        let row = PanelRow {
            rectangle,
            action: action.clone(),
            label: label.clone(),
            checked,
        };
        if visible {
            rows.push(row.clone());
        }
        logical_rows.push(row);
    }
    MenuPanel {
        panel,
        rows,
        logical_rows,
        separators,
        viewport,
    }
}

/// The viewport under the pointer owns scrolling before the surface beneath.
pub(super) fn active_panel_viewports(state: &DesktopState) -> Vec<(Rect, PanelViewport)> {
    if let Some((_, layout)) = open_tray_menu(state) {
        return layout
            .panels
            .into_iter()
            .map(|panel| (panel.panel, panel.viewport))
            .collect();
    }
    macro_rules! panel {
        ($open:ident) => {
            if let Some((_, layout)) = $open(state) {
                return vec![(layout.panel, layout.viewport)];
            }
        };
    }
    panel!(open_bar_menu);
    panel!(open_desktop_menu);
    panel!(open_status_menu);
    panel!(open_window_menu);
    if let Some((_, layout)) = open_window_list(state) {
        return vec![(layout.panel, layout.viewport)];
    }
    Vec::new()
}

pub(super) fn set_panel_position(
    state: &mut DesktopState,
    panel: Rect,
    viewport: &PanelViewport,
    offset: f64,
) {
    let offset = if offset.is_finite() {
        offset.clamp(0.0, f64::from((viewport.content - viewport.extent).max(0)))
    } else {
        0.0
    };
    forget_window_menu_layout();
    PANEL_OFFSETS.with(|offsets| {
        let mut offsets = offsets.borrow_mut();
        if let Some((_, old)) = offsets.iter_mut().find(|(at, _)| *at == panel) {
            *old = offset;
        } else {
            offsets.push((panel, offset));
        }
    });
    if let Some((_, layout)) = open_window_menu(state).filter(|(_, layout)| layout.panel == panel) {
        let _ = layout;
        update_generation_state(state, |generation| {
            if let Some(menu) = generation.window_menu.as_mut() {
                menu.scroll = Some(offset.round() as i32);
            }
        });
    }
    if let Some((_, layout)) = open_window_list(state).filter(|(_, layout)| layout.panel == panel) {
        let _ = layout;
        update_generation_state(state, |generation| {
            generation.window_list_scroll = Some(offset.round() as i32)
        });
    }
    if let Some(mut menu) = tray_menu_state() {
        if let Some((_, layout)) = open_tray_menu(state) {
            if let Some(depth) = layout.panels.iter().position(|shown| shown.panel == panel) {
                let path = menu.path[..depth.min(menu.path.len())].to_vec();
                if let Some((_, old)) = menu.offsets.iter_mut().find(|(at, _)| *at == path) {
                    *old = offset;
                } else {
                    menu.offsets.push((path, offset));
                }
                // Deliberate scrolling changes the view immediately. A submenu
                // cannot remain beside an anchor the person scrolled away.
                let shifted = viewport.offset - offset.round() as i32;
                let anchor_visible = menu.path.get(depth).is_none_or(|id| {
                    layout.panels[depth]
                        .logical_rows
                        .iter()
                        .find(|row| row.id == *id)
                        .is_some_and(|row| {
                            row.rectangle.y + shifted >= panel.y + menu_padding()
                                && row.rectangle.bottom() + shifted
                                    <= panel.bottom() - menu_padding()
                        })
                });
                if !anchor_visible {
                    menu.path.truncate(depth);
                }
                TRAY_MENU.with(|open| *open.borrow_mut() = Some(menu));
                reset_tray_menu_presentation();
            }
        }
    }
}

pub(super) fn scroll_panel_menus(state: &mut DesktopState, vertical: f64) -> bool {
    let Some((panel, viewport)) = active_panel_viewports(state)
        .into_iter()
        .rev()
        .find(|(panel, _)| panel.contains(state.pointer))
    else {
        return false;
    };
    if vertical.is_finite() && viewport.scrollbar.is_some() {
        let offset = panel_offset(panel, f64::from(viewport.offset));
        set_panel_position(
            state,
            panel,
            &viewport,
            offset + vertical * 3.0 * f64::from(menu_entry_height()),
        );
    }
    true
}

pub(super) fn panel_scroll_button(state: &mut DesktopState, button: u32) -> bool {
    let Some((panel, viewport)) =
        active_panel_viewports(state)
            .into_iter()
            .rev()
            .find(|(panel, viewport)| {
                viewport.scrollbar.is_some()
                    && panel.contains(state.pointer)
                    && state.pointer.x >= f64::from(panel.right() - PANEL_SCROLL_GUTTER)
            })
    else {
        return false;
    };
    let (track, thumb) = viewport
        .scrollbar
        .expect("an overflowing panel has a scrollbar");
    if button != PRIMARY_POINTER_BUTTON {
        return true;
    }
    if thumb.contains(state.pointer) {
        PANEL_SCROLL_DRAG.with(|drag| {
            *drag.borrow_mut() = Some((button, panel, state.pointer.y - f64::from(thumb.y)))
        });
    } else {
        let direction = if state.pointer.y < f64::from(thumb.y) {
            -1.0
        } else {
            1.0
        };
        set_panel_position(
            state,
            panel,
            &viewport,
            f64::from(viewport.offset) + direction * f64::from(track.height),
        );
    }
    true
}

pub(super) fn continue_panel_scroll_drag(state: &mut DesktopState) -> bool {
    let Some((_, panel, grip)) = PANEL_SCROLL_DRAG.with(|drag| *drag.borrow()) else {
        return false;
    };
    let Some((_, viewport)) = active_panel_viewports(state)
        .into_iter()
        .find(|(at, _)| *at == panel)
    else {
        PANEL_SCROLL_DRAG.with(|drag| *drag.borrow_mut() = None);
        return false;
    };
    let Some((track, thumb)) = viewport.scrollbar else {
        return true;
    };
    let travel = (track.height - thumb.height).max(1);
    let offset = (state.pointer.y - grip - f64::from(track.y)) / f64::from(travel)
        * f64::from((viewport.content - viewport.extent).max(0));
    set_panel_position(state, panel, &viewport, offset);
    true
}

pub(super) fn end_panel_scroll_drag(button: u32) {
    PANEL_SCROLL_DRAG.with(|drag| {
        if drag.borrow().is_some_and(|(held, _, _)| held == button) {
            *drag.borrow_mut() = None;
        }
    });
}

pub(super) fn reveal_panel_rectangle(
    state: &mut DesktopState,
    panel: Rect,
    viewport: &PanelViewport,
    row: Rect,
) {
    let top = panel.y + menu_padding();
    let bottom = panel.bottom() - menu_padding();
    let offset = if row.y < top {
        viewport.offset + row.y - top
    } else if row.bottom() > bottom {
        viewport.offset + row.bottom() - bottom
    } else {
        return;
    };
    set_panel_position(state, panel, viewport, f64::from(offset));
}

pub(super) fn reveal_menu_row<A>(state: &mut DesktopState, layout: &MenuPanel<A>, index: usize) {
    if let Some(row) = layout.logical_rows.get(index) {
        reveal_panel_rectangle(state, layout.panel, &layout.viewport, row.rectangle);
    }
}

/// The ring walks logical actions; its selected rectangle is revealed before
/// drawing or synthesizing the same ordinary press a pointer would make.
pub(super) fn panel_ring_entries(
    state: &DesktopState,
) -> Option<Vec<(Rect, PanelViewport, WidgetNode)>> {
    macro_rules! panel {
        ($open:ident) => {
            if let Some((_, layout)) = $open(state) {
                return Some(
                    layout
                        .logical_rows
                        .iter()
                        .map(|row| {
                            (
                                layout.panel,
                                layout.viewport.clone(),
                                widget_node(
                                    row.label.clone(),
                                    if row.checked.is_some() {
                                        "checkbox_row"
                                    } else {
                                        "menu_item"
                                    },
                                    true,
                                    row.rectangle,
                                    vec![MENU_PANEL_DRAW.source()],
                                ),
                            )
                        })
                        .collect(),
                );
            }
        };
    }
    panel!(open_bar_menu);
    panel!(open_desktop_menu);
    panel!(open_status_menu);
    panel!(open_window_menu);
    if let Some((_, layout)) = open_tray_menu(state) {
        return Some(
            layout
                .panels
                .iter()
                .flat_map(|panel| {
                    panel
                        .logical_rows
                        .iter()
                        .filter(|row| row.enabled)
                        .map(|row| {
                            (
                                panel.panel,
                                panel.viewport.clone(),
                                widget_node(
                                    row.label.clone(),
                                    "menu_item",
                                    true,
                                    row.rectangle,
                                    vec![TRAY_MENU_DRAW.source()],
                                ),
                            )
                        })
                })
                .collect(),
        );
    }
    None
}

pub(super) fn reveal_panel_ring_entry(state: &mut DesktopState, index: usize) {
    if let Some((panel, viewport, node)) =
        panel_ring_entries(state).and_then(|entries| entries.into_iter().nth(index))
    {
        if let Some(bounds) = widget_region_bounds(&node.region) {
            let row = Rect {
                x: bounds.x / SCENE_UNITS_PER_PIXEL,
                y: bounds.y / SCENE_UNITS_PER_PIXEL,
                width: bounds.width / SCENE_UNITS_PER_PIXEL,
                height: bounds.height / SCENE_UNITS_PER_PIXEL,
            };
            reveal_panel_rectangle(state, panel, &viewport, row);
        }
    }
}

pub(super) fn menu_row_at<A>(layout: &MenuPanel<A>, pointer: Point) -> Option<&PanelRow<A>> {
    layout
        .rows
        .iter()
        .find(|row| row.rectangle.contains(pointer))
}

// Window button and multi-window chip context menus. The desktop composes the whole menu: clients
// only declare labels and tags and learn nothing about menu opening, geometry, or other entries.

/// evdev BTN_RIGHT; opens window menus on shell controls only, leaving presses on client windows
/// untouched for application context menus.
pub(super) const CONTEXT_MENU_BUTTON: u32 = 0x111;

/// evdev BTN_MIDDLE; forwarded as-is to the tray item's program.
pub(super) const TRAY_SECONDARY_BUTTON: u32 = 0x112;

/// One window menu's box, sized to the widest label it carries: a name a
/// client chose is not cut to a width nobody picked, and one long name does
/// not stretch the panel across the screen.
pub(super) const WINDOW_MENU_MIN_WIDTH: i32 = 172;
pub(super) const WINDOW_MENU_MAX_WIDTH: i32 = 320;

/// Caps Close-all queues in generation state that crosses the wire per event.
pub(super) const MAX_CHIP_CLOSE_WINDOWS: usize = 512;

/// One close request travels per round trip, so wake at the broker minimum.
pub(super) const CHIP_CLOSE_WAKE_MICROS: u64 = MIN_DESKTOP_WAKE_MICROS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WindowMenuAction {
    /// Client-contributed entry identified by an opaque client tag returned verbatim; picking it
    /// also raises and focuses the window.
    Client {
        tag: u32,
    },
    /// Index into desktop entry Actions, avoiding storing command lines in generation state.
    Application {
        index: usize,
    },
    /// Bring back a window the desktop is withholding, focused and in front.
    Restore,
    Minimize,
    Maximize,
    Unmaximize,
    Fullscreen,
    Unfullscreen,
    /// Send this window and its attached dialogs, staying on this desktop.
    MoveDesktop {
        desktop: usize,
    },
    /// Set the selected family's reference layer without activating it.
    SetKeepAbove {
        enabled: bool,
    },
    /// Share the selected family between the current session's desktops.
    SetAllDesktops {
        enabled: bool,
    },
    SetFloating {
        enabled: bool,
    },
    SetScratchpad {
        enabled: bool,
    },
    /// Make this window the example its program's windows open like, or
    /// forget that rule.
    WindowRule,
    /// Save this window — or its tab group — to start again as it stands
    /// each time a session begins, or forget it.
    StartAutomatically,
    /// Make this window a tab of the one used before it, or take it out of
    /// its group.
    SetTabbed {
        enabled: bool,
    },
    /// Pin this button's program to every bar, running or not.
    Pin,
    /// Take that place back. This is the whole of how a program that is not
    /// running leaves the bar, so every dark button offers it.
    Unpin,
    /// Ask the window's client to close it. The client answers, so a program
    /// with unsaved work may put up its own dialog and stay open.
    Close,
    CameraSmaller,
    CameraLarger,
    /// Bring every window the chip stands for out in front of everything else,
    /// including the ones the desktop is withholding, and leave the one the
    /// chip itself is about on top holding the keyboard.
    RaiseAll,
    MinimizeAll,
    /// Ask every window the chip stands for to close. One ask travels per
    /// round trip, so this leaves the rest queued behind the first — see
    /// [`GenerationState::closing`].
    CloseAll,
    StartAllAutomatically,
}

pub(super) type WindowMenuItem = PanelItem<WindowMenuAction>;
pub(super) type WindowMenuLayout = MenuPanel<WindowMenuAction>;

/// Menu order top-to-bottom: client entries, desktop-entry actions, desktop entries, then Close at
/// bottom. Overflow trims from the top, keeping critical desktop actions intact and Close furthest
/// from accidental clicks.
pub(super) fn window_menu_items(state: &DesktopState, menu: &WindowMenu) -> Vec<WindowMenuItem> {
    let application = menu_target_program(state, &menu.target)
        .as_ref()
        .and_then(program_desktop_entry);
    if menu.whole_chip {
        compose_chip_menu_items(state, &menu.target, application.as_deref())
    } else {
        compose_window_menu_items(state, &menu.target, application.as_deref())
    }
}

/// Multi-window chip menu: disappears once fewer than two windows remain. Omits client and
/// per-window entries (ambiguous across windows; per-window menus are on the chip's row list) while
/// keeping program-level desktop actions.
pub(super) fn compose_chip_menu_items(
    state: &DesktopState,
    target: &BarTarget,
    application: Option<&program::Application>,
) -> Vec<WindowMenuItem> {
    let row = |action, label: &str| WindowMenuItem::Row {
        action,
        label: ui_text(label),
    };
    let Some(entry) = chip_entry(state, target) else {
        return Vec::new();
    };
    if entry.windows.len() < 2 {
        return Vec::new();
    }
    let mut items = application.map_or_else(Vec::new, |application| {
        application
            .actions
            .iter()
            .enumerate()
            .map(|(index, action)| WindowMenuItem::Row {
                action: WindowMenuAction::Application { index },
                label: action.name.clone(),
            })
            .collect::<Vec<_>>()
    });
    if !items.is_empty() {
        items.push(WindowMenuItem::Separator);
    }
    // Unpin is offered unconditionally so stale pins can always be removed; Pin requires a
    // launchable program.
    if let Some(program) = menu_target_program(state, target) {
        if pinned_programs(state).contains(&program) {
            items.push(row(WindowMenuAction::Unpin, UNPIN_LABEL));
        } else if may_pin_another(state) && pinned_program_look(&program).launch.is_some() {
            items.push(row(WindowMenuAction::Pin, PIN_LABEL));
        }
    }
    items.push(row(WindowMenuAction::RaiseAll, RAISE_ALL_LABEL));
    // Putting them all away is offered only while there is something to put
    // away. A program whose every window is already off the screen is asked
    // for the one thing left, which is to bring them back.
    if entry
        .windows
        .iter()
        .any(|window| window_is_shown(state, *window))
    {
        items.push(row(WindowMenuAction::MinimizeAll, MINIMIZE_ALL_LABEL));
    }
    if let Some(checked) = startup_windows_row(state, &entry.windows) {
        items.push(WindowMenuItem::Check {
            action: WindowMenuAction::StartAllAutomatically,
            label: ui_text(START_GROUP_LABEL),
            checked,
        });
    }
    items.push(WindowMenuItem::Separator);
    items.push(row(WindowMenuAction::CloseAll, CLOSE_ALL_LABEL));
    items
}

pub(super) fn chip_entry(state: &DesktopState, target: &BarTarget) -> Option<BarEntry> {
    bar_entries(state)
        .into_iter()
        .find(|entry| entry.stands_for(target))
}

/// Composes a bar button's menu purely from state and a pre-resolved desktop entry, allowing tests
/// to inject synthetic entries without host state.
pub(super) fn compose_window_menu_items(
    state: &DesktopState,
    target: &BarTarget,
    application: Option<&program::Application>,
) -> Vec<WindowMenuItem> {
    let row = |action, label: &str| WindowMenuItem::Row {
        action,
        label: ui_text(label),
    };
    let window = match target {
        BarTarget::Window(window) => {
            let Some(window) = state
                .windows
                .iter()
                .find(|candidate| candidate.id == *window)
            else {
                return Vec::new();
            };
            // The camera inset offers its sizes and closing, and nothing
            // about a window anybody arranges or types into.
            if is_camera_inset(state, window.id) {
                return camera_inset_menu_items(state);
            }
            Some(window)
        }
        BarTarget::Pinned(program) => {
            if !pinned_programs(state).contains(program) {
                return Vec::new();
            }
            None
        }
    };
    let mut items = window.map_or_else(Vec::new, |window| {
        window
            .menu_entries
            .iter()
            .map(|entry| WindowMenuItem::Row {
                action: WindowMenuAction::Client { tag: entry.tag },
                label: entry.label.clone(),
            })
            .collect::<Vec<_>>()
    });
    if let Some(application) = application {
        items.extend(
            application
                .actions
                .iter()
                .enumerate()
                .map(|(index, action)| WindowMenuItem::Row {
                    action: WindowMenuAction::Application { index },
                    label: action.name.clone(),
                }),
        );
    }
    if !items.is_empty() {
        items.push(WindowMenuItem::Separator);
    }
    // A pinned program that is not running still offers its application-wide
    // launches: they are about the program, not a window. Everything below
    // this point is window-scoped except the way to give its bar place back.
    let Some(window) = window else {
        items.push(row(WindowMenuAction::Unpin, UNPIN_LABEL));
        return items;
    };
    // Offer Pin only if the program can be launched (a pinned dark button must be able to start
    // it); always offer Unpin so unlaunchable pins can still be removed.
    if let Some(program) = window_program(window) {
        if pinned_programs(state).contains(&program) {
            items.push(row(WindowMenuAction::Unpin, UNPIN_LABEL));
        } else if may_pin_another(state) && pinned_program_look(&program).launch.is_some() {
            items.push(row(WindowMenuAction::Pin, PIN_LABEL));
        }
    }
    if window.presentation.shown {
        items.push(row(WindowMenuAction::Minimize, "Minimize"));
    } else {
        items.push(row(WindowMenuAction::Restore, "Restore"));
    }
    // Fullscreen windows offer only Leave fullscreen, hiding Maximize and Enter fullscreen.
    if window.presentation.fullscreen {
        items.push(row(WindowMenuAction::Unfullscreen, "Leave fullscreen"));
    } else {
        if window.presentation.maximized {
            items.push(row(WindowMenuAction::Unmaximize, "Unmaximize"));
        } else {
            items.push(row(WindowMenuAction::Maximize, "Maximize"));
        }
        items.push(row(WindowMenuAction::Fullscreen, "Fullscreen"));
    }
    if let Some(settings) = reference_window_settings(state, window.id) {
        items.push(row(
            WindowMenuAction::SetKeepAbove {
                enabled: !settings.keep_above,
            },
            if settings.keep_above {
                "Stop keeping above"
            } else {
                "Keep above other windows"
            },
        ));
        items.push(row(
            WindowMenuAction::SetAllDesktops {
                enabled: !settings.all_desktops,
            },
            if settings.all_desktops {
                "Show only on this desktop"
            } else {
                "Show on all desktops"
            },
        ));
    }
    // On a split desktop, a window in a tile may stand free over the tiles,
    // and one standing free that way may take a tile again.
    if let Some(tiled) = window_floating_offer(state, window.id) {
        items.push(row(
            WindowMenuAction::SetFloating { enabled: tiled },
            if tiled {
                "Float over the tiles"
            } else {
                "Tile again"
            },
        ));
    }
    if !is_dropdown_window(state, window.id)
        && reference_window_settings(state, window.id).is_some()
    {
        let held = in_scratchpad(state, window.id);
        items.push(row(
            WindowMenuAction::SetScratchpad { enabled: !held },
            if held {
                "Take out of the scratchpad"
            } else {
                "Send to the scratchpad"
            },
        ));
    }
    if tab_group_of(state, window.id).is_some() {
        items.push(row(
            WindowMenuAction::SetTabbed { enabled: false },
            "Take out of the tab group",
        ));
    } else if tab_host_for(state, window.id).is_some() {
        items.push(row(
            WindowMenuAction::SetTabbed { enabled: true },
            "Make a tab of the window before",
        ));
    }
    if window_rule_offered(state, window.id) {
        items.push(WindowMenuItem::Check {
            action: WindowMenuAction::WindowRule,
            label: ui_text(WINDOW_RULE_LABEL),
            checked: window_rule_for(state, window.id).is_some(),
        });
    }
    if startup_window_offered(state, window.id) {
        items.push(WindowMenuItem::Check {
            action: WindowMenuAction::StartAutomatically,
            label: ui_text(startup_window_label(state, window.id)),
            checked: startup_window_checked(state, window.id),
        });
    }
    items.push(WindowMenuItem::Separator);
    let own = generation_state(state)
        .desktops
        .windows
        .get(&window.id)
        .filter(|membership| !membership.all_desktops)
        .map(|membership| usize::from(membership.desktop));
    for desktop in 0..desktop_count(state) {
        if Some(desktop) != own {
            items.push(row(
                WindowMenuAction::MoveDesktop { desktop },
                &format!("{} {}", ui_text("Move to desktop"), desktop + 1),
            ));
        }
    }
    items.push(WindowMenuItem::Separator);
    items.push(row(WindowMenuAction::Close, "Close"));
    items
}

/// Own(_) returns None because a broker launch ID may belong to a silent client spawning another
/// program.
pub(super) fn program_desktop_entry(program: &PinnedProgram) -> Option<Rc<program::Application>> {
    match program {
        PinnedProgram::Declared(declared) => declared_program(declared)?.desktop_entry.clone(),
        PinnedProgram::Own(_) => None,
    }
}

pub(super) const PIN_LABEL: &str = "Pin";
pub(super) const UNPIN_LABEL: &str = "Unpin";

pub(super) const RAISE_ALL_LABEL: &str = "Bring all to front";
pub(super) const MINIMIZE_ALL_LABEL: &str = "Minimize all";
pub(super) const CLOSE_ALL_LABEL: &str = "Close all";

pub(super) fn window_menu_layout_for_button(
    output: ShellOutput,
    items: &[WindowMenuItem],
    button: &WindowButton,
) -> Option<WindowMenuLayout> {
    if !output.shows_bar() {
        return None;
    }
    let area = clear_of_bar(output);
    let width =
        menu_items_width(items, WINDOW_MENU_MIN_WIDTH, WINDOW_MENU_MAX_WIDTH).min(area.width);
    let height = menu_items_height(items).min(area.height);
    if height <= menu_padding() * 2 {
        return None;
    }
    let panel = panel_on_bar(
        output,
        width,
        height,
        PanelAlong::Start(output.edge.start(button.rectangle)),
    );
    Some(place_menu_items(
        panel,
        items,
        output.edge.panel_edge(),
        None,
    ))
}

/// Open tray menu state (item, output, submenu path). The live publisher stays authoritative while
/// open panels independently retain their displayed identities and geometry.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct TrayMenu {
    /// Index into `DesktopState::outputs` of the output showing the menu.
    pub(super) output: usize,
    /// The item the menu belongs to, under the name the tray host holds it by.
    pub(super) key: String,
    /// The exact icon/overflow row that opened it. Capacity changes do not
    /// revoke a live registered publisher or move this menu's anchor.
    pub(super) anchor: Rect,
    /// The rows opened to get here, outermost first — each the identifier of a
    /// row that opens a list of its own.
    pub(super) path: Vec<i32>,
    pub(super) offsets: Vec<(Vec<i32>, f64)>,
}

/// The exact action offered by one published row, independent of its index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TrayMenuPress {
    pub(super) key: String,
    pub(super) output: usize,
    pub(super) path: Vec<i32>,
    pub(super) id: i32,
    pub(super) label: String,
    pub(super) checked_kind: bool,
    pub(super) opens: bool,
    pub(super) rectangle: Rect,
}

#[derive(Default)]
struct HeldTrayMenu {
    key: Option<(String, Rect, String, Vec<i32>)>,
    shown: Option<TrayMenuLayout>,
    observed: Option<TrayMenuLayout>,
    stable: seeddesk_ui::stable_list::StableList<TrayMenuLayout>,
}

thread_local! {
    static TRAY_BUTTON_DOWN: Cell<bool> = const { Cell::new(false) };
    static HELD_TRAY_MENU: RefCell<HeldTrayMenu> = RefCell::new(HeldTrayMenu::default());
}

pub(super) fn reset_tray_menu_presentation() {
    HELD_TRAY_MENU.with(|held| *held.borrow_mut() = HeldTrayMenu::default());
    SHELL_BUTTONS.with(|buttons| {
        if matches!(
            buttons.borrow().armed(),
            Some(ShellButtonTarget::TrayMenu(_))
        ) {
            buttons.borrow_mut().cancel();
        }
    });
}

fn current_tray_row<'a>(
    entries: &'a [tray::MenuEntry],
    path: &[i32],
    id: i32,
) -> Option<&'a tray::MenuEntry> {
    let mut entries = entries;
    for parent in path {
        let row = entries
            .iter()
            .find(|row| row.id == *parent && row.enabled && row.submenu && !row.separator)?;
        entries = &row.children;
    }
    entries.iter().find(|row| row.id == id)
}

pub(super) fn tray_press_available(state: &DesktopState, press: &TrayMenuPress) -> bool {
    let Some(menu) = tray_menu_state().filter(|menu| {
        menu.output == press.output && menu.key == press.key && menu.path.starts_with(&press.path)
    }) else {
        return false;
    };
    // Menu authority comes from the live tray item regardless of bar overflow capacity; lock
    // screens and covering tools block all tray presses.
    if tray_is_covered(state) {
        return false;
    }
    tray_items()
        .iter()
        .find(|icon| icon.key == press.key && icon.key == menu.key)
        .and_then(|icon| {
            current_tray_row(&icon.entries, &press.path, press.id).map(|row| {
                row.enabled
                    && !row.separator
                    && row.label == press.label
                    && row.submenu == press.opens
                    && row.checked.is_some() == press.checked_kind
            })
        })
        .unwrap_or(false)
}

pub(super) fn synchronize_tray_menu_layout(
    state: &DesktopState,
    menu: &TrayMenu,
    output: ShellOutput,
    candidate: TrayMenuLayout,
    entries: &[tray::MenuEntry],
) -> TrayMenuLayout {
    let name = state
        .displays
        .get(menu.output)
        .map(|display| display.name.clone())
        .unwrap_or_default();
    let key = (name, output.rectangle, menu.key.clone(), menu.path.clone());
    HELD_TRAY_MENU.with(|held| {
        let mut held = held.borrow_mut();
        if held.key.as_ref() != Some(&key) {
            *held = HeldTrayMenu {
                key: Some(key),
                shown: Some(candidate.clone()),
                observed: Some(candidate.clone()),
                ..HeldTrayMenu::default()
            };
        }
        if TRAY_BUTTON_DOWN.with(Cell::get) {
            held.stable.press(());
        }
        let over = held.shown.as_ref().is_some_and(|layout| {
            layout
                .panels
                .iter()
                .any(|panel| panel.panel.contains(state.pointer))
        });
        if let Some(ready) = held.stable.pointer(over) {
            held.shown = Some(ready);
        }
        if held.observed.as_ref() != Some(&candidate) {
            held.observed = Some(candidate.clone());
            if let Some(ready) = held.stable.offer(candidate) {
                held.shown = Some(ready);
            }
        }
        let shown = held
            .shown
            .as_mut()
            .expect("an open menu has its first layout");
        for (depth, panel) in shown.panels.iter_mut().enumerate() {
            for row in panel.logical_rows.iter_mut().chain(panel.rows.iter_mut()) {
                let live =
                    current_tray_row(entries, &menu.path[..depth.min(menu.path.len())], row.id)
                        .filter(|live| {
                            live.enabled
                                && !live.separator
                                && live.label == row.label
                                && live.submenu == row.opens
                                && live.checked.is_some() == row.checked.is_some()
                        });
                row.enabled &= live.is_some();
                if let Some(live) = live {
                    row.checked = live.checked;
                }
            }
        }
        shown.clone()
    })
}

pub(super) fn hold_tray_menu_layout(
    state: &DesktopState,
    menu: &TrayMenu,
    output: ShellOutput,
    candidate: TrayMenuLayout,
    entries: &[tray::MenuEntry],
) -> TrayMenuLayout {
    let name = state
        .displays
        .get(menu.output)
        .map(|display| display.name.clone())
        .unwrap_or_default();
    let key = (name, output.rectangle, menu.key.clone(), menu.path.clone());
    let mut shown = HELD_TRAY_MENU
        .with(|held| {
            held.borrow()
                .shown
                .clone()
                .filter(|_| held.borrow().key.as_ref() == Some(&key))
        })
        .unwrap_or(candidate);
    for (depth, panel) in shown.panels.iter_mut().enumerate() {
        for row in panel.logical_rows.iter_mut().chain(panel.rows.iter_mut()) {
            let live = current_tray_row(entries, &menu.path[..depth.min(menu.path.len())], row.id)
                .filter(|live| {
                    live.enabled
                        && !live.separator
                        && live.label == row.label
                        && live.submenu == row.opens
                        && live.checked.is_some() == row.checked.is_some()
                });
            row.enabled &= live.is_some();
            if let Some(live) = live {
                row.checked = live.checked;
            }
        }
    }
    shown
}

pub(super) fn tray_menu_button(pressed: bool) {
    TRAY_BUTTON_DOWN.with(|down| down.set(pressed));
    HELD_TRAY_MENU.with(|held| {
        let mut held = held.borrow_mut();
        if pressed {
            held.stable.press(());
        } else {
            held.stable.release();
        }
    });
}

pub(super) fn tray_menu_press_at(state: &DesktopState) -> Option<TrayMenuPress> {
    let menu = tray_menu_state()?;
    let (_, layout) = open_tray_menu(state)?;
    for (depth, panel) in layout.panels.iter().enumerate().rev() {
        let row = panel
            .rows
            .iter()
            .find(|row| row.enabled && row.rectangle.contains(state.pointer));
        if let Some(row) = row {
            return Some(TrayMenuPress {
                key: menu.key,
                output: menu.output,
                path: menu.path[..depth.min(menu.path.len())].to_vec(),
                id: row.id,
                label: row.label.clone(),
                checked_kind: row.checked.is_some(),
                opens: row.opens,
                rectangle: row.rectangle,
            });
        }
    }
    None
}

pub(super) fn dispatch_tray_menu_press(
    state: &mut DesktopState,
    press: TrayMenuPress,
) -> DesktopAction {
    if !tray_press_available(state, &press) {
        return DesktopAction::None;
    }
    if press.opens {
        tray::opening_menu(&press.key, press.id);
        if let Some(mut menu) = tray_menu_state() {
            menu.path = press.path;
            menu.path.push(press.id);
            set_tray_menu(Some(menu));
        }
    } else {
        let action = request_tray_activation(
            state,
            &press.key,
            tray::ActivationAction::Menu { entry: press.id },
        );
        set_tray_menu(None);
        return action;
    }
    DesktopAction::None
}

/// Protocol root ID for tray menus (never drawn).
pub(super) const TRAY_MENU_ROOT: i32 = 0;

pub(super) const TRAY_MENU_MIN_WIDTH: i32 = 160;
pub(super) const TRAY_MENU_MAX_WIDTH: i32 = 320;
/// The gutter down the left of a list holding rows that show a mark, and the
/// room down the right of a list holding rows that open another one.
pub(super) const TRAY_MENU_MARK_WIDTH: i32 = 16;
pub(super) const TRAY_MENU_ARROW_WIDTH: i32 = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TrayMenuRow {
    pub(super) rectangle: Rect,
    /// What the program calls this row, which is what goes back to it.
    pub(super) id: i32,
    pub(super) label: String,
    pub(super) enabled: bool,
    pub(super) checked: Option<bool>,
    /// Whether picking the row opens a list of its own rather than doing
    /// something.
    pub(super) opens: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TrayMenuPanel {
    pub(super) panel: Rect,
    pub(super) rows: Vec<TrayMenuRow>,
    pub(super) separators: Vec<Rect>,
    pub(super) logical_rows: Vec<TrayMenuRow>,
    pub(super) viewport: PanelViewport,
}

/// Everything an open tray menu draws and answers to, outermost panel first.
/// Drawing and hit testing share one layout, so what stands on the screen is
/// exactly what answers a press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TrayMenuLayout {
    pub(super) panels: Vec<TrayMenuPanel>,
}

pub(super) fn tray_menu_row_height(entry: &tray::MenuEntry) -> i32 {
    if entry.separator {
        shell_metric(|s| s.menu_separator_height)
    } else {
        menu_entry_height()
    }
}

/// How wide one list's panel is: enough for its longest label, plus the gutter
/// for marks and the room for arrows if any of its rows carry them, held
/// between the two widths a menu panel may have.
pub(super) fn tray_menu_panel_width(entries: &[tray::MenuEntry]) -> i32 {
    let widest = entries
        .iter()
        .filter(|entry| !entry.separator)
        .map(|entry| text_width(body_font(), &entry.label))
        .max()
        .unwrap_or(0);
    let marks = if entries.iter().any(|entry| entry.checked.is_some()) {
        TRAY_MENU_MARK_WIDTH
    } else {
        0
    };
    let arrows = if entries.iter().any(|entry| entry.submenu) {
        TRAY_MENU_ARROW_WIDTH
    } else {
        0
    };
    (widest + marks + arrows + menu_row_padding() * 2)
        .clamp(TRAY_MENU_MIN_WIDTH, TRAY_MENU_MAX_WIDTH)
}

/// The lists an open menu is showing, outermost first: the item's own, then the
/// one each opened row leads to, stopping at the first row of the path the
/// program no longer offers.
pub(super) fn tray_menu_lists<'a>(
    entries: &'a [tray::MenuEntry],
    path: &[i32],
) -> Vec<(&'a [tray::MenuEntry], Option<i32>)> {
    let mut lists = vec![(entries, None)];
    let mut current = entries;
    for id in path {
        let Some(entry) = current
            .iter()
            .find(|entry| entry.id == *id && entry.submenu)
        else {
            break;
        };
        current = &entry.children;
        lists.push((current, Some(*id)));
    }
    lists
}

/// Computes tray menu geometry: root panel rests on the bar end-aligned to its icon (so it will not
/// grow off-screen past the bar end), and submenus open beside their parent row on whichever side
/// has room.
pub(super) fn tray_menu_layout(
    output: ShellOutput,
    item: Rect,
    entries: &[tray::MenuEntry],
    path: &[i32],
) -> Option<TrayMenuLayout> {
    let area = clear_of_bar(output);
    let mut panels: Vec<TrayMenuPanel> = Vec::new();
    // What the next panel hangs from: the row that opened it, in the panel
    // that holds it. Nothing for the first list, which hangs from the icon.
    let mut hangs_from: Option<(Rect, Rect)> = None;
    for (rows, _) in tray_menu_lists(entries, path) {
        let width = tray_menu_panel_width(rows).min(area.width);
        let full_height = menu_padding() * 2
            + rows
                .iter()
                .map(tray_menu_row_height)
                .sum::<i32>()
                .max(menu_entry_height());
        let height = full_height.min(area.height);
        if height <= menu_padding() * 2 {
            break;
        }
        let panel = match hangs_from {
            // Submenus open beside the parent panel toward the menu's growth side (left, or right
            // from a left-edge bar), flipping if the screen edge is reached, with rows aligned to
            // the opening row.
            Some((parent, row)) => {
                let left = parent.x - width;
                let right = parent.right();
                let x = if output.edge == BarEdge::Left {
                    if right + width <= area.right() {
                        right
                    } else {
                        left.max(area.x)
                    }
                } else if left >= area.x {
                    left
                } else {
                    right.min((area.right() - width).max(area.x))
                };
                Rect {
                    x,
                    y: (row.y - menu_padding()).clamp(area.y, area.bottom() - height),
                    width,
                    height,
                }
            }
            None => panel_on_bar(
                output,
                width,
                height,
                PanelAlong::End(output.edge.end(item)),
            ),
        };
        let placed = place_tray_menu_rows(panel, rows, output.edge.panel_edge());
        // A path leading through a row this panel had no room for leads
        // nowhere: the list it opens has nothing to stand beside.
        hangs_from = path.get(panels.len()).and_then(|opened| {
            placed
                .rows
                .iter()
                .find(|row| row.id == *opened)
                .map(|row| (panel, row.rectangle))
        });
        panels.push(placed);
        if hangs_from.is_none() {
            break;
        }
    }
    (!panels.is_empty()).then_some(TrayMenuLayout { panels })
}

/// Places one list's rows inside the panel showing them: a panel with less
/// room than the list needs keeps the rows nearest the bar, which are the ones
/// nearest the pointer that opened it.
pub(super) fn place_tray_menu_rows(
    panel: Rect,
    entries: &[tray::MenuEntry],
    edge: PanelEdge,
) -> TrayMenuPanel {
    let viewport = panel_viewport(
        panel,
        entries.iter().map(tray_menu_row_height).sum(),
        edge,
        None,
    );
    let gutter = if viewport.scrollbar.is_some() {
        PANEL_SCROLL_GUTTER
    } else {
        0
    };
    let mut pen = panel.y + menu_padding() - viewport.offset;
    let mut rows = Vec::new();
    let mut logical_rows = Vec::new();
    let mut separators = Vec::new();
    for entry in entries {
        let rectangle = Rect {
            x: panel.x + 1,
            y: pen,
            width: (panel.width - 2 - gutter).max(1),
            height: tray_menu_row_height(entry),
        };
        pen += rectangle.height;
        let visible = rectangle.y >= panel.y + menu_padding()
            && rectangle.bottom() <= panel.bottom() - menu_padding();
        if entry.separator {
            if visible {
                separators.push(Rect {
                    x: rectangle.x + 9,
                    y: rectangle.y + (rectangle.height - 1) / 2,
                    width: (rectangle.width - 18).max(1),
                    height: 1,
                });
            }
            continue;
        }
        let row = TrayMenuRow {
            rectangle,
            id: entry.id,
            label: entry.label.clone(),
            enabled: entry.enabled,
            checked: entry.checked,
            opens: entry.submenu,
        };
        if visible {
            rows.push(row.clone());
        }
        logical_rows.push(row);
    }
    TrayMenuPanel {
        panel,
        rows,
        logical_rows,
        separators,
        viewport,
    }
}

pub(super) const UNNAMED_WINDOW_LABEL: &str = "Application";

// A window's `client_app_id` identifies the program (preferred for naming and icons even when
// launched from another app like a terminal); the broker's launch `application_id` is read only
// when the client declared nothing.

/// Maps SeedDesk-bundled programs (which lack installed `.desktop` entries) from declared window
/// identity to [`OWN_APPLICATIONS`], keeping one name, icon, and launch path for both open and
/// pinned items.
pub(super) const OWN_PROGRAMS: &[(&str, &str)] = &[(MUTATOR_CLIENT_APP_ID, MUTATOR_APPLICATION_ID)];

pub(super) fn own_application(application_id: &str) -> Option<&'static OwnApplication> {
    OWN_APPLICATIONS
        .iter()
        .find(|application| application.application_id == application_id)
}

pub(super) fn own_declared_application(declared: &str) -> Option<&'static OwnApplication> {
    OWN_PROGRAMS
        .iter()
        .find(|(known, _)| *known == declared)
        .and_then(|(_, application_id)| own_application(application_id))
}

/// Caps desktop-entry/icon filesystem lookups per generation against clients renaming every frame.
pub(super) const MAX_RESOLVED_PROGRAMS: usize = 256;

/// Logical pixel size used when probing whether a theme icon exists; aimed at the small end of
/// theme sizes because the shell draws small marks.
pub(super) const PICTURE_PROBE_SIZE: u32 = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WindowMark {
    /// A drawing of this generation's own: for the programs SeedDesk ships,
    /// and for every program the system holds no picture of.
    Art(WindowIcon),
    /// System-installed icon-theme name resolved to local files; never uses client-supplied pixel
    /// data.
    Picture(Rc<str>),
    /// Exact owned catalog row; only a validated worker cache supplies pixels.
    Owned { desktop_id: Rc<str>, icon: Rc<str> },
    /// PNG bytes carried by one repository-native app's active catalog entry.
    /// The identifier keys the scaled-picture cache; the bytes themselves are
    /// immutable data supplied by the catalog selected for this state.
    Embedded { id: Rc<str>, png: Rc<[u8]> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum WindowIcon {
    Terminal,
    /// A double helix with one rung slipped out of line: the Mutator is where
    /// this desktop is grown into one that differs from it.
    Mutator,
    /// The fallback every program with no mark of its own wears: a plain
    /// application window, drawn from the same outline the terminal is.
    Plain,
}

/// The mark a window of one of this generation's own launches wears when its
/// client declared no identity at all. A launch left out here wears
/// [`WindowIcon::Plain`].
pub(super) const WINDOW_ICONS: &[(&str, WindowIcon)] = &[
    #[cfg(test)]
    (TERMINAL_APPLICATION_ID, WindowIcon::Terminal),
    (MUTATOR_APPLICATION_ID, WindowIcon::Mutator),
];

/// What one declared identity turned out to be, worked out once and kept for
/// as long as this generation runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DeclaredProgram {
    pub(super) label: Rc<str>,
    /// True if resolved from a known entry; false if fallback-formatted from the raw ID.
    pub(super) named: bool,
    pub(super) mark: WindowMark,
    /// Installed desktop entry for static bar-menu actions, stored in this bounded table so
    /// self-renaming clients cannot create an unbounded second filesystem-lookup cache.
    pub(super) desktop_entry: Option<Rc<program::Application>>,
    /// How the program would be started again, for a bar that is keeping its
    /// place while nothing of it runs. `None` for a program this machine holds
    /// no way of starting, which is what makes such a program unpinnable.
    pub(super) launch: Option<ProgramLaunch>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ProgramLaunch {
    Own(&'static OwnApplication),
    Catalog(Rc<CatalogApplication>),
    Entry(Rc<program::Application>),
}

/// Caps scene rectangles per icon so multi-bar high-DPI scenes do not exhaust the budget and drop
/// labels.
pub(super) const MAX_PICTURE_ELEMENTS: usize = 1024;

/// Pre-computed scene rectangles (`runs`) cached instead of raw pixels because bars recompose on
/// every pointer motion and re-walking icon pixels per chip per frame would repeat invariant work.
#[derive(Debug)]
pub(super) struct ProgramPicture {
    /// Every rectangle of the picture, relative to its own top left.
    pub(super) runs: Vec<(Rect, [u8; 4])>,
    /// Square edge length in device pixels.
    pub(super) size: u32,
    /// Lazily rasterized premultiplied image to avoid repainting hundreds of runs on hover.
    pub(super) image: OnceCell<Option<Arc<RasterImage>>>,
}

impl ProgramPicture {
    /// This picture as one image, or `None` when the protocol's raster bounds
    /// cannot hold it — in which case the runs remain the way to draw it.
    pub(super) fn image(&self) -> Option<&Arc<RasterImage>> {
        self.image
            .get_or_init(|| {
                let size = self.size;
                let edge = usize::try_from(size).ok()?;
                let pixel_count = edge.checked_mul(edge)?;
                if pixel_count == 0
                    || pixel_count > MAX_RASTER_IMAGE_PIXELS
                    || size > MAX_RASTER_IMAGE_EXTENT
                {
                    return None;
                }
                // Runs partition the image disjointly, so direct pixel writes are correct without
                // blending.
                let mut pixels = vec![0_u8; pixel_count.checked_mul(4)?];
                for (rectangle, colour) in &self.runs {
                    for row in rectangle.y.max(0)..rectangle.bottom().min(size as i32) {
                        for column in rectangle.x.max(0)..rectangle.right().min(size as i32) {
                            let offset = (row as usize * edge + column as usize) * 4;
                            pixels[offset..offset + 4].copy_from_slice(colour);
                        }
                    }
                }
                let id = raster_image_identity(size, size, &pixels);
                Some(Arc::new(RasterImage {
                    id,
                    width: size,
                    height: size,
                    pixels: Arc::from(pixels),
                }))
            })
            .as_ref()
    }
}

/// Negative-caches unreadable icons (`None`) and keys by `(icon_name, device_size)` because bar
/// chips, the switcher, and differently scaled displays request different sizes.
pub(super) type PictureCache = HashMap<(Rc<str>, u32), Option<Rc<ProgramPicture>>>;
pub(super) type EmbeddedPictureCache = HashMap<(Rc<str>, u32), Option<Rc<ProgramPicture>>>;

thread_local! {
    /// One answer per identity ever declared, and one fitted picture per
    /// program and size drawn. Both are worth keeping because both are read
    /// while a bar is composed and paid for in the filesystem.
    pub(super) static DECLARED_PROGRAMS: RefCell<HashMap<String, Rc<DeclaredProgram>>> =
        RefCell::new(HashMap::new());
    #[cfg(test)]
    static DECLARED_PICTURE_PROBES: Cell<usize> = const { Cell::new(0) };
    pub(super) static PROGRAM_PICTURES: RefCell<PictureCache> = RefCell::new(HashMap::new());
    pub(super) static EMBEDDED_PROGRAM_PICTURES: RefCell<EmbeddedPictureCache> =
        RefCell::new(HashMap::new());
}

pub(super) fn declared_program(declared: &str) -> Option<Rc<DeclaredProgram>> {
    let declared = declared.trim();
    if declared.is_empty() {
        return None;
    }
    DECLARED_PROGRAM_REVISION.with(|held| {
        let current = program::catalog_revision();
        if held.replace(current) != current {
            DECLARED_PROGRAMS.with(|programs| programs.borrow_mut().clear());
        }
    });
    let (known, full) = DECLARED_PROGRAMS.with(|table| {
        let table = table.borrow();
        (
            table.get(declared).cloned(),
            table.len() >= MAX_RESOLVED_PROGRAMS,
        )
    });
    if let Some(known) = known {
        return Some(known);
    }
    let resolved = Rc::new(resolve_declared_program(declared, !full));
    if !full && !program::resolution_pending(declared) {
        DECLARED_PROGRAMS.with(|table| {
            table
                .borrow_mut()
                .insert(declared.to_owned(), Rc::clone(&resolved))
        });
    }
    Some(resolved)
}

/// Resolves `declared` in order: SeedDesk bundled apps, system lookup (when `consult_system`), then
/// raw identity. `consult_system` becomes false after [`MAX_RESOLVED_PROGRAMS`] lookups, omitting
/// system name, icon, launch, and actions.
pub(super) fn resolve_declared_program(declared: &str, consult_system: bool) -> DeclaredProgram {
    resolve_declared_program_with(declared, consult_system, |name| {
        #[cfg(test)]
        DECLARED_PICTURE_PROBES.with(|count| count.set(count.get() + 1));
        icon::find_icon(name, Some(&program::icon_search_path()), PICTURE_PROBE_SIZE).is_some()
    })
}

#[cfg(test)]
pub(crate) fn declared_picture_probe_count() -> usize {
    DECLARED_PICTURE_PROBES.with(Cell::get)
}

#[cfg(test)]
pub(crate) fn declared_identity_for_test(identity: &str) -> (bool, usize, bool) {
    let answer = declared_program(identity).expect("a nonempty fixture identity");
    (
        answer.named,
        Rc::as_ptr(&answer) as usize,
        DECLARED_PROGRAMS.with(|held| held.borrow().contains_key(identity)),
    )
}

pub(super) fn resolve_declared_program_with(
    declared: &str,
    consult_system: bool,
    mut picture_exists: impl FnMut(&str) -> bool,
) -> DeclaredProgram {
    if let Some(application) = own_declared_application(declared) {
        return DeclaredProgram {
            label: Rc::from(ui_static(application.label)),
            named: true,
            mark: WindowMark::Art(application.mark),
            desktop_entry: None,
            launch: Some(ProgramLaunch::Own(application)),
        };
    }
    if let Some(application) = catalog_applications()
        .iter()
        .find(|application| application.id == declared)
        .cloned()
        .map(Rc::new)
    {
        return DeclaredProgram {
            label: Rc::from(catalog_title(&application)),
            named: true,
            mark: catalog_window_mark(&application),
            desktop_entry: None,
            launch: Some(ProgramLaunch::Catalog(application)),
        };
    }
    if !consult_system {
        return DeclaredProgram {
            label: Rc::from(program::readable_name(declared).as_str()),
            named: false,
            mark: WindowMark::Art(WindowIcon::Plain),
            desktop_entry: None,
            launch: None,
        };
    }
    let described = program::describe(declared);
    if program::resolution_pending(declared) {
        return DeclaredProgram {
            label: Rc::from(described.name.as_str()),
            named: false,
            mark: WindowMark::Art(WindowIcon::Plain),
            desktop_entry: None,
            launch: None,
        };
    }
    let mark = described
        .icon_names
        .iter()
        .find(|name| picture_exists(name))
        .map_or(WindowMark::Art(WindowIcon::Plain), |name| {
            WindowMark::Picture(Rc::from(name.as_str()))
        });
    let desktop_entry = program::launch_recipe(declared);
    DeclaredProgram {
        label: Rc::from(described.name.as_str()),
        named: described.named,
        mark,
        launch: desktop_entry.clone().map(ProgramLaunch::Entry),
        desktop_entry,
    }
}

pub(super) fn catalog_window_mark(application: &CatalogApplication) -> WindowMark {
    if application.icon_png.is_empty() {
        if application.id == SEEDTERM_APPLICATION_ID {
            WindowMark::Art(WindowIcon::Terminal)
        } else {
            WindowMark::Art(WindowIcon::Plain)
        }
    } else {
        WindowMark::Embedded {
            id: Rc::from(application.id.as_str()),
            png: Rc::from(application.icon_png.as_slice()),
        }
    }
}

pub(super) fn program_picture(name: &Rc<str>, size: u32) -> Option<Rc<ProgramPicture>> {
    let key = (Rc::clone(name), size);
    if let Some(held) = PROGRAM_PICTURES.with(|cache| cache.borrow().get(&key).cloned()) {
        return held;
    }
    let built = build_program_picture(name, size);
    PROGRAM_PICTURES.with(|cache| cache.borrow_mut().insert(key, built.clone()));
    built
}

pub(super) fn build_program_picture(name: &str, size: u32) -> Option<Rc<ProgramPicture>> {
    Some(Rc::new(fitted_picture(
        &icon::load_named(name, Some(&program::icon_search_path()), size)?,
        size,
    )?))
}

pub(super) fn embedded_program_picture(
    id: &Rc<str>,
    png: &Rc<[u8]>,
    size: u32,
) -> Option<Rc<ProgramPicture>> {
    let key = (Rc::clone(id), size);
    if let Some(held) = EMBEDDED_PROGRAM_PICTURES.with(|cache| cache.borrow().get(&key).cloned()) {
        return held;
    }
    let built = icon::decode_png(png)
        .ok()
        .and_then(|bitmap| fitted_picture(&bitmap, size).map(Rc::new));
    EMBEDDED_PROGRAM_PICTURES.with(|cache| cache.borrow_mut().insert(key, built.clone()));
    built
}

pub(super) fn mark_picture(mark: &WindowMark, size: u32) -> Option<Rc<ProgramPicture>> {
    match mark {
        WindowMark::Picture(name) => program_picture(name, size),
        WindowMark::Embedded { id, png } => embedded_program_picture(id, png, size),
        WindowMark::Owned { desktop_id, icon } => {
            super::dynamic_launcher_service::owned_icon_picture(desktop_id, icon, size)
        }
        WindowMark::Art(_) => None,
    }
}

/// One picture laid out at the largest square within [`MAX_PICTURE_ELEMENTS`],
/// starting from the one that asked for it, or nothing when even the smaller
/// square costs more than a mark may.
pub(super) fn fitted_picture(source: &icon::Bitmap, size: u32) -> Option<ProgramPicture> {
    for size in [size, size * 2 / 3] {
        if size == 0 {
            continue;
        }
        let runs = picture_runs(&source.fitted(size));
        if runs.is_empty() {
            // Check runs rather than alpha: sub-threshold pixels paint nothing at any size.
            return None;
        }
        if runs.len() <= MAX_PICTURE_ELEMENTS {
            return Some(ProgramPicture {
                runs,
                size,
                image: OnceCell::new(),
            });
        }
    }
    None
}

/// Prefers known program names; for unrecognized `client_app_id`s (e.g. numeric IDs from
/// compatibility-layer games or Java toolkit classes), uses the window's title once set, falling
/// back to formatted `client_app_id` then [`UNNAMED_WINDOW_LABEL`].
pub(super) fn window_label(window: &DesktopWindow) -> Rc<str> {
    let guessed = match declared_program(&window.client_app_id) {
        Some(program) if program.named => return Rc::clone(&program.label),
        Some(program) => Some(program),
        None => {
            if let Some(launched) = launched_label(window) {
                return Rc::from(launched);
            }
            None
        }
    };
    let title = window.title.trim();
    if !title.is_empty() {
        return Rc::from(title);
    }
    match guessed {
        Some(program) => Rc::clone(&program.label),
        None => Rc::from(UNNAMED_WINDOW_LABEL),
    }
}

pub(super) fn window_mark(window: &DesktopWindow) -> WindowMark {
    match declared_program(&window.client_app_id) {
        Some(program) => program.mark.clone(),
        None => WindowMark::Art(launched_icon(window)),
    }
}

/// Returns the launcher label for [`OWN_APPLICATIONS`] when a silent client lacks `client_app_id`,
/// returning `None` for external launches so the window's own title names it.
pub(super) fn launched_label(window: &DesktopWindow) -> Option<&'static str> {
    let application_id = window.application_id.as_deref()?;
    own_application(application_id).map(|application| application.label)
}

pub(super) fn launched_icon(window: &DesktopWindow) -> WindowIcon {
    let Some(application_id) = window.application_id.as_deref() else {
        return WindowIcon::Plain;
    };
    WINDOW_ICONS
        .iter()
        .find_map(|(known, icon)| (*known == application_id).then_some(*icon))
        .unwrap_or(WindowIcon::Plain)
}

// Pinned programs outlive windows and match by the same identity order as buttons: `client_app_id`
// first, then launch `application_id` for silent clients.

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum PinnedProgram {
    Declared(String),
    /// One of this generation's own applications, for a program whose windows
    /// declare no identity at all.
    Own(String),
}

/// Untagged so Window(u64) deserializes identically to the legacy bare ID across generation
/// reloads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum BarTarget {
    Window(u64),
    Pinned(PinnedProgram),
}

/// Identifies a window's program (`client_app_id` first, then launch identity) without checking
/// launchability, so a program uninstalled mid-session still owns its open windows.
pub(super) fn window_program(window: &DesktopWindow) -> Option<PinnedProgram> {
    let declared = window.client_app_id.trim();
    if !declared.is_empty() {
        return Some(PinnedProgram::Declared(declared.to_owned()));
    }
    let application_id = window.application_id.as_deref()?;
    own_application(application_id).map(|_| PinnedProgram::Own(application_id.to_owned()))
}

/// Visuals and launch action for an idle pinned program; if uninstalled mid-session, it retains
/// `label` and `mark` with `launch: None` so pressing it is a no-op.
pub(super) struct PinnedLook {
    pub(super) label: Rc<str>,
    pub(super) mark: WindowMark,
    pub(super) launch: Option<ProgramLaunch>,
}

pub(super) fn pinned_program_look(program: &PinnedProgram) -> PinnedLook {
    let unknown = || PinnedLook {
        label: Rc::from(UNNAMED_WINDOW_LABEL),
        mark: WindowMark::Art(WindowIcon::Plain),
        launch: None,
    };
    match program {
        PinnedProgram::Declared(declared) => match declared_program(declared) {
            Some(resolved) => PinnedLook {
                label: Rc::clone(&resolved.label),
                mark: resolved.mark.clone(),
                launch: resolved.launch.clone(),
            },
            None => unknown(),
        },
        PinnedProgram::Own(application_id) => match own_application(application_id) {
            Some(application) => PinnedLook {
                label: Rc::from(ui_static(application.label)),
                mark: WindowMark::Art(application.mark),
                launch: Some(ProgramLaunch::Own(application)),
            },
            None => unknown(),
        },
    }
}

/// Bounds pinned list size so serialized durable state stays within broker limits.
pub(super) const MAX_PINNED_PROGRAMS: usize = 128;

pub(super) fn pinned_programs(state: &DesktopState) -> Vec<PinnedProgram> {
    persistent_state(state).pinned.clone()
}

pub(super) fn full_window_buttons(state: &DesktopState) -> bool {
    persistent_state(state).full_window_buttons
}

/// Whether one more program may be pinned. A bar already holding
/// [`MAX_PINNED_PROGRAMS`] offers no more, rather than offering an entry that
/// would do nothing.
pub(super) fn may_pin_another(state: &DesktopState) -> bool {
    pinned_programs(state).len() < MAX_PINNED_PROGRAMS
}

/// Pins one program to the strip, at the right-hand end of the pins that are
/// already there. Pinning what is already pinned changes nothing, including
/// where it stands.
pub(super) fn pin_program(state: &mut DesktopState, program: PinnedProgram) {
    if !may_pin_another(state) || pinned_programs(state).contains(&program) {
        return;
    }
    update_persistent_state(state, |persistent| persistent.pinned.push(program));
    reset_bar_projections();
}

pub(super) fn unpin_program(state: &mut DesktopState, program: &PinnedProgram) {
    if !pinned_programs(state).contains(program) {
        return;
    }
    update_persistent_state(state, |persistent| {
        persistent.pinned.retain(|pinned| pinned != program)
    });
    reset_bar_projections();
}

/// Starts a pinned program on `output` (the screen whose bar was clicked, matching menu launches).
pub(super) fn launch_pinned_program(
    state: &mut DesktopState,
    program: &PinnedProgram,
    output: ShellOutput,
) -> DesktopAction {
    match pinned_program_look(program).launch {
        Some(ProgramLaunch::Own(application)) => launch_registered_application(
            application.application_id,
            centered_in_work_area(output, application.width, application.height),
        ),
        Some(ProgramLaunch::Catalog(application)) => {
            launch_catalog_application(&application, output)
        }
        Some(ProgramLaunch::Entry(application)) => {
            launch_desktop_entry(state, &application, output)
        }
        None => DesktopAction::None,
    }
}

/// Font atlas has no ellipsis glyph, so truncation uses ASCII periods.
pub(super) use seeddesk_shell_paint::raster::LABEL_CUT_MARK;

/// Returns `text` or its longest fitting prefix with `LABEL_CUT_MARK`; returns empty when even one
/// marked character cannot fit so narrow buttons stay blank rather than overflowing.
pub(super) fn fitted_text(font: ShellFont, text: &str, width: i32) -> String {
    if text_width(font, text) <= width {
        return text.to_owned();
    }
    let end = seeddesk_ui::text_layout::fitting_prefix(text, width as f32, |prefix| {
        text_width(font, &format!("{prefix}{LABEL_CUT_MARK}")) as f32
    });
    if end == 0 {
        String::new()
    } else {
        let fitted = format!("{}{LABEL_CUT_MARK}", &text[..end]);
        shown_text::note_shortened(&fitted, text);
        fitted
    }
}

/// Wraps `text` across up to `lines` of `width` (cutting the last with the mark if truncated),
/// breaking on whitespace or whole graphemes via bounded exponential width probes to avoid shaping
/// every prefix.
pub(super) fn wrapped_text(font: ShellFont, text: &str, width: i32, lines: usize) -> Vec<String> {
    let rows: Vec<String> = shell_text_rows(font, text, width, lines)
        .iter()
        .map(|row| {
            if row.marked {
                let shown = format!("{}{LABEL_CUT_MARK}", &text[row.source.clone()]);
                shown_text::note_shortened(&shown, &text[row.source.start..]);
                shown
            } else {
                text[row.source.clone()].to_owned()
            }
        })
        .collect();
    shown_text::note_wrapped(text, &rows);
    rows
}

/// Wraps prose at word boundaries over up to `lines`, cutting the last line with the mark only if
/// remaining words genuinely exceed the line budget.
pub(super) fn wrapped_words(font: ShellFont, text: &str, width: i32, lines: usize) -> Vec<String> {
    if lines == 0 || width <= 0 {
        return Vec::new();
    }
    let words = text.split_whitespace().collect::<Vec<_>>();
    let mut wrapped = Vec::new();
    let mut next = 0;
    while next < words.len() && wrapped.len() < lines {
        if wrapped.len() + 1 == lines {
            let last = fitted_text(font, &words[next..].join(" "), width);
            if !last.is_empty() {
                wrapped.push(last);
            }
            break;
        }
        let mut line = String::new();
        while next < words.len() {
            let candidate = if line.is_empty() {
                words[next].to_owned()
            } else {
                format!("{line} {}", words[next])
            };
            if text_width(font, &candidate) > width {
                break;
            }
            line = candidate;
            next += 1;
        }
        if line.is_empty() {
            let cut = fitted_text(font, words[next], width);
            if !cut.is_empty() {
                wrapped.push(cut);
            }
            next += 1;
            continue;
        }
        wrapped.push(line);
    }
    shown_text::note_wrapped(text, &wrapped);
    wrapped
}

struct HeldWindowLayout<Key, Layout> {
    key: Key,
    shown: Layout,
    stable: seeddesk_ui::stable_list::StableList<Layout>,
}
#[derive(Clone)]
struct WindowMenuProjection {
    layout: WindowMenuLayout,
    actions: Vec<program::ApplicationAction>,
}
type HeldWindowMenuLayout = HeldWindowLayout<(WindowMenu, Rect, i32), WindowMenuProjection>;

thread_local! {
    static DECLARED_PROGRAM_REVISION: Cell<u64> = const { Cell::new(0) };
    static WINDOW_METADATA_PRESS: Cell<bool> = const { Cell::new(false) };
    static WINDOW_MENU_LAYOUT: RefCell<Option<HeldWindowMenuLayout>> = const { RefCell::new(None) };

}
fn hold_window_layout<K: PartialEq, L: Clone>(
    held: &mut Option<HeldWindowLayout<K, L>>,
    key: K,
    candidate: L,
    over: impl FnOnce(&L) -> bool,
) -> L {
    if held.as_ref().is_none_or(|held| held.key != key) {
        *held = Some(HeldWindowLayout {
            key,
            shown: candidate.clone(),
            stable: seeddesk_ui::stable_list::StableList::default(),
        });
    }
    let held = held.as_mut().unwrap();
    if WINDOW_METADATA_PRESS.with(Cell::get) {
        held.stable.press(());
    } else {
        held.stable.release();
    }
    if let Some(update) = held.stable.pointer(over(&held.shown)) {
        held.shown = update;
    }
    if let Some(update) = held.stable.offer(candidate) {
        held.shown = update;
    }
    held.shown.clone()
}
pub(super) fn synchronize_window_menu_layout(
    state: &DesktopState,
    menu: WindowMenu,
    layout: WindowMenuLayout,
) -> WindowMenuLayout {
    let actions = menu_target_program(state, &menu.target)
        .as_ref()
        .and_then(program_desktop_entry)
        .map_or_else(Vec::new, |application| application.actions.clone());
    WINDOW_MENU_LAYOUT.with(|held| {
        hold_window_layout(
            &mut held.borrow_mut(),
            (
                menu.clone(),
                shell_outputs(state)[menu.output].rectangle,
                menu_entry_height(),
            ),
            WindowMenuProjection { layout, actions },
            |shown| shown.layout.panel.contains(state.pointer),
        )
        .layout
    })
}
/// Probes read the held presentation without changing real-pointer protection.
pub(super) fn hold_window_menu_layout(
    state: &DesktopState,
    menu: WindowMenu,
    layout: WindowMenuLayout,
) -> WindowMenuLayout {
    let rectangle = shell_outputs(state)[menu.output].rectangle;
    let key = (menu, rectangle, menu_entry_height());
    WINDOW_MENU_LAYOUT.with(|held| {
        held.borrow()
            .as_ref()
            .filter(|held| held.key == key)
            .map_or(layout, |held| held.shown.layout.clone())
    })
}
pub(super) fn held_window_menu_action(
    menu: &WindowMenu,
    index: usize,
) -> Option<program::ApplicationAction> {
    WINDOW_MENU_LAYOUT.with(|held| {
        held.borrow()
            .as_ref()
            .filter(|held| held.key.0 == *menu)
            .and_then(|held| held.shown.actions.get(index).cloned())
    })
}
pub(super) fn forget_window_menu_layout() {
    WINDOW_MENU_LAYOUT.with(|held| *held.borrow_mut() = None);
}
pub(super) fn window_metadata_button(pressed: bool) {
    WINDOW_METADATA_PRESS.with(|held| held.set(pressed));
}

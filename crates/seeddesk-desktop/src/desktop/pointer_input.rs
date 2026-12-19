use super::*;

/// arm_drags is true on real press and false on shell-button release replay so drags are not armed
/// on release.
pub(super) fn handle_pointer_press(
    state: &mut DesktopState,
    target_window: Option<u64>,
    button: u32,
    arm_drags: bool,
) -> DesktopAction {
    // Primary controls use the retained shell press/release target. Other
    // buttons and the full painted panel must not reach a window underneath.
    if dwell_controller_panel_at(state).is_some() {
        return DesktopAction::None;
    }
    let generation = generation_state(state);
    if generation.snip.is_none() && bar_blocked_at(state) {
        return DesktopAction::None;
    }
    // A Super held down through a press is the modifier of that press, whatever
    // the press turns out to mean, so letting it go afterwards is no longer a
    // bare tap.
    if generation.super_tap {
        update_generation_state(state, |generation| generation.super_tap = false);
    }
    // Every press clears any armed desktop double-click target so an intervening press on a window,
    // bar, or menu cannot complete a pair.
    let armed = take_armed_desktop_target();
    // Consumed on every press so only a consecutive press on the same title bar toggles maximize.
    let title_bar_press = take_armed_title_bar_press();
    // Lock screen intercepts all presses so nothing behind it receives input; only the forecast
    // card and Switch user (keeping this session locked behind the greeter) respond, while the
    // passphrase field takes no clicks.
    if generation.locked() {
        // A shutdown Super+Escape put in front of the curtain answers presses
        // on itself first: its question takes every press, and the plate of
        // one under way only those on it. Neither can lift the lock.
        if let Some(action) = handle_shutdown_pointer_press(state, button) {
            return action;
        }
        // Triggered on button release (`!arm_drags`) by the shell-button machinery after confirming
        // the button went down and up on the same control.
        if button == PRIMARY_POINTER_BUTTON && !arm_drags {
            if let Some(action) = handle_lock_keyboard_pointer(state) {
                return action;
            }
            if let Some(action) = switch_user_at(state) {
                return action;
            }
            if let Some(control) = lock_forecast_control_at(state) {
                work_lock_forecast(state, control);
            }
        }
        return DesktopAction::None;
    }
    // Check before power notice so an overlapping banner cannot block the timed Keep/Revert
    // confirmation.
    if display_confirmation_visible(state) {
        let direction = if arm_drags {
            DesktopPointerButtonState::Pressed
        } else {
            DesktopPointerButtonState::Released
        };
        return handle_display_confirmation_pointer(state, button, direction);
    }

    // A power notice is drawn over the top of the primary output until the
    // state that raised it changes, so a press that lands inside it is aimed
    // at the banner and reaches nothing underneath.
    if power_notice_rectangle(state).is_some_and(|(_, rectangle)| rectangle.contains(state.pointer))
    {
        return DesktopAction::None;
    }
    if let Some(action) = handle_shutdown_pointer_press(state, button) {
        return action;
    }
    // Switcher overlays all shell surfaces: clicking a row immediately picks that window (any
    // button) without waiting for Alt release, plate clicks do nothing, and outside clicks dismiss
    // it and fall through.
    if let Some(switcher) = generation.switcher.as_ref() {
        match switcher_target_at(state, switcher) {
            Some(SwitcherTarget::Window(window)) => {
                aim_switcher(state, switcher, window);
                close_switcher(state, SwitcherEnd::Switch);
                return DesktopAction::None;
            }
            Some(SwitcherTarget::Plate) => return DesktopAction::None,
            None => close_switcher(state, SwitcherEnd::Cancel),
        }
    }
    // The snipping tool stands over the whole desktop, so it answers every
    // press before any shell surface or window underneath it does.
    if let Some(snip) = generation.snip.as_ref() {
        return if arm_drags {
            handle_snip_press(state, snip, button)
        } else {
            DesktopAction::None
        };
    }
    // Secondary-click menus are checked in topmost-first draw order; inside clicks stay in the
    // menu, while outside clicks dismiss it and fall through.
    if let Some((_, layout)) = open_bar_menu(state) {
        if layout.panel.contains(state.pointer) {
            return handle_bar_menu_press(state, &layout, button);
        }
        update_generation_state(state, |generation| generation.bar_menu = None);
    }
    // The status group's overflow menu stands with them, and is put away the
    // same way. Which bar it was on is remembered first, so the press that
    // closed it is also the press that must not reopen it.
    let status_menu_was_on = generation.status_menu.map(|menu| menu.output);
    if let Some((_, layout)) = open_status_menu(state) {
        if layout.panel.contains(state.pointer) {
            return handle_status_menu_press(state, &layout, button);
        }
        update_generation_state(state, |generation| generation.status_menu = None);
    }
    if let Some((_, layout)) = open_desktop_menu(state) {
        if layout.panel.contains(state.pointer) {
            return handle_desktop_menu_press(state, &layout, button);
        }
        update_generation_state(state, |generation| generation.desktop_menu = None);
    }
    // The tray's overflow panel answers every press inside it, and a press
    // outside puts it away before carrying on. Its button is one such outside,
    // which makes the button a toggle.
    let tray_overflow_was_on = tray_overflow_output();
    if let Some((index, layout)) = open_tray_overflow(state) {
        if layout.panel.contains(state.pointer) {
            return handle_tray_overflow_press(state, index, &layout, button);
        }
        close_tray_overflow();
    }
    // Warning window overlays the notification center; outside clicks dismiss it before falling
    // through, making its tray item a toggle via `warning_window_was_on`.
    let warning_window_was_on = generation.warning_window.map(|window| window.output);
    if let Some((index, layout)) = open_warning_window(state) {
        if layout.panel.contains(state.pointer) {
            return handle_warning_window_press(state, index, &layout, button);
        }
        update_generation_state(state, |generation| generation.warning_window = None);
    }
    // Notification detail overlays the list and swallows inside clicks; notification center never
    // steals app focus and outside clicks dismiss it before falling through.
    if let Some(layout) = open_notification_detail(state) {
        if layout.panel.contains(state.pointer) {
            return handle_notification_detail_press(state, &layout, button);
        }
    }
    if let Some(layout) = notification_center_layout(state) {
        if layout.panel.contains(state.pointer) {
            return if button == PRIMARY_POINTER_BUTTON {
                notification_hit_at(state).map_or(DesktopAction::None, |hit| {
                    handle_notification_hit(state, hit)
                })
            } else {
                DesktopAction::None
            };
        }
        close_notification_center(state);
    }
    // Which page of the Settings panel this desktop was showing before this
    // press, so the status button that opened it can tell reopening from
    // closing after the press below has already put it away.
    let settings_page_was = settings_page_showing(state);
    // The display settings panel is the topmost shell surface: it answers
    // every press inside it, and any press outside dismisses it.
    if let Some((_, output)) = settings_output(state) {
        if settings_layout(output).is_some_and(|layout| layout.panel.contains(state.pointer)) {
            return handle_settings_press(state, button);
        }
        update_generation_state(state, |generation| generation.settings = None);
    }
    if let Some((_, panel, rows)) = time_settings_layout(state) {
        if panel.contains(state.pointer) {
            return if button == PRIMARY_POINTER_BUTTON {
                rows.iter()
                    .position(|row| row.contains(state.pointer))
                    .map_or(DesktopAction::None, |row| activate_time_setting(state, row))
            } else {
                DesktopAction::None
            };
        }
        update_generation_state(state, |g| g.time_settings = None);
    }
    let calendar_was_on = calendar_state(state).map(|calendar| calendar.output);
    if let Some((_, output)) = calendar_output(state) {
        if calendar_layout(output).is_some_and(|layout| layout.panel.contains(state.pointer)) {
            return handle_calendar_press(state);
        }
        update_generation_state(state, |generation| generation.calendar = None);
    }
    let shown_tray_menu = open_tray_menu(state);
    let tray_menu_was_on = shown_tray_menu
        .as_ref()
        .and_then(|_| tray_menu_state())
        .map(|menu| menu.key);
    if let Some((_, layout)) = &shown_tray_menu {
        if layout
            .panels
            .iter()
            .any(|panel| panel.panel.contains(state.pointer))
        {
            return handle_tray_menu_press(state, layout);
        }
    }
    if tray_menu_state().is_some() {
        set_tray_menu(None);
    }
    let shown_window_menu = open_window_menu(state);
    // Compute `window_menu_was_on` from the currently visible button so a stale `window_menu` whose
    // button left the bar is cleared instead of swallowing the next click as a close.
    let window_menu_was_on = shown_window_menu
        .as_ref()
        .and_then(|_| window_menu_state(state));
    if let Some((_, layout)) = shown_window_menu {
        if layout.panel.contains(state.pointer) {
            return handle_window_menu_press(state, &layout);
        }
    }
    if window_menu_state(state).is_some() {
        update_generation_state(state, |generation| generation.window_menu = None);
    }
    // The window list is drawn above Start and keeps every press inside its
    // panel, including the padding around its rows.
    if let Some((index, layout)) = open_window_list(state) {
        if layout.panel.contains(state.pointer) {
            return handle_window_list_press(state, index, &layout, button);
        }
    }
    // Start menu sits above popup cards; outside presses are intentionally not dismissed here so
    // bar controls below can see `menu_output` to toggle.
    if let Some((_, output)) = open_menu_output(state) {
        if menu_panel_rect(output).contains(state.pointer) {
            return handle_start_menu_press(state, output, button, arm_drags);
        }
    }
    // Popup cards sit below menus/panels (which already handled or dismissed themselves) and absorb
    // clicks without focusing the app underneath.
    if let Some(hit) = notification_hit_at(state) {
        update_generation_state(state, |generation| generation.menu_output = None);
        return if button == PRIMARY_POINTER_BUTTON {
            handle_notification_hit(state, hit)
        } else {
            DesktopAction::None
        };
    }
    // Inline desktop rename field keeps clicks inside it to move the caret; any click outside
    // commits the rename and falls through to its target.
    if let Some(field) = desktop_rename_field(state) {
        if field.rectangle.contains(state.pointer)
            || field
                .reason
                .is_some_and(|reason| reason.contains(state.pointer))
        {
            activate_desktop_rename();
            if field.rectangle.contains(state.pointer) {
                place_rename_caret(field, state.pointer);
            }
            return DesktopAction::None;
        }
        end_desktop_rename(RenameEnd::LeftBehind);
    }
    // Secondary-clicks on the bar stay on the bar rather than reaching the desktop grid, except for
    // window buttons and tray icons as defined by `bar_menu_output_at`.
    if button == CONTEXT_MENU_BUTTON {
        if let Some(index) = clock_box_at(state) {
            open_time_settings(state, index, false);
            return DesktopAction::None;
        }
        if let Some(index) = bar_menu_output_at(state) {
            return open_bar_menu_at(state, index);
        }
    }
    if button == PRIMARY_POINTER_BUTTON {
        if let Some(desktop) = virtual_desktop_button_at(state) {
            let display = display_name_at(state, state.pointer);
            enter_display_desktop(state, display, desktop);
            return DesktopAction::None;
        }
    }
    let pressed_button = shell_outputs(state)
        .into_iter()
        .enumerate()
        .find(|(_, output)| output.shows_bar() && menu_button_rect(*output).contains(state.pointer))
        .map(|(index, _)| index);
    if let Some(index) = pressed_button {
        if generation_state(state).menu_output == Some(index) {
            update_generation_state(state, |generation| generation.menu_output = None);
        } else {
            open_start_menu(state, index);
        }
        return DesktopAction::None;
    }
    // Primary-clicking a status button only opens Settings or the owning app; by design it never
    // directly toggles radios, networks, or mute.
    if button == PRIMARY_POINTER_BUTTON {
        if let Some((index, status, _)) = status_button_at(state) {
            update_generation_state(state, |generation| {
                generation.menu_output = None;
                generation.status_menu = None;
            });
            return activate_status_button(state, index, status, settings_page_was);
        }
        if let Some((index, _)) = status_overflow_at(state) {
            if status_menu_was_on == Some(index) {
                update_generation_state(state, |generation| generation.status_menu = None);
                return DesktopAction::None;
            }
            return open_status_menu_at(state, index);
        }
    }
    // A window's recovery card answers only on its controls, which the shell's
    // button route carries; a press anywhere else on it lands on nothing,
    // never on the window beneath.
    if window_recovery_takes_press(state) {
        return DesktopAction::None;
    }
    if let Some((index, _, item)) = tray_item_at(state) {
        match item {
            TrayItem::Notifications => open_notification_center(state, index),
            TrayItem::Warnings => {
                let opened = (warning_window_was_on != Some(index)).then_some(WarningWindow {
                    output: index,
                    first: 0,
                });
                update_generation_state(state, |generation| {
                    generation.menu_output = None;
                    generation.settings = None;
                    generation.calendar = None;
                    generation.notification_center = None;
                    generation.warning_window = opened;
                });
            }
            // The keyboard's own geometry takes every press it can answer
            // before this policy runs; one reaching here is refused, as the
            // keyboard is while another owner holds the keys.
            TrayItem::Keyboard => {}
        }
        return DesktopAction::None;
    }
    if let Some((index, _)) = tray_overflow_button_at(state) {
        update_generation_state(state, |generation| generation.menu_output = None);
        if tray_overflow_was_on != Some(index) {
            open_tray_overflow_on(state, index);
        }
        return DesktopAction::None;
    }
    // Tray icon clicks go to the publishing app with pointer coordinates, except the shell draws
    // DBusMenu locally on context click (or primary click when `item.menu` is set; middle click
    // always stays `SecondaryActivate`).
    if let Some((index, item_rectangle, item)) = tray_item_boxes_on(state)
        .into_iter()
        .find(|(_, item_rectangle, _)| item_rectangle.contains(state.pointer))
    {
        update_generation_state(state, |generation| generation.menu_output = None);
        let menu = button == CONTEXT_MENU_BUTTON || (item.menu && button != TRAY_SECONDARY_BUTTON);
        if menu && !item.entries.is_empty() {
            if tray_menu_was_on.as_deref() != Some(item.key.as_str()) {
                open_tray_menu_for(state, index, &item.key);
            }
            return DesktopAction::None;
        }
        return dispatch_tray_control(
            state,
            index,
            item_rectangle,
            TrayControlPress {
                key: item.key,
                menu: item.menu,
                kind: match button {
                    // A program that describes no menu is asked to put one up
                    // itself, which is all a shell can do for it.
                    CONTEXT_MENU_BUTTON => tray::PressKind::ContextMenu,
                    TRAY_SECONDARY_BUTTON => tray::PressKind::SecondaryActivate,
                    _ if item.menu => tray::PressKind::ContextMenu,
                    _ => tray::PressKind::Activate,
                },
            },
        );
    }
    if let Some(index) = clock_box_at(state) {
        let opened = (calendar_was_on != Some(index))
            .then(|| open_calendar(state, index))
            .flatten();
        update_generation_state(state, |generation| {
            generation.menu_output = None;
            generation.calendar = opened;
            generation.calendar_focus = 0;
            generation.calendar_follows_today = true;
            generation.notification_center = None;
            generation.warning_window = None;
        });
        return DesktopAction::None;
    }
    if let Some((index, layout)) = open_window_list(state) {
        if layout.panel.contains(state.pointer) {
            return handle_window_list_press(state, index, &layout, button);
        }
    }
    // Window button clicks await a short still release so hold/drag reordering never clicks;
    // clicking the focused window's button steps down (unmaximize, then minimize), and clicking an
    // idle pinned button launches the app.
    if let Some((index, entry)) = window_button_at(state) {
        update_generation_state(state, |generation| generation.menu_output = None);
        // Context-clicking a window button toggles/moves its menu; unavailable pinned entries still
        // allow this menu so they can be unpinned, while primary clicks do nothing.
        let context = button == CONTEXT_MENU_BUTTON;
        if !displayed_window_buttons(state, index).iter().any(|shown| {
            shown.entry.slot == entry.slot
                && (shown.available || (context && bar_entry_keeps_its_menu(state, &shown.entry)))
        }) {
            return DesktopAction::None;
        }
        if context {
            // Grouped multi-window chips target `entry.slot` for pile-wide actions (new instance,
            // show/minimize/close all); single-window actions live on the expanded window list
            // rows.
            let whole_chip = entry.windows.len() > 1;
            let target = if whole_chip {
                entry.slot.clone()
            } else {
                entry.menu_target()
            };
            reset_panel_scroll();
            forget_window_menu_layout();
            let opened = (!window_menu_was_on
                .as_ref()
                .is_some_and(|menu| menu.target == target && menu.whole_chip == whole_chip))
            .then_some(WindowMenu {
                output: index,
                target,
                at: None,
                whole_chip,
                scroll: None,
            });
            update_generation_state(state, |generation| {
                generation.window_menu = opened;
                generation.bar_drag = None;
            });
            return DesktopAction::None;
        }
        if arm_drags {
            arm_bar_button_drag(state, button);
        }
        let Some(window) = entry.window() else {
            let BarTarget::Pinned(program) = &entry.slot else {
                return DesktopAction::None;
            };
            let Some(output) = shell_outputs(state).get(index).copied() else {
                return DesktopAction::None;
            };
            return launch_pinned_program(state, program, output);
        };
        // Checks `window_is_shown` so stale focus on a hidden window still restores rather than
        // minimizing it, and uses `focused_window_place` so a focused dialog steps down its whole
        // window family.
        if focused_window_place(state) == Some(window) && window_is_shown(state, window) {
            if window_is_maximized(state, window) {
                unmaximize_window(state, window);
            } else {
                minimize_window(state, window);
                if focused_window_place(state) != Some(window) {
                    bar::drive_link(state, index, window, bar::Drive::Hide);
                }
            }
            return DesktopAction::None;
        }
        let restoring = !window_is_shown(state, window);
        reach_window(state, window);
        if focused_window_place(state) == Some(window) {
            bar::drive_link(
                state,
                index,
                window,
                if restoring {
                    bar::Drive::Show
                } else {
                    bar::Drive::Switch
                },
            );
        }
        return DesktopAction::None;
    }
    if let Some((_, output)) = open_menu_output(state) {
        if menu_panel_rect(output).contains(state.pointer) {
            return handle_start_menu_press(state, output, button, arm_drags);
        }
        update_generation_state(state, |generation| generation.menu_output = None);
    }
    // Launch placeholder sits over all windows and swallows presses so clicks meant for the
    // launching window cannot hit anything beneath it.
    if launch_placeholder_at(state).is_some() {
        return DesktopAction::None;
    }
    // The pointer is held over the camera inset, so its program hears none of
    // this press: the desktop carries it or opens its menu instead.
    if let Some(window) = camera_inset_at_pointer(state) {
        return press_camera_inset(state, window, button, arm_drags);
    }
    // Border claims prevent the broker from resolving `target_window`; resize grabs only start on
    // press (`arm_drags`) because this path also runs on shell-button release, which would leave a
    // stuck grab.
    let mut resize_target = None;
    if arm_drags
        && button == RESIZE_BUTTON
        && drag_state(state).is_none()
        && resize_state(state).is_none()
    {
        if let Some((window, edges)) = resize_zone_at(state) {
            if let Some(start_rectangle) = state
                .windows
                .iter()
                .find(|candidate| candidate.id == window)
                .map(|candidate| candidate.rectangle)
            {
                let resize = WindowResize {
                    window,
                    button,
                    edges,
                    start_rectangle,
                    start_pointer: state.pointer,
                };
                update_generation_state(state, |generation| generation.resize = Some(resize));
                resize_target = Some(window);
            }
        }
    }
    // Server-drawn title bars are not exposed to the client so the broker resolves no
    // `target_window`; handle them here before the press can fall through to the desktop grid.
    if resize_target.is_none() {
        // A chat's badge is answered by the press itself, once: the release
        // walking this route again finds nothing left to do there.
        if let Some(window) = window_badge_at(state).filter(|_| button == PRIMARY_POINTER_BUTTON) {
            return if arm_drags {
                press_window_badge(state, window)
            } else {
                DesktopAction::None
            };
        }
        if let Some((window, control)) = title_bar_at(state) {
            return press_title_bar(state, window, control, button, title_bar_press, arm_drags);
        }
    }
    if resize_target.is_none() && target_window.is_none() {
        if button == CONTEXT_MENU_BUTTON {
            return open_desktop_menu_at(state);
        }
        let pressed = desktop_tile_at(state)
            .filter(|_| button == DESKTOP_OPEN_BUTTON)
            .and_then(desktop_target);
        if let Some(target) = pressed {
            return press_desktop_target(state, &target, armed.as_deref());
        }
        let dismissed_overlay = generation.switcher.is_some()
            || generation.bar_menu.is_some()
            || status_menu_was_on.is_some()
            || generation.desktop_menu.is_some()
            || tray_overflow_was_on.is_some()
            || warning_window_was_on.is_some()
            || generation.notification_center.is_some()
            || settings_page_was.is_some()
            || generation.time_settings.is_some()
            || calendar_was_on.is_some()
            || tray_menu_was_on.is_some()
            || window_menu_was_on.is_some()
            || generation.menu_output.is_some();
        if arm_drags && button == PRIMARY_POINTER_BUTTON && !dismissed_overlay {
            granular::press_hopper(state);
        }
    }
    if let Some(target) = resize_target.or(target_window) {
        focus_and_raise(state, target);
        if arm_drags && resize_target.is_none() {
            remind_waiting_question_pressed(state, target);
        }
    }
    DesktopAction::None
}

/// Focuses and raises the window first, then starts an immediate drag if free (or arms motion
/// threshold if arranged), and toggles maximize on a second click.
pub(super) fn press_title_bar(
    state: &mut DesktopState,
    window: u64,
    control: Option<TitleControl>,
    button: u32,
    armed: Option<TitleBarPress>,
    arm_drags: bool,
) -> DesktopAction {
    focus_and_raise(state, window);
    // The secondary button on a title bar opens the window's own menu where
    // it was pressed, the menu its bar button opens: a window the bar lists
    // no button for, such as one in the scratchpad, has it here too.
    if button == CONTEXT_MENU_BUTTON {
        if let Some(output) = state
            .outputs
            .iter()
            .position(|output| output.contains(state.pointer))
        {
            open_window_menu_at_pointer(state, output, window);
        }
        return DesktopAction::None;
    }
    if button != PRIMARY_POINTER_BUTTON {
        return DesktopAction::None;
    }
    if control.is_none() {
        if let Some((_, member)) = tab_at(state).filter(|(_, member)| *member != window) {
            bring_tab_forward(state, member);
            return DesktopAction::None;
        }
    }
    // Check double-press before `control` dispatch so state or geometry changes between the two
    // clicks cannot turn the second click into a button press.
    if let Some(armed) = armed.filter(|armed| armed.completed_by(window, state.pointer)) {
        if armed.maximized {
            unmaximize_window(state, window);
        } else {
            maximize_window(state, window);
        }
        return DesktopAction::None;
    }
    let Some(control) = control else {
        // Arming double-press and starting a drag require `arm_drags` because control releases
        // re-walk this path and must not start a stuck drag with the button already up.
        if arm_drags {
            if let Some(pressed) = pointer_source_time() {
                arm_title_bar_press(TitleBarPress {
                    window,
                    at: state.pointer,
                    maximized: window_is_maximized(state, window),
                    pressed,
                });
            }
            carry_window_by_its_title_bar(state, window, button);
        }
        return DesktopAction::None;
    };
    match control {
        TitleControl::Minimize => {
            minimize_window(state, window);
            DesktopAction::None
        }
        TitleControl::Maximize => {
            if state
                .windows
                .iter()
                .any(|entry| entry.id == window && entry.presentation.maximized)
            {
                unmaximize_window(state, window);
            } else {
                maximize_window(state, window);
            }
            DesktopAction::None
        }
        // Closing is the client's own to do or to refuse — a program with
        // unsaved work asks about it instead — so the desktop asks rather than
        // takes the window away.
        TitleControl::Close => DesktopAction::RequestWindow {
            window,
            request: WindowRequest::Close,
        },
    }
}

/// Matches `DesktopEvent::WindowMoveRequested`: free windows drag immediately, while arranged
/// windows wait for deliberate motion so clicking to focus a maximized window does not restore it.
pub(super) fn carry_window_by_its_title_bar(state: &mut DesktopState, window: u64, button: u32) {
    begin_window_drag(state, window, button, None, None);
}

/// Ordinary title-bar moves defer arranged unmaximization past the drag threshold, whereas a
/// client-supplied toplevel drag anchor places the window immediately as an in-progress DnD
/// gesture.
pub(super) fn begin_window_drag(
    state: &mut DesktopState,
    window: u64,
    button: u32,
    grab_offset: Option<Point>,
    drag_id: Option<seeddesk_core::desktop_protocol::DesktopDragId>,
) {
    if generation_state(state).resize.is_some() {
        return;
    }

    let generation = generation_state(state);
    if generation.drag.is_some_and(|drag| {
        drag.window == window && drag.button == button && drag.drag_id == drag_id
    }) || (grab_offset.is_none()
        && generation
            .pending_drag
            .is_some_and(|drag| drag.window == window && drag.button == button))
    {
        // Ignore duplicate move requests within one press so the anchor and travelled distance are
        // not reset.
        return;
    }

    let carryable = state.windows.iter().any(|candidate| {
        candidate.id == window && candidate.mapped && candidate.presentation.shown
    });
    if !carryable {
        return;
    }
    if grab_offset.is_none() && window_is_arranged_for_drag(state, window) {
        let pending = PendingWindowDrag {
            window,
            button,
            start_pointer: state.pointer,
        };
        update_generation_state(state, |generation| {
            generation.drag = None;
            generation.pending_drag = Some(pending);
        });
        return;
    }
    start_window_drag(state, window, button, state.pointer, grab_offset, drag_id);
}

/// Promotes an arranged title-bar press once it has travelled beyond the
/// click reach. The original press remains the grab anchor, so none of the
/// motion used to establish intent is discarded.
pub(super) fn continue_pending_window_drag(state: &mut DesktopState) {
    let Some(pending) = generation_state(state).pending_drag else {
        return;
    };
    if (state.pointer.x - pending.start_pointer.x).abs() <= TITLE_BAR_DRAG_REACH
        && (state.pointer.y - pending.start_pointer.y).abs() <= TITLE_BAR_DRAG_REACH
    {
        return;
    }
    update_generation_state(state, |generation| generation.pending_drag = None);
    start_window_drag(
        state,
        pending.window,
        pending.button,
        pending.start_pointer,
        None,
        None,
    );
}

pub(super) fn cancel_pending_window_drag(state: &mut DesktopState, button: Option<u32>) {
    if !generation_state(state)
        .pending_drag
        .is_some_and(|drag| button.is_none_or(|button| drag.button == button))
    {
        return;
    }
    update_generation_state(state, |generation| {
        generation.pending_drag = None;
    });
}

/// Whether taking hold of this window would visibly release a maximized,
/// fullscreen, half, or quarter arrangement.
fn window_is_arranged_for_drag(state: &DesktopState, window: u64) -> bool {
    !window_is_tiled(state, window)
        && state
            .windows
            .iter()
            .find(|candidate| candidate.id == window)
            .is_some_and(|candidate| {
                candidate.presentation.maximized
                    || candidate.presentation.fullscreen
                    || window_arrangement_of(state, window, candidate.rectangle).is_some()
            })
}

/// When releasing an arrangement places the restored rect under the pointer first, read the active
/// anchor back from that placed rect so dragging to an outer screen edge does not jump.
fn start_window_drag(
    state: &mut DesktopState,
    window: u64,
    button: u32,
    start_pointer: Point,
    grab_offset: Option<Point>,
    drag_id: Option<seeddesk_core::desktop_protocol::DesktopDragId>,
) {
    if generation_state(state).resize.is_some() {
        return;
    }
    let place_now = grab_offset.is_some() || state.pointer != start_pointer;
    let restored = take_arranged_window_off_its_slot(state, window, button, start_pointer);
    let drag = state
        .windows
        .iter()
        .find(|candidate| {
            candidate.id == window && candidate.mapped && candidate.presentation.shown
        })
        .map(|candidate| {
            let anchor = grab_offset.unwrap_or_else(|| {
                let pointer = if restored {
                    state.pointer
                } else {
                    start_pointer
                };
                Point {
                    x: pointer.x - f64::from(candidate.rectangle.x),
                    y: pointer.y - f64::from(candidate.rectangle.y),
                }
            });
            WindowDrag {
                drag_id,
                window,
                button,
                offset_x: anchor.x,
                offset_y: anchor.y,
            }
        });
    if let Some(drag) = drag {
        update_generation_state(state, |generation| {
            generation.pending_drag = None;
            generation.drag = Some(drag);
        });
        if place_now {
            continue_window_drag(state);
        }
    }
}

/// Snapshots `maximized` on the first press so arranged click-vs-drag threshold works and the
/// second click toggles the state found originally even if the client alters state in between.
#[derive(Clone, Copy)]
pub(super) struct TitleBarPress {
    pub(super) window: u64,
    pub(super) at: Point,
    pub(super) maximized: bool,
    pub(super) pressed: InputTime,
}

impl TitleBarPress {
    pub(super) fn completed_by(self, window: u64, pointer: Point) -> bool {
        self.window == window
            && (pointer.x - self.at.x).abs() <= TITLE_BAR_TOGGLE_REACH
            && (pointer.y - self.at.y).abs() <= TITLE_BAR_TOGGLE_REACH
    }
}

pub(super) fn arm_title_bar_press(press: TitleBarPress) {
    TITLE_BAR_PRESS.with(|armed| {
        *armed.borrow_mut() = Some(press);
    });
}

pub(super) fn take_armed_title_bar_press() -> Option<TitleBarPress> {
    TITLE_BAR_PRESS.with(|armed| {
        armed.borrow_mut().take().filter(|press| {
            pointer_source_time()
                .and_then(|now| now.elapsed_since(press.pressed))
                .is_some_and(|elapsed| elapsed <= TITLE_BAR_TOGGLE_INTERVAL)
        })
    })
}

// CSD title-bar double-clicks arrive via `_NET_WM_MOVERESIZE` (X11) / `xdg_toplevel.move`
// (Wayland); must count presses (not requests, as Steam sends multiple per press) and restrict to
// an allowlist so apps handling it themselves do not double-toggle.

/// CSD double-click allowlist (Steam handles it on Windows via DWM but does nothing on Linux);
/// matches `client_app_id` case-insensitively rather than launch identity because no privilege is
/// granted.
pub(super) const CLIENT_TITLE_BAR_PAIR_PROGRAMS: &[&str] = &["steam"];

pub(super) fn window_answers_a_client_title_bar_pair(state: &DesktopState, window: u64) -> bool {
    state
        .windows
        .iter()
        .filter(|candidate| candidate.id == window)
        .any(|candidate| {
            let declared = candidate.client_app_id.trim();
            CLIENT_TITLE_BAR_PAIR_PROGRAMS
                .iter()
                .any(|program| declared.eq_ignore_ascii_case(program))
        })
}

#[derive(Clone, Copy)]
pub(super) struct ClientTitleBarPress {
    pub(super) press: TitleBarPress,
    /// Exact native grab or explicitly inferred X11 current-held evidence.
    pub(super) origin: MovePressOrigin,
    /// Tracks whether the second press was already answered so repeated move requests from that
    /// same press stay no-ops and a third press starts a fresh pair.
    pub(super) answered: bool,
}

/// Returns true if this move request was consumed by double-press handling and must not start a
/// drag.
pub(super) fn answer_client_title_bar_pair(
    state: &mut DesktopState,
    window: u64,
    button: u32,
    origin: Option<MovePressOrigin>,
) -> bool {
    let armed = take_armed_client_title_bar_press();
    if !window_answers_a_client_title_bar_pair(state, window) {
        return false;
    }
    let Some(origin) = origin else {
        return false;
    };
    let press = origin.press();
    if press.sequence == 0
        || press.time.epoch == 0
        || press.button != button
        || !press.position.x.is_finite()
        || !press.position.y.is_finite()
    {
        return false;
    }
    // Repeated move requests from the same press must preserve the original armed state (including
    // `maximized` before drag restored the window) and return `armed.answered`.
    if let Some(armed) =
        armed.filter(|armed| armed.origin.press() == press && armed.press.window == window)
    {
        arm_client_title_bar_press(armed);
        return armed.answered;
    }
    // The press straight after it, on the point it was made at and inside the
    // interval one hand clicking twice takes. A press further back than that
    // had something else in between it and this one, which is two gestures.
    if let Some(armed) = armed.filter(|armed| {
        !armed.answered
            && armed.origin.press().button == press.button
            && armed.origin.press().sequence.checked_add(1) == Some(press.sequence)
            && press
                .time
                .elapsed_since(armed.press.pressed)
                .is_some_and(|elapsed| elapsed <= TITLE_BAR_TOGGLE_INTERVAL)
            && armed.press.completed_by(window, press.position)
    }) {
        // Cancel any drag already started by an early client move request so the window stays in
        // its toggled slot.
        let generation = generation_state(state);
        if generation.drag.is_some_and(|drag| drag.window == window)
            || generation
                .pending_drag
                .is_some_and(|drag| drag.window == window)
        {
            update_generation_state(state, |generation| {
                generation.drag = None;
                generation.pending_drag = None;
            });
        }
        if armed.press.maximized {
            unmaximize_window(state, window);
        } else {
            maximize_window(state, window);
        }
        arm_client_title_bar_press(ClientTitleBarPress {
            press: TitleBarPress {
                window,
                at: press.position,
                maximized: window_is_maximized(state, window),
                pressed: press.time,
            },
            origin,
            answered: true,
        });
        return true;
    }
    arm_client_title_bar_press(ClientTitleBarPress {
        press: TitleBarPress {
            window,
            at: press.position,
            maximized: window_is_maximized(state, window),
            pressed: press.time,
        },
        origin,
        answered: false,
    });
    false
}

pub(super) fn arm_client_title_bar_press(press: ClientTitleBarPress) {
    CLIENT_TITLE_BAR_PRESS.with(|armed| {
        *armed.borrow_mut() = Some(press);
    });
}

pub(super) fn take_armed_client_title_bar_press() -> Option<ClientTitleBarPress> {
    CLIENT_TITLE_BAR_PRESS.with(|armed| armed.borrow_mut().take())
}

/// Retain source evidence even for events an overlay or settling UI consumes.
pub(super) fn note_pointer_source(time: InputTime) {
    POINTER_SOURCE_TIME.with(|source| source.set(Some(time)));
}

pub(super) fn pointer_source_time() -> Option<InputTime> {
    POINTER_SOURCE_TIME.with(Cell::get)
}

/// Requires two clicks on the same entry to launch so dismissing menus or clicking the grid never
/// launches apps, and matches by entry name rather than grid slot so listing shifts cannot launch
/// the wrong item.
pub(super) fn press_desktop_target(
    state: &DesktopState,
    target: &DesktopTarget,
    armed: Option<&[u8]>,
) -> DesktopAction {
    if armed != Some(target.name.as_slice()) {
        arm_desktop_target(target.name.clone());
        return DesktopAction::None;
    }
    open_desktop_target(state, target)
}

pub(super) fn arm_desktop_target(name: Vec<u8>) {
    DESKTOP_PRESS.with(|press| {
        *press.borrow_mut() = pointer_source_time().map(|time| (name, time));
    });
}

pub(super) fn take_armed_desktop_target() -> Option<Vec<u8>> {
    DESKTOP_PRESS.with(|press| {
        press
            .borrow_mut()
            .take()
            .filter(|(_, at)| {
                pointer_source_time()
                    .and_then(|now| now.elapsed_since(*at))
                    .is_some_and(|elapsed| elapsed <= DESKTOP_OPEN_INTERVAL)
            })
            .map(|(name, _)| name)
    })
}

/// Raises `target` then its mapped descendants in order in bottom-to-top `state.windows` so dialogs
/// stay above clicked parents; also raises undrawn windows so their first frame lands in front.
pub(super) fn raise_window_stack(state: &mut DesktopState, target: u64) {
    let target = window_place(state, target);
    let Some(index) = state.windows.iter().position(|window| window.id == target) else {
        return;
    };
    let descendants = window_family(state, target);
    let window = state.windows.remove(index);
    state.windows.push(window);
    for descendant in descendants {
        let Some(index) = state
            .windows
            .iter()
            .position(|window| window.id == descendant)
        else {
            continue;
        };
        let window = state.windows.remove(index);
        state.windows.push(window);
    }
    settle_reference_window_stacking(state);
}

/// Restore and canonical-fact reconciliation keep children above ancestors.
/// This never changes focus, geometry or membership and never runs on pointer
/// motion. Cyclic X11 declarations retain their unresolved relative order.
pub(super) fn settle_parent_stacking(state: &mut DesktopState) {
    let question = standing_question_over(state);
    let positions = state
        .windows
        .iter()
        .enumerate()
        .map(|(index, window)| (window.id, index))
        .collect::<HashMap<_, _>>();
    if !state.windows.iter().enumerate().any(|(index, window)| {
        parent_of(window, question)
            .and_then(|parent| positions.get(&parent))
            .is_some_and(|parent| *parent > index)
    }) {
        settle_reference_window_stacking(state);
        return;
    }
    let mut pending = std::mem::take(&mut state.windows);
    let mut remaining = pending
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    while !pending.is_empty() {
        let Some(index) = pending.iter().position(|window| {
            parent_of(window, question).is_none_or(|parent| !remaining.contains(&parent))
        }) else {
            state.windows.extend(pending);
            break;
        };
        let window = pending.remove(index);
        remaining.remove(&window.id);
        state.windows.push(window);
    }
    settle_reference_window_stacking(state);
}

/// Keeps keyboard focus on the pressed `target` rather than moving to a child window (e.g.
/// non-modal tool palette or preferences whose parent stays usable).
pub(super) fn focus_and_raise(state: &mut DesktopState, target: u64) {
    if !window_is_shown(state, target) {
        return;
    }
    // Reaching the camera inset brings it forward and leaves the keyboard
    // where it was.
    if is_camera_inset(state, target) {
        raise_window_stack(state, target);
        return;
    }
    state.focused_window = Some(target);
    // Layer priority follows the window being selected, including when the
    // outgoing family was fullscreen.
    raise_window_stack(state, target);
}

pub(super) fn window_is_shown(state: &DesktopState, target: u64) -> bool {
    state
        .windows
        .iter()
        .any(|window| window.id == target && window.mapped && window.presentation.shown)
}

/// Whether the desktop has told this window's client that it fills its work
/// area, which is the desktop's own declaration rather than anything read back
/// out of a rectangle.
pub(super) fn window_is_maximized(state: &DesktopState, target: u64) -> bool {
    state
        .windows
        .iter()
        .any(|window| window.id == target && window.presentation.maximized)
}

/// Allows unmapped (not-yet-drawn) windows so newly launched apps keep focus before committing
/// their first buffer.
pub(super) fn window_may_hold_focus(state: &DesktopState, target: u64) -> bool {
    // The camera inset is a picture, never a window anybody types into.
    state
        .windows
        .iter()
        .any(|window| window.id == target && window.presentation.shown)
        && !is_camera_inset(state, target)
}

pub(super) fn pointer_on_a_window(state: &DesktopState) -> bool {
    // A frame standing in for a window is one for this purpose: what it covers
    // is covered, and a press on it goes to nothing underneath.
    launch_placeholder_at(state).is_some()
        || state.windows.iter().any(|window| {
            window.mapped && window.presentation.shown && window.rectangle.contains(state.pointer)
        })
}

pub(super) fn topmost_shown_window(state: &DesktopState) -> Option<u64> {
    // The camera inset stands over everything and holds no keyboard, so the
    // keyboard falls back past it.
    state
        .windows
        .iter()
        .rev()
        .find(|window| {
            window.mapped && window.presentation.shown && !is_camera_inset(state, window.id)
        })
        .map(|window| window.id)
}

/// Resolves client-declared parent, or synthesizes parent linkage for File Explorer file-chooser
/// dialogs (`standing_question_over`) since separate processes never declare parent relationships.
fn parent_of(
    window: &DesktopWindow,
    question: Option<(u64, DesktopApplicationInstance)>,
) -> Option<u64> {
    window.parent.or_else(|| {
        question
            .filter(|(_, instance)| is_question_window(window, *instance))
            .map(|(parent, _)| parent)
            .filter(|parent| *parent != window.id)
    })
}

/// Walks ancestors to the furthest shown window (stopping before undrawn parents with no bar
/// button) and bounds iterations by `state.windows.len()` so cyclic parent declarations leave each
/// window in its own place.
pub(super) fn window_place(state: &DesktopState, target: u64) -> u64 {
    let question = standing_question_over(state);
    let mut place = target;
    let mut at = target;
    for _ in 0..state.windows.len() {
        let ancestor = state
            .windows
            .iter()
            .find(|window| window.id == at)
            .and_then(|window| parent_of(window, question))
            .and_then(|parent| state.windows.iter().find(|window| window.id == parent));
        let Some(ancestor) = ancestor else {
            return place;
        };
        at = ancestor.id;
        if ancestor.mapped {
            place = ancestor.id;
        }
    }
    target
}

/// Whether this window stands in a place of its own, which is what the bars
/// list and what the walk walks.
pub(super) fn window_stands_alone(state: &DesktopState, target: u64) -> bool {
    window_place(state, target) == target
}

/// Returns all transitive descendants in `target`'s place (including File Explorer file-chooser
/// dialogs via `parent_of`), ordered bottom to top.
pub(super) fn window_family(state: &DesktopState, target: u64) -> Vec<u64> {
    window_family_members(state, target, true)
}

/// The canonical root of a family, including parents which have not drawn
/// yet. A broken parent ring leaves the requested window as its own root.
pub(super) fn window_family_root(state: &DesktopState, target: u64) -> u64 {
    let question = standing_question_over(state);
    let mut root = target;
    for _ in 0..state.windows.len() {
        let parent = state
            .windows
            .iter()
            .find(|window| window.id == root)
            .and_then(|window| parent_of(window, question))
            .filter(|parent| state.windows.iter().any(|window| window.id == *parent));
        let Some(parent) = parent else {
            return root;
        };
        root = parent;
    }
    target
}

/// Every canonical descendant in stacking order, including windows still
/// waiting for their first buffer. Membership changes must carry those too.
pub(super) fn window_descendants(state: &DesktopState, target: u64) -> Vec<u64> {
    window_family_members(state, target, false)
}

fn window_family_members(state: &DesktopState, target: u64, mapped_only: bool) -> Vec<u64> {
    let question = standing_question_over(state);
    let parent_of = |window: &DesktopWindow| parent_of(window, question);
    if !state
        .windows
        .iter()
        .any(|window| parent_of(window) == Some(target))
    {
        return Vec::new();
    }
    let mut children = HashMap::<u64, Vec<u64>>::new();
    for window in &state.windows {
        if let Some(parent) = parent_of(window) {
            children.entry(parent).or_default().push(window.id);
        }
    }
    let mut descendants = BTreeSet::new();
    let mut pending = vec![target];
    while let Some(parent) = pending.pop() {
        let Some(direct) = children.get(&parent) else {
            continue;
        };
        for child in direct {
            // A client-declared ring has no end. Visiting each member once
            // keeps the walk bounded, and the target itself is not its own
            // descendant even if following the ring reaches it again.
            if *child != target && descendants.insert(*child) {
                pending.push(*child);
            }
        }
    }
    state
        .windows
        .iter()
        .filter(|window| (!mapped_only || window.mapped) && window.id != target)
        .filter(|window| descendants.contains(&window.id))
        .map(|window| window.id)
        .collect()
}

/// Maps `focused_window` to its place so taskbar/switcher highlight the owning entry even when a
/// child dialog holds keyboard focus.
pub(super) fn focused_window_place(state: &DesktopState) -> Option<u64> {
    state
        .focused_window
        .map(|focused| window_place(state, focused))
}

/// Refuses to minimize windows with no taskbar button (`window_has_button`, e.g. absent/full strip)
/// so they cannot be stranded, and drops pointer grabs and moves focus off the hidden window.
pub(super) fn minimize_window(state: &mut DesktopState, target: u64) {
    if !window_is_shown(state, target) || !window_has_button(state, target) {
        return;
    }
    if let Some(window) = state.windows.iter().find(|window| window.id == target) {
        crate::cue::play_event_at(
            crate::cue::Event::WindowMinimise,
            sound_position(state, window.rectangle),
        );
    }
    // Minimizes all descendants in `target`'s place together so child dialogs are not stranded on
    // screen over a taskbar showing the app minimized.
    for window in window_family(state, target) {
        take_window_off_the_screen(state, window);
    }
    take_window_off_the_screen(state, target);
}

/// Takes one window off the screen: it lets go of whatever the pointer was
/// doing to it, and the keyboard moves on if it was the window holding it.
pub(super) fn take_window_off_the_screen(state: &mut DesktopState, target: u64) {
    let Some(index) = state.windows.iter().position(|window| window.id == target) else {
        return;
    };
    // A theme that minimises with a transition keeps the window drawn on its
    // way to its button; it is put away in every other respect at once.
    particles::window_event(state, particles::Event::WindowMinimise, target);
    start_window_minimise(state, target);
    set_window_minimized(state, index, true);
    update_generation_state(state, |generation| {
        if generation.drag.is_some_and(|drag| drag.window == target) {
            generation.drag = None;
        }
        if generation
            .pending_drag
            .is_some_and(|drag| drag.window == target)
        {
            generation.pending_drag = None;
        }
        if generation
            .resize
            .is_some_and(|resize| resize.window == target)
        {
            generation.resize = None;
        }
    });
    if state.focused_window == Some(target) {
        state.focused_window = topmost_shown_window(state);
    }
}

/// Brings a window the desktop was withholding back, focused and in front. A
/// window that is already on screen is only focused and raised, which is what
/// switching to it means.
pub(super) fn restore_window(state: &mut DesktopState, target: u64) {
    if let Some(index) = state
        .windows
        .iter()
        .position(|window| window.id == target && window.mapped)
    {
        if !state.windows[index].presentation.shown {
            particles::window_event(state, particles::Event::WindowUnminimise, target);
        }
        set_window_minimized(state, index, false);
    }
    focus_and_raise(state, target);
}

/// Restores `target` then its `window_family` in stacking order so the topmost dialog returns in
/// front with keyboard focus.
pub(super) fn reach_window(state: &mut DesktopState, target: u64) {
    restore_window(state, target);
    for window in window_family(state, target) {
        restore_window(state, window);
    }
}

/// Checks `window_place` across outputs (all bars share one list), so windows grouped behind a chip
/// or belonging to an ancestor place count as having a taskbar button.
pub(super) fn window_has_button(state: &DesktopState, target: u64) -> bool {
    let place = window_place(state, target);
    (0..state.outputs.len())
        .filter_map(|output| displayed_bar_projection(state, output))
        .any(|view| {
            view.entries
                .iter()
                .any(|entry| bar_entry_available(state, entry) && entry.windows.contains(&place))
        })
}

pub(super) fn maximize_window(state: &mut DesktopState, target: u64) {
    if !window_is_shown(state, target) {
        return;
    }
    let Some(index) = state.windows.iter().position(|window| window.id == target) else {
        return;
    };
    let Some(area) = window_work_area(state, state.windows[index].rectangle) else {
        return;
    };
    place_window_in_slot(state, target, area, WindowSlot::MAXIMIZED);
    particles::window_event(state, particles::Event::WindowMaximise, target);
}

pub(super) fn unmaximize_window(state: &mut DesktopState, target: u64) {
    if window_is_maximized(state, target) {
        release_window(state, target);
        particles::window_event(state, particles::Event::WindowUnmaximise, target);
    }
}

/// Covers the full output including the bar (unlike maximize) and raises to front; per xdg-shell,
/// fullscreening a maximized window remembers maximization in `refilled` for restore.
pub(super) fn fullscreen_window(state: &mut DesktopState, target: u64) {
    if present_window_fullscreen(state, target) {
        focus_and_raise(state, target);
    }
}

/// Client fullscreen requests must not change keyboard focus; reference layers still constrain
/// stacking.
pub(super) fn present_window_fullscreen(state: &mut DesktopState, target: u64) -> bool {
    if !window_is_shown(state, target) {
        return false;
    }
    let Some(index) = state.windows.iter().position(|window| window.id == target) else {
        return false;
    };
    let Some(screen) = window_screen(state, state.windows[index].rectangle) else {
        return false;
    };
    if !state.windows[index].presentation.fullscreen {
        let previous = state.windows[index].rectangle;
        let filled = state.windows[index].presentation.maximized;
        if filled {
            update_generation_state(state, |generation| {
                generation.refilled.insert(target);
            });
        } else if window_arrangement_of(state, target, previous).is_none() {
            update_generation_state(state, |generation| {
                generation.restored.insert(target, previous);
            });
        }
    }
    state.windows[index].rectangle = screen.rectangle;
    // Only one of the two is ever declared. A client leaving fullscreen is
    // told which state to go back to, and the desktop keeps that answer in
    // `refilled` instead of asking the client to wear both at once.
    state.windows[index].presentation.maximized = false;
    state.windows[index].presentation.fullscreen = true;
    settle_reference_window_stacking(state);
    true
}

/// Takes one window out of fullscreen: back to filling its work area if that
/// is what it was doing when it took the screen, and otherwise back to
/// standing free at the rectangle it left.
pub(super) fn unfullscreen_window(state: &mut DesktopState, target: u64) {
    let Some(index) = state
        .windows
        .iter()
        .position(|window| window.id == target && window.presentation.fullscreen)
    else {
        return;
    };
    let refilled = generation_state(state).refilled.contains(&target);
    state.windows[index].presentation.fullscreen = false;
    update_generation_state(state, |generation| {
        generation.refilled.remove(&target);
    });
    if refilled {
        // Straight back to filling its work area. The free rectangle under
        // both of them is the one the maximization recorded, and it is still
        // recorded, so letting the filling go afterwards still lands there.
        state.windows[index].presentation.maximized = true;
        if let Some(area) = window_work_area(state, state.windows[index].rectangle) {
            state.windows[index].rectangle = area;
        }
        settle_reference_window_stacking(state);
    } else {
        release_window(state, target);
    }
}

/// Drops remembered `restored` rect if it is now off-screen after monitor resize, scale change, or
/// disconnect, keeping the window visible in its filled area.
pub(super) fn release_window(state: &mut DesktopState, target: u64) {
    let Some(index) = state.windows.iter().position(|window| window.id == target) else {
        return;
    };
    state.windows[index].presentation.maximized = false;
    // Standing free is the far end of the whole ladder, so a window let go of
    // from the top of it gives the screen back on the way down and keeps no
    // promise about coming back to the filling it once had.
    state.windows[index].presentation.fullscreen = false;
    let restored = generation_state(state).restored.get(&target).copied();
    update_generation_state(state, |generation| {
        generation.restored.remove(&target);
        generation.refilled.remove(&target);
    });
    let areas = work_areas(state);
    if let Some(restored) = restored.filter(|restored| window_is_reachable(*restored, &areas)) {
        state.windows[index].rectangle = restored;
    }
    settle_reference_window_stacking(state);
}

/// Only free windows record `restored`; moving between slots keeps the original floating rectangle
/// so releasing still returns there.
pub(super) fn place_window_in_slot(
    state: &mut DesktopState,
    target: u64,
    area: Rect,
    slot: WindowSlot,
) {
    let Some(rectangle) = divided_area(state, window_desktop(state, target), area).slot(slot)
    else {
        return;
    };
    let Some(index) = state.windows.iter().position(|window| window.id == target) else {
        return;
    };
    let previous = state.windows[index].rectangle;
    // Moving a fullscreen window into a slot preserves its original `restored` rect while dropping
    // fullscreen and any prior maximization promise.
    let records_free_rectangle = !state.windows[index].presentation.maximized
        && !state.windows[index].presentation.fullscreen
        && window_arrangement_of(state, target, previous).is_none();
    update_generation_state(state, |generation| {
        if records_free_rectangle {
            generation.restored.insert(target, previous);
        }
        generation.refilled.remove(&target);
    });
    state.windows[index].rectangle = rectangle;
    state.windows[index].presentation.maximized = slot == WindowSlot::MAXIMIZED;
    state.windows[index].presentation.fullscreen = false;
    settle_reference_window_stacking(state);
}

/// Restores any arranged window (maximized, half, quarter) before dragging, preserving the
/// pointer's horizontal fraction across width and vertical offset from top edge.
pub(super) fn take_arranged_window_off_its_slot(
    state: &mut DesktopState,
    target: u64,
    button: u32,
    grab: Point,
) -> bool {
    let Some(index) = state
        .windows
        .iter()
        .position(|window| window.id == target && window.mapped && window.presentation.shown)
    else {
        return false;
    };
    let filled = state.windows[index].rectangle;
    let arranged = state.windows[index].presentation.maximized
        || state.windows[index].presentation.fullscreen
        || window_arrangement_of(state, target, filled).is_some();
    if !arranged {
        return false;
    }
    release_window(state, target);
    // Re-index after release_window, which may re-stack the family below reference layers.
    let Some(index) = state.windows.iter().position(|window| window.id == target) else {
        return false;
    };
    let restored = state.windows[index].rectangle;
    if restored == filled {
        return false;
    }
    let across = ((grab.x - f64::from(filled.x)) / f64::from(filled.width.max(1))).clamp(0.0, 1.0)
        * f64::from(restored.width);
    let below = (grab.y - f64::from(filled.y)).clamp(0.0, f64::from((restored.height - 1).max(0)));
    let drag = WindowDrag {
        drag_id: None,
        window: target,
        button,
        offset_x: across,
        offset_y: below,
    };
    if let Some(placed) = dragged_rectangle(restored, state.pointer, drag, &shell_outputs(state)) {
        state.windows[index].rectangle = placed;
    }
    true
}

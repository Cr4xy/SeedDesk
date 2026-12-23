use super::*;

#[cfg(test)]
pub(super) fn migrate_state(state: DesktopState) -> DesktopState {
    migrated(state, Composition::Now)
}

/// Settles state without composing (for callers about to mutate and compose): a 4K Start menu
/// produces ~25,000 anti-aliased runs, so composing twice wastes a pass and full-shell content hash
/// while blocking the broker's frame loop.
#[cfg(test)]
pub(super) fn migrated_for_a_change(state: DesktopState) -> DesktopState {
    migrated(state, Composition::Deferred)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Composition {
    Now,
    Deferred,
}

/// Settles cross-generation bar/chooser state: resets a window menu scrolled before the top and
/// retires an accepted portal file chooser into its receipt.
pub(super) fn settle_transient_bar_and_chooser_state(state: &mut DesktopState) {
    let needs_scroll_fix = generation_state(state)
        .window_menu
        .as_ref()
        .is_some_and(|menu| menu.scroll.is_some_and(|offset| offset < 0));
    let needs_chooser_retire = generation_state(state)
        .portal_file_chooser
        .as_ref()
        .is_some_and(|chooser| {
            chooser
                .transfer
                .as_ref()
                .is_some_and(|transfer| transfer.phase == FileSelectionPhase::Accepted)
        });
    if !needs_scroll_fix && !needs_chooser_retire {
        return;
    }
    let mut generation = owned_generation_state(state);
    if needs_scroll_fix {
        if let Some(menu) = generation.window_menu.as_mut() {
            if menu.scroll.is_some_and(|offset| offset < 0) {
                menu.scroll = None;
            }
        }
    }
    if needs_chooser_retire {
        let chooser = generation
            .portal_file_chooser
            .take()
            .expect("accepted file chooser matched");
        if let (Some(window), Some(transfer)) = (chooser.window, chooser.transfer) {
            if valid_file_selection_transfer_id(&transfer.id) {
                remember_accepted_file_selection(
                    &mut generation,
                    chooser.ticket,
                    window,
                    transfer.id,
                );
            }
        }
    }
    write_generation_state(state, generation);
}

#[derive(Clone)]
struct MigrationKey {
    protocol_rev: u64,
    persistent_version: u64,
    persistent_is_null: bool,
    generation_policy_version: u64,
    generation_is_null: bool,
    warnings: Arc<Vec<Warning>>,
    tray: Rc<Vec<PublishedIcon>>,
    desktop_dir: Option<DesktopDirectorySnapshot>,
    appearance_snapshot: seeddesk_ui::appearance::Snapshot,
    theme: Arc<seeddesk_ui::appearance::theme::Theme>,
    color_profile_revision: u64,
}

impl MigrationKey {
    fn capture(state: &DesktopState) -> Self {
        Self {
            protocol_rev: state.migration_protocol_revision(),
            persistent_version: state.persistent_state.version(),
            persistent_is_null: state.persistent_state.is_null(),
            generation_policy_version: state.generation_state.policy_version(),
            generation_is_null: state.generation_state.is_null(),
            warnings: current_warnings_arc(),
            tray: current_tray_rc(),
            desktop_dir: desktop_directory_snapshot(),
            appearance_snapshot: seeddesk_ui::appearance::current(),
            theme: seeddesk_ui::appearance::theme::current(),
            color_profile_revision: color_profile_revision(),
        }
    }

    fn mismatch_reason(&self, state: &DesktopState) -> Option<&'static str> {
        if self.protocol_rev != state.migration_protocol_revision() {
            return Some("protocol_rev");
        }
        if self.persistent_version != state.persistent_state.version() {
            return Some("persistent_version");
        }
        if self.persistent_is_null != state.persistent_state.is_null() {
            return Some("persistent_is_null");
        }
        if self.generation_policy_version != state.generation_state.policy_version() {
            return Some("generation_policy_version");
        }
        if self.generation_is_null != state.generation_state.is_null() {
            return Some("generation_is_null");
        }
        if self.color_profile_revision != color_profile_revision() {
            return Some("color_profile_revision");
        }
        if !Arc::ptr_eq(&self.warnings, &current_warnings_arc()) {
            return Some("warnings_ptr");
        }
        if !Rc::ptr_eq(&self.tray, &current_tray_rc()) {
            return Some("tray_ptr");
        }
        if self.desktop_dir != desktop_directory_snapshot() {
            return Some("desktop_dir");
        }
        if !Arc::ptr_eq(&self.theme, &seeddesk_ui::appearance::theme::current()) {
            return Some("theme_ptr");
        }
        if self.appearance_snapshot != seeddesk_ui::appearance::current() {
            return Some("appearance_snapshot");
        }
        None
    }
}

thread_local! {
    static LAST_MIGRATED: RefCell<Option<MigrationKey>> = const { RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static MIGRATION_RUNS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static MIGRATION_SKIPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static MIGRATION_MISS_REASON: std::cell::Cell<&'static str> = const { std::cell::Cell::new("none") };
}

pub(super) fn invalidate_migration_cache() {
    LAST_MIGRATED.with(|last| *last.borrow_mut() = None);
}

#[cfg(test)]
pub(super) fn reset_migration_counters() {
    MIGRATION_RUNS.with(|runs| runs.set(0));
    MIGRATION_SKIPS.with(|skips| skips.set(0));
    MIGRATION_MISS_REASON.with(|reason| reason.set("none"));
}

#[cfg(test)]
pub(super) fn migration_runs() -> u64 {
    MIGRATION_RUNS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn migration_skips() -> u64 {
    MIGRATION_SKIPS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn last_migration_miss_reason() -> &'static str {
    MIGRATION_MISS_REASON.with(std::cell::Cell::get)
}

fn migration_precondition_blocker(state: &DesktopState) -> Option<&'static str> {
    if state.generation_state.is_null() {
        return Some("generation_state_null");
    }
    if state.power.lock_required {
        return Some("lock_required");
    }
    if lock_secret_length() != 0 {
        return Some("lock_secret");
    }
    if notifications::events_pending() {
        return Some("notifications_pending");
    }
    if tray_changed() {
        return Some("tray_changed");
    }
    if tray_moving() {
        return Some("tray_moving");
    }
    if tray_menu_state().is_some() {
        return Some("tray_menu");
    }
    if bar_settle_wait().is_some() {
        return Some("bar_settle_wait");
    }
    if seeddesk_ui::appearance::settling() {
        return Some("appearance_settling");
    }
    let generation = generation_state(state);
    if generation.locked() {
        return Some("locked");
    }
    if generation.authentication.is_some() {
        return Some("authentication");
    }
    if generation.bar_open.is_some() {
        return Some("bar_open");
    }
    if generation.peek.is_some() {
        return Some("peek");
    }
    if generation.task_drag_hover.is_some() {
        return Some("task_drag_hover");
    }
    if generation.drag.is_some()
        || generation.pending_drag.is_some()
        || generation.resize.is_some()
        || generation.bar_drag.is_some()
    {
        return Some("drag_or_resize");
    }
    if generation.autoscroll.is_some() {
        return Some("autoscroll");
    }
    if generation.window_menu.is_some()
        || generation.desktop_menu.is_some()
        || generation.bar_menu.is_some()
        || generation.status_menu.is_some()
        || generation.menu_output.is_some()
    {
        return Some("open_menu");
    }
    if generation.notification_center.is_some() || !generation.notifications.popups.is_empty() {
        return Some("notifications_open");
    }
    if generation.calendar.is_some()
        || generation.time_settings.is_some()
        || generation.settings.is_some()
        || generation.volume.is_some()
        || generation.feedback.is_some()
        || generation.warning_window.is_some()
        || generation.switcher.is_some()
    {
        return Some("open_panel");
    }
    if generation.snip.is_some()
        || generation.portal_color.is_some()
        || generation.widget_picker.is_some()
        || generation.shutdown.is_some()
        || generation.cancel_restored_shutdown.is_some()
        || !generation.closing.is_empty()
        || generation.ui_inventory.is_some()
    {
        return Some("modal_or_shutdown");
    }
    if !generation.attention_windows.is_empty()
        || !generation.attention_flash.is_empty()
        || !generation.foreground_launches.is_empty()
        || !generation.window_recovery.windows.is_empty()
    {
        return Some("window_transient");
    }
    if generation.portal_file_chooser.is_some()
        || generation.portal_print.is_some()
        || !generation.portal_print_completions.is_empty()
        || questions_waiting(&generation)
        || generation.display_color.trial.is_some()
    {
        return Some("portal_or_color_trial");
    }
    None
}

pub(super) fn migrate_state_if_needed(
    state: &mut DesktopState,
    composition: Composition,
    external_change: bool,
    held: HeldComposition,
) {
    let miss_reason: &'static str = if external_change {
        "external_change"
    } else if let Some(blocker) = migration_precondition_blocker(state) {
        blocker
    } else {
        let (_, warnings_changed) = refresh_warnings_with_change(state);
        let tray_active = refresh_tray_with_change();
        if warnings_changed {
            "warnings_changed"
        } else if tray_active {
            "tray_active"
        } else if notifications::events_pending() {
            "notifications_pending_post"
        } else {
            let key_miss = LAST_MIGRATED.with(|last| match last.borrow().as_ref() {
                None => Some("no_last_migrated"),
                Some(key) => key.mismatch_reason(state),
            });
            if let Some(reason) = key_miss {
                reason
            } else {
                #[cfg(test)]
                MIGRATION_SKIPS.with(|skips| skips.set(skips.get() + 1));
                match composition {
                    Composition::Now => {
                        refresh_locale(state);
                        refresh_scene_for_request(state, held);
                    }
                    Composition::Deferred => {
                        state.set_wake_after_micros(None);
                    }
                }
                return;
            }
        }
    };
    #[cfg(test)]
    MIGRATION_MISS_REASON.with(|reason| reason.set(miss_reason));
    let _ = miss_reason;
    migrate_state_in_place(state, composition);
}

#[cfg(test)]
pub(super) fn migrated(mut state: DesktopState, composition: Composition) -> DesktopState {
    migrate_state_in_place(&mut state, composition);
    state
}

pub(super) fn migrate_state_in_place(state: &mut DesktopState, composition: Composition) {
    #[cfg(test)]
    MIGRATION_RUNS.with(|runs| runs.set(runs.get() + 1));
    let _measured = measured(SAMPLE_STATE_MIGRATE);
    invalidate_scene_refresh_cache();
    settle_keyboard_capture(state);
    // Before anything lays the Start menu out, so its Clipboard heading lists
    // the history this request carries.
    sync_clipboard_menu_rows(state);
    // Everything below asks what is in the status area, so both kinds of
    // asynchronously gathered state are settled first and stay settled for
    // the whole request.
    let warnings_ready = refresh_warnings(state);
    refresh_tray();
    // Before any bar state is read or composed.
    settle_transient_bar_and_chooser_state(state);
    if generation_state(state)
        .foreground_launches
        .iter()
        .any(|launch| launch.launch_context == 0)
    {
        update_generation_state(state, |generation| {
            generation
                .foreground_launches
                .retain(|launch| launch.launch_context != 0)
        });
    }
    // Before anything reads the lock, so what the screen draws is measured
    // against the passphrase this process really holds rather than against a
    // count some earlier generation left in the state.
    restore_power_lock(state, false);
    settle_lock(state);
    // Credentials never cross broker round trips (only auth display metadata does); repairs only
    // the output after hotplug, as generation restore has already discarded the old process's
    // conversation.
    settle_polkit_prompt(state);
    // Fold off-thread bus events only here so untrusted senders cannot stall input or composition.
    refresh_notifications(state);
    settle_notification_policy(state);
    settle_color_policy(state);
    state.appearance = desktop_appearance(state);
    let outputs = shell_outputs(state);
    let mut generation = generation_state(state);
    if generation.locked()
        && (generation.notification_center.is_some() || !generation.notifications.popups.is_empty())
    {
        update_generation_state(state, |generation| {
            generation.notification_center = None;
            generation.notifications.popups.clear();
        });
        generation = generation_state(state);
    }
    if generation.notification_center.is_some_and(|center| {
        !outputs
            .get(center.output)
            .copied()
            .is_some_and(ShellOutput::shows_bar)
    }) {
        update_generation_state(state, |generation| {
            generation.notification_center = None;
        });
        generation = generation_state(state);
    }
    let shutdown_output = match generation.shutdown.as_ref() {
        Some(ShutdownState::Confirmation(confirmation)) => Some(confirmation.output),
        Some(ShutdownState::Running(transaction)) => Some(transaction.output),
        None => None,
    };
    if shutdown_output.is_some_and(|index| index >= outputs.len()) && !outputs.is_empty() {
        let replacement = shutdown_output_index(state, usize::MAX);
        update_generation_state(state, |generation| match generation.shutdown.as_mut() {
            Some(ShutdownState::Confirmation(confirmation)) => {
                confirmation.output = replacement;
            }
            Some(ShutdownState::Running(transaction)) => transaction.output = replacement,
            None => {}
        });
        generation = generation_state(state);
    }
    if generation
        .menu_output
        .is_some_and(|index| !outputs.get(index).is_some_and(|output| output.shows_bar()))
    {
        update_generation_state(state, |generation| generation.menu_output = None);
        generation = generation_state(state);
    }
    // Dismisses the volume panel if its output was unplugged so a reused screen index never leaves
    // it on a different display.
    if generation
        .volume
        .is_some_and(|notice| outputs.get(notice.output).is_none())
    {
        update_generation_state(state, |generation| generation.volume = None);
        generation = generation_state(state);
    }
    // A settings panel outlives neither the output that showed it nor the
    // display inventory it was editing. Applying a configuration changes both,
    // and so does a hotplug, so the panel is rebuilt rather than repaired.
    if generation.settings.as_ref().is_some_and(|settings| {
        settings.displays.len() != state.displays.len() + state.disabled_displays.len()
            || settings.connectors.len() != settings.displays.len()
            || settings.selected >= settings.connectors.len()
            || settings.connectors.iter().any(|name| {
                !state
                    .displays
                    .iter()
                    .chain(&state.disabled_displays)
                    .any(|display| &display.name == name)
            })
            || !outputs
                .get(settings.output)
                .copied()
                .is_some_and(|output| settings_layout(output).is_some())
    }) {
        update_generation_state(state, |generation| generation.settings = None);
        generation = generation_state(state);
    }
    if generation.calendar.is_some_and(|calendar| {
        !is_calendar_month(calendar.year, calendar.month)
            || !outputs
                .get(calendar.output)
                .copied()
                .is_some_and(|output| calendar_layout(output).is_some())
    }) {
        update_generation_state(state, |generation| generation.calendar = None);
        generation = generation_state(state);
    }
    if generation.time_settings.is_some()
        && (generation.locked() || time_settings_layout(state).is_none())
    {
        update_generation_state(state, |g| g.time_settings = None);
        generation = generation_state(state);
    }
    if generation.calendar_focus >= 3
        || generation
            .time_settings
            .as_ref()
            .is_some_and(|s| s.selected >= if s.calendar { 11 } else { 9 })
    {
        update_generation_state(state, |g| {
            g.calendar_focus %= 3;
            if let Some(s) = &mut g.time_settings {
                s.selected %= if s.calendar { 11 } else { 9 };
            }
        });
        generation = generation_state(state);
    }
    // A warning window outlives neither the output it stood on nor the
    // warnings it was showing.  Its first row is clamped as the snapshot
    // shrinks so a later source update never leaves an open empty page.
    settle_warning_window(state, &outputs, warnings_ready);
    // The snipping tool outlives neither the screen its toolbar stands on nor
    // a desktop that has just been curtained: both take away the very thing
    // the tool was opened to copy.
    if generation.snip.as_ref().is_some_and(|snip| {
        generation.locked()
            || snip.output >= state.outputs.len()
            || snip.outputs != state.outputs
            || state
                .appearance
                .held_desktop_frame
                .is_none_or(|held| held.frame != snip.frame)
    }) {
        update_generation_state(state, |generation| generation.snip = None);
        state.appearance.held_desktop_frame = None;
        generation = generation_state(state);
    }
    if generation.widget_picker.as_ref().is_some_and(|picker| {
        generation.locked()
            || picker.selected >= picker.inspection.nodes.len()
            || validate_widget_inspection(&picker.inspection).is_err()
    }) {
        update_generation_state(state, |generation| {
            generation.widget_picker = None;
        });
        generation = generation_state(state);
    }
    if generation.locked() || generation.authentication.is_some() {
        // Security invariant: lock screen and auth prompts hold exclusive keyboard focus across
        // reloads and broker focus updates so background windows never receive typed passphrases.
        state.focused_window = None;
    }
    // Must run before placement and window policy so arriving windows on inactive desktops are
    // hidden before taking focus, bar buttons, or active-desktop layout.
    settle_virtual_desktops(state);
    // Before anything is laid out against a work area, so every window is
    // where the bar's new place puts it.
    settle_bar_edges(state);
    // After membership, so the drop-down terminal's window is given every
    // desktop and the layer above the others, and before arriving windows
    // are placed, so it is laid across the top of its screen instead.
    settle_dropdown_terminal(state);
    // The same for the camera inset, which is laid into the corner of what is
    // being recorded rather than where an ordinary Camera window would open.
    settle_camera_inset(state);
    settle_scratchpad(state);
    // Must precede off-screen recovery: newly arrived windows sit on a broker placeholder rectangle
    // until arrival placement positions them.
    settle_arriving_windows(state);
    // After arrival placement, so a rule moves a window from where it would
    // have opened, and before the tiles settle, so a window a rule keeps out
    // of them never takes a tile first.
    settle_window_rules(state);
    // After the rules, so a window started from a saved arrangement stands
    // where it was saved even where a rule names its program.
    settle_startup_arrangements(state);
    // Runs on every request so windows stranded off-screen by display removal, resize, rescale,
    // move, or cross-generation state are returned to the nearest work area.
    let areas = outputs.iter().copied().map(work_area).collect::<Vec<_>>();
    for window in &mut state.windows {
        window.rectangle = recovered_window_rectangle(window.rectangle, &areas);
    }
    settle_window_presentation(state);
    // Before tiling, so the tab in front of each group is the one in its
    // tile, and after it the tabs behind stand in that tile too.
    settle_tab_groups(state);
    settle_tiling(state);
    place_hidden_tabs(state);
    settle_keyboard_resize(state);
    settle_window_attention(state);
    // Pass pre-settle generation snapshot: nothing above mutates switcher or curtain.
    settle_switcher(state, &generation);
    // The strip's order is settled after presentation, so a window the bar has
    // just taken back — or one that just appeared — joins the remembered places
    // before the scene is drawn from them.
    settle_bar_order(state);
    settle_bar_scroll_state(state);
    synchronize_bar_projections(state);
    synchronize_window_menu(state);
    synchronize_tray_menu(state);
    synchronize_notification_center(state);
    synchronize_portal_indicators(state);
    retire_unavailable_desktop_menu(state);
    synchronize_desktop_grid(state);
    match composition {
        Composition::Now => {
            refresh_locale(state);
            refresh_scene(state);
        }
        Composition::Deferred => {
            settle_desktop(state);
        }
    }
    if !state.generation_state.is_null() {
        LAST_MIGRATED.with(|last| *last.borrow_mut() = Some(MigrationKey::capture(state)));
    } else {
        invalidate_migration_cache();
    }
}

/// Focuses arriving windows only for desktop launches, dialogs of the focused window, or
/// same-program new windows; others request attention. Modeled as an event so generation restarts
/// do not replay focus changes while broker queueing classifies racing arrivals once.
pub(super) fn handle_window_arrival(
    state: &mut DesktopState,
    target: u64,
    desktop_initiated: bool,
) {
    let Some(parent) = state
        .windows
        .iter()
        .find(|window| window.id == target)
        .map(|window| window.parent)
    else {
        return;
    };
    // Consume the launch token unconditionally so this window spends it even if denied focus.
    let launched_for_the_program_in_use = take_foreground_launch(state, target);
    // The camera inset is a picture standing over the desktop, never a window
    // anybody types into, so it neither takes the keyboard nor asks for it.
    if is_camera_inset(state, target) {
        return;
    }
    let generation = generation_state(state);
    // Print dialog can claim focus before its parent maps; keep the dialog above it.
    let print_parent = a_portal_dialog_holds_the_keyboard(state)
        && generation
            .portal_print
            .as_ref()
            .is_some_and(|print| print.parent_window == Some(target));
    let foreground = !generation.locked()
        && generation.authentication.is_none()
        && (print_parent || !a_portal_dialog_holds_the_keyboard(state))
        && (print_parent
            || desktop_initiated
            || launched_for_the_program_in_use
            || nothing_holds_the_keyboard(state)
            || parent.is_some_and(|parent| {
                focused_window_place(state) == Some(window_place(state, parent))
            })
            || state
                .focused_window
                .is_some_and(|focused| arriving_window_continues(state, target, focused))
            || arriving_window_answers_a_close(state, target, parent));
    if foreground {
        focus_arriving_window(state, target);
        if generation.attention_windows.contains(&target) {
            update_generation_state(state, |generation| {
                generation
                    .attention_windows
                    .retain(|window| *window != target);
            });
        }
    } else {
        request_window_attention(state, target);
        keep_the_window_in_use_in_front(state, target);
    }
}

/// Raise the focused window rather than lowering the arrival so arrival stays above older windows.
fn keep_the_window_in_use_in_front(state: &mut DesktopState, arrived: u64) {
    let Some(focused) = state.focused_window else {
        return;
    };
    if window_place(state, focused) == window_place(state, arrived) {
        return;
    }
    raise_window_stack(state, focused);
}

/// When nothing holds focus, an unasked-for arrival still receives focus so a sole window is never
/// left untypeable (and unreachable via switcher, which needs >1 window).
fn nothing_holds_the_keyboard(state: &DesktopState) -> bool {
    state
        .focused_window
        .is_none_or(|focused| !window_may_hold_focus(state, focused))
}

/// Whether a window is what its program has to say to being closed, such as a question about
/// unsaved work: the window the person closed gave the keyboard on, where it still is.
fn arriving_window_answers_a_close(state: &DesktopState, target: u64, parent: Option<u64>) -> bool {
    closing_windows_that_gave_the_keyboard_to(state.focused_window)
        .into_iter()
        .any(|closing| {
            parent.is_some_and(|parent| window_place(state, parent) == window_place(state, closing))
                || arriving_window_continues(state, target, closing)
        })
}

/// Continues the program of `in_use` via same connection (requiring non-empty identity so silent launch
/// helpers cannot steal focus from SeedTerm and strand a file dialog) or same per-launch X11 server
/// (X11 lacks activation tokens and apps like `xev` set no class).
fn arriving_window_continues(state: &DesktopState, target: u64, in_use: u64) -> bool {
    let Some(arriving_window) = state.windows.iter().find(|window| window.id == target) else {
        return false;
    };
    let place = window_place(state, in_use);
    let in_use_window = state
        .windows
        .iter()
        .find(|window| window.id == place)
        .or_else(|| {
            (place != in_use)
                .then(|| state.windows.iter().find(|window| window.id == in_use))
                .flatten()
        });
    let Some(in_use_window) = in_use_window else {
        return false;
    };
    // Require declared client_app_id; fallback Own() let transient job windows steal focus and
    // strand dialogs.
    let both_declared = !arriving_window.client_app_id.trim().is_empty()
        && !in_use_window.client_app_id.trim().is_empty();
    let same_connection = both_declared
        && arriving_window.client_connection != 0
        && arriving_window.client_connection == in_use_window.client_connection;
    let x11_of_the_same_launch = is_x11_window(arriving_window)
        && arriving_window.application_instance.is_some()
        && arriving_window.application_instance == in_use_window.application_instance;
    same_connection || x11_of_the_same_launch
}

/// Whether a window is an X11 client's. The broker says so in the one public
/// handle every X11 window carries — its XID — which this desktop can read and
/// never write.
fn is_x11_window(window: &DesktopWindow) -> bool {
    window
        .external_parent_handles
        .iter()
        .any(|handle| handle.starts_with("x11:"))
}

/// Prevents same-program sibling windows or transient helpers from stealing focus while a portal
/// dialog is active, which could leave the broker with a dangling parent overlay if the sibling
/// closes.
pub(super) fn a_portal_dialog_holds_the_keyboard(state: &DesktopState) -> bool {
    print_claims_keyboard(state)
}

fn focus_arriving_window(state: &mut DesktopState, window: u64) {
    if window_may_hold_focus(state, window) {
        // Set focused_window directly (arrival is already top-most) to preserve dialog-family order
        // and activate unmapped toplevels.
        state.focused_window = Some(window);
        settle_reference_window_stacking(state);
    }
}

/// Clears attention for the focused bar group and prunes dead clients; called centrally before
/// scene composition so all focus paths share the bar's grouping model.
pub(super) fn settle_window_attention(state: &mut DesktopState) {
    if state.generation_state.is_null() {
        return;
    }
    let current = generation_state(state);
    if current.attention_windows.is_empty() {
        return;
    }
    let live = state
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    let focused = focused_window_place(state);
    let places = state
        .windows
        .iter()
        .map(|window| (window.id, window_place(state, window.id)))
        .collect::<BTreeMap<_, _>>();
    let needs_change = current.attention_windows.len() > MAX_ATTENTION_WINDOWS
        || current.attention_windows.iter().any(|window| {
            !live.contains(window)
                || focused.is_some_and(|focused| places.get(window).copied() == Some(focused))
        });
    if !needs_change {
        return;
    }
    update_generation_state(state, |generation| {
        generation.attention_windows.retain(|window| {
            live.contains(window)
                && focused.is_none_or(|focused| places.get(window).copied() != Some(focused))
        });
        generation.attention_windows.truncate(MAX_ATTENTION_WINDOWS);
    });
}

pub(super) fn request_window_attention(state: &mut DesktopState, target: u64) {
    update_generation_state(state, |generation| {
        if generation.attention_windows.len() < MAX_ATTENTION_WINDOWS
            || generation.attention_windows.contains(&target)
        {
            generation
                .attention_windows
                .retain(|window| *window != target);
            generation.attention_windows.push(target);
            start_attention_flash(generation, target);
        }
    });
}

/// Applies broker-validated activation: never interrupts lock curtain or switches desktops (marks
/// attention instead); on the active desktop restores, raises, and focuses even unmapped
/// first-frame surfaces.
pub(super) fn activate_window(state: &mut DesktopState, target: u64) {
    let exists = state.windows.iter().any(|window| window.id == target);
    if !exists {
        return;
    }
    let generation = generation_state(state);
    if generation.locked()
        || generation.authentication.is_some()
        || generation
            .desktops
            .windows
            .get(&target)
            .is_some_and(|_| !generation.window_on_shown_desktop(target))
    {
        request_window_attention(state, target);
        return;
    }
    if state
        .windows
        .iter()
        .any(|window| window.id == target && window.mapped)
    {
        reach_window(state, target);
    } else {
        // Raises and focuses even before the first frame appears so windows stacked during startup
        // do not cover it when it maps.
        state.focused_window = Some(target);
        raise_window_stack(state, target);
    }
    settle_window_attention(state);
}

/// Re-clamps maximized/fullscreen windows to current outputs, restores non-locked withheld windows
/// that lost their bar button so they aren't stranded, clears focus on withheld windows, and drops
/// saved rects on unmaximized free windows.
pub(super) fn settle_window_presentation(state: &mut DesktopState) {
    for index in 0..state.windows.len() {
        if state.windows[index].presentation.fullscreen {
            if let Some(screen) = window_screen(state, state.windows[index].rectangle) {
                state.windows[index].rectangle = screen.rectangle;
            }
            continue;
        }
        if !state.windows[index].presentation.maximized {
            continue;
        }
        if let Some(area) = window_work_area(state, state.windows[index].rectangle) {
            state.windows[index].rectangle = area;
        }
    }
    // The lock screen takes the bars down with everything else, but unlocking
    // brings every button back, so nothing withheld is stranded meanwhile.
    let locked = generation_state(state).locked();
    let active = windows_on_active_desktop(state);
    let stranded = state
        .windows
        .iter()
        .filter(|window| !locked && active.contains(&window.id) && !window.presentation.shown)
        .map(|window| window.id)
        .filter(|window| !window_has_button(state, *window))
        // The drop-down terminal, the scratchpad and their dialogs have no
        // button and are not stranded: a key is their way back. The camera
        // inset is on every desktop and has none either.
        .filter(|window| !reached_by_its_key(state, window_place(state, *window)))
        .filter(|window| !is_camera_inset(state, *window))
        .collect::<Vec<_>>();
    for window in stranded {
        if let Some(index) = state.windows.iter().position(|entry| entry.id == window) {
            set_window_minimized(state, index, false);
        }
    }
    if generation_state(state).locked() || generation_state(state).authentication.is_some() {
        state.focused_window = None;
    } else if state
        .focused_window
        .is_some_and(|focused| !window_may_hold_focus(state, focused))
    {
        state.focused_window = topmost_shown_window(state);
    }
    settle_slot_dividers(state);
    let arranged = state
        .windows
        .iter()
        .filter(|window| {
            window.presentation.maximized
                || window.presentation.fullscreen
                || window_arrangement_of(state, window.id, window.rectangle).is_some()
        })
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    if generation_state(state)
        .restored
        .keys()
        .any(|window| !arranged.contains(window))
    {
        update_generation_state(state, |generation| {
            generation
                .restored
                .retain(|window, _| arranged.contains(window));
        });
    }
    // The promise to give a maximization back outlives nothing but the
    // fullscreen that made it: a window that left the screen by some other
    // road, or that is not there any more, is owed nothing.
    let fullscreen = state
        .windows
        .iter()
        .filter(|window| window.presentation.fullscreen)
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    if generation_state(state)
        .refilled
        .iter()
        .any(|window| !fullscreen.contains(window))
    {
        update_generation_state(state, |generation| {
            generation
                .refilled
                .retain(|window| fullscreen.contains(window));
        });
    }
}

pub(super) fn rectangle_fits(rectangle: Rect, output: Rect) -> bool {
    rectangle.width > 0
        && rectangle.height > 0
        && rectangle.x >= output.x
        && rectangle.y >= output.y
        && rectangle
            .x
            .checked_add(rectangle.width)
            .is_some_and(|right| right <= output.right())
        && rectangle
            .y
            .checked_add(rectangle.height)
            .is_some_and(|bottom| bottom <= output.bottom())
}

pub(super) fn span_gap(start: i32, length: i32, other: i32, other_length: i32) -> i64 {
    let before = i64::from(other) - (i64::from(start) + i64::from(length));
    let after = i64::from(start) - (i64::from(other) + i64::from(other_length));
    before.max(after).max(0)
}

/// Required on-screen overlap ([`WINDOW_KEPT_ON_SCREEN`], clamped to both window and work-area
/// size) so work areas smaller than the margin still hold windows.
pub(super) fn kept_on_screen(rectangle: Rect, area: Rect) -> (i32, i32) {
    (
        WINDOW_KEPT_ON_SCREEN.min(rectangle.width).min(area.width),
        WINDOW_KEPT_ON_SCREEN.min(rectangle.height).min(area.height),
    )
}

/// Enforces a grabbable overlap inside a work area (excluding bars) above the broker's 1px
/// output-touch floor, preventing windows stranded with 1px showing or hidden behind a bar.
pub(super) fn window_is_reachable(rectangle: Rect, areas: &[Rect]) -> bool {
    rectangle.width > 0
        && rectangle.height > 0
        && areas.iter().any(|area| {
            let (across, down) = kept_on_screen(rectangle, *area);
            span_overlap(rectangle.x, rectangle.width, area.x, area.width) >= i64::from(across)
                && span_overlap(rectangle.y, rectangle.height, area.y, area.height)
                    >= i64::from(down)
        })
}

/// Moves an unreachable window by the minimum distance to satisfy [`window_is_reachable`] against
/// the nearest work area, keeping multi-monitor drags on their adjacent screen rather than snapping
/// to primary.
pub(super) fn placed_within_reach(rectangle: Rect, areas: &[Rect]) -> Rect {
    if areas.is_empty() || window_is_reachable(rectangle, areas) {
        return rectangle;
    }
    areas
        .iter()
        .map(|area| {
            let (across, down) = kept_on_screen(rectangle, *area);
            let placed = Rect {
                x: clamped_coordinate(
                    rectangle.x,
                    i64::from(area.x) + i64::from(across) - i64::from(rectangle.width),
                    i64::from(area.right()) - i64::from(across),
                ),
                y: clamped_coordinate(
                    rectangle.y,
                    i64::from(area.y) + i64::from(down) - i64::from(rectangle.height),
                    i64::from(area.bottom()) - i64::from(down),
                ),
                ..rectangle
            };
            (moved_distance(rectangle, placed), placed)
        })
        .min_by_key(|(distance, _)| *distance)
        .map_or(rectangle, |(_, placed)| placed)
}

pub(super) fn clamped_coordinate(coordinate: i32, low: i64, high: i64) -> i32 {
    let held = i64::from(coordinate).clamp(low, low.max(high));
    i32::try_from(held.clamp(i64::from(i32::MIN), i64::from(i32::MAX)))
        .expect("a coordinate held inside the i32 range is an i32")
}

/// Uses i128 because summing two squared i32 spans can exceed i64.
pub(super) fn moved_distance(from: Rect, to: Rect) -> i128 {
    let across = i128::from(to.x) - i128::from(from.x);
    let down = i128::from(to.y) - i128::from(from.y);
    across * across + down * down
}

/// Unlike [`placed_within_reach`] (which allows a user-dragged sliver), display-change/migration
/// recovery fits unreachable windows wholly inside and bounded by the nearest work area.
pub(super) fn recovered_window_rectangle(rectangle: Rect, areas: &[Rect]) -> Rect {
    if areas.is_empty() || window_is_reachable(rectangle, areas) {
        return rectangle;
    }
    let Some(area) = areas
        .iter()
        .copied()
        .min_by_key(|area| nearest_area_distance(rectangle, *area))
    else {
        return rectangle;
    };
    let width = rectangle.width.clamp(1, area.width.max(1));
    let height = rectangle.height.clamp(1, area.height.max(1));
    Rect {
        x: rectangle
            .x
            .clamp(area.x, (area.right() - width).max(area.x)),
        y: rectangle
            .y
            .clamp(area.y, (area.bottom() - height).max(area.y)),
        width,
        height,
    }
}

pub(super) fn nearest_area_distance(rectangle: Rect, area: Rect) -> i128 {
    let across = i128::from(span_gap(rectangle.x, rectangle.width, area.x, area.width));
    let down = i128::from(span_gap(rectangle.y, rectangle.height, area.y, area.height));
    across * across + down * down
}

pub(super) fn application_placement(
    pointer: Point,
    outputs: &[ShellOutput],
    requested_width: i32,
    requested_height: i32,
) -> Option<Rect> {
    let area = outputs
        .iter()
        .copied()
        .find(|output| output.rectangle.contains(pointer))
        .map(work_area)?;
    Some(centered_on_point(
        area,
        pointer,
        requested_width,
        requested_height,
    ))
}

pub(super) fn centered_on_point(
    area: Rect,
    middle: Point,
    requested_width: i32,
    requested_height: i32,
) -> Rect {
    let width = requested_width.min(area.width);
    let height = requested_height.min(area.height);
    let desired_x = middle.x.round() as i32 - width / 2;
    let desired_y = middle.y.round() as i32 - height / 2;
    Rect {
        x: desired_x.clamp(area.x, area.right() - width),
        y: desired_y.clamp(area.y, area.bottom() - height),
        width,
        height,
    }
}

/// Centers unplaced arrivals (client dialogs on parent; others on launch screen or pointer screen)
/// once via `placed_windows` so later user moves stick; desktop-sized launches keep their requested
/// rect.
pub(super) fn settle_arriving_windows(state: &mut DesktopState) {
    let answered = generation_state(state).placed_windows.clone();
    let live = state
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    let mut placed = answered
        .iter()
        .copied()
        .filter(|id| live.contains(id))
        .collect::<BTreeSet<_>>();
    for index in 0..state.windows.len() {
        let window = &state.windows[index];
        let id = window.id;
        if placed.contains(&id) || !awaits_placement(window) {
            continue;
        }
        // A desktop with no screen to put the window on has placed nothing,
        // and asks again on the request after a display arrives.
        if let Some(rectangle) = arrival_rectangle(state, index) {
            state.windows[index].rectangle = rectangle;
            placed.insert(id);
        }
    }
    if placed != answered {
        update_generation_state(state, |generation| generation.placed_windows = placed);
    }
}

/// Un-sized Opened windows wait for mapped=true because clients may supply client_size before first
/// commit.
pub(super) fn awaits_placement(window: &DesktopWindow) -> bool {
    window.client_size.is_some() || (window.arrival == WindowArrival::Opened && window.mapped)
}

/// Sizes arriving windows from `client_size` (clamped to work area) with desktop title-bar height
/// added around rather than subtracted from client content; unsized arrivals keep their incoming
/// rect size.
pub(super) fn arrival_rectangle(state: &DesktopState, index: usize) -> Option<Rect> {
    let window = state.windows.get(index)?;
    let (width, height) = match window.client_size {
        Some(asked) => {
            let framed = window_frame(window).outset(Rect {
                x: 0,
                y: 0,
                width: asked.width,
                height: asked.height,
            });
            (framed.width, framed.height)
        }
        None => (window.rectangle.width, window.rectangle.height),
    };
    let parent = window
        .parent
        .and_then(|parent| state.windows.iter().find(|window| window.id == parent))
        .map(|parent| parent.rectangle);
    match parent {
        Some(parent) => Some(centered_on_point(
            window_work_area(state, parent)?,
            rectangle_middle(parent),
            width,
            height,
        )),
        None => {
            let outputs = shell_outputs(state);
            // `Launched` arrivals already carry their target screen in `window.rectangle`; `Opened`
            // arrivals pass `None` to open under the pointer.
            let aimed = match window.arrival {
                WindowArrival::Launched => Some(rectangle_middle(window.rectangle)),
                WindowArrival::Opened => None,
            };
            let screen = outputs
                .iter()
                .copied()
                .find(|output| output.rectangle.contains(aimed.unwrap_or(state.pointer)))
                .or_else(|| {
                    outputs
                        .iter()
                        .copied()
                        .find(|output| output.rectangle.contains(state.pointer))
                })
                .or_else(|| outputs.first().copied())?;
            Some(centered_in_work_area(screen, width, height))
        }
    }
}

pub(super) use seeddesk_window_policy::placement::span_overlap;

pub(super) use seeddesk_window_policy::placement::rectangle_middle;

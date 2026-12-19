use super::*;

/// Protected curtain/consent layers governed by `active_protected` (not a strict total order):
/// locked puts `ShutdownConfirmation` ahead of `Lock`; unlocked puts `DisplayConfirmation` and
/// `Authentication` above `ShutdownConfirmation`, while `InteractionRoute::of` admits
/// `WidgetPicker` separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModalLayer {
    Lock,
    DisplayConfirmation,
    Authentication,
    ShutdownConfirmation,
    PortalPicker,
    PortalWallpaper,
    CameraConsent,
    BackgroundConsent,
    LauncherConsent,
}

impl ModalLayer {
    /// Highest-priority active layer in the protected curtain/consent stack,
    /// mirroring [`InteractionRoute::of`] for lock vs shutdown confirmation.
    pub(super) fn active_protected(state: &DesktopState, g: &GenerationState) -> Option<Self> {
        let shutdown = matches!(g.shutdown, Some(ShutdownState::Confirmation(_)));
        if g.locked() {
            Some(if shutdown {
                Self::ShutdownConfirmation
            } else {
                Self::Lock
            })
        } else if display_confirmation_visible(state) {
            Some(Self::DisplayConfirmation)
        } else if g.authentication.is_some() {
            Some(Self::Authentication)
        } else if shutdown {
            Some(Self::ShutdownConfirmation)
        } else if g.portal_picker.is_some() {
            Some(Self::PortalPicker)
        } else if g.portal_wallpaper.is_some() {
            Some(Self::PortalWallpaper)
        } else if still_holds_questions(g) {
            None
        } else if consent_question_pending(state) {
            Some(Self::CameraConsent)
        } else if background_consent_is_pending(state) {
            Some(Self::BackgroundConsent)
        } else if launcher_consent_pending() {
            Some(Self::LauncherConsent)
        } else {
            None
        }
    }

    pub(super) fn is_shown(self, state: &DesktopState) -> bool {
        let g = generation_state(state);
        Self::active_protected(state, &g) == Some(self)
    }
}

pub(super) fn any_consent_pending(state: &DesktopState) -> bool {
    consent_question_pending(state)
        || background_consent_is_pending(state)
        || launcher_consent_pending()
}

/// Whether a top curtain modal (lock screen, authentication prompt, or display
/// confirmation) stands in front of lower consent/picker surfaces.
pub(super) fn curtain_modal_active(state: &DesktopState, g: &GenerationState) -> bool {
    g.locked() || g.authentication.is_some() || display_confirmation_visible(state)
}

/// Every portal_veil_rgba caller must be listed here (asserted in debug); keep branches to cheap
/// visibility checks with no layout or state mutation since InteractionRoute::of calls this.
pub(super) fn program_question_veiled(state: &DesktopState) -> bool {
    let g = generation_state(state);
    if curtain_modal_active(state, &g) {
        return false;
    }
    g.portal_picker.is_some()
        || camera_consent_shown(state)
        || background_consent_shown(state)
        || launcher_consent_shown(state)
        || g.portal_wallpaper.is_some()
        || g.portal_print
            .as_ref()
            .is_some_and(|p| p.request.modal && print_visible(state, p))
        || shortcut_prompt_layout(state).is_some()
}

/// Whether an exclusive portal or authentication dialog is already active and
/// blocks admitting another concurrent portal request.
pub(super) fn portal_dialog_busy(g: &GenerationState) -> bool {
    g.authentication.is_some()
        || g.portal_picker.is_some()
        || g.portal_wallpaper.is_some()
        || g.portal_color.is_some()
        || g.portal_file_chooser.is_some()
        || g.portal_print.is_some()
}

pub(super) fn polkit_conflicting_modal(g: &GenerationState) -> bool {
    g.locked()
        || g.portal_picker.is_some()
        || g.portal_print.is_some()
        || g.widget_picker.is_some()
        || g.snip.is_some()
        || g.shutdown.is_some()
}

/// Core modal surfaces that occlude lower panel/menu inventory partitions.
pub(super) fn core_modal_active(state: &DesktopState, g: &GenerationState) -> bool {
    curtain_modal_active(state, g)
        || g.shutdown.is_some()
        || g.portal_print.is_some()
        || shortcut_prompt_layout(state).is_some()
}

pub(super) fn overlay_modal_active(state: &DesktopState, g: &GenerationState) -> bool {
    core_modal_active(state, g)
        || g.portal_picker.is_some()
        || g.portal_file_chooser.is_some()
        || g.snip.is_some()
        || g.widget_picker.is_some()
}

pub(super) fn any_modal_active(state: &DesktopState, g: &GenerationState) -> bool {
    overlay_modal_active(state, g) || g.portal_wallpaper.is_some() || any_consent_pending(state)
}

pub(super) fn bar_or_desktop_menu_open(state: &DesktopState) -> bool {
    open_bar_menu(state).is_some() || open_desktop_menu(state).is_some()
}

pub(super) fn popup_menu_open(state: &DesktopState) -> bool {
    bar_or_desktop_menu_open(state)
        || open_status_menu(state).is_some()
        || open_window_menu(state).is_some()
        || open_tray_menu(state).is_some()
        || open_window_list(state).is_some()
}

/// The consumer of ordinary input. Hardware and broker escape keys, and
/// retirement of an already-held input, are handled independently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InteractionOwner {
    Shell,
    Lock,
    DisplayConfirmation,
    Authentication,
    ShutdownConfirmation,
    PortalConsent,
    WidgetPicker,
    ShortcutPrompt,
    Print,
    Snip,
}

/// One decision shared by drawing and input. A region-owned print dialog may
/// own the pointer without owning the keyboard. Scene planes also carry
/// capture/privacy semantics, so they are projections, never ownership tests.
pub(super) struct InteractionRoute {
    keyboard: InteractionOwner,
    pointer: InteractionOwner,
    scanout: ScenePlane,
    capture: ScenePlane,
    picker_allowed: bool,
    color_selection: bool,
    capture_consent: bool,
    question_in_shares: bool,
}

impl InteractionRoute {
    pub(super) fn of(state: &DesktopState) -> Self {
        use InteractionOwner::*;
        let g = generation_state(state);
        let display = display_confirmation_visible(state);
        let shutdown = matches!(g.shutdown, Some(ShutdownState::Confirmation(_)));
        let question =
            g.portal_picker.is_some() || (!still_holds_questions(&g) && any_consent_pending(state));
        let question_in_shares = question
            && !g.locked()
            && state
                .captures
                .iter()
                .any(|capture| capture.application_instance.is_some());
        let protected = if g.locked() {
            // Super+Escape's ask dialog sits in front of the lock curtain and takes all input until
            // answered; once shutdown has begun, the lock screen keeps the keyboard so the user can
            // unlock to answer apps asking to save.
            Some(if shutdown { ShutdownConfirmation } else { Lock })
        } else if display && (g.widget_picker.is_none() || g.authentication.is_some()) {
            Some(DisplayConfirmation)
        } else if g.authentication.is_some() {
            Some(Authentication)
        } else if g.widget_picker.is_some() {
            // Inspection is admitted over ordinary and safety panels without
            // activating them. Their timers, state and privacy remain intact.
            Some(WidgetPicker)
        } else if shutdown {
            Some(ShutdownConfirmation)
        } else if question || g.portal_wallpaper.is_some() {
            Some(PortalConsent)
        } else {
            None
        };
        // Pending workflow state is not evidence that its surface is usable.
        let prompt = shortcut_prompt_layout(state).is_some();
        let print = g
            .portal_print
            .as_ref()
            .filter(|p| !print_is_isolated(state, p));
        let keyboard = protected.unwrap_or_else(|| {
            if color_claims_keyboard(state) {
                PortalConsent
            } else if prompt {
                ShortcutPrompt
            } else if print.is_some_and(|p| p.keyboard_active) {
                Print
            } else if g.snip.is_some() {
                Snip
            } else {
                Shell
            }
        });
        let pointer = protected.unwrap_or_else(|| {
            if color_claims_pointer(state, state.pointer) {
                PortalConsent
            } else if prompt {
                ShortcutPrompt
            } else if print.is_some_and(|p| {
                p.request.modal
                    || print_pointer_region(state).is_some_and(|r| r.contains(state.pointer))
            }) {
                Print
            } else if g.snip.is_some() {
                Snip
            } else {
                Shell
            }
        });
        // Chrome would let the frontmost window's popups and X11 splashes
        // cover the switcher; a recording shows it where the screen does.
        let switcher = switcher_panel(state).is_some();
        let scanout = if g.locked() || question {
            ScenePlane::Exclusive
        } else if prompt
            || g.portal_wallpaper.is_some()
            || g.portal_color
                .as_ref()
                .is_some_and(PortalColorRequest::visible)
            || g.authentication.is_some()
            || g.widget_picker.is_some()
            || g.snip.is_some()
            || switcher
            || display
            || shutdown
            || print.is_some_and(|p| p.request.modal)
            || !portal_indicator_rows(state).is_empty()
            || camera_awareness_overlay_visible(state)
            || keyboard_capture_requested(state)
        {
            ScenePlane::Modal
        } else {
            ScenePlane::Chrome
        };
        // Snip must not move to Modal even though it crops a still: doing so would steal pointer
        // focus and break a program's held pointer.
        let scanout = if scanout == ScenePlane::Modal && matches!(keyboard, WidgetPicker | Snip) {
            ScenePlane::Inspection
        } else {
            scanout
        };
        let capture = if g.locked() || shutdown {
            ScenePlane::Exclusive
        } else if g.widget_picker.is_some()
            || g.snip.is_some()
            || switcher
            || display
            || camera_awareness_overlay_visible(state)
            || question_in_shares
        {
            ScenePlane::Modal
        } else {
            ScenePlane::Chrome
        };
        Self {
            color_selection: g.portal_color.is_some(),
            keyboard,
            pointer,
            scanout,
            capture,
            capture_consent: keyboard_capture_needs_consent(state),
            question_in_shares,
            picker_allowed: !g.locked()
                && g.authentication.is_none()
                && g.widget_picker.is_none()
                && !state.outputs.is_empty(),
        }
    }

    pub(super) fn keyboard(&self) -> InteractionOwner {
        self.keyboard
    }
    pub(super) fn pointer(&self) -> InteractionOwner {
        self.pointer
    }
    pub(super) fn scanout_plane(&self) -> ScenePlane {
        self.scanout
    }
    pub(super) fn capture_plane(&self) -> ScenePlane {
        self.capture
    }
    pub(super) fn question_shown_in_shares(&self) -> bool {
        self.question_in_shares
    }
    pub(super) fn local_only(&self) -> bool {
        use InteractionOwner::*;
        self.color_selection
            || self.capture_consent
            || matches!(
                self.keyboard,
                Lock | DisplayConfirmation
                    | Authentication
                    | ShutdownConfirmation
                    | PortalConsent
                    | WidgetPicker
                    | ShortcutPrompt
            )
            || matches!(
                self.pointer,
                Lock | DisplayConfirmation
                    | Authentication
                    | ShutdownConfirmation
                    | PortalConsent
                    | WidgetPicker
                    | ShortcutPrompt
            )
    }

    pub(super) fn permits_picker(&self) -> bool {
        self.picker_allowed
    }
    pub(super) fn shows_picker(&self) -> bool {
        self.keyboard == InteractionOwner::WidgetPicker
    }

    pub(super) fn permits_repeat(&self, state: &DesktopState, place: RepeatPlace) -> bool {
        use InteractionOwner::*;
        match place {
            RepeatPlace::Volume => true,
            RepeatPlace::LockScreen => self.keyboard == Lock,
            RepeatPlace::Authentication => self.keyboard == Authentication,
            RepeatPlace::Launcher => {
                self.keyboard == PortalConsent && launcher_name_field(state).is_some()
            }
            RepeatPlace::Menu => {
                self.keyboard == Shell
                    && time_settings_layout(state).is_none()
                    && calendar_state(state).is_none()
                    && open_menu_output(state).is_some()
            }
            RepeatPlace::WindowResize => {
                self.keyboard == Shell && keyboard_resize_state(state).is_some()
            }
            RepeatPlace::Rename => {
                self.keyboard == Shell
                    && time_settings_layout(state).is_none()
                    && calendar_state(state).is_none()
                    && desktop_rename_has_keys(state)
            }
        }
    }
}

/// Compose inspection after the surface being inspected. Captures use their
/// own underlying composition, so trusted/consent content stays omitted.
pub(super) fn push_interaction_picker(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    detail: SceneDetail,
) {
    if InteractionRoute::of(state).shows_picker() {
        if let Some(picker) = generation_state(state).widget_picker.as_ref() {
            push_widget_picker(elements, state, picker, detail);
        }
    }
}

/// A newly admitted owner receives no gesture begun on the surface beneath
/// it. Keep panel contents and physical modifiers; retire only their input.
pub(super) fn retire_interaction_input(state: &mut DesktopState) {
    window_metadata_button(false);
    if held_key().is_some_and(|held| held.place != RepeatPlace::Volume) {
        set_held_key(None);
    }
    retire_pointer_input(state);
}

/// Retire only ordinary-control pointer ownership, preserving keyboard holds.
pub(super) fn retire_pointer_input(state: &mut DesktopState) {
    window_metadata_button(false);
    cancel_prompt_pointer_gestures();
    SHELL_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
    let _ = take_bar_button_press();
    DESKTOP_PRESS.with(|press| *press.borrow_mut() = None);
    release_desktop_grid_press(state);
    release_switcher_press(state);
    reset_notification_presentation();
    tray_menu_button(false);
    reset_tray_menu_presentation();
    reset_panel_scroll();
    reset_camera_consent_press();
    reset_background_consent_press();
    reset_launcher_consent_press();
    reset_bar_projection_input();
    TITLE_BAR_PRESS.with(|press| *press.borrow_mut() = None);
    MENU_SEARCH_PRESS.with(|press| *press.borrow_mut() = None);
    set_menu_scroll_drag(None);
    update_generation_state(state, |g| {
        g.pending_drag = None;
        g.drag = None;
        g.resize = None;
        g.bar_drag = None;
        if let Some(snip) = &mut g.snip {
            snip.drag = None;
        }
        g.portal_pointer_buttons.remove(&PRIMARY_POINTER_BUTTON);
        if let Some(settings) = &mut g.settings {
            settings.drag = None;
            settings.scale_drag = None;
        }
        if let Some(prompt) = &mut g.application_shortcuts.prompt {
            prompt.pressed = None;
        }
    });
}

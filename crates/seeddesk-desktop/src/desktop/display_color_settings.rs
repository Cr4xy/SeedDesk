//! The color subpage uses the same panel and skin controls as Display Settings.
use super::*;
use seeddesk_core::desktop_protocol::PhysicalOutputTarget;
use seeddesk_ui::appearance::skin;

pub(super) fn color_tab(layout: &SettingsLayout) -> Rect {
    Rect {
        x: power_tab(layout).x - PAGE_TAB_WIDTH,
        width: PAGE_TAB_WIDTH,
        ..layout.title
    }
}

pub(super) fn color_preferences_for_ui(state: &DesktopState) -> DisplayColorPreferences {
    generation_state(state)
        .display_color
        .draft
        .clone()
        .unwrap_or_else(|| persistent_state(state).display_color.clone())
}

fn color_mode_label(mode: NightLightMode) -> &'static str {
    match mode {
        NightLightMode::Off => ui_static("Off"),
        NightLightMode::Manual => ui_static("On"),
        NightLightMode::Scheduled => ui_static("Custom schedule"),
    }
}

pub(super) fn push_color_settings(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    state: &DesktopState,
    layout: &SettingsLayout,
    settings: &DisplaySettings,
    with_text: bool,
) {
    let prefs = color_preferences_for_ui(state);
    let color = generation_state(state).display_color.clone();
    let ready = color_controls_ready(state);
    let picker_waiting = color_profile_question_open(state);
    let display = settings_display(state, settings, settings.selected);
    let target = display.and_then(DesktopDisplay::physical_target);
    let controllable = selected_color_target(state, settings).is_some();
    let profile = target.as_ref().and_then(|target| {
        prefs.profile_for(target).map(str::to_owned).or_else(|| {
            color
                .draft_session_profiles
                .as_ref()
                .unwrap_or(&color.session_profiles)
                .iter()
                .find(|binding| binding.target == *target)
                .map(|binding| binding.profile.clone())
        })
    });
    let profile_label = profile
        .as_deref()
        .map(color_profile_label)
        .unwrap_or_else(|| ui_static("None").to_owned());
    let rows = [
        (
            layout.selected,
            ui_static("Display"),
            display_selection_label(settings),
        ),
        (
            layout.arrangement,
            ui_static("Night Light"),
            color_mode_label(prefs.mode).to_owned(),
        ),
        (
            layout.primary,
            ui_static("Temperature"),
            format!("{} K", prefs.kelvin),
        ),
        (
            layout.menu_bar,
            ui_static("Until next boundary"),
            color_override_label(state).to_owned(),
        ),
        (
            layout.bar_edge,
            ui_static("Start hour"),
            format!("{:02}", prefs.start_minute / 60),
        ),
        (
            layout.resolution,
            ui_static("Start minute"),
            format!("{:02}", prefs.start_minute % 60),
        ),
        (
            layout.orientation,
            ui_static("End hour"),
            format!("{:02}", prefs.end_minute / 60),
        ),
        (
            layout.refresh,
            ui_static("End minute"),
            format!("{:02}", prefs.end_minute % 60),
        ),
    ];
    let theme = shell_theme();
    for (row, label, value) in rows {
        let enabled = ready && (row == layout.selected || controllable);
        let (decrement, value_box, increment) = stepper_boxes(row);
        for (button, forward) in [(decrement, false), (increment, true)] {
            skin::button(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(button),
                &toggle_button_look(),
                skin::State::REST
                    .disabled(!enabled)
                    .hovered(enabled && button.contains(state.pointer)),
            );
            push_arrow(
                elements,
                grid,
                button.x + button.width / 2,
                button.y + button.height / 2,
                forward,
                if enabled {
                    text_rgba()
                } else {
                    panel_disabled_rgba()
                },
            );
        }
        if with_text {
            push_text(
                elements,
                grid,
                body_font(),
                label,
                row.x,
                row.y + (row.height - body_font().line_height) / 2,
                text_rgba(),
            );
            push_button_label(
                elements,
                grid,
                &value,
                value_box,
                if enabled {
                    text_rgba()
                } else {
                    panel_disabled_rgba()
                },
            );
        }
    }
    let (import, remove) = color_profile_buttons(layout);
    for (button, label, enabled) in [
        (import, ui_static("Import ICC…"), ready && controllable),
        (remove, ui_static("Remove profile"), ready && controllable),
    ] {
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(button),
            &plain_button_look(),
            skin::State::REST
                .disabled(!enabled)
                .hovered(enabled && button.contains(state.pointer)),
        );
        if with_text {
            push_button_label(
                elements,
                grid,
                label,
                button,
                if enabled {
                    text_rgba()
                } else {
                    panel_disabled_rgba()
                },
            );
        }
    }
    for (button, label, enabled) in [
        (
            layout.apply,
            ui_static("Apply"),
            ready
                && controllable
                && !color.import_busy
                && !picker_waiting
                && prefs.validate().is_ok(),
        ),
        (layout.close, ui_static("Close"), true),
    ] {
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(button),
            &plain_button_look(),
            skin::State::REST
                .disabled(!enabled)
                .hovered(enabled && button.contains(state.pointer)),
        );
        if with_text {
            push_button_label(
                elements,
                grid,
                label,
                button,
                if enabled {
                    text_rgba()
                } else {
                    panel_disabled_rgba()
                },
            );
        }
    }
    let (copy, forget) = color_detail_buttons(layout);
    skin::button(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(copy),
        &plain_button_look(),
        skin::State::REST.hovered(copy.contains(state.pointer)),
    );
    skin::button(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(forget),
        &plain_button_look(),
        skin::State::REST
            .disabled(!ready)
            .hovered(ready && forget.contains(state.pointer)),
    );
    if with_text {
        push_button_label(
            elements,
            grid,
            ui_static("Forget absent"),
            forget,
            if ready {
                text_rgba()
            } else {
                panel_disabled_rgba()
            },
        );
        let status = if matches!(state.display_change, DisplayChange::Saving { .. }) {
            ui_static("Saving display settings…").to_owned()
        } else if !ready {
            ui_static("Finish Keep or Revert before editing color.").to_owned()
        } else if settings
            .displays
            .get(settings.selected)
            .is_some_and(|pending| !pending.enabled)
            || display.is_some_and(|display| {
                !state
                    .displays
                    .iter()
                    .any(|active| active.name == display.name)
            })
        {
            ui_static("Enable and apply this display before editing color.").to_owned()
        } else if color.import_busy {
            ui_static("Reading profile… Apply after it finishes.").to_owned()
        } else if let Err(error) = prefs.validate() {
            ui_text(&error.to_string())
        } else {
            color
                .notice
                .as_deref()
                .map_or_else(|| color_application_label(state, display), ui_text)
        };
        let identity = if target
            .as_ref()
            .is_some_and(|target| target.monitor_fingerprint.is_none())
        {
            ui_static("Monitor unidentified; profile is for this session only")
        } else if target.is_some() {
            ui_static("SDR color adjustments")
        } else {
            ui_static("Physical monitor information is unavailable")
        };
        for (line, text) in [
            format!("{} • {}", identity, hardware_color_label(display)),
            status,
            format!("{}: {profile_label}", ui_static("Profile")),
        ]
        .into_iter()
        .enumerate()
        {
            let row = layout.preview;
            let y = row.y + line as i32 * (row.height / 3);
            push_text(
                elements,
                grid,
                detail_font(),
                &fitted_text(detail_font(), &text, row.width),
                row.x,
                y,
                text_rgba(),
            );
        }
        push_button_label(
            elements,
            grid,
            ui_static("Copy color details"),
            copy,
            text_rgba(),
        );
    }
}

pub(super) fn color_profile_buttons(layout: &SettingsLayout) -> (Rect, Rect) {
    let row = layout.lock_after;
    let gap = 8;
    let width = (row.width - gap) / 2;
    let import = Rect { width, ..row };
    let remove = Rect {
        x: import.right() + gap,
        ..import
    };
    (import, remove)
}

pub(super) fn color_override_label(state: &DesktopState) -> &'static str {
    match generation_state(state).display_color.draft_override {
        Some(TemporaryColorChoice::On) => ui_static("On temporarily"),
        Some(TemporaryColorChoice::Off) => ui_static("Off temporarily"),
        Some(TemporaryColorChoice::Follow) => ui_static("Follow setting"),
        None => match generation_state(state)
            .display_color
            .temporary
            .as_ref()
            .filter(|temporary| {
                generation_state(state)
                    .clock
                    .is_some_and(|time| temporary.valid_at(time))
            }) {
            Some(temporary) if temporary.enabled => ui_static("On temporarily"),
            Some(_) => ui_static("Off temporarily"),
            None => ui_static("Follow setting"),
        },
    }
}

pub(super) fn handle_color_settings_press(
    state: &mut DesktopState,
    layout: &SettingsLayout,
    settings: &DisplaySettings,
) -> DesktopAction {
    let pointer = state.pointer;
    if layout.close.contains(pointer) {
        update_generation_state(state, |generation| generation.settings = None);
        return cancel_color_import(state);
    }
    let (copy, forget) = color_detail_buttons(layout);
    if copy.contains(pointer) {
        return DesktopAction::SetClipboard {
            contents: vec![ClipboardContent {
                mime_types: vec![
                    "text/plain;charset=utf-8".to_owned(),
                    "text/plain".to_owned(),
                ],
                source: ClipboardSource::Text {
                    text: color_details(state),
                },
            }],
            // The display's color details the person chose to copy.
            remember: true,
        };
    }
    if !color_controls_ready(state) {
        return DesktopAction::None;
    }
    if forget.contains(pointer) {
        forget_absent_color_profiles(state);
        return DesktopAction::None;
    }
    let (decrement, _, increment) = stepper_boxes(layout.selected);
    for (button, forward) in [(decrement, false), (increment, true)] {
        if button.contains(pointer) {
            let next = if forward {
                (settings.selected + 1).min(settings.displays.len().saturating_sub(1))
            } else {
                settings.selected.saturating_sub(1)
            };
            update_settings(state, |settings| settings.selected = next);
            return cancel_color_import(state);
        }
    }
    let Some(target) = selected_color_target(state, settings) else {
        return DesktopAction::None;
    };
    let (import, remove) = color_profile_buttons(layout);
    if import.contains(pointer) {
        return begin_color_profile_picker(state, target);
    }
    if remove.contains(pointer) {
        let cancellation = cancel_color_import(state);
        remove_color_profile(state, &target);
        return cancellation;
    }
    if layout.apply.contains(pointer) {
        return apply_color_settings(state);
    }
    let mut prefs = color_preferences_for_ui(state);
    for (row, index) in [
        (layout.arrangement, 0),
        (layout.primary, 1),
        (layout.menu_bar, 2),
        (layout.bar_edge, 3),
        (layout.resolution, 4),
        (layout.orientation, 5),
        (layout.refresh, 6),
    ] {
        let (decrement, _, increment) = stepper_boxes(row);
        for (button, forward) in [(decrement, false), (increment, true)] {
            if !button.contains(pointer) {
                continue;
            }
            if index == 2 {
                let choice =
                    match (
                        generation_state(state)
                            .display_color
                            .draft_override
                            .unwrap_or(TemporaryColorChoice::Follow),
                        forward,
                    ) {
                        (TemporaryColorChoice::Follow, true)
                        | (TemporaryColorChoice::Off, false) => TemporaryColorChoice::On,
                        (TemporaryColorChoice::On, true)
                        | (TemporaryColorChoice::Follow, false) => TemporaryColorChoice::Off,
                        _ => TemporaryColorChoice::Follow,
                    };
                update_generation_state(state, |generation| {
                    generation.display_color.draft_override = Some(choice)
                });
                return DesktopAction::None;
            }
            match index {
                0 => {
                    prefs.mode = match (prefs.mode, forward) {
                        (NightLightMode::Off, true) | (NightLightMode::Scheduled, false) => {
                            NightLightMode::Manual
                        }
                        (NightLightMode::Manual, true) | (NightLightMode::Off, false) => {
                            NightLightMode::Scheduled
                        }
                        _ => NightLightMode::Off,
                    }
                }
                1 => {
                    prefs.kelvin = if forward {
                        prefs.kelvin.saturating_add(250).min(MAX_NIGHT_KELVIN)
                    } else {
                        prefs.kelvin.saturating_sub(250).max(MIN_NIGHT_KELVIN)
                    }
                }
                3..=6 => {
                    let minute = if index <= 4 {
                        &mut prefs.start_minute
                    } else {
                        &mut prefs.end_minute
                    };
                    let hour = index == 3 || index == 5;
                    let modulus = if hour { 24 } else { 60 };
                    let part = if hour { *minute / 60 } else { *minute % 60 };
                    let part = if forward {
                        (part + 1) % modulus
                    } else {
                        (part + modulus - 1) % modulus
                    };
                    *minute = if hour {
                        part * 60 + *minute % 60
                    } else {
                        *minute / 60 * 60 + part
                    };
                }
                _ => {}
            }
            update_generation_state(state, |generation| {
                generation.display_color.draft = Some(prefs.clone());
                generation.display_color.notice = None;
                generation
                    .display_color
                    .draft_override
                    .get_or_insert(TemporaryColorChoice::Follow);
            });
            return DesktopAction::None;
        }
    }
    DesktopAction::None
}

pub(super) fn display_settings_targets(
    state: &DesktopState,
    layout: &SettingsLayout,
) -> Vec<(Rect, String, &'static str, bool)> {
    let color_page = generation_state(state).display_color.settings_page
        && !generation_state(state).power.settings_page;
    let open_settings = open_settings_button(layout)
        .filter(|_| !generation_state(state).power.settings_page)
        .map(|button| {
            (
                button,
                ui_static("Open in Settings…").to_owned(),
                "button",
                true,
            )
        });
    let color_label = if color_page {
        ui_static("Displays")
    } else {
        ui_static("Color")
    };
    if !color_page {
        let mut targets = power_settings_targets(state, layout);
        targets.insert(
            0,
            (color_tab(layout), color_label.to_owned(), "button", true),
        );
        if !generation_state(state).power.settings_page {
            if let Some(settings) = settings_state(state) {
                let pending = settings.displays.get(settings.selected);
                let connected = settings_display(state, &settings, settings.selected).is_some();
                let editable = display_settings_editable(state) && connected;
                for (rectangle, _, _, enabled) in &mut targets {
                    if *rectangle == layout.apply {
                        *enabled = applicable_configuration(state, &settings).is_some();
                    } else if *rectangle == layout.primary {
                        *rectangle = layout.display_primary;
                        *enabled = editable
                            && pending.is_some_and(|display| display.enabled && !display.primary);
                    } else if *rectangle == layout.menu_bar {
                        *enabled = editable
                            && pending.is_some_and(|display| display.enabled && !display.primary);
                    } else if [
                        layout.preview,
                        layout.selected,
                        layout.arrangement,
                        layout.bar_edge,
                        layout.resolution,
                        layout.orientation,
                        layout.refresh,
                        layout.scale,
                    ]
                    .contains(rectangle)
                    {
                        *enabled = editable;
                    }
                }
                targets.push((
                    layout.enabled,
                    ui_static("Enabled").to_owned(),
                    "checkbox_row",
                    display_enable_available(state, &settings),
                ));
                if let Some(status) = display_settings_status(state, &settings) {
                    targets.push((layout.display_status, status.to_owned(), "status", false));
                }
            }
        }
        targets.extend(open_settings);
        return targets;
    }
    let ready = color_controls_ready(state);
    let settings = settings_state(state);
    let physical = settings
        .as_ref()
        .and_then(|settings| selected_color_target(state, settings))
        .is_some();
    let mut targets = vec![
        (color_tab(layout), color_label.to_owned(), "button", true),
        (
            power_tab(layout),
            ui_static("Power").to_owned(),
            "button",
            true,
        ),
        (layout.close, ui_static("Close").to_owned(), "button", true),
        (
            layout.apply,
            ui_static("Apply color settings").to_owned(),
            "button",
            ready
                && physical
                && !generation_state(state).display_color.import_busy
                && !color_profile_question_open(state)
                && color_preferences_for_ui(state).validate().is_ok(),
        ),
        (
            color_detail_buttons(layout).0,
            ui_static("Copy color details").to_owned(),
            "button",
            true,
        ),
    ];
    targets.push((
        color_detail_buttons(layout).1,
        ui_static("Forget absent profiles").to_owned(),
        "button",
        ready,
    ));
    for (row, label) in [
        (layout.selected, ui_static("Display")),
        (layout.arrangement, ui_static("Night Light")),
        (layout.primary, ui_static("Temperature")),
        (layout.menu_bar, ui_static("Until next boundary")),
        (layout.bar_edge, ui_static("Start hour")),
        (layout.resolution, ui_static("Start minute")),
        (layout.orientation, ui_static("End hour")),
        (layout.refresh, ui_static("End minute")),
    ] {
        targets.push((
            row,
            label.to_owned(),
            "stepper",
            ready && (row == layout.selected || physical),
        ));
    }
    let (import, remove) = color_profile_buttons(layout);
    targets.push((
        import,
        ui_static("Import ICC profile").to_owned(),
        "button",
        ready && physical,
    ));
    // Removing a nonexistent assignment is a harmless edit, so it stays a
    // stable target even while an asynchronous profile read completes.
    targets.push((
        remove,
        ui_static("Remove profile").to_owned(),
        "button",
        ready && physical,
    ));
    targets.extend(open_settings);
    targets
}

fn color_details(state: &DesktopState) -> String {
    let Some(settings) = settings_state(state) else {
        return String::new();
    };
    let display = settings_display(state, &settings, settings.selected);
    let target = display.and_then(DesktopDisplay::physical_target);
    let prefs = color_preferences_for_ui(state);
    let color = generation_state(state).display_color.clone();
    let profile = target.as_ref().and_then(|target| {
        prefs.profile_for(target).map(str::to_owned).or_else(|| {
            color
                .draft_session_profiles
                .as_ref()
                .unwrap_or(&color.session_profiles)
                .iter()
                .find(|binding| binding.target == *target)
                .map(|binding| binding.profile.clone())
        })
    });
    format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        display.map_or("", |display| display.name.as_str()),
        hardware_color_label(display),
        color_application_label(state, display),
        color.notice.as_deref().unwrap_or(""),
        profile
            .as_deref()
            .map(color_profile_label)
            .unwrap_or_else(|| ui_static("None").to_owned()),
        profile.unwrap_or_default()
    )
}

fn hardware_color_label(display: Option<&DesktopDisplay>) -> String {
    use seeddesk_core::desktop_protocol::DisplayHardwareFact;
    let Some(physical) = display.and_then(|display| display.physical.as_ref()) else {
        return ui_static("Hardware information unavailable").to_owned();
    };
    let gamma = match physical.capabilities.gamma_lut_size {
        DisplayHardwareFact::Known { value } => format!("{value} {}", ui_static("entries")),
        DisplayHardwareFact::Absent => ui_static("not reported").to_owned(),
        DisplayHardwareFact::QueryFailed => ui_static("query failed").to_owned(),
    };
    let matrix = match physical.capabilities.ctm {
        DisplayHardwareFact::Known { value: true } => ui_static("reported"),
        DisplayHardwareFact::Known { value: false } | DisplayHardwareFact::Absent => {
            ui_static("not reported")
        }
        DisplayHardwareFact::QueryFailed => ui_static("query failed"),
    };
    format!(
        "{}: {gamma}; {}: {matrix}",
        ui_static("Gamma table"),
        ui_static("color matrix")
    )
}

pub(super) fn color_detail_buttons(layout: &SettingsLayout) -> (Rect, Rect) {
    let row = layout.inhibit_status;
    let width = 120.min(row.width / 3);
    let forget = Rect {
        x: row.right() - width,
        width,
        ..row
    };
    let copy = Rect {
        width: row.width - width - 8,
        ..row
    };
    (copy, forget)
}

/// Draft indices always refer to the complete connector list, including off
/// displays that have no active desktop rectangle.
pub(super) fn display_selection_label(settings: &DisplaySettings) -> String {
    format!(
        "{} of {} ({})",
        settings.selected + 1,
        settings.connectors.len(),
        if settings
            .displays
            .get(settings.selected)
            .is_some_and(|display| display.enabled)
        {
            ui_static("On")
        } else {
            ui_static("Off")
        }
    )
}

pub(super) fn display_settings_editable(state: &DesktopState) -> bool {
    !generation_state(state).locked()
        && !matches!(
            state.display_change,
            DisplayChange::Pending { .. } | DisplayChange::Saving { .. }
        )
}

pub(super) fn display_enable_available(state: &DesktopState, settings: &DisplaySettings) -> bool {
    display_settings_editable(state)
        && settings_display(state, settings, settings.selected).is_some()
        && settings
            .displays
            .get(settings.selected)
            .is_some_and(|pending| {
                !pending.enabled
                    || settings
                        .displays
                        .iter()
                        .filter(|display| display.enabled)
                        .count()
                        > 1
            })
}

pub(super) fn display_settings_status(
    state: &DesktopState,
    settings: &DisplaySettings,
) -> Option<&'static str> {
    if matches!(state.display_change, DisplayChange::Saving { .. }) {
        Some(ui_static("Saving display settings…"))
    } else if settings
        .displays
        .get(settings.selected)
        .is_some_and(|display| display.enabled)
        && settings
            .displays
            .iter()
            .filter(|display| display.enabled)
            .count()
            == 1
    {
        Some(ui_static("Keep at least one display on."))
    } else if settings
        .displays
        .get(settings.selected)
        .is_some_and(|pending| pending.adaptive_sync == DisplayAdaptiveSync::Fullscreen)
        && settings_display(state, settings, settings.selected)
            .is_some_and(|display| display.adaptive_sync_state == DisplayAdaptiveSyncState::Refused)
    {
        Some(ui_static("This display refused variable refresh."))
    } else {
        None
    }
}

/// A remembered physical identity or unknown hardware facts cannot authorize
/// a CRTC-dependent edit. The selected draft and its live connector must be on.
fn selected_color_target(
    state: &DesktopState,
    settings: &DisplaySettings,
) -> Option<PhysicalOutputTarget> {
    if !settings.displays.get(settings.selected)?.enabled {
        return None;
    }
    let display = settings_display(state, settings, settings.selected)?;
    state
        .displays
        .iter()
        .find(|active| active.name == display.name)?
        .physical_target()
}

pub(super) fn display_settings_checked(state: &DesktopState, node: &WidgetNode) -> Option<bool> {
    let generation = generation_state(state);
    if generation.power.settings_page
        || generation.display_color.settings_page
        || node.role != "checkbox_row"
        || node.sources.first() != Some(&SETTINGS_DRAW.source())
    {
        return None;
    }
    let settings = settings_state(state)?;
    let layout = settings_layout(settings_output(state)?.1)?;
    let pending = settings.displays.get(settings.selected)?;
    if node.region == WidgetRegion::logical(layout.enabled) {
        Some(pending.enabled)
    } else if node.region == WidgetRegion::logical(layout.display_primary) {
        Some(pending.primary)
    } else if node.region == WidgetRegion::logical(layout.menu_bar) {
        Some(pending.bar)
    } else {
        None
    }
}

/// Retain the exact connector and proposed action across a held press. A new
/// selection, draft, panel lifetime or physical incarnation cancels that press.
pub(super) fn display_settings_press_identity(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<String> {
    let generation = generation_state(state);
    if generation.power.settings_page
        || node.sources.first() != Some(&SETTINGS_DRAW.source())
        || !matches!(node.role.as_str(), "button" | "checkbox_row")
    {
        return None;
    }
    let settings = settings_state(state)?;
    let connector = settings.connectors.get(settings.selected)?;
    let pending = settings.displays.get(settings.selected)?;
    let display = settings_display(state, &settings, settings.selected)?;
    // Exact serialized operands, not a filtered output index or a hardware
    // capability inferred from an absent fact. No digest can alias two intents.
    serde_json::to_string(&(
        settings.identity,
        connector,
        !pending.enabled,
        display.physical_target(),
        &settings.connectors,
        &settings.displays,
        state
            .displays
            .iter()
            .map(|display| (&display.name, display.physical_target()))
            .collect::<Vec<_>>(),
        state
            .disabled_displays
            .iter()
            .map(|display| (&display.name, display.physical_target()))
            .collect::<Vec<_>>(),
        generation.display_color.settings_page,
        color_preferences_for_ui(state),
        generation.display_color.draft_override,
    ))
    .ok()
}

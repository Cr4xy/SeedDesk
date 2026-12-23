use super::*;

pub(super) fn widget_node(
    label: impl Into<String>,
    role: &str,
    interactive: bool,
    rectangle: Rect,
    sources: Vec<WidgetSource>,
) -> WidgetNode {
    WidgetNode {
        label: label.into(),
        role: role.to_owned(),
        interactive,
        sources,
        region: WidgetRegion::logical(rectangle),
    }
}

thread_local! {
    /// The ordinary shell control held by the primary pointer until release.
    /// A generation reload forgets an unfinished press, as it does every other
    /// process-local pointer gesture.
    pub(super) static SHELL_BUTTONS: RefCell<ButtonInteraction<ShellButtonTarget>> =
        const { RefCell::new(ButtonInteraction::new()) };
    /// Where and when the primary button took a bar chip, until that press
    /// ends. Process-local for the same reason [`SHELL_BUTTONS`] is: a reload
    /// has no unfinished pointer gesture to finish.
    pub(super) static BAR_BUTTON_PRESS: RefCell<Option<BarButtonPress>> = const { RefCell::new(None) };
    /// The one monotonic instant a synthetic test click stands at. A test
    /// drives its press and release as adjacent events, so host scheduling
    /// between those requests must not turn that click into a long hold.
    #[cfg(test)]
    static FIXED_BAR_BUTTON_CLOCK: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub(super) struct BarButtonPress {
    pub(super) at: Point,
    pub(super) pressed: Instant,
    pub(super) carried: bool,
}

impl BarButtonPress {
    pub(super) fn skips_click(&self) -> bool {
        self.carried
            || bar_button_now().saturating_duration_since(self.pressed) > BAR_BUTTON_CLICK_INTERVAL
    }
}

pub(super) fn bar_button_now() -> Instant {
    #[cfg(test)]
    if let Some(fixed) = FIXED_BAR_BUTTON_CLOCK.with(Cell::get) {
        return fixed;
    }
    seeddesk_core::clock::behaviour()
}

#[cfg(test)]
pub(super) struct HeldBarButtonClock(Option<Instant>);

#[cfg(test)]
impl HeldBarButtonClock {
    pub(super) fn at_now() -> Self {
        let previous = FIXED_BAR_BUTTON_CLOCK
            .with(|clock| clock.replace(Some(seeddesk_core::clock::behaviour())));
        Self(previous)
    }
}

#[cfg(test)]
impl Drop for HeldBarButtonClock {
    fn drop(&mut self) {
        FIXED_BAR_BUTTON_CLOCK.with(|clock| clock.set(self.0));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ShellButtonTarget {
    DwellController {
        identity: SurfaceIdentity,
        control: seeddesk_ui::accessibility::pointer::PointerControl,
        rectangle: Rect,
    },
    Bar {
        output: usize,
        target: BarTarget,
        name: String,
        rectangle: Rect,
        active: Option<u64>,
        windows: Vec<u64>,
    },
    Switcher {
        output: usize,
        window: u64,
        rectangle: Rect,
    },
    WindowList {
        output: usize,
        name: String,
        window: u64,
        rectangle: Rect,
    },
    Notification(NotificationPress),
    NotificationDetail(NotificationDetailPress),
    TrayMenu(TrayMenuPress),
    TrayOverflow(TrayOverflowPress),
    WindowRecovery(WindowRecoveryPress),
    Widget(WidgetNode),
    SettingsDisplay {
        identity: String,
        node: WidgetNode,
    },
    Power {
        identity: String,
        node: WidgetNode,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PressedShellButton {
    Ordinary,
    Bar,
}

/// The ordinary button under the pointer, identified by the same hierarchy
/// node the shell publishes for source inspection.
pub(super) fn shell_button_at(state: &DesktopState) -> Option<ShellButtonTarget> {
    if let Some((identity, control, rectangle)) = dwell_controller_at(state) {
        return Some(ShellButtonTarget::DwellController {
            identity,
            control,
            rectangle,
        });
    }
    if InteractionRoute::of(state).pointer() == InteractionOwner::Snip {
        return None;
    }
    let mut node = shell_widget_inspection(state)?.nodes.pop()?;
    if !node.interactive {
        return None;
    }
    if node.sources.contains(&TRAY_MENU_DRAW.source()) {
        return tray_menu_press_at(state).map(ShellButtonTarget::TrayMenu);
    }
    if node.sources.contains(&TRAY_OVERFLOW_DRAW.source()) {
        return tray_overflow_press_at(state).map(ShellButtonTarget::TrayOverflow);
    }
    if node.sources.contains(&WINDOW_RECOVERY_DRAW.source()) {
        return window_recovery_press_at(state).map(ShellButtonTarget::WindowRecovery);
    }
    if node.sources.contains(&NOTIFICATION_DETAIL_DRAW.source()) {
        return notification_detail_press_at(state).map(ShellButtonTarget::NotificationDetail);
    }
    if node.sources.contains(&NOTIFICATION_CENTER_DRAW.source())
        || node.sources.contains(&NOTIFICATION_POPUP_DRAW.source())
    {
        if let Some(press) = notification_button_at(state) {
            return Some(ShellButtonTarget::Notification(press));
        }
    }
    if node.role == "list_item" && node.sources.contains(&WINDOW_LIST_DRAW.source()) {
        let (output, layout) = open_window_list(state)?;
        let row = layout
            .rows
            .iter()
            .find(|row| row.available && row.rectangle.contains(state.pointer))?;
        return Some(ShellButtonTarget::WindowList {
            output,
            name: bar_output_name(state, output)?,
            window: row.window,
            rectangle: row.rectangle,
        });
    }
    if node.role == "list_item" && node.sources.contains(&SWITCHER_DRAW.source()) {
        let generation = generation_state(state);
        let switcher = generation.switcher.as_ref()?;
        let SwitcherTarget::Window(window) = switcher_target_at(state, switcher)? else {
            return None;
        };
        let view = switcher_view(state, switcher)?;
        let layout = switcher_layout(view.shell, view.slots.len(), view.index, view.first)?;
        let rectangle = layout
            .rows
            .iter()
            .find(|row| row.row.contains(state.pointer))?
            .row;
        return Some(ShellButtonTarget::Switcher {
            output: switcher.output,
            window,
            rectangle,
        });
    }
    if matches!(
        node.role.as_str(),
        "window_button" | "pinned_program_button"
    ) {
        let (output, entry) = window_button_at(state)?;
        return Some(ShellButtonTarget::Bar {
            output,
            name: bar_output_name(state, output)?,
            rectangle: displayed_window_buttons(state, output)
                .into_iter()
                .find(|button| button.entry.slot == entry.slot)?
                .rectangle,
            active: entry.active,
            windows: entry.windows,
            target: entry.slot,
        });
    }
    if let Some(identity) = power_settings_control_id(state, &node) {
        return Some(ShellButtonTarget::Power { identity, node });
    }
    if let Some(identity) = display_settings_press_identity(state, &node) {
        return Some(ShellButtonTarget::SettingsDisplay { identity, node });
    }
    if node.role == "stepper" {
        let (_, output) = settings_output(state)?;
        let layout = settings_layout(output)?;
        let (rectangle, direction) = [layout.refresh, layout.scale]
            .into_iter()
            .flat_map(|stepper| {
                let (back, _, forward) = stepper_boxes(stepper);
                [(back, "back"), (forward, "forward")]
            })
            .find(|(rectangle, _)| rectangle.contains(state.pointer))?;
        node.label = format!("{} {direction}", node.label);
        node.role = "button".to_owned();
        node.region = WidgetRegion::logical(rectangle);
        return Some(ShellButtonTarget::Widget(node));
    }
    matches!(
        node.role.as_str(),
        "button"
            | "menu_item"
            | "list_item"
            | "checkbox_row"
            | "window_button"
            | "pinned_program_button"
    )
    .then_some(ShellButtonTarget::Widget(node))
}

pub(super) fn press_shell_button(state: &DesktopState) -> Option<PressedShellButton> {
    let target = shell_button_at(state);
    let pressed = target.as_ref().map(|target| match target {
        ShellButtonTarget::Bar { .. } => PressedShellButton::Bar,
        ShellButtonTarget::DwellController { .. }
        | ShellButtonTarget::Widget(_)
        | ShellButtonTarget::SettingsDisplay { .. }
        | ShellButtonTarget::Power { .. }
        | ShellButtonTarget::Switcher { .. }
        | ShellButtonTarget::Notification(_)
        | ShellButtonTarget::NotificationDetail(_)
        | ShellButtonTarget::TrayMenu(_)
        | ShellButtonTarget::TrayOverflow(_)
        | ShellButtonTarget::WindowRecovery(_)
        | ShellButtonTarget::WindowList { .. } => PressedShellButton::Ordinary,
    });
    // An overflow row records the identity it started on at once, so nothing
    // the tray publishes before the release can change what it acts on.
    if let Some(ShellButtonTarget::TrayOverflow(press)) = target.as_ref() {
        hold_tray_overflow_press(press);
    }
    SHELL_BUTTONS.with(|buttons| {
        buttons.borrow_mut().press(target);
    });
    pressed
}

pub(super) fn release_shell_button(state: &DesktopState) -> Option<ShellButtonTarget> {
    let target = shell_button_at(state);
    if take_bar_button_press().is_some_and(|press| press.skips_click()) {
        SHELL_BUTTONS.with(|buttons| {
            buttons.borrow_mut().cancel();
        });
        return None;
    }
    SHELL_BUTTONS.with(|buttons| buttons.borrow_mut().release(target.as_ref()))
}

pub(super) fn take_bar_button_press() -> Option<BarButtonPress> {
    BAR_BUTTON_PRESS.with(|press| press.borrow_mut().take())
}

/// Notes that the pointer has moved while a bar chip is held. Crossing the
/// click reach turns the press into a carry, so the release is not a click.
pub(super) fn note_bar_button_pointer(pointer: Point) {
    BAR_BUTTON_PRESS.with(|press| {
        let mut press = press.borrow_mut();
        let Some(press) = press.as_mut() else {
            return;
        };
        if (pointer.x - press.at.x).abs() > BAR_BUTTON_CLICK_REACH
            || (pointer.y - press.at.y).abs() > BAR_BUTTON_CLICK_REACH
        {
            press.carried = true;
        }
    });
}

pub(super) fn bar_button_press_is_carrying() -> bool {
    BAR_BUTTON_PRESS.with(|press| press.borrow().as_ref().is_some_and(|press| press.carried))
}

/// A reorder that already happened is a carry even if the pointer later
/// returns to where the press began.
pub(super) fn mark_bar_button_carried() {
    BAR_BUTTON_PRESS.with(|press| {
        if let Some(press) = press.borrow_mut().as_mut() {
            press.carried = true;
        }
    });
}

pub(super) fn widget_output_at(state: &DesktopState) -> Option<(usize, Rect)> {
    state
        .outputs
        .iter()
        .copied()
        .enumerate()
        .find(|(_, output)| output.contains(state.pointer))
}

pub(super) fn output_widget_node(output: Rect) -> WidgetNode {
    widget_node(
        "Desktop output",
        "output",
        false,
        output,
        vec![OUTPUT_DRAW.source()],
    )
}

/// Sanitize and char-bound client titles so an untrusted window cannot invalidate the shell
/// hierarchy and abort a pick.
pub(super) fn widget_label_text(text: &str) -> Option<String> {
    let label = text
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_WIDGET_LABEL_CHARS)
        .collect::<String>();
    let label = label.trim();
    (!label.is_empty()).then(|| label.to_owned())
}

/// The title bar strip is shell-owned (`press_title_bar` handles presses and the broker resolves no
/// target window), so inspection builds the window/strip/control hierarchy directly instead of
/// querying the client outside its surface. Boxes share draw/press helpers and are clipped by
/// overlapping windows like `push_window_title_bars`.
pub(super) fn title_bar_widget_nodes(state: &DesktopState) -> Option<Vec<WidgetNode>> {
    let (window, control) = title_bar_at(state)?;
    let (index, window) = state
        .windows
        .iter()
        .enumerate()
        .find(|(_, candidate)| candidate.id == window)?;
    let bar = window_title_bar(window)?;
    let spans = title_bar_spans(state, index, bar);
    let visible = |rectangle: Rect| WidgetRegion {
        spans: spans
            .iter()
            .filter_map(|span| rectangle_intersection(*span, rectangle))
            .map(WidgetSpan::logical)
            .collect(),
    };
    let level = |label: String, role: &str, region: WidgetRegion| WidgetNode {
        label,
        role: role.to_owned(),
        interactive: true,
        sources: vec![TITLE_BAR_DRAW.source(), TITLE_BAR_HIT_TEST.source()],
        region,
    };
    // Emit the same window node shape and naming as the client hierarchy so walking up from
    // title-bar chrome or client interior reaches the same window level.
    let mut nodes = vec![
        widget_node(
            "Application window",
            "window",
            true,
            window.rectangle,
            vec![WINDOW_DRAW.source(), widget_source!(HitTest)],
        ),
        level("Window title bar".to_owned(), "title_bar", visible(bar)),
    ];
    let controls = title_controls(bar);
    let pressed = control.and_then(|control| {
        controls
            .iter()
            .find(|(candidate, _)| *candidate == control)
            .map(|(_, box_rectangle)| (control, *box_rectangle))
    });
    let tab = tab_at(state).and_then(|(_, member)| {
        tab_rects(state, window)
            .into_iter()
            .find(|(candidate, _)| *candidate == member)
    });
    if let Some((member, rectangle)) = tab {
        let title = widget_label_text(&tab_title(state, member)).unwrap_or_default();
        let label = if member == window.id {
            format!("{title} (front tab)")
        } else {
            title
        };
        nodes.push(level(label, "tab", visible(rectangle)));
    } else if let Some((control, box_rectangle)) = pressed {
        nodes.push(level(
            control
                .mark(window.presentation.maximized)
                .label()
                .to_owned(),
            "button",
            visible(box_rectangle),
        ));
    } else if let Some((name, label)) = widget_label_text(&window.title)
        .zip(title_bar_label(bar, &controls).filter(|label| label.contains(state.pointer)))
    {
        // Omit the client-written title node when absent so an unnamed bar reports the strip itself
        // rather than an empty label box.
        nodes.push(WidgetNode {
            interactive: false,
            ..level(name, "label", visible(label))
        });
    }
    Some(nodes)
}

const LOCK_OVERLAY_HIT_TEST: WidgetSite = widget_site!(HitTest);

/// Partition point-provider results for full-output modal branches (which add no glyph controls);
/// earlier competing owners and other surfaces retain ordinary scene discovery.
pub(super) fn modal_inventory_regions(state: &DesktopState) -> Option<Vec<Rect>> {
    let generation = generation_state(state);
    if generation.locked()
        || shortcut_prompt_layout(state).is_some()
        || (generation.authentication.is_none() && generation.portal_print.is_some())
    {
        return None;
    }
    if let Some(regions) = color_inventory_regions(state) {
        return Some(regions);
    }
    let mut regions = state.outputs.clone();
    if display_confirmation_visible(state) {
        for output in &state.outputs {
            let (panel, revert, keep) = display_confirmation_layout(*output);
            regions.extend([panel, revert]);
            if matches!(state.display_change, DisplayChange::Pending { .. }) {
                regions.push(keep);
            }
        }
    } else if let Some(prompt) = generation.authentication.as_ref() {
        if let Some(layout) = polkit_prompt_layout(state, prompt) {
            regions.extend([layout.panel, layout.cancel, layout.status]);
            if prompt.info_only {
                regions.push(polkit_credential_row(&layout));
            } else {
                regions.extend([layout.authenticate, layout.field, layout.paste]);
            }
        }
    } else if let Some(layout) = camera_consent_layout(state) {
        regions.extend([layout.panel, layout.explanation]);
        regions.extend(layout.buttons.into_iter().map(|button| button.rectangle));
    } else if let Some(layout) = launcher_consent_layout(state) {
        regions.extend([layout.panel, layout.viewport]);
        regions.extend(layout.field);
        regions.extend(layout.buttons.iter().map(|button| button.rectangle));
    } else {
        let layout = background_consent_layout(state)?;
        regions.extend([layout.panel, layout.explanation]);
        regions.extend(layout.buttons.into_iter().map(|button| button.rectangle));
    }
    Some(regions)
}

/// Only this panel's interior is closed: the point provider still answers for
/// bars, window chrome and the desktop outside it. Earlier owners keep their
/// own discovery instead of borrowing the menu's rectangular coverage.
pub(super) fn window_menu_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if core_modal_active(state, &generation) || bar_or_desktop_menu_open(state) {
        return None;
    }
    let (_, layout) = open_window_menu(state)?;
    // Output edges also partition the actual first-containing-output lookup.
    let mut regions = state.outputs.clone();
    regions.extend(layout.rows.into_iter().map(|row| row.rectangle));
    // A different overlapping output's settling bar can disable part of a row
    // in the final point-provider pass, even though the menu owns its hit.
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    Some((layout.panel, regions))
}

/// The Settings panel's interior has the same finite rectangular targets on
/// both pages. Everything outside it still needs ordinary scene discovery.
/// Earlier point-provider owners must not borrow this panel's coverage.
pub(super) fn settings_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if core_modal_active(state, &generation)
        || bar_or_desktop_menu_open(state)
        || open_window_menu(state).is_some()
        || open_tray_menu(state).is_some()
        || open_window_list(state).is_some()
        || open_menu_output(state).is_some()
        || open_warning_window(state).is_some()
    {
        return None;
    }
    let (_, output) = settings_output(state)?;
    let layout = settings_layout(output)?;
    // Skip identical mirror output rects, but check distinct overlapping outputs.
    if state.outputs.iter().any(|other| {
        *other != output.rectangle
            && i64::from(other.x) < i64::from(layout.panel.x) + i64::from(layout.panel.width)
            && i64::from(layout.panel.x) < i64::from(other.x) + i64::from(other.width)
            && i64::from(other.y) < i64::from(layout.panel.y) + i64::from(layout.panel.height)
            && i64::from(layout.panel.y) < i64::from(other.y) + i64::from(other.height)
    }) {
        return None;
    }
    let mut regions = state.outputs.clone();
    for (rectangle, _, role, _) in display_settings_targets(state, &layout) {
        regions.push(rectangle);
        if role == "stepper" {
            let (previous, value, next) = stepper_boxes(rectangle);
            regions.extend([previous, value, next]);
        }
    }
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    Some((layout.panel, regions))
}

/// Returns the shell-owned widget hierarchy under the pointer using the same layout helpers as
/// drawing and hit-testing so inspection cannot drift.
pub(super) fn shell_widget_inspection(state: &DesktopState) -> Option<WidgetInspection> {
    let (_, output_rectangle) = widget_output_at(state)?;
    let generation = generation_state(state);
    let mut nodes = vec![output_widget_node(output_rectangle)];
    let pointer = state.pointer;
    let switcher_at_pointer = || {
        let view = generation
            .switcher
            .as_ref()
            .and_then(|switcher| switcher_view(state, switcher))?;
        let layout = switcher_layout(view.shell, view.slots.len(), view.index, view.first)?;
        layout.panel.contains(pointer).then_some((view, layout))
    };
    // Hit-testing (`shell_button_at`) picks the innermost node of this hierarchy, while each level
    // records which scene builder drew it.
    macro_rules! push {
        ($label:expr, $role:expr, $interactive:expr, $rectangle:expr, $draw:expr $(,)?) => {
            nodes.push(widget_node(
                $label,
                $role,
                $interactive,
                $rectangle,
                vec![$draw.source(), widget_source!(HitTest)],
            ))
        };
    }
    macro_rules! push_popup_menu {
        ($title:expr, $layout:expr, $checkbox_rows:expr) => {
            if $layout.panel.contains(pointer) {
                push!(
                    $title.to_owned(),
                    "menu",
                    false,
                    $layout.panel,
                    MENU_PANEL_DRAW
                );
                if $layout.viewport.scrollbar.is_some()
                    && pointer.x >= f64::from($layout.panel.right() - PANEL_SCROLL_GUTTER)
                {
                    push!(
                        "Scroll menu".to_owned(),
                        "scrollbar",
                        true,
                        Rect {
                            x: $layout.panel.right() - PANEL_SCROLL_GUTTER,
                            width: PANEL_SCROLL_GUTTER,
                            ..$layout.panel
                        },
                        MENU_SCROLLBAR_DRAW
                    );
                } else if let Some(row) = menu_row_at(&$layout, pointer) {
                    let role = if $checkbox_rows && row.checked.is_some() {
                        "checkbox_row"
                    } else {
                        "menu_item"
                    };
                    push!(
                        row.label.clone(),
                        role,
                        true,
                        row.rectangle,
                        MENU_PANEL_DRAW
                    );
                }
            }
        };
    }

    // This actual adopted surface is above all ordinary windows and menus.
    // The map accessor independently refuses protected input owners.
    if let Some(map) = dwell_controller_panel_at(state) {
        push!(
            ui_text("Dwell clicking is paused"),
            "panel",
            false,
            map.panel,
            DWELL_CONTROLLER_DRAW
        );
        if let Some((_, control, rectangle)) = dwell_controller_at(state) {
            let label = match control {
                seeddesk_ui::accessibility::pointer::PointerControl::Resume => "Resume",
                seeddesk_ui::accessibility::pointer::PointerControl::Cancel => "Cancel",
                seeddesk_ui::accessibility::pointer::PointerControl::Ordinary => {
                    unreachable!("controller")
                }
            };
            push!(
                ui_text(label),
                "button",
                true,
                rectangle,
                DWELL_CONTROLLER_DRAW
            );
        }
        return Some(desktop_widget_inspection(nodes));
    }
    if let Some(nodes_for_color) = color_widget_nodes(state, output_rectangle) {
        nodes.extend(nodes_for_color);
        return Some(desktop_widget_inspection(nodes));
    }
    if (capture_indicator(state).is_some()
        || camera_awareness_overlay_visible(state)
        || portal_indicators_active())
        && InteractionRoute::of(state).pointer() == InteractionOwner::Shell
    {
        if let Some(overlay) =
            capture_widget_nodes(state).or_else(|| camera_awareness_widget_nodes(state))
        {
            nodes.extend(overlay);
            return Some(desktop_widget_inspection(nodes));
        }
        // Use the existing exact sharing target's semantic node. Earlier
        // protected controls and Camera coverage retain point occlusion.
        if portal_indicator_claims(state, pointer) {
            if let Some(stop) = portal_share_semantics::ring_stops(state)
                .into_iter()
                .find(|stop| stop.region.contains(pointer))
            {
                nodes.push(WidgetNode {
                    label: stop.label,
                    role: stop.role,
                    interactive: stop.interaction.interactive && stop.interaction.enabled,
                    sources: stop.sources,
                    region: stop.region,
                });
                return Some(desktop_widget_inspection(nodes));
            }
        }
    }

    if !generation.locked() && generation.authentication.is_none() {
        if let Some(printing) = print_widget_nodes(state) {
            nodes.extend(printing);
            return Some(desktop_widget_inspection(nodes));
        }
    }
    // The picker is drawn over everything else of the shell's, the shortcut
    // prompt included, and hidden only behind the curtains.
    if let Some((picker, layout)) = generation
        .portal_picker
        .as_ref()
        .filter(|_| !curtain_modal_active(state, &generation))
        .and_then(|picker| Some((picker, portal_picker_layout(state, picker)?)))
    {
        nodes.push(widget_node(
            match picker.purpose {
                PortalPickerPurpose::ScreenCast { .. } => "Screen sharing request",
                PortalPickerPurpose::RemoteDesktop { .. } => "Remote assistance request",
                PortalPickerPurpose::Screenshot => "Screenshot request",
            },
            "overlay",
            false,
            output_rectangle,
            vec![PORTAL_PICKER_DRAW.source()],
        ));
        if layout.panel.contains(pointer) {
            nodes.push(widget_node(
                portal_picker_title(picker),
                "dialog",
                false,
                layout.panel,
                vec![PORTAL_PICKER_DRAW.source()],
            ));
            if let Some(card) = layout
                .cards
                .iter()
                .find(|card| card.rectangle.contains(pointer))
            {
                push!(
                    card.label
                        .chars()
                        .take(MAX_WIDGET_LABEL_CHARS)
                        .collect::<String>(),
                    "list_item",
                    card.available
                        || (portal_picker_allows_multiple(state, picker)
                            && (picker.selected.as_ref() == Some(&card.choice)
                                || picker.additional_selected.contains(&card.choice))),
                    card.rectangle,
                    PORTAL_PICKER_DRAW
                );
            } else if layout.cancel.contains(pointer) {
                push!("Cancel", "button", true, layout.cancel, PORTAL_PICKER_DRAW);
            } else if layout.confirm.contains(pointer) {
                push!(
                    portal_picker_confirm_text(state, picker),
                    "button",
                    portal_picker_confirm_armed(state, picker),
                    layout.confirm,
                    PORTAL_PICKER_DRAW
                );
            }
        }
        return Some(desktop_widget_inspection(nodes));
    }
    // Wallpaper retains the front consent card; Camera, Background, and Launcher wait behind it.
    if let Some(card) = portal_wallpaper::card_widget_nodes(state, output_rectangle)
        .or_else(|| camera_consent_widget_nodes(state, output_rectangle))
        .or_else(|| background_consent_widget_nodes(state, output_rectangle))
        .or_else(|| launcher_consent_nodes(state, output_rectangle))
    {
        nodes.extend(card);
        return Some(desktop_widget_inspection(nodes));
    }
    if let Some((_, panel, buttons)) = shortcut_prompt_layout(state) {
        nodes.push(widget_node(
            "Application shortcut approval",
            "overlay",
            false,
            output_rectangle,
            vec![SHORTCUT_PROMPT_DRAW.source()],
        ));
        if panel.contains(pointer) {
            nodes.push(widget_node(
                shortcut_prompt_caption(state),
                "dialog",
                false,
                panel,
                vec![SHORTCUT_PROMPT_DRAW.source()],
            ));
        }
        if let Some((i, rectangle)) = buttons
            .iter()
            .enumerate()
            .find(|(_, r)| r.contains(pointer))
        {
            nodes.push(widget_node(
                PROMPT_BUTTONS[i],
                "button",
                generation
                    .application_shortcuts
                    .prompt
                    .as_ref()
                    .is_some_and(|p| p.ready_micros == 0),
                *rectangle,
                vec![
                    SHORTCUT_PROMPT_DEFINITION.source(),
                    SHORTCUT_PROMPT_DRAW.source(),
                    SHORTCUT_PROMPT_ACTION.source(),
                    widget_source!(HitTest),
                ],
            ));
        } else if panel.contains(pointer) {
            if let Some(node) = shortcut_prompt_text_nodes(state, panel)
                .into_iter()
                .rev()
                .find(|node| node.region.contains(pointer))
            {
                nodes.push(node);
            }
        }
        return Some(desktop_widget_inspection(nodes));
    }
    // The On-screen Keyboard renders above all shell panels and the lock prompt while either holds
    // focus; on the lock screen it is nested under the Lock screen node.
    if let Some(keyboard) = onscreen_keyboard_widget_nodes(state) {
        if generation.locked() {
            nodes.push(widget_node(
                "Lock screen".to_owned(),
                "overlay",
                true,
                output_rectangle,
                vec![LOCK_DRAW.source(), LOCK_OVERLAY_HIT_TEST.source()],
            ));
        }
        nodes.extend(keyboard);
        return Some(desktop_widget_inspection(nodes));
    }
    // A Super+Escape shutdown in front of the lock curtain takes precedence where drawn (fullscreen
    // for confirmation, progress plate rect only while running); elsewhere the lock screen stands.
    if generation.locked() && !shutdown_in_front_of_lock_at(state, output_rectangle, pointer) {
        nodes.push(widget_node(
            "Lock screen".to_owned(),
            "overlay",
            true,
            output_rectangle,
            vec![LOCK_DRAW.source(), LOCK_OVERLAY_HIT_TEST.source()],
        ));
        if let Some(layout) = lock_layout(output_rectangle) {
            if let Some((rectangle, label, enabled)) = lock_keyboard_hit(state, pointer) {
                push!(label, "button", enabled, rectangle, LOCK_DRAW);
                return Some(desktop_widget_inspection(nodes));
            }
            if let Some(area) = lock_cards_area(state).filter(|area| area.contains(pointer)) {
                push!(
                    "Activities".to_owned(),
                    "panel",
                    false,
                    area,
                    LOCK_CARDS_DRAW
                );
                for (rectangle, label, value) in lock_card_visible_rows(state) {
                    if rectangle.contains(pointer) {
                        push!(
                            format!("{label}: {value}")
                                .chars()
                                .take(MAX_WIDGET_LABEL_CHARS)
                                .collect::<String>(),
                            "label",
                            false,
                            rectangle,
                            LOCK_CARDS_DRAW
                        );
                    }
                }
            }
            // Never expose passphrase text or character count in widget inspection.
            push!(
                "Passphrase".to_owned(),
                "text_field",
                false,
                layout.field,
                LOCK_DRAW
            );
            // Forecast card controls remain interactive on the lock screen because they only switch
            // the displayed forecast and perform no other action.
            if let Some((card, report)) = layout.forecast.zip(lock_forecast()) {
                if card.contains(pointer) {
                    let view = generation
                        .lock
                        .map(|lock| lock.forecast)
                        .unwrap_or_default();
                    push!(
                        report.title.clone(),
                        "panel",
                        false,
                        card,
                        LOCK_FORECAST_DRAW
                    );
                    if let Some(control) = lock_forecast_control_at(state) {
                        push!(
                            control.label(&report, view),
                            "button",
                            true,
                            lock_forecast_control_box(&lock_forecast_layout(card), control),
                            LOCK_FORECAST_DRAW
                        );
                    }
                }
            }
        }
        if let Some(button) = lock_switch_user_button_at(state).filter(|b| b.contains(pointer)) {
            let settled = generation
                .lock
                .is_some_and(|lock| lock.switch_user_settle_micros == 0);
            push!(
                "Switch user".to_owned(),
                "button",
                settled,
                button,
                LOCK_DRAW
            );
        }
    } else if display_confirmation_visible(state) {
        let (panel, revert, keep) = display_confirmation_layout(output_rectangle);
        push!(
            "Display confirmation".to_owned(),
            "dialog",
            false,
            panel,
            DISPLAY_CONFIRMATION_DRAW
        );
        for (rectangle, label) in [
            (
                revert,
                if matches!(state.display_change, DisplayChange::Pending { .. }) {
                    "Revert"
                } else {
                    "Close"
                },
            ),
            (keep, "Keep"),
        ] {
            if rectangle.contains(pointer)
                && (label != "Keep"
                    || matches!(state.display_change, DisplayChange::Pending { .. }))
            {
                push!(
                    label.to_owned(),
                    "button",
                    generation.display_controls_wait_micros == 0,
                    rectangle,
                    DISPLAY_CONFIRMATION_DRAW
                );
            }
        }
    } else if let Some(prompt) = generation.authentication.as_ref() {
        push!(
            POLKIT_PROMPT_TITLE.to_owned(),
            "dialog",
            true,
            output_rectangle,
            POLKIT_PROMPT_DRAW
        );
        if state.outputs.get(prompt.output) == Some(&output_rectangle) {
            if let Some(layout) = polkit_prompt_layout(state, prompt) {
                // An instruction-only step offers Cancel and its cue and
                // nothing to type, paste or submit; a typed one offers all
                // of them. Neither ever names the credential or its length.
                let settled = polkit_settle_wait(prompt).is_none();
                let row = polkit_credential_row(&layout);
                let typed = !prompt.info_only;
                let status = polkit_status_line(prompt).filter(|_| layout.status.contains(pointer));
                if layout.cancel.contains(pointer) {
                    push!(
                        "Cancel".to_owned(),
                        "button",
                        settled,
                        layout.cancel,
                        POLKIT_PROMPT_DRAW
                    );
                } else if !typed && row.contains(pointer) {
                    let cue = polkit_factor_cue(prompt)
                        .and_then(widget_label_text)
                        .unwrap_or_else(|| "Follow the authentication instructions".to_owned());
                    push!(cue, "label", false, row, POLKIT_PROMPT_DRAW);
                } else if let Some((status, _)) = status {
                    push!(
                        widget_label_text(&status).unwrap_or_else(|| "Paste status".to_owned()),
                        "label",
                        false,
                        layout.status,
                        POLKIT_PROMPT_DRAW
                    );
                } else if typed && layout.authenticate.contains(pointer) {
                    push!(
                        POLKIT_AUTHENTICATE_LABEL.to_owned(),
                        "button",
                        settled,
                        layout.authenticate,
                        POLKIT_PROMPT_DRAW
                    );
                } else if typed && layout.paste.contains(pointer) {
                    push!(
                        "Paste".to_owned(),
                        "button",
                        settled && !polkit_prompt_paste_pending(prompt),
                        layout.paste,
                        POLKIT_PROMPT_DRAW
                    );
                } else if typed && layout.field.contains(pointer) {
                    // Neither the secret nor its length belongs in semantic
                    // inspection. The field is named only for its purpose.
                    push!(
                        widget_label_text(&prompt.prompt)
                            .unwrap_or_else(|| "Authentication credential".to_owned()),
                        "text_field",
                        settled,
                        layout.field,
                        POLKIT_PROMPT_DRAW
                    );
                } else if layout.panel.contains(pointer) {
                    let description = format!(
                        "{}; {}; {}",
                        polkit_application_name(prompt),
                        prompt.account,
                        prompt.action
                    );
                    push!(
                        widget_label_text(&description)
                            .unwrap_or_else(|| "Authentication details".to_owned()),
                        "panel",
                        false,
                        layout.panel,
                        POLKIT_PROMPT_DRAW
                    );
                }
            }
        }
    } else if let Some(ShutdownState::Confirmation(confirmation)) = generation.shutdown.as_ref() {
        let labels = session_end_labels(requested_session_end_directive(&generation));
        push!(
            labels.confirmation.to_owned(),
            "dialog",
            true,
            output_rectangle,
            SHUTDOWN_CONFIRMATION_DRAW
        );
        let index = shutdown_output_index(state, confirmation.output);
        if state.outputs.get(index) == Some(&output_rectangle) {
            if let Some(layout) = shutdown_confirmation_layout(output_rectangle) {
                push!(
                    format!("{} panel", labels.confirmation),
                    "panel",
                    false,
                    layout.panel,
                    SHUTDOWN_CONFIRMATION_DRAW
                );
                if layout.cancel.contains(pointer) {
                    push!(
                        "Cancel".to_owned(),
                        "button",
                        true,
                        layout.cancel,
                        SHUTDOWN_CONFIRMATION_DRAW
                    );
                } else if layout.shutdown.contains(pointer) {
                    push!(
                        labels.action.to_owned(),
                        "button",
                        true,
                        layout.shutdown,
                        SHUTDOWN_CONFIRMATION_DRAW
                    );
                }
            }
        }
    } else if let Some(ShutdownState::Running(transaction)) = generation.shutdown.as_ref() {
        let labels = session_end_labels(requested_session_end_directive(&generation));
        let index = shutdown_output_index(state, transaction.output);
        if state.outputs.get(index) == Some(&output_rectangle) {
            if let Some(layout) = shutdown_progress_layout(output_rectangle, transaction.stage) {
                if layout.panel.contains(pointer) {
                    push!(
                        format!("Safe {} progress", labels.noun),
                        "panel",
                        false,
                        layout.panel,
                        SHUTDOWN_PROGRESS_DRAW
                    );
                    if layout.cancel.contains(pointer) {
                        push!(
                            labels.cancel.to_owned(),
                            "button",
                            true,
                            layout.cancel,
                            SHUTDOWN_PROGRESS_DRAW
                        );
                    } else if layout.wait.is_some_and(|button| button.contains(pointer)) {
                        push!(
                            "Wait".to_owned(),
                            "button",
                            true,
                            layout.wait.expect("the matching wait button exists"),
                            SHUTDOWN_PROGRESS_DRAW
                        );
                    } else if layout.anyway.is_some_and(|button| button.contains(pointer)) {
                        push!(
                            labels.force.to_owned(),
                            "button",
                            true,
                            layout.anyway.expect("the matching override button exists"),
                            SHUTDOWN_PROGRESS_DRAW
                        );
                    }
                }
            }
        }
    } else if let Some((view, layout)) = switcher_at_pointer() {
        push!(
            "Window switcher".to_owned(),
            "panel",
            false,
            layout.panel,
            SWITCHER_DRAW
        );
        if let Some((row, (slot, available))) = layout
            .rows
            .iter()
            .zip(view.slots.iter().zip(&view.available).skip(layout.first))
            .find(|(row, _)| row.row.contains(pointer))
        {
            push!(
                widget_label_text(&slot.title).unwrap_or_else(|| UNNAMED_WINDOW_LABEL.to_owned()),
                "list_item",
                *available,
                row.row,
                SWITCHER_DRAW
            );
        }
    } else if let Some((_, layout)) = open_bar_menu(state) {
        // A row standing for a setting is reported as the box it draws rather
        // than as a plain entry, because that is what pressing it works: the
        // reading beside the label is part of what the row says.
        push_popup_menu!("Menu bar settings", layout, true);
    } else if let Some((_, layout)) = open_desktop_menu(state) {
        push_popup_menu!("Desktop menu", layout, false);
    } else if let Some((_, layout)) = open_status_menu(state) {
        // The overflow of a narrow bar's status group: the same menu panel,
        // carrying the entries the bar had no room for.
        push_popup_menu!("Status menu", layout, false);
    } else if let Some((_, layout)) = open_window_menu(state) {
        // A menu about a chip standing for several windows is named for what it
        // is about, because every entry in it acts on all of them and a reader
        // told "window menu" would be told the wrong thing.
        let name = if window_menu_state(state).is_some_and(|menu| menu.whole_chip) {
            "Program menu"
        } else {
            "Window menu"
        };
        push_popup_menu!(name, layout, false);
    } else if let Some((_, layout)) = open_tray_menu(state) {
        if let Some(panel) = layout
            .panels
            .iter()
            .find(|panel| panel.panel.contains(pointer))
        {
            push!(
                "Tray menu".to_owned(),
                "menu",
                false,
                panel.panel,
                TRAY_MENU_DRAW
            );
            if panel.viewport.scrollbar.is_some()
                && pointer.x >= f64::from(panel.panel.right() - PANEL_SCROLL_GUTTER)
            {
                push!(
                    "Scroll menu".to_owned(),
                    "scrollbar",
                    true,
                    Rect {
                        x: panel.panel.right() - PANEL_SCROLL_GUTTER,
                        width: PANEL_SCROLL_GUTTER,
                        ..panel.panel
                    },
                    MENU_SCROLLBAR_DRAW
                );
            } else if let Some(row) = panel
                .rows
                .iter()
                .find(|row| row.rectangle.contains(pointer))
            {
                push!(
                    row.label.clone(),
                    "menu_item",
                    row.enabled,
                    row.rectangle,
                    TRAY_MENU_DRAW
                );
            }
        }
    } else if let Some((_, layout)) = open_window_list(state) {
        if layout.panel.contains(pointer) {
            push!(
                "Window list".to_owned(),
                "menu",
                false,
                layout.panel,
                WINDOW_LIST_DRAW
            );
            if layout.viewport.scrollbar.is_some()
                && pointer.x >= f64::from(layout.panel.right() - PANEL_SCROLL_GUTTER)
            {
                push!(
                    "Scroll windows".to_owned(),
                    "scrollbar",
                    true,
                    Rect {
                        x: layout.panel.right() - PANEL_SCROLL_GUTTER,
                        width: PANEL_SCROLL_GUTTER,
                        ..layout.panel
                    },
                    MENU_SCROLLBAR_DRAW
                );
            } else if let Some(row) = layout
                .rows
                .iter()
                .find(|row| row.rectangle.contains(pointer))
            {
                push!(
                    widget_label_text(row.title.as_ref())
                        .unwrap_or_else(|| UNNAMED_WINDOW_LABEL.to_owned()),
                    "list_item",
                    row.available,
                    row.rectangle,
                    WINDOW_LIST_DRAW
                );
            }
        }
    } else if let Some((_, output)) = open_menu_output(state) {
        let panel = menu_panel_rect(output);
        if panel.contains(pointer) {
            push!(
                "Start menu".to_owned(),
                "menu",
                false,
                panel,
                START_MENU_DRAW
            );
            if let Some(layout) = menu_layout(output) {
                let items = menu_items();
                if layout.search.contains(pointer) {
                    push!(
                        "Search programs".to_owned(),
                        "text_field",
                        true,
                        layout.search,
                        MENU_SEARCH_DRAW
                    );
                } else if let Some((rectangle, filter)) = layout
                    .rail_rows
                    .iter()
                    .find(|(rectangle, _)| rectangle.contains(pointer))
                {
                    push!(
                        menu_filter_label(*filter).to_owned(),
                        "list_item",
                        !menu_catalog_layout_settling(),
                        *rectangle,
                        MENU_RAIL_DRAW
                    );
                } else if let Some((row, item)) = layout
                    .rows
                    .iter()
                    .find(|row| row.rectangle.contains(pointer))
                    .and_then(|row| {
                        layout
                            .matched
                            .get(row.matched)
                            .and_then(|index| items.get(*index))
                            .map(|item| (row, item))
                    })
                {
                    push!(
                        match (&item.keys, item.filter) {
                            (Some(keys), MenuFilter::Shortcuts) => format!("{}, {keys}", item.name),
                            _ => item.name.to_string(),
                        },
                        "menu_item",
                        !menu_action_pending(item.action),
                        row.rectangle,
                        MENU_ROW_DRAW
                    );
                } else if let Some((rectangle, index)) = layout
                    .footer_buttons
                    .iter()
                    .find(|(rectangle, _)| rectangle.contains(pointer))
                {
                    push!(
                        SESSION_BUTTONS[*index].label.to_owned(),
                        "button",
                        true,
                        *rectangle,
                        MENU_FOOTER_DRAW
                    );
                } else if let Some(reach) = layout
                    .scrollbar_reach()
                    .filter(|reach| reach.contains(pointer))
                {
                    // Report the scrollbar at its full hit-test reach rather than its 6-pixel drawn
                    // track so presses alongside the track still match the described control.
                    push!(
                        "Scroll programs".to_owned(),
                        "scrollbar",
                        !menu_catalog_layout_settling(),
                        reach,
                        MENU_SCROLLBAR_DRAW
                    );
                }
            }
        }
    } else if let Some((_, layout)) = open_tray_overflow(state) {
        if layout.panel.contains(pointer) {
            push!(
                ui_static("Tray icons").to_owned(),
                "panel",
                false,
                layout.panel,
                TRAY_OVERFLOW_DRAW
            );
            if let Some(row) = layout
                .rows
                .iter()
                .find(|row| row.rectangle.contains(pointer))
            {
                push!(
                    tray_overflow_row_name(&row.item),
                    "list_item",
                    row.available,
                    row.rectangle,
                    TRAY_OVERFLOW_DRAW
                );
            } else if let Some((track, _)) = layout
                .scrollbar
                .filter(|(track, _)| track.contains(pointer))
            {
                push!(
                    ui_static("Scroll tray icons").to_owned(),
                    "scrollbar",
                    false,
                    track,
                    TRAY_OVERFLOW_DRAW
                );
            }
        }
    } else if let Some((_, layout)) = open_warning_window(state) {
        if layout.panel.contains(pointer) {
            push!(
                "Warnings".to_owned(),
                "panel",
                false,
                layout.panel,
                WARNINGS_DRAW
            );
            if layout.title.contains(pointer) {
                push!(
                    "Warnings title".to_owned(),
                    "label",
                    false,
                    layout.title,
                    WARNINGS_DRAW
                );
            } else if let Some(row) = layout
                .rows
                .iter()
                .find(|row| row.rectangle.contains(pointer))
            {
                if row.close.contains(pointer) {
                    push!(
                        "Delete warning".to_owned(),
                        "button",
                        !warning_controls_blocked(pointer),
                        row.close,
                        WARNINGS_DRAW
                    );
                } else {
                    let warnings = current_warnings();
                    let label = warnings
                        .get(row.warning)
                        .and_then(|warning| widget_label_text(&warning.title))
                        .unwrap_or_else(|| "Warning".to_owned());
                    let interactive = !warning_controls_blocked(pointer)
                        && warnings.get(row.warning).is_some_and(|warning| {
                            warning_row_answers_press(warning, &catalog_applications())
                        });
                    push!(label, "warning", interactive, row.rectangle, WARNINGS_DRAW);
                }
            }
        }
    } else if let Some((_, output)) = settings_output(state) {
        if let Some(layout) = settings_layout(output) {
            if layout.panel.contains(pointer) {
                push!(
                    display_settings_title().to_owned(),
                    "panel",
                    false,
                    layout.panel,
                    SETTINGS_DRAW
                );
                let target = display_settings_targets(state, &layout)
                    .into_iter()
                    .find(|(rectangle, _, _, _)| rectangle.contains(pointer));
                if let Some((rectangle, label, role, interactive)) = target {
                    push!(
                        label.to_owned(),
                        role,
                        interactive,
                        rectangle,
                        SETTINGS_DRAW
                    );
                    if role == "stepper" {
                        let (previous, _, next) = stepper_boxes(rectangle);
                        for (control, direction) in [(previous, "Previous"), (next, "Next")] {
                            if control.contains(pointer) {
                                push!(
                                    format!("{direction}: {label}"),
                                    "button",
                                    interactive,
                                    control,
                                    SETTINGS_DRAW
                                );
                            }
                        }
                    }
                }
            }
        }
    } else if let Some((settings, panel, rows)) = time_settings_layout(state) {
        if panel.contains(pointer) {
            push!(
                ui_text(if settings.calendar {
                    "Calendar settings"
                } else {
                    "Clock settings"
                }),
                "panel",
                false,
                panel,
                TIME_SETTINGS_DRAW
            );
            let preview = Rect {
                y: panel.y + 28,
                height: 26,
                ..panel
            };
            if preview.contains(pointer) {
                push!(
                    time_settings_preview(state, settings.calendar),
                    "text",
                    false,
                    preview,
                    TIME_SETTINGS_DRAW
                );
            }
            for (row, label) in rows
                .into_iter()
                .zip(time_settings_labels(settings.calendar))
            {
                if row.contains(pointer) {
                    push!(label, "button", true, row, TIME_SETTINGS_DRAW);
                    break;
                }
            }
        }
    } else if let Some((_, output)) = calendar_output(state) {
        if let Some(layout) = calendar_layout(output) {
            if layout.panel.contains(pointer) {
                push!(
                    "Calendar".to_owned(),
                    "panel",
                    false,
                    layout.panel,
                    CALENDAR_DRAW
                );
                let target = [
                    (layout.previous, "Previous month", "button", true),
                    (layout.next, "Next month", "button", true),
                    (layout.settings, "Calendar settings", "button", true),
                    (layout.title, "Month", "label", false),
                    (layout.weekdays, "Weekday headings", "label_group", false),
                    (layout.grid, "Days", "grid", false),
                ]
                .into_iter()
                .find(|(rectangle, _, _, _)| rectangle.contains(pointer));
                if let Some((rectangle, label, role, interactive)) = target {
                    push!(
                        label.to_owned(),
                        role,
                        interactive,
                        rectangle,
                        CALENDAR_DRAW
                    );
                }
            }
        }
    } else if let Some(layout) = open_notification_detail(state) {
        // Omit user notification content from inspection; expose only the stable control kind.
        if layout.panel.contains(pointer) {
            push!(
                ui_static("Notification").to_owned(),
                "panel",
                false,
                layout.panel,
                NOTIFICATION_DETAIL_DRAW
            );
            if layout.back.contains(pointer) {
                push!(
                    ui_static("Back to notifications").to_owned(),
                    "button",
                    true,
                    layout.back,
                    NOTIFICATION_DETAIL_DRAW
                );
            } else if layout.copy.contains(pointer) {
                push!(
                    ui_static("Copy notification").to_owned(),
                    "button",
                    true,
                    layout.copy,
                    NOTIFICATION_DETAIL_DRAW
                );
            } else if let Some((rectangle, _)) = layout
                .actions
                .iter()
                .find(|(rectangle, _)| rectangle.contains(pointer))
            {
                push!(
                    "Notification action".to_owned(),
                    "button",
                    layout.actions_live,
                    *rectangle,
                    NOTIFICATION_DETAIL_DRAW
                );
            } else if let Some((track, _)) = layout
                .scrollbar
                .filter(|(track, _)| track.contains(pointer))
            {
                push!(
                    ui_static("Scroll notification").to_owned(),
                    "scrollbar",
                    false,
                    track,
                    NOTIFICATION_DETAIL_DRAW
                );
            } else if layout.text.contains(pointer) {
                push!(
                    ui_static("Notification text").to_owned(),
                    "label",
                    false,
                    layout.text,
                    NOTIFICATION_DETAIL_DRAW
                );
            }
        }
    } else if let Some(layout) = notification_center_layout(state) {
        let snapshot = notification_center_snapshot(state);
        if layout.panel.contains(pointer) {
            // Notification strings are user content. The shell's inspection
            // names only the stable kind of control under the pointer, never
            // the application, summary, body, or declared action label.
            push!(
                "Notification center".to_owned(),
                "panel",
                false,
                layout.panel,
                NOTIFICATION_CENTER_DRAW
            );
            let (label, role, interactive, rectangle) =
                match notification_control_hit_at(state, false) {
                    Some(NotificationHit::CenterClose) => {
                        ("Close notification center", "button", true, layout.close)
                    }
                    Some(NotificationHit::CenterClear) => (
                        "Clear notifications",
                        "button",
                        notification_clear_ready(),
                        layout.clear,
                    ),
                    Some(NotificationHit::CenterDoNotDisturb) => (
                        "Do Not Disturb",
                        "checkbox_row",
                        true,
                        layout.do_not_disturb,
                    ),
                    Some(NotificationHit::CenterDismiss(index)) => (
                        "Delete notification",
                        "button",
                        true,
                        layout
                            .rows
                            .iter()
                            .find(|row| row.record == index)
                            .map(|row| row.card.close)
                            .unwrap_or(layout.panel),
                    ),
                    Some(NotificationHit::CenterAction(index, action)) => (
                        "Notification action",
                        "button",
                        true,
                        layout
                            .rows
                            .iter()
                            .find(|row| row.record == index)
                            .and_then(|row| {
                                snapshot
                                    .items
                                    .get(index)
                                    .and_then(|record| {
                                        record
                                            .notification
                                            .actions
                                            .iter()
                                            .position(|declared| declared.key == action)
                                    })
                                    .and_then(|action| row.card.actions.get(action).copied())
                            })
                            .unwrap_or(layout.panel),
                    ),
                    Some(NotificationHit::CenterDefault(index)) => (
                        "Notification action",
                        "button",
                        true,
                        layout
                            .rows
                            .iter()
                            .find(|row| row.record == index)
                            .map(|row| row.card.panel)
                            .unwrap_or(layout.panel),
                    ),
                    Some(NotificationHit::CenterDetail(index)) => (
                        "Show the whole notification",
                        "button",
                        true,
                        layout
                            .rows
                            .iter()
                            .find(|row| row.record == index)
                            .map(|row| row.detail)
                            .unwrap_or(layout.panel),
                    ),
                    Some(NotificationHit::CenterSelect(index)) => (
                        "Notification",
                        "list_item",
                        true,
                        layout
                            .rows
                            .iter()
                            .find(|row| row.record == index)
                            .map(|row| row.card.panel)
                            .unwrap_or(layout.panel),
                    ),
                    _ => ("Notification center", "panel", false, layout.panel),
                };
            let interactive = interactive
                && layout
                    .rows
                    .iter()
                    .find(|row| row.card.panel.contains(pointer))
                    .is_none_or(|row| {
                        row.available
                            && notification_target_ready(
                                true,
                                &snapshot.items[row.record].notification.key,
                            )
                    });
            if role != "panel" {
                push!(
                    label.to_owned(),
                    role,
                    interactive,
                    rectangle,
                    NOTIFICATION_CENTER_DRAW
                );
            }
        }
    } else if let Some(popup) = notification_popup_layouts(state)
        .into_iter()
        .find(|popup| popup.card.panel.contains(pointer))
    {
        push!(
            "Notification popup".to_owned(),
            "panel",
            false,
            popup.card.panel,
            NOTIFICATION_POPUP_DRAW
        );
        let (label, rectangle) = match notification_control_hit_at(state, false) {
            Some(NotificationHit::PopupDismiss(_)) => ("Delete notification", popup.card.close),
            Some(NotificationHit::PopupAction(_, action)) => {
                let rectangle = generation
                    .notifications
                    .items
                    .get(popup.record)
                    .and_then(|record| {
                        record
                            .notification
                            .actions
                            .iter()
                            .position(|declared| declared.key == action)
                    })
                    .and_then(|action| popup.card.actions.get(action).copied())
                    .unwrap_or(popup.card.panel);
                ("Notification action", rectangle)
            }
            Some(NotificationHit::PopupDefault(_)) => ("Notification action", popup.card.panel),
            Some(NotificationHit::PopupPlate) => ("Notification", popup.card.panel),
            _ => ("Notification", popup.card.panel),
        };
        push!(
            label.to_owned(),
            "button",
            notification_target_ready(false, &popup.key)
                && !matches!(
                    notification_hit_at(state),
                    Some(NotificationHit::PopupPlate)
                ),
            rectangle,
            NOTIFICATION_POPUP_DRAW
        );
    } else if let Some(card) = window_recovery_nodes(state) {
        // A window's recovery card stands over that window and below the
        // notification popups and every panel and menu above, so a press
        // where a popup covers it reaches the popup.
        nodes.extend(card);
    }

    if nodes.len() == 1 {
        let (index, output) = shell_outputs(state)
            .into_iter()
            .enumerate()
            .find(|(_, output)| output.rectangle == output_rectangle)?;
        if output.shows_bar() && bar_rect(output).contains(pointer) {
            let bar = bar_rect(output);
            push!("Menu bar".to_owned(), "bar", false, bar, BAR_DRAW);
            if menu_button_rect(output).contains(pointer) {
                push!(
                    "Menu".to_owned(),
                    "button",
                    true,
                    menu_button_rect(output),
                    BAR_DRAW
                );
            } else if let Some((desktop, rectangle)) =
                virtual_desktop_buttons(output, output.desktops)
                    .into_iter()
                    .find(|(_, rectangle)| rectangle.contains(pointer))
            {
                push!(
                    virtual_desktop_button_label(&generation, desktop),
                    "button",
                    true,
                    rectangle,
                    BAR_DRAW
                );
            } else {
                // Only compute the bar's window projection when the pointer falls
                // within the strip span along the bar axis, and reuse that single
                // projection for both scrollbar and chip hit-testing.
                let bar_view = window_strip(output)
                    .filter(|strip| {
                        let axis = if output.edge.is_side() {
                            pointer.y
                        } else {
                            pointer.x
                        };
                        axis >= f64::from(output.edge.start(*strip))
                            && axis < f64::from(output.edge.end(*strip))
                    })
                    .and_then(|_| displayed_bar_projection(state, index));
                if let Some(reach) = bar_view
                    .as_ref()
                    .and_then(|view| view.scrollbar)
                    .map(|(track, _)| {
                        // A little deeper than the track is drawn, both ways.
                        if output.edge.is_side() {
                            Rect {
                                x: track.x - 2,
                                width: 7,
                                ..track
                            }
                        } else {
                            Rect {
                                y: track.y - 2,
                                height: 7,
                                ..track
                            }
                        }
                    })
                    .filter(|reach| reach.contains(pointer))
                {
                    push!(
                        "Scroll programs".to_owned(),
                        "scrollbar",
                        true,
                        reach,
                        MENU_SCROLLBAR_DRAW
                    );
                } else if let Some(button) = bar_view
                    .into_iter()
                    .flat_map(|view| view.buttons)
                    .find(|button| button.hitbox().contains(pointer))
                {
                    let (name, role) = match button.entry.window() {
                        Some(_) => (format!("{} window", button.entry.label), "window_button"),
                        None => (
                            format!("{} program", button.entry.label),
                            "pinned_program_button",
                        ),
                    };
                    // Truncate client-provided chip labels via `widget_label_text`; an over-length
                    // string would fail validation and cancel an active pick when a window renames.
                    push!(
                        widget_label_text(&name).unwrap_or_else(|| UNNAMED_WINDOW_LABEL.to_owned()),
                        role,
                        button.available,
                        button.hitbox(),
                        BAR_CHIP_DRAW
                    );
                } else {
                    let status = bar_status(output);
                    if let Some(clock) = status.clock.filter(|clock| clock.contains(pointer)) {
                        push!("Clock".to_owned(), "button", true, clock, BAR_DRAW);
                    } else if let Some(area) = status
                        .status
                        .filter(|area| area.rectangle().contains(pointer))
                    {
                        // Status buttons pair a stable name prefix with live reading text so callers
                        // (like `desktop_label_matches` in the VM harness) match the stable prefix even
                        // if readings (e.g. volume) change before a press.
                        push!(
                            "System status".to_owned(),
                            "toolbar",
                            false,
                            area.rectangle(),
                            BAR_DRAW
                        );
                        let readings = status_readings();
                        match area {
                            StatusArea::Overflow(rectangle) => push!(
                                "System status".to_owned(),
                                "button",
                                true,
                                rectangle,
                                BAR_DRAW
                            ),
                            StatusArea::Group(group) => {
                                if let Some((button, rectangle)) =
                                    status_button_rects(output.edge, group, output.status)
                                        .into_iter()
                                        .find(|(_, rectangle)| rectangle.contains(pointer))
                                {
                                    push!(
                                        widget_label_text(&format!(
                                            "{}: {}",
                                            status_button_name(button),
                                            status_button_detail(button, &readings)
                                        ))
                                        .unwrap_or_else(|| status_button_name(button).to_owned()),
                                        "button",
                                        true,
                                        rectangle,
                                        BAR_DRAW
                                    );
                                }
                            }
                        }
                    } else if let Some(tray) = status.tray.filter(|tray| tray.contains(pointer)) {
                        push!("Status tray".to_owned(), "toolbar", false, tray, BAR_DRAW);
                        if let Some((_, item_index, item)) = tray_item_at(state) {
                            let label = match item {
                                TrayItem::Notifications => {
                                    match generation.notifications.unread() {
                                        0 => "Notifications".to_owned(),
                                        unread => format!("Notifications ({unread} unread)"),
                                    }
                                }
                                TrayItem::Warnings => {
                                    format!("Warnings ({})", warning_count())
                                }
                                TrayItem::Keyboard => {
                                    keyboard_presentation(state).access_label().to_owned()
                                }
                            };
                            push!(
                                label,
                                "button",
                                item != TrayItem::Keyboard || onscreen_keyboard_available(state),
                                tray_item_rect(output.edge, tray, item_index),
                                BAR_DRAW
                            );
                        } else if let Some((_, rectangle)) = tray_overflow_button_at(state) {
                            push!(
                                ui_static("More tray icons").to_owned(),
                                "button",
                                true,
                                rectangle,
                                BAR_DRAW
                            );
                        } else if let Some((_, rectangle, item)) = tray_item_boxes_on(state)
                            .into_iter()
                            .find(|(_, rectangle, _)| rectangle.contains(pointer))
                        {
                            push!(
                                widget_label_text(&item.title)
                                    .unwrap_or_else(|| "Program status".to_owned()),
                                "button",
                                true,
                                rectangle,
                                BAR_DRAW
                            );
                        }
                    } else if let Some(frame_rate) = status
                        .frame_rate
                        .filter(|frame_rate| frame_rate.contains(pointer))
                    {
                        // Use the reserved label box and static name "Frame rate" (never the live FPS
                        // reading) so per-tick updates do not churn widget identity during pointer
                        // tracking.
                        push!(
                            "Frame rate".to_owned(),
                            "label",
                            false,
                            frame_rate,
                            BAR_DRAW
                        );
                    }
                }
            }
        } else if let Some(field) = desktop_rename_field(state).filter(|field| {
            field.rectangle.contains(pointer)
                || field.reason.is_some_and(|reason| reason.contains(pointer))
        }) {
            // Named and placed, and nothing about it says what it holds — the
            // same rule the passphrase field is reported under. A name being
            // typed is the user's, not the shell's to publish.
            push!(
                "Entry name".to_owned(),
                "text_field",
                desktop_rename_has_keys(state),
                field
                    .reason
                    .filter(|reason| reason.contains(pointer))
                    .unwrap_or(field.rectangle),
                RENAME_DRAW
            );
        } else if let Some(frame) = launch_placeholder_widget_node(state) {
            // A frame for a window on its way is drawn over every window and
            // its chrome, and takes the press, so it is what stands here.
            nodes.push(frame);
        } else if let Some(chrome) = title_bar_widget_nodes(state) {
            // A window's own chrome is asked about after every bar, panel, and
            // name field the shell opens and before the grid underneath it,
            // which is the order the scene composes the three in.
            nodes.extend(chrome);
        } else if let Some(tile) = desktop_tile_at(state).filter(|_| !pointer_on_a_window(state)) {
            // The desktop grid is composited below all windows (unlike the shell scene above them),
            // so tiles only answer when uncovered (`!pointer_on_a_window`) and name
            // `desktop_tile_at` rather than `shell_button_at`.
            nodes.push(widget_node(
                "Desktop item",
                "desktop_item",
                desktop_tile_available(tile),
                tile.rectangle,
                vec![DESKTOP_ITEM_DRAW.source(), DESKTOP_ITEM_HIT_TEST.source()],
            ));
        }
    }
    if bar_blocked_at(state) {
        for node in &mut nodes {
            node.interactive = false;
        }
    }
    (nodes.len() > 1).then(|| desktop_widget_inspection(nodes))
}

fn desktop_widget_inspection(nodes: Vec<WidgetNode>) -> WidgetInspection {
    WidgetInspection {
        application_id: "seeddesk-desktop".to_owned(),
        build_id: build_id().to_owned(),
        desktop_ancestors: nodes.len(),
        nodes,
    }
}

pub(super) fn window_widget_inspection(
    state: &DesktopState,
    window: &DesktopWindow,
) -> WidgetInspection {
    let output = state
        .outputs
        .iter()
        .copied()
        .find(|output| {
            window.rectangle.x < output.right()
                && window.rectangle.right() > output.x
                && window.rectangle.y < output.bottom()
                && window.rectangle.bottom() > output.y
        })
        .unwrap_or(window.rectangle);
    WidgetInspection {
        application_id: window
            .application_id
            .clone()
            .unwrap_or_else(|| "unmanaged".to_owned()),
        build_id: build_id().to_owned(),
        desktop_ancestors: 2,
        nodes: vec![
            output_widget_node(output),
            widget_node(
                "Application window",
                "window",
                true,
                window.rectangle,
                vec![WINDOW_DRAW.source(), widget_source!(HitTest)],
            ),
        ],
    }
}

/// Describe the actual Client on the visible background or lock curtain.
/// Output roots retain their modal/work Scope; this facet does not claim that
/// the desktop background is visible behind the lock.
pub(super) fn appearance_background_value(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<(String, WidgetValue)> {
    let kind = if node.role == "background"
        && node.sources == [BACKGROUND_DRAW.source()]
        && !generation_state(state).locked()
    {
        "background"
    } else if node.role == "overlay"
        && node.label == "Lock screen"
        && node.sources == [LOCK_DRAW.source(), LOCK_OVERLAY_HIT_TEST.source()]
        && generation_state(state).locked()
    {
        "lock-background"
    } else {
        return None;
    };
    let index = state
        .outputs
        .iter()
        .position(|output| node.region == WidgetRegion::logical(*output))?;
    let mut value = adopted_appearance_value(&state.displays);
    // Adopted, but still showing the art the screen held before: a reader
    // waiting for the new appearance on screen waits for this too.
    if let WidgetValue::Resource {
        incarnation,
        complete: true,
        ..
    } = &mut value
    {
        if backgrounds_preparing(generation_state(state).locked()) {
            *incarnation = "preparing".to_owned();
        }
    }
    Some((format!("appearance-{kind}-{}", index + 1), value))
}

pub(super) fn pointer_widget_context(state: &DesktopState) -> (WidgetInspection, Option<u64>) {
    if let Some(inspection) = shell_widget_inspection(state) {
        return (inspection, None);
    }
    if let Some(window) = state.windows.iter().rev().find(|window| {
        window.mapped && window.presentation.shown && window.rectangle.contains(state.pointer)
    }) {
        return (window_widget_inspection(state, window), Some(window.id));
    }
    let output = widget_output_at(state)
        .map(|(_, output)| output)
        .unwrap_or(Rect {
            x: state.pointer.x.floor() as i32,
            y: state.pointer.y.floor() as i32,
            width: 1,
            height: 1,
        });
    (
        WidgetInspection {
            application_id: "seeddesk-desktop".to_owned(),
            build_id: build_id().to_owned(),
            desktop_ancestors: 2,
            nodes: vec![
                output_widget_node(output),
                widget_node(
                    "Desktop background",
                    "background",
                    false,
                    output,
                    vec![BACKGROUND_DRAW.source()],
                ),
            ],
        },
        None,
    )
}

/// Only client windows and their generation-owned title-bar chrome (containing a `window` ancestor
/// in the shell hierarchy) resolve to a target window; shell bars, menus, and dialogs must not fall
/// through to windows behind them.
pub(super) fn pointer_window_process_context(
    state: &DesktopState,
) -> (WidgetInspection, Option<u64>) {
    let shell = shell_widget_inspection(state);
    let shell_is_window_chrome = shell.as_ref().is_some_and(|inspection| {
        inspection
            .nodes
            .iter()
            .any(|node| node.role == "window" && node.region.contains(state.pointer))
    });
    let window_may_be_selected = shell.is_none() || shell_is_window_chrome;
    if window_may_be_selected {
        if let Some(window) = state.windows.iter().rev().find(|window| {
            window.mapped && window.presentation.shown && window.rectangle.contains(state.pointer)
        }) {
            return (window_widget_inspection(state, window), Some(window.id));
        }
    }
    let inspection = shell.unwrap_or_else(|| pointer_widget_context(state).0);
    (inspection, None)
}

pub(super) fn begin_widget_picker(state: &mut DesktopState, picker: u64) -> DesktopAction {
    if !InteractionRoute::of(state).permits_picker() {
        return DesktopAction::CompleteWidgetPick {
            picker,
            selection: None,
        };
    }
    retire_interaction_input(state);
    // Two modal tools cannot both own the click.  A pick requested while the
    // snipping tool is open replaces it because the request came from an
    // explicit control in a client window, not from a stray key.
    let (inspection, window) = pointer_widget_context(state);
    let selected = inspection.nodes.len().saturating_sub(1);
    update_generation_state(state, |generation| {
        generation.snip = None;
        generation.widget_picker = Some(WidgetPicker {
            picker,
            purpose: DesktopPickerPurpose::Widget,
            query: 1,
            window,
            inspection,
            selected,
            confirming: false,
        });
    });
    window.map_or(DesktopAction::None, |window| DesktopAction::QueryWidget {
        picker,
        query: 1,
        window,
    })
}

pub(super) fn begin_window_process_picker(
    state: &mut DesktopState,
    picker: u64,
    purpose: WindowPickPurpose,
) -> DesktopAction {
    if !InteractionRoute::of(state).permits_picker() {
        return DesktopAction::CompleteWindowProcessPick {
            picker,
            window: None,
        };
    }
    retire_interaction_input(state);
    let (inspection, window) = pointer_window_process_context(state);
    let selected = inspection.nodes.len().saturating_sub(1);
    update_generation_state(state, |generation| {
        generation.snip = None;
        generation.widget_picker = Some(WidgetPicker {
            picker,
            purpose: match purpose {
                WindowPickPurpose::FindProcess => DesktopPickerPurpose::WindowProcess,
                WindowPickPurpose::AgentControl => DesktopPickerPurpose::WindowControl,
            },
            query: 0,
            window,
            inspection,
            selected,
            confirming: false,
        });
    });
    DesktopAction::None
}

pub(super) fn update_widget_picker_at_pointer(state: &mut DesktopState) -> DesktopAction {
    let Some(picker) = generation_state(state).widget_picker.clone() else {
        return DesktopAction::None;
    };
    if picker.confirming {
        return DesktopAction::None;
    }
    if picker.purpose.picks_whole_window() {
        let (inspection, window) = pointer_window_process_context(state);
        update_generation_state(state, |generation| {
            if let Some(active) = generation.widget_picker.as_mut() {
                active.window = window;
                replace_widget_hierarchy(active, inspection);
            }
        });
        return DesktopAction::None;
    }
    let (context, window) = pointer_widget_context(state);
    let same_owner = window == picker.window;
    let same_context = match window {
        // Client answers extend the two generation-owned output/window levels, so a prefix match
        // catches crossing windows, popups, or shell UI that invalidate the standing answer.
        Some(_) => picker.inspection.nodes.starts_with(&context.nodes),
        // Shell hierarchies are local and cheap to derive in full. Comparing
        // them catches a pointer entering a row inside a panel or a control
        // inside the bar even while the parent region still contains it.
        None => picker.inspection == context,
    };
    let still_inside_leaf = picker
        .inspection
        .nodes
        .last()
        .is_some_and(|node| node.region.contains(state.pointer));
    if same_owner && same_context && still_inside_leaf {
        // Re-query client on motion even inside the current leaf so containers/fallbacks refine
        // (broker coalesces to 1 in-flight + 1 queued).
        let Some(window) = picker.window else {
            return DesktopAction::None;
        };
        let query = picker.query.wrapping_add(1);
        update_generation_state(state, |generation| {
            if let Some(active) = generation.widget_picker.as_mut() {
                active.query = query;
            }
        });
        return DesktopAction::QueryWidget {
            picker: picker.picker,
            query,
            window,
        };
    }
    refresh_widget_picker_from_context(state, picker, context, window)
}

pub(super) fn refresh_widget_picker(
    state: &mut DesktopState,
    picker: WidgetPicker,
) -> DesktopAction {
    let (inspection, window) = pointer_widget_context(state);
    refresh_widget_picker_from_context(state, picker, inspection, window)
}

pub(super) fn refresh_widget_picker_from_context(
    state: &mut DesktopState,
    picker: WidgetPicker,
    inspection: WidgetInspection,
    window: Option<u64>,
) -> DesktopAction {
    let query = picker.query.wrapping_add(1);
    update_generation_state(state, |generation| {
        if let Some(active) = generation.widget_picker.as_mut() {
            active.query = query;
            active.window = window;
            replace_widget_hierarchy(active, inspection);
        }
    });
    window.map_or(DesktopAction::None, |window| DesktopAction::QueryWidget {
        picker: picker.picker,
        query,
        window,
    })
}

pub(super) fn accept_widget_inspection(
    state: &mut DesktopState,
    picker: u64,
    query: u32,
    window: u64,
    inspection: Option<WidgetInspection>,
) -> DesktopAction {
    let Some(active) = generation_state(state).widget_picker.clone() else {
        return DesktopAction::None;
    };
    if active.picker != picker || active.query != query || active.window != Some(window) {
        return DesktopAction::None;
    }
    if active.purpose != DesktopPickerPurpose::Widget {
        return DesktopAction::None;
    }
    if active.confirming {
        return DesktopAction::None;
    }
    let Some(mut inspection) = inspection else {
        return DesktopAction::None;
    };
    if !inspection
        .nodes
        .last()
        .is_some_and(|node| node.region.contains(state.pointer))
    {
        // If the pointer left the queried region while the client answered asynchronously, refresh
        // once; keeping only one query in flight avoids spurious protocol errors for well-behaved
        // clients.
        return refresh_widget_picker(state, active);
    }
    let Some(window) = state
        .windows
        .iter()
        .find(|candidate| candidate.id == window)
    else {
        return refresh_widget_picker(state, active);
    };
    let context = window_widget_inspection(state, window).nodes;
    let room = MAX_WIDGET_NODES.saturating_sub(context.len());
    if inspection.nodes.len() > room {
        inspection.nodes = inspection.nodes.split_off(inspection.nodes.len() - room);
    }
    inspection.desktop_ancestors = context.len();
    inspection.nodes.splice(0..0, context);
    if validate_widget_inspection(&inspection).is_err() {
        return DesktopAction::None;
    }
    let nodes = inspection.nodes.len();
    let ancestors = inspection.desktop_ancestors;
    let mut answered = false;
    update_generation_state(state, |generation| {
        if let Some(active) = generation.widget_picker.as_mut() {
            answered = replace_widget_hierarchy(active, inspection);
        }
    });
    if answered {
        // Emit count-only journal marker so observers can tell async client hierarchy arrival from
        // the initial stub without logging client text.
        eprintln!("widget_pick_hierarchy_answered nodes={nodes} desktop_ancestors={ancestors}");
    }
    DesktopAction::None
}

/// Preserve walked selection depth when the replacement hierarchy matches the current one.
pub(super) fn replace_widget_hierarchy(
    picker: &mut WidgetPicker,
    inspection: WidgetInspection,
) -> bool {
    if picker.inspection == inspection {
        return false;
    }
    picker.selected = inspection.nodes.len().saturating_sub(1);
    picker.inspection = inspection;
    true
}

pub(super) fn step_widget_picker(state: &mut DesktopState, toward_parent: bool) {
    update_generation_state(state, |generation| {
        let Some(picker) = generation.widget_picker.as_mut() else {
            return;
        };
        if picker.confirming || picker.purpose != DesktopPickerPurpose::Widget {
            return;
        }
        picker.selected = if toward_parent {
            picker.selected.saturating_sub(1)
        } else {
            (picker.selected + 1).min(picker.inspection.nodes.len().saturating_sub(1))
        };
    });
}

pub(super) fn finish_widget_picker(state: &mut DesktopState, picked: bool) -> DesktopAction {
    let picker = generation_state(state).widget_picker.clone();
    update_generation_state(state, |generation| generation.widget_picker = None);
    let Some(picker) = picker else {
        return DesktopAction::None;
    };
    match picker.purpose {
        DesktopPickerPurpose::Widget => DesktopAction::CompleteWidgetPick {
            picker: picker.picker,
            selection: picked.then_some(WidgetSelection {
                inspection: picker.inspection,
                window: picker.window,
                selected: picker.selected,
            }),
        },
        DesktopPickerPurpose::WindowProcess | DesktopPickerPurpose::WindowControl => {
            DesktopAction::CompleteWindowProcessPick {
                picker: picker.picker,
                window: picked.then_some(picker.window).flatten(),
            }
        }
    }
}

pub(super) fn handle_widget_picker_button(
    state: &mut DesktopState,
    button: u32,
    button_state: DesktopPointerButtonState,
) -> DesktopAction {
    if button == SECONDARY_POINTER_BUTTON {
        // Cancel on secondary button press (matching Escape) so the press is verified inside the
        // modal pick; ignore release because the broker withholds paired modal releases from
        // underlying windows.
        return match button_state {
            DesktopPointerButtonState::Pressed => finish_widget_picker(state, false),
            DesktopPointerButtonState::Released => DesktopAction::None,
        };
    }
    if button != PRIMARY_POINTER_BUTTON {
        return DesktopAction::None;
    }
    match button_state {
        DesktopPointerButtonState::Pressed => {
            // Re-settle synchronous whole-window picks on press because prior motion may be
            // coalesced; async widget picks keep their last reply.
            if generation_state(state)
                .widget_picker
                .as_ref()
                .is_some_and(|picker| picker.purpose.picks_whole_window())
            {
                let _ = update_widget_picker_at_pointer(state);
            }
            update_generation_state(state, |generation| {
                if let Some(picker) = generation.widget_picker.as_mut() {
                    picker.confirming = true;
                }
            });
            DesktopAction::None
        }
        DesktopPointerButtonState::Released
            if generation_state(state)
                .widget_picker
                .as_ref()
                .is_some_and(|picker| picker.confirming) =>
        {
            finish_widget_picker(state, true)
        }
        DesktopPointerButtonState::Released => DesktopAction::None,
    }
}

pub(super) fn handle_widget_picker_key(state: &mut DesktopState, evdev_code: u32) -> DesktopAction {
    match evdev_code {
        ESCAPE_EVDEV_CODE => finish_widget_picker(state, false),
        UP_EVDEV_CODE => {
            step_widget_picker(state, true);
            DesktopAction::None
        }
        DOWN_EVDEV_CODE => {
            step_widget_picker(state, false);
            DesktopAction::None
        }
        RETURN_EVDEV_CODE | SPACE_EVDEV_CODE => finish_widget_picker(state, true),
        _ => DesktopAction::None,
    }
}

fn shutdown_in_front_of_lock_at(state: &DesktopState, output: Rect, pointer: Point) -> bool {
    match generation_state(state).shutdown.as_ref() {
        Some(ShutdownState::Confirmation(_)) => true,
        Some(ShutdownState::Running(transaction)) => {
            state
                .outputs
                .get(shutdown_output_index(state, transaction.output))
                == Some(&output)
                && shutdown_progress_layout(output, transaction.stage)
                    .is_some_and(|layout| layout.panel.contains(pointer))
        }
        None => false,
    }
}

pub(super) fn note_shutdown_pointer(state: &mut DesktopState) -> bool {
    let Some(ShutdownState::Confirmation(confirmation)) = generation_state(state).shutdown.clone()
    else {
        return false;
    };
    let output = state
        .outputs
        .get(shutdown_output_index(state, confirmation.output))
        .copied();
    let Some(layout) = output.and_then(shutdown_confirmation_layout) else {
        return true;
    };
    let choice = if layout.cancel.contains(state.pointer) {
        Some(ShutdownConfirmationChoice::Cancel)
    } else if layout.shutdown.contains(state.pointer) {
        Some(ShutdownConfirmationChoice::ShutDown)
    } else {
        None
    };
    if let Some(choice) = choice.filter(|choice| *choice != confirmation.choice) {
        update_generation_state(state, |generation| {
            if let Some(ShutdownState::Confirmation(confirmation)) = generation.shutdown.as_mut() {
                confirmation.choice = choice;
            }
        });
    }
    true
}

/// Shutdown confirmation curtains the whole desktop and owns every press, whereas the running
/// progress plate owns only its rectangle so presses elsewhere reach app dialogs.
pub(super) fn handle_shutdown_pointer_press(
    state: &mut DesktopState,
    button: u32,
) -> Option<DesktopAction> {
    match generation_state(state).shutdown.clone() {
        Some(ShutdownState::Confirmation(confirmation)) => {
            if button != PRIMARY_POINTER_BUTTON {
                return Some(DesktopAction::None);
            }
            let layout = state
                .outputs
                .get(shutdown_output_index(state, confirmation.output))
                .copied()
                .and_then(shutdown_confirmation_layout);
            if layout
                .as_ref()
                .is_some_and(|layout| layout.cancel.contains(state.pointer))
            {
                cancel_shutdown_confirmation(state);
            } else if layout
                .as_ref()
                .is_some_and(|layout| layout.shutdown.contains(state.pointer))
            {
                confirm_shutdown(state);
            }
            Some(DesktopAction::None)
        }
        Some(ShutdownState::Running(transaction)) => {
            let output = state
                .outputs
                .get(shutdown_output_index(state, transaction.output))
                .copied()?;
            let layout = shutdown_progress_layout(output, transaction.stage)?;
            if !layout.panel.contains(state.pointer) {
                return None;
            }
            if button != PRIMARY_POINTER_BUTTON {
                return Some(DesktopAction::None);
            }
            let action = match transaction.stage {
                ShutdownProgressStage::Grace if layout.cancel.contains(state.pointer) => {
                    cancel_running_shutdown(state)
                }
                ShutdownProgressStage::NeedsAttention
                    if layout
                        .wait
                        .is_some_and(|button| button.contains(state.pointer)) =>
                {
                    wait_for_shutdown_blockers(state);
                    DesktopAction::None
                }
                ShutdownProgressStage::NeedsAttention if layout.cancel.contains(state.pointer) => {
                    cancel_running_shutdown(state)
                }
                ShutdownProgressStage::NeedsAttention
                    if layout
                        .anyway
                        .is_some_and(|button| button.contains(state.pointer)) =>
                {
                    force_running_shutdown(state)
                }
                _ => DesktopAction::None,
            };
            Some(action)
        }
        None => None,
    }
}

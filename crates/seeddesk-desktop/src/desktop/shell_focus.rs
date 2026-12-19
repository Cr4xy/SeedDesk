//! The shell's keyboard focus ring: every shell control a pointer can press
//! is reachable from the keyboard too.
//!
//! Super+B gives the keyboard to the ring. It walks every pressable control
//! of whatever stands in front: the open panel — a menu, the notification
//! center, the calendar, the display settings — or the lock screen or a
//! confirmation the person is answering, and otherwise the bars, the
//! notification popups and the desktop's icons. Tab, the arrows, Home and End
//! move it in reading order; Enter or Space presses the control it stands on,
//! exactly as a click would; the Menu key or Shift+F10 opens its context menu
//! where one is available, exactly as the secondary button would; Escape, or any
//! shortcut, gives the keyboard back to whatever had it. A press that opens a
//! panel with keys of its own hands the keyboard to that panel; one that opens
//! a panel without any keeps the ring, which walks that panel next. The
//! controls come from the same forest the screen reader reads, so the ring
//! stands on exactly what a reader names.
//!
//! The ring is the person's own keys, so it reaches the lock screen, the
//! shell's confirmations and the prompts in which a program asks for a
//! permission — screen sharing, a screenshot, a global shortcut — too. On
//! those, choosing a source or an action is an ordinary press, but the button
//! that grants the permission is pressed only by Enter held down for a whole
//! second after the ring reached it, as its filling bar shows: a key typed by
//! reflex, or one already held when the prompt came, never grants anything.
//! Letting go early, or any other key, presses nothing.
//!
//! The ring stands on a control, not on a place in the walk. Shares end,
//! notifications arrive and cards come and go while it stands, so a key that
//! presses finds that control again by what it is; when it has gone, the key
//! presses nothing and the ring lets go, rather than pressing whatever has
//! taken its place. The same holds for a held grant, which answers only the
//! very request it began on.

use super::*;
use seeddesk_ui::appearance::skin;

/// The B of Super+B.
pub(super) const FOCUS_BAR_EVDEV_CODE: u32 = 48;
const OUTLINE_PIXELS: i32 = 2;
pub(super) const GRANT_HOLD_MICROS: u64 = 1_000_000;
const GRANT_HOLD_STEP_MICROS: u64 = 50_000;
const GRANT_BAR_PIXELS: i32 = 3;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShellFocus {
    pub(super) index: usize,
    pub(super) outline: Option<SceneRect>,
    /// The panel the ring walks, by the place that draws it, or nothing for
    /// the bars, popups and icons.
    #[serde(default)]
    pub(super) panel: Option<(String, u32)>,
    /// The control the ring stands on, by what it is. The walk's place only
    /// moves the ring; a press finds this control again, or presses nothing.
    #[serde(default)]
    pub(super) target: Option<RingTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RingTarget {
    control_id: Option<String>,
    /// The one thing the control belongs to where several alike stand side
    /// by side: the notification a popup's buttons act on, or the episode of
    /// the window a recovery card answers for.
    owner: Option<String>,
    role: String,
    sources: Vec<WidgetSource>,
    label: String,
}

impl RingTarget {
    /// Whether `other` is the same kind of control of the same thing; its
    /// words may have changed since, as a clock's do.
    fn alike(&self, other: &RingTarget) -> bool {
        self.control_id == other.control_id
            && self.owner == other.owner
            && self.role == other.role
            && self.sources == other.sources
    }
}

/// The panels whose controls belong to one thing of several alike, each with
/// the place that draws it and that thing's name.
fn ring_owners(state: &DesktopState) -> Vec<(WidgetSite, Rect, String)> {
    let mut owners = Vec::new();
    {
        let generation = generation_state(state);
        for popup in notification_popup_layouts(state) {
            if let Some(record) = generation.notifications.items.get(popup.record) {
                let key = &record.notification.key;
                owners.push((
                    NOTIFICATION_POPUP_DRAW,
                    popup.card.panel,
                    format!("notification:{}:{}", key.instance, key.id),
                ));
            }
        }
    }
    for card in window_recovery_cards(state) {
        owners.push((
            WINDOW_RECOVERY_DRAW,
            card.panel,
            format!(
                "window-recovery:{}:{}:{}",
                card.window, card.connection, card.token
            ),
        ));
    }
    owners
}

fn ring_target(owners: &[(WidgetSite, Rect, String)], node: &WidgetInventoryNode) -> RingTarget {
    let owner = node.region.spans.first().and_then(|span| {
        owners
            .iter()
            .find(|(site, panel, _)| {
                node.sources.contains(&site.source()) && span.rectangle.fits(*panel)
            })
            .map(|(_, _, owner)| owner.clone())
    });
    RingTarget {
        control_id: node.control_id.clone(),
        owner,
        role: node.role.clone(),
        sources: node.sources.clone(),
        label: node.label.clone(),
    }
}

fn ring_targets(state: &DesktopState) -> Vec<(RingTarget, WidgetInventoryNode)> {
    let owners = ring_owners(state);
    ring_stops(state)
        .into_iter()
        .map(|node| (ring_target(&owners, &node), node))
        .collect()
}

/// The control the ring stands on, found again by what it is, with its
/// place in the walk now: `None` once it has gone, or when it cannot be told
/// from another like it.
fn ring_selection(state: &DesktopState) -> Option<(usize, RingTarget, WidgetInventoryNode)> {
    let focus = generation_state(state).shell_focus.clone()?;
    let stops = ring_targets(state);
    let Some(target) = focus.target else {
        // A ring placed without its target is trusted only on the control
        // still standing exactly where it was found.
        return stops
            .into_iter()
            .enumerate()
            .nth(focus.index)
            .filter(|(_, (_, node))| outline_of(node) == focus.outline)
            .map(|(index, (target, node))| (index, target, node));
    };
    let alike = stops
        .into_iter()
        .enumerate()
        .filter(|(_, (other, _))| target.alike(other))
        .collect::<Vec<_>>();
    let named = alike
        .iter()
        .filter(|(_, (other, _))| target.control_id.is_some() || other.label == target.label)
        .collect::<Vec<_>>();
    let found = match named.as_slice() {
        [one] => Some(*one),
        [] => match alike.as_slice() {
            // A control whose words changed where it stands.
            [one] if outline_of(&one.1 .1) == focus.outline => Some(one),
            _ => None,
        },
        several => {
            let mut there = several
                .iter()
                .filter(|(_, (_, node))| outline_of(node) == focus.outline);
            match (there.next(), there.next()) {
                (Some(one), None) => Some(*one),
                _ => None,
            }
        }
    };
    found.map(|(index, (target, node))| (*index, target.clone(), node.clone()))
}

thread_local! {
    /// A press the ring asked for, carried out once the key's own answer is
    /// made: a press is a request of its own, and requests are answered one
    /// at a time.
    static PENDING_PRESS: RefCell<Option<(RingTarget, WidgetInventoryNode)>> = const { RefCell::new(None) };
    /// Kept outside GenerationState so generation replacement never inherits an in-progress
    /// permission hold.
    static GRANT_HOLD: RefCell<Option<GrantHold>> = const { RefCell::new(None) };
    // A retired approval still owns the release of its physical Enter.
    static RETIRED_SHORTCUT_KEYS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Debug)]
struct GrantHold {
    evdev_code: u32,
    index: usize,
    target: RingTarget,
    since: Instant,
    shortcut: Option<ShortcutGrantIdentity>,
    wallpaper: Option<portal_wallpaper::PortalWallpaper>,
    /// The camera question the hold began on; another question, even one
    /// laid out alike, ends the hold.
    camera: Option<ConsentView>,
    background: Option<BackgroundConsentHold>,
    launcher: Option<LauncherConsentHold>,
    capture: Option<CaptureGrantIdentity>,
    /// The sharing or screenshot request the hold began on, whole: another
    /// request promoted in its place, laid out alike, ends the hold.
    portal_picker: Option<PortalPicker>,
}

pub(super) fn grant_hold_active() -> bool {
    GRANT_HOLD.with(|held| held.borrow().is_some())
}

fn grant_hold() -> Option<GrantHold> {
    GRANT_HOLD.with(|held| held.borrow().clone())
}

fn set_grant_hold(hold: Option<GrantHold>) {
    GRANT_HOLD.with(|held| *held.borrow_mut() = hold);
}

/// Whether a key press on `node`, an answer of a consent question, is
/// swallowed because the question is settling or the broker received the
/// press before its answers were shown enabled.
fn consent_key_swallowed(state: &DesktopState, node: &WidgetInventoryNode) -> bool {
    let route = [
        CAMERA_CONSENT_DRAW,
        BACKGROUND_CONSENT_DRAW,
        LAUNCHER_CONSENT_DRAW,
    ]
    .iter()
    .any(|draw| node.sources.contains(&draw.source()));
    (route && consent_press_swallowed(state))
        || (portal_wallpaper::grants_background(node)
            && portal_wallpaper::card_press_swallowed(state))
}

pub(super) fn grants_permission(node: &WidgetInventoryNode) -> bool {
    let drawn_by = |site: WidgetSite| node.sources.first() == Some(&site.source());
    if node.role != "button" {
        return false;
    }
    (drawn_by(PORTAL_PICKER_DRAW) && node.label != "Cancel")
        || portal_wallpaper::grants_background(node)
        || (drawn_by(CAMERA_CONSENT_DRAW) && camera_consent_node_grants(node))
        || (drawn_by(BACKGROUND_CONSENT_DRAW) && background_consent_node_grants(node))
        || (drawn_by(LAUNCHER_CONSENT_DRAW) && launcher_consent_node_grants(node))
        || (drawn_by(KEYBOARD_CAPTURE_DRAW) && node.label == ui_static("Enable"))
        || (node.sources.contains(&SHORTCUT_PROMPT_DRAW.source())
            && [PROMPT_BUTTONS[2], PROMPT_BUTTONS[5], PROMPT_BUTTONS[6]]
                .contains(&node.label.as_str()))
}

fn hold_filled(hold: &GrantHold) -> f64 {
    let held = keyboard_now()
        .saturating_duration_since(hold.since)
        .as_micros();
    (held as f64 / GRANT_HOLD_MICROS as f64).min(1.0)
}

fn standing_hold(state: &DesktopState) -> Option<GrantHold> {
    let hold = grant_hold()?;
    let focus = generation_state(state).shell_focus.clone()?;
    (focus.index == hold.index
        && focus.target.as_ref() == Some(&hold.target)
        && hold
            .portal_picker
            .as_ref()
            .is_none_or(|picker| generation_state(state).portal_picker.as_ref() == Some(picker))
        && hold.wallpaper.as_ref().is_none_or(|identity| {
            portal_wallpaper::grant_identity(state).as_ref() == Some(identity)
        })
        && hold
            .shortcut
            .as_ref()
            .is_none_or(|identity| shortcut_grant_still_current(state, identity))
        && hold.camera.as_ref().is_none_or(|view| {
            camera_consent_layout(state).is_some_and(|layout| layout.view == *view)
        })
        && hold
            .background
            .as_ref()
            .is_none_or(|hold| background_consent_hold_current(state, hold))
        && hold
            .launcher
            .as_ref()
            .is_none_or(|hold| launcher_consent_hold_current(state, hold))
        && hold
            .capture
            .as_ref()
            .is_none_or(|identity| capture_grant_identity(state).as_ref() == Some(identity)))
    .then_some(hold)
}

pub(super) fn settle_grant_hold(state: &mut DesktopState) {
    match standing_hold(state) {
        Some(hold) => {
            let held = keyboard_now()
                .saturating_duration_since(hold.since)
                .as_micros();
            let remaining =
                GRANT_HOLD_MICROS.saturating_sub(u64::try_from(held).unwrap_or(u64::MAX));
            request_wake(
                state,
                remaining.clamp(MIN_DESKTOP_WAKE_MICROS, GRANT_HOLD_STEP_MICROS),
            );
        }
        None if grant_hold().is_some() => end_shell_focus(state),
        None => {}
    }
}

fn filled_grant(state: &DesktopState) -> Option<WidgetInventoryNode> {
    let hold = standing_hold(state)?;
    if hold_filled(&hold) < 1.0 {
        return None;
    }
    set_grant_hold(None);
    // Refresh a cloned state because wake-up handling has not drawn the scene yet.
    let mut drawn = state.clone();
    let drawn = &mut drawn;
    {
        refresh_scene(drawn);
        let (index, target, node) = ring_selection(drawn)?;
        if index != hold.index || target != hold.target {
            return None;
        }
        let same_request = hold.portal_picker.as_ref().is_none_or(|picker| {
            generation_state(drawn).portal_picker.as_ref() == Some(picker)
                && node.sources.first() == Some(&PORTAL_PICKER_DRAW.source())
        }) && (hold.portal_picker.is_some()
            || node.sources.first() != Some(&PORTAL_PICKER_DRAW.source()));
        let same_operation = hold.shortcut.as_ref().is_none_or(|identity| {
            PROMPT_BUTTONS
                .iter()
                .position(|label| *label == node.label)
                .and_then(|operation| shortcut_grant_identity(drawn, operation))
                .as_ref()
                == Some(identity)
        });
        let same_capture = hold.capture.as_ref().is_none_or(|identity| {
            capture_grant_identity(drawn).as_ref() == Some(identity)
                && node.sources.contains(&KEYBOARD_CAPTURE_DRAW.source())
                && node.label == ui_static("Enable")
        });
        let same_background = hold.background.as_ref().is_none_or(|identity| {
            background_consent_hold_identity(drawn, &node).as_ref() == Some(identity)
        });
        (same_operation
            && same_request
            && same_capture
            && same_background
            && hold.launcher.as_ref().is_none_or(|identity| {
                launcher_consent_hold_identity(drawn, &node).as_ref() == Some(identity)
            })
            && grants_permission(&node)
            && ring_stands_on(drawn, &node))
        .then_some(node)
    }
}

pub(super) fn is_focus_bar_key(key: &KeyPress) -> bool {
    fixed_shortcut(key.modifiers, key.evdev_code) == Some(FixedShortcut::FocusBar)
}

/// Whether the ring may have the keyboard: never while a tool has claimed
/// the screen, and never while the shortcut prompt is waiting for the
/// shortcut itself to be typed.
fn ring_allowed(state: &DesktopState) -> bool {
    let capturing = generation_state(state)
        .application_shortcuts
        .prompt
        .as_ref()
        .is_some_and(|prompt| prompt.capture);
    !capturing
        && !matches!(
            InteractionRoute::of(state).keyboard(),
            InteractionOwner::Print | InteractionOwner::WidgetPicker | InteractionOwner::Snip
        )
}

/// What stands in front, by the place that draws it: the curtain or panel
/// the ring walks, and whether it has keys of its own.
pub(super) fn front(state: &DesktopState) -> Option<(WidgetSite, bool)> {
    let generation = generation_state(state);
    let curtain = match InteractionRoute::of(state).keyboard() {
        InteractionOwner::Lock => Some(LOCK_DRAW),
        InteractionOwner::Authentication => Some(POLKIT_PROMPT_DRAW),
        InteractionOwner::ShutdownConfirmation => Some(SHUTDOWN_CONFIRMATION_DRAW),
        InteractionOwner::DisplayConfirmation => Some(DISPLAY_CONFIRMATION_DRAW),
        InteractionOwner::PortalConsent if generation.portal_wallpaper.is_some() => {
            Some(portal_wallpaper::PORTAL_WALLPAPER_DRAW)
        }
        InteractionOwner::PortalConsent if camera_consent_shown(state) => Some(CAMERA_CONSENT_DRAW),
        InteractionOwner::PortalConsent if background_consent_shown(state) => {
            Some(BACKGROUND_CONSENT_DRAW)
        }
        InteractionOwner::PortalConsent if launcher_consent_shown(state) => {
            Some(LAUNCHER_CONSENT_DRAW)
        }
        InteractionOwner::PortalConsent => Some(PORTAL_PICKER_DRAW),
        InteractionOwner::ShortcutPrompt => Some(SHORTCUT_PROMPT_DRAW),
        _ => None,
    };
    if let Some(site) = curtain {
        return Some((site, true));
    }
    if current_dwell_controller(state).is_some() {
        return Some((DWELL_CONTROLLER_DRAW, false));
    }
    if InteractionRoute::of(state).keyboard() == InteractionOwner::Shell
        && camera_awareness_layout(state).panel.is_some()
    {
        return Some((CAMERA_AWARENESS_DRAW, false));
    }
    let keyed = [
        (open_tray_overflow(state).is_some(), TRAY_OVERFLOW_DRAW),
        (
            open_notification_detail(state).is_some(),
            NOTIFICATION_DETAIL_DRAW,
        ),
        (generation.menu_output.is_some(), START_MENU_DRAW),
        (
            generation.notification_center.is_some(),
            NOTIFICATION_CENTER_DRAW,
        ),
        (generation.calendar.is_some(), CALENDAR_DRAW),
        (generation.time_settings.is_some(), TIME_SETTINGS_DRAW),
        (
            generation.bar_menu.is_some()
                || generation.desktop_menu.is_some()
                || generation.status_menu.is_some(),
            MENU_PANEL_DRAW,
        ),
        (desktop_rename_has_keys(state), RENAME_DRAW),
    ];
    if let Some((_, site)) = keyed.into_iter().find(|(open, _)| *open) {
        return Some((site, true));
    }
    let keyless = [
        (
            matches!(generation.shutdown, Some(ShutdownState::Running(_))),
            SHUTDOWN_PROGRESS_DRAW,
        ),
        (open_window_list(state).is_some(), WINDOW_LIST_DRAW),
        (generation.window_menu.is_some(), MENU_PANEL_DRAW),
        (tray_menu_state().is_some(), TRAY_MENU_DRAW),
        (generation.settings.is_some(), SETTINGS_DRAW),
        (generation.warning_window.is_some(), WARNINGS_DRAW),
    ];
    keyless
        .into_iter()
        .find(|(open, _)| *open)
        .map(|(_, site)| (site, false))
}

fn site_key(site: WidgetSite) -> (String, u32) {
    let source = site.source();
    (source.file, source.line)
}

pub(super) fn ring_stops(state: &DesktopState) -> Vec<WidgetInventoryNode> {
    if front(state).is_some_and(|(site, _)| site == WINDOW_LIST_DRAW) {
        return window_list_keyboard_entries(state).unwrap_or_default();
    }
    if front(state).is_some_and(|(site, _)| site == MENU_PANEL_DRAW || site == TRAY_MENU_DRAW) {
        if let Some(entries) = panel_ring_entries(state) {
            return entries
                .into_iter()
                .map(|(_, _, node)| WidgetInventoryNode {
                    control_id: None,
                    value: None,
                    parent: None,
                    label: node.label,
                    role: node.role,
                    interaction: WidgetInteractionState {
                        interactive: true,
                        enabled: true,
                        supports_press: true,
                        focused: None,
                        checked: None,
                        selected: None,
                        expanded: None,
                    },
                    sources: node.sources,
                    region: node.region,
                })
                .collect();
        }
    }
    let inventory = shell_ui_inventory_within(state, READER_NODES, false);
    let nodes = inventory.nodes;
    // The surface each node belongs to: the child of its display's root.
    let mut surface = vec![None; nodes.len()];
    for index in 0..nodes.len() {
        surface[index] = match nodes[index].parent {
            None => None,
            Some(parent) if parent < index && nodes[parent].parent.is_none() => Some(index),
            Some(parent) if parent < index => surface[parent],
            Some(_) => None,
        };
    }
    let panel = front(state).map(|(site, _)| site);
    let rank = |top: &WidgetInventoryNode| -> Option<u8> {
        let draws = |site: WidgetSite| top.sources.first() == Some(&site.source());
        match panel {
            Some(site) => draws(site).then_some(0),
            None if draws(BAR_DRAW) => Some(0),
            None if draws(NOTIFICATION_POPUP_DRAW) => Some(1),
            None if draws(BACKGROUND_DRAW) => Some(2),
            None if draws(SHUTDOWN_PROGRESS_DRAW) => Some(0),
            None if draws(CAMERA_AWARENESS_DRAW) => Some(1),
            None if draws(KEYBOARD_CAPTURE_DRAW) => Some(1),
            None if draws(WINDOW_RECOVERY_DRAW) => Some(1),
            None => None,
        }
    };
    let mut stops = nodes
        .iter()
        .enumerate()
        .filter_map(|(index, node)| {
            let top = surface[index]?;
            if top == index || !node.interaction.supports_press || !node.interaction.enabled {
                return None;
            }
            let rank = rank(&nodes[top])?;
            let first = node.region.spans.first()?.rectangle;
            Some(((rank, top, first.y, first.x, 0), node.clone()))
        })
        .collect::<Vec<_>>();
    if panel.is_none() {
        stops.retain(|(_, node)| !node.sources.contains(&BAR_CHIP_DRAW.source()));
        for (output, target, node) in bar_keyboard_entries(state) {
            let Some(shown) = shell_outputs(state).get(output).copied() else {
                continue;
            };
            let bounds = WidgetRegion::logical(bar_rect(shown));
            if let Some((top, _)) = nodes.iter().enumerate().find(|(_, top)| {
                top.sources.first() == Some(&BAR_DRAW.source())
                    && widget_region_bounds(&top.region) == widget_region_bounds(&bounds)
            }) {
                if let Some(view) = displayed_bar_projection(state, output) {
                    if let Some(slot) = view.entries.iter().position(|entry| entry.slot == target) {
                        stops.push(((0, top, view.strip.y, view.strip.x, slot), node));
                    }
                }
            }
        }
    }
    stops.sort_by_key(|(order, _)| *order);
    let mut stops = stops.into_iter().map(|(_, node)| node).collect::<Vec<_>>();
    if panel.is_none() {
        stops.extend(portal_share_semantics::ring_stops(state));
    }
    stops
}

fn outline_of(node: &WidgetInventoryNode) -> Option<SceneRect> {
    widget_region_bounds(&node.region)
}

fn stand_at(state: &mut DesktopState, index: usize) -> bool {
    set_grant_hold(None);
    let stops = ring_stops(state);
    if stops.is_empty() {
        update_generation_state(state, |generation| generation.shell_focus = None);
        return false;
    }
    let mut index = index % stops.len();
    let selected = stops[index].clone();
    reveal_panel_ring_entry(state, index);
    reveal_bar_ring_node(state, &selected);
    reveal_window_list_ring_node(state, &selected);
    let stops = ring_stops(state);
    if selected.control_id.is_some() {
        if let Some(at) = stops
            .iter()
            .position(|node| node.control_id == selected.control_id)
        {
            index = at;
        }
    }
    index = index.min(stops.len().saturating_sub(1));
    let outline = stops.get(index).and_then(outline_of);
    let target = stops
        .get(index)
        .map(|node| ring_target(&ring_owners(state), node));
    let panel = front(state).map(|(site, _)| site_key(site));
    update_generation_state(state, |generation| {
        generation.shell_focus = Some(ShellFocus {
            index,
            outline,
            panel,
            target,
        });
    });
    true
}

pub(super) fn begin_shell_focus(state: &mut DesktopState) {
    if ring_allowed(state) && generation_state(state).switcher.is_none() {
        stand_at(state, 0);
    }
}

pub(super) fn end_shell_focus(state: &mut DesktopState) {
    if let Some(hold) =
        grant_hold().filter(|hold| hold.shortcut.is_some() || hold.wallpaper.is_some())
    {
        RETIRED_SHORTCUT_KEYS.with(|keys| {
            let mut keys = keys.borrow_mut();
            if !keys.contains(&hold.evdev_code) {
                keys.push(hold.evdev_code);
            }
        });
    }
    set_grant_hold(None);
    if generation_state(state).shell_focus.is_some() {
        update_generation_state(state, |generation| generation.shell_focus = None);
    }
}

/// Answer one key while the ring has the keyboard: `None` when the ring is
/// not standing, or the key gives the keyboard back to whatever comes next.
pub(super) fn handle_shell_focus_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    let retired = RETIRED_SHORTCUT_KEYS.with(|keys| {
        let mut keys = keys.borrow_mut();
        let Some(index) = keys.iter().position(|code| *code == key.evdev_code) else {
            return false;
        };
        if key.state == ShortcutKeyState::Released {
            keys.remove(index);
        }
        true
    });
    if retired {
        if key.state == ShortcutKeyState::Released
            && generation_state(state)
                .shell_focus
                .as_ref()
                .is_some_and(|focus| focus.panel == Some(site_key(SHORTCUT_PROMPT_DRAW)))
        {
            end_shell_focus(state);
        }
        return Some((DesktopAction::None, true));
    }
    let focus = generation_state(state).shell_focus.clone()?;
    if grant_hold().is_some() && standing_hold(state).is_none() {
        end_shell_focus(state);
        if key.state == ShortcutKeyState::Released {
            RETIRED_SHORTCUT_KEYS
                .with(|keys| keys.borrow_mut().retain(|code| *code != key.evdev_code));
        }
        return Some((DesktopAction::None, true));
    }
    if !ring_allowed(state) || focus.panel != front(state).map(|(site, _)| site_key(site)) {
        end_shell_focus(state);
        return None;
    }
    if key.state != ShortcutKeyState::Pressed {
        // Letting Enter go before its hold filled presses nothing. The
        // release of a key the ring answered was kept with its press.
        if grant_hold().is_some_and(|hold| hold.evdev_code == key.evdev_code) {
            set_grant_hold(None);
        }
        return Some((DesktopAction::None, true));
    }
    if grant_hold().is_some_and(|hold| hold.evdev_code == key.evdev_code) {
        // The keyboard saying again that the held key is down starts no
        // new hold.
        return Some((DesktopAction::None, true));
    }
    set_grant_hold(None);
    let modifiers = key.modifiers;
    if modifiers.logo || modifiers.ctrl || modifiers.alt {
        // A shortcut is the desktop's or the program's, never the ring's.
        end_shell_focus(state);
        return None;
    }
    let count = ring_stops(state).len().max(1);
    let selection = ring_selection(state);
    // The walk moves on from where the control the ring stands on is now.
    let index = selection
        .as_ref()
        .map_or(focus.index, |(index, _, _)| *index)
        .min(count - 1);
    let pressing = matches!(
        key.evdev_code,
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE | SPACE_EVDEV_CODE | 127 | 139
    ) || (key.evdev_code == 68 && modifiers.shift);
    if let Some((at, target, node)) = selection.as_ref().filter(|_| pressing) {
        // The ring is drawn, and a hold measured, where the control stands
        // now.
        let outline = outline_of(node);
        if focus.index != *at || focus.outline != outline || focus.target.as_ref() != Some(target) {
            let (at, target) = (*at, target.clone());
            update_generation_state(state, |generation| {
                if let Some(focus) = generation.shell_focus.as_mut() {
                    focus.index = at;
                    focus.outline = outline;
                    focus.target = Some(target);
                }
            });
        }
    }
    let Some((_, target, node)) = selection.filter(|_| pressing) else {
        if pressing {
            // The control the ring stood on has gone, or cannot be told from
            // another like it now: the key presses nothing, and the ring lets
            // go rather than stand on something the person did not choose.
            end_shell_focus(state);
            return Some((DesktopAction::None, true));
        }
        return walk_shell_focus(state, key.evdev_code, modifiers, index, count);
    };
    match key.evdev_code {
        // Context-menu keys (127, 139, Shift+F10) target the ring selection, never the pointer
        // position.
        127 | 139 | 68 => request_shell_context_menu(state, node),
        _ => match node {
            node if node.interaction.enabled && grants_permission(&node) => {
                // A press the broker received before a consent question's
                // answers were shown enabled starts nothing (`consent_settle`).
                if consent_key_swallowed(state, &node) {
                    return Some((DesktopAction::None, true));
                }
                if (node.sources.contains(&KEYBOARD_CAPTURE_DRAW.source())
                    || node.sources.contains(&BACKGROUND_CONSENT_DRAW.source())
                    || node.sources.contains(&LAUNCHER_CONSENT_DRAW.source()))
                    && key.physical_modifiers.is_none()
                {
                    return Some((DesktopAction::None, true));
                }
                // Only Enter, held for a whole second, grants.
                if key.evdev_code != SPACE_EVDEV_CODE {
                    let shortcut = if node.sources.contains(&SHORTCUT_PROMPT_DRAW.source()) {
                        let operation = PROMPT_BUTTONS
                            .iter()
                            .position(|label| *label == node.label)?;
                        Some(shortcut_grant_identity(state, operation)?)
                    } else {
                        None
                    };
                    let camera = if node.sources.contains(&CAMERA_CONSENT_DRAW.source()) {
                        Some(camera_consent_layout(state)?.view)
                    } else {
                        None
                    };
                    let background = if node.sources.contains(&BACKGROUND_CONSENT_DRAW.source()) {
                        Some(background_consent_hold_identity(state, &node)?)
                    } else {
                        None
                    };
                    let portal_picker =
                        if node.sources.first() == Some(&PORTAL_PICKER_DRAW.source()) {
                            let Some(picker) = generation_state(state).portal_picker.clone() else {
                                return Some((DesktopAction::None, true));
                            };
                            Some(picker)
                        } else {
                            None
                        };
                    set_grant_hold(Some(GrantHold {
                        evdev_code: key.evdev_code,
                        index,
                        target,
                        since: keyboard_now(),
                        shortcut,
                        wallpaper: if portal_wallpaper::grants_background(&node) {
                            portal_wallpaper::grant_identity(state)
                        } else {
                            None
                        },
                        camera,
                        background,
                        launcher: if node.sources.contains(&LAUNCHER_CONSENT_DRAW.source()) {
                            Some(launcher_consent_hold_identity(state, &node)?)
                        } else {
                            None
                        },
                        capture: node
                            .sources
                            .contains(&KEYBOARD_CAPTURE_DRAW.source())
                            .then(|| capture_grant_identity(state))
                            .flatten(),
                        portal_picker,
                    }));
                }
            }
            // An unavailable launch target still has its context menu,
            // but an ordinary press never starts it.
            node if !node.interaction.enabled => {}
            node => {
                PENDING_PRESS.with(|pending| *pending.borrow_mut() = Some((target, node)));
            }
        },
    }
    Some((DesktopAction::None, true))
}

fn walk_shell_focus(
    state: &mut DesktopState,
    evdev_code: u32,
    modifiers: ShortcutModifiers,
    index: usize,
    count: usize,
) -> Option<(DesktopAction, bool)> {
    match evdev_code {
        ESCAPE_EVDEV_CODE => end_shell_focus(state),
        TAB_EVDEV_CODE if modifiers.shift => {
            stand_at(state, index + count - 1);
        }
        TAB_EVDEV_CODE | RIGHT_EVDEV_CODE | DOWN_EVDEV_CODE => {
            stand_at(state, index + 1);
        }
        LEFT_EVDEV_CODE | UP_EVDEV_CODE => {
            stand_at(state, index + count - 1);
        }
        HOME_EVDEV_CODE => {
            stand_at(state, 0);
        }
        END_EVDEV_CODE => {
            stand_at(state, count - 1);
        }
        _ => {
            // Typing goes to whatever has the keyboard behind the ring.
            end_shell_focus(state);
            return None;
        }
    }
    Some((DesktopAction::None, true))
}

/// The press a key asked for, while the control it names still stands
/// where the key found it in what is drawn.
fn asked_press(state: &DesktopState) -> Option<Option<WidgetInventoryNode>> {
    let (target, node) = PENDING_PRESS.with(|pending| pending.borrow_mut().take())?;
    let mut drawn = state.clone();
    refresh_scene(&mut drawn);
    Some(ring_selection(&drawn).and_then(|(_, now, current)| {
        (now == target && current.region == node.region).then_some(current)
    }))
}

pub(super) fn finish_ring_press(
    response: DesktopResponse,
    policy: &DesktopPolicy,
) -> DesktopResponse {
    match response {
        DesktopResponse::Key {
            mut state,
            action,
            consumed,
            samples,
        } => {
            let asked = asked_press(&state);
            if matches!(asked, Some(None)) {
                // What the key named has gone: it presses nothing.
                end_shell_focus(&mut state);
                refresh_scene(&mut state);
            }
            let Some(node) = asked.flatten().or_else(|| filled_grant(&state)) else {
                return DesktopResponse::Key {
                    state,
                    action,
                    consumed,
                    samples,
                };
            };
            let (state, action) = ring_press(state, action, &node, policy);
            DesktopResponse::Key {
                state,
                action,
                consumed,
                samples,
            }
        }
        DesktopResponse::Updated {
            mut state,
            action,
            samples,
        } => {
            let asked = asked_press(&state);
            if matches!(asked, Some(None)) {
                end_shell_focus(&mut state);
                refresh_scene(&mut state);
            }
            let Some(node) = asked.flatten().or_else(|| filled_grant(&state)) else {
                return DesktopResponse::Updated {
                    state,
                    action,
                    samples,
                };
            };
            let (state, action) = ring_press(state, action, &node, policy);
            DesktopResponse::Updated {
                state,
                action,
                samples,
            }
        }
        other => {
            PENDING_PRESS.with(|pending| pending.borrow_mut().take());
            other
        }
    }
}

fn ring_press(
    mut state: DesktopState,
    action: DesktopAction,
    node: &WidgetInventoryNode,
    policy: &DesktopPolicy,
) -> (DesktopState, DesktopAction) {
    let mut actions = vec![action];
    if portal_share_semantics::is_stop(node.control_id.as_deref()) {
        actions.push(portal_share_semantics::press(
            &mut state,
            node.control_id.as_deref(),
        ));
        end_shell_focus(&mut state);
        refresh_scene(&mut state);
        return (state, desktop_actions(actions));
    }
    let focused_before = state.focused_window;
    let Some(span) = node.region.spans.first() else {
        return (state, desktop_actions(actions));
    };
    let rectangle = span.rectangle;
    let at = Point {
        x: (f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0)
            / f64::from(SCENE_UNITS_PER_PIXEL),
        y: (f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0)
            / f64::from(SCENE_UNITS_PER_PIXEL),
    };
    // A desktop icon opens on its second press, as its double click does.
    let presses = if node.role == "desktop_item" { 2 } else { 1 };
    for _ in 0..presses {
        if !synthesized_click(&mut state, &mut actions, policy, at) {
            break;
        }
    }
    // Where the ring goes next is found among the controls the press left
    // drawn.
    refresh_scene(&mut state);
    // Routes keyboard focus from the post-press front: a newly opened panel with its own keys or a
    // newly raised window takes it; a panel without keys passes it to the ring from stop 0;
    // unchanged front keeps the ring where it stood.
    let walked = generation_state(&state)
        .shell_focus
        .as_ref()
        .and_then(|focus| focus.panel.clone());
    let now = front(&state);
    match now {
        Some((site, keyed)) if Some(site_key(site)) != walked => {
            if keyed {
                end_shell_focus(&mut state);
            } else {
                stand_at(&mut state, 0);
            }
        }
        _ if !ring_allowed(&state) => end_shell_focus(&mut state),
        Some(_) => {
            let index = generation_state(&state)
                .shell_focus
                .as_ref()
                .map_or(0, |focus| focus.index);
            stand_at(&mut state, index);
        }
        None if walked.is_some() || state.focused_window != focused_before => {
            end_shell_focus(&mut state);
        }
        None => {
            let index = generation_state(&state)
                .shell_focus
                .as_ref()
                .map_or(0, |focus| focus.index);
            stand_at(&mut state, index);
        }
    }
    // Where the ring stands now is drawn in this same answer.
    refresh_scene(&mut state);
    (state, desktop_actions(actions))
}

pub(super) fn ring_stands_on(state: &DesktopState, node: &WidgetInventoryNode) -> bool {
    generation_state(state)
        .shell_focus
        .as_ref()
        .and_then(|focus| focus.outline)
        .is_some_and(|outline| outline_of(node) == Some(outline))
}

/// Draw the outline around the control the ring stands on, and under it the
/// bar a held Enter fills. Both stand on the control's outline as it was
/// found, which is measured on the scene grid, so they are drawn there.
pub(super) fn push_shell_focus(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let Some(outline) = generation_state(state)
        .shell_focus
        .as_ref()
        .and_then(|focus| focus.outline)
    else {
        return;
    };
    let edge = OUTLINE_PIXELS * SCENE_UNITS_PER_PIXEL;
    let unit = f64::from(SCENE_UNITS_PER_PIXEL);
    let grid = OutputGrid::under(
        state,
        Point {
            x: (f64::from(outline.x) + f64::from(outline.width) / 2.0) / unit,
            y: (f64::from(outline.y) + f64::from(outline.height) / 2.0) / unit,
        },
    );
    let theme = shell_theme();
    // Clip to outputs because the broker rejects scene elements extending past display edges.
    let mut painter = GridPainter::new(elements, grid).clipped_to(&state.outputs);
    if let Some(hold) = standing_hold(state) {
        let filled = (f64::from(outline.width) * hold_filled(&hold)).round() as i32;
        skin::progress(
            &mut painter,
            &theme,
            grid_area(SceneRect {
                x: outline.x,
                y: outline.y + outline.height + edge,
                width: outline.width,
                height: GRANT_BAR_PIXELS * SCENE_UNITS_PER_PIXEL,
            }),
            filled,
            &hold_bar_look(),
        );
    }
    skin::focus_border(
        &mut painter,
        &theme,
        grid_area(outline),
        edge,
        &keyboard_ring_look(),
    );
}

pub(super) fn keyboard_inventory_node(
    node: WidgetNode,
    control_id: Option<String>,
) -> WidgetInventoryNode {
    WidgetInventoryNode {
        control_id,
        value: None,
        parent: None,
        label: node.label,
        role: node.role,
        interaction: WidgetInteractionState {
            interactive: true,
            enabled: true,
            supports_press: true,
            focused: None,
            checked: None,
            selected: None,
            expanded: None,
        },
        sources: node.sources,
        region: node.region,
    }
}

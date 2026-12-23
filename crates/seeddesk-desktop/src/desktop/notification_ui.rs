use super::*;

#[derive(Default)]
struct NotificationArrivals {
    next: u64,
    live: BTreeMap<notifications::NotificationKey, (notifications::PublishedNotification, u64)>,
}

thread_local! {
    // Presentation facts belong to this generation process. Exporting or
    // reloading history never recreates an arrival nonce.
    static NOTIFICATION_ARRIVALS: RefCell<NotificationArrivals> = RefCell::new(NotificationArrivals::default());
}

pub(super) fn remember_notification_arrival(
    notification: &notifications::PublishedNotification,
    sequence: Option<u64>,
    popups: &[notifications::NotificationKey],
) {
    NOTIFICATION_ARRIVALS.with(|arrivals| {
        let mut arrivals = arrivals.borrow_mut();
        arrivals.live.retain(|key, _| popups.contains(key));
        if let Some(nonce) = sequence {
            arrivals.next = nonce;
            arrivals
                .live
                .insert(notification.key.clone(), (notification.clone(), nonce));
        } else {
            arrivals.live.remove(&notification.key);
        }
    });
}

pub(super) fn notification_arrival_revision() -> u64 {
    NOTIFICATION_ARRIVALS.with(|arrivals| arrivals.borrow().next)
}

pub(super) fn forget_notification_arrivals() {
    NOTIFICATION_ARRIVALS.with(|arrivals| arrivals.borrow_mut().live.clear());
}

pub(super) fn retain_presented_notification_arrivals(state: &DesktopState) {
    let shown = notification_popup_layouts(state)
        .into_iter()
        .map(|popup| popup.key)
        .collect::<BTreeSet<_>>();
    NOTIFICATION_ARRIVALS.with(|arrivals| {
        arrivals
            .borrow_mut()
            .live
            .retain(|key, _| shown.contains(key))
    });
}

pub(super) fn notification_arrival_identity(
    notification: &notifications::PublishedNotification,
) -> Option<u64> {
    NOTIFICATION_ARRIVALS.with(|arrivals| {
        arrivals
            .borrow()
            .live
            .get(&notification.key)
            .filter(|(accepted, _)| accepted == notification)
            .map(|(_, nonce)| *nonce)
    })
}

/// The complete accepted message chosen for reading. A detail view and a held
/// Copy press keep this snapshot, rather than resolving a row number again
/// after another notification arrives or replaces it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NotificationContent {
    pub(super) notification: notifications::PublishedNotification,
    pub(super) origin: NotificationOrigin,
}

impl NotificationContent {
    pub(super) fn requires_full_review(&self) -> bool {
        matches!(self.origin, NotificationOrigin::RemovableRemoval { .. })
    }

    pub(super) fn body_text(&self) -> std::borrow::Cow<'_, str> {
        match &self.origin {
            NotificationOrigin::RemovableRemoval { plan, .. } => {
                std::borrow::Cow::Owned(plan.summary())
            }
            _ => std::borrow::Cow::Borrowed(&self.notification.body),
        }
    }

    /// Preserve every accepted character, including line breaks and spaces.
    /// The three fields are separated for a useful plain-text clipboard value.
    pub(super) fn text(&self) -> String {
        format!(
            "{}\n{}\n{}",
            self.notification.app_name,
            self.notification.summary,
            self.body_text()
        )
    }

    pub(super) fn copy(&self) -> DesktopAction {
        copy_text_action(self.text())
    }

    /// Sender actions keep the same accepted publication and origin as the
    /// open disclosure. A replacement can never inherit its held action.
    pub(super) fn invoke(&self, state: &mut DesktopState, action: &str) -> DesktopAction {
        self.invoke_after_review(state, action, false)
    }

    pub(super) fn invoke_after_review(
        &self,
        state: &mut DesktopState,
        action: &str,
        reviewed: bool,
    ) -> DesktopAction {
        let route = InteractionRoute::of(state);
        if route.pointer() != InteractionOwner::Shell
            || route.keyboard() != InteractionOwner::Shell
            || !generation_state(state)
                .notifications
                .items
                .iter()
                .any(|record| {
                    record.origin == self.origin
                        && record.notification == self.notification
                        && record.active
                })
        {
            return DesktopAction::None;
        }
        invoke_notification_after_review(state, &self.notification.key, action, reviewed)
    }
}

/// Read the presented history record, including an inactive retained message.
/// This deliberately uses the held presentation, so a disclosure never opens
/// the replacement of the card the person chose.
pub(super) fn notification_content(
    state: &DesktopState,
    key: &notifications::NotificationKey,
) -> Option<NotificationContent> {
    let route = InteractionRoute::of(state);
    if route.pointer() != InteractionOwner::Shell || route.keyboard() != InteractionOwner::Shell {
        return None;
    }
    let snapshot = notification_center_snapshot(state);
    let record = snapshot
        .items
        .iter()
        .find(|record| &record.notification.key == key)?;
    Some(NotificationContent {
        notification: record.notification.clone(),
        origin: record.origin.clone(),
    })
}

/// Publish one storage episode supplied by the storage observer. The action
/// retains the actual examined directory; displayed wording is never authority.
#[allow(clippy::too_many_arguments)] // One complete storage observation, without a provider dependency.
pub(super) fn report_low_space(
    state: &mut DesktopState,
    scope: LowSpaceNoticeScope,
    directory: &Path,
    device: u64,
    available: u64,
    total: u64,
    critical: bool,
) -> bool {
    let creation = uuid::Uuid::new_v4().simple().to_string();
    let origin = NotificationOrigin::LowSpace {
        creation: creation.clone(),
        scope,
        directory: directory.as_os_str().as_bytes().to_vec(),
        device,
    };
    let place = match scope {
        LowSpaceNoticeScope::Home => "Home storage",
        LowSpaceNoticeScope::State => "SeedDesk storage",
    };
    let summary = format!(
        "{place} is {}",
        if critical {
            "almost full"
        } else {
            "running low"
        }
    );
    let body = format!(
        "{} is available out of {}. Inspect opens the directory whose storage was checked.",
        notice_storage_size(available),
        notice_storage_size(total)
    );
    report_inspect_notice(state, creation, origin, summary, body)
}

fn notice_storage_size(bytes: u64) -> String {
    let mut size = bytes as f64;
    let mut unit = "bytes";
    for next in ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        if size < 1024.0 {
            break;
        }
        size /= 1024.0;
        unit = next;
    }
    if unit == "bytes" {
        format!("{bytes} bytes")
    } else {
        format!("{size:.1} {unit}")
    }
}

/// The queue and scheduler job ID are retained even when names are identical.
/// Printers currently opens its page, without claiming to preselect the job.
pub(super) fn report_print_job_attention(
    state: &mut DesktopState,
    destination: &str,
    job: u32,
    name: &str,
    status: &str,
) -> bool {
    let creation = uuid::Uuid::new_v4().simple().to_string();
    report_inspect_notice(
        state,
        creation.clone(),
        NotificationOrigin::PrintJob {
            creation,
            destination: destination.into(),
            job,
        },
        "Print job needs attention".into(),
        // The job's and the queue's names were chosen elsewhere.
        format!(
            "{} on {}: {status}. Open Printers to inspect the queue.",
            seeddesk_ui::hidden_characters::on_one_line(name),
            seeddesk_ui::hidden_characters::on_one_line(destination)
        ),
    )
}

/// Offers fingerprint unlocking once, when this computer's reader holds none
/// of the account's fingers. Set up opens Settings' Fingerprints page.
pub(super) fn report_fingerprint_invitation(state: &mut DesktopState) -> bool {
    let creation = uuid::Uuid::new_v4().simple().to_string();
    report_owned_notice(
        state,
        creation.clone(),
        NotificationOrigin::FingerprintInvitation { creation },
        "Unlock with your fingerprint".into(),
        "This computer has a fingerprint reader. Enroll a finger in Settings, and touching the reader unlocks the screen.".into(),
        (FINGERPRINT_SET_UP_ACTION, FINGERPRINT_SET_UP_LABEL),
    )
}

fn report_inspect_notice(
    state: &mut DesktopState,
    creation: String,
    origin: NotificationOrigin,
    summary: String,
    body: String,
) -> bool {
    report_owned_notice(
        state,
        creation,
        origin,
        summary,
        body,
        ("inspect", "Inspect"),
    )
}

fn report_owned_notice(
    state: &mut DesktopState,
    creation: String,
    origin: NotificationOrigin,
    summary: String,
    body: String,
    (action, label): (&str, &str),
) -> bool {
    let notification = notifications::PublishedNotification {
        key: notifications::NotificationKey {
            instance: creation,
            id: 1,
        },
        app_name: "SeedDesk".into(),
        desktop_entry: None,
        summary,
        body,
        urgency: 1,
        icon: None,
        actions: vec![notifications::NotificationAction {
            key: action.into(),
            label: label.into(),
        }],
    };
    publish_owned_notice(state, notification, origin)
}

/// Shows one notice this desktop owns, as an ordinary notification: it obeys
/// Do Not Disturb, and is kept unread rather than shown over the lock curtain
/// or a modal visual tool. Answers whether it was valid enough to show.
pub(super) fn publish_owned_notice(
    state: &mut DesktopState,
    notification: notifications::PublishedNotification,
    origin: NotificationOrigin,
) -> bool {
    if !notification.is_valid() || !origin.valid_for(&notification) {
        return false;
    }
    let generation = generation_state(state);
    let output = notification_output(state);
    let arrived = generation.clock;
    let suppressed = generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some();
    let dnd = persistent_state(state).do_not_disturb;
    let center = generation.notification_center.is_some();
    let mut retired = Vec::new();
    update_generation_state(state, |generation| {
        retired.extend(generation.notifications.accept_owned(
            (notification, origin),
            output,
            arrived,
            suppressed,
            dnd,
            center,
        ))
    });
    for key in retired {
        notifications::retire(&key);
    }
    true
}

pub(super) fn report_operational_notice(
    state: &mut DesktopState,
    summary: String,
    body: String,
    desktop_entry: Option<String>,
) {
    if persistent_state(state).do_not_disturb {
        report_shell_notice(state, summary, body, desktop_entry, true);
    } else {
        report_direct_notice(state, summary, body, desktop_entry);
    }
}

/// A direct answer to the person's action bypasses Do Not Disturb, while
/// preserving the ordinary lock/modal suppression and notification history.
pub(super) fn report_direct_notice(
    state: &mut DesktopState,
    summary: String,
    body: String,
    desktop_entry: Option<String>,
) {
    report_shell_notice(state, summary, body, desktop_entry, false);
}

fn report_shell_notice(
    state: &mut DesktopState,
    summary: String,
    body: String,
    desktop_entry: Option<String>,
    do_not_disturb: bool,
) {
    let generation = generation_state(state);
    let output = notification_output(state);
    let arrived = generation.clock;
    let suppressed = generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some();
    let center_open = generation.notification_center.is_some();
    let notification = notifications::PublishedNotification {
        key: notifications::NotificationKey {
            instance: uuid::Uuid::new_v4().simple().to_string(),
            id: 1,
        },
        app_name: "SeedDesk".into(),
        desktop_entry,
        summary,
        body,
        urgency: 2,
        icon: None,
        actions: Vec::new(),
    };
    let mut retired = Vec::new();
    update_generation_state(state, |generation| {
        let origin = NotificationOrigin::ShellMessage {
            creation: notification.key.instance.clone(),
        };
        retired.extend(generation.notifications.accept_owned(
            (notification, origin),
            output,
            arrived,
            suppressed,
            do_not_disturb,
            center_open,
        ));
    });
    for key in retired {
        notifications::retire(&key);
    }
}

pub(super) const NOTIFICATION_MARGIN: i32 = 12;
pub(super) const NOTIFICATION_GAP: i32 = 10;
pub(super) const NOTIFICATION_CARD_WIDTH: i32 = 370;
pub(super) const NOTIFICATION_CARD_MIN_WIDTH: i32 = 250;
pub(super) const NOTIFICATION_CARD_HEIGHT: i32 = 116;
pub(super) const NOTIFICATION_CARD_ACTION_HEIGHT: i32 = 150;
pub(super) const NOTIFICATION_PADDING: i32 = 12;
pub(super) const NOTIFICATION_CLOSE_SIZE: i32 = 24;
pub(super) const NOTIFICATION_ACTION_HEIGHT: i32 = 28;
pub(super) const NOTIFICATION_ACTION_GAP: i32 = 6;
pub(super) const NOTIFICATION_ICON_SIZE: i32 = 32;
pub(super) const NOTIFICATION_ICON_GAP: i32 = 10;
pub(super) const NOTIFICATION_CENTER_WIDTH: i32 = 420;
pub(super) const NOTIFICATION_CENTER_MIN_WIDTH: i32 = 280;
pub(super) const NOTIFICATION_CENTER_HEIGHT: i32 = 590;
pub(super) const NOTIFICATION_CENTER_MIN_HEIGHT: i32 = 220;
pub(super) const NOTIFICATION_CENTER_HEADER_HEIGHT: i32 = 48;
pub(super) const NOTIFICATION_CENTER_CONTROL_HEIGHT: i32 = 38;
pub(super) const NOTIFICATION_CENTER_ROW_HEIGHT: i32 = 126;

// Placement and meaning belong to this process, never the reload contract.
// Popup and center placements are separate even for the same notification.
#[derive(Clone)]
struct NotificationTarget {
    card: NotificationCardLayout,
    actions: Vec<notifications::NotificationAction>,
    ready: Instant,
}

struct NotificationCenterTargets {
    // Track all history rows so scrolling does not erase active arrival or change deadlines.
    rows: BTreeMap<notifications::NotificationKey, NotificationTarget>,
    clear: Option<(bool, Instant)>,
}

thread_local! {
    static NOTIFICATION_CLEAR_READY: Cell<Option<(bool, Instant)>> = const { Cell::new(None) };
    static NOTIFICATION_TARGETS: RefCell<BTreeMap<(bool, notifications::NotificationKey), NotificationTarget>> = const { RefCell::new(BTreeMap::new()) };
}

fn remember_notification_targets<'a>(
    center: bool,
    targets: impl Iterator<Item = (&'a NotificationRecord, &'a NotificationCardLayout)>,
) {
    let now = keyboard_now();
    NOTIFICATION_TARGETS.with(|held| {
        let mut held = held.borrow_mut();
        let mut visible = BTreeSet::new();
        for (record, card) in targets {
            let key = (center, record.notification.key.clone());
            visible.insert(key.clone());
            let actions = if record.active {
                record.notification.actions.as_slice()
            } else {
                &[]
            };
            if held
                .get(&key)
                .is_none_or(|target| target.card != *card || target.actions != actions)
            {
                held.insert(
                    key,
                    NotificationTarget {
                        card: card.clone(),
                        actions: actions.to_vec(),
                        ready: now + BAR_SETTLE,
                    },
                );
            }
        }
        if center {
            let enabled = !visible.is_empty();
            NOTIFICATION_CLEAR_READY.with(|clear| {
                if clear
                    .get()
                    .is_none_or(|(was_enabled, _)| was_enabled != enabled)
                {
                    clear.set(Some((enabled, now + BAR_SETTLE)));
                }
            });
        }
        held.retain(|(surface, key), _| {
            *surface != center || visible.contains(&(*surface, key.clone()))
        });
    });
}

pub(super) fn notification_target_ready(
    center: bool,
    key: &notifications::NotificationKey,
) -> bool {
    NOTIFICATION_TARGETS.with(|held| {
        held.borrow()
            .get(&(center, key.clone()))
            .is_some_and(|target| keyboard_now() >= target.ready)
    })
}

pub(super) fn notification_clear_ready() -> bool {
    NOTIFICATION_CLEAR_READY.with(|clear| {
        clear
            .get()
            .is_some_and(|(enabled, ready)| enabled && keyboard_now() >= ready)
    })
}

pub(super) fn notification_settle_wait() -> Option<Duration> {
    NOTIFICATION_TARGETS.with(|held| {
        held.borrow()
            .values()
            .filter_map(|target| target.ready.checked_duration_since(keyboard_now()))
            .filter(|wait| !wait.is_zero())
            .min()
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NotificationCardLayout {
    pub(super) panel: Rect,
    pub(super) close: Rect,
    pub(super) icon: Rect,
    pub(super) app: Rect,
    pub(super) summary: Rect,
    pub(super) body: Rect,
    pub(super) actions: Vec<Rect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NotificationPopupLayout {
    pub(super) key: notifications::NotificationKey,
    pub(super) record: usize,
    pub(super) output: usize,
    pub(super) card: NotificationCardLayout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NotificationCenterRow {
    pub(super) record: usize,
    pub(super) available: bool,
    pub(super) card: NotificationCardLayout,
    /// Opens the whole notification. A history row offers it beside its
    /// close button; the card itself stays as compact as a popup.
    pub(super) detail: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NotificationCenterLayout {
    pub(super) output: usize,
    pub(super) panel: Rect,
    pub(super) title: Rect,
    pub(super) close: Rect,
    pub(super) clear: Rect,
    pub(super) do_not_disturb: Rect,
    pub(super) list: Rect,
    pub(super) rows: Vec<NotificationCenterRow>,
    pub(super) shown: usize,
    pub(super) first: usize,
    pub(super) selected: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NotificationHit {
    PopupDismiss(notifications::NotificationKey),
    PopupDefault(notifications::NotificationKey),
    PopupAction(notifications::NotificationKey, String),
    PopupPlate,
    CenterClose,
    CenterClear,
    CenterDoNotDisturb,
    CenterDismiss(usize),
    CenterDefault(usize),
    CenterAction(usize, String),
    CenterSelect(usize),
    CenterDetail(usize),
    CenterPlate,
}

pub(super) fn notification_card_layout(panel: Rect, actions: usize) -> NotificationCardLayout {
    let close = Rect {
        x: panel.right() - NOTIFICATION_PADDING - NOTIFICATION_CLOSE_SIZE,
        y: panel.y + NOTIFICATION_PADDING,
        width: NOTIFICATION_CLOSE_SIZE,
        height: NOTIFICATION_CLOSE_SIZE,
    };
    let icon = Rect {
        x: panel.x + NOTIFICATION_PADDING,
        y: panel.y + NOTIFICATION_PADDING,
        width: NOTIFICATION_ICON_SIZE,
        height: NOTIFICATION_ICON_SIZE,
    };
    let text_x = icon.right() + NOTIFICATION_ICON_GAP;
    let text_right = close.x - NOTIFICATION_ACTION_GAP;
    let app = Rect {
        x: text_x,
        y: panel.y + NOTIFICATION_PADDING,
        width: (text_right - text_x).max(0),
        height: detail_font().line_height,
    };
    let summary = Rect {
        x: text_x,
        y: app.bottom() + 3,
        width: (panel.right() - NOTIFICATION_PADDING - text_x).max(0),
        height: body_font().line_height,
    };
    let action_top = if actions == 0 {
        panel.bottom() - NOTIFICATION_PADDING
    } else {
        panel.bottom() - NOTIFICATION_PADDING - NOTIFICATION_ACTION_HEIGHT
    };
    let body = Rect {
        x: text_x,
        y: summary.bottom() + 3,
        width: summary.width,
        height: (action_top - NOTIFICATION_ACTION_GAP - summary.bottom() - 3).max(0),
    };
    let action_width = if actions == 0 {
        0
    } else {
        (panel.width
            - NOTIFICATION_PADDING * 2
            - NOTIFICATION_ACTION_GAP * i32::try_from(actions.saturating_sub(1)).unwrap_or(0))
            / i32::try_from(actions).unwrap_or(1)
    };
    let actions = (0..actions)
        .map(|index| Rect {
            x: panel.x
                + NOTIFICATION_PADDING
                + i32::try_from(index).unwrap_or(0) * (action_width + NOTIFICATION_ACTION_GAP),
            y: action_top,
            width: action_width,
            height: NOTIFICATION_ACTION_HEIGHT,
        })
        .collect();
    NotificationCardLayout {
        panel,
        close,
        icon,
        app,
        summary,
        body,
        actions,
    }
}

/// At most three cards, each fixed to the output selected on arrival and
/// stacked down from that output's top-right work-area corner. A constrained
/// output simply shows as many whole cards as fit; the rest stay in history.
pub(super) fn notification_popup_layouts(state: &DesktopState) -> Vec<NotificationPopupLayout> {
    let generation = generation_state(state);
    if generation.locked()
        || generation.authentication.is_some()
        || generation.notification_center.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some()
    {
        remember_notification_targets(false, std::iter::empty());
        return Vec::new();
    }
    let outputs = shell_outputs(state);
    let fallback = notification_output(state).min(outputs.len().saturating_sub(1));
    let mut bottoms = BTreeMap::<usize, i32>::new();
    let layouts = generation
        .notifications
        .popups
        .iter()
        .filter_map(|key| {
            let record = generation
                .notifications
                .items
                .iter()
                .position(|record| &record.notification.key == key)?;
            let item = &generation.notifications.items[record];
            let output = item.output.min(outputs.len().saturating_sub(1));
            let output = outputs.get(output).map(|_| output).unwrap_or(fallback);
            let area = work_area(*outputs.get(output)?);
            let width = NOTIFICATION_CARD_WIDTH.min(area.width - NOTIFICATION_MARGIN * 2);
            if width < NOTIFICATION_CARD_MIN_WIDTH {
                return None;
            }
            let height = if item.notification.actions.is_empty() {
                NOTIFICATION_CARD_HEIGHT
            } else {
                NOTIFICATION_CARD_ACTION_HEIGHT
            };
            let y = *bottoms
                .entry(output)
                .or_insert(area.y + NOTIFICATION_MARGIN);
            let panel = Rect {
                x: area.right() - NOTIFICATION_MARGIN - width,
                y,
                width,
                height,
            };
            if panel.bottom() > area.bottom() - NOTIFICATION_MARGIN {
                return None;
            }
            bottoms.insert(output, panel.bottom() + NOTIFICATION_GAP);
            Some(NotificationPopupLayout {
                key: key.clone(),
                record,
                output,
                card: notification_card_layout(panel, item.notification.actions.len()),
            })
        })
        .collect::<Vec<_>>();
    remember_notification_targets(
        false,
        layouts
            .iter()
            .map(|popup| (&generation.notifications.items[popup.record], &popup.card)),
    );
    layouts
}

#[derive(Clone)]
struct NotificationProjection {
    source: NotificationState,
    layout: NotificationCenterLayout,
    selected: Option<notifications::NotificationKey>,
}

#[derive(Default)]
struct NotificationPresentation {
    shown: Option<NotificationProjection>,
    observed: Option<NotificationState>,
    output: Option<(String, Rect)>,
    revoked: BTreeSet<notifications::NotificationKey>,
    held: seeddesk_ui::stable_list::StableList<NotificationProjection>,
}

thread_local! {
    static NOTIFICATION_PRESENTATION: RefCell<NotificationPresentation> = RefCell::new(NotificationPresentation::default());
}

pub(super) fn reset_notification_presentation() {
    SHELL_BUTTONS.with(|buttons| {
        let buttons = &mut *buttons.borrow_mut();
        if matches!(buttons.armed(), Some(ShellButtonTarget::Notification(press)) if press.center) {
            buttons.cancel();
        }
    });
    NOTIFICATION_PRESENTATION
        .with(|presentation| *presentation.borrow_mut() = NotificationPresentation::default());
}

fn notification_same_authority(offered: &NotificationRecord, current: &NotificationRecord) -> bool {
    offered.notification.key == current.notification.key
        && offered.origin == current.origin
        && offered.active == current.active
        && offered.notification.actions == current.notification.actions
        && current.origin.valid_for(&current.notification)
}

/// Observe every accepted service event, including an action change that a
/// later event in the same batch reverts. Revoked gestures never revive.
pub(super) fn invalidate_notification_authority(generation: &GenerationState) {
    NOTIFICATION_PRESENTATION.with(|presentation| {
        let presentation = &mut *presentation.borrow_mut();
        if let Some(shown) = &presentation.shown {
            for offered in &shown.source.items {
                if !generation
                    .notifications
                    .items
                    .iter()
                    .any(|current| notification_same_authority(offered, current))
                {
                    presentation
                        .revoked
                        .insert(offered.notification.key.clone());
                }
            }
        }
    });
    SHELL_BUTTONS.with(|buttons| {
        let buttons = &mut *buttons.borrow_mut();
        if matches!(buttons.armed(), Some(ShellButtonTarget::Notification(press))
            if !notification_press_live(generation, press))
        {
            buttons.cancel();
        }
    });
}

fn synchronize_notification_center_layout(
    state: &DesktopState,
) -> Option<NotificationCenterLayout> {
    let generation = generation_state(state);
    let Some(center) = generation.notification_center.filter(|_| {
        !generation.locked() && InteractionRoute::of(state).pointer() == InteractionOwner::Shell
    }) else {
        reset_notification_presentation();
        remember_notification_targets(true, std::iter::empty());
        return None;
    };
    let Some(identity) = state
        .displays
        .get(center.output)
        .zip(state.outputs.get(center.output))
        .map(|(display, bounds)| (display.name.clone(), *bounds))
    else {
        reset_notification_presentation();
        remember_notification_targets(true, std::iter::empty());
        return None;
    };
    let reset = NOTIFICATION_PRESENTATION
        .with(|presentation| presentation.borrow().output.as_ref() != Some(&identity));
    if reset {
        reset_notification_presentation();
    }
    invalidate_notification_authority(&generation);
    let mut shown = NOTIFICATION_PRESENTATION.with(|presentation| {
        let presentation = &mut *presentation.borrow_mut();
        presentation.output = Some(identity);
        let over = presentation
            .shown
            .as_ref()
            .is_some_and(|shown| shown.layout.panel.contains(state.pointer));
        if let Some(ready) = presentation.held.pointer(over) {
            presentation.shown = Some(ready);
            presentation.revoked.clear();
        }
        if presentation.observed.as_ref() != Some(&generation.notifications) {
            let selected = presentation
                .shown
                .as_ref()
                .and_then(|shown| shown.selected.clone())
                .or_else(|| {
                    generation
                        .notifications
                        .items
                        .get(center.selected)
                        .map(|item| item.notification.key.clone())
                });
            let mut next_center = center;
            if let Some(index) = selected.as_ref().and_then(|key| {
                generation
                    .notifications
                    .items
                    .iter()
                    .position(|record| &record.notification.key == key)
            }) {
                next_center.selected = index;
            }
            let layout =
                notification_center_layout_for(state, &generation.notifications, next_center)?;
            let selected = generation
                .notifications
                .items
                .get(layout.selected)
                .map(|item| item.notification.key.clone());
            let next = NotificationProjection {
                source: generation.notifications.clone(),
                layout,
                selected,
            };
            if let Some(ready) = presentation.held.offer(next) {
                presentation.shown = Some(ready);
                presentation.revoked.clear();
            }
            presentation.observed = Some(generation.notifications.clone());
        }
        let mut shown = presentation.shown.clone()?;
        for row in &mut shown.layout.rows {
            let record = &shown.source.items[row.record];
            row.available = !presentation.revoked.contains(&record.notification.key)
                && generation
                    .notifications
                    .items
                    .iter()
                    .any(|current| notification_same_authority(record, current));
        }
        Some(shown)
    });
    let Some(shown) = shown.as_mut() else {
        reset_notification_presentation();
        remember_notification_targets(true, std::iter::empty());
        return None;
    };
    // Include the complete displayed history in the timing map, as before.
    let complete = notification_center_layout_for(
        state,
        &shown.source,
        NotificationCenter {
            selected: shown.layout.selected,
            first: shown.layout.first,
            ..center
        },
    )?;
    let all_cards = shown
        .source
        .items
        .iter()
        .enumerate()
        .map(|(index, record)| {
            let panel = Rect {
                x: complete.list.x,
                y: complete.list.y
                    + (index as i32 - complete.first as i32) * NOTIFICATION_CENTER_ROW_HEIGHT,
                width: complete.list.width,
                height: NOTIFICATION_CENTER_ROW_HEIGHT - NOTIFICATION_ACTION_GAP,
            };
            (
                record,
                notification_card_layout(panel, record.notification.actions.len()),
            )
        })
        .collect::<Vec<_>>();
    // Retain automatic readiness for arrivals still waiting to be displayed.
    // This must not change the held rows' own deadlines or geometry.
    let pending_before = (generation.notifications != shown.source)
        .then(|| NOTIFICATION_TARGETS.with(|targets| targets.borrow().clone()));
    remember_notification_targets(true, all_cards.iter().map(|(record, card)| (*record, card)));
    if let Some(pending_before) = pending_before {
        let pending_layout =
            notification_center_layout_for(state, &generation.notifications, center);
        if let Some(pending_layout) = pending_layout {
            NOTIFICATION_TARGETS.with(|targets| {
                let mut targets = targets.borrow_mut();
                for (index, record) in generation.notifications.items.iter().enumerate() {
                    if shown
                        .source
                        .items
                        .iter()
                        .any(|offered| offered.notification.key == record.notification.key)
                    {
                        continue;
                    }
                    let panel = Rect {
                        x: pending_layout.list.x,
                        y: pending_layout.list.y
                            + (index as i32 - pending_layout.first as i32)
                                * NOTIFICATION_CENTER_ROW_HEIGHT,
                        width: pending_layout.list.width,
                        height: NOTIFICATION_CENTER_ROW_HEIGHT - NOTIFICATION_ACTION_GAP,
                    };
                    let card = notification_card_layout(panel, record.notification.actions.len());
                    let actions = if record.active {
                        record.notification.actions.clone()
                    } else {
                        Vec::new()
                    };
                    let key = (true, record.notification.key.clone());
                    let ready = pending_before
                        .get(&key)
                        .filter(|before| before.card == card && before.actions == actions)
                        .map_or_else(|| keyboard_now() + BAR_SETTLE, |before| before.ready);
                    targets.insert(
                        key,
                        NotificationTarget {
                            card,
                            actions,
                            ready,
                        },
                    );
                }
            });
        }
    }
    Some(shown.layout.clone())
}

pub(super) fn synchronize_notification_center(state: &DesktopState) {
    let _ = synchronize_notification_center_layout(state);
}

/// Layout probes read presentation; only real input/settlement updates hover.
pub(super) fn notification_center_layout(state: &DesktopState) -> Option<NotificationCenterLayout> {
    let generation = generation_state(state);
    let center = generation.notification_center.filter(|_| {
        !generation.locked() && InteractionRoute::of(state).pointer() == InteractionOwner::Shell
    })?;
    NOTIFICATION_PRESENTATION.with(|presentation| {
        let presentation = presentation.borrow();
        let Some(shown) = &presentation.shown else {
            return notification_center_layout_for(state, &generation.notifications, center);
        };
        let mut layout = shown.layout.clone();
        for row in &mut layout.rows {
            let record = &shown.source.items[row.record];
            row.available = !presentation.revoked.contains(&record.notification.key)
                && generation
                    .notifications
                    .items
                    .iter()
                    .any(|current| notification_same_authority(record, current));
        }
        Some(layout)
    })
}

/// Apply only the user's edit to the offered rows, without admitting arrivals.
fn edit_notification_presentation(
    state: &DesktopState,
    removed: &[notifications::NotificationKey],
    selected: Option<notifications::NotificationKey>,
) {
    let generation = generation_state(state);
    let Some(center) = generation.notification_center else {
        return;
    };
    NOTIFICATION_PRESENTATION.with(|presentation| {
        let mut presentation = presentation.borrow_mut();
        let Some(shown) = &mut presentation.shown else {
            return;
        };
        shown
            .source
            .items
            .retain(|record| !removed.contains(&record.notification.key));
        for record in &mut shown.source.items {
            if let Some(current) = generation
                .notifications
                .items
                .iter()
                .find(|current| current.notification.key == record.notification.key)
            {
                record.unread = current.unread;
            }
        }
        let key = selected.or_else(|| shown.selected.clone());
        let index = key
            .as_ref()
            .and_then(|key| {
                shown
                    .source
                    .items
                    .iter()
                    .position(|record| &record.notification.key == key)
            })
            .unwrap_or(
                shown
                    .layout
                    .selected
                    .min(shown.source.items.len().saturating_sub(1)),
            );
        let view = NotificationCenter {
            selected: index,
            first: shown.layout.first,
            ..center
        };
        if let Some(layout) = notification_center_layout_for(state, &shown.source, view) {
            shown.selected = shown
                .source
                .items
                .get(index)
                .map(|record| record.notification.key.clone());
            shown.layout = layout;
        }
    });
    synchronize_notification_center(state);
}

pub(super) fn notification_center_snapshot(state: &DesktopState) -> NotificationState {
    let _ = notification_center_layout(state);
    NOTIFICATION_PRESENTATION.with(|presentation| {
        presentation.borrow().shown.as_ref().map_or_else(
            || generation_state(state).notifications.clone(),
            |shown| shown.source.clone(),
        )
    })
}

pub(super) fn hold_notification_center_press(state: &DesktopState) {
    if notification_center_layout(state).is_some_and(|layout| layout.panel.contains(state.pointer))
    {
        NOTIFICATION_PRESENTATION.with(|presentation| presentation.borrow_mut().held.press(()));
    }
}

pub(super) fn release_notification_center_press(state: &DesktopState) {
    NOTIFICATION_PRESENTATION.with(|presentation| {
        presentation.borrow_mut().held.release();
    });
    synchronize_notification_center(state);
}

fn notification_center_layout_for(
    state: &DesktopState,
    snapshot: &NotificationState,
    center: NotificationCenter,
) -> Option<NotificationCenterLayout> {
    let Some(output) = shell_outputs(state)
        .get(center.output)
        .copied()
        .filter(|output| output.shows_bar())
    else {
        remember_notification_targets(true, std::iter::empty());
        return None;
    };
    let area = work_area(output);
    let width = NOTIFICATION_CENTER_WIDTH.min(area.width - NOTIFICATION_MARGIN * 2);
    let height = NOTIFICATION_CENTER_HEIGHT.min(area.height - NOTIFICATION_MARGIN * 2);
    if width < NOTIFICATION_CENTER_MIN_WIDTH || height < NOTIFICATION_CENTER_MIN_HEIGHT {
        remember_notification_targets(true, std::iter::empty());
        return None;
    }
    // In the corner the bell that opens it stands nearest: against the bar, and along it at the
    // end of the bar the status section stands at, or beside that section between the others.
    let along = |low: i32, high: i32, length: i32| {
        let start = match section_panel_along(output, BarSection::Status, NOTIFICATION_MARGIN) {
            PanelAlong::Start(start) => start,
            PanelAlong::End(end) => end - length,
        };
        let low = low + NOTIFICATION_MARGIN;
        start.clamp(low, (high - NOTIFICATION_MARGIN - length).max(low))
    };
    let panel = Rect {
        x: match output.edge {
            BarEdge::Left => area.x + NOTIFICATION_MARGIN,
            BarEdge::Right => area.right() - NOTIFICATION_MARGIN - width,
            BarEdge::Top | BarEdge::Bottom => along(area.x, area.right(), width),
        },
        y: match output.edge {
            BarEdge::Top => area.y + NOTIFICATION_MARGIN,
            BarEdge::Bottom => area.bottom() - NOTIFICATION_MARGIN - height,
            BarEdge::Left | BarEdge::Right => along(area.y, area.bottom(), height),
        },
        width,
        height,
    };
    let title = Rect {
        x: panel.x + NOTIFICATION_PADDING,
        y: panel.y,
        width: panel.width - NOTIFICATION_PADDING * 2,
        height: NOTIFICATION_CENTER_HEADER_HEIGHT,
    };
    let close = Rect {
        x: panel.right() - NOTIFICATION_PADDING - NOTIFICATION_CLOSE_SIZE,
        y: panel.y + (NOTIFICATION_CENTER_HEADER_HEIGHT - NOTIFICATION_CLOSE_SIZE) / 2,
        width: NOTIFICATION_CLOSE_SIZE,
        height: NOTIFICATION_CLOSE_SIZE,
    };
    let clear_width = text_width(detail_font(), "Clear all") + NOTIFICATION_PADDING * 2;
    let clear = Rect {
        x: close.x - NOTIFICATION_ACTION_GAP - clear_width,
        y: close.y,
        width: clear_width,
        height: close.height,
    };
    let do_not_disturb = Rect {
        x: panel.x + NOTIFICATION_PADDING,
        y: title.bottom(),
        width: panel.width - NOTIFICATION_PADDING * 2,
        height: NOTIFICATION_CENTER_CONTROL_HEIGHT,
    };
    let list = Rect {
        x: panel.x + NOTIFICATION_PADDING,
        y: do_not_disturb.bottom() + NOTIFICATION_ACTION_GAP,
        width: panel.width - NOTIFICATION_PADDING * 2,
        height: panel.bottom()
            - NOTIFICATION_PADDING
            - do_not_disturb.bottom()
            - NOTIFICATION_ACTION_GAP,
    };
    let shown = usize::try_from(list.height / NOTIFICATION_CENTER_ROW_HEIGHT).unwrap_or(0);
    if shown == 0 {
        remember_notification_targets(true, std::iter::empty());
        return None;
    }
    let count = snapshot.items.len();
    let selected = center.selected.min(count.saturating_sub(1));
    let mut first = center.first.min(count.saturating_sub(shown));
    if selected < first {
        first = selected;
    } else if selected >= first.saturating_add(shown) {
        first = selected + 1 - shown;
    }
    let rows = snapshot
        .items
        .iter()
        .enumerate()
        .map(|(record, item)| {
            let panel = Rect {
                x: list.x,
                y: list.y
                    + (i32::try_from(record).unwrap_or(0) - i32::try_from(first).unwrap_or(0))
                        * NOTIFICATION_CENTER_ROW_HEIGHT,
                width: list.width,
                height: NOTIFICATION_CENTER_ROW_HEIGHT - NOTIFICATION_ACTION_GAP,
            };
            let mut card = notification_card_layout(panel, item.notification.actions.len());
            let detail_width =
                text_width(detail_font(), ui_static("Show all")) + NOTIFICATION_PADDING * 2;
            let detail = Rect {
                x: card.close.x - NOTIFICATION_ACTION_GAP - detail_width,
                y: card.close.y,
                width: detail_width,
                height: card.close.height,
            };
            card.app.width = (detail.x - NOTIFICATION_ACTION_GAP - card.app.x).max(0);
            // The summary line starts before the button ends, so it stops
            // short of it; the whole summary is one press away.
            if card.summary.y < detail.bottom() {
                card.summary.width = (detail.x - NOTIFICATION_ACTION_GAP - card.summary.x).max(0);
            }
            NotificationCenterRow {
                record,
                available: true,
                card,
                detail,
            }
        })
        .collect::<Vec<_>>();
    // Track automatic changes even outside the viewport, but draw and hit-test
    // only the visible slice. The history itself is bounded.
    let rows = rows.into_iter().skip(first).take(shown).collect();
    Some(NotificationCenterLayout {
        output: center.output,
        panel,
        title,
        close,
        clear,
        do_not_disturb,
        list,
        rows,
        shown,
        first,
        selected,
    })
}

pub(super) fn notification_hit_at(state: &DesktopState) -> Option<NotificationHit> {
    notification_control_hit_at(state, true)
}

pub(super) fn notification_control_hit_at(
    state: &DesktopState,
    settled: bool,
) -> Option<NotificationHit> {
    let pointer = state.pointer;
    let generation = generation_state(state);
    if let Some(layout) = notification_center_layout(state) {
        let snapshot = notification_center_snapshot(state);
        if !layout.panel.contains(pointer) {
            return None;
        }
        if layout.close.contains(pointer) {
            return Some(NotificationHit::CenterClose);
        }
        if layout.clear.contains(pointer)
            && !snapshot.items.is_empty()
            && !generation.notifications.items.is_empty()
        {
            return Some(if settled && !notification_clear_ready() {
                NotificationHit::CenterPlate
            } else {
                NotificationHit::CenterClear
            });
        }
        if layout.do_not_disturb.contains(pointer) {
            return Some(NotificationHit::CenterDoNotDisturb);
        }
        for row in &layout.rows {
            let item = snapshot.items.get(row.record)?;
            if settled && !row.available && row.card.panel.contains(pointer) {
                return Some(NotificationHit::CenterPlate);
            }
            if settled
                && row.card.panel.contains(pointer)
                && !notification_target_ready(true, &item.notification.key)
            {
                return Some(NotificationHit::CenterPlate);
            }
            if row.card.close.contains(pointer) {
                return Some(NotificationHit::CenterDismiss(row.record));
            }
            if row.detail.contains(pointer) {
                return Some(NotificationHit::CenterDetail(row.record));
            }
            if item.active {
                if let Some((index, action)) = row
                    .card
                    .actions
                    .iter()
                    .enumerate()
                    .find(|(_, rectangle)| rectangle.contains(pointer))
                    .and_then(|(index, _)| {
                        item.notification
                            .actions
                            .get(index)
                            .map(|action| (index, action))
                    })
                {
                    let _ = index;
                    return Some(NotificationHit::CenterAction(
                        row.record,
                        action.key.clone(),
                    ));
                }
                if row.card.panel.contains(pointer) && notification_has_default(item) {
                    return Some(NotificationHit::CenterDefault(row.record));
                }
            }
            if row.card.panel.contains(pointer) {
                return Some(NotificationHit::CenterSelect(row.record));
            }
        }
        return Some(NotificationHit::CenterPlate);
    }
    for popup in notification_popup_layouts(state).into_iter().rev() {
        if !popup.card.panel.contains(pointer) {
            continue;
        }
        let item = generation.notifications.items.get(popup.record)?;
        if settled && !notification_target_ready(false, &popup.key) {
            return Some(NotificationHit::PopupPlate);
        }
        if popup.card.close.contains(pointer) {
            return Some(NotificationHit::PopupDismiss(popup.key));
        }
        if item.active {
            if let Some((_, action)) = popup
                .card
                .actions
                .iter()
                .enumerate()
                .find(|(_, rectangle)| rectangle.contains(pointer))
                .and_then(|(index, _)| {
                    item.notification
                        .actions
                        .get(index)
                        .map(|action| (index, action))
                })
            {
                return Some(NotificationHit::PopupAction(popup.key, action.key.clone()));
            }
            if notification_has_default(item) {
                return Some(NotificationHit::PopupDefault(popup.key));
            }
        }
        return Some(NotificationHit::PopupPlate);
    }
    None
}

pub(super) fn open_notification_center(state: &mut DesktopState, output: usize) {
    reset_notification_presentation();
    let same = generation_state(state)
        .notification_center
        .is_some_and(|center| center.output == output);
    update_generation_state(state, |generation| {
        generation.notification_center = (!same).then_some(NotificationCenter {
            output,
            selected: 0,
            first: 0,
        });
        if !same {
            // Opening selects the newest item and therefore reads that one.
            // Older unread rows retain their stripe until the user reaches
            // them, so the center can actually distinguish unread history.
            generation.notifications.popups.clear();
            if let Some(newest) = generation.notifications.items.first_mut() {
                newest.unread = false;
            }
        }
        // One bar panel at a time. This also makes their drawing and pointer
        // precedence independent of where two panels would overlap.
        generation.menu_output = None;
        generation.settings = None;
        generation.calendar = None;
        generation.time_settings = None;
        generation.warning_window = None;
        generation.window_menu = None;
        generation.desktop_menu = None;
        generation.bar_menu = None;
    });
    set_tray_menu(None);
    // Opening reveals these targets through the person's own action.
    ready_notification_center_targets(state, None);
}

/// Materialize any automatic changes before recording what the person's action
/// starts from, including deadlines that must survive an unrelated action.
fn notification_center_targets(state: &DesktopState) -> NotificationCenterTargets {
    synchronize_notification_center(state);
    NotificationCenterTargets {
        rows: NOTIFICATION_TARGETS.with(|held| {
            held.borrow()
                .iter()
                .filter(|((center, _), _)| *center)
                .map(|((_, key), target)| (key.clone(), target.clone()))
                .collect()
        }),
        clear: NOTIFICATION_CLEAR_READY.with(Cell::get),
    }
}

/// Only rows whose placement or actions changed become ready immediately; opening readies all
/// history.
/// Otherwise each row keeps the later of now and its retained automatic deadline, which wins even
/// if moved or revealed.
fn ready_notification_center_targets(
    state: &DesktopState,
    before: Option<&NotificationCenterTargets>,
) {
    synchronize_notification_center(state);
    let now = keyboard_now();
    NOTIFICATION_CLEAR_READY.with(|clear| {
        if let Some((enabled, _)) = clear.get() {
            let ready = before
                .and_then(|before| before.clear)
                .filter(|(was_enabled, _)| *was_enabled == enabled)
                .map_or(now, |(_, ready)| ready);
            clear.set(Some((enabled, ready)));
        }
    });
    NOTIFICATION_TARGETS.with(|held| {
        for ((center, key), target) in held.borrow_mut().iter_mut() {
            if *center {
                target.ready =
                    before
                        .and_then(|before| before.rows.get(key))
                        .map_or(now, |previous| {
                            if previous.card == target.card && previous.actions == target.actions {
                                previous.ready
                            } else {
                                previous.ready.max(now)
                            }
                        });
            }
        }
    });
}

pub(super) fn close_notification_center(state: &mut DesktopState) {
    let before = notification_center_targets(state);
    update_generation_state(state, |generation| {
        generation.notification_center = None;
    });
    reset_notification_presentation();
    ready_notification_center_targets(state, Some(&before));
}

fn notification_has_default(record: &NotificationRecord) -> bool {
    matches!(record.origin, NotificationOrigin::Portal { .. })
        || record
            .notification
            .actions
            .iter()
            .any(|action| action.key == "default")
}

pub(super) fn invoke_notification(
    state: &mut DesktopState,
    key: &notifications::NotificationKey,
    action: &str,
) -> DesktopAction {
    invoke_notification_after_review(state, key, action, false)
}

fn invoke_notification_after_review(
    state: &mut DesktopState,
    key: &notifications::NotificationKey,
    action: &str,
    reviewed: bool,
) -> DesktopAction {
    let record = generation_state(state)
        .notifications
        .items
        .iter()
        .find(|record| &record.notification.key == key)
        .cloned();
    let Some(record) = record else {
        return DesktopAction::None;
    };
    if !record.active
        || !record.origin.valid_for(&record.notification)
        || !(action == "default" && notification_has_default(&record)
            || record
                .notification
                .actions
                .iter()
                .any(|declared| declared.key == action))
    {
        return DesktopAction::None;
    }
    let dispatched = match &record.origin {
        NotificationOrigin::Portal { revision } => {
            let selection = if action == "default" {
                crate::notification_portal::lifetime::Selection::Default
            } else {
                let Some(index) = action
                    .strip_prefix("portal-button-")
                    .and_then(|index| index.parse::<usize>().ok())
                else {
                    return DesktopAction::None;
                };
                crate::notification_portal::lifetime::Selection::Button(index)
            };
            super::portal_notification_clicks::begin(state, key, *revision, selection)
        }
        NotificationOrigin::RemovableArrival { arrival } => {
            crate::removable_media::act(arrival, action);
            DesktopAction::None
        }
        NotificationOrigin::RemovableRemoval { notice, scope, .. }
            if action == "confirm_remove" =>
        {
            if reviewed {
                crate::removable_media::confirm_removal(notice, scope);
            } else {
                if generation_state(state).notification_center.is_none() {
                    open_notification_center(state, record.output);
                }
                open_notification_detail_for(state, key);
            }
            DesktopAction::None
        }
        NotificationOrigin::RemovableAnswer { notice } if action == "review_changes" => {
            crate::removable_media::review_removal(notice);
            DesktopAction::None
        }
        NotificationOrigin::External if record.external() => {
            notifications::invoke(key, action);
            DesktopAction::None
        }
        NotificationOrigin::LowSpace { directory, .. } if action == "inspect" => {
            open_directory_in_file_explorer(state, Path::new(OsStr::from_bytes(directory)))
        }
        NotificationOrigin::PrintJob { .. } if action == "inspect" => {
            reach_application(state, SETTINGS_APPLICATION_ID, Some("printers"), None)
        }
        NotificationOrigin::Screenshot { path, .. } => {
            let path = Path::new(OsStr::from_bytes(path));
            match action {
                SCREENSHOT_EDIT_ACTION => {
                    open_path_in_application(state, PAINT_APPLICATION_ID, path)
                }
                SCREENSHOT_SHOW_ACTION => match path.parent() {
                    Some(folder) => open_directory_in_file_explorer(state, folder),
                    None => return DesktopAction::None,
                },
                _ => return DesktopAction::None,
            }
        }
        NotificationOrigin::FingerprintInvitation { .. } if action == FINGERPRINT_SET_UP_ACTION => {
            reach_application(state, SETTINGS_APPLICATION_ID, Some("fingerprints"), None)
        }
        _ => return DesktopAction::None,
    };
    update_generation_state(state, |generation| {
        generation.notifications.popups.retain(|popup| popup != key);
        if let Some(record) = generation
            .notifications
            .items
            .iter_mut()
            .find(|record| &record.notification.key == key)
        {
            record.unread = false;
        }
    });
    dispatched
}

pub(super) fn dismiss_notification_record(state: &mut DesktopState, index: usize) {
    let before = notification_center_targets(state);
    let removed = {
        let mut removed = None;
        update_generation_state(state, |generation| {
            removed = generation.notifications.remove(index);
            if let Some(center) = generation.notification_center.as_mut() {
                let count = generation.notifications.items.len();
                center.selected = center.selected.min(count.saturating_sub(1));
                center.first = center.first.min(count.saturating_sub(1));
            }
        });
        removed
    };
    let removed_key = removed
        .as_ref()
        .map(|record| record.notification.key.clone());
    if let Some(record) = removed
        .filter(|record| record.active)
        .filter(|record| record.external())
    {
        notifications::dismiss(&record.notification.key);
    }
    edit_notification_presentation(state, &removed_key.into_iter().collect::<Vec<_>>(), None);
    ready_notification_center_targets(state, Some(&before));
}

pub(super) fn handle_notification_hit(
    state: &mut DesktopState,
    hit: NotificationHit,
) -> DesktopAction {
    let center_changed = matches!(
        &hit,
        NotificationHit::CenterClear
            | NotificationHit::CenterDoNotDisturb
            | NotificationHit::CenterDefault(_)
            | NotificationHit::CenterAction(_, _)
            | NotificationHit::CenterSelect(_)
            | NotificationHit::CenterDetail(_)
    );
    // Close and dismiss take their own snapshots for their direct key callers.
    let before = center_changed.then(|| notification_center_targets(state));
    let mut dispatched = DesktopAction::None;
    match hit {
        NotificationHit::PopupDismiss(key) => {
            if let Some(index) = generation_state(state)
                .notifications
                .items
                .iter()
                .position(|record| record.notification.key == key)
            {
                dismiss_notification_record(state, index);
            }
        }
        NotificationHit::PopupDefault(key) => {
            dispatched = invoke_notification(state, &key, "default")
        }
        NotificationHit::PopupAction(key, action) => {
            dispatched = invoke_notification(state, &key, &action)
        }
        NotificationHit::PopupPlate => {}
        NotificationHit::CenterClose => close_notification_center(state),
        NotificationHit::CenterClear => {
            // Clear what the center shows. An arrival still waiting for the
            // pointer to leave was never seen, so it stays to be shown then.
            let keys = notification_center_snapshot(state)
                .items
                .iter()
                .map(|record| record.notification.key.clone())
                .collect::<Vec<_>>();
            let active = generation_state(state)
                .notifications
                .items
                .iter()
                .filter(|record| keys.contains(&record.notification.key))
                .filter(|record| record.active)
                .filter(|record| record.external())
                .map(|record| record.notification.key.clone())
                .collect::<Vec<_>>();
            update_generation_state(state, |generation| {
                let notifications = &mut generation.notifications;
                notifications
                    .items
                    .retain(|record| !keys.contains(&record.notification.key));
                notifications.popups.retain(|key| !keys.contains(key));
                if let Some(center) = generation.notification_center.as_mut() {
                    center.selected = 0;
                    center.first = 0;
                }
            });
            for key in active {
                notifications::dismiss(&key);
            }
            edit_notification_presentation(state, &keys, None);
        }
        NotificationHit::CenterDoNotDisturb => {
            let enabled = !persistent_state(state).do_not_disturb;
            dispatched = set_notification_do_not_disturb(state, enabled);
        }
        NotificationHit::CenterDismiss(index) => {
            if let Some(key) = notification_center_snapshot(state)
                .items
                .get(index)
                .map(|record| record.notification.key.clone())
            {
                dismiss_notification_key(state, &key);
            }
        }
        NotificationHit::CenterDefault(index) => {
            if let Some(key) = notification_center_snapshot(state)
                .items
                .get(index)
                .map(|record| record.notification.key.clone())
            {
                dispatched = invoke_notification(state, &key, "default");
            }
        }
        NotificationHit::CenterAction(index, action) => {
            if let Some(key) = notification_center_snapshot(state)
                .items
                .get(index)
                .map(|record| record.notification.key.clone())
            {
                dispatched = invoke_notification(state, &key, &action);
            }
        }
        NotificationHit::CenterSelect(index) => {
            if let Some(key) = notification_center_snapshot(state)
                .items
                .get(index)
                .map(|record| record.notification.key.clone())
            {
                select_notification_key(state, &key);
            }
        }
        NotificationHit::CenterDetail(index) => {
            if let Some(key) = notification_center_snapshot(state)
                .items
                .get(index)
                .map(|record| record.notification.key.clone())
            {
                select_notification_key(state, &key);
                open_notification_detail_for(state, &key);
            }
        }
        NotificationHit::CenterPlate => {}
    }
    if let Some(before) = before {
        edit_notification_presentation(state, &[], None);
        ready_notification_center_targets(state, Some(&before));
    }
    dispatched
}

pub(super) fn step_notification_center(state: &mut DesktopState, selected: usize) {
    let before = notification_center_targets(state);
    let snapshot = notification_center_snapshot(state);
    let key = snapshot
        .items
        .get(selected.min(snapshot.items.len().saturating_sub(1)))
        .map(|record| record.notification.key.clone());
    if let Some(key) = key {
        select_notification_key(state, &key);
    }
    ready_notification_center_targets(state, Some(&before));
}

pub(super) fn scroll_notification_center(state: &mut DesktopState, vertical: f64) -> bool {
    let Some(center) = generation_state(state).notification_center else {
        return false;
    };
    let count = notification_center_snapshot(state).items.len();
    if count == 0 {
        return true;
    }
    let selected_now =
        notification_center_layout(state).map_or(center.selected, |layout| layout.selected);
    let selected = if vertical.is_sign_negative() {
        selected_now.saturating_sub(1)
    } else {
        (selected_now + 1).min(count - 1)
    };
    step_notification_center(state, selected);
    true
}

pub(super) fn handle_notification_center_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    let center = generation_state(state).notification_center?;
    let snapshot = notification_center_snapshot(state);
    let count = snapshot.items.len();
    let selected = notification_center_layout(state)
        .map_or(center.selected, |layout| layout.selected)
        .min(count.saturating_sub(1));
    if key.evdev_code == COPY_EVDEV_CODE
        && key.modifiers.ctrl
        && !key.modifiers.alt
        && !key.modifiers.logo
    {
        let action = snapshot
            .items
            .get(selected)
            .and_then(|record| notification_content(state, &record.notification.key))
            .map_or(DesktopAction::None, |content| content.copy());
        return Some((action, true));
    }
    // A Space held with a modifier is somebody else's shortcut, such as the
    // input method's.
    if key.evdev_code == SPACE_EVDEV_CODE
        && (key.modifiers.ctrl || key.modifiers.alt || key.modifiers.logo)
    {
        return None;
    }
    let _ = notification_center_layout(state);
    if matches!(
        key.evdev_code,
        DELETE_EVDEV_CODE | RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE | SPACE_EVDEV_CODE
    ) && snapshot.items.get(selected).is_some_and(|record| {
        !notification_target_ready(true, &record.notification.key)
            || !notification_center_index_available(state, selected)
    }) {
        return Some((DesktopAction::None, true));
    }
    match key.evdev_code {
        ESCAPE_EVDEV_CODE => close_notification_center(state),
        UP_EVDEV_CODE => step_notification_center(state, selected.saturating_sub(1)),
        DOWN_EVDEV_CODE => {
            step_notification_center(state, (selected + 1).min(count.saturating_sub(1)))
        }
        HOME_EVDEV_CODE => step_notification_center(state, 0),
        END_EVDEV_CODE => step_notification_center(state, count.saturating_sub(1)),
        PAGE_UP_EVDEV_CODE => {
            let shown = notification_center_layout(state).map_or(1, |layout| layout.shown);
            step_notification_center(state, selected.saturating_sub(shown));
        }
        PAGE_DOWN_EVDEV_CODE => {
            let shown = notification_center_layout(state).map_or(1, |layout| layout.shown);
            step_notification_center(
                state,
                selected.saturating_add(shown).min(count.saturating_sub(1)),
            );
        }
        DELETE_EVDEV_CODE if count > 0 => {
            if let Some(record) = snapshot.items.get(selected) {
                dismiss_notification_key(state, &record.notification.key);
            }
        }
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE if count > 0 => {
            let hit = NotificationHit::CenterDefault(selected);
            return Some((handle_notification_hit(state, hit), true));
        }
        SPACE_EVDEV_CODE if count > 0 => {
            let hit = NotificationHit::CenterDetail(selected);
            return Some((handle_notification_hit(state, hit), true));
        }
        _ => return None,
    }
    Some((DesktopAction::None, true))
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    #[test]
    fn shell_messages_keep_their_validated_origin_and_refuse_external_authority() {
        let creation = uuid::Uuid::new_v4().simple().to_string();
        let origin = NotificationOrigin::ShellMessage {
            creation: creation.clone(),
        };
        let mut notice = notifications::PublishedNotification {
            key: notifications::NotificationKey {
                instance: creation,
                id: 1,
            },
            app_name: "SeedDesk".into(),
            desktop_entry: None,
            summary: "Application did not open".into(),
            body: "A named application failed.".into(),
            urgency: 2,
            icon: None,
            actions: Vec::new(),
        };
        assert!(origin.valid_for(&notice));
        let mut state = NotificationState::default();
        state.accept_owned(
            (notice.clone(), origin.clone()),
            0,
            None,
            false,
            false,
            false,
        );
        assert_eq!(state.items.len(), 1);
        assert!(!state.items[0].external());
        notice.actions.push(notifications::NotificationAction {
            key: "default".into(),
            label: "Open".into(),
        });
        assert!(!origin.valid_for(&notice));
        state.accept_owned(
            (notice.clone(), origin.clone()),
            0,
            None,
            false,
            false,
            false,
        );
        state.accept(
            notifications::NotificationEvent::Notify {
                notification: notice.clone(),
                fresh: true,
            },
            0,
            None,
            false,
            false,
            false,
        );
        assert_eq!(state.items[0].origin, origin);
        assert!(state.items[0].notification.actions.is_empty());
        notice.actions.clear();
        notice.key.instance = uuid::Uuid::new_v4().simple().to_string();
        assert!(!origin.valid_for(&notice));
        notice.key.instance = "not-a-creation-identity".into();
        assert!(!NotificationOrigin::ShellMessage {
            creation: notice.key.instance.clone()
        }
        .valid_for(&notice));
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NotificationControl {
    Delete,
    Select,
    Detail,
    Default,
    Action(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NotificationPress {
    pub(super) center: bool,
    pub(super) output: usize,
    pub(super) key: notifications::NotificationKey,
    origin: NotificationOrigin,
    active: bool,
    actions: Vec<notifications::NotificationAction>,
    control: NotificationControl,
    rectangle: Rect,
}

fn notification_press_live(generation: &GenerationState, press: &NotificationPress) -> bool {
    generation.notifications.items.iter().any(|current| {
        current.notification.key == press.key
            && current.origin == press.origin
            && current.active == press.active
            && current.notification.actions == press.actions
            && current.origin.valid_for(&current.notification)
            && match &press.control {
                NotificationControl::Default => current.active && notification_has_default(current),
                NotificationControl::Action(action) => {
                    current.active
                        && current
                            .notification
                            .actions
                            .iter()
                            .any(|declared| &declared.key == action)
                }
                _ => true,
            }
    })
}

pub(super) fn notification_button_at(state: &DesktopState) -> Option<NotificationPress> {
    let hit = notification_hit_at(state)?;
    let (center, output, record, control, rectangle) = match hit {
        NotificationHit::CenterDismiss(index)
        | NotificationHit::CenterSelect(index)
        | NotificationHit::CenterDetail(index)
        | NotificationHit::CenterDefault(index)
        | NotificationHit::CenterAction(index, _) => {
            let layout = notification_center_layout(state)?;
            let row = layout
                .rows
                .iter()
                .find(|row| row.record == index && row.available)?;
            let record = notification_center_snapshot(state)
                .items
                .get(index)?
                .clone();
            let control = match hit {
                NotificationHit::CenterDismiss(_) => NotificationControl::Delete,
                NotificationHit::CenterSelect(_) => NotificationControl::Select,
                NotificationHit::CenterDetail(_) => NotificationControl::Detail,
                NotificationHit::CenterAction(_, action) => NotificationControl::Action(action),
                _ => NotificationControl::Default,
            };
            let rectangle = match &control {
                NotificationControl::Delete => row.card.close,
                NotificationControl::Select => row.card.panel,
                NotificationControl::Detail => row.detail,
                NotificationControl::Action(action) => {
                    let index = record
                        .notification
                        .actions
                        .iter()
                        .position(|declared| &declared.key == action)?;
                    *row.card.actions.get(index)?
                }
                _ => row.card.panel,
            };
            (true, layout.output, record, control, rectangle)
        }
        NotificationHit::PopupDismiss(ref key)
        | NotificationHit::PopupDefault(ref key)
        | NotificationHit::PopupAction(ref key, _) => {
            let popup = notification_popup_layouts(state)
                .into_iter()
                .find(|popup| &popup.key == key)?;
            let record = generation_state(state)
                .notifications
                .items
                .get(popup.record)?
                .clone();
            let control = match hit {
                NotificationHit::PopupDismiss(_) => NotificationControl::Delete,
                NotificationHit::PopupAction(_, action) => NotificationControl::Action(action),
                _ => NotificationControl::Default,
            };
            let rectangle = match &control {
                NotificationControl::Delete => popup.card.close,
                NotificationControl::Action(action) => *popup.card.actions.get(
                    record
                        .notification
                        .actions
                        .iter()
                        .position(|declared| &declared.key == action)?,
                )?,
                _ => popup.card.panel,
            };
            (false, popup.output, record, control, rectangle)
        }
        _ => return None,
    };
    Some(NotificationPress {
        center,
        output,
        key: record.notification.key.clone(),
        origin: record.origin,
        active: record.active,
        actions: record.notification.actions,
        control,
        rectangle,
    })
}

pub(super) fn dispatch_notification_press(
    state: &mut DesktopState,
    press: NotificationPress,
) -> DesktopAction {
    if !notification_press_live(&generation_state(state), &press) {
        return DesktopAction::None;
    }
    let mut dispatched = DesktopAction::None;
    match press.control {
        NotificationControl::Delete => dismiss_notification_key(state, &press.key),
        NotificationControl::Select => select_notification_key(state, &press.key),
        NotificationControl::Detail => {
            // The view opens on the record this press was made on, by its
            // key, never on whatever row now stands where the press began.
            select_notification_key(state, &press.key);
            open_notification_detail_for(state, &press.key);
        }
        NotificationControl::Default => {
            let before = notification_center_targets(state);
            dispatched = invoke_notification(state, &press.key, "default");
            edit_notification_presentation(state, &[], None);
            ready_notification_center_targets(state, Some(&before));
        }
        NotificationControl::Action(action) => {
            let before = notification_center_targets(state);
            dispatched = invoke_notification(state, &press.key, &action);
            edit_notification_presentation(state, &[], None);
            ready_notification_center_targets(state, Some(&before));
        }
    }
    dispatched
}

fn dismiss_notification_key(state: &mut DesktopState, key: &notifications::NotificationKey) {
    if let Some(index) = generation_state(state)
        .notifications
        .items
        .iter()
        .position(|record| &record.notification.key == key)
    {
        dismiss_notification_record(state, index);
    }
}

fn select_notification_key(state: &mut DesktopState, key: &notifications::NotificationKey) {
    let Some(index) = generation_state(state)
        .notifications
        .items
        .iter()
        .position(|record| &record.notification.key == key)
    else {
        return;
    };
    update_generation_state(state, |generation| {
        if let Some(center) = generation.notification_center.as_mut() {
            center.selected = index;
        }
        generation.notifications.items[index].unread = false;
    });
    edit_notification_presentation(state, &[], Some(key.clone()));
    if let Some(layout) = notification_center_layout(state) {
        update_generation_state(state, |generation| {
            if let Some(center) = generation.notification_center.as_mut() {
                center.first = layout.first;
            }
        });
    }
}

fn notification_center_index_available(state: &DesktopState, index: usize) -> bool {
    let snapshot = notification_center_snapshot(state);
    let Some(offered) = snapshot.items.get(index) else {
        return false;
    };
    NOTIFICATION_PRESENTATION.with(|presentation| {
        !presentation
            .borrow()
            .revoked
            .contains(&offered.notification.key)
    }) && generation_state(state)
        .notifications
        .items
        .iter()
        .any(|current| notification_same_authority(offered, current))
}

//! Per-window recovery card shown on unanswered close requests (Wait, exact-target Force quit, or
//! Retry). Never steals focus or blocks the rest of the desktop, and leaves unsaved-work prompts in
//! the client window.

use super::*;
use seeddesk_core::desktop_protocol::WindowRecoveryUnavailable;
use seeddesk_ui::{appearance::skin, moved_controls::MovedControls};

pub(super) const WINDOW_RECOVERY_DRAW: WidgetSite = widget_site!(Draw);

const WINDOW_RECOVERY_WIDTH: i32 = 420;
const WINDOW_RECOVERY_MARGIN: i32 = 16;
/// Buttons that appear by themselves stay inactive this long, so a press
/// meant for the window beneath never lands on them.
const WINDOW_RECOVERY_SETTLE: Duration = Duration::from_millis(500);

/// One episode of one window: the window, the connection that owns it and the
/// check's token. A card never moves from one episode to another.
type Episode = (u64, u64, u64);

/// Inputs `(title, work_area, bound)` that can shift a card's controls automatically and re-arm
/// settling; user window moves/resizes carry the card along with controls still usable.
type MoveCause = (String, Rect, Rect);

#[derive(Default)]
struct RecoveryViews {
    /// Episodes the person has been shown, so a later check of the same
    /// episode, started by their Wait, stays in view.
    shown: BTreeSet<Episode>,
    dismissed: BTreeSet<Episode>,
    appeared: BTreeMap<(Episode, u8, bool), Instant>,
    /// Each visible card's controls where the person last saw them, so a
    /// control an automatic change moves under the pointer waits again.
    moved: BTreeMap<Episode, MovedControls<WindowRecoveryControl, Rect, MoveCause>>,
}

thread_local! {
    static RECOVERY_VIEWS: RefCell<RecoveryViews> = RefCell::new(RecoveryViews::default());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WindowRecoveryControl {
    Wait,
    ForceQuit,
    Retry,
    Dismiss,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WindowRecoveryPress {
    pub(super) window: u64,
    pub(super) connection: u64,
    pub(super) token: u64,
    pub(super) control: WindowRecoveryControl,
    pub(super) rectangle: Rect,
}

pub(super) struct WindowRecoveryCard {
    pub(super) output: usize,
    pub(super) window: u64,
    pub(super) connection: u64,
    pub(super) token: u64,
    pub(super) panel: Rect,
    pub(super) text: Rect,
    pub(super) heading: &'static str,
    pub(super) caption: Vec<String>,
    pub(super) note: Vec<String>,
    /// Reader facts retain the original text independently of visual fitting.
    spoken_caption: String,
    spoken_note: String,
    pub(super) buttons: Vec<(WindowRecoveryControl, Rect)>,
    pub(super) dismiss: Option<Rect>,
    pub(super) settled: bool,
    /// Controls that have not yet stood still long enough: every one for a
    /// while after it appears, and any an automatic change has just moved.
    unsettled: Vec<WindowRecoveryControl>,
    settle_remaining: Option<Duration>,
}

impl WindowRecoveryCard {
    pub(super) fn ready(&self, control: WindowRecoveryControl) -> bool {
        !self.unsettled.contains(&control)
    }

    fn controls(&self) -> impl Iterator<Item = (WindowRecoveryControl, Rect)> + '_ {
        self.dismiss
            .map(|dismiss| (WindowRecoveryControl::Dismiss, dismiss))
            .into_iter()
            .chain(self.buttons.iter().copied())
    }

    fn control_at(&self, point: Point) -> Option<(WindowRecoveryControl, Rect)> {
        self.controls()
            .find(|(_, rectangle)| rectangle.contains(point))
    }

    pub(super) fn spoken(&self) -> String {
        let mut text = self.heading.to_owned();
        for line in [&self.spoken_caption, &self.spoken_note] {
            text.push(' ');
            text.push_str(line);
        }
        text
    }
}

fn phase_kind(phase: &WindowRecoveryPhase) -> u8 {
    match phase {
        WindowRecoveryPhase::Checking { .. } => 0,
        WindowRecoveryPhase::NoReply => 1,
        WindowRecoveryPhase::Responded => 2,
        WindowRecoveryPhase::Unavailable { .. } => 3,
        WindowRecoveryPhase::Ending => 4,
        WindowRecoveryPhase::Refused { .. } => 5,
    }
}

fn reason_text(reason: WindowRecoveryUnavailable) -> &'static str {
    match reason {
        WindowRecoveryUnavailable::WindowGone => ui_static("The window has already closed."),
        WindowRecoveryUnavailable::ConnectionChanged => {
            ui_static("The window now belongs to a different connection.")
        }
        WindowRecoveryUnavailable::Unsupported => {
            ui_static("This kind of program cannot be checked or ended from here.")
        }
        WindowRecoveryUnavailable::ProbePending => {
            ui_static("An earlier check is still waiting for its answer.")
        }
        WindowRecoveryUnavailable::InvalidToken => {
            ui_static("That check no longer applies to this window.")
        }
        WindowRecoveryUnavailable::ProcessUnavailable => {
            ui_static("The program's process could not be found.")
        }
        WindowRecoveryUnavailable::PermissionDenied => {
            ui_static("SeedDesk is not allowed to end this program.")
        }
        WindowRecoveryUnavailable::Failed => ui_static("The system refused the request."),
    }
}

fn card_words(
    recovery: &WindowRecovery,
    shown: bool,
) -> Option<(&'static str, &'static str, Vec<WindowRecoveryControl>)> {
    use WindowRecoveryControl::{ForceQuit, Retry, Wait};
    Some(match &recovery.phase {
        WindowRecoveryPhase::NoReply if recovery.force_quit_available => (
            ui_static("Not responding"),
            ui_static(
                "It did not answer when asked to close. You can wait for it, or force it to quit. Force quit ends the whole program at once, with any other windows it has open, and unsaved work in them is lost.",
            ),
            vec![Wait, ForceQuit],
        ),
        WindowRecoveryPhase::NoReply => (
            ui_static("Not responding"),
            ui_static(
                "It did not answer when asked to close. You can keep waiting for it; SeedDesk cannot end this program for you.",
            ),
            vec![Wait],
        ),
        WindowRecoveryPhase::Ending => (
            ui_static("Ending the program"),
            ui_static("SeedDesk asked the system to end it."),
            Vec::new(),
        ),
        WindowRecoveryPhase::Refused { reason } => (
            ui_static("Could not end the program"),
            reason_text(*reason),
            vec![Retry],
        ),
        WindowRecoveryPhase::Checking { .. } if shown => (
            ui_static("Waiting for an answer"),
            ui_static("SeedDesk is waiting for the program to answer."),
            Vec::new(),
        ),
        WindowRecoveryPhase::Responded if shown => (
            ui_static("Responding again"),
            ui_static(
                "It answered. If it has unsaved work, it may ask about it in its own window.",
            ),
            Vec::new(),
        ),
        WindowRecoveryPhase::Unavailable { reason } => (
            ui_static("Could not check the program"),
            reason_text(*reason),
            vec![Retry],
        ),
        _ => return None,
    })
}

fn control_label(control: WindowRecoveryControl) -> &'static str {
    match control {
        WindowRecoveryControl::Wait => ui_static("Wait"),
        WindowRecoveryControl::ForceQuit => ui_static("Force quit"),
        WindowRecoveryControl::Retry => ui_static("Retry"),
        WindowRecoveryControl::Dismiss => ui_static("Dismiss"),
    }
}

fn window_in_view(state: &DesktopState, window: u64) -> bool {
    let generation = generation_state(state);
    generation
        .desktops
        .windows
        .get(&window)
        .is_none_or(|membership| {
            !membership.minimized && membership.on_desktop(generation.desktop_shown_for(window))
        })
}

pub(super) fn window_recovery_cards(state: &DesktopState) -> Vec<WindowRecoveryCard> {
    let generation = generation_state(state);
    let recoveries = &generation.window_recovery.windows;
    let now = seeddesk_core::clock::behaviour();
    RECOVERY_VIEWS.with(|views| {
        let mut views = views.borrow_mut();
        let live = recoveries
            .iter()
            .map(|recovery| (recovery.window, recovery.client_connection, recovery.token))
            .collect::<BTreeSet<_>>();
        views.shown.retain(|episode| live.contains(episode));
        views.dismissed.retain(|episode| live.contains(episode));
        let current = recoveries
            .iter()
            .map(|recovery| {
                (
                    (recovery.window, recovery.client_connection, recovery.token),
                    phase_kind(&recovery.phase),
                    recovery.force_quit_available,
                )
            })
            .collect::<BTreeSet<_>>();
        views.appeared.retain(|mark, _| current.contains(mark));
        if generation.locked() || recoveries.is_empty() {
            views.appeared.clear();
            views.moved.clear();
            return Vec::new();
        }
        let outputs = shell_outputs(state);
        let mut cards = Vec::new();
        let mut visible = BTreeSet::new();
        for recovery in recoveries {
            let episode = (recovery.window, recovery.client_connection, recovery.token);
            if views.dismissed.contains(&episode) || !window_in_view(state, recovery.window) {
                continue;
            }
            let Some(window) = state.windows.iter().find(|window| {
                window.id == recovery.window
                    && window.mapped
                    && window.client_connection == recovery.client_connection
            }) else {
                continue;
            };
            let Some((heading, note, controls)) =
                card_words(recovery, views.shown.contains(&episode))
            else {
                continue;
            };
            let center = Point {
                x: f64::from(window.rectangle.x) + f64::from(window.rectangle.width) / 2.0,
                y: f64::from(window.rectangle.y) + f64::from(window.rectangle.height) / 2.0,
            };
            let Some((output, shell)) = outputs
                .iter()
                .enumerate()
                .find(|(_, output)| output.rectangle.contains(center))
                .or_else(|| outputs.iter().enumerate().next())
            else {
                continue;
            };
            views.shown.insert(episode);
            let mark = (
                episode,
                phase_kind(&recovery.phase),
                recovery.force_quit_available,
            );
            visible.insert(mark);
            let appeared = *views.appeared.entry(mark).or_insert(now);
            let area = work_area(*shell);
            // Panels a program reserves are only a preference: the card may
            // use the rest of the output above the bar when they leave it
            // too little room.
            let bound = work_area(ShellOutput {
                reserved: ReservedEdges::default(),
                ..*shell
            });
            let caption = {
                if window.title.trim().is_empty() {
                    window_label(window).to_string()
                } else {
                    window.title.clone()
                }
            };
            let mut card = lay_out_card(
                output,
                episode,
                window.rectangle,
                (area, bound),
                heading,
                &caption,
                note,
                &controls,
                !matches!(recovery.phase, WindowRecoveryPhase::Ending),
            );
            let appearing =
                WINDOW_RECOVERY_SETTLE.saturating_sub(now.saturating_duration_since(appeared));
            let guard = views.moved.entry(episode).or_default();
            guard.expire(now);
            guard.observe(
                (caption, area, bound),
                card.controls().collect::<Vec<_>>(),
                now,
            );
            card.unsettled = card
                .controls()
                .map(|(control, _)| control)
                .filter(|control| !appearing.is_zero() || !guard.enabled(control, now))
                .collect();
            card.settled = card.unsettled.is_empty();
            card.settle_remaining = (!card.settled)
                .then(|| {
                    (!appearing.is_zero())
                        .then_some(appearing)
                        .into_iter()
                        .chain(guard.wait(now).filter(|wait| !wait.is_zero()))
                        .min()
                })
                .flatten();
            cards.push(card);
        }
        // Hidden cards and earlier phases cannot donate an elapsed settling
        // interval to controls that appear again later.
        views.appeared.retain(|mark, _| visible.contains(mark));
        views
            .moved
            .retain(|episode, _| visible.iter().any(|(shown, _, _)| shown == episode));
        cards
    })
}

/// Only the deadline at which a visible control becomes usable needs a wake.
pub(super) fn schedule_window_recovery_view_wake(state: &mut DesktopState) {
    if let Some(wait) = window_recovery_cards(state)
        .iter()
        .filter_map(|card| card.settle_remaining)
        .min()
    {
        request_wake(state, wait.as_micros().min(u128::from(u64::MAX)) as u64);
    }
}

fn span_with_room(spans: &[(i32, i32)], size: i32) -> Option<(i32, i32)> {
    spans
        .iter()
        .copied()
        .find(|(start, end)| end - start >= size)
}

/// Lays one card out over its window. The controls are measured first and the
/// panel is never narrower or shorter than they need, so Dismiss and every
/// action stand inside it. The work area, with a margin and then without, is
/// where the card prefers to stand; the output above its bar is the bound it
/// falls back to when panels leave the work area too little room.
#[allow(clippy::too_many_arguments)] // One card's words, place and controls.
fn lay_out_card(
    output: usize,
    (window, connection, token): Episode,
    target: Rect,
    (area, bound): (Rect, Rect),
    heading: &'static str,
    caption: &str,
    note: &str,
    controls: &[WindowRecoveryControl],
    dismissable: bool,
) -> WindowRecoveryCard {
    let padding = NOTIFICATION_PADDING;
    let margin = WINDOW_RECOVERY_MARGIN;
    let control_widths = controls
        .iter()
        .map(|control| text_width(detail_font(), control_label(*control)) + padding * 2)
        .collect::<Vec<_>>();
    let gaps = i32::try_from(control_widths.len().saturating_sub(1)).unwrap_or(0);
    let row = control_widths.iter().sum::<i32>() + gaps * NOTIFICATION_ACTION_GAP;
    // The heading keeps at least a sliver beside Dismiss.
    let content_width =
        padding * 2 + row.max(NOTIFICATION_CLOSE_SIZE + NOTIFICATION_ACTION_GAP + 1);
    let (width, x) = match span_with_room(
        &[
            (area.x + margin, area.right() - margin),
            (area.x, area.right()),
            (bound.x + margin, bound.right() - margin),
            (bound.x, bound.right()),
        ],
        content_width,
    ) {
        Some((start, end)) => {
            let width = WINDOW_RECOVERY_WIDTH
                .min(target.width.max(WINDOW_RECOVERY_WIDTH / 2))
                .max(content_width)
                .min(end - start);
            (
                width,
                (target.x + (target.width - width) / 2).clamp(start, end - width),
            )
        }
        // An output narrower than the controls themselves: keep them whole
        // and in the panel, starting at the output's edge.
        None => (content_width, bound.x),
    };
    let inner = width - padding * 2;
    let heading_width = inner - NOTIFICATION_CLOSE_SIZE - NOTIFICATION_ACTION_GAP;
    let spoken_caption = caption.to_owned();
    let spoken_note = note.to_owned();
    let buttons_height = if controls.is_empty() {
        0
    } else {
        NOTIFICATION_ACTION_GAP + NOTIFICATION_ACTION_HEIGHT
    };
    // Fit the explanation and actions first. A long window title receives
    // only the remaining rows and uses the existing visible cut mark.
    let fixed_height = (padding * 2 + heading_font().line_height + 4 + 6 + buttons_height)
        .max(padding * 2 + NOTIFICATION_CLOSE_SIZE + buttons_height);
    let (top, bottom) = span_with_room(
        &[(area.y, area.bottom()), (bound.y, bound.bottom())],
        fixed_height,
    )
    .unwrap_or((bound.y, bound.y + fixed_height));
    let room = bottom - top - fixed_height;
    let note_lines =
        usize::try_from((room - body_font().line_height).max(0) / detail_font().line_height.max(1))
            .unwrap_or(0);
    let note = wrapped_words(detail_font(), note, inner, note_lines);
    let note_height = i32::try_from(note.len()).unwrap_or(0) * detail_font().line_height;
    let caption_lines =
        usize::try_from((room - note_height).max(0) / body_font().line_height.max(1)).unwrap_or(0);
    let caption = wrapped_text(body_font(), caption, inner, caption_lines);
    let text_height = heading_font().line_height
        + 4
        + i32::try_from(caption.len()).unwrap_or(0) * body_font().line_height
        + 6
        + i32::try_from(note.len()).unwrap_or(0) * detail_font().line_height;
    let height = (padding * 2 + text_height + buttons_height)
        .min(bottom - top)
        .max(fixed_height);
    let panel = Rect {
        x,
        y: (target.y + margin).clamp(top, (bottom - height).max(top)),
        width,
        height,
    };
    let text = Rect {
        x: panel.x + padding,
        y: panel.y + padding,
        width: heading_width,
        height: text_height.min(height - padding * 2 - buttons_height),
    };
    let dismiss = dismissable.then(|| Rect {
        x: panel.right() - padding - NOTIFICATION_CLOSE_SIZE,
        y: panel.y + padding,
        width: NOTIFICATION_CLOSE_SIZE,
        height: NOTIFICATION_CLOSE_SIZE,
    });
    let mut right = panel.right() - padding;
    let mut buttons = Vec::new();
    for (control, width) in controls.iter().zip(&control_widths).rev() {
        right -= width;
        buttons.push((
            *control,
            Rect {
                x: right,
                y: panel.bottom() - padding - NOTIFICATION_ACTION_HEIGHT,
                width: *width,
                height: NOTIFICATION_ACTION_HEIGHT,
            },
        ));
        right -= NOTIFICATION_ACTION_GAP;
    }
    buttons.reverse();
    WindowRecoveryCard {
        output,
        window,
        connection,
        token,
        panel,
        text,
        heading,
        caption,
        note,
        spoken_caption,
        spoken_note,
        buttons,
        dismiss,
        settled: true,
        unsettled: Vec::new(),
        settle_remaining: None,
    }
}

pub(super) fn window_recovery_card_at(state: &DesktopState) -> Option<WindowRecoveryCard> {
    window_recovery_cards(state)
        .into_iter()
        .rev()
        .find(|card| card.panel.contains(state.pointer))
}

pub(super) fn window_recovery_press_at(state: &DesktopState) -> Option<WindowRecoveryPress> {
    let card = window_recovery_card_at(state)?;
    let (control, rectangle) = card
        .control_at(state.pointer)
        .filter(|(control, _)| card.ready(*control))?;
    Some(WindowRecoveryPress {
        window: card.window,
        connection: card.connection,
        token: card.token,
        control,
        rectangle,
    })
}

/// Dispatches a card control release only if the original episode still offers that ready control
/// at the pressed rectangle; recovery handlers re-verify the live window and connection.
pub(super) fn dispatch_window_recovery_press(
    state: &mut DesktopState,
    press: WindowRecoveryPress,
) -> DesktopAction {
    let episode = (press.window, press.connection, press.token);
    let current = window_recovery_cards(state).iter().any(|card| {
        (card.window, card.connection, card.token) == episode
            && card.ready(press.control)
            && card
                .controls()
                .any(|offered| offered == (press.control, press.rectangle))
    });
    if !current {
        return DesktopAction::None;
    }
    match press.control {
        WindowRecoveryControl::Dismiss => {
            RECOVERY_VIEWS.with(|views| views.borrow_mut().dismissed.insert(episode));
            DesktopAction::None
        }
        WindowRecoveryControl::Wait => wait_for_window(state, press.window, press.connection),
        WindowRecoveryControl::ForceQuit => {
            force_quit_unresponsive_window(state, press.window, press.connection)
        }
        WindowRecoveryControl::Retry => {
            retry_window_recovery(state, press.window, press.connection)
        }
    }
}

/// A press on a card that is not on one of its controls lands on nothing,
/// never on the window beneath.
pub(super) fn window_recovery_takes_press(state: &DesktopState) -> bool {
    window_recovery_card_at(state).is_some()
}

pub(super) fn push_window_recovery_cards(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    detail: SceneDetail,
) {
    let theme = shell_theme();
    let pointer = state.pointer;
    for card in window_recovery_cards(state) {
        let grid = OutputGrid::of(state, card.output);
        skin::popup(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &theme,
            area(card.panel),
            &panel_look(),
        );
        if let Some(dismiss) = card.dismiss {
            skin::button(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(dismiss),
                &hover_look(panel_control_hover_rgba()),
                skin::State::REST
                    .disabled(!card.ready(WindowRecoveryControl::Dismiss))
                    .hovered(
                        card.ready(WindowRecoveryControl::Dismiss) && dismiss.contains(pointer),
                    ),
            );
        }
        for (control, rectangle) in &card.buttons {
            skin::button(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(*rectangle),
                &panel_button_look(),
                skin::State::REST
                    .disabled(!card.ready(*control))
                    .hovered(card.ready(*control) && rectangle.contains(pointer)),
            );
        }
        if !detail.draws_controls() {
            continue;
        }
        if let Some(dismiss) = card.dismiss {
            push_title_mark(elements, grid, dismiss, TitleMark::Close, tray_icon_rgba());
        }
        let text_from = elements.len();
        let mut y = card.text.y;
        push_text(
            elements,
            grid,
            heading_font(),
            &fitted_text(heading_font(), card.heading, card.text.width),
            card.text.x,
            y,
            text_rgba(),
        );
        y += heading_font().line_height + 4;
        for line in &card.caption {
            push_text(
                elements,
                grid,
                body_font(),
                line,
                card.text.x,
                y,
                text_rgba(),
            );
            y += body_font().line_height;
        }
        y += 6;
        for line in &card.note {
            push_text(
                elements,
                grid,
                detail_font(),
                line,
                card.text.x,
                y,
                notification_detail_rgba(),
            );
            y += detail_font().line_height;
        }
        clip_elements_from(
            elements,
            text_from,
            &[Rect {
                width: (card.panel.width - NOTIFICATION_PADDING * 2).max(0),
                ..card.text
            }],
        );
        for (control, rectangle) in &card.buttons {
            let label = control_label(*control);
            push_text(
                elements,
                grid,
                detail_font(),
                label,
                rectangle.x + (rectangle.width - text_width(detail_font(), label)) / 2,
                rectangle.y + (rectangle.height - detail_font().line_height) / 2,
                if card.ready(*control) {
                    text_rgba()
                } else {
                    panel_disabled_rgba()
                },
            );
        }
    }
}

/// The shell's inspection nodes for the card under the pointer. The window's
/// title is the person's content, so the nodes name the kind of control and
/// the reader facts add the words.
pub(super) fn window_recovery_nodes(state: &DesktopState) -> Option<Vec<WidgetNode>> {
    let card = window_recovery_card_at(state)?;
    let pointer = state.pointer;
    let node = |label: &str, role: &str, interactive: bool, rectangle: Rect| {
        widget_node(
            label.to_owned(),
            role,
            interactive,
            rectangle,
            vec![WINDOW_RECOVERY_DRAW.source(), widget_source!(HitTest)],
        )
    };
    let mut nodes = vec![node(card.heading, "panel", false, card.panel)];
    if let Some((control, rectangle)) = card.control_at(pointer) {
        nodes.push(node(
            control_label(control),
            "button",
            card.ready(control),
            rectangle,
        ));
    } else if card.text.contains(pointer) {
        nodes.push(node(
            ui_static("Recovery message"),
            "label",
            false,
            card.text,
        ));
    }
    Some(nodes)
}

pub(super) fn window_recovery_reader_facts(
    state: &DesktopState,
    region: &WidgetRegion,
    role: &str,
) -> Option<String> {
    if role != "label" {
        return None;
    }
    window_recovery_cards(state)
        .into_iter()
        .find(|card| *region == WidgetRegion::logical(card.text))
        .map(|card| card.spoken())
}

#[cfg(test)]
#[path = "window_recovery_view_tests.rs"]
mod tests;

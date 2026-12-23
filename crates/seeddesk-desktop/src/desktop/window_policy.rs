use super::*;
use seeddesk_ui::appearance::theme::layout::{Side, TitleAlign, TitleBarLayout, TitleButton};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum TitleControl {
    Minimize,
    Maximize,
    Close,
}

/// The controls in the order they stand, left to right.
pub(super) const TITLE_CONTROLS: [TitleControl; 3] = [
    TitleControl::Minimize,
    TitleControl::Maximize,
    TitleControl::Close,
];

/// Glyph drawn for a title control; the middle button toggles between Maximize and Restore, showing
/// the action the next press will take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum TitleMark {
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl TitleControl {
    pub(super) const fn mark(self, maximized: bool) -> TitleMark {
        match self {
            Self::Minimize => TitleMark::Minimize,
            Self::Maximize if maximized => TitleMark::Restore,
            Self::Maximize => TitleMark::Maximize,
            Self::Close => TitleMark::Close,
        }
    }
}

impl TitleMark {
    /// What a control showing this mark is called. The name is taken from the
    /// mark rather than from the control, so what an inspector reports and what
    /// the middle control is about to do can never disagree.
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Minimize => "Minimize",
            Self::Maximize => "Maximize",
            Self::Restore => "Restore",
            Self::Close => "Close",
        }
    }
}

/// Server-side title bar frame for `window`, omitting fullscreen, client-decorated, and undersized
/// windows. Depends solely on `window` so a shrinking window never gets a frame larger than itself
/// (which [`validate_migration`] rejects).
pub(super) fn window_frame(window: &DesktopWindow) -> WindowFrame {
    if window.presentation.fullscreen
        || window.decoration != WindowDecoration::Server
        || window.rectangle.height < title_bar_height() + title_bar_min_client_height()
    {
        return WindowFrame::NONE;
    }
    WindowFrame::top(title_bar_height())
}

/// Run at scene composition rather than state ingress so reported and drawn frames never lag by one
/// request.
pub(super) fn settle_window_frames(state: &mut DesktopState) {
    let dropdown = dropdown_window(state);
    for index in 0..state.windows.len() {
        // The drop-down terminal wears no title bar: its key is what moves it
        // and puts it away. The camera inset wears none either: it is a
        // picture carried by itself, and a bar would be recorded with it.
        let window = &state.windows[index];
        let frame = if dropdown == Some(window.id) || is_camera_inset(state, window.id) {
            WindowFrame::NONE
        } else if window.decoration != WindowDecoration::Server
            && !window.presentation.fullscreen
            && window.rectangle.height >= title_bar_height() + title_bar_min_client_height()
            && generation_state(state)
                .tab_groups
                .iter()
                .any(|group| group.windows.contains(&window.id))
        {
            // A grouped window whose client draws its own title bar still
            // wears the strip its tabs stand on.
            WindowFrame::top(title_bar_height())
        } else {
            window_frame(window)
        };
        if state.windows[index].presentation.frame != frame {
            state.windows[index].presentation.frame = frame;
        }
    }
}

/// Assigns desktop-owned pointer input to shown camera insets (handling drags without a global
/// pointer hold) and settling file-question windows (blocking client press, scroll, touch, and pen
/// until ready).
pub(super) fn settle_window_pointer_input(state: &mut DesktopState) {
    let settling = settling_question_window_ids(state);
    for index in 0..state.windows.len() {
        let window = &state.windows[index];
        let pointer_input = if settling.contains(&window.id)
            || (window.presentation.shown && is_camera_inset(state, window.id))
        {
            WindowPointerInput::Desktop
        } else {
            WindowPointerInput::Application
        };
        if state.windows[index].presentation.pointer_input != pointer_input {
            state.windows[index].presentation.pointer_input = pointer_input;
        }
    }
}

pub(super) fn window_title_bar(window: &DesktopWindow) -> Option<Rect> {
    let height = window.presentation.frame.top;
    (height > 0).then_some(Rect {
        height,
        ..window.rectangle
    })
}

/// How the active theme arranges a title bar ([`TitleBarLayout`]); Original's on a surface held to
/// SeedDesk's own appearance, as everything else measured here is.
pub(super) fn title_bar_layout() -> TitleBarLayout {
    seeddesk_ui::appearance::theme::with(|theme| theme.layout.title_bar)
}

impl TitleControl {
    const fn of(button: TitleButton) -> Self {
        match button {
            TitleButton::Minimise => Self::Minimize,
            TitleButton::Maximise => Self::Maximize,
            TitleButton::Close => Self::Close,
        }
    }
}

/// Computes left-to-right boxes for the three title controls, in the order and at the end of the
/// bar the theme's layout names; none if the bar cannot fit them beside a title (their actions
/// remain on the window menu, so the title takes priority). Painting, hit-testing, hover and the
/// inventory all take the boxes from here.
pub(super) fn title_controls(bar: Rect) -> Vec<(TitleControl, Rect)> {
    let row = title_button_width() * i32::try_from(TITLE_CONTROLS.len()).expect("three fits i32");
    if bar.width < row + title_bar_padding() * 2 {
        return Vec::new();
    }
    let layout = title_bar_layout();
    let mut x = match layout.buttons_side {
        Side::Left => bar.x,
        Side::Right => bar.right() - row,
    };
    layout
        .button_order
        .iter()
        .map(|button| {
            let rectangle = Rect {
                x,
                width: title_button_width(),
                ..bar
            };
            x += title_button_width();
            (TitleControl::of(*button), rectangle)
        })
        .collect()
}

/// The bar beside its buttons: all of it but the run of `controls`, with no padding taken off. What
/// a title bar's skin draws its art in.
fn title_bar_clear(bar: Rect, controls: &[(TitleControl, Rect)]) -> Rect {
    let Some(start) = controls.iter().map(|(_, rectangle)| rectangle.x).min() else {
        return bar;
    };
    let end = controls
        .iter()
        .map(|(_, rectangle)| rectangle.right())
        .max()
        .unwrap_or(start);
    if start <= bar.x {
        Rect {
            x: end,
            width: bar.right() - end,
            ..bar
        }
    } else {
        Rect {
            width: start - bar.x,
            ..bar
        }
    }
}

pub(super) fn title_bar_label(bar: Rect, controls: &[(TitleControl, Rect)]) -> Option<Rect> {
    let clear = title_bar_clear(bar, controls);
    let x = clear.x + title_bar_padding();
    let right = clear.right() - title_bar_padding();
    (right > x).then_some(Rect {
        x,
        width: right - x,
        ..bar
    })
}

/// The room `kept` logical pixels wide a title bar's art keeps clear of the name, at the end of the
/// bar beside the buttons or at the other one, as the layout says. Measured from the buttons or the
/// bar's end, as the skin draws it, where the name stops a padding short of it.
#[cfg(test)]
pub(super) fn title_art_room(
    bar: Rect,
    controls: &[(TitleControl, Rect)],
    kept: i32,
) -> Option<Rect> {
    let clear = title_bar_clear(bar, controls);
    let width = kept.min(clear.width);
    (width > 0).then(|| Rect {
        x: if title_bar_layout().art_at_left() {
            clear.x
        } else {
            clear.right() - width
        },
        width,
        ..clear
    })
}

/// The name's strip less the art's room (`kept` wide): what the window's name and a chat badge
/// share.
pub(super) fn title_name_strip(
    bar: Rect,
    controls: &[(TitleControl, Rect)],
    kept: i32,
) -> Option<Rect> {
    let label = title_bar_label(bar, controls)?;
    let kept = kept.max(0);
    let strip = if title_bar_layout().art_at_left() {
        Rect {
            x: label.x + kept,
            width: label.width - kept,
            ..label
        }
    } else {
        Rect {
            width: label.width - kept,
            ..label
        }
    };
    (strip.width > 0).then_some(strip)
}

/// The part of the name's strip the window's name is written in, leaving the chat badge `badge`
/// wide (its gap included) its end: the right one, or the left one for a name set to the right.
pub(super) fn title_text_room(strip: Rect, badge: i32, align: TitleAlign) -> Option<Rect> {
    let badge = badge.max(0);
    let room = if align == TitleAlign::Right {
        Rect {
            x: strip.x + badge,
            width: strip.width - badge,
            ..strip
        }
    } else {
        Rect {
            width: strip.width - badge,
            ..strip
        }
    };
    (room.width > 0).then_some(room)
}

/// Where a name `advance` wide starts in `room`: at its left or right end, or over the middle of the
/// whole bar as far as it stays inside the room.
pub(super) fn title_text_x(bar: Rect, room: Rect, advance: i32, align: TitleAlign) -> i32 {
    let last = (room.right() - advance).max(room.x);
    match align {
        TitleAlign::Left => room.x,
        TitleAlign::Right => last,
        TitleAlign::Center => (bar.x + (bar.width - advance) / 2).clamp(room.x, last),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WindowBadge {
    pub(super) rectangle: Rect,
    pub(super) dot: Rect,
    pub(super) text: String,
    pub(super) tint: u8,
}

/// Builds a chat-controlled window's `"Chat: <title>"` badge capped at half the label strip so the
/// window title stays visible; returns `None` while locked or authenticating so chat titles never
/// leak on the lock screen.
pub(super) fn window_badge(state: &DesktopState, window: &DesktopWindow) -> Option<WindowBadge> {
    let generation = generation_state(state);
    if generation.locked() || generation.authentication.is_some() {
        return None;
    }
    let input = state
        .remote_input
        .iter()
        .find(|input| input.window == window.id && !input.label.is_empty())?;
    let bar = window_title_bar(window)?;
    let controls = if window.decoration == WindowDecoration::Server {
        title_controls(bar)
    } else {
        Vec::new()
    };
    let kept = if window.decoration == WindowDecoration::Server {
        seeddesk_ui::appearance::skin::title_art_width(&shell_theme(), &title_bar_look(), bar.width)
    } else {
        0
    };
    let strip = title_name_strip(bar, &controls, kept)?;
    let font = body_font();
    let padding = title_bar_padding();
    let dot_size = (font.line_height / 2).max(4);
    let height = (font.line_height + padding).min(bar.height - 2).max(1);
    let room = strip.width / 2 - dot_size - padding * 3;
    let text = fitted_text(font, &format!("Chat: {}", input.label), room);
    if text.is_empty() {
        return None;
    }
    let width = dot_size + padding * 3 + text_width(font, &text);
    // It stands at the end of the strip the name is not set from.
    let rectangle = Rect {
        x: if title_bar_layout().title_align == TitleAlign::Right {
            strip.x
        } else {
            strip.right() - width
        },
        y: bar.y + (bar.height - height) / 2,
        width,
        height,
    };
    Some(WindowBadge {
        dot: Rect {
            x: rectangle.x + padding,
            y: rectangle.y + (height - dot_size) / 2,
            width: dot_size,
            height: dot_size,
        },
        rectangle,
        text,
        tint: input.tint,
    })
}

pub(super) fn window_badge_at(state: &DesktopState) -> Option<u64> {
    let (window, None) = title_bar_at(state)? else {
        return None;
    };
    let record = state.windows.iter().find(|record| record.id == window)?;
    window_badge(state, record)
        .filter(|badge| badge.rectangle.contains(state.pointer))
        .map(|_| window)
}

/// Handles a badge press with a broker-counted action that focuses the controlling Mutator (or
/// launches one if closed, since grants outlive it, without starting a second Mutator if one is
/// already launching).
pub(super) fn press_window_badge(state: &mut DesktopState, window: u64) -> DesktopAction {
    let press = DesktopAction::PressWindowBadge { window };
    if let Some(mutator) = state
        .windows
        .iter()
        .find(|record| record.application_id.as_deref() == Some(MUTATOR_APPLICATION_ID))
        .map(|record| record.id)
    {
        reach_window_desktop(state, mutator);
        activate_window(state, mutator);
        return press;
    }
    if launch_is_awaited(state, MUTATOR_APPLICATION_ID) {
        return press;
    }
    let Some((output, application)) = shell_outputs(state)
        .into_iter()
        .find(|output| output.rectangle.contains(state.pointer))
        .zip(own_application(MUTATOR_APPLICATION_ID))
    else {
        return press;
    };
    let launch = launch_registered_application(
        application.application_id,
        centered_in_work_area(output, application.width, application.height),
    );
    if launch == DesktopAction::None {
        return press;
    }
    // Counted first, so the Mutator that starts finds the press waiting.
    DesktopAction::Batch {
        actions: vec![press, launch],
    }
}

pub(super) const TITLE_BAR_HIT_TEST: WidgetSite = widget_site!(HitTest);

/// Hit-tests the topmost window's title bar (matching scene occlusion); [`active_resize_zone`]
/// outranks overlapping control edge/corner pixels so the shown resize cursor matches click
/// behavior (maximized windows have no resize band, keeping the close corner clickable).
pub(super) fn title_bar_at(state: &DesktopState) -> Option<(u64, Option<TitleControl>)> {
    // A frame standing in for a window that is on its way covers the bars
    // under it exactly as that window will.
    if launch_placeholder_at(state).is_some() {
        return None;
    }
    let window = state.windows.iter().rev().find(|window| {
        window.mapped && window.presentation.shown && window.rectangle.contains(state.pointer)
    })?;
    let bar = window_title_bar(window).filter(|bar| bar.contains(state.pointer))?;
    let control = title_controls(bar)
        .into_iter()
        .find(|(_, box_rectangle)| box_rectangle.contains(state.pointer))
        .map(|(control, _)| control)
        .filter(|_| resize_zone_at(state).is_none());
    Some((window.id, control))
}

/// Shell scene layers render above all windows, so occluded title-bar spans must be clipped here.
pub(super) fn title_bar_spans(state: &DesktopState, index: usize, bar: Rect) -> Vec<Rect> {
    let mut spans = vec![bar];
    for above in state
        .windows
        .iter()
        .skip(index + 1)
        .filter(|window| window.mapped && window.presentation.shown)
    {
        spans = spans
            .iter()
            .flat_map(|span| subtract_rectangle(*span, above.rectangle))
            .collect();
        if spans.is_empty() {
            break;
        }
    }
    spans
}

/// Must match the broker's render-scale output selection (center, else largest overlap, else
/// first).
pub(super) fn window_work_area(state: &DesktopState, rectangle: Rect) -> Option<Rect> {
    window_screen(state, rectangle).map(work_area)
}

/// Selects the full output for `rectangle` using the same output choice rule as
/// [`window_work_area`], giving fullscreen windows the entire screen including the bar strip.
pub(super) fn window_screen(state: &DesktopState, rectangle: Rect) -> Option<ShellOutput> {
    let outputs = shell_outputs(state);
    let middle = rectangle_middle(rectangle);
    outputs
        .iter()
        .copied()
        .find(|output| output.rectangle.contains(middle))
        .or_else(|| {
            outputs
                .iter()
                .copied()
                .filter(|output| covered_area(rectangle, output.rectangle) > 0)
                .max_by_key(|output| covered_area(rectangle, output.rectangle))
        })
        .or_else(|| outputs.first().copied())
}

pub(super) use seeddesk_window_policy::placement::*;
pub(super) fn work_areas(state: &DesktopState) -> Vec<Rect> {
    shell_outputs(state).into_iter().map(work_area).collect()
}

/// The desktop whose dividers a window is arranged against: the one it
/// belongs to. A window shown on every desktop still has a home desktop, so
/// switching away does not measure it against another desktop's dividers.
pub(super) fn window_desktop(state: &DesktopState, window: u64) -> usize {
    let generation = generation_state(state);
    generation
        .desktops
        .windows
        .get(&window)
        .map_or(usize::from(generation.desktops.active), |membership| {
            usize::from(membership.desktop)
        })
}

pub(super) fn divided_area(state: &DesktopState, desktop: usize, area: Rect) -> DividedArea {
    let even = DividedArea::even(area);
    generation_state(state)
        .dividers
        .iter()
        .find(|dividers| usize::from(dividers.desktop) == desktop && dividers.area == area)
        .map_or(even, |dividers| DividedArea {
            area,
            column: dividers.column.unwrap_or(even.column),
            row: dividers.row.unwrap_or(even.row),
        })
}

pub(super) fn divided_areas(state: &DesktopState, desktop: usize) -> Vec<DividedArea> {
    work_areas(state)
        .into_iter()
        .map(|area| divided_area(state, desktop, area))
        .collect()
}

pub(super) fn window_arrangement_of(
    state: &DesktopState,
    window: u64,
    rectangle: Rect,
) -> Option<(Rect, WindowSlot)> {
    window_arrangement(
        &divided_areas(state, window_desktop(state, window)),
        rectangle,
    )
}

/// Keyboard-arranges the focused window along a reversible ladder (fullscreen, maximized, top
/// quarter, half, bottom quarter, free, minimized) and horizontal halves/outputs (Shift carries
/// across outputs as-is); every step is reversible so Super+Down always exits fullscreen even if an
/// app hides its controls.
pub(super) fn arrange_focused_window(
    state: &mut DesktopState,
    direction: ArrowDirection,
    carry: bool,
) {
    let Some(target) = state.focused_window else {
        return;
    };
    let generation = generation_state(state);
    // A curtained desktop arranges nothing, and a window the pointer is
    // carrying or sizing is being placed by that grab until it ends.
    if generation.locked()
        || generation.drag.is_some_and(|drag| drag.window == target)
        || generation
            .pending_drag
            .is_some_and(|drag| drag.window == target)
        || generation
            .resize
            .is_some_and(|resize| resize.window == target)
        || !window_is_shown(state, target)
    {
        return;
    }
    let Some(index) = state.windows.iter().position(|window| window.id == target) else {
        return;
    };
    let rectangle = state.windows[index].rectangle;
    // A window whose client was told it is maximized fills its work area,
    // whatever slot the rectangle on its own would read as.
    let arrangement = if state.windows[index].presentation.maximized {
        window_work_area(state, rectangle).map(|area| (area, WindowSlot::MAXIMIZED))
    } else {
        window_arrangement_of(state, target, rectangle)
    };
    let outcome = if state.windows[index].presentation.fullscreen {
        // Only Down exits fullscreen; other directional keys keep it (moving outputs instead) so
        // fullscreen apps stay fullscreen intentionally without stranding games that lack a visible
        // exit.
        fullscreen_arrangement(&placement_outputs(state), rectangle, direction, carry)
    } else if carry {
        carried_arrangement(state, rectangle, arrangement, direction)
    } else {
        stepped_arrangement(state, rectangle, arrangement, direction)
    };
    match outcome {
        Arrangement::Fill(area, slot) => place_window_in_slot(state, target, area, slot),
        Arrangement::Fullscreen => fullscreen_window(state, target),
        Arrangement::Unfullscreen => unfullscreen_window(state, target),
        Arrangement::TakeScreen(screen) => move_fullscreen_window(state, target, screen),
        Arrangement::Carry(rectangle) => state.windows[index].rectangle = rectangle,
        Arrangement::Release => release_window(state, target),
        Arrangement::Minimize => minimize_window(state, target),
        Arrangement::Stay => {}
    }
    // The window a key just arranged is the one being worked on, so it comes to
    // the front. A window the key put away is not on screen to raise.
    focus_and_raise(state, target);
}

/// Moves a fullscreen window to `screen` and updates its saved restore/tile state to `screen` as
/// well, so leaving fullscreen later never jumps back to the original output.
fn move_fullscreen_window(state: &mut DesktopState, target: u64, screen: OutputArea) {
    let Some(index) = state.windows.iter().position(|window| window.id == target) else {
        return;
    };
    leave_tile_while_fullscreen(state, target);
    let home = generation_state(state).restored.get(&target).copied();
    if let Some(home) = home {
        if let Some(area) = window_work_area(state, home).filter(|area| *area != screen.work) {
            update_generation_state(state, |generation| {
                generation
                    .restored
                    .insert(target, carried_rectangle(home, area, screen.work));
            });
        }
    }
    state.windows[index].rectangle = screen.screen;
}

pub(super) fn stepped_arrangement(
    state: &DesktopState,
    rectangle: Rect,
    arrangement: Option<(Rect, WindowSlot)>,
    direction: ArrowDirection,
) -> Arrangement {
    seeddesk_window_policy::placement::stepped_arrangement(
        &placement_outputs(state),
        rectangle,
        arrangement,
        direction,
    )
}

pub(super) fn carried_arrangement(
    state: &DesktopState,
    rectangle: Rect,
    arrangement: Option<(Rect, WindowSlot)>,
    direction: ArrowDirection,
) -> Arrangement {
    seeddesk_window_policy::placement::carried_arrangement(
        &placement_outputs(state),
        rectangle,
        arrangement,
        direction,
    )
}

fn placement_outputs(state: &DesktopState) -> Vec<seeddesk_window_policy::placement::OutputArea> {
    shell_outputs(state)
        .into_iter()
        .map(|output| seeddesk_window_policy::placement::OutputArea {
            screen: output.rectangle,
            work: work_area(output),
        })
        .collect()
}

//! Shell skin looks built from theme shell palette, shape, and elevation accessors (Original stays
//! square with no shadows).
//! Surfaces drawing raw boxes, outlines, or dims outside these skins bypass theming.

use super::*;
use seeddesk_ui::appearance::skin::{self, Area, Corners, Family, Glow, Look};
use seeddesk_ui::appearance::theme::{self, Color, Theme};

/// Wraps a premultiplied shell RGBA accessor color as a skin Color without re-premultiplying.
pub(super) fn ink(rgba: [u8; 4]) -> Color {
    Color::from_premultiplied(rgba)
}

pub(super) fn area(rectangle: Rect) -> Area {
    Area::new(rectangle.x, rectangle.y, rectangle.width, rectangle.height)
}

pub(super) fn shell_theme() -> Arc<Theme> {
    theme::current()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rounding {
    /// Controls: buttons, fields, check boxes, the rows of a menu.
    Small,
    /// Menus, notifications, tooltips, cards and the panels a control opens.
    Medium,
    /// Dialogs and the large panels: prompts, confirmations, the switcher.
    Large,
}

pub(super) fn shell_corners(rounding: Rounding) -> Corners {
    theme::with(|theme| {
        let radius = theme.shape.shell.radius;
        Corners::themed(
            &theme.shape,
            match rounding {
                Rounding::Small => radius.small,
                Rounding::Medium => radius.medium,
                Rounding::Large => radius.large,
            },
        )
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lift {
    Panel,
    Menu,
    Popup,
    /// A window's frame: its title bar and the ring it wears while it holds
    /// the keyboard.
    Window,
}

pub(super) fn shell_glow(lift: Lift) -> Option<Glow> {
    if lift == Lift::Window && moving_chrome_gave_up_its_glow() {
        return None;
    }
    theme::with(|theme| {
        let elevation = theme.elevation.shell;
        Glow::of(match lift {
            Lift::Panel => elevation.panel,
            Lift::Menu => elevation.menu,
            Lift::Popup => elevation.popup,
            Lift::Window => elevation.window,
        })
    })
}

pub(super) fn shell_look() -> Look {
    Look::new(Family::Shell)
}

pub(super) fn edge_width() -> i32 {
    shell_shape().edge
}

pub(super) fn plate_look(face: [u8; 4], edge: [u8; 4], rounding: Rounding, lift: Lift) -> Look {
    shell_look()
        .rest(ink(face))
        .edge(edge_width(), ink(edge))
        .corners(shell_corners(rounding))
        .glow(shell_glow(lift))
}

pub(super) fn menu_look() -> Look {
    plate_look(menu_rgba(), menu_edge_rgba(), Rounding::Medium, Lift::Menu)
}

pub(super) fn panel_look() -> Look {
    plate_look(
        panel_rgba(),
        panel_edge_rgba(),
        Rounding::Large,
        Lift::Panel,
    )
}

pub(super) fn menu_row_look() -> Look {
    shell_look()
        .hover(ink(menu_hover_rgba()))
        .selected(ink(menu_hover_rgba()))
        .corners(shell_corners(Rounding::Small))
}

/// The row the Start menu stands on: lit, with its accent along the leading
/// edge.
pub(super) fn start_row_look() -> Look {
    menu_row_look().mark(ink(start_accent_rgba()))
}

/// One heading of the Start menu's rail: lit while the list is narrowed to
/// it, and lighter under the pointer.
pub(super) fn rail_look() -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .selected(ink(p.menu_hover.premultiplied()))
            .hover(ink(p.start_hover.premultiplied()))
            .corners(shell_corners(Rounding::Small))
    })
}

/// One of the Start menu's session buttons.
pub(super) fn footer_button_look() -> Look {
    shell_look()
        .rest(ink(panel_control_rgba()))
        .hover(ink(menu_hover_rgba()))
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn menu_separator_look() -> Look {
    shell_look().rest(ink(menu_separator_rgba()))
}

pub(super) fn check_box_look() -> Look {
    shell_look()
        .edge(edge_width(), ink(panel_edge_rgba()))
        .mark(ink(seed_rgba()))
        .disabled(ink(panel_disabled_rgba()))
}

pub(super) fn panel_button_look() -> Look {
    shell_look()
        .rest(ink(panel_control_rgba()))
        .hover(ink(panel_control_hover_rgba()))
        .disabled(ink(panel_inset_rgba()))
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn print_control_look(focused: bool) -> Look {
    panel_button_look().edge(
        edge_width(),
        ink(if focused {
            portal_selected_rgba()
        } else {
            panel_edge_rgba()
        }),
    )
}

/// Look for shell permission prompt buttons, kept disabled until the prompt has been visible long
/// enough to read.
pub(super) fn prompt_choice_look() -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .rest(ink(p.prompt_choice.premultiplied()))
            .disabled(ink(p.panel.premultiplied()))
            .corners(shell_corners(Rounding::Small))
    })
}

pub(super) fn bar_button_look() -> Look {
    shell_look()
        .hover(ink(button_hover_rgba()))
        .pressed(ink(button_armed_rgba()))
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn notification_look() -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        plate_look(
            p.notification.premultiplied(),
            p.notification_edge.premultiplied(),
            Rounding::Medium,
            Lift::Popup,
        )
        .selected(ink(p.notification_selected.premultiplied()))
        .attention(ink(p.status.critical.premultiplied()))
        .mark(ink(p.status.unread.premultiplied()))
    })
}

pub(super) fn tooltip_look() -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        plate_look(
            p.status_tip.premultiplied(),
            p.status_tip_edge.premultiplied(),
            Rounding::Medium,
            Lift::Popup,
        )
    })
}

pub(super) fn field_look() -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .rest(ink(p.start_field.premultiplied()))
            .edge(edge_width(), ink(p.menu_edge.premultiplied()))
            .selected(ink(p.menu_hover.premultiplied()))
            .mark(ink(p.text.premultiplied()))
            .corners(shell_corners(Rounding::Small))
    })
}

pub(super) fn rename_field_look() -> Look {
    field_look().edge(edge_width(), ink(seed_rgba()))
}

pub(super) fn scrollbar_look() -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .rest(ink(p.start_track.premultiplied()))
            .mark(ink(p.start_thumb.premultiplied()))
            .pressed(ink(p.start_thumb_held.premultiplied()))
    })
}

pub(super) fn title_bar_look() -> Look {
    shell_look()
        .rest(ink(title_bar_rgba()))
        .edge(edge_width(), ink(title_bar_edge_rgba()))
        .corners(shell_corners(Rounding::Medium).only([true, true, false, false]))
        .glow(shell_glow(Lift::Window))
}

pub(super) fn title_button_look(close: bool, mark: [u8; 4]) -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .rest(ink(p.panel.premultiplied()))
            .hover(ink(if close {
                p.status.close_hover.premultiplied()
            } else {
                p.title_button_hover.premultiplied()
            }))
            .mark(ink(mark))
    })
}

pub(super) fn bar_look() -> Look {
    shell_look()
        .rest(ink(bar_rgba()))
        .edge(edge_width(), ink(bar_edge_rgba()))
}

pub(super) fn focus_ring_look() -> Look {
    shell_look()
        .rest(ink(focus_border_rgba()))
        .glow(shell_glow(Lift::Window))
}

/// The ring round the shell's control the keyboard stands on once Super+B
/// gave the shell the keyboard.
pub(super) fn keyboard_ring_look() -> Look {
    shell_look().rest(ink(window_button_focus_edge_rgba()))
}

/// The bar a held Enter fills under the control it will press, in the
/// keyboard ring's colour.
pub(super) fn hold_bar_look() -> Look {
    shell_look().mark(ink(window_button_focus_edge_rgba()))
}

pub(super) fn veil_look(dim: [u8; 4]) -> Look {
    shell_look()
        .rest(ink(dim))
        .blur(theme::with(|theme| theme.elevation.shell.veil_blur) as f32)
}

/// The light let through the widget picker's veil over the region it would
/// name, in `wash`.
pub(super) fn picked_region_look(wash: [u8; 4]) -> Look {
    shell_look().selected(ink(wash))
}

/// The opaque sheet a locked or asking session stands on, ruled — where a
/// theme rules it — in its own rule colour.
pub(super) fn curtain_look() -> Look {
    shell_look()
        .rest(ink(curtain_rgba()))
        .mark(ink(curtain_rule_rgba()))
}

pub(super) fn capture_outline_look(color: [u8; 4]) -> Look {
    shell_look().rest(ink(color))
}

pub(super) fn outline_look(color: [u8; 4]) -> Look {
    shell_look().edge(edge_width(), ink(color))
}

pub(super) fn snap_preview_look() -> Look {
    shell_look()
        .rest(ink(window_snap_preview_rgba()))
        .edge(edge_width(), ink(window_snap_preview_edge_rgba()))
        .corners(shell_corners(Rounding::Medium))
}

pub(super) fn desktop_tile_look() -> Look {
    outline_look(desktop_hover_rgba()).corners(shell_corners(Rounding::Small))
}

pub(super) fn source_card_look(chosen: bool) -> Look {
    shell_look()
        .rest(ink(panel_control_rgba()))
        .hover(ink(panel_control_hover_rgba()))
        .selected(ink(button_armed_rgba()))
        .edge(
            edge_width(),
            ink(if chosen {
                portal_selected_rgba()
            } else {
                panel_edge_rgba()
            }),
        )
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn armed_button_look() -> Look {
    shell_look()
        .rest(ink(button_armed_rgba()))
        .hover(ink(panel_control_hover_rgba()))
        .disabled(ink(panel_control_rgba()))
        .edge(edge_width(), ink(panel_edge_rgba()))
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn stop_button_look() -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .rest(ink(p.panel_control.premultiplied()))
            .hover(ink(p.status.close_hover.premultiplied()))
            .corners(shell_corners(Rounding::Small))
    })
}

pub(super) fn hover_look(hover: [u8; 4]) -> Look {
    shell_look()
        .hover(ink(hover))
        .corners(shell_corners(Rounding::Small))
}

/// One of the bar's desktop buttons: lit while its desktop is the one shown,
/// orange while a window on it asks for attention.
pub(super) fn desktop_button_look() -> Look {
    shell_look()
        .rest(ink(desktop_button_rgba()))
        .hover(ink(button_hover_rgba()))
        .selected(ink(button_armed_rgba()))
        .attention(ink(window_attention_rgba()))
        .corners(shell_corners(Rounding::Small))
}

/// Bar window button look: resting brightness steps closed (pinned) < away < visible.
/// Highlights on open list, focus/drag, or urgency (orange), with an outline on keyboard focus.
pub(super) fn window_button_look(closed: bool, away: bool) -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .rest(ink(if closed {
                p.pinned_closed.premultiplied()
            } else if away {
                p.panel_inset.premultiplied()
            } else {
                p.panel_control.premultiplied()
            }))
            .selected(ink(if closed {
                p.pinned_closed_hover.premultiplied()
            } else {
                p.panel_control_hover.premultiplied()
            }))
            .pressed(ink(p.button_armed.premultiplied()))
            .attention(ink(p.status.attention.premultiplied()))
            .focus(
                edge_width(),
                ink(p.window_button_focus_edge.premultiplied()),
            )
            .corners(shell_corners(Rounding::Small))
    })
}

/// The line under a status mark saying how far something stands.
pub(super) fn level_look() -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .rest(ink(p.status_level_track.premultiplied()))
            .mark(ink(p.tray_icon.premultiplied()))
    })
}

pub(super) fn field_border_width() -> i32 {
    lock_field_border()
}

/// The plate a session prompt stands on: the question before shutting down,
/// and its progress.
pub(super) fn prompt_look() -> Look {
    shell_look()
        .rest(ink(panel_rgba()))
        .edge(field_border_width(), ink(panel_edge_rgba()))
        .corners(shell_corners(Rounding::Large))
        .glow(shell_glow(Lift::Panel))
}

pub(super) fn session_button_look() -> Look {
    shell_look()
        .rest(ink(button_hover_rgba()))
        .selected(ink(button_armed_rgba()))
        .edge(field_border_width(), ink(panel_edge_rgba()))
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn switch_user_look() -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .rest(ink(p.button_hover.premultiplied()))
            .disabled(ink(p.lock_switch_user_settling.premultiplied()))
            .edge(field_border_width(), ink(p.panel_edge.premultiplied()))
            .corners(shell_corners(Rounding::Small))
    })
}

/// The lock screen's passphrase field, outlined in `edge`, which says
/// whether an answer is being checked or was refused.
pub(super) fn lock_field_look(edge: [u8; 4]) -> Look {
    shell_look()
        .rest(ink(panel_rgba()))
        .edge(field_border_width(), ink(edge))
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn lock_text_look() -> Look {
    shell_look()
        .selected(ink(lock_selection_rgba()))
        .mark(ink(lock_caret_rgba()))
}

/// The plate a notice from the hardware keys stands on. It claims nothing:
/// the hand that raised it is on the keyboard.
pub(super) fn notice_look() -> Look {
    plate_look(
        panel_rgba(),
        panel_edge_rgba(),
        Rounding::Medium,
        Lift::Popup,
    )
}

pub(super) fn notice_level_look(filled: [u8; 4]) -> Look {
    shell_look()
        .rest(ink(volume_track_rgba()))
        .mark(ink(filled))
}

/// One keyboard the lock screen offers to switch to, lit while it is the one
/// Enter chooses.
pub(super) fn lock_choice_look() -> Look {
    shell_look()
        .rest(ink(panel_rgba()))
        .selected(ink(button_hover_rgba()))
        .edge(field_border_width(), ink(panel_edge_rgba()))
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn lock_card_look() -> Look {
    shell_look()
        .rest(ink(panel_rgba()))
        .edge(field_border_width(), ink(panel_edge_rgba()))
        .corners(shell_corners(Rounding::Medium))
        .glow(shell_glow(Lift::Popup))
}

pub(super) fn toggle_button_look() -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .rest(ink(p.panel_control.premultiplied()))
            .hover(ink(p.panel_control_hover.premultiplied()))
            .selected(ink(p.tile_selected.premultiplied()))
            .disabled(ink(p.panel_inset.premultiplied()))
            .corners(shell_corners(Rounding::Small))
    })
}

/// The ring round the control the keyboard is on, inside a panel.
pub(super) fn keyboard_focus_look() -> Look {
    shell_look().focus(edge_width(), ink(text_rgba()))
}

pub(super) fn today_look() -> Look {
    shell_look()
        .selected(ink(button_armed_rgba()))
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn plain_button_look() -> Look {
    shell_look()
        .rest(ink(panel_control_rgba()))
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn row_hover_look() -> Look {
    shell_look()
        .hover(ink(panel_control_rgba()))
        .corners(shell_corners(Rounding::Small))
}

pub(super) fn display_tile_look(primary: bool) -> Look {
    theme::with(|t| {
        let p = &t.palette.shell;
        shell_look()
            .rest(ink(p.tile.premultiplied()))
            .selected(ink(p.tile_selected.premultiplied()))
            .edge(
                edge_width(),
                ink(if primary {
                    p.seed.premultiplied()
                } else {
                    p.panel_edge.premultiplied()
                }),
            )
    })
}

/// The grid of the display `output` covers, for drawing over it: that
/// display's own scale while it is one of the desktop's, unscaled once it is
/// no longer.
pub(super) fn grid_over(state: &DesktopState, output: Rect) -> OutputGrid {
    let scale_percent = state
        .outputs
        .iter()
        .position(|known| *known == output)
        .map_or(MIN_DISPLAY_SCALE_PERCENT, |index| {
            OutputGrid::of(state, index).scale_percent
        });
    OutputGrid {
        output,
        scale_percent,
    }
}

pub(super) fn grid_under(state: &DesktopState, rectangle: Rect) -> OutputGrid {
    OutputGrid::under(
        state,
        Point {
            x: f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
            y: f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
        },
    )
}

pub(super) fn push_veil(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    rectangle: Rect,
    dim: [u8; 4],
    claims: bool,
) {
    // A source can be selected and outlined on a different display
    // from the question. Protect every display the decision covers.
    if claims && rectangle == grid.output && seeddesk_ui::appearance::TrustedSurface::active() {
        shown_text::record_dialog(rectangle, elements.len());
    }
    skin::veil(
        &mut ScenePainter::solids(elements, grid).claiming(if claims {
            Claim::Ground
        } else {
            Claim::Nothing
        }),
        &shell_theme(),
        area(rectangle),
        &veil_look(dim),
        skin::State::REST,
    );
}

/// Lays a veil in `dim` across every output rectangle in `state.outputs`,
/// skipping duplicate rectangles when mirrored outputs share the same region.
pub(super) fn push_unique_output_veils(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    dim: [u8; 4],
    claims: bool,
) {
    for (index, output) in state.outputs.iter().copied().enumerate() {
        if !state.outputs[..index].contains(&output) {
            push_veil(elements, OutputGrid::of(state, index), output, dim, claims);
        }
    }
}

pub(super) fn push_output_veils(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    dim: [u8; 4],
    claims: bool,
) {
    for (index, output) in state.outputs.iter().copied().enumerate() {
        push_veil(elements, OutputGrid::of(state, index), output, dim, claims);
    }
}

/// Lays the frame round what is being captured or shared, `thickness` deep
/// just inside `rectangle` in `color`, cut to the displays it crosses.
pub(super) fn push_capture_outline(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    rectangle: Rect,
    thickness: i32,
    color: [u8; 4],
    outputs: &[Rect],
) {
    skin::capture_outline(
        &mut ScenePainter::solids(elements, grid).clipped_to(outputs),
        &shell_theme(),
        area(rectangle),
        thickness,
        &capture_outline_look(color),
    );
}

/// Claims the pointer over `rectangle` for the shell through `painter`,
/// drawing nothing a person could see: while it stands, a press there reaches
/// the shell and nothing under it.
pub(super) fn push_pointer_claim(painter: ScenePainter<'_>, rectangle: Rect) {
    use seeddesk_ui::appearance::skin::Painter;
    painter
        .claiming(Claim::Everything)
        .fill(area(rectangle), Color::TRANSPARENT);
}

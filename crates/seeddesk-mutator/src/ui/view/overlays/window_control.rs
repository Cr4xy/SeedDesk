use super::*;
use crate::ui::view::panels_localization::text as panel_text;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TakeoverAction {
    Allow,
    Resume,
    Stop,
    Pick,
    Dismiss,
    Close,
}

impl TakeoverAction {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Allow => panel_text("p0760"),
            Self::Resume => panel_text("p0761"),
            Self::Stop => panel_text("p0762"),
            Self::Pick => panel_text("p0763"),
            Self::Dismiss => panel_text("p0295"),
            Self::Close => panel_text("p0764"),
        }
    }
}

pub(crate) fn takeover_panel_area(width: u32, height: u32) -> Area {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let panel_width = 680.min(width.saturating_sub(32)).max(1);
    let panel_height = 370.min(height.saturating_sub(32)).max(1);
    Area {
        x: (width - panel_width) / 2,
        y: (height - panel_height) / 2,
        width: panel_width,
        height: panel_height,
    }
}

pub(crate) fn takeover_buttons(
    width: u32,
    height: u32,
    state: &seeddesk_core::window_access::WindowSessionStatus,
) -> Vec<(TakeoverAction, Area)> {
    let panel = takeover_panel_area(width, height);
    let actions = if state.pending.is_some() {
        vec![TakeoverAction::Dismiss, TakeoverAction::Allow]
    } else if state.phase == "paused" {
        vec![
            TakeoverAction::Close,
            TakeoverAction::Stop,
            TakeoverAction::Pick,
            TakeoverAction::Resume,
        ]
    } else {
        vec![
            TakeoverAction::Close,
            TakeoverAction::Stop,
            TakeoverAction::Pick,
        ]
    };
    let count = i32::try_from(actions.len()).unwrap_or(4);
    let button_width = ((panel.width - 48 - (count - 1) * 10) / count).clamp(1, 145);
    actions
        .into_iter()
        .enumerate()
        .map(|(index, action)| {
            (
                action,
                Area {
                    x: panel.x + 24 + i32::try_from(index).unwrap_or(0) * (button_width + 10),
                    y: panel.y + panel.height - 58,
                    width: button_width,
                    height: 34,
                },
            )
        })
        .collect()
}

pub(crate) fn render_window_control(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    state: &seeddesk_core::window_access::WindowSessionStatus,
    presented: bool,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().overlays;
    let typography = &theme.typography().overlays;
    let panel = takeover_panel_area(width, height);
    skins::on(canvas).dialog(panel, &looks::overlays::window_control_panel());
    let heading = if state.pending.is_some() {
        panel_text("p0765")
    } else if state.phase == "paused" && state.input_paused {
        panel_text("takeover.in_use.heading")
    } else if state.phase == "paused" {
        panel_text("p0766")
    } else {
        panel_text("p0767")
    };
    draw_text(
        canvas,
        font,
        panel.x + 24,
        panel.y + 38,
        heading,
        theme.text(typography.window_control_heading),
        theme.color(palette.window_control_heading),
    );
    let mut lines = if let Some(window) = &state.pending {
        vec![
            window.title.clone(),
            panel_text("p0768").to_owned(),
            panel_text("p0769").to_owned(),
            panel_text("p0770").to_owned(),
            panel_text("p0771").to_owned(),
            panel_text("p0772").to_owned(),
            panel_text("takeover.confirm.in_use").to_owned(),
        ]
    } else {
        let mut lines = state
            .windows
            .iter()
            .take(4)
            .map(|window| window.title.clone())
            .collect::<Vec<_>>();
        if state.phase == "paused" {
            if state.input_paused {
                lines.push(panel_text("takeover.in_use.detail").to_owned());
            }
            lines.push(panel_text("p0773").to_owned());
        } else {
            lines.push(panel_text("p0774").to_owned());
        }
        lines
    };
    if let Some(detail) = &state.detail {
        lines.push(detail.clone());
    }
    let text_size = theme.text(typography.window_control_text);
    let text_color = theme.color(palette.window_control_text);
    for (index, line) in lines.iter().take(7).enumerate() {
        draw_fitted_text(
            canvas,
            font,
            panel.x + 24,
            panel.y + 80 + i32::try_from(index).unwrap_or(0) * 28,
            line,
            panel.width - 48,
            text_size,
            text_color,
        );
    }
    let button_look = looks::overlays::window_control_button();
    let button_size = theme.text(typography.window_control_button_label);
    let button_color = theme.color(palette.window_control_button_label);
    for (action, area) in takeover_buttons(width, height, state) {
        let enabled = presented;
        draw_skinned_button(
            canvas,
            font,
            area,
            &button_look,
            State::REST.disabled(!enabled),
            area.y + 23,
            if enabled {
                action.label()
            } else {
                panel_text("p0775")
            },
            button_size,
            button_color,
        );
    }
}

use super::*;
use crate::ui::view::panels_localization::text as panel_text;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HandoverMenuItem {
    /// Make the chat one this model answers on its own again.
    ToSolo,
    CopyText,
}

impl HandoverMenuItem {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ToSolo => panel_text("p0847"),
            Self::CopyText => panel_text("text_menu.copy_text"),
        }
    }

    pub(crate) const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::ToSolo => "to_solo",
            Self::CopyText => "copy_text",
        }
    }
}

pub(crate) const HANDOVER_MENU_ITEMS: [HandoverMenuItem; 1] = [HandoverMenuItem::ToSolo];

/// Model-button context menu state; when `chat` is `None` (multi-chat selection), actions apply to
/// every selected mixed chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HandoverMenu {
    pub(crate) chat: Option<String>,
    pub(crate) model: AgentModel,
    pub(crate) at: (i32, i32),
    pub(crate) text: Option<String>,
}

impl HandoverMenu {
    pub(crate) fn retained_bytes(&self) -> usize {
        mem::size_of::<Self>()
            .saturating_add(self.chat.as_ref().map_or(0, String::capacity))
            .saturating_add(self.text.as_ref().map_or(0, String::capacity))
    }
}

pub(crate) struct HandoverMenuLayout {
    pub(crate) card: Area,
    pub(crate) items: Vec<(HandoverMenuItem, Area)>,
}

pub(crate) fn handover_menu_layout(
    menu: &HandoverMenu,
    width: u32,
    height: u32,
) -> HandoverMenuLayout {
    let mut offered = HANDOVER_MENU_ITEMS.to_vec();
    if menu.text.is_some() {
        offered.push(HandoverMenuItem::CopyText);
    }
    let (card, items) = popup_menu_layout(
        menu.at,
        &offered,
        seeddesk_ui::appearance::metric(210),
        width,
        height,
    );
    HandoverMenuLayout { card, items }
}

pub(crate) fn handover_menu_target(
    menu: &HandoverMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> Option<HandoverMenuItem> {
    popup_menu_item_at(handover_menu_layout(menu, width, height).items, position)
}

pub(crate) fn handover_menu_press(
    menu: &HandoverMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> ClickTarget {
    match handover_menu_target(menu, position, width, height) {
        Some(item) => ClickTarget::HandoverMenu(item),
        None => ClickTarget::CloseHandoverMenu,
    }
}

pub(in crate::ui::view) fn render_handover_menu(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    menu: &HandoverMenu,
    hovered: Option<HandoverMenuItem>,
) {
    let layout = handover_menu_layout(menu, width, height);
    render_popup_menu(
        canvas,
        font,
        layout.card,
        &layout.items,
        hovered,
        HandoverMenuItem::label,
    );
}

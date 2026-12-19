use super::*;
use crate::ui::view::panels_localization::text as panel_text;

/// What the menu a secondary press on a control opens offers to do with the
/// text that control shows (“Visible text is copyable” in
/// `docs/agents/reference/DESIGN_PHILOSOPHY.md`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TextMenuItem {
    /// Put the control's whole text on the clipboard: its label, or the
    /// value it shows, whole however short the control cut it.
    CopyText,
}

impl TextMenuItem {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::CopyText => panel_text("text_menu.copy_text"),
        }
    }

    pub(crate) const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::CopyText => "copy_text",
        }
    }
}

pub(crate) const TEXT_MENU_ITEMS: [TextMenuItem; 1] = [TextMenuItem::CopyText];

/// Text context menu state; `text` is snapshotted when the menu opens so copying reflects what the
/// user saw even if the control changes underneath.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TextMenu {
    pub(crate) text: String,
    pub(crate) at: (i32, i32),
}

pub(crate) struct TextMenuLayout {
    pub(crate) card: Area,
    pub(crate) items: Vec<(TextMenuItem, Area)>,
}

pub(crate) fn text_menu_layout(menu: &TextMenu, width: u32, height: u32) -> TextMenuLayout {
    let (card, items) = popup_menu_layout(
        menu.at,
        &TEXT_MENU_ITEMS,
        seeddesk_ui::appearance::metric(160),
        width,
        height,
    );
    TextMenuLayout { card, items }
}

pub(crate) fn text_menu_target(
    menu: &TextMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> Option<TextMenuItem> {
    popup_menu_item_at(text_menu_layout(menu, width, height).items, position)
}

pub(crate) fn text_menu_press(
    menu: &TextMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> ClickTarget {
    match text_menu_target(menu, position, width, height) {
        Some(item) => ClickTarget::TextMenu(item),
        None => ClickTarget::CloseTextMenu,
    }
}

pub(in crate::ui::view) fn render_text_menu(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    menu: &TextMenu,
    hovered: Option<TextMenuItem>,
) {
    let layout = text_menu_layout(menu, width, height);
    render_popup_menu(
        canvas,
        font,
        layout.card,
        &layout.items,
        hovered,
        TextMenuItem::label,
    );
}

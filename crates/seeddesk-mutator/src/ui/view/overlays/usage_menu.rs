use super::*;
use crate::ui::view::panels_localization::text as panel_text;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UsageMenuItem {
    /// Open SeedTerm running the provider's own CLI on the row's account,
    /// whichever account that CLI is signed in with by itself.
    OpenInCli,
    CopyText,
}

impl UsageMenuItem {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::OpenInCli => panel_text("p0813"),
            Self::CopyText => panel_text("text_menu.copy_text"),
        }
    }

    pub(crate) const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::OpenInCli => "open_in_cli",
            Self::CopyText => "copy_text",
        }
    }
}

pub(crate) const USAGE_MENU_ITEMS: [UsageMenuItem; 1] = [UsageMenuItem::OpenInCli];

/// Usage-row context menu keyed by provider and durable account identity rather than row index, so
/// live panel redraws cannot redirect an open menu onto another account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UsageMenu {
    pub(crate) provider: crate::AccountProvider,
    pub(crate) account: String,
    pub(crate) at: (i32, i32),
    pub(crate) text: Option<String>,
}

impl UsageMenu {
    pub(crate) fn retained_bytes(&self) -> usize {
        mem::size_of::<Self>()
            .saturating_add(self.account.capacity())
            .saturating_add(self.text.as_ref().map_or(0, String::capacity))
    }
}

pub(crate) struct UsageMenuLayout {
    pub(crate) card: Area,
    pub(crate) items: Vec<(UsageMenuItem, Area)>,
}

pub(crate) fn usage_menu_layout(menu: &UsageMenu, width: u32, height: u32) -> UsageMenuLayout {
    let mut offered = USAGE_MENU_ITEMS.to_vec();
    if menu.text.is_some() {
        offered.push(UsageMenuItem::CopyText);
    }
    let (card, items) = popup_menu_layout(
        menu.at,
        &offered,
        seeddesk_ui::appearance::metric(160),
        width,
        height,
    );
    UsageMenuLayout { card, items }
}

pub(crate) fn usage_menu_target(
    menu: &UsageMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> Option<UsageMenuItem> {
    popup_menu_item_at(usage_menu_layout(menu, width, height).items, position)
}

pub(crate) fn usage_menu_press(
    menu: &UsageMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> ClickTarget {
    match usage_menu_target(menu, position, width, height) {
        Some(item) => ClickTarget::UsageMenu(item),
        None => ClickTarget::CloseUsageMenu,
    }
}

pub(in crate::ui::view) fn render_usage_menu(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    menu: &UsageMenu,
    hovered: Option<UsageMenuItem>,
) {
    let layout = usage_menu_layout(menu, width, height);
    render_popup_menu(
        canvas,
        font,
        layout.card,
        &layout.items,
        hovered,
        UsageMenuItem::label,
    );
}

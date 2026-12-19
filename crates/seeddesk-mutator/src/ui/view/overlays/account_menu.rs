use super::*;

/// Snapshot of Auto and eligible accounts taken at open so late reads never shift rows under the
/// pointer; keyed by chat ID and model rather than index so list rebuilds never misattribute a
/// selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AccountMenu {
    pub(crate) chat: String,
    pub(crate) model: AgentModel,
    /// Every row, top to bottom: the account it starts the model's chats on,
    /// `None` for Auto, and what it reads.
    pub(crate) choices: Vec<(Option<String>, String)>,
    /// Where the list drops down from: the foot of the control that opened
    /// it.
    pub(crate) at: (i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AccountMenuItem(pub(crate) usize);

pub(crate) struct AccountMenuLayout {
    pub(crate) card: Area,
    pub(crate) items: Vec<(AccountMenuItem, Area)>,
}

pub(crate) fn account_menu_layout(
    menu: &AccountMenu,
    width: u32,
    height: u32,
) -> AccountMenuLayout {
    let rows = (0..menu.choices.len())
        .map(AccountMenuItem)
        .collect::<Vec<_>>();
    let (card, items) = popup_menu_layout(
        menu.at,
        &rows,
        seeddesk_ui::appearance::metric(200),
        width,
        height,
    );
    AccountMenuLayout { card, items }
}

pub(crate) fn account_menu_target(
    menu: &AccountMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> Option<AccountMenuItem> {
    popup_menu_item_at(account_menu_layout(menu, width, height).items, position)
}

/// Modal popup semantics: clicking a row selects it; clicking anywhere else (including the opening
/// control) only dismisses the menu.
pub(crate) fn account_menu_press(
    menu: &AccountMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> ClickTarget {
    match account_menu_target(menu, position, width, height) {
        Some(item) => ClickTarget::AccountMenu(item),
        None => ClickTarget::CloseAccountMenu,
    }
}

pub(in crate::ui::view) fn render_account_menu(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    menu: &AccountMenu,
    hovered: Option<AccountMenuItem>,
) {
    let layout = account_menu_layout(menu, width, height);
    render_popup_menu(canvas, font, layout.card, &layout.items, hovered, |item| {
        menu.choices
            .get(item.0)
            .map_or("", |(_, label)| label.as_str())
    });
}

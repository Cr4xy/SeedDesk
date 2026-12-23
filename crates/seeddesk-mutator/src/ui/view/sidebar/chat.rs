use super::*;
use crate::ui::view::panels_localization::text as panel_text;
use crate::{themed, themed_metric, themed_text};

const CHAT_LINK_DRAG_MARGIN: i32 = 8;
const CHAT_LINK_DRAG_OFFSET_X: i32 = 14;
const CHAT_LINK_DRAG_OFFSET_Y: i32 = 12;
const CHAT_LINK_DROP_OUTLINE: i32 = 2;
const CHAT_LINK_DROP_LABEL: &str = "Drop to add chat link";
const CHAT_LINK_DROP_LABEL_PADDING: i32 = 10;

pub(crate) fn chat_link_drag_badge_area(
    pointer: (i32, i32),
    window_width: i32,
    window_height: i32,
    badge: (i32, i32),
) -> Area {
    let badge_width = badge.0.max(1).min(
        window_width
            .saturating_sub(CHAT_LINK_DRAG_MARGIN * 2)
            .max(1),
    );
    let badge_height = badge.1.max(1).min(
        window_height
            .saturating_sub(CHAT_LINK_DRAG_MARGIN * 2)
            .max(1),
    );
    let max_x = window_width
        .saturating_sub(CHAT_LINK_DRAG_MARGIN + badge_width)
        .max(CHAT_LINK_DRAG_MARGIN);
    let max_y = window_height
        .saturating_sub(CHAT_LINK_DRAG_MARGIN + badge_height)
        .max(CHAT_LINK_DRAG_MARGIN);
    Area {
        x: pointer
            .0
            .saturating_add(CHAT_LINK_DRAG_OFFSET_X)
            .clamp(CHAT_LINK_DRAG_MARGIN, max_x),
        y: pointer
            .1
            .saturating_add(CHAT_LINK_DRAG_OFFSET_Y)
            .clamp(CHAT_LINK_DRAG_MARGIN, max_y),
        width: badge_width,
        height: badge_height,
    }
}

pub(crate) fn render_chat_link_drag(
    canvas: &mut Canvas<'_>,
    width: i32,
    height: i32,
    font: &Font,
    drag: &ChatLinkDragView,
) {
    if let Some(field) = drag.target {
        let theme = mutator_theme();
        let spacing = &theme.spacing().sidebar;
        let label_height = theme.metric(spacing.chat_link_drop_label_height);
        let label_size = theme.text(theme.typography().sidebar.chat_link_drop_label);
        let badge = &theme.palette().transcript;
        let accent = theme.color(badge.chat_badge_accent);
        tint_rounded_area(canvas, field, theme.shape().transcript.message_field, field);
        let line = CHAT_LINK_DROP_OUTLINE;
        fill_rect(canvas, field.x, field.y, field.width, line, accent);
        fill_rect(
            canvas,
            field.x,
            field.y + field.height - line,
            field.width,
            line,
            accent,
        );
        fill_rect(canvas, field.x, field.y, line, field.height, accent);
        fill_rect(
            canvas,
            field.x + field.width - line,
            field.y,
            line,
            field.height,
            accent,
        );
        let label_width = ((text_width(font, text(CHAT_LINK_DROP_LABEL), label_size).ceil()
            as i32)
            .saturating_add(CHAT_LINK_DROP_LABEL_PADDING * 2))
        .min(width.saturating_sub(CHAT_LINK_DRAG_MARGIN * 2).max(1));
        let label = Area {
            x: (field.x + (field.width - label_width) / 2).clamp(
                CHAT_LINK_DRAG_MARGIN,
                (width - CHAT_LINK_DRAG_MARGIN - label_width).max(CHAT_LINK_DRAG_MARGIN),
            ),
            y: (field.y - label_height - 5).max(CHAT_LINK_DRAG_MARGIN),
            width: label_width,
            height: label_height,
        };
        rounded_rect(
            canvas,
            label.x,
            label.y,
            label.width,
            label.height,
            label.height / 2,
            theme.color(badge.chat_badge_fill),
        );
        draw_centered_text(
            canvas,
            font,
            label.x + label.width / 2,
            label.y + theme.metric(spacing.chat_link_drop_label_baseline),
            text(CHAT_LINK_DROP_LABEL),
            label_size,
            theme.color(badge.chat_badge_text),
        );
    }

    let badge_size = chat_badge_box(font, &drag.title);
    let badge = chat_link_drag_badge_area(drag.pointer, width, height, badge_size);
    draw_chat_badge(
        canvas,
        font,
        badge.x,
        badge.y,
        badge.width,
        badge.height,
        &drag.title,
        i32::MIN,
        i32::MAX,
    );
}

/// The horizontal room the sidebar rename field gives its text, shared by the
/// renderer and click routing like the message field's.
pub(crate) fn rename_text_width(sidebar: i32) -> i32 {
    (sidebar - SIDEBAR_PADDING * 2 - 44).max(1)
}

pub(in crate::ui::view) const CHAT_ROW_BUTTON_SIZE: i32 = 22;
pub(in crate::ui::view) const CHAT_ROW_BUTTON_INSET: i32 = 7;
/// The full-height column at a chat row's right edge that clicks the row's
/// hover control rather than selecting the chat. Wider than the drawn square,
/// so the control does not demand pixel aim.
pub(crate) const CHAT_ROW_BUTTON_BAND: i32 = CHAT_ROW_BUTTON_SIZE + CHAT_ROW_BUTTON_INSET * 2;
/// A waiting permission, confirmation, or question card is the row's highest-priority state:
/// unlike agent activity it cannot finish by itself, and unlike an archived-workspace warning it
/// represents a decision or answer currently owed by the person.
#[cfg(test)]
pub(crate) fn pending_confirmation_color() -> Color {
    themed(|palette| palette.sidebar.pending_confirmation)
}
pub(crate) fn chat_menu_width() -> i32 {
    themed_metric(|spacing| spacing.sidebar.chat_menu_width)
}
pub(in crate::ui::view) fn chat_menu_item_height() -> i32 {
    themed_metric(|spacing| spacing.menu.item_height)
}
pub(crate) const CHAT_MENU_PADDING: i32 = 6;
pub(crate) const CHAT_MENU_MARGIN: i32 = 6;
/// The least a menu row shrinks to: still a target a pointer lands on.
const CHAT_MENU_LEAST_ITEM_HEIGHT: i32 = 24;
/// Shared popup menu metrics used by both the chat-row menu and the harness wishlist entry menu so
/// both popups match.
pub(in crate::ui::view) fn chat_menu_text_size() -> f32 {
    themed_text(|typography| typography.menu.item)
}
pub(in crate::ui::view) const CHAT_MENU_TEXT_LEFT: i32 = 14;
pub(in crate::ui::view) fn chat_menu_text_baseline() -> i32 {
    themed_metric(|spacing| spacing.menu.item_baseline)
}
pub(in crate::ui::view) fn chat_menu_text_color() -> Color {
    themed(|palette| palette.menu.text)
}
/// The sidebar chat-title text size, which the rename field's caret and click
/// mapping are measured against.
pub(crate) fn chat_title_text_size() -> f32 {
    themed_text(|typography| typography.sidebar.chat_title)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChatRowSuffix {
    pub(crate) word: &'static str,
    /// The glyph the row's second line draws, or `None` where the row
    /// already says the same somewhere else, as the merge state's badge does.
    pub(crate) glyph: Option<ChatGlyph>,
}
pub(crate) const CHAT_COORDINATOR_SUFFIX: ChatRowSuffix = ChatRowSuffix {
    word: "Coordinator",
    glyph: Some(ChatGlyph::Coordinator),
};
pub(crate) const CHAT_QUARANTINE_SUFFIX: ChatRowSuffix = ChatRowSuffix {
    word: "Quarantine",
    glyph: Some(ChatGlyph::Quarantine),
};
pub(crate) fn chat_coordinator_color() -> Color {
    themed(|palette| palette.sidebar.chat_coordinator)
}
/// Uses the same amber as the Merge untested control because auto-merge performs that action on the
/// chat's behalf.
pub(crate) const CHAT_AUTO_MERGE_SUFFIX: ChatRowSuffix = ChatRowSuffix {
    word: "Auto merge",
    glyph: Some(ChatGlyph::AutoMerge),
};
/// Shown on a coordinator's child after the person writes into it, permanently removing it from
/// coordinator control.
pub(crate) const CHAT_TAKEN_OVER_SUFFIX: ChatRowSuffix = ChatRowSuffix {
    word: "Yours",
    glyph: Some(ChatGlyph::TakenOver),
};
#[cfg(test)]
pub(crate) fn chat_taken_over_color() -> Color {
    themed(|palette| palette.sidebar.chat_taken_over)
}

pub(crate) fn chat_row_suffixes(
    entry: &ChatEntry,
    merge: Option<ChatMergeIndicator>,
) -> Vec<ChatRowSuffix> {
    [
        entry.is_quarantined().then_some(CHAT_QUARANTINE_SUFFIX),
        entry
            .chat
            .coordinator
            .as_ref()
            .is_some_and(|setting| setting.enabled)
            .then_some(CHAT_COORDINATOR_SUFFIX),
        entry
            .chat
            .child
            .as_ref()
            .is_some_and(|child| child.is_taken_over())
            .then_some(CHAT_TAKEN_OVER_SUFFIX),
        entry
            .auto_merge_in_effect()
            .then_some(CHAT_AUTO_MERGE_SUFFIX),
        merge.map(|indicator| ChatRowSuffix {
            word: indicator.label(),
            glyph: None,
        }),
    ]
    .into_iter()
    .flatten()
    .map(|mut suffix| {
        suffix.word = match suffix.glyph {
            Some(ChatGlyph::Coordinator) => text("Coordinator"),
            Some(ChatGlyph::TakenOver) => text("Yours"),
            Some(ChatGlyph::AutoMerge) => text("Auto merge"),
            Some(ChatGlyph::Quarantine) => panel_text("quarantine.badge"),
            _ => suffix.word,
        };
        suffix
    })
    .collect()
}

pub(crate) const CHAT_ROW_LINE_BASELINE: i32 = 39;
const CHAT_ROW_TITLE_BASELINE: i32 = 24;
pub(crate) const CHAT_ROW_TEXT_LEFT: i32 = 32;
/// Merge badge size and vertical offset; ends above CHAT_GLYPH_TOP so second-line right-end figures
/// pass beneath it without overlapping.
pub(crate) const CHAT_MERGE_DISC_TOP: i32 = 12;
pub(crate) const CHAT_MERGE_DISC_SIZE: i32 = 16;
/// Actions offered by the chat-row menu; toggle items name the target state they move the chat to
/// rather than its current state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatMenuItem {
    Rename,
    Duplicate,
    BrowseAsAgent,
    ToMixed,
    Merge(MergeSource),
    /// Child chat's merge into its parent branch; sent to the host as MergeSource::Canonical, which
    /// a child's host resolves to that branch.
    MergeParent,
    ReturnToCoordinator,
    Group,
    Ungroup,
    Priority(bool),
    Queue(bool),
    AutoMerge(bool),
    KeepWorktree(bool),
    Done(bool),
    Excuse,
    ExcuseFor(ExcuseLength),
    Count,
    /// Put the chat in the archive, or take it back out.
    Archive(bool),
    CopyText,
}

impl ChatMenuItem {
    pub(crate) fn label(self) -> &'static str {
        match self {
            ChatMenuItem::Rename => text("Rename"),
            ChatMenuItem::Duplicate => text("Duplicate with another model…"),
            ChatMenuItem::BrowseAsAgent => text("Browse as agent"),
            ChatMenuItem::ToMixed => text("Switch to mixed chat"),
            ChatMenuItem::Merge(source) => text(source.menu_label()),
            ChatMenuItem::MergeParent => text("Merge parent in"),
            ChatMenuItem::ReturnToCoordinator => text("Give back to Coordinator"),
            ChatMenuItem::Group => text("Group"),
            ChatMenuItem::Ungroup => text("Ungroup"),
            ChatMenuItem::Priority(true) => text("Priority chat"),
            ChatMenuItem::Priority(false) => text("Normal priority"),
            ChatMenuItem::Queue(true) => text("Move to side queue"),
            ChatMenuItem::Queue(false) => text("Move to main queue"),
            ChatMenuItem::AutoMerge(true) => text("Auto merge"),
            ChatMenuItem::AutoMerge(false) => text("Stop auto merging"),
            ChatMenuItem::KeepWorktree(true) => text("Keep worktree on Archive"),
            ChatMenuItem::KeepWorktree(false) => text("Stop keeping worktree on Archive"),
            ChatMenuItem::Done(true) => text("Mark done"),
            ChatMenuItem::Done(false) => text("Mark not done"),
            ChatMenuItem::Excuse => text("Stop counting for…"),
            ChatMenuItem::ExcuseFor(length) => length.label(),
            ChatMenuItem::Count => text("Count as waiting"),
            ChatMenuItem::Archive(true) => text("menu.archive"),
            ChatMenuItem::Archive(false) => text("menu.unarchive"),
            ChatMenuItem::CopyText => text("Copy text"),
        }
    }

    /// What the diagnostic stream calls this item, which is also how the VM
    /// layer names the row it expects to find in the opened menu.
    pub(crate) fn diagnostic_name(self) -> &'static str {
        match self {
            ChatMenuItem::Rename => "rename",
            ChatMenuItem::Duplicate => "duplicate",
            ChatMenuItem::BrowseAsAgent => "browse_as_agent",
            ChatMenuItem::ToMixed => "to_mixed",
            ChatMenuItem::Merge(source) => source.diagnostic_name(),
            ChatMenuItem::MergeParent => "parent",
            ChatMenuItem::ReturnToCoordinator => "return_to_coordinator",
            ChatMenuItem::Group => "group",
            ChatMenuItem::Ungroup => "ungroup",
            ChatMenuItem::Priority(true) => "high_priority",
            ChatMenuItem::Priority(false) => "normal_priority",
            ChatMenuItem::Queue(true) => "side_queue",
            ChatMenuItem::Queue(false) => "main_queue",
            ChatMenuItem::AutoMerge(true) => "auto_merge",
            ChatMenuItem::AutoMerge(false) => "stop_auto_merge",
            ChatMenuItem::KeepWorktree(true) => "keep_worktree",
            ChatMenuItem::KeepWorktree(false) => "stop_keeping_worktree",
            ChatMenuItem::Done(true) => "mark_done",
            ChatMenuItem::Done(false) => "mark_not_done",
            ChatMenuItem::Excuse => "excuse",
            ChatMenuItem::ExcuseFor(length) => length.diagnostic_name(),
            ChatMenuItem::Count => "count",
            ChatMenuItem::Archive(true) => "archive",
            ChatMenuItem::Archive(false) => "unarchive",
            ChatMenuItem::CopyText => "copy_text",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExcuseLength {
    OneMinute,
    FiveMinutes,
    OneHour,
    ThreeHours,
    Forever,
}

impl ExcuseLength {
    pub(crate) const ALL: [Self; 5] = [
        Self::OneMinute,
        Self::FiveMinutes,
        Self::OneHour,
        Self::ThreeHours,
        Self::Forever,
    ];

    pub(crate) fn duration(self) -> Option<Duration> {
        match self {
            Self::OneMinute => Some(Duration::from_secs(60)),
            Self::FiveMinutes => Some(Duration::from_secs(5 * 60)),
            Self::OneHour => Some(Duration::from_secs(60 * 60)),
            Self::ThreeHours => Some(Duration::from_secs(3 * 60 * 60)),
            Self::Forever => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::OneMinute => text("1 minute"),
            Self::FiveMinutes => text("5 minutes"),
            Self::OneHour => text("1 hour"),
            Self::ThreeHours => text("3 hours"),
            Self::Forever => text("Forever"),
        }
    }

    fn diagnostic_name(self) -> &'static str {
        match self {
            Self::OneMinute => "excuse_1m",
            Self::FiveMinutes => "excuse_5m",
            Self::OneHour => "excuse_1h",
            Self::ThreeHours => "excuse_3h",
            Self::Forever => "excuse_forever",
        }
    }
}

/// Open chat-row menu state. Holds `chat` by identity (store updates reorder the list) and freezes
/// `items` at open so live updates never shift rows under the pointer; `disabled` items remain
/// drawn for layout stability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatMenu {
    pub(crate) chat: String,
    pub(crate) targets: Vec<String>,
    pub(crate) at: (i32, i32),
    pub(crate) items: Vec<ChatMenuItem>,
    pub(crate) disabled: Vec<ChatMenuItem>,
    pub(crate) lengths_open: bool,
    /// The text the pressed row showed when the menu opened, which
    /// [`ChatMenuItem::CopyText`] copies.
    pub(crate) text: Option<String>,
}

impl ChatMenu {
    pub(crate) fn offers(&self, item: ChatMenuItem) -> bool {
        match item {
            ChatMenuItem::ExcuseFor(_) => self.lengths_open && self.offers(ChatMenuItem::Excuse),
            item => self.items.contains(&item) && !self.disabled.contains(&item),
        }
    }
}

pub(crate) struct ChatMenuLayout {
    pub(crate) card: Area,
    pub(crate) items: Vec<(ChatMenuItem, Area)>,
    pub(crate) lengths: Option<(Area, Vec<(ChatMenuItem, Area)>)>,
}

impl ChatMenuLayout {
    pub(crate) fn contains(&self, x: f64, y: f64) -> bool {
        self.card.contains(x, y)
            || self
                .lengths
                .as_ref()
                .is_some_and(|(card, _)| card.contains(x, y))
    }

    pub(crate) fn area_of(&self, item: ChatMenuItem) -> Option<Area> {
        self.items
            .iter()
            .chain(self.lengths.iter().flat_map(|(_, lengths)| lengths))
            .find(|(candidate, _)| *candidate == item)
            .map(|(_, area)| *area)
    }
}

pub(crate) fn chat_menu_layout(menu: &ChatMenu, width: u32, height: u32) -> ChatMenuLayout {
    let (card, items) = popup_menu_layout(menu.at, &menu.items, chat_menu_width(), width, height);
    let lengths = menu
        .lengths_open
        .then(|| items.iter().find(|(item, _)| *item == ChatMenuItem::Excuse))
        .flatten()
        .map(|&(_, row)| excuse_lengths_layout(card, row, width, height));
    ChatMenuLayout {
        card,
        items,
        lengths,
    }
}

/// The rows of an opened menu as the diagnostic stream records them, each by
/// its name and the rectangle it is drawn in, so the VM layer can require a
/// row where the menu offers it instead of inferring it from the outline.
pub(crate) fn chat_menu_rows_diagnostic(rows: &[(ChatMenuItem, Area)]) -> String {
    rows.iter()
        .map(|(item, area)| {
            format!(
                "{}={},{},{},{}",
                item.diagnostic_name(),
                area.x,
                area.y,
                area.width,
                area.height
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn excuse_lengths_layout(
    card: Area,
    row: Area,
    width: u32,
    height: u32,
) -> (Area, Vec<(ChatMenuItem, Area)>) {
    let lengths_width = themed_metric(|spacing| spacing.sidebar.excuse_lengths_width);
    let window_width = i32::try_from(width).unwrap_or(i32::MAX);
    let x = if card.x + card.width + lengths_width <= window_width - CHAT_MENU_MARGIN {
        card.x + card.width
    } else {
        card.x - lengths_width
    };
    popup_menu_layout(
        (x, row.y - CHAT_MENU_PADDING),
        &ExcuseLength::ALL.map(ChatMenuItem::ExcuseFor),
        lengths_width,
        width,
        height,
    )
}

/// Shared layout for all window popups (chat-row, wishlist entry, and picture menus); `card_width`
/// varies per menu so short menus aren't mostly empty.
pub(in crate::ui::view) fn popup_menu_layout<T: Copy>(
    at: (i32, i32),
    items: &[T],
    card_width: i32,
    width: u32,
    height: u32,
) -> (Area, Vec<(T, Area)>) {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let rows = i32::try_from(items.len()).unwrap_or(i32::MAX).max(1);
    // A window too low for the whole menu gives every row a little less, so
    // its last ones stay in reach.
    let item_height = chat_menu_item_height().min(
        ((height - CHAT_MENU_MARGIN * 2 - CHAT_MENU_PADDING * 2) / rows)
            .max(CHAT_MENU_LEAST_ITEM_HEIGHT),
    );
    let card_height = item_height * rows + CHAT_MENU_PADDING * 2;
    // A window too narrow for the card gives it what room there is, but never
    // less than its own padding takes out of it: every rectangle below is
    // measured inward from this one, and none of them may come out negative.
    let card_width = card_width
        .min(width - CHAT_MENU_MARGIN * 2)
        .max(CHAT_MENU_PADDING * 2 + 2);
    let card = Area {
        x: at
            .0
            .min(width - CHAT_MENU_MARGIN - card_width)
            .max(CHAT_MENU_MARGIN),
        y: at
            .1
            .min(height - CHAT_MENU_MARGIN - card_height)
            .max(CHAT_MENU_MARGIN),
        width: card_width,
        height: card_height,
    };
    let items = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let slot = i32::try_from(index).unwrap_or(i32::MAX);
            (
                *item,
                Area {
                    x: card.x + CHAT_MENU_PADDING,
                    y: card.y + CHAT_MENU_PADDING + slot * item_height,
                    width: card.width - CHAT_MENU_PADDING * 2,
                    height: item_height,
                },
            )
        })
        .collect();
    (card, items)
}

pub(in crate::ui::view) fn popup_menu_item_at<T: Copy>(
    items: Vec<(T, Area)>,
    position: (f64, f64),
) -> Option<T> {
    let (x, y) = position;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    items
        .into_iter()
        .find(|(_, area)| area.contains(x, y))
        .map(|(item, _)| item)
}

pub(in crate::ui::view) fn render_popup_menu<'a, T: Copy + PartialEq>(
    canvas: &mut Canvas<'_>,
    font: &Font,
    card: Area,
    items: &[(T, Area)],
    hovered: Option<T>,
    label: impl Fn(T) -> &'a str,
) {
    render_popup_menu_dimming(canvas, font, card, items, hovered, label, |_| false);
}

pub(in crate::ui::view) fn render_popup_menu_dimming<'a, T: Copy + PartialEq>(
    canvas: &mut Canvas<'_>,
    font: &Font,
    card: Area,
    items: &[(T, Area)],
    hovered: Option<T>,
    label: impl Fn(T) -> &'a str,
    dimmed: impl Fn(T) -> bool,
) {
    let theme = mutator_theme();
    let baseline = theme.metric(theme.spacing().menu.item_baseline);
    let item_height = chat_menu_item_height();
    let size = theme.text(theme.typography().menu.item);
    let text_color = theme.color(theme.palette().menu.text);
    let disabled_color = theme.color(theme.palette().menu.disabled_text);
    skins::on(canvas).menu_panel(card, &looks::menu());
    let item_look = looks::menu_item();
    for &(item, area) in items {
        let dim = dimmed(item);
        skins::on(canvas).menu_item(
            area,
            &item_look,
            State::REST.hovered(hovered == Some(item) && !dim),
        );
        draw_fitted_text(
            canvas,
            font,
            area.x + CHAT_MENU_TEXT_LEFT,
            area.y + baseline - (item_height - area.height) / 2,
            label(item),
            area.width - CHAT_MENU_TEXT_LEFT * 2,
            size,
            if dim { disabled_color } else { text_color },
        );
    }
}

/// Menu items in display order; impossible transitions (e.g. ToMixed on a mixed chat) are omitted,
/// and toggle items name the target state since the row already shows current state.
/// [`archive_menu_item`] follows them, below the group's own row.
pub(crate) fn chat_menu_items(
    agent: ChatAgent,
    excused: bool,
    high_priority: bool,
    side_queue: bool,
    auto_merge: bool,
    keep_worktree: bool,
    done: bool,
) -> Vec<ChatMenuItem> {
    let mut items = vec![
        ChatMenuItem::Rename,
        ChatMenuItem::Duplicate,
        ChatMenuItem::BrowseAsAgent,
    ];
    if !agent.is_mixed() {
        items.push(ChatMenuItem::ToMixed);
    }
    items.extend(MergeSource::ALL.map(ChatMenuItem::Merge));
    items.push(ChatMenuItem::Priority(!high_priority));
    items.push(ChatMenuItem::Queue(!side_queue));
    items.push(ChatMenuItem::AutoMerge(!auto_merge));
    items.push(ChatMenuItem::KeepWorktree(!keep_worktree));
    items.push(ChatMenuItem::Done(!done));
    items.push(if excused {
        ChatMenuItem::Count
    } else {
        ChatMenuItem::Excuse
    });
    items
}

/// Replaces ordinary canonical and integration merge rows with a single MergeParent in-place and
/// omits AutoMerge, since child chats never merge to canonical.
pub(crate) fn child_chat_menu_items(items: Vec<ChatMenuItem>) -> Vec<ChatMenuItem> {
    let mut parent_placed = false;
    items
        .into_iter()
        .filter_map(|item| match item {
            ChatMenuItem::Merge(_) | ChatMenuItem::MergeParent if parent_placed => None,
            ChatMenuItem::Merge(_) | ChatMenuItem::MergeParent => {
                parent_placed = true;
                Some(ChatMenuItem::MergeParent)
            }
            ChatMenuItem::AutoMerge(_) => None,
            item => Some(item),
        })
        .collect()
}

/// The menu item at `position`, while the pointer is on one. The lengths
/// are drawn over the menu, so where the two meet a length answers.
pub(crate) fn chat_menu_target(
    menu: &ChatMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> Option<ChatMenuItem> {
    let layout = chat_menu_layout(menu, width, height);
    if let Some((card, lengths)) = layout.lengths {
        if card.contains(position.0, position.1) {
            return popup_menu_item_at(lengths, position);
        }
    }
    popup_menu_item_at(layout.items, position)
}

/// Hover submenu trigger for excuse lengths: returns None over menu padding, the lengths card, or
/// outside both so crossing from the row to the card never closes it.
pub(crate) fn chat_menu_lengths_wanted(
    menu: &ChatMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> Option<bool> {
    let layout = chat_menu_layout(menu, width, height);
    if layout
        .lengths
        .as_ref()
        .is_some_and(|(card, _)| card.contains(position.0, position.1))
    {
        return None;
    }
    match popup_menu_item_at(layout.items, position)? {
        ChatMenuItem::Excuse => Some(menu.offers(ChatMenuItem::Excuse)),
        _ => Some(false),
    }
}

/// Modal popup press handler: presses on card padding or outside dismiss the menu without passing
/// through to controls behind it.
pub(crate) fn chat_menu_press(
    menu: &ChatMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> ClickTarget {
    match chat_menu_target(menu, position, width, height) {
        Some(item) => ClickTarget::ChatMenu(item),
        None => ClickTarget::CloseChatMenu,
    }
}

enum ManagerRowSign {
    Disc(Color),
    Decision,
}

fn render_manager_row_button(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: Area,
    open: bool,
    labels: &[&str],
    sign: ManagerRowSign,
    status: &[&str],
) {
    let theme = mutator_theme();
    let palette = &theme.palette().sidebar;
    let typography = &theme.typography().sidebar;
    skins::on(canvas).button(
        area,
        &looks::sidebar::pinned_row(open),
        State::REST.pressed(open),
    );
    let left = area.x + MANAGER_ROW_INSET;
    let label_size = theme.text(typography.manager_row_label);
    draw_text(
        canvas,
        font,
        left,
        area.y + seeddesk_ui::appearance::metric(24),
        &fit_text_forms(font, labels, manager_row_label_room(area), label_size),
        label_size,
        theme.color(if open {
            palette.row_title_selected
        } else {
            palette.row_title
        }),
    );
    let status_baseline = area.y + seeddesk_ui::appearance::metric(39);
    match sign {
        ManagerRowSign::Disc(color) => rounded_rect(
            canvas,
            left,
            status_baseline - 8,
            MANAGER_ROW_DISC,
            MANAGER_ROW_DISC,
            theme.shape().sidebar.status_disc,
            color,
        ),
        ManagerRowSign::Decision => draw_text(
            canvas,
            font,
            left + 2,
            status_baseline + 3,
            "!",
            theme.text(typography.manager_row_decision),
            theme.color(palette.manager_row_decision),
        ),
    }
    let status_size = theme.text(typography.manager_row_status);
    draw_text(
        canvas,
        font,
        left + MANAGER_ROW_DISC + MANAGER_ROW_DISC_GAP,
        status_baseline,
        &fit_text_forms(font, status, manager_row_status_room(area), status_size),
        status_size,
        theme.color(palette.manager_row_status),
    );
}

pub(in crate::ui::view) fn render_flake_hunt_button(
    canvas: &mut Canvas<'_>,
    height: i32,
    font: &Font,
    view: &MutatorView,
) {
    let status = view.flake_hunt_row_status;
    let [whole, short] = status.lines();
    let theme = mutator_theme();
    render_manager_row_button(
        canvas,
        font,
        flake_hunt_button_area(
            view.sidebar_width,
            u32::try_from(height).unwrap_or(u32::MAX),
        ),
        view.flake_hunt.is_some(),
        &[text("Flake hunt")],
        ManagerRowSign::Disc(theme.color(if status.running {
            theme.palette().sidebar.flake_hunt_running
        } else {
            theme.palette().sidebar.flake_hunt_idle
        })),
        &[&whole, &short],
    );
}

pub(in crate::ui::view) fn render_release_gate_row(
    canvas: &mut Canvas<'_>,
    height: i32,
    font: &Font,
    view: &MutatorView,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().sidebar;
    let typography = &theme.typography().sidebar;
    let area = release_gate_row_area(view.sidebar_width, u32::try_from(height).unwrap_or(0));
    let open = view.release_gate_open;
    skins::on(canvas).button(
        area,
        &looks::sidebar::pinned_row(open),
        State::REST.pressed(open),
    );
    let color = theme.color(if open {
        palette.row_title_selected
    } else {
        palette.row_title
    });
    if area.height < theme.metric(theme.spacing().sidebar.manager_row_height) {
        let size = theme.text(typography.manager_row_status);
        draw_centered_text(
            canvas,
            font,
            area.x + area.width / 2,
            area.y + (area.height + size.round() as i32) / 2 - 2,
            RELEASE_GATE_SHORT_LABEL,
            size,
            color,
        );
        return;
    }
    let size = theme.text(typography.manager_row_label);
    let left = area.x + MANAGER_ROW_INSET;
    let right = area.x + area.width - MANAGER_ROW_END_GAP - 4;
    draw_text(
        canvas,
        font,
        left,
        area.y + (area.height + size.round() as i32) / 2 - 2,
        &fit_text_forms(
            font,
            &[text("Release Gate"), RELEASE_GATE_SHORT_LABEL],
            (right - left).max(1),
            size,
        ),
        size,
        color,
    );
}

pub(in crate::ui::view) fn render_merge_manager_button(
    canvas: &mut Canvas<'_>,
    height: i32,
    font: &Font,
    view: &MutatorView,
) {
    let manager = &view.merge_manager;
    let theme = mutator_theme();
    render_manager_row_button(
        canvas,
        font,
        merge_manager_button_area(
            view.sidebar_width,
            u32::try_from(height).unwrap_or(u32::MAX),
            view.maintainer_mode,
        ),
        view.manager_open,
        &MERGE_MANAGER_BUTTON_LABELS,
        if manager.unexpected_repair_decision().is_some() || manager.dependency_approval().is_some()
        {
            ManagerRowSign::Decision
        } else if manager.online {
            ManagerRowSign::Disc(theme.color(theme.palette().sidebar.merge_manager_online))
        } else {
            ManagerRowSign::Disc(theme.color(theme.palette().sidebar.merge_manager_offline))
        },
        &[
            &manager.sidebar_status(view.now_unix_ms),
            &manager.sidebar_status_short(view.now_unix_ms),
        ],
    );
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RunningGeneration<'a> {
    /// The landed commits the running generation was built from. A chat whose
    /// durable merge marker is one of them had that landing loaded.
    pub(crate) merges: &'a BTreeSet<String>,
    /// Chat identities whose HEAD is in the running generation with an unmodified worktree. Absent
    /// both when moved on and when unreadable, so check membership as permission rather than
    /// absence as veto to avoid false Active.
    pub(crate) unmoved: &'a BTreeSet<String>,
}

/// Preview state from the attached host, which confirms with the broker every second and pairs the
/// loaded commit with its own worktree check in one snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewStanding {
    NotLoaded,
    /// The preview is loaded and the chat stands exactly on the commit Try
    /// loaded, with nothing changed around it.
    Held,
    /// The preview is loaded, but the chat has committed or edited past the
    /// commit it was built from, or its host could not read what it holds.
    Outgrown,
    /// The preview is loaded and its host is too old to name the commit it
    /// was built from, so whether the chat has moved past it is measured
    /// against the running generation the way a landing is.
    Unnamed,
}

/// Preview state bypasses the broker generation record because it lags ~1m and never tracks
/// app-only previews.
pub(crate) fn chat_change_is_running(entry: &ChatEntry, running: RunningGeneration<'_>) -> bool {
    change_is_running(
        entry.identity(),
        entry.preview_standing(),
        entry.chat.merged.as_deref(),
        running,
    )
}

pub(crate) fn change_is_running(
    identity: &str,
    preview: PreviewStanding,
    merged: Option<&str>,
    running: RunningGeneration<'_>,
) -> bool {
    match preview {
        PreviewStanding::Held => true,
        PreviewStanding::Unnamed => running.unmoved.contains(identity),
        PreviewStanding::NotLoaded | PreviewStanding::Outgrown => {
            merged.is_some_and(|oid| running.merges.contains(oid))
                && running.unmoved.contains(identity)
        }
    }
}

/// Warning colour for an archived row's unreclaimed checkout; shown only in Archive view and never
/// for workspaces the person opted to keep.
#[cfg(test)]
fn archived_workspace_warning_color(
    archive_open: bool,
    archived: bool,
    workspace_present: bool,
) -> Option<Color> {
    if archive_open && archived && workspace_present {
        Some(themed(|palette| palette.sidebar.archived_workspace_warning))
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatLeadingIndicator {
    PendingConfirmation,
    ArchivedWorkspaceWarning,
    CandidateAdvisory,
    Excused,
    Status,
}

/// Leading row indicator; an excuse only replaces the ordinary status disc it quiets and never
/// outranks waiting confirmation/question cards or archive-reclaim warnings.
pub(crate) const fn chat_leading_indicator(
    pending_confirmation: bool,
    archive_open: bool,
    archived: bool,
    workspace_unreclaimed: bool,
    candidate_advisory: bool,
    excused: bool,
) -> ChatLeadingIndicator {
    if pending_confirmation {
        ChatLeadingIndicator::PendingConfirmation
    } else if archive_open && archived && workspace_unreclaimed {
        ChatLeadingIndicator::ArchivedWorkspaceWarning
    } else if candidate_advisory {
        ChatLeadingIndicator::CandidateAdvisory
    } else if excused {
        ChatLeadingIndicator::Excused
    } else {
        ChatLeadingIndicator::Status
    }
}

/// Paints the leading status disc, excused ring, or attention sign on one shared centre so state
/// changes never shift the title or coordinator fold triangle.
pub(crate) fn render_chat_leading_indicator(
    canvas: &mut Canvas<'_>,
    indent: i32,
    y: i32,
    indicator: ChatLeadingIndicator,
    status: Color,
    background: Color,
) {
    let theme = mutator_theme();
    let left = SIDEBAR_PADDING + indent;
    let center = (left as f32 + 16.5, y as f32 + 23.5);
    let disc_radius = theme.shape().sidebar.status_disc;
    match indicator {
        ChatLeadingIndicator::PendingConfirmation => {
            render_chat_attention_sign(
                canvas,
                center,
                theme.color(theme.palette().sidebar.pending_confirmation),
            );
        }
        ChatLeadingIndicator::ArchivedWorkspaceWarning => {
            render_chat_attention_sign(
                canvas,
                center,
                theme.color(theme.palette().sidebar.archived_workspace_warning),
            );
        }
        ChatLeadingIndicator::CandidateAdvisory => {
            render_chat_attention_sign(canvas, center, gate_warning_accent_color());
        }
        ChatLeadingIndicator::Excused => {
            rounded_rect(
                canvas,
                left + 12,
                y + 19,
                9,
                9,
                disc_radius,
                mix_color(status, background, 0.4),
            );
            rounded_rect(canvas, left + 14, y + 21, 5, 5, disc_radius - 2, background);
        }
        ChatLeadingIndicator::Status => {
            rounded_rect(canvas, left + 12, y + 19, 9, 9, disc_radius, status);
        }
    }
}

pub(crate) fn render_chat_attention_sign(
    canvas: &mut Canvas<'_>,
    center: (f32, f32),
    color: Color,
) {
    let theme = mutator_theme();
    let sign_radius = theme.shape().sidebar.chat_attention_sign.0;
    let radius = sign_radius * seeddesk_ui::appearance::metric(12) as f32 / 12.0;
    let (x, y) = center;
    let area = Area {
        x: (x - radius).floor() as i32,
        y: (y - radius).floor() as i32,
        width: (radius * 2.0).ceil() as i32 + 1,
        height: (radius * 2.0).ceil() as i32 + 1,
    };
    blend_shape(
        canvas,
        area,
        i32::MIN,
        i32::MAX,
        color,
        &[x, y, radius],
        |px, py| circle_distance(px, py, x, y, radius),
    );
    let unit = radius / sign_radius;
    let ink = theme.color(theme.palette().sidebar.chat_sign_ink);
    // The mark is cut into the disc, so high contrast presents it as an area
    // against the disc's mark: under either scheme the two keep apart.
    canvas.inked(seeddesk_ui::appearance::Ink::Fill, |canvas| {
        blend_shape(
            canvas,
            area,
            i32::MIN,
            i32::MAX,
            ink,
            &[x, y, radius, 1.0],
            |px, py| {
                segment_distance(
                    px,
                    py,
                    (x, y - 4.0 * unit),
                    (x, y + 0.6 * unit),
                    1.05 * unit,
                )
                .min(circle_distance(px, py, x, y + 3.6 * unit, 1.2 * unit))
            },
        );
    });
}

pub(crate) fn render_chat_merge_badge(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    y: i32,
    indicator: ChatMergeIndicator,
) {
    let theme = mutator_theme();
    rounded_rect(
        canvas,
        x,
        y,
        CHAT_MERGE_DISC_SIZE,
        CHAT_MERGE_DISC_SIZE,
        CHAT_MERGE_DISC_SIZE / 2,
        indicator.color(),
    );
    draw_centered_text(
        canvas,
        font,
        x + CHAT_MERGE_DISC_SIZE / 2,
        y + 12,
        indicator.glyph(),
        theme.text(theme.typography().sidebar.chat_row_line),
        theme.color(theme.palette().sidebar.chat_sign_ink),
    );
}

pub(crate) fn render_chat_quarantine_warnings(
    canvas: &mut Canvas<'_>,
    font: &Font,
    right: i32,
    y: i32,
    count: u64,
) {
    let theme = mutator_theme();
    let size = theme.text(theme.typography().sidebar.chat_row_line);
    let label = if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    };
    let width =
        (text_width(font.heading(), &label, size).ceil() as i32 + 8).max(CHAT_MERGE_DISC_SIZE);
    rounded_rect(
        canvas,
        right - width,
        y,
        width,
        CHAT_MERGE_DISC_SIZE,
        CHAT_MERGE_DISC_SIZE / 2,
        theme.color(theme.palette().header.notice),
    );
    draw_centered_text(
        canvas,
        font.heading(),
        right - width / 2,
        y + 12,
        &label,
        size,
        theme.color(theme.palette().header.notice_text),
    );
}

pub(crate) fn chat_row_merge_indicator(
    view: &MutatorView,
    entry: &ChatEntry,
) -> Option<ChatMergeIndicator> {
    ChatMergeIndicator::for_chat(
        view.merge_manager.snapshot.as_deref(),
        entry.identity(),
        entry.chat.merged.is_some(),
        chat_change_is_running(entry, view.running_generation),
    )
}

pub(crate) fn chat_row_leading_indicator(
    view: &MutatorView,
    entry: &ChatEntry,
) -> ChatLeadingIndicator {
    chat_leading_indicator(
        entry.awaits_person_card(),
        view.archive_open,
        entry.chat.archived,
        entry.workspace_is_unreclaimed(),
        entry.candidate_advisory().is_some(),
        entry.chat.excuse.is_some(),
    )
}

pub(crate) fn chat_row_background(carried: bool, active: bool, high_priority: bool) -> Color {
    let theme = mutator_theme();
    let sidebar = &theme.palette().sidebar;
    let fill = theme.color(match (carried, active) {
        (true, _) => sidebar.row_carried,
        (false, true) => sidebar.row_selected,
        (false, false) => sidebar.row_fill,
    });
    if high_priority {
        mix_color(
            fill,
            theme.color(sidebar.chat_high_priority),
            CHAT_HIGH_PRIORITY_TINT,
        )
    } else {
        fill
    }
}

/// Paint one sidebar chat row at `y`: its fill, its leading sign with the
/// gate mark above it, and then either the name being typed into it or the
/// chat's title with its merge badge over the line of its model, glyphs and
/// figures. `carried` lifts the
/// row a drag is holding over the list, `tree` says how far the row
/// stands in under a coordinator and whether it folds chats away, and
/// `tree_spend` is what a coordinator and the chats below it have cost
/// together, which its row shows in place of its own figure.
///
/// Everything the row says stands in one of three places — the leading
/// column, the badge at the end of the title, the second line — and all of it
/// is said again in words on the card the row raises when the pointer rests
/// on it (`chat_card.rs`).
#[allow(clippy::too_many_arguments)]
pub(in crate::ui::view) fn render_chat_row(
    canvas: &mut Canvas<'_>,
    font: &Font,
    y: i32,
    view: &MutatorView,
    index: usize,
    carried: bool,
    tree: ChatRowTree,
    tree_spend: Option<&TreeSpend>,
) {
    let theme = mutator_theme();
    let row_height = theme.metric(theme.spacing().sidebar.chat_row_height);
    let entry = &view.chats[index];
    let panel_open = view.manager_open || view.settings_open;
    let active = chat_row_highlighted(view.active_chat, panel_open, index)
        || (!panel_open && view.selected_chats.contains(&index));
    // The row's own fill is what an excused chat's hollow status ring and a
    // VM lab's monitor screen are cut out of, so both are told which it is.
    let background = chat_row_background(carried, active, entry.chat.high_priority);
    let indent = tree.indent;
    let left = SIDEBAR_PADDING + indent;
    let sidebar = view.sidebar_width;
    let row_width = sidebar - SIDEBAR_PADDING * 2 - indent;
    rounded_rect(
        canvas,
        left,
        y,
        row_width,
        row_height,
        theme.shape().sidebar.row,
        background,
    );
    let (_, status) = entry.status_line(view.now_unix_ms);
    render_chat_leading_indicator(
        canvas,
        indent,
        y,
        chat_row_leading_indicator(view, entry),
        status,
        background,
    );
    // Gate mark stands above the status indicator and intentionally stays visible while the row is
    // being renamed.
    if let Some(gate) = chat_gate_glyph(entry) {
        render_chat_gate_mark(canvas, indent, y, gate);
    }
    if let Some(collapsed) = tree.folds {
        render_chat_tree_toggle(canvas, left, y, collapsed);
    }
    // The open rename field owns the whole row, its hover-control band
    // included, so the control is not drawn over the typed name.
    let renaming = matches!(view.rename, Some((rename_index, _)) if rename_index == index);
    let hovered = !renaming && view.picker.is_none() && view.hovered_chat == Some(index);
    match view.rename {
        Some((rename_index, editor)) if rename_index == index => {
            render_rename_field(
                canvas,
                sidebar,
                indent,
                font,
                y,
                entry,
                editor,
                view.caret_visible,
            );
        }
        _ => {
            let merge_indicator = chat_row_merge_indicator(view, entry);
            // A Quarantine chat with something to look at counts it where a
            // merge badge would stand; its work never merges, so the two
            // never want the slot together.
            let warnings = entry
                .is_quarantined()
                .then(|| entry.quarantine_warnings().total_warnings())
                .filter(|count| *count > 0);
            let title_size = theme.text(theme.typography().sidebar.chat_title);
            draw_fitted_text(
                canvas,
                font,
                left + CHAT_ROW_TEXT_LEFT,
                y + CHAT_ROW_TITLE_BASELINE,
                &entry.chat.title(),
                chat_title_room(
                    sidebar - indent,
                    hovered,
                    merge_indicator.is_some() || warnings.is_some(),
                ),
                title_size,
                theme.color(if active {
                    theme.palette().sidebar.row_title_selected
                } else {
                    theme.palette().sidebar.row_title
                }),
            );
            render_chat_row_strip(
                canvas,
                font,
                y,
                background,
                &chat_row_line(
                    font,
                    sidebar,
                    indent,
                    y,
                    hovered,
                    entry,
                    tree_spend,
                    merge_indicator,
                ),
            );
            if let Some(count) = warnings.filter(|_| !hovered) {
                render_chat_quarantine_warnings(
                    canvas,
                    font,
                    sidebar - SIDEBAR_PADDING - 10,
                    y + CHAT_MERGE_DISC_TOP,
                    count,
                );
            }
            if let Some(indicator) = merge_indicator {
                // Merge lifecycle progression: Conflict -> Queued (resolved) -> Merged (in merge
                // area) -> Canon (published) -> Active (running on desktop).
                render_chat_merge_badge(
                    canvas,
                    font,
                    sidebar - SIDEBAR_PADDING - 26,
                    y + CHAT_MERGE_DISC_TOP,
                    indicator,
                );
            }
        }
    }
    if let Some(plan) = chat_plan_summary(&|identity| view.chat_by_identity(identity), entry) {
        render_chat_row_plan_bar(
            canvas,
            left + CHAT_ROW_TEXT_LEFT,
            left + row_width - CHAT_ROW_TEXT_LEFT / 2,
            y + chat_row_height(),
            &plan,
        );
    }
    if hovered {
        render_chat_row_button(canvas, sidebar, font, y, view.archive_open);
    }
    render_chat_row_reactions(canvas, font, view, entry, left, y, row_width);
}

fn render_chat_row_reactions(
    canvas: &mut Canvas<'_>,
    font: &Font,
    view: &MutatorView,
    entry: &ChatEntry,
    left: i32,
    y: i32,
    row_width: i32,
) {
    use seeddesk_ui::appearance::skin::{reaction, Area as SkinArea, Corner, Corners};
    use seeddesk_ui::appearance::theme::reactions::MutatorEvent;
    for playing in view
        .chat_reactions
        .iter()
        .filter(|playing| playing.chat == entry.identity())
    {
        let (corners, fallback) = seeddesk_ui::appearance::theme::with(|theme| {
            let status = &theme.palette.mutator.status;
            (
                Corners::all(Corner::themed(
                    &theme.shape,
                    theme.shape.mutator.sidebar.row as f32,
                )),
                match playing.event {
                    MutatorEvent::GatePassed | MutatorEvent::Merged => status.landed,
                    MutatorEvent::GateFailed => status.failed,
                    MutatorEvent::Question | MutatorEvent::Flaky => status.attention,
                },
            )
        });
        reaction::draw(
            &mut crate::CanvasPainter::new(canvas).with_font(font),
            &playing.reaction,
            SkinArea::new(left, y, row_width, chat_row_height()),
            corners,
            playing.elapsed_micros,
            fallback,
            crate::frontend::stamp_word(playing.event),
            playing.seed,
        );
    }
}

/// The second line of the row of the chat `entry` at `row_top`, in a
/// sidebar `sidebar` wide and `indent` in under a coordinator: the model it
/// runs on, its glyphs and, unless the pointer rests on the row and its
/// hover control owns that end, its figures ([`chat_row_strip`]). A
/// coordinator's cost is `tree_spend`, its own and its tree's together.
#[allow(clippy::too_many_arguments)]
pub(crate) fn chat_row_line(
    font: &Font,
    sidebar: i32,
    indent: i32,
    row_top: i32,
    hovered: bool,
    entry: &ChatEntry,
    tree_spend: Option<&TreeSpend>,
    merge: Option<ChatMergeIndicator>,
) -> Vec<ChatRowPlaced> {
    let left = SIDEBAR_PADDING + indent + CHAT_ROW_TEXT_LEFT;
    // Right-aligned disk and cost figures (coordinator cost covers its whole tree); hovered rows
    // omit figures and stop short of the hover button band.
    let (right, figures) = if hovered {
        (
            chat_row_button_band(sidebar, row_top).x - CHAT_GLYPH_GAP,
            Vec::new(),
        )
    } else {
        (
            sidebar - SIDEBAR_PADDING - CHAT_ROW_LINE_END_INSET,
            [
                entry.shared.storage.compact_label(),
                match tree_spend {
                    Some(tree) if tree.unreadable > 0 => tree.label(),
                    Some(tree) => tree.spend.compact_label(),
                    None if entry.chat.spend_availability.unreadable() => {
                        Some(text("unreadable").to_owned())
                    }
                    None => entry.chat.spend.compact_label(),
                },
            ]
            .into_iter()
            .flatten()
            .collect(),
        )
    };
    let model = match entry.quarantine() {
        Some(identity) => crate::frontend::quarantine::quarantine_row_model_label(
            identity,
            entry.chat.agent.short_label(),
        ),
        None => entry.chat.agent.short_label().to_owned(),
    };
    chat_row_strip(
        font,
        left,
        right,
        (&model, entry.chat.agent.accent()),
        &chat_row_glyphs(entry, merge),
        &figures,
    )
}

const CARRIED_STACK_PEEK: i32 = 6;
const CARRIED_STACK_PEEK_INSET: i32 = 8;
const CARRIED_STACK_COUNT_PADDING: i32 = 8;
const CARRIED_STACK_COUNT_INSET: i32 = 10;

pub(crate) fn carried_stack_count_label(chats: usize) -> String {
    plural_message(
        "selection.chats",
        chats as u64,
        &[("count", &chats.to_string())],
    )
}

/// Paints dragged chats as a stack; `held` includes folded descendants so coordinator stack depth
/// and count cover the full tree, and fan-out brackets wrap the stack.
pub(in crate::ui::view) fn render_carried_chat_stack(
    canvas: &mut Canvas<'_>,
    font: &Font,
    view: &MutatorView,
    carried: &CarriedChatsView,
    held: &[usize],
) {
    let theme = mutator_theme();
    let sidebar_palette = &theme.palette().sidebar;
    let sidebar_spacing = &theme.spacing().sidebar;
    let stack_cards = [
        theme.color(sidebar_palette.carried_stack_near),
        theme.color(sidebar_palette.carried_stack_far),
    ];
    let row_height = theme.metric(sidebar_spacing.chat_row_height);
    let top = carried.top;
    let behind = held.len().saturating_sub(1).min(stack_cards.len());
    let depth = i32::try_from(behind).unwrap_or(0) * CARRIED_STACK_PEEK;
    // Fan-out bracket follows the shallowest (outermost) chats in the stack, wrapping all
    // descendants under them regardless of folding.
    let tree: Vec<TreeChat<'_>> = view.chats.iter().map(TreeChat::of).collect();
    let depths = arranged_chat_depths(&tree);
    let depth_of = |index: usize| depths.get(index).copied().unwrap_or(0);
    let shallowest = held.iter().copied().map(depth_of).min();
    let outermost: Vec<usize> = held
        .iter()
        .copied()
        .filter(|&index| Some(depth_of(index)) == shallowest)
        .collect();
    let group = outermost
        .first()
        .and_then(|&index| view.chats[index].chat.group.as_deref())
        .filter(|group| {
            outermost.len() > 1
                && outermost
                    .iter()
                    .all(|&index| view.chats[index].chat.group.as_deref() == Some(*group))
        });
    if let Some(group) = group {
        render_chat_stack_bracket(
            canvas,
            view.sidebar_width,
            top,
            row_height + depth,
            chat_group_color(group),
        );
    }
    let row_width = view.sidebar_width - SIDEBAR_PADDING * 2;
    let row_radius = theme.shape().sidebar.row;
    for (card, fill) in stack_cards.iter().enumerate().take(behind).rev() {
        let card = i32::try_from(card).unwrap_or(0) + 1;
        let inset = card * CARRIED_STACK_PEEK_INSET;
        rounded_rect(
            canvas,
            SIDEBAR_PADDING + inset,
            top + card * CARRIED_STACK_PEEK,
            (row_width - inset * 2).max(1),
            row_height,
            row_radius,
            *fill,
        );
    }
    // Carried stack renders unindented and unfolded at the sidebar edge while still passing
    // `tree_spends` for coordinator total cost.
    let tree_spends = view
        .tree_spends
        .clone()
        .unwrap_or_else(|| std::sync::Arc::new(tree_spends(view.chats)));
    render_chat_row(
        canvas,
        font,
        top,
        view,
        carried.pressed,
        true,
        ChatRowTree::default(),
        tree_spends.get(&carried.pressed),
    );
    if held.len() < 2 {
        return;
    }
    let label = carried_stack_count_label(held.len());
    let size = theme.text(theme.typography().sidebar.carried_stack_count);
    let width = (text_width(font, &label, size).ceil() as i32)
        .saturating_add(CARRIED_STACK_COUNT_PADDING * 2)
        .min(row_width.max(1));
    let height = theme.metric(sidebar_spacing.carried_stack_count_height);
    let x = (SIDEBAR_PADDING + row_width - CARRIED_STACK_COUNT_INSET - width).max(SIDEBAR_PADDING);
    let y = top - height / 2;
    rounded_rect(
        canvas,
        x,
        y,
        width,
        height,
        height / 2,
        chat_badge_accent_color(),
    );
    draw_centered_text(
        canvas,
        font,
        x + width / 2,
        y + theme.metric(sidebar_spacing.carried_stack_count_baseline),
        &label,
        size,
        theme.color(sidebar_palette.carried_stack_count_text),
    );
}

/// Available title width: hovered rows stop before CHAT_ROW_BUTTON_BAND (which covers the merge
/// disc); unhovered rows stop before the merge disc if shown.
pub(crate) fn chat_title_room(sidebar: i32, hovered: bool, merge_indicator: bool) -> i32 {
    if hovered {
        sidebar - SIDEBAR_PADDING - CHAT_ROW_BUTTON_BAND - (SIDEBAR_PADDING + 32) - 4
    } else {
        sidebar - SIDEBAR_PADDING * 2 - 48 - if merge_indicator { 26 } else { 0 }
    }
}

fn render_chat_row_button(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    font: &Font,
    row_top: i32,
    archive_open: bool,
) {
    let theme = mutator_theme();
    let area = chat_row_button_area(sidebar, row_top);
    draw_skinned_button(
        canvas,
        font,
        area,
        &looks::sidebar::row_button(),
        State::REST,
        area.y + area.height - 6,
        if archive_open { "\u{21ba}" } else { "\u{d7}" },
        theme.text(theme.typography().sidebar.row_button),
        theme.color(theme.palette().sidebar.row_button_glyph),
    );
}

pub(in crate::ui::view) fn render_archive_toggle(
    canvas: &mut Canvas<'_>,
    height: i32,
    font: &Font,
    view: &MutatorView,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().sidebar;
    let typography = &theme.typography().sidebar;
    let area = archive_toggle_area(
        view.sidebar_width,
        u32::try_from(height).unwrap_or(u32::MAX),
        view.maintainer_mode,
    );
    skins::on(canvas).button(
        area,
        &looks::sidebar::pinned_row(view.archive_open),
        State::REST.pressed(view.archive_open),
    );
    draw_text(
        canvas,
        font,
        SIDEBAR_PADDING + 18,
        area.y + 25,
        text("Archive"),
        theme.text(typography.archive_label),
        theme.color(if view.archive_open {
            palette.row_title_selected
        } else {
            palette.row_title
        }),
    );
    let archived_count = view
        .chats
        .iter()
        .filter(|entry| entry.chat.archived && !entry.chat.deleting)
        .count();
    // While the archive is still arriving the store's listing knows its size
    // before the window has read every chat in it.
    let archived_count = view
        .archive_arriving
        .map_or(archived_count, |listed| listed.max(archived_count))
        .to_string();
    let count_right = if view.archive_open {
        archive_workspace_filter_band(
            view.sidebar_width,
            u32::try_from(height).unwrap_or(u32::MAX),
            view.maintainer_mode,
        )
        .x
        .saturating_sub(10)
    } else {
        // The row's own edge, short of the Release Gate's square where that
        // shares it.
        area.x + area.width - 18
    };
    let count_size = theme.text(typography.archive_count);
    draw_text(
        canvas,
        font,
        count_right - text_width(font, &archived_count, count_size).round() as i32,
        area.y + 25,
        &archived_count,
        count_size,
        theme.color(palette.archive_count),
    );
    if view.archive_open {
        let filter = archive_workspace_filter_area(
            view.sidebar_width,
            u32::try_from(height).unwrap_or(u32::MAX),
            view.maintainer_mode,
        );
        skins::on(canvas).button(
            filter,
            &looks::sidebar::archive_filter(view.archive_workspaces_only),
            State::REST.selected(view.archive_workspaces_only),
        );
        draw_text(
            canvas,
            font,
            filter.x + 10,
            filter.y + 20,
            "!",
            theme.text(typography.archive_filter_mark),
            theme.color(if view.archive_workspaces_only {
                palette.archive_filter_mark_on
            } else {
                palette.archived_workspace_warning
            }),
        );
        draw_text(
            canvas,
            font,
            filter.x + 25,
            filter.y + 19,
            text("only"),
            theme.text(typography.archive_filter_label),
            theme.color(if view.archive_workspaces_only {
                palette.archive_filter_label_on
            } else {
                palette.archive_filter_label
            }),
        );
    }
}

/// One sidebar chat row while its name is being typed: an inset field in
/// place of the title, the fallback title as the empty field's placeholder,
/// and the keys that end the rename in place of the backend label.
#[allow(clippy::too_many_arguments)]
fn render_rename_field(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    indent: i32,
    font: &Font,
    row_top: i32,
    entry: &ChatEntry,
    editor: &Editor,
    caret_visible: bool,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().sidebar;
    let typography = &theme.typography().sidebar;
    let title_size = theme.text(typography.chat_title);
    let left = SIDEBAR_PADDING + indent;
    let sidebar = sidebar - indent;
    skins::on(canvas).field(
        Area {
            x: left + 26,
            y: row_top + 7,
            width: sidebar - SIDEBAR_PADDING * 2 - 32,
            height: 24,
        },
        &looks::sidebar::rename_field(),
        State::REST.focused(true),
    );
    let text_left = left + 32;
    if editor.text().is_empty() {
        draw_fitted_text(
            canvas,
            font,
            text_left,
            row_top + 24,
            &entry.chat.fallback_title(),
            rename_text_width(sidebar),
            title_size,
            theme.color(palette.rename_placeholder),
        );
    }
    crate::ui::paint::text_layout::paint_editor(
        canvas,
        font,
        editor,
        Area {
            x: text_left,
            y: row_top + 10,
            width: rename_text_width(sidebar),
            height: 18,
        },
        row_top + 24,
        title_size,
        theme.color(palette.rename_text),
        caret_visible,
    );
    draw_text(
        canvas,
        font,
        text_left,
        row_top + 39,
        text("Enter saves / retries · Esc cancels"),
        theme.text(typography.rename_hint),
        theme.color(palette.rename_hint),
    );
}
/// Where the triangle at the end of **Stop counting for…** starts, in the
/// `row` it ends: its tip stands as far in from the row's right as the label
/// stands from its left.
fn excuse_row_triangle_left(row: Area) -> i32 {
    row.x + row.width - CHAT_MENU_TEXT_LEFT - seeddesk_ui::appearance::metric(8)
}

pub(in crate::ui::view) fn render_chat_menu(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    menu: &ChatMenu,
    hovered: Option<ChatMenuItem>,
) {
    let layout = chat_menu_layout(menu, width, height);
    let on_menu = hovered.filter(|item| layout.items.iter().any(|(row, _)| row == item));
    let lit = match layout.lengths {
        Some(_) => on_menu.or(Some(ChatMenuItem::Excuse)),
        None => on_menu,
    };
    render_popup_menu_dimming(
        canvas,
        font,
        layout.card,
        &layout.items,
        lit,
        ChatMenuItem::label,
        |item| menu.disabled.contains(&item),
    );
    if let Some(&(item, row)) = layout
        .items
        .iter()
        .find(|(item, _)| *item == ChatMenuItem::Excuse)
    {
        draw_chevron(
            canvas,
            excuse_row_triangle_left(row),
            row.y + row.height / 2,
            false,
            if menu.disabled.contains(&item) {
                themed(|palette| palette.menu.disabled_text)
            } else {
                chat_menu_text_color()
            },
            row.y,
            row.y + row.height,
        );
    }
    if let Some((card, lengths)) = &layout.lengths {
        render_popup_menu(canvas, font, *card, lengths, hovered, ChatMenuItem::label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn a_carried_chat_badge_stays_wholly_inside_the_window() {
        let window = (900, 700);
        let badge = (240, widget_badge_height());
        for pointer in [(-500, -500), (0, 0), (450, 350), (2_000, 2_000)] {
            let area = chat_link_drag_badge_area(pointer, window.0, window.1, badge);
            assert!(area.x >= CHAT_LINK_DRAG_MARGIN && area.y >= CHAT_LINK_DRAG_MARGIN);
            assert!(area.x + area.width <= window.0 - CHAT_LINK_DRAG_MARGIN);
            assert!(area.y + area.height <= window.1 - CHAT_LINK_DRAG_MARGIN);
        }
        let tiny = chat_link_drag_badge_area((200, 200), 20, 18, (240, 30));
        assert_eq!(
            tiny,
            Area {
                x: CHAT_LINK_DRAG_MARGIN,
                y: CHAT_LINK_DRAG_MARGIN,
                width: 4,
                height: 2,
            }
        );
    }

    #[test]
    fn the_merge_disc_ends_above_the_rows_second_line() {
        const { assert!(CHAT_MERGE_DISC_TOP + CHAT_MERGE_DISC_SIZE <= CHAT_GLYPH_TOP) };
        assert!(CHAT_GLYPH_TOP + chat_glyph_size() + 2 <= chat_row_height());
    }

    #[test]
    fn a_high_priority_row_is_tinted_red_in_every_state_and_keeps_its_states_apart() {
        for (carried, active) in [(false, false), (false, true), (true, false)] {
            let plain = chat_row_background(carried, active, false);
            let marked = chat_row_background(carried, active, true);
            assert_ne!(plain, marked, "carried {carried}, active {active}");
            let rise = |marked: u8, plain: u8| i32::from(marked) - i32::from(plain);
            assert!(
                rise(marked.0, plain.0) > rise(marked.1, plain.1)
                    && rise(marked.0, plain.0) > rise(marked.2, plain.2),
                "the tint is toward red: {plain:?} -> {marked:?}"
            );
        }
        assert_ne!(
            chat_row_background(false, true, true),
            chat_row_background(false, false, true),
            "an open Priority chat is still told from the ones beside it"
        );
    }

    #[test]
    fn every_chat_read_at_once_gets_the_indicator_its_own_row_reads() {
        let chats = [
            "0000000000000000000000000000000a",
            "0000000000000000000000000000000b",
            "0000000000000000000000000000000c",
            "0000000000000000000000000000000d",
            "0000000000000000000000000000000e",
            "0000000000000000000000000000000f",
        ];
        let branch = |index: usize| format!("mutator/{}/chat-{index}", chats[index]);
        let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
        snapshot.proposals = vec![
            test_proposal(
                &branch(0),
                ProposalStatus::Conflict {
                    repositories: Vec::new(),
                    operation_id: "11111111-2222-4333-8444-555555555555".to_owned(),
                    integration_oid: "a".repeat(40),
                    notice: None,
                },
            ),
            test_proposal(&branch(1), ProposalStatus::Queued),
            test_proposal(
                &branch(2),
                ProposalStatus::Integrated {
                    integration_oid: "b".repeat(40),
                },
            ),
            test_proposal(
                &branch(2),
                ProposalStatus::Landed {
                    canonical_oid: "c".repeat(40),
                },
            ),
            test_proposal(
                &branch(3),
                ProposalStatus::Landed {
                    canonical_oid: "c".repeat(40),
                },
            ),
            test_proposal(&branch(4), ProposalStatus::Withdrawn),
            test_proposal("agent/example-mainbranch", ProposalStatus::Queued),
            test_proposal(
                &format!("mutator/{}/chat-", chats[5]),
                ProposalStatus::Queued,
            ),
        ];

        let stages = proposal_stages_by_chat(&snapshot);
        for identity in chats {
            for (landed, active) in [(false, false), (true, false), (false, true), (true, true)] {
                assert_eq!(
                    ChatMergeIndicator::for_stages(
                        stages.get(identity).copied().unwrap_or_default(),
                        landed,
                        active,
                    ),
                    ChatMergeIndicator::for_chat(Some(&snapshot), identity, landed, active),
                    "chat {identity} read with every other chat must read as its own row \
                     does (landed {landed}, active {active})"
                );
            }
        }
        assert_eq!(
            stages.get(chats[2]).copied(),
            Some(ChatProposalStages {
                integrated: true,
                landed: true,
                ..ChatProposalStages::default()
            }),
            "a chat with work at two stages keeps both"
        );
        assert!(
            !stages.contains_key(chats[5]),
            "a branch that names no chat is no chat's proposal"
        );
        assert_eq!(stages.len(), 5);
    }

    #[test]
    fn sidebar_merge_indicator_walks_the_queue_the_merge_area_and_the_canonical_checkout() {
        let identity = "0000000000000000000000000000000f";
        let other_identity = "00000000000000000000000000000010";
        let chat_id = format!("mutator/{identity}/chat-3");
        let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);

        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), identity, false, false),
            None,
            "a chat with no approved proposal has no merge indicator"
        );
        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), identity, true, false),
            Some(ChatMergeIndicator::Canon),
            "the durable historical marker remains the fallback"
        );

        for status in [
            ProposalStatus::Queued,
            ProposalStatus::Integrating,
            ProposalStatus::AwaitingConflictRepair {
                operation_id: "conflict".to_owned(),
            },
            ProposalStatus::AwaitingRepairApproval {
                operation_id: "repair".to_owned(),
                repaired_oid: "a".repeat(40),
            },
        ] {
            snapshot.proposals = vec![test_proposal(&chat_id, status)];
            assert_eq!(
                ChatMergeIndicator::for_chat(Some(&snapshot), identity, false, false),
                Some(ChatMergeIndicator::Queued),
                "every state short of the merge area stays visibly queued"
            );
            assert_eq!(
                ChatMergeIndicator::for_chat(Some(&snapshot), identity, true, true),
                Some(ChatMergeIndicator::Queued),
                "work still owed outranks both an older landing and a loaded preview"
            );
            assert_eq!(
                ChatMergeIndicator::for_chat(Some(&snapshot), other_identity, false, false),
                None,
                "one chat's proposal never marks another row"
            );
        }

        snapshot.proposals = vec![test_proposal(
            &chat_id,
            ProposalStatus::Conflict {
                repositories: Vec::new(),
                operation_id: "11111111-2222-4333-8444-555555555555".to_owned(),
                integration_oid: "a".repeat(40),
                notice: None,
            },
        )];
        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), identity, true, true),
            Some(ChatMergeIndicator::Conflict),
            "a conflict belongs to its chat and outranks every older lifecycle state"
        );

        snapshot.proposals = vec![test_proposal(
            &chat_id,
            ProposalStatus::Integrated {
                integration_oid: "b".repeat(40),
            },
        )];
        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), identity, false, false),
            Some(ChatMergeIndicator::Merged),
            "a proposal in the manager's integration commit is merged, not still queued"
        );
        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), identity, true, true),
            Some(ChatMergeIndicator::Merged),
            "the merge area is still work owed, so it outranks a landing and a preview"
        );
        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), other_identity, false, false),
            None,
            "one chat's integrated proposal never marks another row"
        );

        snapshot.proposals = vec![
            test_proposal(
                &chat_id,
                ProposalStatus::Integrated {
                    integration_oid: "b".repeat(40),
                },
            ),
            test_proposal(&chat_id, ProposalStatus::Queued),
        ];
        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), identity, true, true),
            Some(ChatMergeIndicator::Queued),
            "a chat with work at both stages reports the one that has furthest to go"
        );

        for status in [
            ProposalStatus::AwaitingApproval,
            ProposalStatus::Withdrawn,
            ProposalStatus::Blocked {
                reason: "terminal".to_owned(),
            },
        ] {
            snapshot.proposals = vec![test_proposal(&chat_id, status)];
            assert_eq!(
                ChatMergeIndicator::for_chat(Some(&snapshot), identity, false, false),
                None,
                "a proposal which was never queued or no longer waits is not queued"
            );
        }

        snapshot.proposals = vec![test_proposal(
            &chat_id,
            ProposalStatus::Landed {
                canonical_oid: "c".repeat(40),
            },
        )];
        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), identity, false, false),
            Some(ChatMergeIndicator::Canon),
            "the live manager state bridges the durable landing marker"
        );
        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), identity, true, false),
            Some(ChatMergeIndicator::Canon),
            "publication into the canonical checkout replaces the in-flight lifecycle"
        );
        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), identity, true, true),
            Some(ChatMergeIndicator::Active),
            "a landing the desktop has since loaded is running, not merely in canon"
        );
        assert_eq!(
            ChatMergeIndicator::for_chat(Some(&snapshot), identity, false, true),
            Some(ChatMergeIndicator::Active),
            "a preview loaded by Try is running before anything has landed"
        );
        assert_eq!(ChatMergeIndicator::Conflict.label(), "Conflict");
        assert_eq!(ChatMergeIndicator::Queued.label(), "Queued");
        assert_eq!(ChatMergeIndicator::Merged.label(), "Merged");
        assert_eq!(ChatMergeIndicator::Active.label(), "Active");
        assert_eq!(ChatMergeIndicator::Canon.label(), "Landed");
        let states = [
            ChatMergeIndicator::Conflict,
            ChatMergeIndicator::Queued,
            ChatMergeIndicator::Merged,
            ChatMergeIndicator::Active,
            ChatMergeIndicator::Canon,
        ];
        for (index, left) in states.iter().enumerate() {
            for right in &states[index + 1..] {
                assert_ne!(left.label(), right.label());
                assert_ne!(left.glyph(), right.glyph());
                assert_ne!(
                    left.color(),
                    right.color(),
                    "each state is told apart by its disc alone"
                );
            }
        }
    }

    /// Regression test: preview Active state must come from the host snapshot, not the broker's
    /// generation record, which lags reloads by up to a minute and left rows silent.
    #[test]
    fn a_preview_is_active_the_moment_its_host_reports_it_loaded() {
        let identity = "0000000000000000000000000000001a";
        let nothing = BTreeSet::new();
        let stale = RunningGeneration {
            merges: &nothing,
            unmoved: &nothing,
        };
        assert!(
            change_is_running(identity, PreviewStanding::Held, None, stale),
            "a chat standing exactly on its loaded preview is running it, whatever the record says"
        );
        assert_eq!(
            ChatMergeIndicator::for_chat(
                None,
                identity,
                false,
                change_is_running(identity, PreviewStanding::Held, None, stale),
            ),
            Some(ChatMergeIndicator::Active)
        );
        assert!(
            !change_is_running(identity, PreviewStanding::Outgrown, None, stale),
            "a chat that committed or edited past its preview is no longer the running one"
        );
        assert!(!change_is_running(
            identity,
            PreviewStanding::NotLoaded,
            None,
            stale
        ));
        assert!(
            !change_is_running(identity, PreviewStanding::Unnamed, None, stale),
            "a host too old to name its preview's commit leaves the row to the record"
        );

        let unmoved = BTreeSet::from([identity.to_owned()]);
        let caught_up = RunningGeneration {
            merges: &nothing,
            unmoved: &unmoved,
        };
        assert!(
            change_is_running(identity, PreviewStanding::Unnamed, None, caught_up),
            "and once the record names the preview, that older host's chat is running it"
        );
        assert!(
            !change_is_running(identity, PreviewStanding::Outgrown, None, caught_up),
            "the host's own reading of what the chat holds outranks a record that has yet to notice"
        );
    }

    /// Regression test: Active requires no uncommitted/unlanded worktree edits past the running
    /// generation (guards against a landed chat continuing to show Active after new local edits).
    #[test]
    fn a_row_says_active_only_while_the_chat_holds_nothing_the_desktop_lacks() {
        let (temporary, repository) = test_repository();
        let landed = checkout_git_stdout(&repository, &["rev-parse", "HEAD"], "read the landing")
            .unwrap()
            .trim()
            .to_owned();
        let identity = "0000000000000000000000000000001a";
        let branch = format!("mutator/{identity}/chat-3");
        let worktree = temporary.path().join("chat-worktree");
        run_git(
            &repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                worktree.to_str().unwrap(),
                &landed,
            ],
        );
        let chats = [ChatWorkLocation {
            app_landing_matches: true,
            identity: identity.to_owned(),
            branch,
            worktree: Some(worktree.clone()),
            claim: ActiveClaim::Landing(landed.clone()),
        }];

        let row = |generation: &str, merges: BTreeSet<String>| {
            let unmoved =
                chats_without_work_beyond_generation(&repository, generation, &chats, None).unmoved;
            ChatMergeIndicator::for_chat(
                None,
                identity,
                true,
                change_is_running(
                    identity,
                    PreviewStanding::NotLoaded,
                    Some(&landed),
                    RunningGeneration {
                        merges: &merges,
                        unmoved: &unmoved,
                    },
                ),
            )
        };
        let running = || BTreeSet::from([landed.clone()]);

        assert_eq!(
            row(&landed, running()),
            Some(ChatMergeIndicator::Active),
            "a chat standing exactly on its running landing is the chat the desktop runs"
        );

        seeddesk_atomic_file::write(worktree.join("second.rs"), "// a second change\n").unwrap();
        run_git(&worktree, &["add", "second.rs"]);
        run_git(&worktree, &["commit", "-q", "-m", "a second change"]);
        assert_eq!(
            row(&landed, running()),
            Some(ChatMergeIndicator::Canon),
            "a commit the generation was not built from is work the desktop is not running"
        );

        run_git(&worktree, &["reset", "-q", "--hard", &landed]);
        assert_eq!(
            row(&landed, running()),
            Some(ChatMergeIndicator::Active),
            "and dropping that commit again puts the chat back on what is loaded"
        );

        seeddesk_atomic_file::write(worktree.join("src/lib.rs"), "// edited, not committed\n")
            .unwrap();
        assert_eq!(
            row(&landed, running()),
            Some(ChatMergeIndicator::Canon),
            "an edit nobody has committed is still work beyond what the desktop has"
        );

        run_git(&worktree, &["checkout", "-q", "--", "src/lib.rs"]);
        seeddesk_atomic_file::write(worktree.join("untracked.rs"), "// never added\n").unwrap();
        assert_eq!(
            row(&landed, running()),
            Some(ChatMergeIndicator::Canon),
            "a file Git has never been told about is work beyond it too"
        );
        fs::remove_file(worktree.join("untracked.rs")).unwrap();

        assert_eq!(
            row(&landed, BTreeSet::new()),
            Some(ChatMergeIndicator::Canon),
            "a landing no running generation was built from was only ever Canon"
        );

        fs::remove_dir_all(&worktree).unwrap();
        assert_eq!(
            row(&landed, running()),
            Some(ChatMergeIndicator::Canon),
            "a worktree that cannot be read at all leaves the row unable to claim Active"
        );
    }

    #[test]
    fn the_widest_row_cuts_a_title_before_the_store_does() {
        let font = test_font();
        // What a row shows must be decided by the room the divider left it.
        // The store's own bound may therefore never be the smaller of the
        // two, in the widest sidebar, in the face's narrowest glyphs.
        let room = chat_title_room(MAX_SIDEBAR_WIDTH, false, false);
        let narrowest = (b'!'..=b'~')
            .map(|byte| {
                font.metrics(char::from(byte), chat_title_text_size())
                    .advance_width
            })
            .fold(f32::INFINITY, f32::min);
        assert!(narrowest > 0.0, "the face draws no zero-width printable");
        let most = (room as f32 / narrowest).ceil() as usize;
        assert!(
            CHAT_TITLE_MAX_CHARACTERS > most,
            "the widest row has room for {most} of the narrowest characters but the store keeps \
             only {CHAT_TITLE_MAX_CHARACTERS}, so a title would be cut by the store rather than \
             by the row: raise CHAT_TITLE_MAX_CHARACTERS"
        );
        let stored = chat_title_text(&"'".repeat(CHAT_TITLE_MAX_CHARACTERS));
        assert_eq!(stored.chars().count(), CHAT_TITLE_MAX_CHARACTERS);
        let drawn = fit_text_prefix(&font, &stored, room, chat_title_text_size());
        assert!(drawn.chars().count() < stored.chars().count());
    }

    #[test]
    fn an_archived_row_warns_in_red_until_its_workspace_path_is_deleted() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path().join("chat-worktree");
        assert!(
            !workspace_path_is_present(&workspace),
            "a path which never existed is already reclaimed"
        );

        fs::create_dir(&workspace).unwrap();
        assert!(workspace_path_is_present(&workspace));
        let warning = archived_workspace_warning_color(true, true, true)
            .expect("an archived chat retaining its workspace must warn");
        assert_eq!(
            warning,
            themed(|palette| palette.sidebar.archived_workspace_warning)
        );
        assert!(
            warning.0 > warning.1 && warning.0 > warning.2,
            "the warning is visibly red: {warning:?}"
        );
        for (archive_open, archived, workspace_present) in [
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            assert_eq!(
                archived_workspace_warning_color(archive_open, archived, workspace_present),
                None,
                "the marker belongs only to a retained workspace in the Archive view"
            );
        }

        fs::remove_dir(&workspace).unwrap();
        assert!(
            !workspace_path_is_present(&workspace),
            "the marker can clear as soon as cleanup removes the path"
        );
        std::os::unix::fs::symlink("missing-worktree", &workspace).unwrap();
        assert!(
            workspace_path_is_present(&workspace),
            "an unsafe replacement is not mistaken for successful workspace cleanup"
        );

        // Archive keeps what the person saved in a workspace chat's folder,
        // so such a folder no longer warns once cleanup took what was
        // SeedDesk's, while an ordinary chat's folder still counts.
        let kept = directory.path().join("chat-7-kept");
        fs::create_dir(&kept).unwrap();
        seeddesk_atomic_file::write(kept.join("notes.md"), "mine\n").unwrap();
        seeddesk_atomic_file::write(kept.join("AGENTS.md"), "generated\n").unwrap();
        assert!(crate::chat_workspace_is_present(&kept, true, true));
        fs::remove_file(kept.join("AGENTS.md")).unwrap();
        assert!(!crate::chat_workspace_is_present(&kept, true, true));
        assert!(crate::chat_workspace_is_present(&kept, true, false));
        assert!(crate::chat_workspace_is_present(&kept, false, true));
    }

    #[test]
    fn pending_confirmation_replaces_every_other_sidebar_leading_state() {
        assert_eq!(
            chat_leading_indicator(true, false, false, false, false, false),
            ChatLeadingIndicator::PendingConfirmation
        );
        assert_eq!(
            chat_leading_indicator(true, true, true, true, true, true),
            ChatLeadingIndicator::PendingConfirmation,
            "a trusted decision outranks the archived-workspace warning and an excuse"
        );
        assert_eq!(
            chat_leading_indicator(false, true, true, true, true, true),
            ChatLeadingIndicator::ArchivedWorkspaceWarning,
            "and so does an unreclaimed archived checkout, which the row alone reports"
        );
        assert_eq!(
            chat_leading_indicator(false, false, false, true, false, true),
            ChatLeadingIndicator::Excused,
            "an excused chat marks the slot the sign would otherwise have counted"
        );
        assert_eq!(
            chat_leading_indicator(false, false, false, true, false, false),
            ChatLeadingIndicator::Status,
            "clearing the decision restores the ordinary status slot immediately"
        );
        assert_eq!(
            chat_leading_indicator(false, false, false, true, true, true),
            ChatLeadingIndicator::CandidateAdvisory,
            "an accepted size advisory remains visible even when the chat is excused"
        );
    }

    #[test]
    fn the_chat_menu_offers_the_one_attention_move_the_chat_has_left() {
        let counted = chat_menu_items(
            ChatAgent::chosen(AgentModel::CodexSol),
            false,
            false,
            false,
            false,
            false,
            false,
        );
        let excused = chat_menu_items(
            ChatAgent::chosen(AgentModel::CodexSol),
            true,
            false,
            false,
            false,
            false,
            false,
        );
        assert_eq!(counted.last(), Some(&ChatMenuItem::Excuse));
        assert_eq!(excused.last(), Some(&ChatMenuItem::Count));
        assert_eq!(
            counted[..counted.len() - 1],
            excused[..excused.len() - 1],
            "and nothing else about the menu turns on it"
        );
        assert_eq!(ChatMenuItem::Excuse.label(), "Stop counting for…");
        assert_eq!(ChatMenuItem::Count.label(), "Count as waiting");
        assert_eq!(
            ExcuseLength::ALL.map(|length| ChatMenuItem::ExcuseFor(length).label()),
            ["1 minute", "5 minutes", "1 hour", "3 hours", "Forever"]
        );
        assert_eq!(
            ExcuseLength::ALL.map(ExcuseLength::duration),
            [
                Some(Duration::from_secs(60)),
                Some(Duration::from_secs(300)),
                Some(Duration::from_secs(3_600)),
                Some(Duration::from_secs(10_800)),
                None,
            ]
        );
        let mut names: Vec<&str> = [ChatMenuItem::Excuse, ChatMenuItem::Count]
            .into_iter()
            .chain(ExcuseLength::ALL.map(ChatMenuItem::ExcuseFor))
            .map(ChatMenuItem::diagnostic_name)
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names.len(),
            7,
            "the stream says which way the row went and for how long, as the sidebar's own \
             lines do"
        );
    }

    fn excuse_menu(at: (i32, i32), lengths_open: bool) -> ChatMenu {
        ChatMenu {
            text: None,
            chat: "the-chat".to_owned(),
            targets: vec!["the-chat".to_owned()],
            at,
            items: chat_menu_items(
                ChatAgent::chosen(AgentModel::CodexSol),
                false,
                false,
                false,
                false,
                false,
                false,
            ),
            disabled: Vec::new(),
            lengths_open,
        }
    }

    fn middle(area: Area) -> (f64, f64) {
        (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        )
    }

    #[test]
    fn stop_counting_opens_its_lengths_beside_the_row_that_asked() {
        let (width, height) = (1_200, 900);
        let closed = excuse_menu((60, 120), false);
        let layout = chat_menu_layout(&closed, width, height);
        assert!(layout.lengths.is_none());
        assert!(!closed.offers(ChatMenuItem::ExcuseFor(ExcuseLength::OneMinute)));
        let row = layout.area_of(ChatMenuItem::Excuse).unwrap();

        let open = excuse_menu((60, 120), true);
        let layout = chat_menu_layout(&open, width, height);
        let (card, lengths) = layout.lengths.clone().expect("the lengths stand open");
        assert_eq!(
            lengths.iter().map(|(item, _)| *item).collect::<Vec<_>>(),
            ExcuseLength::ALL.map(ChatMenuItem::ExcuseFor)
        );
        assert_eq!(card.x, layout.card.x + layout.card.width, "beside the menu");
        assert_eq!(
            lengths[0].1.y, row.y,
            "and level with the row that opened them"
        );
        for length in ExcuseLength::ALL {
            let item = ChatMenuItem::ExcuseFor(length);
            assert!(open.offers(item));
            let area = layout.area_of(item).unwrap();
            assert_eq!(
                chat_menu_target(&open, middle(area), width, height),
                Some(item)
            );
            assert!(layout.contains(middle(area).0, middle(area).1));
        }
        assert_eq!(
            chat_menu_target(&open, middle(row), width, height),
            Some(ChatMenuItem::Excuse),
            "the row stays where it was"
        );

        let cornered = excuse_menu((i32::try_from(width).unwrap(), 120), true);
        let layout = chat_menu_layout(&cornered, width, height);
        let (card, _) = layout.lengths.unwrap();
        assert_eq!(card.x + card.width, layout.card.x);

        for (tiny_width, tiny_height) in [(1, 1), (40, 40), (300, 200)] {
            let layout = chat_menu_layout(&excuse_menu((400, 400), true), tiny_width, tiny_height);
            let (card, lengths) = layout.lengths.unwrap();
            assert!(card.width >= 2 && card.height >= 2);
            for (_, area) in lengths {
                assert!(area.width >= 1 && area.height >= 1);
            }
        }
    }

    #[test]
    fn the_lengths_follow_the_pointer_as_a_submenu_does() {
        let (width, height) = (1_200, 900);
        let closed = excuse_menu((60, 120), false);
        let layout = chat_menu_layout(&closed, width, height);
        let row = layout.area_of(ChatMenuItem::Excuse).unwrap();
        let other = layout.area_of(ChatMenuItem::AutoMerge(true)).unwrap();
        assert_eq!(
            chat_menu_lengths_wanted(&closed, middle(row), width, height),
            Some(true)
        );
        assert_eq!(
            chat_menu_lengths_wanted(&closed, middle(other), width, height),
            Some(false)
        );

        let open = excuse_menu((60, 120), true);
        let layout = chat_menu_layout(&open, width, height);
        let (card, lengths) = layout.lengths.clone().unwrap();
        for position in [
            middle(lengths[2].1),
            (f64::from(card.x + 1), f64::from(card.y + 1)),
            (
                f64::from(layout.card.x + layout.card.width - 1),
                middle(row).1,
            ),
            (5.0, 5.0),
        ] {
            assert_eq!(
                chat_menu_lengths_wanted(&open, position, width, height),
                None,
                "{position:?}"
            );
        }
        assert_eq!(
            chat_menu_lengths_wanted(&open, middle(other), width, height),
            Some(false)
        );

        let mut refused = closed.clone();
        refused.disabled.push(ChatMenuItem::Excuse);
        assert_eq!(
            chat_menu_lengths_wanted(&refused, middle(row), width, height),
            Some(false)
        );
    }

    #[test]
    fn the_row_that_opens_the_lengths_ends_in_a_triangle() {
        let (width, height) = (600, 500);
        let font = test_font();
        let end_of_last_row = |label: &str, menu: &ChatMenu| {
            let mut pixels = vec![0_u8; width as usize * height as usize * 4];
            let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
            render_chat_menu(&mut canvas, width as u32, height as u32, &font, menu, None);
            crate::frontend::headless::frames::keep(label, &pixels, width as u32, height as u32);
            let layout = chat_menu_layout(menu, width as u32, height as u32);
            let (item, row) = *layout.items.last().unwrap();
            let right = row.x + row.width - CHAT_MENU_TEXT_LEFT;
            let brightest = (row.y..row.y + row.height)
                .flat_map(|y| {
                    (excuse_row_triangle_left(row)..=right)
                        .map(move |x| (y * width + x) as usize * 4 + 2)
                })
                .map(|red| pixels[red])
                .max()
                .unwrap();
            (item, row, brightest)
        };

        let disabled_text = themed(|palette| palette.menu.disabled_text);
        let counted = excuse_menu((10, 10), false);
        let (item, row, brightest) = end_of_last_row("counted", &counted);
        assert_eq!(item, ChatMenuItem::Excuse);
        assert!(
            brightest > disabled_text.0,
            "the triangle is drawn in the menu's text: {brightest}"
        );
        let label_end = row.x
            + CHAT_MENU_TEXT_LEFT
            + text_width(&font, item.label(), chat_menu_text_size()).ceil() as i32;
        assert!(
            label_end < excuse_row_triangle_left(row),
            "the label ends at {label_end}, before the triangle"
        );

        let mut refused = counted.clone();
        refused.disabled.push(ChatMenuItem::Excuse);
        let (_, _, brightest) = end_of_last_row("refused", &refused);
        assert!(
            brightest > chat_menu_fill_color().0 && brightest <= disabled_text.0,
            "a row that cannot be taken has a quiet triangle: {brightest}"
        );

        let mut excused = counted.clone();
        excused.items = chat_menu_items(
            ChatAgent::chosen(AgentModel::CodexSol),
            true,
            false,
            false,
            false,
            false,
            false,
        );
        let (item, _, brightest) = end_of_last_row("excused", &excused);
        assert_eq!(item, ChatMenuItem::Count);
        assert_eq!(
            brightest,
            chat_menu_fill_color().0,
            "nothing but the card where the triangle would be"
        );

        // And the lengths opened beside it, for anyone looking at the
        // pictures.
        let mut open = counted;
        open.lengths_open = true;
        end_of_last_row("lengths-open", &open);
    }

    #[test]
    fn a_child_chats_menu_merges_its_parent_in_and_nothing_else() {
        for (auto_merge, mixed) in [(false, false), (true, true)] {
            let agent = if mixed {
                ChatAgent::Mixed
            } else {
                ChatAgent::chosen(AgentModel::CodexSol)
            };
            let ordinary = chat_menu_items(agent, false, false, false, auto_merge, false, false);
            let child = child_chat_menu_items(ordinary.clone());
            let merges = ordinary
                .iter()
                .position(|item| matches!(item, ChatMenuItem::Merge(_)))
                .expect("an ordinary chat is offered its merges");
            assert_eq!(child[merges], ChatMenuItem::MergeParent);
            assert_eq!(
                child
                    .iter()
                    .filter(|item| matches!(
                        item,
                        ChatMenuItem::Merge(_) | ChatMenuItem::MergeParent
                    ))
                    .count(),
                1,
                "{child:?}"
            );
            assert!(
                !child
                    .iter()
                    .any(|item| matches!(item, ChatMenuItem::AutoMerge(_))),
                "{child:?}"
            );
            assert_eq!(
                child
                    .iter()
                    .filter(|item| **item != ChatMenuItem::MergeParent)
                    .collect::<Vec<_>>(),
                ordinary
                    .iter()
                    .filter(|item| !matches!(
                        item,
                        ChatMenuItem::Merge(_) | ChatMenuItem::AutoMerge(_)
                    ))
                    .collect::<Vec<_>>(),
                "nothing else about the menu turns on being a child"
            );
            assert_eq!(child_chat_menu_items(child.clone()), child);
        }
        assert_eq!(ChatMenuItem::MergeParent.label(), "Merge parent in");
        assert_eq!(ChatMenuItem::MergeParent.diagnostic_name(), "parent");
    }

    #[test]
    fn the_chat_menu_offers_the_one_priority_move_the_chat_has_left() {
        let ordinary = chat_menu_items(
            ChatAgent::chosen(AgentModel::CodexSol),
            false,
            false,
            false,
            false,
            false,
            false,
        );
        let marked = chat_menu_items(
            ChatAgent::chosen(AgentModel::CodexSol),
            false,
            true,
            false,
            false,
            false,
            false,
        );
        let row = ordinary
            .iter()
            .position(|item| *item == ChatMenuItem::Priority(true))
            .expect("an ordinary chat is offered the mark");
        assert_eq!(marked[row], ChatMenuItem::Priority(false));
        assert_eq!(
            (&ordinary[..row], &ordinary[row + 1..]),
            (&marked[..row], &marked[row + 1..]),
            "and nothing else about the menu turns on it"
        );
        assert_eq!(ChatMenuItem::Priority(true).label(), "Priority chat");
        assert_eq!(ChatMenuItem::Priority(false).label(), "Normal priority");
        assert_ne!(
            ChatMenuItem::Priority(true).diagnostic_name(),
            ChatMenuItem::Priority(false).diagnostic_name(),
            "the stream says which way the row went"
        );
    }

    #[test]
    fn the_chat_menu_offers_the_one_auto_merge_move_the_chat_has_left() {
        let ordinary = chat_menu_items(
            ChatAgent::chosen(AgentModel::CodexSol),
            false,
            false,
            false,
            false,
            false,
            false,
        );
        let marked = chat_menu_items(
            ChatAgent::chosen(AgentModel::CodexSol),
            false,
            false,
            false,
            true,
            false,
            false,
        );
        let row = ordinary
            .iter()
            .position(|item| *item == ChatMenuItem::AutoMerge(true))
            .expect("an ordinary chat is offered auto merge mode");
        assert_eq!(marked[row], ChatMenuItem::AutoMerge(false));
        assert_eq!(
            (&ordinary[..row], &ordinary[row + 1..]),
            (&marked[..row], &marked[row + 1..]),
            "and nothing else about the menu turns on it"
        );
        assert_eq!(ChatMenuItem::AutoMerge(true).label(), "Auto merge");
        assert_eq!(ChatMenuItem::AutoMerge(false).label(), "Stop auto merging");
        assert_ne!(
            ChatMenuItem::AutoMerge(true).diagnostic_name(),
            ChatMenuItem::AutoMerge(false).diagnostic_name(),
            "the stream says which way the row went"
        );
    }

    #[test]
    fn the_chat_menu_offers_the_one_keep_worktree_move_the_chat_has_left() {
        let agent = ChatAgent::chosen(AgentModel::CodexSol);
        let ordinary = chat_menu_items(agent, false, false, false, false, false, false);
        let kept = chat_menu_items(agent, false, false, false, false, true, false);
        let row = ordinary
            .iter()
            .position(|item| *item == ChatMenuItem::KeepWorktree(true))
            .expect("an ordinary chat is offered to keep its worktree on Archive");
        assert_eq!(kept[row], ChatMenuItem::KeepWorktree(false));
        assert_eq!(
            (&ordinary[..row], &ordinary[row + 1..]),
            (&kept[..row], &kept[row + 1..]),
            "and nothing else about the menu turns on it"
        );
        assert_eq!(
            ordinary[row - 1],
            ChatMenuItem::AutoMerge(true),
            "the row stands under auto merge, the other choice about where the chat's work goes"
        );
        assert!(
            child_chat_menu_items(ordinary).contains(&ChatMenuItem::KeepWorktree(true)),
            "a child's worktree is kept on Archive as any chat's is"
        );
        assert_eq!(
            ChatMenuItem::KeepWorktree(true).label(),
            "Keep worktree on Archive"
        );
        assert_eq!(
            ChatMenuItem::KeepWorktree(false).label(),
            "Stop keeping worktree on Archive"
        );
        assert_ne!(
            ChatMenuItem::KeepWorktree(true).diagnostic_name(),
            ChatMenuItem::KeepWorktree(false).diagnostic_name(),
            "the stream says which way the row went"
        );
    }

    #[test]
    fn the_chat_menu_offers_the_one_done_move_the_chat_has_left() {
        let agent = ChatAgent::chosen(AgentModel::CodexSol);
        let ordinary = chat_menu_items(agent, false, false, false, false, false, false);
        let done = chat_menu_items(agent, false, false, false, false, false, true);
        let row = ordinary
            .iter()
            .position(|item| *item == ChatMenuItem::Done(true))
            .expect("an ordinary chat is offered to be marked done");
        assert_eq!(done[row], ChatMenuItem::Done(false));
        assert_eq!(
            (&ordinary[..row], &ordinary[row + 1..]),
            (&done[..row], &done[row + 1..]),
            "and nothing else about the menu turns on it"
        );
        assert_eq!(
            (ordinary[row - 1], ordinary[row + 1]),
            (ChatMenuItem::KeepWorktree(true), ChatMenuItem::Excuse),
            "the row is the last about the chat, above the reader's own note"
        );
        assert!(
            child_chat_menu_items(ordinary).contains(&ChatMenuItem::Done(true)),
            "a child is marked done as any chat is"
        );
        assert_eq!(ChatMenuItem::Done(true).label(), "Mark done");
        assert_eq!(ChatMenuItem::Done(false).label(), "Mark not done");
        assert_ne!(
            ChatMenuItem::Done(true).diagnostic_name(),
            ChatMenuItem::Done(false).diagnostic_name(),
            "the stream says which way the row went"
        );
    }

    #[test]
    fn the_chat_menu_offers_the_one_queue_move_the_chat_has_left() {
        let main = chat_menu_items(
            ChatAgent::chosen(AgentModel::CodexSol),
            false,
            false,
            false,
            false,
            false,
            false,
        );
        let side = chat_menu_items(
            ChatAgent::chosen(AgentModel::CodexSol),
            false,
            false,
            true,
            false,
            false,
            false,
        );
        let row = main
            .iter()
            .position(|item| *item == ChatMenuItem::Queue(true))
            .expect("a chat in the main queue is offered the side queue");
        assert_eq!(side[row], ChatMenuItem::Queue(false));
        assert_eq!(
            main[row - 1],
            ChatMenuItem::Priority(true),
            "the queue row stands under the priority row, the other choice about the host's capacity"
        );
        assert_eq!(
            (&main[..row], &main[row + 1..]),
            (&side[..row], &side[row + 1..]),
            "and nothing else about the menu turns on it"
        );
        let marked_and_side = chat_menu_items(
            ChatAgent::chosen(AgentModel::CodexSol),
            false,
            true,
            true,
            false,
            false,
            false,
        );
        assert_eq!(
            (marked_and_side[row - 1], marked_and_side[row]),
            (ChatMenuItem::Priority(false), ChatMenuItem::Queue(false)),
            "the mark and the queue are two separate choices, all four pairs of them"
        );
        assert_eq!(ChatMenuItem::Queue(true).label(), "Move to side queue");
        assert_eq!(ChatMenuItem::Queue(false).label(), "Move to main queue");
        assert_ne!(
            ChatMenuItem::Queue(true).diagnostic_name(),
            ChatMenuItem::Queue(false).diagnostic_name(),
            "the stream says which way the row went"
        );
    }

    /// A click that abandons a pending new chat asks for the conversation it
    /// lands on. Landing on the one already open means going back to it, so
    /// that click must not be read as the second click that renames a row.
    #[test]
    fn abandoning_a_pending_chat_opens_the_row_instead_of_renaming_it() {
        assert!(chat_row_click_renames(Some(1), false, false, 1));
        assert!(!chat_row_click_renames(Some(1), false, true, 1));
        assert!(!chat_row_click_renames(Some(1), true, false, 1));
        assert!(!chat_row_click_renames(Some(1), false, false, 0));
        assert!(!chat_row_click_renames(None, false, false, 0));
    }
}

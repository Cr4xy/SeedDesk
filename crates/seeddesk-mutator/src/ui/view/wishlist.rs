use super::*;
use crate::harness_wishlist::{Comment, Entry, Judgement, Source};
#[cfg(test)]
use crate::themed;
use crate::try_selected_lines_text;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use crate::SCROLLBAR_GRIP;
use crate::{themed_metric, themed_text};
use seeddesk_ui::appearance::metric;
use std::cell::RefCell;
use std::sync::Arc;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WishlistAction {
    Refresh,
    SortBy(WishlistOrder),
    Select(usize),
    Back,
    Delete,
    DeleteRow(usize),
    Create,
    Previous,
    Next,
    OpenChat(usize),
    /// Opens the same way as OpenChat; separate variant only so objections render in the failure
    /// color instead of supporter accent.
    OpenObjectingChat(usize),
    CommentField,
    Comment,
    DiscardComment,
    OpenRequestingChat(u64),
    AcceptRequest(u64),
    DeclineRequest(u64),
    /// A retired request keeps its space and consumes input without acting.
    UnavailableRequest(u64),
    /// Take the opened entry back from the chat implementing it.
    Release,
}

/// Mirrors a chat's implementation-request card so the user can answer it from the wishlist panel
/// as well as in the asking chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WishlistRequestView {
    pub(crate) token: u64,
    pub(crate) available: bool,
    pub(crate) entry: String,
    pub(crate) chat: String,
    pub(crate) title: String,
    /// The card's identity in that chat.
    pub(crate) key: String,
    pub(crate) plan: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WishlistMenuItem {
    /// Take a reference to the entry onto the clipboard. Pasted into a
    /// message field it becomes the badge that hands the whole entry to that
    /// chat's agent; pasted anywhere else it is the reference itself.
    Copy,
    CopyText,
}

impl WishlistMenuItem {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Copy => panel_text("p0149"),
            Self::CopyText => panel_text("text_menu.copy_text"),
        }
    }

    pub(crate) const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::CopyText => "copy_text",
        }
    }
}

/// Entry is held by ID rather than list index because Refresh can replace the panel snapshot while
/// the menu is still open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WishlistMenu {
    pub(crate) entry: String,
    pub(crate) at: (i32, i32),
    /// The text the row showed when the menu opened, which
    /// [`WishlistMenuItem::CopyText`] copies.
    pub(crate) text: Option<String>,
}

pub(crate) struct WishlistMenuLayout {
    pub(crate) card: Area,
    pub(crate) items: Vec<(WishlistMenuItem, Area)>,
}

pub(crate) const WISHLIST_MENU_ITEMS: [WishlistMenuItem; 1] = [WishlistMenuItem::Copy];

/// Clamps menu inside window using the chat-row menu's metrics and drawing, but with its own width
/// so a single short item isn't mostly empty card.
pub(crate) fn wishlist_menu_layout(
    menu: &WishlistMenu,
    width: u32,
    height: u32,
) -> WishlistMenuLayout {
    let mut offered = WISHLIST_MENU_ITEMS.to_vec();
    if menu.text.is_some() {
        offered.push(WishlistMenuItem::CopyText);
    }
    let (card, items) = popup_menu_layout(menu.at, &offered, metric(170), width, height);
    WishlistMenuLayout { card, items }
}

pub(crate) fn wishlist_menu_target(
    menu: &WishlistMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> Option<WishlistMenuItem> {
    popup_menu_item_at(wishlist_menu_layout(menu, width, height).items, position)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum WishlistOrder {
    #[default]
    OldestFirst,
    MostEndorsed,
    NewestSupport,
}

impl WishlistOrder {
    pub(crate) const ALL: [Self; 3] = [Self::OldestFirst, Self::MostEndorsed, Self::NewestSupport];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::OldestFirst => panel_text("p0495"),
            Self::MostEndorsed => panel_text("p0496"),
            Self::NewestSupport => panel_text("p0497"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WishlistChrome {
    pub(crate) focused: bool,
    pub(crate) caret_visible: bool,
    pub(crate) hovered_menu_item: Option<WishlistMenuItem>,
}

/// A user-requested snapshot. Other chats never reorder actionable rows while
/// a person is reading; Refresh and reopening explicitly take a new snapshot.
#[derive(Default)]
pub(crate) struct WishlistPanel {
    pub(crate) paste_session: uuid::Uuid,
    pub(crate) entries: Vec<Entry>,
    /// Coordinator status taken with the entries' explicit snapshot. Stored
    /// approvals and their ordinary count remain unchanged.
    pub(crate) coordinators: std::collections::BTreeSet<String>,
    pub(crate) selected: Option<String>,
    pub(crate) order: WishlistOrder,
    pub(crate) scroll: usize,
    /// Saved list scroll position (in entries) while an entry is open, restored on Back or Delete.
    pub(crate) list_scroll: usize,
    /// Text selection measured in logical entry lines rather than wrapped visual rows so it
    /// survives scrolling and resize re-wrapping.
    pub(crate) selection: Option<LineSelection>,
    /// Draft comment editor; its text is preserved when focus leaves so clicking away to re-read
    /// doesn't discard it.
    pub(crate) comment: Editor,
    pub(crate) comment_owner: Option<String>,
    pub(crate) comment_owner_entry: Option<Entry>,
    pub(crate) comment_revision: uuid::Uuid,
    pub(crate) removed: std::collections::BTreeSet<String>,
    pub(crate) comment_focused: bool,
    pub(crate) menu: Option<WishlistMenu>,
    pub(crate) requests: Vec<WishlistRequestView>,
    pub(crate) live_requests: Vec<WishlistRequestView>,
    pub(crate) requests_initialized: bool,
    pub(crate) request_hold: seeddesk_ui::stable_list::StableList<Vec<WishlistRequestView>>,
    /// The window retains this allocator even when the panel closes.
    pub(crate) request_tokens: std::rc::Rc<std::cell::Cell<u64>>,
    /// Only the opened item retains a document. Scroll, hover and selection
    /// share its wrapping and seek straight to the visible rows.
    pub(crate) detail_cache: RefCell<Option<WishlistDetail>>,
    pub(crate) detail_revision: std::cell::Cell<u64>,
    pub(crate) detail_scroll: i32,
}

impl WishlistPanel {
    pub(crate) fn retained_bytes(&self) -> usize {
        self.detail_cache
            .borrow()
            .as_ref()
            .map_or(0, WishlistDetail::retained_bytes)
            + self.entries.capacity() * std::mem::size_of::<Entry>()
            + self
                .entries
                .iter()
                .map(Entry::retained_bytes)
                .sum::<usize>()
            + self
                .coordinators
                .iter()
                .map(|identity| std::mem::size_of::<String>() + identity.capacity())
                .sum::<usize>()
            + self.selected.as_ref().map_or(0, String::capacity)
            + self.comment.text().len()
            + self.menu.as_ref().map_or(0, |menu| {
                menu.entry.capacity() + std::mem::size_of::<WishlistMenu>()
            })
            + request_bytes(&self.requests)
            + request_bytes(&self.live_requests)
            + self.request_hold.pending().map_or(0, request_bytes)
    }

    pub(crate) fn request_available(&self, action: WishlistAction) -> bool {
        match action {
            WishlistAction::AcceptRequest(token)
            | WishlistAction::DeclineRequest(token)
            | WishlistAction::OpenRequestingChat(token) => self
                .requests
                .iter()
                .any(|request| request.token == token && request.available),
            WishlistAction::UnavailableRequest(_) => false,
            _ => true,
        }
    }

    /// Retain the newest automatic observation and revoke vanished identities
    /// immediately, without changing the displayed slots or their text.
    pub(crate) fn observe_requests(&mut self, requests: Vec<WishlistRequestView>) {
        if !self.requests_initialized {
            self.invalidate_detail();
            self.requests.clone_from(&requests);
            self.requests_initialized = true;
        }
        self.live_requests = requests.clone();
        if let Some(requests) = self.request_hold.offer(requests) {
            self.invalidate_detail();
            self.requests = requests;
        }
        for shown in &mut self.requests {
            shown.available &= self
                .live_requests
                .iter()
                .any(|live| live.token == shown.token);
        }
    }

    pub(crate) fn requests_for<'a>(
        &'a self,
        id: &'a str,
    ) -> impl Iterator<Item = (u64, &'a WishlistRequestView)> + 'a {
        self.requests
            .iter()
            .filter(move |request| request.entry == id)
            .map(|request| (request.token, request))
    }

    pub(crate) fn selected_entry(&self) -> Option<&Entry> {
        self.selected
            .as_ref()
            .and_then(|id| self.entries.iter().find(|entry| entry.id == *id))
    }

    pub(crate) fn coordinator_endorsements(&self, entry: &Entry) -> usize {
        entry
            .endorsements
            .iter()
            .filter(|answer| {
                answer.source != Source::MergeManagerRepair
                    && self.coordinators.contains(&answer.chat)
            })
            .count()
    }

    fn coordinator_chat(&self, entry: &Entry, index: usize) -> bool {
        wishlist_linked_chat(entry, index)
            .is_some_and(|identity| self.coordinators.contains(identity))
    }

    pub(crate) fn sort(&mut self) {
        // Refresh replaces the entries and coordinator snapshot before sorting.
        self.invalidate_detail();
        self.entries.sort_by(|left, right| {
            let primary = match self.order {
                WishlistOrder::OldestFirst => std::cmp::Ordering::Equal,
                WishlistOrder::MostEndorsed => {
                    right.endorsements.len().cmp(&left.endorsements.len())
                }
                WishlistOrder::NewestSupport => right
                    .latest_support_unix_ms()
                    .cmp(&left.latest_support_unix_ms()),
            };
            primary
                .then_with(|| left.created_unix_ms.cmp(&right.created_unix_ms))
                .then_with(|| left.id.cmp(&right.id))
        });
    }

    pub(crate) fn invalidate_detail(&self) {
        self.detail_cache.borrow_mut().take();
        self.detail_revision
            .set(self.detail_revision.get().wrapping_add(1));
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct WishlistDetailKey {
    session: uuid::Uuid,
    revision: u64,
    face: seeddesk_ui::appearance::theme::FaceKey,
    entry: String,
    room: i32,
    size: u32,
    font: seeddesk_ui::text_layout::FaceId,
    coordinator_width: i32,
    preferences: seeddesk_locale::Preferences,
    age: String,
    removed: bool,
}

pub(crate) struct WishlistDetail {
    key: WishlistDetailKey,
    lines: Arc<[WishlistDetailLine]>,
    rows: Vec<(usize, Range<usize>)>,
    counts_line: usize,
    coordinator_support: usize,
}

impl WishlistDetail {
    fn retained_bytes(&self) -> usize {
        self.key.entry.capacity()
            + self.key.age.capacity()
            + std::mem::size_of_val(self.lines.as_ref())
            + self
                .lines
                .iter()
                .map(|line| line.text.capacity())
                .sum::<usize>()
            + self.rows.capacity() * std::mem::size_of::<(usize, Range<usize>)>()
    }
}

fn request_bytes(requests: &Vec<WishlistRequestView>) -> usize {
    requests.capacity() * std::mem::size_of::<WishlistRequestView>()
        + requests
            .iter()
            .map(|request| {
                request.entry.capacity()
                    + request.chat.capacity()
                    + request.title.capacity()
                    + request.key.capacity()
                    + request.plan.capacity()
            })
            .sum::<usize>()
}

pub(crate) fn wishlist_top(maintainer: bool) -> i32 {
    let above = if maintainer {
        review_pr_button_area(0)
    } else {
        new_app_button_area(0)
    };
    above.y + above.height + 8
}
pub(crate) fn wishlist_height() -> i32 {
    themed_metric(|spacing| spacing.wishlist.sidebar_row_height)
}

pub(crate) fn wishlist_row_area(sidebar: i32, maintainer: bool) -> Area {
    Area {
        x: SIDEBAR_PADDING,
        y: wishlist_top(maintainer),
        width: sidebar - SIDEBAR_PADDING * 2,
        height: wishlist_height(),
    }
}

/// Returns the full label when it fits, or a whole-word short fallback (never mid-word truncated).
pub(crate) fn wishlist_button_label(font: &Font, room: i32) -> &'static str {
    sidebar_button_label(font, room, &[panel_text("p0498"), panel_text("p0499")])
}

pub(crate) fn wishlist_button_area(sidebar: i32) -> Area {
    sidebar_row_halves(wishlist_row_area(sidebar, true))[0]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WishlistLineKind {
    Title,
    /// A listed entry's title, a step above the marks under it.
    Heading,
    Meta,
    Label,
    Body,
    Link,
    Attribution,
    Gap,
}

impl WishlistLineKind {
    pub(crate) fn size(self) -> f32 {
        let text = wishlist_text_size();
        match self {
            Self::Title => text * 1.3,
            Self::Heading => text * 1.07,
            Self::Label | Self::Meta | Self::Attribution => text * 0.93,
            Self::Body | Self::Link | Self::Gap => text,
        }
    }

    const fn subdued(self) -> bool {
        matches!(self, Self::Meta | Self::Attribution)
    }
}

pub(crate) use seeddesk_mutator_paint::{WishlistChip, WishlistTone};

trait WishlistToneLayout {
    fn inset(self) -> i32;
    fn margins(self) -> i32;
}

impl WishlistToneLayout for WishlistTone {
    fn inset(self) -> i32 {
        match self {
            Self::Page => 0,
            Self::Section => metric(18),
            _ => metric(16),
        }
    }

    fn margins(self) -> i32 {
        match self {
            Self::Page => 0,
            Self::Section => metric(18),
            _ => metric(32),
        }
    }
}

/// Logical unwrapped line of an opened entry; selection and clipboard copy operate on these so
/// copied paragraphs aren't hard-wrapped to window width.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WishlistDetailLine {
    pub(crate) text: String,
    pub(crate) kind: WishlistLineKind,
    pub(crate) tone: WishlistTone,
    /// The block the line belongs to. Neighbouring lines with the same number
    /// stand on one card, or beside one rule.
    pub(crate) block: u32,
    /// The supporting chat this line opens, for a line that is a link rather
    /// than prose: `0` is the chat that asked for the entry and the rest
    /// follow the entry's own order.
    pub(crate) chat: Option<usize>,
    pub(crate) request: Option<u64>,
    pub(crate) objecting: bool,
    pub(crate) subdued: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WishlistRow {
    pub(crate) area: Area,
    pub(crate) text: String,
    pub(crate) kind: WishlistLineKind,
    pub(crate) tone: WishlistTone,
    pub(crate) text_x: i32,
    pub(crate) objecting: bool,
    pub(crate) subdued: bool,
    /// The additional approval count in the coordinator glyph's colour.
    pub(crate) coordinator_support: usize,
    /// The opened entry's line this row spells, and the bytes of it, or
    /// `None` for a row of the list rather than of an opened entry.
    pub(crate) source: Option<(usize, Range<usize>)>,
}

impl WishlistRow {
    fn text_x(&self) -> i32 {
        self.text_x
    }

    fn size(&self) -> f32 {
        self.kind.size()
    }

    pub(crate) fn text_width(&self, font: &Font) -> i32 {
        (self.area.x + self.area.width
            - self.text_x
            - self.tone.margins().saturating_sub(self.tone.inset())
            - coordinator_support_width(font, self.coordinator_support))
        .max(1)
    }

    fn text_baseline(&self) -> i32 {
        text_baseline_in(self.area, self.size())
    }
}

fn text_baseline_in(area: Area, size: f32) -> i32 {
    area.y + area.height / 2 + (size * 0.36).round() as i32
}

fn coordinator_support_width(font: &Font, count: usize) -> i32 {
    if count == 0 {
        return 0;
    }
    text_width(font, &format!("+{count}"), wishlist_text_size()).ceil() as i32
        + ChatGlyph::Coordinator.width()
        + CHAT_GLYPH_GAP
        + metric(12)
}

fn paint_wishlist_coordinator(canvas: &mut Canvas<'_>, theme: &MutatorTheme, area: Area) {
    ChatGlyph::Coordinator.paint(
        canvas,
        area.x,
        area.y + (area.height - chat_glyph_size()) / 2 - CHAT_GLYPH_TOP,
        theme.color(theme.palette().wishlist.heading_band),
    );
}

pub(crate) struct WishlistLayout {
    pub(crate) buttons: Vec<(WishlistAction, Area, String)>,
    pub(crate) lines: Vec<WishlistRow>,
    pub(crate) detail: Arc<[WishlistDetailLine]>,
    pub(crate) blocks: Vec<(WishlistTone, Area)>,
    /// Each listed entry's support tile, with the number of chats it counts.
    pub(crate) tiles: Vec<(Area, usize)>,
    pub(crate) chips: Vec<(WishlistChip, Area, String)>,
    pub(crate) order_track: Option<Area>,
    pub(crate) capacity: usize,
    pub(crate) total: usize,
    /// The furthest this view may be scrolled. An opened entry's lines wrap
    /// into more rows than there are lines, so the last line that leaves a
    /// full screenful is not simply the total less the capacity.
    pub(crate) max_scroll: usize,
    /// The scrollbar at the right edge of the body, counting what `scroll`
    /// counts: listed entries, or an opened entry's own lines.
    pub(crate) scrollbar: Scrollbar,
}

impl WishlistLayout {
    /// Maps window coordinates to a detail TextPosition: out-of-bounds Y clamps to first-row start
    /// or last-row end, and chat-link rows return None so clicks open the chat instead of
    /// selecting.
    pub(crate) fn position_at(&self, font: &Font, x: f64, y: f64) -> Option<TextPosition> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let first = self.lines.iter().find(|row| row.source.is_some())?;
        let last = self.lines.iter().rev().find(|row| row.source.is_some())?;
        let row = if y < f64::from(first.area.y) {
            first
        } else if y >= f64::from(last.area.y.saturating_add(last.area.height)) {
            last
        } else {
            self.lines
                .iter()
                .filter(|row| row.source.is_some())
                .find(|row| {
                    y >= f64::from(row.area.y)
                        && y < f64::from(row.area.y.saturating_add(row.area.height))
                })
                .unwrap_or(last)
        };
        let (line, range) = row.source.clone()?;
        if y >= f64::from(last.area.y.saturating_add(last.area.height)) {
            return Some(TextPosition {
                line,
                byte: range.end,
            });
        }
        let byte = byte_offset_at_x(
            &row.text,
            (x - f64::from(row.text_x())) as f32,
            character_advance(font, row.size()),
        );
        Some(TextPosition {
            line,
            byte: range.start.saturating_add(byte),
        })
    }

    pub(crate) fn last_position(&self) -> Option<TextPosition> {
        let line = self.detail.len().checked_sub(1)?;
        Some(TextPosition {
            line,
            byte: self.detail[line].text.len(),
        })
    }
}

pub(crate) fn wishlist_text_size() -> f32 {
    themed_text(|typography| typography.wishlist.text)
}

/// The height of one listed entry's card: room for two lines of title and
/// the line of marks under them.
fn wishlist_card_height() -> i32 {
    metric(90)
}

fn wishlist_card_gap() -> i32 {
    metric(10)
}

/// The margin between the body's rows and the scrollbar at its right edge.
/// It is wider than the scrollbar's grip reaches, so a press on a row or on
/// its delete control is never taken for a press on the scrollbar.
const WISHLIST_SCROLLBAR_GAP: i32 = SCROLLBAR_GRIP * 2;

/// Formats age in hours under 24h (so overnight entries stay distinguishable) and in days
/// thereafter.
pub(crate) fn wishlist_age_text(created_unix_ms: u64, now_unix_ms: u64) -> String {
    let elapsed = now_unix_ms.saturating_sub(created_unix_ms);
    let hours = elapsed / 3_600_000;
    if hours < 24 {
        match hours {
            0 => panel_text("p0500").to_owned(),
            1 => panel_text("p0501").to_owned(),
            hours => panel_format("p0502", &[("hours", &format!("{}", hours))]),
        }
    } else {
        match elapsed / 86_400_000 {
            1 => panel_text("p0503").to_owned(),
            days => panel_format("p0504", &[("days", &format!("{}", days))]),
        }
    }
}

/// The marks a listed entry carries, in the order they are drawn: what has
/// become of it first, then how it was answered.
fn wishlist_chips(panel: &WishlistPanel, entry: &Entry) -> Vec<(WishlistChip, String)> {
    let mut chips = Vec::new();
    if panel.removed.contains(&entry.id) {
        chips.push((
            WishlistChip::Removed,
            panel_text("wishlist.chip.removed").to_owned(),
        ));
    }
    match &entry.preparation {
        Some(preparation) => chips.push((
            WishlistChip::Chat,
            panel_text(if preparation.adoption.is_some() {
                "wishlist.chip.adopted"
            } else if preparation.created {
                "wishlist.chip.created"
            } else {
                "wishlist.chip.pending"
            })
            .to_owned(),
        )),
        None => match panel.requests_for(&entry.id).count() {
            0 => {}
            1 => chips.push((
                WishlistChip::Asked,
                panel_text("wishlist.chip.asked").to_owned(),
            )),
            _ => chips.push((
                WishlistChip::Asked,
                panel_text("wishlist.chip.asked_many").to_owned(),
            )),
        },
    }
    match entry.objections.len() {
        0 => {}
        1 => chips.push((
            WishlistChip::Objection,
            panel_text("wishlist.chip.objection").to_owned(),
        )),
        count => chips.push((
            WishlistChip::Objection,
            panel_format("wishlist.chip.objections", &[("count", &count.to_string())]),
        )),
    }
    chips
}

fn wishlist_list_meta(entry: &Entry) -> String {
    let mut text = wishlist_age_text(entry.created_unix_ms, crate::now_unix_ms());
    match entry.comments.len() {
        0 => {}
        1 => text.push_str(panel_text("wishlist.comment")),
        count => text.push_str(&panel_format(
            "wishlist.comments",
            &[("count", &count.to_string())],
        )),
    }
    text
}

pub(crate) fn wishlist_detail_key(
    panel: &WishlistPanel,
    entry: &Entry,
    font: &Font,
    room: i32,
) -> WishlistDetailKey {
    WishlistDetailKey {
        session: panel.paste_session,
        revision: panel.detail_revision.get(),
        face: font.chosen_face_key(),
        entry: entry.id.clone(),
        room,
        size: wishlist_text_size().to_bits(),
        font: font.shape_identity(),
        coordinator_width: ChatGlyph::Coordinator.width() + CHAT_GLYPH_GAP,
        preferences: seeddesk_locale::presentation::preferences(),
        age: wishlist_age_text(entry.created_unix_ms, crate::now_unix_ms()),
        removed: panel.removed.contains(&entry.id),
    }
}

pub(crate) fn wishlist_detail_room(sidebar: i32, width: u32) -> i32 {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    (width - sidebar - 44 - scrollbar_width() - WISHLIST_SCROLLBAR_GAP).max(1)
}

/// Build a document on the work owner; drawing only reads its published rows.
pub(crate) fn build_wishlist_detail(
    panel: &WishlistPanel,
    entry: &Entry,
    font: &Font,
    key: WishlistDetailKey,
) -> WishlistDetail {
    let room = key.room;
    let mut lines = wishlist_detail_lines_with_age(entry, &panel.requests, &key.age);
    if key.removed {
        lines.insert(
            0,
            WishlistDetailLine {
                text: panel_text("p0516").to_owned(),
                kind: WishlistLineKind::Meta,
                tone: WishlistTone::Page,
                block: 0,
                chat: None,
                request: None,
                objecting: false,
                subdued: true,
            },
        );
    }
    let counts_line = 1 + usize::from(key.removed);
    let coordinator_support = panel.coordinator_endorsements(entry);
    let support_width = coordinator_support_width(font, coordinator_support);
    // Font fallback lookup is independent of the character's position.
    // Measure each distinct character once at each size the document uses.
    let advances = RefCell::new(std::collections::HashMap::new());
    let rows = lines
        .iter()
        .enumerate()
        .flat_map(|(index, line)| {
            let room = room
                - line.tone.margins()
                - if index == counts_line {
                    support_width
                } else if line
                    .chat
                    .is_some_and(|chat| panel.coordinator_chat(entry, chat))
                {
                    key.coordinator_width
                } else {
                    0
                };
            let size = line.kind.size();
            let advance = |character| {
                *advances
                    .borrow_mut()
                    .entry((character, size.to_bits()))
                    .or_insert_with(|| font.metrics(character, size).advance_width)
            };
            let width = room.max(1) as f32;
            // counts_line shares its row with a badge, so measure trailing spaces instead of
            // hanging them past the margin.
            let ranges = if index == counts_line {
                seeddesk_ui::text_layout::wrap_ranges(&line.text, width, |part| {
                    text_width(font, part, size)
                })
            } else {
                wrap_offsets(&line.text, width, advance)
            };
            ranges.into_iter().map(move |range| (index, range))
        })
        .collect();
    WishlistDetail {
        key,
        lines: lines.into(),
        rows,
        counts_line,
        coordinator_support,
    }
}

impl WishlistDetail {
    pub(crate) fn matches(&self, key: &WishlistDetailKey) -> bool {
        self.key == *key
    }
}

fn wishlist_button_width(font: &Font, label: &str) -> i32 {
    text_width(font, label, wishlist_text_size()).ceil() as i32 + metric(28)
}

/// Lay controls of the given widths along one bar from `x`, and, if they do
/// not all fit in `room`, share the bar out among them evenly instead.
fn wishlist_bar(x: i32, room: i32, widths: &[i32]) -> Vec<Area> {
    let gap = metric(8);
    let count = i32::try_from(widths.len()).unwrap_or(1).max(1);
    let natural = widths.iter().sum::<i32>() + gap * (count - 1);
    let mut left = x;
    widths
        .iter()
        .map(|width| {
            let width = if natural <= room {
                *width
            } else {
                ((room - gap * (count - 1)) / count).max(1)
            };
            let area = Area {
                x: left,
                y: 0,
                width,
                height: metric(34),
            };
            left += width + gap;
            area
        })
        .collect()
}

fn wishlist_count_text(count: usize) -> String {
    match count {
        1 => panel_text("wishlist.count_one").to_owned(),
        count => panel_format("wishlist.count", &[("count", &count.to_string())]),
    }
}

pub(crate) fn wishlist_layout(
    panel: &WishlistPanel,
    sidebar: i32,
    width: u32,
    height: u32,
    top: i32,
    font: &Font,
) -> WishlistLayout {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let x = sidebar + 22;
    let room = (width - x - 22).max(1);
    // Always reserve the scrollbar column to avoid a wrapping/overflow cycle.
    let body_room = wishlist_detail_room(sidebar, u32::try_from(width).unwrap_or(u32::MAX));
    let mut layout = WishlistLayout {
        buttons: Vec::new(),
        lines: Vec::new(),
        detail: Arc::default(),
        blocks: Vec::new(),
        tiles: Vec::new(),
        chips: Vec::new(),
        order_track: None,
        capacity: 1,
        total: 0,
        max_scroll: 0,
        // Nothing to measure yet, which draws nothing and takes no press.
        scrollbar: Scrollbar {
            x: x + room - scrollbar_width(),
            track_top: top,
            track_height: 0,
            total: 0,
            visible: 0,
            offset: 0,
        },
    };
    let theme = mutator_theme();
    let line_height = theme.metric(theme.spacing().wishlist.line_height);
    let toolbar = top + metric(48);
    let mut place = |action: WishlistAction, area: Area, label: String| {
        layout
            .buttons
            .push((action, Area { y: toolbar, ..area }, label));
    };
    if let Some(entry) = panel.selected_entry() {
        // Back stands at the bar's start; entry actions gather at the end (request responses first,
        // deletion last).
        let back = panel_text("p0508").to_owned();
        let mut actions: Vec<(WishlistAction, String)> = Vec::new();
        if !panel.removed.contains(&entry.id) {
            if entry.implementing_chat().is_none() && entry.preparation.is_none() {
                // The first chat that asked is answered from here; any other
                // waits on the line that opens it, and on its own card.
                if let Some((token, _)) = panel.requests_for(&entry.id).next() {
                    actions.push((
                        WishlistAction::AcceptRequest(token),
                        panel_text("p0512").to_owned(),
                    ));
                    actions.push((
                        WishlistAction::DeclineRequest(token),
                        panel_text("p0513").to_owned(),
                    ));
                }
            }
            actions.push((
                WishlistAction::Create,
                match &entry.preparation {
                    Some(preparation) if preparation.created => panel_text("p0509"),
                    Some(_) => panel_text("p0510"),
                    None => panel_text("p0511"),
                }
                .to_owned(),
            ));
            if entry.implementing_chat().is_some() {
                actions.push((WishlistAction::Release, panel_text("p0235").to_owned()));
            }
            actions.push((WishlistAction::Delete, panel_text("p0514").to_owned()));
        }
        let back_width =
            text_width(font, &format!("← {back}"), wishlist_text_size()).ceil() as i32 + metric(20);
        let widths = std::iter::once(back_width)
            .chain(
                actions
                    .iter()
                    .map(|(_, label)| wishlist_button_width(font, label)),
            )
            .collect::<Vec<_>>();
        let natural = widths.iter().sum::<i32>() + metric(8) * (widths.len() as i32 - 1);
        let areas = wishlist_bar(x, room, &widths);
        let shift = if natural <= room {
            (room - natural).max(0)
        } else {
            0
        };
        let mut areas = areas.into_iter();
        if let Some(area) = areas.next() {
            place(WishlistAction::Back, area, back);
        }
        for ((action, label), area) in actions.into_iter().zip(areas) {
            place(
                action,
                Area {
                    x: area.x + shift,
                    ..area
                },
                label,
            );
        }
    } else {
        let orders = WishlistOrder::ALL;
        let refresh = panel_text("p0515").to_owned();
        let refresh_width = wishlist_button_width(font, &refresh);
        let groove = metric(3);
        let widths = orders.map(|order| wishlist_button_width(font, order.label()));
        let natural = widths.iter().sum::<i32>();
        let available = (room - refresh_width - metric(16) - groove * 2).max(3);
        let mut left = x + groove;
        for (order, width) in orders.into_iter().zip(widths) {
            let width = if natural <= available {
                width
            } else {
                available / 3
            };
            place(
                WishlistAction::SortBy(order),
                Area {
                    x: left,
                    y: 0,
                    width,
                    height: metric(34) - groove * 2,
                },
                order.label().to_owned(),
            );
            left += width;
        }
        for (action, area, _) in &mut layout.buttons {
            if matches!(action, WishlistAction::SortBy(_)) {
                area.y += groove;
            }
        }
        layout.order_track = Some(Area {
            x,
            y: toolbar,
            width: left + groove - x,
            height: metric(34),
        });
        layout.buttons.push((
            WishlistAction::Refresh,
            Area {
                x: x + room - refresh_width,
                y: toolbar,
                width: refresh_width,
                height: metric(34),
            },
            refresh,
        ));
        let count = wishlist_count_text(panel.entries.len());
        let count_width = text_width(font, &count, WishlistLineKind::Meta.size()).ceil() as i32;
        layout.lines.push(WishlistRow {
            area: Area {
                x,
                y: top + metric(10),
                width: room,
                height: metric(24),
            },
            text_x: x + room - count_width,
            text: count,
            kind: WishlistLineKind::Meta,
            tone: WishlistTone::Page,
            objecting: false,
            subdued: true,
            coordinator_support: 0,
            source: None,
        });
    }
    let body_top = toolbar + metric(52);
    let footer_y = (height - metric(48)).max(body_top);
    let body_bottom;
    if let Some(entry) = panel.selected_entry() {
        let composer_y = (footer_y - metric(46)).max(body_top);
        let bottom = (composer_y - 8).max(body_top);
        body_bottom = bottom;
        let key = wishlist_detail_key(panel, entry, font, body_room);
        let cached = panel.detail_cache.borrow();
        let detail = cached.as_ref().filter(|detail| detail.matches(&key));
        layout.total = detail.map_or(0, |detail| detail.rows.len());
        layout.capacity = usize::try_from((bottom - body_top) / line_height)
            .unwrap_or(1)
            .max(1);
        layout.max_scroll = layout.total.saturating_sub(layout.capacity);
        let scroll = panel.scroll.min(layout.max_scroll);
        if let Some(detail) = detail {
            let mut spans: Vec<(u32, WishlistTone, i32, i32)> = Vec::new();
            for (row, (index, range)) in detail
                .rows
                .iter()
                .skip(scroll)
                .take(layout.capacity)
                .enumerate()
            {
                let index = *index;
                let line = &detail.lines[index];
                let area = Area {
                    x,
                    y: body_top + i32::try_from(row).unwrap_or(i32::MAX) * line_height,
                    width: body_room,
                    height: line_height,
                };
                if line.kind != WishlistLineKind::Gap && line.tone != WishlistTone::Page {
                    match spans.last_mut() {
                        Some(span) if span.0 == line.block => span.3 = area.y + area.height,
                        _ => spans.push((line.block, line.tone, area.y, area.y + area.height)),
                    }
                }
                let text = line.text.get(range.clone()).unwrap_or_default().to_owned();
                let text_x = x + line.tone.inset();
                let link = |coordinator: bool| {
                    let icon = if coordinator {
                        ChatGlyph::Coordinator.width() + CHAT_GLYPH_GAP
                    } else {
                        0
                    };
                    let pad = metric(8);
                    let most = body_room - line.tone.margins() + pad * 2;
                    Area {
                        x: text_x - pad,
                        y: area.y + 1,
                        width: (text_width(font, &text, line.kind.size()).ceil() as i32
                            + icon
                            + pad * 2)
                            .min(most)
                            .max(1),
                        height: area.height - 2,
                    }
                };
                if let Some(request) = line.request {
                    layout.buttons.push((
                        WishlistAction::OpenRequestingChat(request),
                        link(false),
                        text,
                    ));
                    continue;
                }
                match line.chat {
                    Some(chat) => layout.buttons.push((
                        if line.objecting {
                            WishlistAction::OpenObjectingChat(chat)
                        } else {
                            WishlistAction::OpenChat(chat)
                        },
                        link(panel.coordinator_chat(entry, chat)),
                        text,
                    )),
                    None => layout.lines.push(WishlistRow {
                        area,
                        text,
                        kind: line.kind,
                        tone: line.tone,
                        text_x,
                        objecting: line.objecting,
                        subdued: line.subdued,
                        coordinator_support: if index == detail.counts_line && range.start == 0 {
                            detail.coordinator_support
                        } else {
                            0
                        },
                        source: Some((index, range.clone())),
                    }),
                }
            }
            for (_, tone, first, last) in spans {
                layout.blocks.push((
                    tone,
                    if tone.carded() {
                        let pad = metric(7);
                        let top = (first - pad).max(body_top);
                        Area {
                            x,
                            y: top,
                            width: body_room,
                            height: ((last + pad).min(bottom) - top).max(0),
                        }
                    } else {
                        Area {
                            x,
                            y: first + metric(3),
                            width: metric(3),
                            height: (last - first - metric(6)).max(0),
                        }
                    },
                ));
            }
            layout.detail = detail.lines.clone();
        }
        let submit_width = metric(120);
        layout.buttons.push((
            WishlistAction::CommentField,
            Area {
                x,
                y: composer_y,
                width: (room - submit_width - 8).max(1),
                height: metric(38),
            },
            panel_text("p0517").to_owned(),
        ));
        layout.buttons.push((
            if panel.removed.contains(&entry.id) {
                WishlistAction::DiscardComment
            } else {
                WishlistAction::Comment
            },
            Area {
                x: x + room - submit_width,
                y: composer_y,
                width: submit_width,
                height: metric(38),
            },
            if panel.removed.contains(&entry.id) {
                panel_text("p0518")
            } else {
                panel_text("p0519")
            }
            .to_owned(),
        ));
    } else {
        if panel.detail_cache.borrow().is_some() {
            panel.invalidate_detail();
        }
        let bottom = (height - metric(62)).max(body_top);
        body_bottom = bottom;
        let card_height = wishlist_card_height();
        let pitch = card_height + wishlist_card_gap();
        layout.total = panel.entries.len();
        layout.capacity = usize::try_from((bottom - body_top + wishlist_card_gap()) / pitch)
            .unwrap_or(1)
            .max(1);
        layout.max_scroll = layout.total.saturating_sub(layout.capacity);
        let scroll = panel.scroll.min(layout.max_scroll);
        for (index, entry) in panel
            .entries
            .iter()
            .enumerate()
            .skip(scroll)
            .take(layout.capacity)
        {
            let y = body_top + (index - scroll) as i32 * pitch;
            let card = Area {
                x,
                y,
                width: body_room,
                height: card_height,
            };
            layout.buttons.push((
                WishlistAction::Select(index),
                card,
                if panel.removed.contains(&entry.id) {
                    panel_format("p0520", &[("value0", &entry.title)])
                } else {
                    entry.title.clone()
                },
            ));
            // Push DeleteRow after the row button so hit-testing hits the topmost control first.
            layout.buttons.push((
                WishlistAction::DeleteRow(index),
                Area {
                    x: x + body_room - metric(38),
                    y: y + metric(10),
                    width: metric(28),
                    height: metric(28),
                },
                "✕".to_owned(),
            ));
            let tile_size = card_height - metric(24);
            let tile = Area {
                x: x + metric(12),
                y: y + (card_height - tile_size) / 2,
                width: tile_size,
                height: tile_size,
            };
            layout.tiles.push((tile, entry.endorsements.len()));
            let content_x = tile.x + tile.width + metric(16);
            let content_width = (x + body_room - metric(46) - content_x).max(1);
            let title_size = WishlistLineKind::Heading.size();
            let mut title = wrap_text(font, &entry.title, content_width, title_size);
            if title.len() > 2 {
                let rest = title[1..].join(" ");
                title.truncate(1);
                title.push(fit_text_prefix(font, &rest, content_width, title_size));
            }
            let (title_top, meta_top) = if title.len() > 1 {
                (y + metric(9), y + metric(58))
            } else {
                (y + metric(19), y + metric(47))
            };
            for (line, text) in title.into_iter().enumerate() {
                layout.lines.push(WishlistRow {
                    area: Area {
                        x: content_x,
                        y: title_top + line as i32 * metric(24),
                        width: content_width,
                        height: metric(24),
                    },
                    text_x: content_x,
                    text,
                    kind: WishlistLineKind::Heading,
                    tone: WishlistTone::Page,
                    objecting: false,
                    subdued: false,
                    coordinator_support: 0,
                    source: None,
                });
            }
            let meta = Area {
                x: content_x,
                y: meta_top,
                width: content_width,
                height: metric(24),
            };
            let mut left = content_x;
            for (chip, label) in wishlist_chips(panel, entry) {
                let width =
                    text_width(font, &label, wishlist_chip_size()).ceil() as i32 + metric(16);
                if left + width > content_x + content_width {
                    break;
                }
                layout.chips.push((
                    chip,
                    Area {
                        x: left,
                        y: meta.y + (meta.height - metric(20)) / 2,
                        width,
                        height: metric(20),
                    },
                    label,
                ));
                left += width + metric(6);
            }
            layout.lines.push(WishlistRow {
                area: Area {
                    x: left,
                    width: (content_x + content_width - left).max(1),
                    ..meta
                },
                text_x: left + if left > content_x { metric(2) } else { 0 },
                text: wishlist_list_meta(entry),
                kind: WishlistLineKind::Meta,
                tone: WishlistTone::Page,
                objecting: false,
                subdued: true,
                coordinator_support: panel.coordinator_endorsements(entry),
                source: None,
            });
        }
        if panel.entries.is_empty() {
            let column = body_room.min(metric(560));
            let left = x + (body_room - column) / 2;
            let heading = panel_text("wishlist.empty_title").to_owned();
            let mut rows = vec![(heading, WishlistLineKind::Title)];
            rows.push((String::new(), WishlistLineKind::Gap));
            rows.extend(
                wrap_text(font, panel_text("p0524"), column, wishlist_text_size())
                    .into_iter()
                    .map(|line| (line, WishlistLineKind::Body)),
            );
            for (index, (text, kind)) in rows.into_iter().enumerate() {
                let width = text_width(font, &text, kind.size()).ceil() as i32;
                layout.lines.push(WishlistRow {
                    area: Area {
                        x: left,
                        y: body_top + metric(60) + index as i32 * line_height,
                        width: column,
                        height: line_height,
                    },
                    text_x: left + (column - width).max(0) / 2,
                    text,
                    kind,
                    tone: WishlistTone::Page,
                    objecting: false,
                    subdued: false,
                    coordinator_support: 0,
                    source: None,
                });
            }
        } else if layout.total > layout.capacity {
            let range = panel_format(
                "wishlist.range",
                &[
                    ("first", &(scroll + 1).to_string()),
                    (
                        "last",
                        &(scroll + layout.capacity).min(layout.total).to_string(),
                    ),
                    ("total", &layout.total.to_string()),
                ],
            );
            let width = text_width(font, &range, WishlistLineKind::Meta.size()).ceil() as i32;
            layout.lines.push(WishlistRow {
                area: Area {
                    x,
                    y: footer_y,
                    width: room,
                    height: metric(32),
                },
                text_x: x + (room - width).max(0) / 2,
                text: range,
                kind: WishlistLineKind::Meta,
                tone: WishlistTone::Page,
                objecting: false,
                subdued: true,
                coordinator_support: 0,
                source: None,
            });
        }
    }
    let scroll = panel.scroll.min(layout.max_scroll);
    layout.scrollbar = Scrollbar {
        track_top: body_top,
        track_height: (body_bottom - body_top).max(0),
        total: i64::try_from(layout.total).unwrap_or(i64::MAX),
        // Use total - max_scroll so dragging the thumb to the end lands on max_scroll.
        visible: i64::try_from(layout.total.saturating_sub(layout.max_scroll)).unwrap_or(i64::MAX),
        offset: i64::try_from(scroll).unwrap_or(i64::MAX),
        ..layout.scrollbar
    };
    if scroll > 0 {
        layout.buttons.push((
            WishlistAction::Previous,
            Area {
                x,
                y: footer_y,
                width: metric(100),
                height: metric(32),
            },
            panel_text("p0525").to_owned(),
        ));
    }
    if scroll < layout.max_scroll {
        layout.buttons.push((
            WishlistAction::Next,
            Area {
                x: x + room - metric(100),
                y: footer_y,
                width: metric(100),
                height: metric(32),
            },
            panel_text("p0526").to_owned(),
        ));
    }
    layout
}

fn wishlist_chip_size() -> f32 {
    wishlist_text_size() * 0.8
}

struct DetailLines {
    lines: Vec<WishlistDetailLine>,
    tone: WishlistTone,
    block: u32,
}

impl DetailLines {
    fn begin(&mut self, tone: WishlistTone) {
        if !self.lines.is_empty() {
            self.lines.push(WishlistDetailLine {
                text: String::new(),
                kind: WishlistLineKind::Gap,
                tone: WishlistTone::Page,
                block: 0,
                chat: None,
                request: None,
                objecting: false,
                subdued: false,
            });
        }
        self.block += 1;
        self.tone = tone;
    }

    fn line(&self, text: String, kind: WishlistLineKind) -> WishlistDetailLine {
        WishlistDetailLine {
            text,
            kind,
            tone: self.tone,
            block: self.block,
            chat: None,
            request: None,
            objecting: self.tone == WishlistTone::Objection,
            subdued: kind.subdued(),
        }
    }

    fn push(&mut self, text: &str, kind: WishlistLineKind) {
        for line in text.split('\n') {
            self.lines.push(self.line(line.to_owned(), kind));
        }
    }
}

pub(crate) fn wishlist_detail_lines(
    entry: &Entry,
    requests: &[WishlistRequestView],
) -> Vec<WishlistDetailLine> {
    let age = wishlist_age_text(entry.created_unix_ms, crate::now_unix_ms());
    wishlist_detail_lines_with_age(entry, requests, &age)
}

// A queued layout must wrap the age it was keyed with, even across a day boundary.
fn wishlist_detail_lines_with_age(
    entry: &Entry,
    requests: &[WishlistRequestView],
    age: &str,
) -> Vec<WishlistDetailLine> {
    let mut lines = DetailLines {
        lines: Vec::new(),
        tone: WishlistTone::Page,
        block: 0,
    };
    lines.push(&entry.title, WishlistLineKind::Title);
    let mut counts = panel_format(
        "p0527",
        &[
            (
                "value0",
                &crate::manager_event_timestamp(entry.created_unix_ms),
            ),
            ("value1", age),
            (
                "value2",
                &crate::harness_wishlist::tally(&entry.endorsements),
            ),
        ],
    );
    if !entry.objections.is_empty() {
        counts.push_str(&panel_format(
            "p0528",
            &[("value0", &format!("{}", entry.objections.len()))],
        ));
    }
    lines.push(&counts, WishlistLineKind::Meta);
    if let Some(preparation) = &entry.preparation {
        lines.begin(WishlistTone::Carried);
        lines.push(
            match &preparation.adoption {
                Some(_) => panel_text("p0529"),
                None if preparation.created => panel_text("p0530"),
                None => panel_text("p0531"),
            },
            WishlistLineKind::Body,
        );
        if let Some(plan) = entry.adopted_plan() {
            lines.push(panel_text("p0532"), WishlistLineKind::Label);
            lines.push(plan, WishlistLineKind::Body);
        }
    }
    for request in requests.iter().filter(|request| request.entry == entry.id) {
        lines.begin(WishlistTone::Request);
        lines.lines.push(WishlistDetailLine {
            request: Some(request.token),
            ..lines.line(
                panel_format("p0533", &[("value0", &request.title)]),
                WishlistLineKind::Link,
            )
        });
        lines.push(&request.plan, WishlistLineKind::Body);
    }
    for (heading, body) in [
        (panel_text("p0534"), &entry.problem),
        (panel_text("p0535"), &entry.improvement),
        (panel_text("p0536"), &entry.benefit),
    ] {
        lines.begin(WishlistTone::Section);
        lines.push(heading, WishlistLineKind::Label);
        lines.push(body, WishlistLineKind::Body);
    }
    lines.begin(WishlistTone::Support);
    let heading = contributor_heading(&lines, entry.creator_source, panel_text("p0537"), None, 0);
    lines.lines.push(heading);
    if entry.creator_source == Source::MergeManagerRepair {
        lines.push(
            &contributor_identity(entry.creator_source, &entry.creator),
            WishlistLineKind::Attribution,
        );
    }
    // Keep link indices tied to the stored contributors, independent of where
    // their replies fall among the person's comments in the conversation.
    enum Reply<'a> {
        Judgement(&'a Judgement, usize, bool),
        Comment(&'a Comment),
    }
    let mut replies = entry
        .endorsements
        .iter()
        .enumerate()
        .map(|(index, judgement)| {
            (
                judgement.created_unix_ms,
                Reply::Judgement(judgement, index, false),
            )
        })
        .chain(
            entry
                .objections
                .iter()
                .enumerate()
                .map(|(index, judgement)| {
                    (
                        judgement.created_unix_ms,
                        Reply::Judgement(judgement, index, true),
                    )
                }),
        )
        .chain(
            entry
                .comments
                .iter()
                .map(|comment| (comment.created_unix_ms, Reply::Comment(comment))),
        )
        .collect::<Vec<_>>();
    replies.sort_by_key(|(created_unix_ms, _)| *created_unix_ms);
    for (created_unix_ms, reply) in replies {
        let date = crate::manager_event_timestamp(created_unix_ms);
        match reply {
            Reply::Comment(comment) => {
                lines.begin(WishlistTone::Comment);
                lines.push(panel_text("p0538"), WishlistLineKind::Label);
                lines.push(&date, WishlistLineKind::Attribution);
                lines.push(&comment.text, WishlistLineKind::Body);
            }
            Reply::Judgement(judgement, index, objecting) => {
                lines.begin(if objecting {
                    WishlistTone::Objection
                } else {
                    WishlistTone::Support
                });
                let heading = contributor_heading(
                    &lines,
                    judgement.source,
                    if objecting {
                        panel_text("p0539")
                    } else {
                        panel_text("p0540")
                    },
                    Some(index + 1),
                    index
                        + 1
                        + if objecting {
                            entry.endorsements.len()
                        } else {
                            0
                        },
                );
                lines.lines.push(heading);
                let mut attribution = format!(
                    "{date} · {}",
                    contributor_identity(judgement.source, &judgement.chat),
                );
                if objecting {
                    attribution.push_str(panel_text("p0542"));
                }
                lines.push(&attribution, WishlistLineKind::Attribution);
                lines.push(&judgement.reason, WishlistLineKind::Body);
            }
        }
    }
    lines.lines
}

/// Emits a chat link whose index must stay in sync with wishlist_linked_chat; Merge Manager repairs
/// cannot be opened so they emit a non-link label.
fn contributor_heading(
    lines: &DetailLines,
    source: Source,
    role: &str,
    number: Option<usize>,
    index: usize,
) -> WishlistDetailLine {
    let number = number.map_or_else(String::new, |number| format!(" {number}"));
    let (text, chat) = match source {
        Source::Chat => (
            panel_format("p0544", &[("role", role), ("number", &number)]),
            Some(index),
        ),
        Source::MergeManagerRepair => {
            let mut role = role.to_owned();
            if let Some(first) = role.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            (
                panel_format("p0546", &[("role", &role), ("number", &number)]),
                None,
            )
        }
    };
    WishlistDetailLine {
        chat,
        ..lines.line(
            text,
            if chat.is_some() {
                WishlistLineKind::Link
            } else {
                WishlistLineKind::Label
            },
        )
    }
}

/// How the line under a contributor's heading names it: a chat by its
/// identity, a repair by the operation the merge manager's history and logs
/// name it by.
fn contributor_identity(source: Source, identity: &str) -> String {
    match source {
        Source::Chat => format!("chat {identity}"),
        Source::MergeManagerRepair => panel_format(
            "p0549",
            &[(
                "value0",
                &crate::harness_wishlist::repair_operation(identity),
            )],
        ),
    }
}

/// Maps link index (0 = creator, then supporters, then objectors, independent of chronological
/// display order) to a chat ID; Merge Manager repairs occupy a slot and return None.
pub(crate) fn wishlist_linked_chat(entry: &Entry, index: usize) -> Option<&str> {
    let (source, identity) = if index == 0 {
        (entry.creator_source, entry.creator.as_str())
    } else {
        entry
            .endorsements
            .iter()
            .chain(&entry.objections)
            .nth(index - 1)
            .map(|judgement| (judgement.source, judgement.chat.as_str()))?
    };
    matches!(source, Source::Chat).then_some(identity)
}

/// The text a sweep across an opened entry covers, in one bounded allocation,
/// and the empty string while nothing is swept.
pub(crate) fn try_selected_wishlist_text(
    entry: &Entry,
    requests: &[WishlistRequestView],
    selection: Option<LineSelection>,
    limit: usize,
) -> Result<String> {
    let Some(selection) = selection.filter(|selection| !selection.is_empty()) else {
        return Ok(String::new());
    };
    let lines = wishlist_detail_lines(entry, requests);
    try_selected_lines_text(
        selection,
        lines.iter().map(|line| line.text.as_str()),
        limit,
    )
}

fn wishlist_row_color(theme: &MutatorTheme, tone: WishlistTone, kind: WishlistLineKind) -> Color {
    use WishlistLineKind as Kind;
    let palette = theme.palette();
    theme.color(match (tone, kind) {
        (WishlistTone::Objection, Kind::Meta | Kind::Attribution) => {
            palette.wishlist.objecting_subdued
        }
        (WishlistTone::Objection, _) => palette.wishlist.objecting_text,
        (WishlistTone::Request, _) => palette.window.pane_waiting_text,
        (WishlistTone::Comment, Kind::Meta | Kind::Attribution) => palette.wishlist.subdued,
        (WishlistTone::Comment, _) => palette.wishlist.button_label,
        (WishlistTone::Page, Kind::Title | Kind::Heading) => palette.wishlist.title,
        (_, Kind::Meta | Kind::Attribution) => palette.wishlist.subdued,
        (_, Kind::Label) => palette.wishlist.heading,
        (_, Kind::Link) => palette.wishlist.chat_link_label,
        _ => palette.wishlist.text,
    })
}

fn wishlist_button_kind(action: WishlistAction) -> looks::wishlist::WishlistButton {
    use looks::wishlist::WishlistButton as Button;
    match action {
        WishlistAction::Create => Button::Primary,
        WishlistAction::Delete | WishlistAction::DiscardComment => Button::Removal,
        WishlistAction::AcceptRequest(_) => Button::Waiting,
        WishlistAction::Previous | WishlistAction::Next => Button::Quiet,
        _ => Button::Plain,
    }
}

fn wishlist_button_label_color(
    theme: &MutatorTheme,
    kind: looks::wishlist::WishlistButton,
) -> Color {
    use looks::wishlist::WishlistButton as Button;
    let palette = theme.palette();
    theme.color(match kind {
        Button::Primary => palette.transcript.wishlist_badge_text,
        Button::Plain => palette.wishlist.button_label,
        Button::Quiet => palette.wishlist.chat_link_label,
        Button::Removal => palette.wishlist.removal_label,
        Button::Waiting => palette.window.pane_waiting_text,
    })
}

pub(crate) fn render_wishlist(
    canvas: &mut Canvas<'_>,
    dimensions: (u32, u32),
    font: &Font,
    sidebar: i32,
    top: i32,
    panel: &WishlistPanel,
    chrome: WishlistChrome,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().wishlist;
    let (width, height) = dimensions;
    let room = (i32::try_from(width).unwrap_or(i32::MAX) - sidebar - 44).max(1);
    let layout = wishlist_layout(panel, sidebar, width, height, top, font);
    let count_width = layout
        .lines
        .first()
        .filter(|_| panel.selected_entry().is_none())
        .map_or(0, |row| {
            row.area.x + row.area.width - row.text_x + metric(16)
        });
    draw_fitted_text(
        canvas,
        font,
        sidebar + 22,
        top + metric(28),
        panel_text("p0498"),
        (room - count_width).max(1),
        theme.text(typography.title),
        theme.color(palette.wishlist.title),
    );
    let size = theme.text(typography.text);
    let small = size * 0.8;
    let disabled = theme.color(palette.button.on_disabled);
    if let Some(track) = layout.order_track {
        skins::on(canvas).card(track, &looks::wishlist::order_track(), State::REST);
    }
    for (tone, area) in &layout.blocks {
        if tone.carded() {
            skins::on(canvas).card(*area, &looks::wishlist::reply_card(*tone), State::REST);
        } else {
            rounded_rect(
                canvas,
                area.x,
                area.y,
                area.width,
                area.height,
                area.width / 2,
                theme.color(palette.wishlist.heading),
            );
        }
    }
    let opened = panel.selected_entry();
    for (action, area, label) in &layout.buttons {
        let available = panel.request_available(*action);
        match action {
            WishlistAction::CommentField => {
                render_wishlist_comment_field(canvas, font, &theme, *area, panel, chrome);
            }
            WishlistAction::Select(_) => {
                skins::on(canvas).card(*area, &looks::wishlist::entry_card(), State::REST);
            }
            WishlistAction::SortBy(order) => {
                let chosen = panel.order == *order;
                if chosen {
                    skins::on(canvas).button(*area, &looks::wishlist::order_chosen(), State::REST);
                }
                draw_centered_text(
                    canvas,
                    font,
                    area.x + area.width / 2,
                    text_baseline_in(*area, size),
                    &fit_text_prefix(font, label, (area.width - metric(12)).max(1), size),
                    size,
                    theme.color(if chosen {
                        palette.wishlist.button_label
                    } else {
                        palette.wishlist.subdued
                    }),
                );
            }
            WishlistAction::DeleteRow(_) => {
                draw_centered_text(
                    canvas,
                    font,
                    area.x + area.width / 2,
                    text_baseline_in(*area, size),
                    label,
                    size,
                    theme.color(palette.wishlist.subdued),
                );
            }
            WishlistAction::Back => {
                draw_fitted_text(
                    canvas,
                    font,
                    area.x + metric(4),
                    text_baseline_in(*area, size),
                    &format!("← {label}"),
                    (area.width - metric(8)).max(1),
                    size,
                    theme.color(palette.wishlist.chat_link_label),
                );
            }
            WishlistAction::OpenChat(_)
            | WishlistAction::OpenObjectingChat(_)
            | WishlistAction::OpenRequestingChat(_) => {
                let coordinator = match action {
                    WishlistAction::OpenChat(index) | WishlistAction::OpenObjectingChat(index) => {
                        opened.is_some_and(|entry| panel.coordinator_chat(entry, *index))
                    }
                    _ => false,
                };
                let icon = if coordinator {
                    ChatGlyph::Coordinator.width() + CHAT_GLYPH_GAP
                } else {
                    0
                };
                let pad = metric(8);
                if coordinator && area.width >= icon + pad * 2 {
                    paint_wishlist_coordinator(
                        canvas,
                        &theme,
                        Area {
                            x: area.x + pad,
                            ..*area
                        },
                    );
                }
                let link_size = WishlistLineKind::Link.size();
                draw_fitted_text(
                    canvas,
                    font,
                    area.x + pad + icon,
                    text_baseline_in(*area, link_size),
                    label,
                    (area.width - pad * 2 - icon).max(1),
                    link_size,
                    if !available {
                        disabled
                    } else {
                        let tone = match action {
                            WishlistAction::OpenObjectingChat(_) => WishlistTone::Objection,
                            WishlistAction::OpenRequestingChat(_) => WishlistTone::Request,
                            _ => WishlistTone::Support,
                        };
                        wishlist_row_color(&theme, tone, WishlistLineKind::Link)
                    },
                );
            }
            _ => {
                let kind = wishlist_button_kind(*action);
                let fitted = fit_text_prefix(font, label, (area.width - metric(16)).max(1), size);
                draw_skinned_button(
                    canvas,
                    font,
                    *area,
                    &looks::wishlist::button(kind),
                    State::REST.disabled(!available),
                    text_baseline_in(*area, size),
                    &fitted,
                    size,
                    if available {
                        wishlist_button_label_color(&theme, kind)
                    } else {
                        disabled
                    },
                );
            }
        }
    }
    for (tile, support) in &layout.tiles {
        skins::on(canvas).card(*tile, &looks::wishlist::support_tile(), State::REST);
        let center = tile.x + tile.width / 2;
        let number = size * 1.45;
        draw_centered_text(
            canvas,
            font,
            center,
            tile.y + tile.height / 2 + metric(4),
            &format!("+{support}"),
            number,
            theme.color(palette.transcript.wishlist_badge_text),
        );
        let needed = panel_text("wishlist.needed");
        draw_centered_text(
            canvas,
            font,
            center,
            tile.y + tile.height - metric(9),
            &fit_text_prefix(font, needed, (tile.width - metric(6)).max(1), small),
            small,
            theme.color(palette.transcript.wishlist_badge_accent),
        );
    }
    for (chip, area, label) in &layout.chips {
        draw_skinned_button(
            canvas,
            font,
            *area,
            &looks::wishlist::chip(*chip),
            State::REST,
            text_baseline_in(*area, small),
            label,
            small,
            theme.color(match chip {
                WishlistChip::Objection | WishlistChip::Removed => palette.wishlist.removal_label,
                WishlistChip::Chat => palette.transcript.chat_badge_text,
                WishlistChip::Asked => palette.window.pane_waiting_text,
            }),
        );
    }
    let coordinator_color = theme.color(palette.sidebar.chat_coordinator);
    for row in &layout.lines {
        if let (Some(selection), Some((line, range))) = (panel.selection, row.source.as_ref()) {
            draw_wishlist_selection(canvas, font, row, &layout, selection, *line, range);
        }
        let row_size = row.size();
        draw_fitted_text(
            canvas,
            font,
            row.text_x(),
            text_baseline_in(row.area, row_size),
            &row.text,
            row.text_width(font),
            row_size,
            wishlist_row_color(&theme, row.tone, row.kind),
        );
        let support_width = coordinator_support_width(font, row.coordinator_support);
        if support_width > 0 && support_width <= row.area.width {
            let left = row.area.x + row.area.width - support_width + metric(12);
            paint_wishlist_coordinator(
                canvas,
                &theme,
                Area {
                    x: left,
                    ..row.area
                },
            );
            draw_text(
                canvas,
                font,
                left + ChatGlyph::Coordinator.width() + CHAT_GLYPH_GAP,
                row.text_baseline(),
                &format!("+{}", row.coordinator_support),
                size,
                coordinator_color,
            );
        }
    }
    draw_scrollbar(canvas, layout.scrollbar);
    if let Some(menu) = &panel.menu {
        render_wishlist_menu(canvas, width, height, font, menu, chrome.hovered_menu_item);
    }
}

/// Paint the part of one drawn row a sweep covers, under the glyphs it covers.
fn draw_wishlist_selection(
    canvas: &mut Canvas<'_>,
    font: &Font,
    row: &WishlistRow,
    layout: &WishlistLayout,
    selection: LineSelection,
    line: usize,
    range: &Range<usize>,
) {
    let Some(source) = layout.detail.get(line) else {
        return;
    };
    let Some(selected) = selection.line_range(line, &source.text) else {
        return;
    };
    let start = selected.start.max(range.start);
    let end = selected.end.min(range.end);
    if start >= end {
        return;
    }
    let Some(before) = row.text.get(..start - range.start) else {
        return;
    };
    let Some(covered) = row.text.get(start - range.start..end - range.start) else {
        return;
    };
    let size = row.size();
    let left = row.text_x() + text_width(font, before, size).round() as i32;
    let covered_width = text_width(font, covered, size).round().max(1.0) as i32;
    fill_selection(
        canvas,
        left,
        row.area.y + metric(2),
        covered_width,
        row.area.height - metric(4),
    );
}

fn render_wishlist_comment_field(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    area: Area,
    panel: &WishlistPanel,
    chrome: WishlistChrome,
) {
    let palette = &theme.palette().field;
    let size = theme.text(theme.typography().wishlist.text);
    // The same corner the hover lift draws for this control.
    skins::on(canvas).field(
        area,
        &looks::wishlist::comment_field(),
        State::REST.focused(panel.comment_focused && chrome.focused),
    );
    let text_left = area.x + 12;
    let baseline = area.y + metric(25);
    if panel.comment.text().is_empty() {
        draw_fitted_text(
            canvas,
            font,
            text_left,
            baseline,
            panel_text("p0550"),
            area.width - 24,
            size,
            theme.color(palette.placeholder),
        );
    }
    crate::ui::paint::text_layout::paint_editor(
        canvas,
        font,
        &panel.comment,
        Area {
            x: text_left,
            y: area.y + metric(8),
            width: (area.width - 24).max(1),
            height: metric(22),
        },
        baseline,
        size,
        theme.color(palette.text),
        panel.comment_focused && chrome.focused && chrome.caret_visible,
    );
}

fn render_wishlist_menu(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    menu: &WishlistMenu,
    hovered: Option<WishlistMenuItem>,
) {
    let layout = wishlist_menu_layout(menu, width, height);
    render_popup_menu(
        canvas,
        font,
        layout.card,
        &layout.items,
        hovered,
        WishlistMenuItem::label,
    );
}

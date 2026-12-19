use super::*;
use seeddesk_ui::appearance::theme::{
    self,
    shell::{ShellPalette, ShellSpacing},
    Color,
};

/// All shell colours, distances, and edges must be read via these helpers
/// (`shell_rgba`/`shell_theme`, `shell_metric`/`shell_spacing`+`shell_px`, `shell_shape`) so themes
/// reach every shell element.
pub(super) fn shell_rgba(role: impl FnOnce(&ShellPalette) -> Color) -> [u8; 4] {
    theme::with(|theme| role(&theme.palette.shell)).premultiplied()
}

/// The shell's spacing table in the current theme. Pass fields to [`shell_px`]
/// to scale them to the person's text size without repeated thread-local reads.
pub(super) fn shell_spacing() -> ShellSpacing {
    theme::with(|theme| theme.spacing.shell)
}

/// Scales one raw theme spacing value to the person's current text size.
pub(super) fn shell_px(original: i32) -> i32 {
    seeddesk_ui::appearance::metric(original)
}

pub(super) fn shell_metric(role: impl FnOnce(&ShellSpacing) -> i32) -> i32 {
    shell_px(theme::with(|theme| role(&theme.spacing.shell)))
}

/// The shell's corners and edges in the current theme, in logical pixels.
pub(super) fn shell_shape() -> theme::shell::ShellShape {
    theme::with(|theme| theme.shape.shell)
}

macro_rules! shell_metrics {
    ($($(#[$meta:meta])* $name:ident),* $(,)?) => {
        $(
            $(#[$meta])*
            pub(super) fn $name() -> i32 {
                shell_metric(|spacing| spacing.$name)
            }
        )*
    };
}

macro_rules! shell_colors {
    ($($(#[$meta:meta])* $name:ident => $($field:ident).+),* $(,)?) => {
        $(
            $(#[$meta])*
            pub(super) fn $name() -> [u8; 4] {
                shell_rgba(|palette| palette.$($field).+)
            }
        )*
    };
}

// Generation-policy shell UI drawn through the declarative scene: bars and panels are
// pointer-opaque so clicks stay in this generation, while text and icon runs remain
// pointer-transparent decorations inside a claimed surface.

/// Keep room for SeedDesk's warning and microphone marks, including
/// before they appear. A change of activity must not move a target.
/// The tray pitch is also the divisor used to count available slots.
pub(super) fn tray_item_width() -> i32 {
    shell_metric(|s| {
        s.tray_item_width
            .max(ShellSpacing::ORIGINAL.tray_item_width)
    })
}

pub(super) fn bar_height() -> i32 {
    shell_metric(|s| s.bar_height.max(ShellSpacing::ORIGINAL.bar_height))
}

shell_metrics! {
    /// The Menu button fills the bar's full height and the corner of the screen
    /// the bar starts in, so a corner-slammed pointer always hits it.
    menu_button_width,
    menu_entry_height,
    menu_padding,
    menu_row_padding,
    /// How far a row stands inside the panel's own edge, so the lit row never
    /// paints over the border around it.
    menu_row_inset,
    menu_checkbox_gap,
    #[cfg(test)]
    start_caret_width,
    start_row_height,
    start_scrollbar_width,
    start_scrollbar_gap,
    start_footer_button_padding,
    start_footer_icon_gap,
    shutdown_panel_padding,
    /// Space between the bar's right-hand status area and the bar's right edge,
    /// and the minimum gap that area keeps from the Menu button.
    clock_margin,
    /// Space the whole right-hand run of marks keeps from the readings in words.
    tray_gap,
    frame_rate_gap,
    window_button_width,
    window_button_gap,
    /// How far a window button's drawing stays clear of the bar's edges; its
    /// pointer target still reaches through the bottom screen edge.
    window_button_margin,
    window_button_padding,
    #[cfg(test)]
    switcher_min_width,
    #[cfg(test)]
    switcher_margin,
    #[cfg(test)]
    switcher_padding,
    #[cfg(test)]
    switcher_row_gap,
    switcher_icon_width,
    switcher_icon_height,
    volume_padding,
    volume_gap,
    #[cfg(test)]
    volume_value_width,
    #[cfg(test)]
    warning_window_min_width,
    warning_window_row_height,
    warning_window_row_text_gap,
    #[cfg(test)]
    calendar_header_height,
    #[cfg(test)]
    calendar_weekday_height,
    calendar_cell_width,
    calendar_cell_height,
    /// The square every status mark is drawn across, matching program tray icons.
    status_icon_size,
    /// Fixed width so the row of dots never reveals passphrase length.
    lock_field_width,
    #[cfg(test)]
    lock_field_min_width,
    #[cfg(test)]
    lock_field_margin,
    lock_caret_width,
    lock_caret_inset,
    lock_forecast_gap,
    lock_forecast_margin,
    #[cfg(test)]
    lock_forecast_control_padding,
    title_bar_height,
    title_bar_min_client_height,
    title_button_width,
    title_bar_padding,
    seed_icon_width,
    seed_icon_height,
}

shell_colors! {
    switcher_rgba => panel,
    switcher_icon_rgba => text,
    switcher_selected_rgba => menu_hover,
    volume_track_rgba => start_track,
    volume_fill_rgba => seed,
    volume_muted_rgba => volume_muted,
    snip_veil_rgba => snip_veil,
    settling_veil_rgba => settling_veil,
    appearance_settling_veil_rgba => appearance_settling_veil,
    display_confirmation_veil_rgba => display_confirmation_veil,
    remote_control_paused_rgba => remote_control_paused,
    widget_pick_veil_rgba => widget_pick_veil,
    tray_icon_rgba => tray_icon,
    warning_rgba => status.warning,
    #[cfg(test)]
    warning_count_rgba => status.on_warning,
    /// Distinct diagnostic gray so screendumps tell a drawn reading from a missing one.
    frame_rate_rgba => frame_rate,
    panel_rgba => panel,
    panel_edge_rgba => panel_edge,
    panel_inset_rgba => panel_inset,
    panel_control_rgba => panel_control,
    panel_control_hover_rgba => panel_control_hover,
    panel_disabled_rgba => panel_disabled,
    calendar_heading_rgba => calendar_heading,
    /// Uses its own shades rather than the volume overlay's so a screendump
    /// can tell the bar level reading apart from the volume panel while both
    /// are visible.
    #[cfg(test)]
    status_level_fill_rgba => tray_icon,
    #[cfg(test)]
    status_tip_rgba => status_tip,
    bar_rgba => bar,
    bar_edge_rgba => bar_edge,
    button_hover_rgba => button_hover,
    button_armed_rgba => button_armed,
    desktop_button_rgba => desktop_button,
    /// Distinct lighter green outline for the focused window's bar chip,
    /// separate from the sprout and the window focus ring in screendumps.
    window_button_focus_edge_rgba => window_button_focus_edge,
    /// Distinct orange for a bar chip requesting attention, separate from
    /// notification amber so a waiting window and a waiting message never look
    /// like the same mark.
    window_attention_rgba => status.attention,
    #[cfg(test)]
    pinned_closed_rgba => pinned_closed,
    pinned_closed_text_rgba => pinned_closed_text,
    seed_rgba => seed,
    #[cfg(test)]
    window_count_rgba => seed,
    menu_rgba => menu,
    menu_edge_rgba => menu_edge,
    menu_hover_rgba => menu_hover,
    menu_separator_rgba => menu_separator,
    menu_disabled_text_rgba => menu_disabled_text,
    start_detail_rgba => start_detail,
    #[cfg(test)]
    start_placeholder_rgba => start_placeholder,
    start_accent_rgba => seed,
    #[cfg(test)]
    start_thumb_rgba => start_thumb,
    #[cfg(test)]
    start_thumb_held_rgba => start_thumb_held,
    text_rgba => text,
    curtain_rule_rgba => curtain_rule,
    lock_refused_rgba => status.error,
    lock_dim_text_rgba => lock_dim_text,
    lock_selection_rgba => menu_hover,
    lock_caret_rgba => text,
    #[cfg(test)]
    lock_forecast_rgba => panel,
    #[cfg(test)]
    lock_forecast_control_rgba => forecast_control,
    resize_icon_rgba => pointer_outline,
    /// Brighter green ring around the window holding the keyboard, kept distinct
    /// from [`seed_rgba()`] so screendumps separate the sprout from focus rings.
    focus_border_rgba => focus_border,
    window_snap_preview_rgba => window_snap_preview,
    window_snap_preview_edge_rgba => focus_border,
    title_bar_rgba => panel,
    title_bar_edge_rgba => panel_edge,
}

/// The square icon column a menu row reserves behind its padding. The power
/// symbol is drawn from its center, so this is stated as the half extent it is
/// sampled over.
pub(super) const MENU_ICON_HALF_EXTENT: i32 = 6;

/// How long after one press inside the search field the next press there is
/// still part of the same gesture — the second taking a word and the third the
/// whole line — and how far from the first such a press may land.
pub(super) const START_SEARCH_PRESS_INTERVAL: Duration = Duration::from_millis(400);
pub(super) const START_SEARCH_PRESS_DISTANCE: f64 = 5.0;
pub(super) const START_ROW_ICON_SIZE: i32 = 24;
pub(super) const START_SCROLLBAR_MIN_THUMB: i32 = 24;
pub(super) const START_SCROLL_ROWS: f64 = 3.0;
pub(super) const START_FOOTER_ICON_SIZE: i32 = MENU_ICON_HALF_EXTENT * 2 + 1;

// 10s gives ordinary clients time to close and recording encoders time to drain without feeling
// frozen. Expiry only changes the UI controls offered; it never triggers shutdown or logout by
// itself.
pub(super) const SHUTDOWN_GRACE_MICROS: u64 = 10_000_000;
pub(super) const SHUTDOWN_WAKE_MICROS: u64 = 100_000;
/// A session-ending record is generation state and crosses the wire on every
/// input event. This bound limits simultaneous tracked windows.
pub(super) const MAX_SHUTDOWN_TRACKED_WINDOWS: usize = 2_048;
pub(super) const MAX_ATTENTION_WINDOWS: usize = 2_048;

/// The square a program is given to draw its own tray icon in, centered in its
/// item's box. Everything outside it belongs to the bar, so two neighbouring
/// icons never touch and none of them reaches the bar's edges.
pub(super) const TRAY_INLAY_SIZE: i32 = 20;
/// Rate the tray host reads animated icons / open tray menus back at.
pub(super) const TRAY_FRAME_MICROS: u64 = 100_000;
/// A second bounded host batch is folded promptly when the first did not
/// empty the queue.
pub(super) const NOTIFICATION_FRAME_MICROS: u64 = 100_000;

pub(super) fn window_button_mark_width() -> i32 {
    window_icon_width() + window_button_padding() * 2
}

/// Compact strips use mark width; full strips use preferred width when it fits or divide space
/// evenly down to mark width. Capacity checks stop the list before that minimum can overhang.
pub(super) fn window_button_resting_width(strip: Rect, count: usize, full: bool) -> i32 {
    if !full || count == 0 {
        return window_button_mark_width();
    }
    let count = i32::try_from(count).expect("window button count fits i32");
    ((strip.width + window_button_gap()) / count - window_button_gap())
        .clamp(window_button_mark_width(), window_button_width())
}

/// How long a primary press on a bar chip may last and still be a click.
/// Holding past this is the start of a reorder, so letting go must not also
/// switch to the chip or put its window away.
pub(super) const BAR_BUTTON_CLICK_INTERVAL: Duration = Duration::from_millis(400);
/// How far the pointer may wander from where it took a bar chip and still
/// count as a click, in logical pixels.
pub(super) const BAR_BUTTON_CLICK_REACH: f64 = 5.0;

pub(super) fn window_icon_width() -> i32 {
    shell_metric(|spacing| spacing.window_icon_half_width) * 2 + 1
}
pub(super) fn window_icon_height() -> i32 {
    shell_metric(|spacing| spacing.window_icon_half_height) * 2 + 1
}
pub(super) const WINDOW_COUNT_SIZE: i32 = 13;

// The volume panel: what the desktop shows for a moment when a volume key is
// pressed, on the screen the pointer is on.
/// Grid step every volume key press snaps to, in percent.
pub(super) const VOLUME_STEP_PERCENT: u32 = 5;
pub(super) const VOLUME_NOTICE_MICROS: u64 = 1_600_000;
pub(super) const VOLUME_ICON_SIZE: i32 = 20;
/// Smallest mark a non-zero volume still leaves on the sunken track.
pub(super) const VOLUME_FILL_MINIMUM: i32 = 2;
/// Shortest volume bar worth drawing; narrower screens omit the panel while
/// volume keys keep working.
pub(super) const VOLUME_MIN_TRACK: i32 = 40;

#[cfg(test)]
pub(super) const TERMINAL_ICON_RECTS: &[(i32, i32, i32, i32)] = PatchMark::SwitcherTerminal.rects();
#[cfg(test)]
pub(super) const GENERIC_ICON_RECTS: &[(i32, i32, i32, i32)] = PatchMark::SwitcherPlain.rects();

pub(super) const SETTINGS_CHECKBOX: i32 = 16;
/// How far, in preview pixels, a dragged display snaps onto a neighbour's edge.
pub(super) const SETTINGS_SNAP: i32 = 14;
/// Percent of render scale one pixel of pointer travel adds while dragging scale.
pub(super) const SETTINGS_SCALE_PERCENT_PER_PIXEL: f64 = 1.0;

pub(super) const WARNING_WINDOW_ROW_CLOSE_SIZE: i32 = 24;
pub(super) const WARNING_WINDOW_ROW_ICON_SIZE: i32 = 24;
pub(super) const WARNING_WINDOW_MAX_ROWS: usize = 8;
pub(super) const WARNING_WINDOW_SCROLL_ROWS: f64 = 3.0;

/// Seconds offered by the Lock after setting. Zero is Never. Ten minutes is
/// the durable default for a new profile.
pub(super) const LOCK_AFTER_CHOICES_SECONDS: &[u64] = &[0, 60, 5 * 60, 10 * 60, 30 * 60];
pub(super) const DEFAULT_LOCK_AFTER_SECONDS: u64 = 10 * 60;
pub(super) const MICROS_PER_SECOND: u64 = 1_000_000;

// Calendar panel constants: Monday through Sunday, six rows so every month
// keeps one size and one place.
pub(super) const CALENDAR_COLUMNS: i32 = 7;
pub(super) const CALENDAR_ROWS: i32 = 6;

pub(super) const SNIP_PADDING: i32 = 12;
pub(super) const SNIP_BUTTON_HEIGHT: i32 = 28;
pub(super) const SNIP_BUTTON_GAP: i32 = 6;
pub(super) const SNIP_HINT_GAP: i32 = 8;
pub(super) const SNIP_TOOLBAR_MARGIN: i32 = 26;
/// Thinnest selection the snipping tool copies, in logical pixels.
pub(super) const SNIP_MIN_REGION: i32 = 4;

/// The colour a chat's controlled windows wear — their frame, their badge
/// and its agent's pointer — when the Mutator named the chat.
pub(super) fn remote_input_rgba(
    input: &seeddesk_core::window_access::RemoteWindowInput,
) -> [u8; 4] {
    if input.label.is_empty() {
        shell_rgba(|palette| palette.remote_control)
    } else {
        shell_rgba(|palette| palette.remote_control_tint(input.tint))
    }
}
/// Premultiplied black at alpha 1/255: broker refuses alpha 0, while 1/255
/// stays invisible and claims the pointer.
pub(super) const POINTER_CLAIM_RGBA: [u8; 4] = [0, 0, 0, 1];

pub(super) const WIDGET_PICK_CAPTION_PADDING: i32 = 8;
pub(super) const WIDGET_PICK_CAPTION_GAP: i32 = 12;
/// Exact arbitrary-region art reserved across every output. A deliberately
/// pathological provider cannot consume the shell's entire scene budget; it
/// falls back to one visibly labelled bounding region instead.
pub(super) const WIDGET_PICK_MAX_EXACT_ELEMENTS: usize = 12_000;

pub(super) fn status_mark_half() -> i32 {
    status_icon_size() / 2
}
pub(super) const BATTERY_FILL_DESIGN: (f32, f32, f32, f32) = (-5.4, -1.7, 8.8, 3.4);
pub(super) const STATUS_LEVEL_HEIGHT: i32 = 2;

/// One item of the bar's built-in status tray. The tray is generation shell UI
/// like the bar itself: the broker knows nothing about it, and nothing about
/// which of its slots a program's own icon may stand in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrayItem {
    /// Opens recent application notifications on this item's own output.
    Notifications,
    Warnings,
    /// Opens and closes the On-screen Keyboard. The keyboard's own geometry
    /// answers the press, through the same contact policy as its keys.
    Keyboard,
}

/// The keyboard stands beside the bell, ahead of the warning badge, so the
/// badge coming and going never moves the button a finger is reaching for.
pub(super) const BUILT_IN_TRAY_ITEMS: &[TrayItem] = &[
    TrayItem::Notifications,
    TrayItem::Keyboard,
    TrayItem::Warnings,
];

/// The shell's own tray controls for this request. The warning badge does not
/// reserve a blank slot: no current warnings means no item at all.
pub(super) fn built_in_tray_items() -> &'static [TrayItem] {
    let count = if warning_count() == 0 { 2 } else { 3 };
    &BUILT_IN_TRAY_ITEMS[..count]
}

pub(super) const PINNED_CLOSED_PERCENT: u32 = 34;

/// The sheet the lock screen, the shutdown confirmation and the
/// authentication sheet stand on. It is opaque whatever the theme says:
/// nothing of the desktop may show through a curtain that protects it.
pub(super) fn curtain_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.curtain.with_alpha(u8::MAX))
}
pub(super) fn lock_field_border() -> i32 {
    shell_shape().field_border
}
pub(super) const LOCK_DOT_SIZE: i32 = 9;
/// Matches `lock_field_width()` so the lock screen forms one column, and uses the `panel` plate
/// rather than `curtain` because `curtain` is near the bar's tone and fading text into it would
/// look like an unlocked bar in screendumps.
pub(super) fn lock_forecast_width() -> i32 {
    lock_field_width()
}
pub(super) const LOCK_FORECAST_CELLS: usize = 5;
pub(super) const LOCK_FORECAST_MARK_SIZE: i32 = 30;
pub(super) const LOCK_FORECAST_CELL_MARK_SIZE: i32 = 14;

/// The one span a hidden pointer is declared as (premultiplied alpha 1/255).
pub(super) const HIDDEN_CURSOR_RGBA: [u8; 4] = [0, 0, 0, 1];

pub(super) fn focus_border_width() -> i32 {
    // Bound a custom width before scaling so it cannot vanish or overflow.
    // Large text can still expand the outline beyond the resize band.
    let width = shell_shape().focus_ring.clamp(1, RESIZE_BAND_OUTSIDE);
    shell_px(width).min(RESIZE_BAND_OUTSIDE)
}

// Server-side title bars are carved out of the top of a window's rectangle
// rather than drawn beside it, so the window never grows out of its work area.
/// How long after one press on the strip beside the title controls a second
/// press on the same window fills its work area or restores its free rectangle.
pub(super) const TITLE_BAR_TOGGLE_INTERVAL: Duration = Duration::from_millis(400);
/// Max pointer distance between the two toggle presses, in logical screen coordinates rather than
/// window-local because the window itself moves under a double-click started on a filled bar.
pub(super) const TITLE_BAR_TOGGLE_REACH: f64 = 5.0;
/// Drag threshold on an arranged window's title bar: a click within this reach focuses without
/// relinquishing its maximized, half, or quarter slot, while motion beyond it starts an anchored
/// carry.
pub(super) const TITLE_BAR_DRAG_REACH: f64 = 5.0;
pub(super) const TITLE_MARK_HALF_EXTENT: i32 = 6;

/// The Menu button's mark: a sprout stored as one hex coverage nibble per
/// pixel, row by row, composed through anti-aliased run merging.
pub(super) const SEED_ICON_ROWS: &[&str] = &[
    "00000000000016a4",
    "000000000006eff5",
    "23000000009ffff2",
    "7fe9200007ffffc0",
    "6fffe4027fffff40",
    "2ffffe38ffffe500",
    "0affffccfed92000",
    "01cfffffa0000000",
    "0018efffa0000000",
    "0000025fb0000000",
    "0000003fe0000000",
    "0000001ff5000000",
    "0000000dfe100000",
    "00000007ff500000",
];

#[cfg(test)]
pub(super) const FLOAT_PERIOD_MICROS: u64 = 1_500_000;
#[cfg(test)]
pub(super) const FLOAT_RISE_MICROS: u64 = 240_000;
/// Rate the floating sprout requests frames while hovered (~30 Hz: every step
/// stays well under one device pixel).
pub(super) const FLOAT_FRAME_MICROS: u64 = 33_000;
/// The most time one step of the float may advance by: a late wakeup from a
/// busy session must not jump the mark across its arc.
pub(super) const FLOAT_MAX_STEP_MICROS: u64 = 100_000;
/// Sub-positions the mark is sampled at inside one device pixel for smooth
/// anti-aliased motion. Each sub-position is one cached rasterization per
/// render scale, which is why there are eight of them and not sixty.
pub(super) const FLOAT_SUBPIXELS: i32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MenuAction {
    /// One of the applications this generation declares itself, at the size it
    /// opens in. These are launched by identifier, because the broker's
    /// registry already holds their whole command line.
    Launch {
        application_id: &'static str,
        width: i32,
        height: i32,
    },
    /// One first-class repository app, by its place in the active catalog.
    LaunchCatalog(usize),
    /// One program the system has a desktop entry for, by its place in the
    /// menu's own list. Everything about it — its name, its picture, its
    /// command line — is read off that entry rather than declared here.
    LaunchEntry(usize),
    Lock,
    Suspend,
    /// Begin the shared courteous close/inhibitor negotiation and perform this
    /// exact session directive only after it succeeds or is explicitly forced.
    SessionEnd(SessionDirective),
    /// One entry of the desktop's action catalogue: what a key bound to it
    /// and `seeddesk-action run` do as well.
    Desktop(DesktopCommand),
    /// Put one kept copy back on the clipboard, by the broker's identity for
    /// it rather than its place in the history, which a newer copy changes.
    RestoreClipboard(u64),
    /// Type one emoji, by its place in the shared emoji catalogue, into the
    /// window holding the keyboard.
    InsertEmoji(usize),
}

/// Action-specific wording for the shared courteous session-ending flow; Restart, Log out, and Shut
/// down share the same protocol and transaction, differing only in sheet text and the emitted
/// broker directive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SessionEndLabels {
    pub(super) action: &'static str,
    pub(super) confirmation: &'static str,
    pub(super) question: &'static str,
    pub(super) progress: &'static str,
    pub(super) delayed: &'static str,
    pub(super) cancel: &'static str,
    pub(super) force: &'static str,
    pub(super) noun: &'static str,
    pub(super) final_step: &'static str,
}

pub(super) fn session_end_labels(directive: SessionDirective) -> SessionEndLabels {
    match directive {
        SessionDirective::PowerOff => SessionEndLabels {
            action: ui_static("Shut down"),
            confirmation: ui_static("Shutdown confirmation"),
            question: ui_static("Shut down this computer?"),
            progress: ui_static("Shutting down safely"),
            delayed: ui_static("Shutdown is still being delayed"),
            cancel: ui_static("Cancel shutdown"),
            force: ui_static("Shut down anyway"),
            noun: ui_static("shutdown"),
            final_step: ui_static("Preparing the final shutdown step."),
        },
        SessionDirective::Reboot => SessionEndLabels {
            action: ui_static("Restart"),
            confirmation: ui_static("Restart confirmation"),
            question: ui_static("Restart this computer?"),
            progress: ui_static("Restarting safely"),
            delayed: ui_static("Restart is still being delayed"),
            cancel: ui_static("Cancel restart"),
            force: ui_static("Restart anyway"),
            noun: ui_static("restart"),
            final_step: ui_static("Preparing the final restart step."),
        },
        SessionDirective::EndSession => SessionEndLabels {
            action: ui_static("Log out"),
            confirmation: ui_static("Log out confirmation"),
            question: ui_static("Log out of this session?"),
            progress: ui_static("Logging out safely"),
            delayed: ui_static("Log out is still being delayed"),
            cancel: ui_static("Cancel log out"),
            force: ui_static("Log out anyway"),
            noun: ui_static("logout"),
            final_step: ui_static("Preparing the final log out step."),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum MenuIcon {
    Power,
    Search,
}

/// Application declared in this generation's manifest; `menu_detail` is `Some` only when SeedDesk
/// supplies a Start-menu row, letting system compatibility launches keep window identity without
/// adding launcher rows.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct OwnApplication {
    pub(super) label: &'static str,
    pub(super) menu_detail: Option<&'static str>,
    pub(super) mark: WindowIcon,
    pub(super) application_id: &'static str,
    pub(super) width: i32,
    pub(super) height: i32,
}

pub(super) type CatalogApplication = RepositoryApplication;

thread_local! {
    /// Recent catalogs kept so rejected app-only activations can revert without resending icon
    /// bytes.
    pub(super) static REPOSITORY_CATALOGS: RefCell<VecDeque<(String, Rc<Vec<CatalogApplication>>)>> =
        const { RefCell::new(VecDeque::new()) };
    pub(super) static ACTIVE_REPOSITORY_CATALOG: RefCell<(String, Rc<Vec<CatalogApplication>>)> =
        RefCell::new((String::new(), Rc::new(Vec::new())));
}

pub(super) const MAX_CACHED_REPOSITORY_CATALOGS: usize = 8;

pub(super) fn catalog_applications() -> Rc<Vec<CatalogApplication>> {
    ACTIVE_REPOSITORY_CATALOG.with(|active| Rc::clone(&active.borrow().1))
}

/// Eagerly verifies every declared PNG decodes before the generation handshake (Python only checks
/// file headers), preventing a broken app icon from failing later during Start-menu drawing.
pub(super) fn select_repository_catalog(
    identity: &str,
    supplied: Option<&RepositoryCatalog>,
) -> Result<bool> {
    if identity.is_empty() {
        if supplied.is_some() {
            bail!("an empty repository catalog identity cannot carry catalog data");
        }
        let changed = ACTIVE_REPOSITORY_CATALOG.with(|active| {
            let mut active = active.borrow_mut();
            let changed = !active.0.is_empty();
            *active = (String::new(), Rc::new(Vec::new()));
            changed
        });
        if changed {
            adopt_repository_catalog();
        }
        warnings::note_applications_settled();
        return Ok(changed);
    }
    if let Some(catalog) = supplied {
        validate_repository_catalog(catalog)?;
        if repository_catalog_identity(catalog) != identity {
            bail!("repository app catalog does not match its content identity");
        }
        for application in &catalog.applications {
            if !application.icon_png.is_empty() {
                icon::decode_png(&application.icon_png).with_context(|| {
                    format!("decode icon for repository app {:?}", application.id)
                })?;
            }
        }
        REPOSITORY_CATALOGS.with(|catalogs| {
            let mut catalogs = catalogs.borrow_mut();
            catalogs.retain(|(known, _)| known != identity);
            catalogs.push_back((identity.to_owned(), Rc::new(catalog.applications.clone())));
            while catalogs.len() > MAX_CACHED_REPOSITORY_CATALOGS {
                catalogs.pop_front();
            }
        });
    }
    let applications = REPOSITORY_CATALOGS.with(|catalogs| {
        catalogs
            .borrow()
            .iter()
            .find(|(known, _)| known == identity)
            .map(|(_, applications)| Rc::clone(applications))
    });
    let applications = applications.context("repository app catalog identity is unknown")?;
    let changed = ACTIVE_REPOSITORY_CATALOG.with(|active| {
        let mut active = active.borrow_mut();
        let changed = active.0 != identity;
        *active = (identity.to_owned(), applications);
        changed
    });
    if changed {
        adopt_repository_catalog();
    }
    // Must run after publishing applications, even if unchanged, so the warning collector can
    // start.
    warnings::note_applications_settled();
    Ok(changed)
}

/// Builds warning-collector sources for the active catalog; the collector runs on a dedicated
/// thread rather than per-request because app warnings persist while the app is not running.
pub(super) fn warning_sources(
    applications: &[CatalogApplication],
) -> Vec<(String, Option<String>)> {
    applications
        .iter()
        .map(|application| {
            (
                application.id.clone(),
                application
                    .repository
                    .clone()
                    .filter(|_| application.capabilities.confined()),
            )
        })
        .collect()
}

pub(super) fn adopt_repository_catalog() {
    MENU_ITEMS.with(|items| *items.borrow_mut() = None);
    DECLARED_PROGRAMS.with(|programs| programs.borrow_mut().clear());
    EMBEDDED_PROGRAM_PICTURES.with(|pictures| pictures.borrow_mut().clear());
    warnings::publish_applications(warning_sources(&catalog_applications()));
}

pub(super) const OWN_APPLICATIONS: &[OwnApplication] = &[
    #[cfg(test)]
    OwnApplication {
        label: seeddesk_core::repository_apps::TERMINAL_TITLE,
        menu_detail: None,
        mark: WindowIcon::Terminal,
        application_id: TERMINAL_APPLICATION_ID,
        width: TERMINAL_WIDTH,
        height: TERMINAL_HEIGHT,
    },
    OwnApplication {
        label: seeddesk_core::repository_apps::MUTATOR_TITLE,
        menu_detail: Some("Change this desktop while it runs"),
        mark: WindowIcon::Mutator,
        application_id: MUTATOR_APPLICATION_ID,
        width: MUTATOR_WIDTH,
        height: MUTATOR_HEIGHT,
    },
];

pub(super) fn own_menu_applications(
) -> impl Iterator<Item = (&'static OwnApplication, &'static str)> {
    OWN_APPLICATIONS
        .iter()
        .filter_map(|application| application.menu_detail.map(|detail| (application, detail)))
}

/// One thing the session footer can do, and the word on the button that does
/// it. These are the ends of a session rather than programs, so they stand
/// apart from the list and are never reached by typing a program's name.
pub(super) struct SessionButton {
    pub(super) label: &'static str,
    pub(super) icon: Option<MenuIcon>,
    pub(super) action: MenuAction,
}

pub(super) const SESSION_BUTTONS: &[SessionButton] = &[
    SessionButton {
        label: "Suspend",
        icon: None,
        action: MenuAction::Suspend,
    },
    SessionButton {
        label: "Lock",
        icon: None,
        action: MenuAction::Lock,
    },
    SessionButton {
        label: "Log out",
        icon: None,
        action: MenuAction::SessionEnd(SessionDirective::EndSession),
    },
    SessionButton {
        label: "Restart",
        icon: None,
        action: MenuAction::SessionEnd(SessionDirective::Reboot),
    },
    SessionButton {
        label: "Shut down",
        icon: Some(MenuIcon::Power),
        action: MenuAction::SessionEnd(SessionDirective::PowerOff),
    },
];

/// Maps Start-menu headings to registered desktop-entry categories. Programs declaring multiple
/// categories are filed under the first matching heading here, so `MENU_CATEGORIES` order
/// determines placement.
pub(super) struct MenuCategory {
    pub(super) label: &'static str,
    pub(super) declared: &'static [&'static str],
}

pub(super) const MENU_CATEGORIES: &[MenuCategory] = &[
    MenuCategory {
        label: "Accessories",
        declared: &["Utility"],
    },
    MenuCategory {
        label: "Development",
        declared: &["Development"],
    },
    MenuCategory {
        label: "Games",
        declared: &["Game"],
    },
    MenuCategory {
        label: "Graphics",
        declared: &["Graphics"],
    },
    MenuCategory {
        label: "Internet",
        declared: &["Network"],
    },
    MenuCategory {
        label: "Multimedia",
        declared: &["AudioVideo", "Audio", "Video"],
    },
    MenuCategory {
        label: "Office",
        declared: &["Office"],
    },
    MenuCategory {
        label: "Learning",
        declared: &["Science", "Education"],
    },
    MenuCategory {
        label: "System",
        declared: &["Settings", "System"],
    },
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum MenuFilter {
    #[default]
    All,
    /// Every SeedDesk application—both generation-declared and repository-native (`Catalog`)
    /// apps—so searching under SeedDesk's name shows all of them.
    Own,
    /// Apps the user keeps in this repository and this generation compiled.
    /// They also stand under [`MenuFilter::Own`]; this is the narrower heading
    /// that reaches them on their own.
    Catalog,
    Category(usize),
    /// Everything whose entry declares no category any heading claims. A
    /// program filed nowhere is still installed, and a rail that could not
    /// reach it would be a rail that hides programs.
    Other,
    /// Desktop actions, in-app places, and saved commands: included in search results under every
    /// heading, but omitted from unsearched listings so those stay program-only.
    Actions,
    /// The copies the clipboard history keeps, newest first. Not a heading of
    /// programs at all, so no other heading lists them and this one lists
    /// nothing else.
    Clipboard,
    /// Every emoji a keyboard offers, typed into the window being typed into.
    /// Like the clipboard history, no other heading lists them.
    Emoji,
    /// Currently active desktop shortcuts with their key bindings in catalogue order; unlike
    /// `Actions`, this sheet of keys is excluded from `All` and every other heading.
    Shortcuts,
}

pub(super) fn menu_filter_label(filter: MenuFilter) -> &'static str {
    ui_static(match filter {
        MenuFilter::All => "All programs",
        MenuFilter::Own => "SeedDesk",
        MenuFilter::Catalog => "My Apps",
        MenuFilter::Category(index) => MENU_CATEGORIES[index].label,
        MenuFilter::Other => "Other",
        MenuFilter::Actions => "Actions",
        MenuFilter::Clipboard => "Clipboard",
        MenuFilter::Emoji => "Emoji",
        MenuFilter::Shortcuts => "Keyboard shortcuts",
    })
}

//! The conversation: bubbles, marks, activity, the find bar, the message field
//! and the status line above it.

use super::super::super::Role;
use super::super::readability::{Pair, PairGroup, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptPalette {
    /// The status line while a chat's record is not yet safely prepared, loaded
    /// or published.
    pub status_unsettled: Color,
    /// The status line when something is slow, unconfirmed or needs the
    /// reader's attention.
    pub status_warning: Color,
    /// The status line while the chat starts, sends, gates, waits on purpose or
    /// runs elsewhere.
    pub status_working: Color,
    /// The status line while the chat is idle, connecting or disconnected.
    pub status_idle: Color,
    /// The ordinary text of a message, which its markdown colours are mixed
    /// from.
    pub message_text: Color,
    /// A link in a message, drawn ruled so it reads as something to follow.
    pub link: Color,
    pub provider_activity_summary: Color,
    pub provider_activity_command: Color,
    pub background_task: Color,
    pub use_template: Color,
    pub use_template_text: Color,
    /// The ring around the message field while it writes a question's answer.
    pub answer_field_ring: Color,
    /// The ring round the turn holder's handover tile while turns cannot be
    /// handed over.
    pub handover_holder_ring_dimmed: Color,
    pub handover_holder_tile: Color,
    pub handover_tile: Color,
    /// A handover tile while a turn is in flight and none can be pressed.
    pub handover_tile_dimmed: Color,
    pub handover_text: Color,
    pub handover_text_dimmed: Color,
    pub message_field_band: Color,
    pub message_field_focused: Color,
    pub message_field: Color,
    pub message_field_placeholder: Color,
    pub message_field_text: Color,
    /// The note in the message field while its layout is prepared or failed.
    pub layout_note: Color,
    /// The face of the badge standing for a pointed widget.
    pub widget_badge_fill: Color,
    /// The crosshair on a pointed widget's badge.
    pub widget_badge_accent: Color,
    pub widget_badge_dot: Color,
    pub widget_badge_text: Color,
    pub video_play_disc: Color,
    /// The play triangle on a video thumbnail.
    pub video_play_sign: Color,
    pub user_label: Color,
    pub system_label: Color,
    pub user_bubble: Color,
    pub system_bubble: Color,
    pub answer_bubble: Color,
    pub picture_hover: Color,
    pub open_message: Color,
    pub open_message_text: Color,
    pub save_template: Color,
    pub save_template_text: Color,
    pub delete_queued: Color,
    pub delete_queued_text: Color,
    pub failure_bubble: Color,
    pub failure_accent: Color,
    /// The time above a bubble, and the quiet headings of activity blocks.
    pub message_time: Color,
    /// A small control in the conversation: stepper buttons, account choice,
    /// Show/Hide, Stop tasks.
    pub small_control: Color,
    /// The label on a small control, and a stepper's count.
    pub small_control_text: Color,
    /// A stepper button's sign once its count can go no further that way.
    pub small_control_spent: Color,
    pub jump_edge: Color,
    pub jump: Color,
    pub jump_hover: Color,
    pub jump_text: Color,
    pub mark_hover: Color,
    /// The rail mark of a reader's message that is on screen now.
    pub mark_reading: Color,
    /// A rail mark of the reader's own message at rest.
    pub mark: Color,
    pub code_copy_edge: Color,
    pub code_copy: Color,
    /// The Copy pill while the pointer rests on the pill itself.
    pub code_copy_hover: Color,
    pub code_copy_text: Color,
    pub find_bar_edge: Color,
    pub find_bar: Color,
    pub find_placeholder: Color,
    pub find_counter: Color,
    pub find_no_match: Color,
    pub find_button_hover: Color,
    pub find_match: Color,
    pub find_current_match: Color,
    /// The edge along every match a search found, which tells a match apart
    /// wherever its mark cannot stand apart from what it is drawn over
    /// without dimming the words on it.
    pub find_match_edge: Color,
    /// The outline and speaker's name of a message the Mutator addressed to the
    /// agent.
    pub instruction_accent: Color,
    pub instruction_bubble: Color,
    pub chat_badge_fill: Color,
    /// The linked-frames sign on a chat badge.
    pub chat_badge_accent: Color,
    pub chat_badge_text: Color,
    pub wishlist_badge_fill: Color,
    /// The list sign on a wishlist badge.
    pub wishlist_badge_accent: Color,
    pub wishlist_badge_text: Color,
    /// The one-pixel frame round a drawn picture.
    pub picture_frame: Color,
}

impl TranscriptPalette {
    pub const ORIGINAL: Self = Self {
        status_unsettled: Color::rgb(212, 138, 42),
        status_warning: Color::rgb(242, 183, 97),
        status_working: Color::rgb(179, 157, 255),
        status_idle: Color::rgb(145, 150, 165),
        message_text: Color::rgb(242, 243, 247),
        link: Color::rgb(145, 195, 255),
        provider_activity_summary: Color::rgb(210, 214, 226),
        provider_activity_command: Color::rgb(176, 183, 201),
        background_task: Color::rgb(210, 214, 226),
        use_template: Color::rgb(54, 58, 72),
        use_template_text: Color::rgb(230, 233, 242),
        answer_field_ring: Color::rgb(122, 160, 240),
        handover_holder_ring_dimmed: Color::rgb(64, 68, 84),
        handover_holder_tile: Color::rgb(45, 43, 58),
        handover_tile: Color::rgb(44, 47, 59),
        handover_tile_dimmed: Color::rgb(34, 37, 46),
        handover_text: Color::rgb(230, 233, 242),
        handover_text_dimmed: Color::rgb(122, 127, 142),
        message_field_band: Color::rgb(27, 30, 38),
        message_field_focused: Color::rgb(55, 59, 73),
        message_field: Color::rgb(42, 45, 56),
        message_field_placeholder: Color::rgb(145, 150, 165),
        message_field_text: Color::rgb(244, 245, 248),
        layout_note: Color::rgb(180, 186, 204),
        widget_badge_fill: Color::rgb(42, 57, 82),
        widget_badge_accent: Color::rgb(143, 180, 255),
        widget_badge_dot: Color::rgb(223, 233, 255),
        widget_badge_text: Color::rgb(232, 238, 250),
        video_play_disc: Color::rgb(26, 29, 37),
        video_play_sign: Color::rgb(245, 247, 251),
        user_label: Color::rgb(153, 157, 171),
        system_label: Color::rgb(242, 183, 97),
        user_bubble: Color::rgb(82, 49, 187),
        system_bubble: Color::rgb(67, 52, 42),
        answer_bubble: Color::rgb(45, 49, 61),
        picture_hover: Color::rgb(125, 184, 255),
        open_message: Color::rgb(62, 82, 132),
        open_message_text: Color::rgb(238, 241, 250),
        save_template: Color::rgb(74, 58, 154),
        save_template_text: Color::rgb(238, 235, 250),
        delete_queued: Color::rgb(72, 48, 118),
        delete_queued_text: Color::rgb(238, 235, 250),
        failure_bubble: Color::rgb(74, 34, 40),
        failure_accent: Color::rgb(233, 148, 148),
        message_time: Color::rgb(156, 161, 177),
        small_control: Color::rgb(38, 41, 52),
        small_control_text: Color::rgb(206, 210, 222),
        small_control_spent: Color::rgb(84, 88, 102),
        jump_edge: Color::rgb(122, 128, 150),
        jump: Color::rgb(64, 69, 86),
        jump_hover: Color::rgb(84, 90, 111),
        jump_text: Color::rgb(232, 235, 244),
        mark_hover: Color::rgb(232, 235, 244),
        mark_reading: Color::rgb(153, 120, 255),
        mark: Color::rgb(93, 99, 121),
        code_copy_edge: Color::rgb(122, 128, 150),
        code_copy: Color::rgb(58, 63, 80),
        code_copy_hover: Color::rgb(84, 90, 111),
        code_copy_text: Color::rgb(232, 235, 244),
        find_bar_edge: Color::rgb(58, 63, 79),
        find_bar: Color::rgb(37, 40, 51),
        find_placeholder: Color::rgb(112, 118, 133),
        find_counter: Color::rgb(150, 156, 172),
        find_no_match: Color::rgb(206, 132, 138),
        find_button_hover: Color::rgb(70, 77, 96),
        find_match: Color::rgb(49, 35, 0),
        find_current_match: Color::rgb(109, 27, 0),
        find_match_edge: Color::rgb(232, 168, 56),
        instruction_accent: Color::rgb(122, 197, 214),
        instruction_bubble: Color::rgb(28, 56, 70),
        chat_badge_fill: Color::rgb(62, 46, 91),
        chat_badge_accent: Color::rgb(192, 151, 255),
        chat_badge_text: Color::rgb(244, 238, 255),
        wishlist_badge_fill: Color::rgb(35, 62, 50),
        wishlist_badge_accent: Color::rgb(139, 226, 178),
        wishlist_badge_text: Color::rgb(233, 248, 240),
        picture_frame: Color::rgb(96, 102, 120),
    };

    /// Gives every accent-type role here the colour `accent` sets for it,
    /// each at its own opacity.
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.open_message = accent.recolor(self.open_message, Role::ActiveControl);
        self.save_template = accent.recolor(self.save_template, Role::ActiveControl);
        self.answer_field_ring = accent.recolor(self.answer_field_ring, Role::Accent);
    }
}

/// The text sizes of the conversation, in logical pixels at the designed text
/// size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptTypography {
    pub use_template: f32,
    /// The label on a button inside a message: Open message, Save as template,
    /// Delete.
    pub message_button: f32,
    pub notice: f32,
    /// The body text of a message, which markdown sizes everything else in it
    /// from.
    pub message: f32,
    /// The speaker's name and time above every bubble.
    pub message_label: f32,
    /// The text of the prepared-opening hint, provider-activity and
    /// background-tasks blocks.
    pub block_text: f32,
    pub jump: f32,
    pub code_copy: f32,
    /// Everything written in the find bar: query, counter and buttons.
    pub find_bar: f32,
    /// The draft written in the message field, which its caret is measured
    /// against.
    pub message_field: f32,
    /// The label on a rich badge: a pointed widget, linked chat or wishlist
    /// entry.
    pub badge: f32,
}

impl TranscriptTypography {
    pub const ORIGINAL: Self = Self {
        use_template: 13.0,
        message_button: 12.0,
        notice: 13.0,
        message: 16.0,
        message_label: 12.0,
        block_text: 13.0,
        jump: 12.0,
        code_copy: 11.0,
        find_bar: 13.0,
        message_field: 17.0,
        badge: 13.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the
/// conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptShape {
    /// The corner of the find bar; its face inside the one-pixel edge rounds
    /// one less.
    pub find_bar: i32,
    /// The corner of the message field tinted as a chat-link drop target.
    pub message_field: i32,
    /// The corner of a flowchart group's frame; its fill inside rounds one
    /// less.
    pub flowchart_group: i32,
    /// The corner of a flowchart node; its fill inside rounds one less.
    pub flowchart_node: i32,
    /// The corner of the ground behind a flowchart label.
    pub flowchart_label: i32,
    /// The corner of the linked-frames sign on a chat badge; its hollow rounds
    /// two less.
    pub chat_badge_mark: i32,
    /// The corner of the bars in a wishlist badge's list sign.
    pub wishlist_badge_mark: i32,
    pub widget_badge_dot: i32,
    /// The corner of a message bubble; an outlined bubble's fill rounds by its
    /// outline less.
    pub bubble: i32,
    pub picture_hover: i32,
    /// The corner of a small control: stepper buttons, account choice,
    /// Show/Hide, Stop tasks.
    pub small_control: i32,
    /// The corner of a handover tile; the turn holder's face rounds two less.
    pub handover_tile: i32,
    /// The corner of the find bar's field and buttons.
    pub find_control: i32,
}

impl TranscriptShape {
    pub const ORIGINAL: Self = Self {
        find_bar: 10,
        message_field: 14,
        flowchart_group: 8,
        flowchart_node: 6,
        flowchart_label: 2,
        chat_badge_mark: 3,
        wishlist_badge_mark: 1,
        widget_badge_dot: 2,
        bubble: 16,
        picture_hover: 4,
        small_control: 5,
        handover_tile: 10,
        find_control: 7,
    };
}

/// The layout distances of the conversation, in logical pixels at the designed
/// text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptSpacing {
    pub provider_activity_toggle_width: i32,
    pub provider_activity_toggle_height: i32,
    /// The slot each background task's age is right-aligned into.
    pub background_tasks_age_width: i32,
    pub background_tasks_stop_height: i32,
    pub background_tasks_stop_width: i32,
    pub background_tasks_control_row_height: i32,
    /// The row the content column begins at, below the window's header.
    pub content_top: i32,
    pub notice_line_height: i32,
    pub message_line_height: i32,
    /// The rows from the top of a body line to its baseline.
    pub message_text_baseline: i32,
    pub save_template_footer_height: i32,
    pub save_template_button_width: i32,
    pub save_template_button_height: i32,
    pub open_message_footer_height: i32,
    pub open_message_button_width: i32,
    pub open_message_button_height: i32,
    pub delete_queued_footer_height: i32,
    pub delete_queued_button_width: i32,
    pub delete_queued_button_height: i32,
    pub empty_chat_template_button_width: i32,
    pub empty_chat_template_button_height: i32,
    pub quote_bar_width: i32,
    /// The slot the chat count stands in between a stepper's two buttons.
    pub prepared_starts_count_width: i32,
    /// The fixed slot of the button that adds a model to a prepared opening.
    pub prepared_fleet_add_width: i32,
    pub prepared_account_width: i32,
    pub prepared_account_chevron_width: i32,
    /// The strip a one-row message field and the space under it take.
    pub input_area_height: i32,
    /// The height of one row of the tiles a mixed chat hands turns through.
    pub handover_height: i32,
    pub jump_width: i32,
    pub jump_height: i32,
    /// How far below the jump pill's middle its label's baseline stands.
    pub jump_baseline_drop: i32,
    /// The widest the card a rail mark raises is drawn.
    pub mark_card_width: i32,
    pub code_copy_width: i32,
    pub code_copy_height: i32,
    /// How far below the Copy pill's middle its label's baseline stands.
    pub code_copy_baseline_drop: i32,
    pub find_bar_height: i32,
    pub find_field_width: i32,
    /// How far below a find bar control's middle its writing's baseline stands.
    pub find_baseline_drop: i32,
    pub find_counter_width: i32,
    pub find_button_width: i32,
    pub find_close_width: i32,
    pub find_control_height: i32,
    /// The width of the caret in the message field and the find field.
    pub caret_width: i32,
    /// The height of the message field's caret.
    pub caret_height: i32,
    /// The baseline of a message field row, below the row's top.
    pub input_text_baseline: i32,
    /// How far below a badge's middle its label's baseline stands.
    pub widget_badge_label_baseline: i32,
}

impl TranscriptSpacing {
    pub const ORIGINAL: Self = Self {
        provider_activity_toggle_width: 54,
        provider_activity_toggle_height: 22,
        background_tasks_age_width: 72,
        background_tasks_stop_height: 22,
        background_tasks_stop_width: 170,
        background_tasks_control_row_height: 30,
        content_top: 144,
        notice_line_height: 16,
        message_line_height: 22,
        message_text_baseline: 16,
        save_template_footer_height: 38,
        save_template_button_width: 146,
        save_template_button_height: 26,
        open_message_footer_height: 38,
        open_message_button_width: 132,
        open_message_button_height: 26,
        delete_queued_footer_height: 38,
        delete_queued_button_width: 80,
        delete_queued_button_height: 26,
        empty_chat_template_button_width: 176,
        empty_chat_template_button_height: 38,
        quote_bar_width: 3,
        prepared_starts_count_width: 62,
        prepared_fleet_add_width: 74,
        prepared_account_width: 96,
        prepared_account_chevron_width: 8,
        input_area_height: 86,
        handover_height: 36,
        jump_width: 148,
        jump_height: 30,
        jump_baseline_drop: 4,
        mark_card_width: 420,
        code_copy_width: 58,
        code_copy_height: 19,
        code_copy_baseline_drop: 4,
        find_bar_height: 34,
        find_field_width: 268,
        find_baseline_drop: 5,
        find_counter_width: 86,
        find_button_width: 66,
        find_close_width: 54,
        find_control_height: 24,
        caret_width: 2,
        caret_height: 24,
        input_text_baseline: 19,
        widget_badge_label_baseline: 5,
    };
}

const STATUS_INKS: &[&str] = &[
    "mutator.transcript.status_unsettled",
    "mutator.transcript.status_warning",
    "mutator.transcript.status_working",
    "mutator.transcript.status_idle",
    "mutator.transcript.failure_accent",
];

const BUBBLES: &[&str] = &[
    "mutator.transcript.user_bubble",
    "mutator.transcript.system_bubble",
    "mutator.transcript.answer_bubble",
    "mutator.transcript.failure_bubble",
    "mutator.transcript.instruction_bubble",
    "mutator.status.gate_running_bubble",
    "mutator.status.gate_succeeded_bubble",
    "mutator.status.gate_warning_bubble",
];

const FIND_MATCHES: &[&str] = &[
    "mutator.transcript.find_match",
    "mutator.transcript.find_current_match",
];

const MESSAGE_FIELDS: &[&str] = &[
    "mutator.transcript.message_field",
    "mutator.transcript.message_field_focused",
];

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text(
        "mutator.transcript.use_template_text",
        "mutator.transcript.use_template",
    ),
    Pair::text(
        "mutator.transcript.open_message_text",
        "mutator.transcript.open_message",
    ),
    Pair::text(
        "mutator.transcript.widget_badge_text",
        "mutator.transcript.widget_badge_fill",
    ),
    Pair::mark(
        "mutator.transcript.widget_badge_accent",
        "mutator.transcript.widget_badge_fill",
    ),
    Pair::mark(
        "mutator.transcript.video_play_sign",
        "mutator.transcript.video_play_disc",
    ),
    Pair::mark(
        "mutator.transcript.picture_hover",
        "mutator.transcript.user_bubble",
    ),
    Pair::inactive(
        "mutator.transcript.handover_holder_ring_dimmed",
        "mutator.transcript.message_field_band",
    ),
    Pair::text(
        "mutator.transcript.message_field_text",
        "mutator.window.selection",
    ),
    Pair::text(
        "mutator.transcript.small_control_text",
        "mutator.transcript.small_control",
    ),
    Pair::inactive(
        "mutator.transcript.small_control_spent",
        "mutator.transcript.small_control",
    ),
    Pair::text(
        "mutator.transcript.save_template_text",
        "mutator.transcript.save_template",
    ),
    Pair::text(
        "mutator.transcript.delete_queued_text",
        "mutator.transcript.delete_queued",
    ),
    Pair::inactive("mutator.transcript.find_placeholder", "mutator.field.fill"),
    Pair::selection("mutator.transcript.find_match", "mutator.search.card")
        .cued("mutator.transcript.find_match_edge"),
    Pair::selection(
        "mutator.transcript.find_current_match",
        "mutator.search.quote_highlight",
    )
    .cued("mutator.transcript.find_match_edge"),
    Pair::text(
        "mutator.transcript.chat_badge_text",
        "mutator.transcript.chat_badge_fill",
    ),
    Pair::text(
        "mutator.transcript.wishlist_badge_text",
        "mutator.transcript.wishlist_badge_fill",
    ),
    Pair::mark(
        "mutator.transcript.wishlist_badge_accent",
        "mutator.transcript.wishlist_badge_fill",
    ),
];

pub(in crate::appearance::theme) const PAIR_GROUPS: &[PairGroup] = &[
    // A chat's status (and failure accent), written on the header's status line
    // and as the status disc on a chat row, its card and a pane's title
    PairGroup::text(STATUS_INKS, &["mutator.header.fill"]),
    PairGroup::mark(
        STATUS_INKS,
        &[
            "mutator.sidebar.row_fill",
            "mutator.sidebar.row_selected",
            "mutator.sidebar.row_carried",
            "mutator.menu.fill",
            "mutator.window.pane_title_fill",
            "mutator.window.pane_title_hover",
        ],
    ),
    // A message's text and links, in every bubble, swept or found, and in the
    // review window's source text and target line
    PairGroup::text(
        &["mutator.transcript.message_text", "mutator.transcript.link"],
        BUBBLES,
    ),
    PairGroup::text(
        &["mutator.transcript.message_text", "mutator.transcript.link"],
        &[
            "mutator.window.selection",
            "mutator.transcript.find_match",
            "mutator.transcript.find_current_match",
            "mutator.questions.sheet_fill",
            "mutator.window.background",
            "mutator.review.target_line",
        ],
    ),
    PairGroup::text(
        &[
            "mutator.transcript.provider_activity_summary",
            "mutator.transcript.provider_activity_command",
        ],
        &[
            "mutator.window.background",
            "mutator.window.selection",
            "mutator.transcript.find_match",
            "mutator.transcript.find_current_match",
        ],
    ),
    PairGroup::text(
        &[
            "mutator.transcript.background_task",
            "mutator.transcript.user_label",
            "mutator.transcript.system_label",
            "mutator.transcript.message_time",
            "mutator.transcript.failure_accent",
            "mutator.transcript.instruction_accent",
            "mutator.transcript.small_control_text",
        ],
        &["mutator.window.background", "mutator.window.pane_fill"],
    ),
    PairGroup::mark(
        &["mutator.transcript.answer_field_ring"],
        &[
            "mutator.transcript.message_field_band",
            "mutator.questions.sheet_fill",
            "mutator.questions.choice_picked",
        ],
    ),
    PairGroup::mark(
        &["mutator.transcript.chat_badge_accent"],
        &[
            "mutator.transcript.chat_badge_fill",
            "mutator.transcript.message_field_band",
        ],
    ),
    PairGroup::text(
        &["mutator.transcript.handover_text"],
        &[
            "mutator.transcript.handover_holder_tile",
            "mutator.transcript.handover_tile",
        ],
    ),
    PairGroup::inactive(
        &["mutator.transcript.handover_text_dimmed"],
        &[
            "mutator.transcript.handover_holder_tile",
            "mutator.transcript.handover_tile_dimmed",
        ],
    ),
    PairGroup::inactive(
        &["mutator.transcript.message_field_placeholder"],
        MESSAGE_FIELDS,
    ),
    PairGroup::text(
        &[
            "mutator.transcript.message_field_text",
            "mutator.transcript.layout_note",
        ],
        MESSAGE_FIELDS,
    ),
    PairGroup::mark(
        &[
            "mutator.transcript.mark",
            "mutator.transcript.mark_reading",
            "mutator.transcript.mark_hover",
        ],
        &["mutator.window.background"],
    ),
    PairGroup::text(
        &["mutator.transcript.jump_text"],
        &["mutator.transcript.jump", "mutator.transcript.jump_hover"],
    ),
    PairGroup::text(
        &["mutator.transcript.code_copy_text"],
        &[
            "mutator.transcript.code_copy",
            "mutator.transcript.code_copy_hover",
        ],
    ),
    // The find bar, and the summary on the chat search page
    PairGroup::text(
        &[
            "mutator.transcript.find_counter",
            "mutator.transcript.find_no_match",
        ],
        &["mutator.transcript.find_bar", "mutator.window.background"],
    ),
    // What a search found, marked behind the words, and the words on it; the
    // edge along a match marks it wherever its mark cannot stand apart
    PairGroup::mark(&["mutator.transcript.find_match_edge"], FIND_MATCHES),
    PairGroup::selection(FIND_MATCHES, BUBBLES).cued("mutator.transcript.find_match_edge"),
    PairGroup::selection(FIND_MATCHES, &["mutator.window.background"])
        .cued("mutator.transcript.find_match_edge"),
    PairGroup::text(
        &[
            "mutator.transcript.message_time",
            "mutator.transcript.failure_accent",
        ],
        FIND_MATCHES,
    ),
    PairGroup::text(
        &["mutator.transcript.failure_accent"],
        &["mutator.card.fill", "mutator.overlays.flake_gate_row_hover"],
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[Status {
    warning: Some("mutator.transcript.status_warning"),
    error: Some("mutator.transcript.failure_accent"),
    success: None,
    accent: "mutator.sidebar.active_change",
}];

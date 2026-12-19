//! Compatibility façade for transcript layout, rendering, geometry, and caches; callers keep using
//! crate-root re-exports.

mod activity;
mod background_tasks;
mod cache;
mod code;
mod find;
mod hit_test;
mod layout;
mod navigation;
mod prepared;
mod render;
mod selection;
mod style;
mod templates;
#[cfg(test)]
mod tests;

/// Imports shared by several transcript domains. Transcript-owned types stay
/// out of this module so dependencies between the domains remain explicit.
mod support {
    pub(super) use crate::{
        call, draw_centered_text, draw_emphasized_text, draw_scrollbar, draw_text,
        draw_text_clipped, draw_thinking_indicator, fill_rect, fit_text_prefix, gate_bubble_kind,
        input_line_height, is_picture_mark, is_progress_line, link_text_color, local_civil_time,
        markdown, matches_in_line, message_inlay_sources, message_speaker_label,
        message_text_color, message_time_label, mix_color, mixed, mutator_theme, now_unix_ms,
        paint_area_with_opacity, picture_at, quiet_age_label, render_hover_card, rounded_rect,
        rounded_rect_clipped, scrollbar_width, selection_color, selection_edge_color, set_pixel,
        starts_label, text_width, thinking_bubble_height, thinking_tail_drop,
        try_push_bounded_text, window_background_color, wrap_text, ActivityStatus, AgentModel,
        Area, Backend, Canvas, Chat, ChatEntry, ChatMessage, ChatStatus, CivilTime, Color,
        DeviceRect, DraftChatLink, DraftPicture, DraftWishlistReference, DrawnPicture, Font,
        MessageInlaySource, Scrollbar, Signature, Speaker, StartsStep, Thumbnail, TranscriptEnd,
        TranscriptFind, TranscriptMark, TranscriptMarkKind, TranscriptScroll,
        MAX_MARKDOWN_LAYOUT_CACHE_BYTES, MAX_TRANSCRIPT_PICTURE_CACHE_BYTES, PICTURE_INSET,
        PICTURE_MARK_FIRST, PICTURE_MARK_LAST, PICTURE_MAX_WIDTH, PICTURE_ROWS, SCROLLBAR_GRIP,
        SELECTION_EDGE,
    };
    pub(super) use anyhow::{Context, Result};
    pub(super) use seeddesk_core::widget_inspection::WidgetSelection;
    pub(super) use seeddesk_ui::text_edit::{wrap_offsets, LineSelection, TextPosition};
    pub(super) use seeddesk_ui::{record_application_phase, ApplicationPhase, ViewportFlow};
    pub(super) use std::{
        cell::{Cell, RefCell},
        collections::{BTreeSet, HashMap},
        mem,
        ops::Range,
        path::{Path, PathBuf},
        sync::Arc,
    };
}

pub(crate) use activity::*;
pub(crate) use background_tasks::*;
pub(crate) use cache::markdown::*;
pub(crate) use cache::pictures::*;
pub(crate) use code::*;
pub(crate) use find::*;
pub(crate) use hit_test::*;
pub(crate) use layout::build::*;
pub(crate) use layout::draft::*;
pub(crate) use layout::history::*;
pub(crate) use layout::inlays::*;
pub(crate) use layout::model::*;
pub(crate) use layout::shaping;
pub(crate) use navigation::jumps::*;
pub(crate) use navigation::marks::*;
pub(crate) use prepared::*;
pub(crate) use render::conversation::*;
// These compatibility exports are intentionally retained even when every
// current caller is another transcript domain.
#[allow(unused_imports)]
pub(crate) use render::draft::*;
#[allow(unused_imports)]
pub(crate) use render::markdown::*;
pub(crate) use render::media::*;
pub(crate) use selection::*;
pub(crate) use style::*;
pub(crate) use templates::*;

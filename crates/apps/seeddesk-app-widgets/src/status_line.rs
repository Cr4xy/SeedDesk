//! Status line component: Status holds a standing or timed notice, Line lays out frame parts (lead,
//! message, work, detail, kept room), and StatusLine renders/answers Point at... queries in
//! standard, document, bevelled, or fading card styles.

use std::time::{Duration, Instant};

use crate::canvas::Canvas;
use crate::controls::Bevel;
use crate::geom::Rect;
use crate::progress::{self, ProgressStyle};
use crate::text::{Align, Ink, Text};
use crate::theme;
pub use crate::tooltip::Moment;
use crate::widget::{Hierarchy, WidgetSource};
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);
pub const LAYOUT: WidgetSource = widget_source!(Definition);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tone {
    /// What a window says while nothing has happened, and most of what it
    /// says when something has: counts, hints, summaries, an ordinary
    /// report.
    #[default]
    Quiet,
    /// One step further back than quiet: a note at the far end that is
    /// always there, a hint nobody has to read.
    Faint,
    /// Said at full strength: something that has to be read before anything
    /// else is done.
    Plain,
    Success,
    Trouble,
    /// Where a link under the pointer leads.
    Link,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words {
    pub text: String,
    pub tone: Tone,
}

impl Words {
    #[must_use]
    pub fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
        }
    }

    #[must_use]
    pub fn quiet(text: impl Into<String>) -> Self {
        Self::new(text, Tone::Quiet)
    }

    #[must_use]
    pub fn faint(text: impl Into<String>) -> Self {
        Self::new(text, Tone::Faint)
    }

    #[must_use]
    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(text, Tone::Plain)
    }

    #[must_use]
    pub fn success(text: impl Into<String>) -> Self {
        Self::new(text, Tone::Success)
    }

    #[must_use]
    pub fn trouble(text: impl Into<String>) -> Self {
        Self::new(text, Tone::Trouble)
    }

    #[must_use]
    pub fn link(text: impl Into<String>) -> Self {
        Self::new(text, Tone::Link)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    #[must_use]
    pub fn is_trouble(&self) -> bool {
        self.tone == Tone::Trouble
    }
}

/// How a notice that goes by itself comes and goes on a [`Style::card`]:
/// how long it takes to arrive, and how long before its end it starts to
/// leave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fade {
    pub arriving: Duration,
    pub leaving: Duration,
}

impl Fade {
    pub const STANDARD: Self = Self {
        arriving: Duration::from_millis(120),
        leaving: Duration::from_millis(450),
    };
}

/// A window notice with optional expiry; M abstracts the clock (Instant in production, Duration in
/// tests for deterministic timing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice<M = Instant> {
    pub words: Words,
    /// When it was said and how long it stands, for a notice that goes by
    /// itself; nothing for one that stands until it is replaced.
    lasting: Option<(M, Duration)>,
}

impl<M> Notice<M> {
    #[must_use]
    pub fn text(&self) -> &str {
        &self.words.text
    }

    #[must_use]
    pub const fn tone(&self) -> Tone {
        self.words.tone
    }

    #[must_use]
    pub const fn goes_by_itself(&self) -> bool {
        self.lasting.is_some()
    }
}

impl<M: Moment> Notice<M> {
    /// How long the notice still stands at `now`: nothing once it has gone,
    /// and nothing for one that stands until it is replaced.
    #[must_use]
    pub fn left(&self, now: M) -> Option<Duration> {
        let (said, lasting) = self.lasting?;
        lasting.checked_sub(now.since(said))
    }

    /// Returns presence in [0.0, 1.0]: 1.0 for persistent notices, otherwise ramping in over
    /// fade.arriving and out over the last fade.leaving.
    #[must_use]
    pub fn presence(&self, now: M, fade: Fade) -> f64 {
        let Some((said, lasting)) = self.lasting else {
            return 1.0;
        };
        let age = now.since(said);
        if age > lasting {
            return 0.0;
        }
        let share = |part: Duration, whole: Duration| {
            if whole.is_zero() {
                1.0
            } else {
                (part.as_secs_f64() / whole.as_secs_f64()).clamp(0.0, 1.0)
            }
        };
        share(age, fade.arriving).min(share(lasting - age, fade.leaving))
    }
}

use seeddesk_locale::messages::render_owned;
pub use seeddesk_locale::messages::{render_parts, MessagePart};

/// Window's active notice state: say sets a persistent notice and say_for sets a timed one cleared
/// by tick; callers add wait() to event-loop timeouts so expiry repaints on time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status<M = Instant> {
    notice: Option<Notice<M>>,
    owned: Option<(crate::regional::OwnedMessage, String)>,
    parts: Option<Vec<MessagePart>>,
}

impl<M> Default for Status<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M> Status<M> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            notice: None,
            owned: None,
            parts: None,
        }
    }

    /// Say `words`, to stand until something replaces them or they are
    /// cleared. Empty words clear the line.
    pub fn say(&mut self, words: Words) {
        self.owned = None;
        self.parts = None;
        self.notice = (!words.is_empty()).then_some(Notice {
            words,
            lasting: None,
        });
    }

    /// Retain an explicitly owned message, resolving the cached language.
    pub fn say_owned(
        &mut self,
        message: crate::regional::OwnedMessage,
        tone: Tone,
    ) -> Result<(), String> {
        self.say_owned_with_detail(message, tone, String::new())
    }
    /// Keep large external detail verbatim, outside the bounded formatter.
    pub fn say_owned_with_detail(
        &mut self,
        message: crate::regional::OwnedMessage,
        tone: Tone,
        detail: impl Into<String>,
    ) -> Result<(), String> {
        let detail = detail.into();
        let rendered = Self::render_owned(&message, &detail)?;
        self.say(Words::new(rendered, tone));
        self.owned = Some((message, detail));
        Ok(())
    }
    fn render_owned(
        message: &crate::regional::OwnedMessage,
        detail: &str,
    ) -> Result<String, String> {
        render_owned(message, detail, crate::regional::preferences().language)
    }
    /// Retain a flat report until replaced or cleared. All rendering completes
    /// before the current notice changes; an empty report clears the line.
    pub fn say_parts(&mut self, parts: Vec<MessagePart>, tone: Tone) -> Result<(), String> {
        let rendered = render_parts(&parts, crate::regional::preferences().language)?;
        self.say(Words::new(rendered, tone));
        if self.notice.is_some() {
            self.parts = Some(parts);
        }
        Ok(())
    }
    /// Borrow the retained flat report for another explicit presentation boundary.
    /// Single-message and raw notices have no parts source.
    pub fn parts_source(&self) -> Option<&[MessagePart]> {
        self.parts.as_deref()
    }
    /// The current explicit descriptor; compare semantic messages rather than text.
    pub fn descriptor(&self) -> Option<&crate::regional::OwnedMessage> {
        self.owned_source().map(|(message, _)| message)
    }
    /// Borrow the explicit descriptor and its separate opaque detail, so a
    /// caller can carry a current notice to another typed failure boundary.
    /// A flat report has only a parts source, never a flattened owned message.
    pub fn owned_source(&self) -> Option<(&crate::regional::OwnedMessage, &str)> {
        self.owned
            .as_ref()
            .map(|(message, detail)| (message, detail.as_str()))
    }
    /// Refresh words only. It neither changes tone nor extends the original expiry.
    pub fn refresh_language(&mut self) -> Result<bool, String> {
        let Some(notice) = &mut self.notice else {
            self.owned = None;
            self.parts = None;
            return Ok(false);
        };
        let rendered = if let Some(parts) = &self.parts {
            render_parts(parts, crate::regional::preferences().language)?
        } else if let Some((message, detail)) = &self.owned {
            Self::render_owned(message, detail)?
        } else {
            return Ok(false);
        };
        if rendered == notice.words.text {
            return Ok(false);
        }
        notice.words.text = rendered;
        Ok(true)
    }

    /// Replaces the single-message detail and re-renders its heading in the cached language while
    /// keeping descriptor, tone, and expiry; raw/absent notices are untouched and errors leave
    /// state intact.
    pub fn reword_owned_detail(&mut self, detail: impl Into<String>) -> Result<bool, String> {
        let (Some((message, previous)), Some(notice)) = (&mut self.owned, &mut self.notice) else {
            return Ok(false);
        };
        let detail = detail.into();
        let rendered = Self::render_owned(message, &detail)?;
        let changed = *previous != detail || notice.words.text != rendered;
        *previous = detail;
        notice.words.text = rendered;
        Ok(changed)
    }

    /// Reword only the current notice, retaining its tone and original expiry.
    pub fn reword(&mut self, text: impl Into<String>) -> bool {
        self.owned = None;
        self.parts = None;
        let Some(notice) = &mut self.notice else {
            return false;
        };
        let text = text.into();
        if notice.words.text == text {
            return false;
        }
        notice.words.text = text;
        true
    }

    pub fn clear(&mut self) -> bool {
        self.owned = None;
        self.parts = None;
        self.notice.take().is_some()
    }

    #[must_use]
    pub const fn notice(&self) -> Option<&Notice<M>> {
        self.notice.as_ref()
    }

    #[must_use]
    pub fn words(&self) -> Option<&Words> {
        self.notice.as_ref().map(|notice| &notice.words)
    }

    #[must_use]
    pub fn text(&self) -> &str {
        self.words().map_or("", |words| words.text.as_str())
    }

    #[must_use]
    pub fn tone(&self) -> Option<Tone> {
        self.words().map(|words| words.tone)
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.notice.is_none()
    }

    #[must_use]
    pub fn is_trouble(&self) -> bool {
        self.tone() == Some(Tone::Trouble)
    }

    #[must_use]
    pub fn or_else(&self, resting: impl FnOnce() -> Words) -> Words {
        self.words().cloned().unwrap_or_else(resting)
    }
}

impl<M: Moment> Status<M> {
    /// Say `words` at `now`, to stand for `lasting` and then go by itself.
    /// Empty words clear the line.
    pub fn say_for(&mut self, words: Words, now: M, lasting: Duration) {
        self.owned = None;
        self.parts = None;
        self.notice = (!words.is_empty()).then_some(Notice {
            words,
            lasting: Some((now, lasting)),
        });
    }

    pub fn say_owned_for(
        &mut self,
        message: crate::regional::OwnedMessage,
        tone: Tone,
        now: M,
        lasting: Duration,
    ) -> Result<(), String> {
        self.say_owned_with_detail_for(message, tone, String::new(), now, lasting)
    }

    /// Timed counterpart to say_owned_with_detail; rendering failures leave the previous notice,
    /// source, and expiry intact.
    pub fn say_owned_with_detail_for(
        &mut self,
        message: crate::regional::OwnedMessage,
        tone: Tone,
        detail: impl Into<String>,
        now: M,
        lasting: Duration,
    ) -> Result<(), String> {
        let detail = detail.into();
        let rendered = Self::render_owned(&message, &detail)?;
        self.say_for(Words::new(rendered, tone), now, lasting);
        self.owned = Some((message, detail));
        Ok(())
    }

    /// Timed counterpart to say_parts; rendering failures leave the current notice, sources, and
    /// expiry intact.
    pub fn say_parts_for(
        &mut self,
        parts: Vec<MessagePart>,
        tone: Tone,
        now: M,
        lasting: Duration,
    ) -> Result<(), String> {
        let rendered = render_parts(&parts, crate::regional::preferences().language)?;
        self.say_for(Words::new(rendered, tone), now, lasting);
        if self.notice.is_some() {
            self.parts = Some(parts);
        }
        Ok(())
    }

    /// Time has passed: take away a notice whose time is up. Answers whether
    /// one went, which the window repaints.
    pub fn tick(&mut self, now: M) -> bool {
        let expired = self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.goes_by_itself() && notice.left(now).is_none());
        if expired {
            self.notice = None;
            self.owned = None;
            self.parts = None;
        }
        expired
    }

    /// How long the window may wait before [`Status::tick`] has something to
    /// do, or nothing while no notice is going by itself.
    #[must_use]
    pub fn wait(&self, now: M) -> Option<Duration> {
        let notice = self.notice.as_ref()?;
        if !notice.goes_by_itself() {
            return None;
        }
        Some(notice.left(now).unwrap_or(Duration::ZERO))
    }
}

/// Work in progress, shown after the message: a meter for work that counts
/// itself, and a turning mark for work that cannot honestly say how far it
/// has got.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Work {
    /// A whole percentage, filling the meter.
    Counted(u8),
    /// The turning mark, at `phase` of its turn.
    Uncounted(f64),
}

/// Frame contents laid out left-to-right: lead, message (taking remaining width and truncated if
/// needed), work, detail, and keep; panes divides message room equally instead.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub lead: Vec<Words>,
    pub message: Words,
    pub panes: Vec<Words>,
    pub work: Option<Work>,
    pub detail: Option<Words>,
    /// How much of the far end is kept for controls the window draws and
    /// describes itself, such as buttons.
    pub keep: i32,
}

impl Line {
    #[must_use]
    pub fn new(message: Words) -> Self {
        Self {
            message,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn panes(panes: Vec<Words>) -> Self {
        Self {
            panes,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn lead(mut self, words: Words) -> Self {
        self.lead.push(words);
        self
    }

    /// The same line with `words` at the far end. Empty words are no detail.
    #[must_use]
    pub fn detail(mut self, words: Words) -> Self {
        self.detail = (!words.is_empty()).then_some(words);
        self
    }

    #[must_use]
    pub const fn work(mut self, work: Option<Work>) -> Self {
        self.work = work;
        self
    }

    #[must_use]
    pub const fn keep(mut self, width: i32) -> Self {
        self.keep = width;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inks {
    pub quiet: u32,
    pub faint: u32,
    pub plain: u32,
    pub success: u32,
    pub trouble: u32,
    pub link: u32,
}

impl Inks {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            quiet: theme::role_text_muted(),
            faint: theme::role_text_muted(),
            plain: theme::role_text(),
            success: theme::role_text_success(),
            trouble: theme::role_text_error(),
            link: theme::role_link(),
        }
    }

    /// The shared colours of text in Original, for a caller that needs them
    /// at compile time; a painter draws [`Inks::standard`].
    pub const STANDARD: Self = Self {
        quiet: theme::TEXT_MUTED,
        faint: theme::TEXT_DISABLED,
        plain: theme::TEXT,
        success: theme::TEXT_SUCCESS,
        trouble: theme::TEXT_ERROR,
        link: theme::LINK,
    };

    #[must_use]
    pub const fn of(&self, tone: Tone) -> u32 {
        match tone {
            Tone::Quiet => self.quiet,
            Tone::Faint => self.faint,
            Tone::Plain => self.plain,
            Tone::Success => self.success,
            Tone::Trouble => self.trouble,
            Tone::Link => self.link,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Look {
    Flat,
    /// Every pane and the detail sunk into the bar on this bevel.
    Bevelled(Bevel),
    /// A card standing over the window, as wide as its words: a rounded face
    /// and a bar of `accent` at its start, fading as its notice goes.
    Card {
        face: u32,
        accent: u32,
        radius: i32,
    },
}

/// Visual configuration for a status line; fields are public so windows with custom palettes adapt
/// Style::standard() instead of reimplementing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub height: i32,
    /// What is behind the words, or nothing for a line standing on whatever
    /// is under it.
    pub ground: Option<u32>,
    /// The line along the bar's top edge, and how thick it is.
    pub divider: Option<u32>,
    pub rule: i32,
    /// The size the words are written at, in pixels of height.
    pub size: f32,
    pub padding: i32,
    pub gap: i32,
    /// The narrowest message worth writing: a message with less room than
    /// this is left out rather than written as an ellipsis.
    pub least: i32,
    /// Whether the detail stands on a row of its own under the message,
    /// whole, rather than at the far end of the message's row.
    pub detail_below: bool,
    pub inks: Inks,
    pub look: Look,
    /// How many of the pixels the line is laid out in make one logical
    /// pixel: one for a window laid out in logical pixels.
    pub scale: i32,
}

impl Default for Style {
    fn default() -> Self {
        Self::standard()
    }
}

impl Style {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            height: theme::status_height(),
            ground: Some(theme::role_chrome()),
            divider: Some(theme::role_divider()),
            rule: 1,
            size: theme::small_text_size(),
            padding: seeddesk_ui::appearance::metric(10),
            gap: seeddesk_ui::appearance::metric(16),
            least: seeddesk_ui::appearance::metric(40),
            detail_below: false,
            inks: Inks::standard(),
            look: Look::Flat,
            scale: 1,
        }
    }

    /// The same bar on the ground a document stands on, a step darker than
    /// the chrome, for a window whose bottom edge is a page rather than a
    /// panel.
    #[must_use]
    pub fn document() -> Self {
        Self {
            ground: Some(crate::tabs::role_document_ground()),
            ..Self::standard()
        }
    }

    /// The bar of a window built the way Windows built its own: its panes and
    /// its detail sunk into the bar on the shared bevel.
    #[must_use]
    pub fn bevelled() -> Self {
        Self {
            look: Look::Bevelled(theme::bevel()),
            ..Self::standard()
        }
    }

    #[must_use]
    pub fn card(accent: u32) -> Self {
        Self {
            height: seeddesk_ui::appearance::metric(32),
            ground: None,
            divider: None,
            size: theme::text_size(),
            padding: seeddesk_ui::appearance::metric(12),
            look: Look::Card {
                face: theme::role_dialog(),
                accent,
                radius: seeddesk_ui::appearance::metric(8),
            },
            ..Self::standard()
        }
    }

    #[must_use]
    pub fn detail_below(self) -> Self {
        Self {
            height: self.height * 2,
            detail_below: true,
            ..self
        }
    }

    /// The same style for a window laid out in buffer pixels, `scale` of them
    /// to the logical pixel.
    #[must_use]
    pub fn at_scale(self, scale: i32) -> Self {
        let scale = scale.max(1);
        let look = match self.look {
            Look::Card {
                face,
                accent,
                radius,
            } => Look::Card {
                face,
                accent,
                radius: radius * scale,
            },
            look => look,
        };
        Self {
            height: self.height * scale,
            rule: self.rule * scale,
            size: self.size * scale as f32,
            padding: self.padding * scale,
            gap: self.gap * scale,
            least: self.least * scale,
            look,
            scale: self.scale * scale,
            ..self
        }
    }

    /// Where a card's accent stands from the card's start, how wide it is,
    /// and how much of the card's start it and the room after it take.
    fn accent(&self) -> (i32, i32, i32) {
        let unit = |pixels: i32| seeddesk_ui::appearance::metric(pixels) * self.scale;
        (unit(10), unit(3), unit(24))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusLine {
    pub area: Rect,
    /// Where each part of the lead stands; a part with no room is empty.
    pub lead: Vec<Rect>,
    pub message: Rect,
    pub panes: Vec<Rect>,
    /// The meter and the part of it that is done, both empty unless work in
    /// progress counts itself and there is room for the meter.
    pub meter: Rect,
    pub done: Rect,
    pub mark: Rect,
    pub detail: Rect,
    pub kept: Rect,
    line: Line,
    style: Style,
}

/// Lays out line within area using style; Style::card shrink-wraps to its text (capped at area),
/// while other styles fill area.
#[must_use]
pub fn lay_out(text: &Text, area: Rect, line: Line, style: &Style) -> StatusLine {
    let measure = |words: &Words| text.measure(&words.text, style.size / style.scale as f32);
    let measured = |words: &Words| measure(words) * style.scale;
    let mut laid = StatusLine {
        area,
        lead: vec![Rect::EMPTY; line.lead.len()],
        message: Rect::EMPTY,
        panes: vec![Rect::EMPTY; line.panes.len()],
        meter: Rect::EMPTY,
        done: Rect::EMPTY,
        mark: Rect::EMPTY,
        detail: Rect::EMPTY,
        kept: Rect::EMPTY,
        line: Line::default(),
        style: *style,
    };
    if area.is_empty() {
        laid.line = line;
        return laid;
    }
    if let Look::Card { .. } = style.look {
        let (_, _, accent_room) = style.accent();
        let width = (accent_room + measured(&line.message) + style.padding).clamp(0, area.width);
        laid.area = Rect::new(area.x, area.y, width, area.height);
        laid.message = Rect::new(
            area.x + accent_room,
            area.y,
            (width - accent_room - style.padding).max(0),
            area.height,
        );
        laid.line = line;
        return laid;
    }
    let mut room = area.inset_xy(style.padding, 0);
    if style.detail_below {
        let (top, below) = room.split_top(room.height / 2);
        room = top;
        if line.detail.is_some() {
            laid.detail = below;
        }
    }
    if line.keep > 0 {
        let (rest, kept) = room.split_right(line.keep.min(room.width));
        laid.kept = kept;
        room = rest;
        room.width = (room.width - style.gap).max(0);
    }
    if let (false, Some(detail)) = (style.detail_below, &line.detail) {
        // The detail keeps what it measures, and never more than half the
        // line: what just happened is the one thing worth reading first.
        let width = measured(detail).min(room.width / 2);
        let (rest, end) = room.split_right(width);
        laid.detail = end;
        room = rest;
        room.width = (room.width - style.gap).max(0);
    }
    for (index, words) in line.lead.iter().enumerate() {
        let width = measured(words);
        if width > room.width {
            break;
        }
        let (part, rest) = room.split_left(width);
        laid.lead[index] = part;
        room = rest;
        room.x += style.gap.min(room.width);
        room.width = (room.width - style.gap).max(0);
    }
    if !line.panes.is_empty() {
        if let Look::Bevelled(_) = style.look {
            room = room.inset_xy(0, 2 * style.scale);
        }
        let count = i32::try_from(line.panes.len()).unwrap_or(i32::MAX);
        let each = room.width / count;
        for (index, pane) in laid.panes.iter_mut().enumerate() {
            let index = i32::try_from(index).unwrap_or(0);
            *pane = Rect::new(room.x + index * each, room.y, each, room.height);
        }
        laid.line = line;
        return laid;
    }
    if let Some(work) = line.work {
        // Meter/mark reserves room from the message with gaps on both sides to separate it from
        // text and detail, and is omitted entirely if the remaining message would be too narrow.
        let unit = |pixels: i32| pixels * style.scale;
        let wanted = match work {
            Work::Counted(_) => unit(theme::status_meter_width()),
            Work::Uncounted(_) => unit(theme::status_mark()),
        };
        let reserved = wanted + theme::role_gap() * style.scale * 2;
        if room.width - reserved >= unit(theme::status_least_message()) {
            let (rest, slot) = room.split_right(reserved);
            room = rest;
            let slot = Rect::new(
                slot.x + theme::role_gap() * style.scale,
                slot.y,
                wanted,
                slot.height,
            );
            match work {
                Work::Counted(percent) => {
                    let height = unit(theme::status_meter_height());
                    laid.meter = Rect::new(
                        slot.x,
                        slot.y + (slot.height - height) / 2,
                        slot.width,
                        height,
                    );
                    laid.done = progress::filled(
                        laid.meter,
                        f64::from(percent.min(100)) / 100.0,
                        &ProgressStyle::standard(),
                    );
                }
                Work::Uncounted(_) => {
                    let side = unit(theme::status_mark());
                    laid.mark = Rect::new(slot.x, slot.y + (slot.height - side) / 2, side, side);
                }
            }
        }
    }
    if !line.message.is_empty() && room.width >= style.least {
        laid.message = room;
    }
    laid.line = line;
    laid
}

impl StatusLine {
    #[must_use]
    pub const fn line(&self) -> &Line {
        &self.line
    }

    #[must_use]
    pub const fn style(&self) -> &Style {
        &self.style
    }

    /// Every box on the line, the bar first: what an inventory probes so
    /// that whichever part is really there is in it.
    pub fn areas(&self) -> impl Iterator<Item = Rect> + '_ {
        std::iter::once(self.area)
            .chain(self.lead.iter().copied())
            .chain(std::iter::once(self.message))
            .chain(self.panes.iter().copied())
            .chain([self.meter, self.mark, self.detail])
            .filter(|area| !area.is_empty())
    }

    pub fn paint(&self, canvas: &mut Canvas, text: &Text) {
        self.paint_faded(canvas, text, 1.0);
    }

    pub fn paint_faded(&self, canvas: &mut Canvas, text: &Text, alpha: f64) {
        if self.area.is_empty() || alpha <= 0.0 {
            return;
        }
        // A line laid out in buffer pixels is drawn in them too, whatever
        // scale the canvas it is handed draws its logical pixels at.
        if self.style.scale > 1 {
            canvas.at_scale(1, |canvas| self.draw(canvas, text, alpha.min(1.0)));
        } else {
            self.draw(canvas, text, alpha.min(1.0));
        }
    }

    fn draw(&self, canvas: &mut Canvas, text: &Text, alpha: f64) {
        let style = &self.style;
        let words = |canvas: &mut Canvas, area: Rect, words: &Words, align: Align| {
            if area.is_empty() || words.is_empty() {
                return;
            }
            let ink = Ink::faded(style.inks.of(words.tone), alpha);
            text.draw_in_ink(canvas, area, align, &words.text, style.size, ink);
        };
        let area = self.area;
        if let Some(ground) = style.ground {
            canvas.fill_blended(area, ground, alpha);
        }
        if let Some(divider) = style.divider {
            canvas.fill_blended(
                Rect::new(area.x, area.y, area.width, style.rule.min(area.height)),
                divider,
                alpha,
            );
        }
        if let Look::Card {
            face,
            accent,
            radius,
        } = style.look
        {
            let card = crate::looks::widget()
                .rest(crate::looks::colour(face))
                .corners(crate::looks::rounded(radius));
            crate::looks::paint(canvas, alpha * 0.95, |canvas, theme| {
                seeddesk_ui::appearance::skin::card(
                    canvas,
                    theme,
                    crate::looks::area(area),
                    &card,
                    seeddesk_ui::appearance::skin::State::REST,
                );
            });
            let (offset, width, _) = style.accent();
            let inset = (area.height * 9 / 32).max(1);
            let bar = Rect::new(
                area.x + offset,
                area.y + inset,
                width,
                (area.height - inset * 2).max(0),
            );
            canvas.fill_rounded_faded(bar, width / 2, accent, alpha);
        }
        let bevelled = matches!(style.look, Look::Bevelled(_));
        let sunk = |canvas: &mut Canvas, area: Rect| {
            if let (Look::Bevelled(bevel), false) = (style.look, area.is_empty()) {
                canvas.bevel(area, bevel.thickness.max(1), bevel.shadow, bevel.light);
            }
        };
        let inner = |area: Rect| {
            if bevelled {
                area.inset_xy(style.padding / 2, 0)
            } else {
                area
            }
        };
        for (area, part) in self.lead.iter().zip(&self.line.lead) {
            words(canvas, *area, part, Align::Left);
        }
        words(canvas, self.message, &self.line.message, Align::Left);
        for (area, pane) in self.panes.iter().zip(&self.line.panes) {
            sunk(canvas, *area);
            words(canvas, inner(*area), pane, Align::Left);
        }
        if let Some(Work::Counted(percent)) = self.line.work {
            progress::progress_bar(
                canvas,
                self.meter,
                f64::from(percent.min(100)) / 100.0,
                &ProgressStyle::standard(),
            );
        }
        if let (Some(Work::Uncounted(phase)), false) = (self.line.work, self.mark.is_empty()) {
            canvas.spinner(self.mark, 2 * style.scale, phase, theme::progress());
        }
        if let Some(detail) = &self.line.detail {
            if bevelled {
                sunk(canvas, self.detail);
                words(canvas, inner(self.detail), detail, Align::Left);
            } else if style.detail_below {
                words(canvas, self.detail, detail, Align::Left);
            } else {
                words(canvas, self.detail, detail, Align::Right);
            }
        }
    }

    /// Populates Point at... nodes for (x, y) and returns whether the point hit the line (so
    /// callers inspect kept controls otherwise); all parts report as text nodes regardless of tone
    /// for consistent inspection.
    pub fn inspect(&self, nodes: &mut Hierarchy, x: f64, y: f64, sources: &[WidgetSource]) -> bool {
        if !self.area.holds(x, y) {
            return false;
        }
        let mut cited: Vec<WidgetSource> = sources.to_vec();
        cited.extend([LAYOUT, DRAW]);
        if let Look::Card { .. } = self.style.look {
            nodes.push_rect(
                self.line.message.text.as_str(),
                "status",
                false,
                self.area,
                &cited,
            );
            return true;
        }
        nodes.push_rect(
            crate::localization::text("status.bar"),
            "status-bar",
            false,
            self.area,
            &cited,
        );
        let parts = self
            .lead
            .iter()
            .zip(&self.line.lead)
            .chain(std::iter::once((&self.message, &self.line.message)))
            .chain(self.panes.iter().zip(&self.line.panes))
            .chain(
                self.line
                    .detail
                    .as_ref()
                    .map(|detail| (&self.detail, detail)),
            );
        for (area, words) in parts {
            if area.holds(x, y) && !words.is_empty() {
                nodes.push_rect(words.text.as_str(), "text", false, *area, &cited);
                return true;
            }
        }
        if self.meter.holds(x, y) {
            if let Some(Work::Counted(percent)) = self.line.work {
                nodes.push_rect(
                    crate::localization::format(
                        "status.complete",
                        &[("percentage", &crate::regional::integer(percent))],
                    ),
                    "meter",
                    false,
                    self.meter,
                    &cited,
                );
            }
        } else if self.mark.holds(x, y) {
            let label = if self.line.message.is_empty() {
                crate::localization::text("status.working")
            } else {
                self.line.message.text.as_str()
            };
            nodes.push_rect(label, "mark", false, self.mark, &cited);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widget::WidgetNode;

    fn text() -> Text {
        Text::new().expect("the compiled-in font parses")
    }

    const BAR: Rect = Rect::new(0, 200, 640, 24);

    fn nodes(line: &StatusLine, x: f64, y: f64) -> Vec<WidgetNode> {
        let mut nodes = Hierarchy::new();
        nodes.push_rect("Window", "window", false, Rect::new(0, 0, 640, 224), &[]);
        assert!(line.inspect(&mut nodes, x, y, &[]));
        nodes.finish(x, y).expect("an answer inside the bar").nodes
    }

    fn painted(line: &StatusLine) -> crate::test_harness::TestFrame {
        crate::test_harness::TestFrame::paint_text(640, 240, None, |canvas, text| {
            line.paint(canvas, text);
        })
        .keep()
    }

    #[test]
    fn a_notice_stands_until_it_is_replaced_or_cleared() {
        let mut status = Status::<Duration>::new();
        assert!(status.is_empty());
        status.say(Words::trouble("That did not work."));
        assert!(status.is_trouble());
        assert_eq!(status.text(), "That did not work.");
        assert!(
            !status.tick(Duration::from_secs(3600)),
            "it never goes by itself"
        );
        assert_eq!(status.wait(Duration::ZERO), None, "and wakes nobody");
        status.say(Words::quiet("Saved."));
        assert_eq!(status.tone(), Some(Tone::Quiet));
        assert!(status.clear());
        assert!(!status.clear(), "there was nothing left to clear");
        status.say(Words::plain(""));
        assert!(status.is_empty(), "empty words say nothing");
    }

    #[test]
    fn a_notice_that_goes_by_itself_goes_when_its_time_is_up_and_not_before() {
        let mut status = Status::<Duration>::new();
        let said = Duration::from_secs(10);
        let lasting = Duration::from_secs(8);
        status.say_for(Words::success("Copied."), said, lasting);
        assert_eq!(status.wait(said), Some(lasting));
        let almost = said + lasting - Duration::from_millis(1);
        assert!(!status.tick(almost));
        assert_eq!(status.wait(almost), Some(Duration::from_millis(1)));
        assert!(status.tick(said + lasting + Duration::from_millis(1)));
        assert!(status.is_empty());
        assert_eq!(
            status.wait(said + lasting),
            None,
            "nothing more to wait for"
        );
        // Something said in its place stands as it was said.
        status.say_for(Words::quiet("One"), said, lasting);
        status.say(Words::quiet("Two"));
        assert!(!status.tick(said + lasting * 4));
        assert_eq!(status.text(), "Two");
    }

    #[test]
    fn a_card_arrives_stands_and_fades_as_its_notice_goes() {
        let mut status = Status::<Duration>::new();
        status.say_for(
            Words::quiet("Saved"),
            Duration::ZERO,
            Duration::from_millis(3200),
        );
        let notice = status.notice().expect("said");
        let at = |millis| notice.presence(Duration::from_millis(millis), Fade::STANDARD);
        assert!(at(30) < 1.0, "it is still arriving");
        assert!((at(1500) - 1.0).abs() < f64::EPSILON, "it stands whole");
        assert!(at(3100) < 1.0, "it is leaving");
        assert!(at(4000).abs() < f64::EPSILON, "and it has gone");
        let mut standing = Status::<Duration>::new();
        standing.say(Words::quiet("Here"));
        let notice = standing.notice().expect("said");
        assert!((notice.presence(Duration::from_secs(99), Fade::STANDARD) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn the_message_takes_what_the_lead_and_the_detail_leave() {
        let text = text();
        let line = Line::new(Words::quiet("Saved holiday.png"))
            .lead(Words::plain("1024 × 768"))
            .detail(Words::faint("3 files"));
        let laid = lay_out(&text, BAR, line, &Style::standard());
        let style = Style::standard();
        assert_eq!(laid.lead[0].x, BAR.x + style.padding);
        assert!(laid.message.x >= laid.lead[0].right() + style.gap);
        assert!(laid.detail.right() <= BAR.right() - style.padding);
        assert!(laid.message.right() + style.gap <= laid.detail.x);
        assert_eq!(laid.detail.width, text.measure("3 files", style.size));
    }

    #[test]
    fn a_detail_never_takes_more_than_half_the_line() {
        let line = Line::new(Words::quiet("Nothing yet")).detail(Words::faint("w".repeat(400)));
        let laid = lay_out(&text(), BAR, line, &Style::standard());
        let inner = BAR.width - Style::standard().padding * 2;
        assert!(laid.detail.width <= inner / 2);
        assert!(!laid.message.is_empty());
    }

    #[test]
    fn a_detail_below_has_a_row_of_its_own() {
        let style = Style::standard().detail_below();
        let bar = Rect::new(0, 100, 400, style.height);
        let line = Line::new(Words::trouble("Unreachable.")).detail(Words::quiet("Credits"));
        let laid = lay_out(&text(), bar, line, &style);
        assert_eq!(laid.message.y, bar.y);
        assert_eq!(laid.detail.y, bar.y + bar.height / 2);
        assert_eq!(laid.detail.width, laid.message.width, "the whole row");
    }

    #[test]
    fn panes_share_the_line_equally() {
        let line = Line::panes(vec![
            Words::quiet("Processes: 3"),
            Words::quiet("CPU usage: 4%"),
            Words::quiet("Physical memory: 50%"),
        ]);
        let laid = lay_out(&text(), BAR, line, &Style::bevelled());
        assert_eq!(laid.panes.len(), 3);
        assert_eq!(laid.panes[0].width, laid.panes[2].width);
        assert_eq!(laid.panes[1].x, laid.panes[0].right());
        let pixels = painted(&laid);
        let bevel = theme::bevel();
        assert!(
            pixels.holds(laid.panes[1], bevel.shadow),
            "each pane is sunk"
        );
    }

    #[test]
    fn room_kept_for_the_windows_controls_stands_at_the_far_end() {
        let line = Line::new(Words::quiet("Copying")).keep(100);
        let laid = lay_out(&text(), BAR, line, &Style::standard());
        assert_eq!(laid.kept.right(), BAR.right() - Style::standard().padding);
        assert_eq!(laid.kept.width, 100);
        assert!(laid.message.right() <= laid.kept.x);
    }

    #[test]
    fn work_that_counts_itself_fills_a_meter_and_work_that_cannot_turns_a_mark() {
        let text = text();
        let counted = lay_out(
            &text,
            BAR,
            Line::new(Words::plain("Extracting…")).work(Some(Work::Counted(50))),
            &Style::standard(),
        );
        assert!(!counted.meter.is_empty());
        assert!(counted.mark.is_empty());
        assert_eq!(counted.done.width, counted.meter.width / 2);
        let pixels = painted(&counted);
        assert!(pixels.holds(counted.done, theme::progress()));
        assert!(pixels.holds(counted.meter, theme::role_progress_track()));

        let uncounted = lay_out(
            &text,
            BAR,
            Line::new(Words::plain("Unlocking…")).work(Some(Work::Uncounted(0.25))),
            &Style::standard(),
        );
        assert!(uncounted.meter.is_empty());
        assert!(!uncounted.mark.is_empty());

        // A line too narrow to leave the sentence readable drops the meter.
        let narrow = lay_out(
            &text,
            Rect::new(0, 0, 200, 24),
            Line::new(Words::plain("Extracting…")).work(Some(Work::Counted(50))),
            &Style::standard(),
        );
        assert!(narrow.meter.is_empty());
        assert!(narrow.message.width >= theme::status_least_message());
    }

    #[test]
    fn a_message_with_no_room_worth_writing_in_is_left_out() {
        let text = text();
        let style = Style::standard();
        let lead = Words::plain("1024 × 768");
        let taken = style.padding * 2 + text.measure(&lead.text, style.size) + style.gap;
        let line = || Line::new(Words::quiet("A message")).lead(lead.clone());
        let cramped = Rect::new(0, 0, taken + style.least - 1, 24);
        assert!(lay_out(&text, cramped, line(), &style).message.is_empty());
        let roomy = Rect::new(0, 0, taken + style.least, 24);
        assert_eq!(
            lay_out(&text, roomy, line(), &style).message.width,
            style.least
        );
        // A part leading up to the message that does not fit at all gives
        // its room to the message rather than being cut.
        let narrow = Rect::new(0, 0, style.padding * 2 + 60, 24);
        let laid = lay_out(
            &text,
            narrow,
            Line::new(Words::quiet("Hi")).lead(lead),
            &style,
        );
        assert!(laid.lead[0].is_empty());
        assert!(!laid.message.is_empty());
    }

    #[test]
    fn each_tone_is_drawn_in_its_own_colour_on_the_bar() {
        for (tone, colour) in [
            (Tone::Trouble, theme::role_text_error()),
            (Tone::Success, theme::role_text_success()),
            (Tone::Quiet, theme::role_text_muted()),
        ] {
            let laid = lay_out(
                &text(),
                BAR,
                Line::new(Words::new("Something happened here", tone)),
                &Style::standard(),
            );
            let pixels = painted(&laid);
            assert!(pixels.holds(laid.message, colour), "{tone:?}");
            assert!(pixels.holds(BAR, theme::role_chrome()));
            assert!(pixels.holds(Rect::new(0, BAR.y, 640, 1), theme::role_divider()));
        }
        let document = lay_out(
            &text(),
            BAR,
            Line::new(Words::quiet("Saved")),
            &Style::document(),
        );
        assert!(painted(&document).holds(BAR, crate::tabs::role_document_ground()));
    }

    #[test]
    fn a_card_is_as_wide_as_its_words_and_fades_with_its_notice() {
        let style = Style::card(0xffffc46b);
        let room = Rect::new(14, 100, 600, style.height);
        let laid = lay_out(&text(), room, Line::new(Words::plain("Saved")), &style);
        assert!(laid.area.width < room.width);
        assert!(laid.message.width >= text().measure("Saved", style.size));
        let mut faint = vec![0; 640 * 240 * 4];
        let mut whole = vec![0; 640 * 240 * 4];
        laid.paint_faded(&mut Canvas::new(&mut faint, 640, 240, 1), &text(), 0.2);
        laid.paint(&mut Canvas::new(&mut whole, 640, 240, 1), &text());
        let at = |bytes: &[u8]| {
            let (x, y) = (laid.area.centre_x(), laid.area.y + 2);
            let at = usize::try_from((y * 640 + x) * 4).unwrap_or(0);
            bytes[at]
        };
        assert!(at(&faint) < at(&whole), "a fading card is fainter");
        let found = nodes(
            &laid,
            f64::from(laid.area.x + 4),
            f64::from(laid.area.y + 4),
        );
        assert_eq!(found.last().map(|node| node.role), Some("status"));
        assert_eq!(found.last().map(|node| node.label.as_str()), Some("Saved"));
    }

    #[test]
    fn pointing_at_the_line_names_the_bar_and_the_part_under_the_point() {
        let line = Line::new(Words::trouble("The file could not be saved."))
            .detail(Words::faint("Notepad file"));
        let laid = lay_out(&text(), BAR, line, &Style::standard());
        let message = nodes(
            &laid,
            f64::from(laid.message.x + 2),
            f64::from(laid.message.centre_y()),
        );
        assert_eq!(message[1].role, "status-bar");
        assert_eq!(message[1].label, "Status bar");
        assert_eq!(message[2].role, "text", "a refusal is text like any other");
        assert_eq!(message[2].label, "The file could not be saved.");
        assert!(!message[2].interactive);
        assert!(message[2].sources.contains(&DRAW));
        assert!(message[2].sources.contains(&LAYOUT));

        let detail = nodes(
            &laid,
            f64::from(laid.detail.right() - 2),
            f64::from(laid.detail.centre_y()),
        );
        assert_eq!(detail[2].role, "text");
        assert_eq!(detail[2].label, "Notepad file");

        // The padding at the very end belongs to the bar and nothing in it.
        let end = nodes(&laid, f64::from(BAR.right() - 1), f64::from(BAR.centre_y()));
        assert_eq!(end.len(), 2);

        let mut nowhere = Hierarchy::new();
        assert!(!laid.inspect(&mut nowhere, 10.0, 10.0, &[]));
    }

    #[test]
    fn inspection_labels_follow_language_and_keep_caller_words() {
        let opaque = "external Save {name} Grüße";
        let counted = lay_out(
            &text(),
            BAR,
            Line::new(Words::plain(opaque)).work(Some(Work::Counted(50))),
            &Style::standard(),
        );
        let uncounted = lay_out(
            &text(),
            BAR,
            Line::new(Words::quiet("")).work(Some(Work::Uncounted(0.25))),
            &Style::standard(),
        );
        assert!(!counted.meter.is_empty());
        assert!(!uncounted.mark.is_empty());
        for (language, bar, complete, working) in [
            (
                crate::regional::Language::English,
                "Status bar",
                "50% done",
                "Working",
            ),
            (
                crate::regional::Language::German,
                "Statusleiste",
                "50% abgeschlossen",
                "In Bearbeitung",
            ),
        ] {
            let preferences = crate::regional::Preferences {
                language,
                ..Default::default()
            };
            crate::regional::with_preferences(&preferences, || {
                let message = nodes(
                    &counted,
                    f64::from(counted.message.x + 2),
                    f64::from(counted.message.centre_y()),
                );
                assert_eq!(message[1].label, bar);
                assert_eq!(message[2].label, opaque);
                let meter = nodes(
                    &counted,
                    f64::from(counted.meter.centre_x()),
                    f64::from(counted.meter.centre_y()),
                );
                assert_eq!(meter.last().unwrap().label, complete);
                let mark = nodes(
                    &uncounted,
                    f64::from(uncounted.mark.centre_x()),
                    f64::from(uncounted.mark.centre_y()),
                );
                assert_eq!(mark.last().unwrap().label, working);
            });
        }
    }

    #[test]
    fn every_part_that_is_there_is_offered_to_an_inventory() {
        let line = Line::new(Words::quiet("Hello")).detail(Words::faint("there"));
        let laid = lay_out(&text(), BAR, line, &Style::standard());
        let areas: Vec<Rect> = laid.areas().collect();
        assert_eq!(areas[0], BAR);
        assert!(areas.contains(&laid.message));
        assert!(areas.contains(&laid.detail));
        assert!(areas.iter().all(|area| !area.is_empty()));
    }

    #[test]
    fn a_line_laid_out_in_buffer_pixels_scales_every_measure() {
        let style = Style::standard().at_scale(2);
        assert_eq!(style.height, Style::standard().height * 2);
        assert_eq!(style.padding, Style::standard().padding * 2);
        let bar = Rect::new(0, 0, 1280, style.height);
        let laid = lay_out(
            &text(),
            bar,
            Line::new(Words::quiet("Saved")).detail(Words::faint("A file")),
            &style,
        );
        assert_eq!(laid.message.x, style.padding);
        let measured = text().measure("A file", Style::standard().size) * 2;
        assert_eq!(laid.detail.width, measured);
    }
}

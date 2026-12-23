use super::*;
use crate::questions::{Question, QuestionCard, QuestionState, WISHLIST_ACCEPT};
use crate::ui::skins::{self, looks};
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use crate::{draw_scrollbar, input_line_height, scrollbar_width};
use crate::{draw_text, fit_text_prefix, rounded_rect, selection_color, try_push_bounded_text};
use crate::{mutator_theme, themed, themed_metric, themed_text};
use seeddesk_ui::appearance::metric;
use seeddesk_ui::appearance::skin::State;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuestionControl {
    /// One unanswered question's row under the transcript, which opens its
    /// card over the message field.
    Open(usize, usize),
    OpenRecovery(usize),
    DiscardRecovery,
    MoreUnanswered,
    FewerUnanswered,
    /// Put the open card away. Everything written on it stays for the next
    /// time it is opened, and the message field writes the chat's own draft
    /// again.
    Close,
    Page(usize),
    /// Pick this choice, or let go of it when it is already picked.
    Choice(usize),
    /// The message field under the card, which writes the open question's
    /// answer. A press on it is the field's own; this names its place.
    Field,
    /// Send every answer, or go on to the next question still unanswered.
    Send,
    Decline,
    OpenWishlist,
    Inert,
}

#[derive(Default)]
pub(crate) struct QuestionPresentation {
    key: Option<String>,
    presented: Option<Instant>,
    ready: bool,
}

impl QuestionPresentation {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.presented
            .filter(|_| !self.ready)
            .map(|at| at + Duration::from_millis(500))
    }
    fn observe(&mut self, key: Option<String>) {
        if self.key != key {
            self.key = key;
            self.presented = None;
            self.ready = false;
        }
    }
    pub(super) fn presented(&mut self) {
        if self.key.is_some() && self.presented.is_none() {
            self.presented = Some(seeddesk_core::clock::behaviour());
        }
    }
    fn advance(&mut self, now: Instant) -> bool {
        if !self.ready
            && self
                .presented
                .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_millis(500))
        {
            self.ready = true;
            true
        } else {
            false
        }
    }
}

/// Per-question answer state (optional choice and a Chat draft). While open, the message field
/// edits this draft (with attachments, caret, and undo) separately from the chat's own draft, which
/// is restored untouched on close.
pub(crate) struct QuestionAnswer {
    pub(super) choice: Option<usize>,
    pub(super) draft: Chat,
    pub(super) recovery_notice: Option<Notice>,
}

impl QuestionAnswer {
    fn new(agent: ChatAgent, choice: Option<usize>, written: &str) -> Self {
        let mut draft = Chat::new(agent);
        draft.input = Editor::with_text(written.to_owned());
        draft.input.move_to_end(false);
        Self {
            choice,
            draft,
            recovery_notice: None,
        }
    }

    /// The answer as the asker reads it: the picked choice, the person's own
    /// words, or the choice with the words under it. A picture is named by
    /// its path, exactly as a message names one.
    pub(super) fn reply(&self, question: &Question) -> Result<String> {
        let mut written = self.draft.try_draft_message()?;
        match self.choice.and_then(|choice| question.options.get(choice)) {
            Some(option) => {
                let mut result = String::new();
                result
                    .try_reserve(
                        option
                            .label
                            .len()
                            .saturating_add(2)
                            .saturating_add(written.len()),
                    )
                    .context("Not enough memory to send this answer. It is still here; retry.")?;
                result.push_str(&option.label);
                if !written.is_empty() {
                    result.push_str("\n\n");
                    result.push_str(&written);
                }
                Ok(result)
            }
            None => Ok(std::mem::take(&mut written)),
        }
    }

    fn given(&self) -> bool {
        self.choice.is_some() || !self.draft.input.text().trim().is_empty()
    }
}

/// One card the person opened: the questions as the card shows them, and
/// what has been written for each. A card put away keeps its answers until
/// it is answered or closes.
pub(crate) struct QuestionPanel {
    pub(super) chat: String,
    pub(super) card: QuestionCard,
    /// What the chats a question passed through on its way up said about it.
    notes: Vec<String>,
    pub(super) page: usize,
    pub(super) answers: Vec<QuestionAnswer>,
    /// Whether the card stands over the message field, which then writes its
    /// open question's answer.
    pub(super) shown: bool,
    scroll: i32,
    /// A sweep across the open question's own text — the question, what was
    /// said about it, and its choices — addressed by the card's text lines.
    pub(super) selection: Option<LineSelection>,
    pub(super) submitted: bool,
    pub(super) error: Option<Notice>,
    nonce: String,
    pub(super) recovery_id: String,
    pub(super) recovery_unconfirmed: bool,
    pub(super) inactive_recovery: bool,
    /// Whether a wishlist card offers to open its entry, which only a window
    /// in Maintainer Mode can show.
    pub(super) opens_wishlist: bool,
}

pub(crate) const UNCONFIRMED_QUESTION_REPLY: &str = "The chat did not confirm this answer. It is still here; check the question's status before sending it again.";

impl QuestionPanel {
    /// The chat did not take the reply sent from this card, for the reason
    /// `why` tells the person; the reply stays for another press. Answers
    /// whether this is that card.
    pub(super) fn reply_not_taken(&mut self, chat: &str, key: &str, why: &str) -> bool {
        if self.chat == chat && self.card.key == key {
            self.recovery_unconfirmed |= self.submitted;
            self.submitted = false;
            self.error = Some((why.to_owned()).into());
            true
        } else {
            false
        }
    }

    pub(crate) fn refresh_error(&mut self) {
        if let Some(error) = &mut self.error {
            if let Err(problem) = error.refresh() {
                let _ = diagnostic_line(format!(
                    "mutator_question_error_locale_refresh_failed {problem}\n"
                ));
            }
        }
    }

    fn new(chat: String, card: QuestionCard, agent: ChatAgent) -> Self {
        let (shown, notes, recommended) = displayed(card.clone());
        // A saved reply comes back as the words it was; otherwise what the
        // last chat to pass the question up recommends is picked already, so
        // taking it is one press of Send.
        let answers = (0..card.questions.len())
            .map(|page| match &card.reply {
                Some(reply) => QuestionAnswer::new(agent, None, &reply[page]),
                None => QuestionAnswer::new(agent, recommended[page], ""),
            })
            .collect();
        Self {
            chat,
            card: shown,
            notes,
            page: 0,
            answers,
            shown: true,
            scroll: 0,
            selection: None,
            submitted: false,
            error: None,
            nonce: uuid::Uuid::new_v4().to_string(),
            recovery_id: uuid::Uuid::new_v4().to_string(),
            recovery_unconfirmed: false,
            inactive_recovery: false,
            opens_wishlist: true,
        }
    }

    pub(super) fn recovery_key(&self) -> String {
        format!("{}:{}", self.chat, self.recovery_id)
    }

    pub(super) fn has_recovery_content(&self) -> bool {
        self.answers.iter().any(|answer| {
            answer.choice.is_some()
                || !answer.draft.input.text().is_empty()
                || !answer.draft.pictures.is_empty()
        })
    }

    fn same_binding(&self, current: &QuestionCard) -> bool {
        let (current, _, _) = displayed(current.clone());
        self.card.key == current.key
            && self.card.origin == current.origin
            && self.card.connection == current.connection
            && self.card.thread == current.thread
            && self.card.turn == current.turn
            && self.card.item == current.item
            && self.card.questions.len() == current.questions.len()
            && self
                .card
                .questions
                .iter()
                .zip(&current.questions)
                .all(|(saved, current)| {
                    saved.id == current.id
                        && saved.header == current.header
                        && saved.text == current.text
                        && current.options.starts_with(&saved.options)
                })
    }

    pub(super) fn from_recovery(
        store: &ChatStore,
        saved: &crate::DurableQuestionDraft,
        font: &Font,
        thumbnail: &mut impl FnMut(&Path) -> Result<DrawnPicture>,
    ) -> Result<Self> {
        let mut panel = Self::new(saved.chat.clone(), saved.card.clone(), saved.agent);
        panel.card = saved.card.clone();
        panel.answers.clear();
        panel.answers.try_reserve_exact(saved.answers.len())?;
        for answer in &saved.answers {
            let restored = super::state::restore_editor_draft(
                store,
                &saved.chat,
                &answer.editor,
                font,
                thumbnail,
            )?;
            let mut draft = Chat::new(saved.agent);
            draft.input = restored.input;
            draft.pictures = restored.pictures;
            panel.answers.push(QuestionAnswer {
                choice: answer.choice,
                draft,
                recovery_notice: restored.notice,
            });
        }
        panel.page = saved.page;
        panel.recovery_id = saved.recovery_id.clone();
        panel.recovery_unconfirmed = saved.unconfirmed;
        panel.shown = false;
        panel.inactive_recovery = true;
        panel.error = Some(crate::ui::view::panels_localization::notice(
            if saved.unconfirmed {
                "question.error.unconfirmed"
            } else {
                "question.error.recovered"
            },
            &[],
            None,
        ));
        Ok(panel)
    }

    fn reconcile(&mut self, current: Option<&QuestionCard>) {
        let Some(current) = current.filter(|c| c.key == self.card.key) else {
            return;
        };
        if !self.same_binding(current) {
            self.inactive_recovery = true;
            self.error = Some(crate::ui::view::panels_localization::notice(
                "question.error.changed",
                &[],
                None,
            ));
            return;
        }
        let accepted = (self.submitted || self.recovery_unconfirmed)
            && current
                .reply
                .as_ref()
                .is_some_and(|reply| self.replies().is_ok_and(|written| &written == reply));
        if current.state != QuestionState::Pending && self.has_recovery_content() && !accepted {
            self.inactive_recovery = true;
            self.error = Some(crate::ui::view::panels_localization::notice(
                "question.error.closed",
                &[],
                None,
            ));
            self.card.state = current.state.clone();
            return;
        }
        self.inactive_recovery = false;
        self.card.state = current.state.clone();
        // Recommendations only append to choices, so existing choice indices remain valid.
        if current.routing != self.card.routing {
            let (shown, notes, _) = displayed(current.clone());
            self.card.questions = shown.questions;
            self.card.routing = shown.routing;
            self.notes = notes;
            // The card's text lines moved under the sweep, which would now
            // address other words than the ones it was made across.
            self.selection = None;
        }
        if current.state != QuestionState::Pending {
            self.error = None;
            if let Some(reply) = &current.reply {
                if self.card.reply.as_ref() != Some(reply) {
                    for (answer, text) in self.answers.iter_mut().zip(reply) {
                        *answer = QuestionAnswer::new(answer.draft.agent, None, text);
                    }
                    self.card.reply = Some(reply.clone());
                }
            }
        }
    }

    fn paste_target(&self) -> String {
        format!("question:{}:{}", self.nonce, self.page)
    }

    pub(super) fn replies(&self) -> Result<Vec<String>> {
        self.card
            .questions
            .iter()
            .zip(&self.answers)
            .map(|(question, answer)| answer.reply(question))
            .collect()
    }

    pub(super) fn field(&self) -> &Chat {
        &self.answers[self.page].draft
    }

    pub(super) fn field_mut(&mut self) -> &mut Chat {
        &mut self.answers[self.page].draft
    }

    fn next_unanswered(&self) -> Option<usize> {
        let count = self.answers.len();
        (1..count)
            .map(|step| (self.page + step) % count)
            .find(|&page| !self.answers[page].given())
    }

    fn all_given(&self) -> bool {
        self.answers.iter().all(QuestionAnswer::given)
    }

    pub(super) fn holds_attachment(&self, identity: &str, leaf: &str, path: &str) -> bool {
        self.chat == identity
            && self.answers.iter().any(|answer| {
                let draft = &answer.draft;
                draft.pictures.iter().any(|picture| {
                    picture.widget.is_none()
                        && picture.chat.is_none()
                        && picture.wishlist.is_none()
                        && picture.path.file_name().and_then(std::ffi::OsStr::to_str) == Some(leaf)
                        && draft.input.text().contains(picture.mark)
                }) || draft.input.text().contains(path)
            })
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.answers
            .iter()
            .fold(0usize, |bytes, answer| {
                bytes.saturating_add(answer.draft.retained_draft_projection_bytes())
            })
            .saturating_add(self.error.as_ref().map_or(0, Notice::retained_bytes))
    }

    /// Whether the chat refused the reply last sent from this card, which
    /// keeps it here for the person to send again.
    #[cfg(test)]
    pub(super) fn reply_unconfirmed(&self) -> bool {
        !self.submitted && self.error.is_some()
    }

    /// The card this panel answers and where its answer stands, for a
    /// headless test that has to say why a wait never ended.
    #[cfg(test)]
    pub(super) fn account(&self) -> String {
        let answers = match self.replies() {
            Ok(answers) => format!("{answers:?}"),
            Err(error) => format!("unreadable: {error:#}"),
        };
        format!(
            "card={} state={:?} shown={} submitted={} error={:?} answers={answers}",
            self.card.key, self.card.state, self.shown, self.submitted, self.error,
        )
    }
}

/// Where an attachment asked for while a card was open is to be written: the
/// answer it was asked for, rather than the chat's own draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuestionAttachment {
    pub(crate) nonce: String,
    pub(crate) card: String,
    pub(crate) page: usize,
}

fn question_row_height() -> i32 {
    themed_metric(|spacing| spacing.questions.row_height)
}
const QUESTION_FOOTER_GAP: i32 = 8;
fn question_pager_height() -> i32 {
    themed_metric(|spacing| spacing.questions.pager_height)
}

#[derive(Default)]
pub(crate) struct QuestionFooterScroll {
    chat: String,
    first: usize,
}

pub(crate) use crate::questions::displayed_question_card as displayed;

fn pending_questions(cards: &[QuestionCard]) -> Vec<(usize, usize)> {
    cards
        .iter()
        .enumerate()
        .filter(|(_, card)| card.state == QuestionState::Pending)
        .flat_map(|(card, value)| (0..value.questions.len()).map(move |page| (card, page)))
        .collect()
}

pub(crate) struct QuestionFooter {
    pub(crate) area: Area,
    first: usize,
    capacity: usize,
    compact_pager: bool,
    row_height: i32,
    pending: Vec<(usize, usize)>,
    recoveries: Vec<(usize, String)>,
}

impl QuestionFooter {
    pub(crate) fn new(
        cards: &[QuestionCard],
        sidebar: i32,
        width: i32,
        band: (i32, i32),
        first: usize,
    ) -> Self {
        let header = header_height(sidebar, width as u32);
        Self::below(header, cards, (sidebar, width), band, first)
    }

    fn below(
        header: i32,
        cards: &[QuestionCard],
        (sidebar, width): (i32, i32),
        band: (i32, i32),
        first: usize,
    ) -> Self {
        let pending = pending_questions(cards);
        let row_height =
            question_row_height().min((band.1 - header - QUESTION_FOOTER_GAP).max(metric(40)));
        let capacity = ((band.1 - band.0) / 3 / row_height).clamp(1, 3) as usize;
        let visible = pending.len().min(capacity);
        let compact_pager =
            band.1 - band.0 < row_height + QUESTION_FOOTER_GAP + question_pager_height();
        let height = if visible == 0 {
            0
        } else {
            visible as i32 * row_height
                + QUESTION_FOOTER_GAP
                + if pending.len() > capacity && !compact_pager {
                    question_pager_height()
                } else {
                    0
                }
        };
        Self {
            area: Area {
                x: sidebar + 16,
                y: band.1 - height,
                width: (width - sidebar - 32).max(1),
                height,
            },
            first: first.min(pending.len().saturating_sub(capacity)),
            capacity,
            compact_pager,
            row_height,
            pending,
            recoveries: Vec::new(),
        }
    }

    fn len(&self) -> usize {
        self.pending.len() + self.recoveries.len()
    }

    fn add_recoveries(&mut self, recoveries: Vec<(usize, String)>) {
        let bottom = self.area.y + self.area.height;
        self.recoveries = recoveries;
        let count = self.len();
        self.area.height = if count == 0 {
            0
        } else {
            count.min(self.capacity) as i32 * self.row_height
                + QUESTION_FOOTER_GAP
                + if count > self.capacity && !self.compact_pager {
                    question_pager_height()
                } else {
                    0
                }
        };
        self.area.y = bottom - self.area.height;
        self.first = self.first.min(count.saturating_sub(self.capacity));
    }

    fn controls(&self, cards: &[QuestionCard]) -> Vec<(QuestionControl, Area, String)> {
        let mut all = self
            .pending
            .iter()
            .enumerate()
            .map(|(row, &(card, page))| {
                (
                    QuestionControl::Open(card, page),
                    Area {
                        x: self.area.x,
                        y: self.area.y + QUESTION_FOOTER_GAP + row as i32 * self.row_height,
                        width: self.area.width
                            - if self.compact_pager && self.len() > self.capacity {
                                56
                            } else {
                                0
                            },
                        height: self.row_height - 4,
                    },
                    if let Some(request) = &cards[card].wishlist {
                        panel_format("question.footer_wishlist", &[("title", &request.title)])
                    } else if cards[card].routing.with_person() {
                        panel_format(
                            "question.footer_unanswered",
                            &[("question", &cards[card].questions[page].text)],
                        )
                    } else {
                        panel_format(
                            question_footer_route_key(&cards[card].routing),
                            &[("question", &cards[card].questions[page].text)],
                        )
                    },
                )
            })
            .collect::<Vec<_>>();
        all.extend(self.recoveries.iter().map(|(index, label)| {
            (
                QuestionControl::OpenRecovery(*index),
                self.area,
                label.clone(),
            )
        }));
        let mut controls: Vec<_> = all
            .into_iter()
            .skip(self.first)
            .take(self.capacity)
            .enumerate()
            .map(|(row, (control, mut area, label))| {
                area.y = self.area.y + QUESTION_FOOTER_GAP + row as i32 * self.row_height;
                area.height = self.row_height - 4;
                area.width = self.area.width
                    - if self.compact_pager && self.len() > self.capacity {
                        56
                    } else {
                        0
                    };
                (control, area, label)
            })
            .collect();
        if self.len() > self.capacity {
            let y = self.area.y + self.area.height
                - if self.compact_pager {
                    metric(36)
                } else {
                    question_pager_height()
                };
            let (left, right, width) = if self.compact_pager {
                (
                    self.area.x + self.area.width - 52,
                    self.area.x + self.area.width - 24,
                    24,
                )
            } else {
                (self.area.x, self.area.x + self.area.width - 64, 64)
            };
            for (control, x, label) in [
                (
                    QuestionControl::FewerUnanswered,
                    left,
                    panel_text("question.earlier"),
                ),
                (
                    QuestionControl::MoreUnanswered,
                    right,
                    panel_text("question.later"),
                ),
            ] {
                controls.push((
                    control,
                    Area {
                        x,
                        y,
                        width,
                        height: question_pager_height(),
                    },
                    label.into(),
                ));
            }
        }
        controls
    }

    fn render(
        &self,
        canvas: &mut Canvas<'_>,
        font: &Font,
        cards: &[QuestionCard],
        ready: bool,
        hovered: Option<QuestionControl>,
    ) {
        let theme = mutator_theme();
        let palette = &theme.palette().questions;
        let typography = &theme.typography().questions;
        let footer_quiet = theme.color(palette.footer_quiet);
        for (control, area, label) in self.controls(cards) {
            let open = matches!(
                control,
                QuestionControl::Open(..) | QuestionControl::OpenRecovery(_)
            );
            let active = ready && hovered == Some(control);
            if open {
                skins::on(canvas).button(
                    area,
                    &looks::questions::row(),
                    State::REST.hovered(active),
                );
                draw_text(
                    canvas,
                    font,
                    area.x + 12,
                    area.y + metric(16),
                    if matches!(control, QuestionControl::OpenRecovery(_)) {
                        panel_text("question.recovered_title")
                    } else {
                        panel_text("question.unanswered_title")
                    },
                    theme.text(typography.row_caption),
                    if ready {
                        theme.color(palette.row_caption)
                    } else {
                        footer_quiet
                    },
                );
                let text = match control {
                    QuestionControl::Open(card, page)
                        if cards[card].wishlist.is_none() && cards[card].routing.with_person() =>
                    {
                        &cards[card].questions[page].text
                    }
                    _ => &label,
                };
                let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let row_text_size = theme.text(typography.row_text);
                draw_text(
                    canvas,
                    font,
                    area.x + 12,
                    area.y + metric(35),
                    &fit_text_prefix(font, &single_line, (area.width - 42).max(1), row_text_size),
                    row_text_size,
                    theme.color(if ready {
                        palette.row_text
                    } else {
                        palette.row_text_quiet
                    }),
                );
                draw_text(
                    canvas,
                    font,
                    area.x + area.width - 22,
                    area.y + metric(29),
                    "›",
                    theme.text(typography.row_chevron),
                    if ready {
                        theme.color(palette.row_chevron)
                    } else {
                        footer_quiet
                    },
                );
            } else {
                draw_text(
                    canvas,
                    font,
                    area.x + 8,
                    area.y + metric(17),
                    if self.compact_pager {
                        if control == QuestionControl::FewerUnanswered {
                            "‹"
                        } else {
                            "›"
                        }
                    } else {
                        &label
                    },
                    theme.text(typography.pager),
                    if !ready {
                        footer_quiet
                    } else if active {
                        theme.color(palette.pager_hover)
                    } else {
                        theme.color(palette.pager)
                    },
                );
            }
        }
        if self.len() > self.capacity && !self.compact_pager {
            crate::draw_centered_text(
                canvas,
                font,
                self.area.x + self.area.width / 2,
                self.area.y + self.area.height - 7,
                &panel_format(
                    "question.page_range",
                    &[
                        ("first", &(self.first + 1).to_string()),
                        (
                            "last",
                            &(self.first + self.capacity).min(self.len()).to_string(),
                        ),
                        ("count", &self.len().to_string()),
                    ],
                ),
                theme.text(typography.pager_count),
                theme.color(palette.pager_count),
            );
        }
    }
}

/// The room between the card and what stands around it: the transcript
/// above it ends this far over its top, and its foot stands this far over
/// the message field's band.
const SHEET_GAP: i32 = 8;
const SHEET_FOOT_GAP: i32 = 4;
const SHEET_PADDING: i32 = 16;
const SHEET_TOP: i32 = 12;
const SHEET_TITLE_GAP: i32 = 10;
const SHEET_ACTION_GAP: i32 = 14;
const SHEET_BOTTOM: i32 = 12;
/// The room around the single row a card folds into on a window too short
/// for its title row as well.
const SHEET_COMPACT_PADDING: i32 = 6;
const CHOICE_PADDING: i32 = 9;
const CHOICE_GAP: i32 = 8;
const CHOICE_TEXT_LEFT: i32 = 40;
const CHOICE_RADIO: i32 = 16;

struct SheetChoice {
    index: usize,
    /// Its rows, counted from the top of the card's scrolling body.
    top: i32,
    height: i32,
    /// What the choice is called, as one line, which is how a control names
    /// it.
    name: String,
    /// The card's text lines its label and its description are drawn as.
    label: Range<usize>,
    description: Range<usize>,
}

struct SheetLine {
    line: crate::markdown::Line,
    /// Rows from the top of the card's scrolling body down to the line's top.
    top: i32,
    /// Columns from the card's inner edge to where the line's text starts.
    indent: i32,
}

/// Lay out plain text wrapped to `room` on `line_box`-tall rows at `size`, keeping every source
/// character; soft-wrapped lines mark continuation of the prior line so copying across wraps
/// preserves original line breaks.
fn plain_lines(
    font: &Font,
    source: &str,
    room: i32,
    size: f32,
    line_box: (i32, i32),
) -> Vec<crate::markdown::Line> {
    let advance = |character: char, size: f32| font.metrics(character, size).advance_width;
    let line_box = move |_: f32| line_box;
    crate::markdown::layout_literal(
        source,
        crate::markdown::Room {
            text: room,
            table: room,
        },
        &crate::markdown::Metrics {
            size,
            advance: &advance,
            code_advance: &advance,
            line_box: &line_box,
            fences: Default::default(),
            captions: crate::markdown_captions(),
        },
    )
}

fn place(text: &mut Vec<SheetLine>, lines: Vec<crate::markdown::Line>, top: &mut i32, indent: i32) {
    for line in lines {
        let height = line.height;
        text.push(SheetLine {
            line,
            top: *top,
            indent,
        });
        *top += height;
    }
}

/// Compute card layout anchored directly over and matching the message field's width; height fits
/// content up to most of the conversation before the body scrolls while title and actions stay
/// fixed.
fn question_action_geometry(
    font: &Font,
    panel: &QuestionPanel,
    inner_width: i32,
) -> (i32, i32, Option<i32>, bool, i32, i32) {
    let button_size = themed_text(|typography| typography.questions.button);
    let button_width = |label: &str| crate::text_width(font, label, button_size).ceil() as i32 + 32;
    let send_width = SEND_LABEL_KEYS
        .iter()
        .map(|key| button_width(panel_text(key)))
        .max()
        .unwrap_or(0)
        .max(metric(112))
        .min(inner_width);
    let decline_width = button_width(panel_text("question.decline"))
        .max(metric(76))
        .min(inner_width);
    let wishlist_width = panel
        .card
        .wishlist
        .as_ref()
        .filter(|_| panel.opens_wishlist)
        .map(|_| button_width(open_wishlist_label()).min(inner_width));
    let close_size = metric(28);
    let pair_wraps = decline_width + 10 + send_width > inner_width;
    let footer_rows = |compact: bool| {
        let left = wishlist_width.map_or(0, |width| width + 10)
            + if compact { close_size + 10 } else { 0 };
        let separate_left =
            left > 0 && (pair_wraps || left + decline_width + 10 + send_width > inner_width);
        1 + i32::from(pair_wraps)
            + i32::from(separate_left)
            + i32::from(
                compact
                    && wishlist_width.is_some_and(|width| close_size + 10 + width > inner_width),
            )
    };
    (
        send_width,
        decline_width,
        wishlist_width,
        pair_wraps,
        footer_rows(false),
        footer_rows(true),
    )
}

fn question_minimum_height(
    font: &Font,
    panel: Option<&QuestionPanel>,
    sidebar: i32,
    width: i32,
) -> i32 {
    if let Some(panel) = panel {
        let theme = mutator_theme();
        let spacing = &theme.spacing().questions;
        let inner_width = (width - sidebar - 56 - SHEET_PADDING * 2).max(1);
        let (_, _, _, _, rows, _) = question_action_geometry(font, panel, inner_width);
        SHEET_TOP
            + theme.metric(spacing.sheet_title_height)
            + SHEET_TITLE_GAP
            + SHEET_ACTION_GAP
            + rows * theme.metric(spacing.sheet_action_height)
            + SHEET_BOTTOM
            + metric(48)
            + SHEET_GAP
            + SHEET_FOOT_GAP
    } else {
        question_row_height() + QUESTION_FOOTER_GAP + question_pager_height()
    }
}

/// One measurement shared by the field, header, questions, pointer and ring.
/// The right margin already reserved by header controls holds the scrollbar.
#[derive(Clone, Copy, Debug)]
pub(crate) struct QuestionViewport {
    pub(crate) plain: bool,
    pub(crate) field_limit: i32,
    pub(crate) extra: i32,
    pub(crate) origin: i32,
    pub(crate) viewport: Area,
    pub(crate) scrollbar: Scrollbar,
}

impl QuestionViewport {
    /// `room` is the window's [`crate::message_field_room`].
    fn new(
        (sidebar, width, height, top): (i32, i32, i32, i32),
        mixed: bool,
        minimum: i32,
        scroll: i32,
        room: i32,
    ) -> Self {
        let bottom = transcript_band(height, 0, mixed, 1).1;
        let spare = bottom - top - minimum;
        let field_limit = (1 + spare.max(0) / input_line_height().max(1))
            .min(room)
            .max(1);
        // Window controls remain fixed above this surface. Additional top room
        // is used only once the measured minimum can no longer fit.
        let extra = if spare < 0 {
            -spare + crate::upper_viewport_top()
        } else {
            0
        };
        Self::with_bottom((sidebar, width), field_limit, bottom, extra, scroll, false)
    }

    fn plain(
        (sidebar, width, height, top): (i32, i32, i32, i32),
        mixed: bool,
        rows: i32,
        scroll: i32,
        room: i32,
    ) -> Option<Self> {
        let bottom = transcript_band(height, 0, mixed, rows).1;
        // One body line with its existing bubble padding and speaker row.
        let minimum =
            crate::message_line_height() + crate::bubble_text_room() + crate::bubble_block_drop();
        if top + minimum <= bottom {
            return None;
        }
        let extra = top + minimum - bottom + crate::upper_viewport_top();
        Some(Self::with_bottom(
            (sidebar, width),
            room,
            bottom,
            extra,
            scroll,
            true,
        ))
    }

    fn with_bottom(
        (sidebar, width): (i32, i32),
        field_limit: i32,
        bottom: i32,
        extra: i32,
        scroll: i32,
        plain: bool,
    ) -> Self {
        let offset = scroll.clamp(0, extra);
        let viewport = Area {
            x: sidebar,
            y: if extra > 0 {
                crate::upper_viewport_top()
            } else {
                0
            },
            width: (width - sidebar - crate::TRANSCRIPT_SURFACE_GUTTER).max(1),
            height: if extra > 0 {
                (bottom - crate::upper_viewport_top()).max(1)
            } else {
                bottom.max(1)
            },
        };
        Self {
            plain,
            field_limit,
            extra,
            origin: if extra > 0 {
                crate::upper_viewport_top() - offset
            } else {
                0
            },
            viewport,
            scrollbar: Scrollbar {
                x: width - scrollbar_width() - 8,
                track_top: viewport.y,
                track_height: viewport.height,
                total: i64::from(viewport.height + extra),
                visible: i64::from(viewport.height),
                offset: i64::from(offset),
            },
        }
    }

    fn band(self, height: i32, top: i32, mixed: bool, rows: i32) -> (i32, i32) {
        // Pass 0 as header to transcript_band so bottom is not clamped before adding extra room.
        let bottom = crate::transcript_band(height, 0, mixed, rows).1;
        (
            top,
            bottom
                + if self.extra > 0 {
                    self.extra - self.viewport.y
                } else {
                    0
                },
        )
    }

    pub(crate) fn screen(self, area: Area) -> Area {
        Area {
            y: area.y + self.origin,
            ..area
        }
    }
    pub(crate) fn whole(self, area: Area) -> bool {
        area.x >= self.viewport.x
            && area.x + area.width <= self.viewport.x + self.viewport.width
            && area.y >= self.viewport.y
            && area.y + area.height <= self.viewport.y + self.viewport.height
    }
}

/// Where the open conversation stands, measured once by a hit test or an
/// inspection and handed to everything that reading asks. It is a plain value
/// the reading owns: nothing keeps it past the reading it was measured for.
pub(super) struct ConversationGeometry {
    pub(super) header: HeaderLayout,
    /// [`Mutator::question_viewport`].
    pub(super) viewport: Option<QuestionViewport>,
    /// [`Mutator::transcript_top`].
    pub(super) top: i32,
    /// [`Mutator::active_chat_is_mixed`].
    pub(super) mixed: bool,
    /// [`Mutator::field_row_limit`].
    pub(super) field_limit: i32,
    /// [`Mutator::field_rows`].
    pub(super) field_rows: i32,
}

pub(super) struct OpenConversation<'a> {
    pub(super) entry: &'a ChatEntry,
    /// [`Mutator::transcript_width`].
    pub(super) width: i32,
    /// [`Mutator::question_transcript_height`].
    pub(super) height: i32,
    pub(super) layout: Arc<TranscriptLayout>,
}

impl OpenConversation<'_> {
    pub(super) fn offset_from_end(&self) -> i32 {
        self.layout.offset_from_end(self.entry.chat.scroll)
    }
}

impl Mutator {
    pub(super) fn conversation_geometry(&self) -> ConversationGeometry {
        let header = self.presented_header();
        let top = self.transcript_top();
        let mixed = self.active_chat_is_mixed();
        let room = self.field_room_below(header.bottom);
        let questions = self
            .question_ui_present()
            .then(|| self.questions_viewport(top, room));
        let field_limit = questions.map_or(room, |layout| layout.field_limit);
        let field_rows = self.field_rows_within(header.bottom, field_limit);
        ConversationGeometry {
            viewport: questions.or_else(|| self.plain_viewport(top, room, || field_rows)),
            header,
            top,
            mixed,
            field_limit,
            field_rows,
        }
    }

    pub(super) fn open_conversation(
        &self,
        measured: &ConversationGeometry,
    ) -> Option<OpenConversation<'_>> {
        let entry = self.active_entry()?;
        let width = self.transcript_width();
        let height = self.question_transcript_height_in(measured);
        let layout = layout_transcript(
            &self.font,
            &entry.chat,
            self.sidebar_width,
            width,
            height,
            measured.top,
            self.thinking_step.is_some(),
            chat_background_tasks_block(entry),
            measured.field_rows,
            self.scale,
        );
        Some(OpenConversation {
            entry,
            width,
            height,
            layout,
        })
    }

    fn field_room_below(&self, header: i32) -> i32 {
        crate::message_field_room_below(header, self.height as i32, self.active_chat_is_mixed())
    }

    fn questions_viewport(&self, top: i32, room: i32) -> QuestionViewport {
        QuestionViewport::new(
            (
                self.sidebar_width,
                self.width as i32,
                self.height as i32,
                top,
            ),
            self.active_chat_is_mixed(),
            question_minimum_height(
                &self.font,
                self.active_question_panel(),
                self.sidebar_width,
                self.width as i32,
            ),
            self.question_upper_scroll,
            room,
        )
    }

    fn plain_viewport(
        &self,
        top: i32,
        room: i32,
        rows: impl FnOnce() -> i32,
    ) -> Option<QuestionViewport> {
        if !self.questions_visible() || self.multi_selection_shown() {
            return None;
        }
        QuestionViewport::plain(
            (
                self.sidebar_width,
                self.width as i32,
                self.height as i32,
                top,
            ),
            self.active_chat_is_mixed(),
            rows(),
            self.question_upper_scroll,
            room,
        )
    }

    fn question_ui_present(&self) -> bool {
        self.questions_visible()
            && !self.multi_selection_shown()
            && (self.active_question_panel().is_some()
                || self.active_entry().is_some_and(|entry| {
                    !pending_questions(&entry.shared.questions).is_empty()
                        || self.question_panels.iter().any(|panel| {
                            panel.chat == entry.identity()
                                && panel.inactive_recovery
                                && panel.has_recovery_content()
                        })
                }))
    }

    pub(crate) fn question_viewport(&self) -> Option<QuestionViewport> {
        if !self.questions_visible() || self.multi_selection_shown() {
            return None;
        }
        let header = header_height(self.sidebar_width, self.width);
        let (top, room) = (self.transcript_top(), self.field_room_below(header));
        if self.question_ui_present() {
            return Some(self.questions_viewport(top, room));
        }
        self.plain_viewport(top, room, || self.field_rows_within(header, room))
    }

    pub(crate) fn question_upper_controls(&self) -> Vec<(ClickTarget, Area, String)> {
        let mut targets = vec![ClickTarget::PointAtWidget];
        if self.takeover_is_offered() {
            targets.push(ClickTarget::TakeOver);
        }
        if self.active_chat.is_some() {
            targets.push(ClickTarget::OpenWorktree);
        }
        if self.plan_card_fold_control().is_some() {
            targets.push(ClickTarget::PlanCardFold);
        }
        if self.find.is_some() {
            targets.push(ClickTarget::FindField);
            let layout =
                crate::find_bar_layout(self.sidebar_width, self.width as i32, self.find_bar_top());
            targets.extend(
                crate::FindControl::ALL
                    .into_iter()
                    .filter(|control| layout.control(*control).is_some())
                    .map(ClickTarget::FindControl),
            );
        }
        if let Some(action) = self.active_candidate_action() {
            targets.push(ClickTarget::Candidate(action));
        }
        if self.header_stop_is_offered() {
            targets.push(ClickTarget::StopAgent);
        }
        if self.chat_settings_is_offered() {
            targets.push(ClickTarget::ChatSettings);
        }
        if self.changes_control_is_offered() {
            targets.push(ClickTarget::OpenChangedFiles);
        }
        if self.vm_control_is_offered() {
            targets.push(ClickTarget::VmControl);
        }
        if self.vm_screen_control_is_offered() {
            targets.push(ClickTarget::WatchVm);
        }
        if self.restart_control_state().is_some() {
            targets.push(ClickTarget::RestartSeedDesk);
        }
        self.fold_header_targets(&mut targets);
        let mut controls = targets
            .into_iter()
            .map(|target| {
                let (label, _, area) = self.widget_target_geometry(
                    target,
                    (0.0, 0.0),
                    self.width as i32,
                    self.height as i32,
                );
                (target, area, label)
            })
            .collect::<Vec<_>>();
        let question = match self.question_sheet() {
            Some(sheet) => {
                let mut controls = sheet.controls();
                controls.retain(|(control, _, _)| !matches!(control, QuestionControl::Choice(_)));
                controls.extend(sheet.choices.iter().map(|choice| {
                    (
                        QuestionControl::Choice(choice.index),
                        sheet.choice_area(choice),
                        choice.name.clone(),
                    )
                }));
                controls
            }
            None => self.active_entry().map_or_else(Vec::new, |entry| {
                self.question_footer().controls(&entry.shared.questions)
            }),
        };
        controls.extend(question.into_iter().map(|(target, area, label)| {
            (
                ClickTarget::Question(target),
                self.question_screen_area(area),
                label,
            )
        }));
        controls
    }

    pub(crate) fn reveal_question_upper_target(&mut self, target: ClickTarget) {
        if let ClickTarget::Question(QuestionControl::Choice(index)) = target {
            if let Some(sheet) = self.question_sheet() {
                if let Some(choice) = sheet.choices.iter().find(|choice| choice.index == index) {
                    let area = sheet.choice_area(choice);
                    let delta = if area.y < sheet.body.y {
                        area.y - sheet.body.y
                    } else {
                        (area.y + area.height - sheet.body.y - sheet.body.height).max(0)
                    };
                    let scroll =
                        (sheet.scroll + delta).clamp(0, (sheet.content - sheet.body.height).max(0));
                    if let Some(panel) = self.active_question_panel_mut() {
                        panel.scroll = scroll;
                    }
                }
            }
        }
        let Some(layout) = self.question_viewport().filter(|layout| layout.extra > 0) else {
            return;
        };
        if let Some((_, mut area, _)) = self
            .question_upper_controls()
            .into_iter()
            .find(|(known, _, _)| *known == target)
        {
            if let ClickTarget::Question(control) = target {
                area = self.question_geometry(control).2;
            }
            let delta = if area.y < layout.viewport.y {
                area.y - layout.viewport.y
            } else {
                (area.y + area.height - layout.viewport.y - layout.viewport.height).max(0)
            };
            self.scroll_question_upper(delta);
        }
    }

    /// Forget the guard's observations when what fills the content column
    /// changed, and answer the moment this frame observes its controls at.
    fn begin_question_moved_observation(&mut self) -> std::time::Instant {
        let owner = if self.content_panel_open() {
            Some(format!(
                "page:{}:{:?}:{}:{}:{}:{}",
                self.settings_open,
                self.settings.page,
                self.manager_open,
                self.wishlist.is_some(),
                self.release_gate_open,
                self.chat_search.is_some()
            ))
        } else {
            self.active_entry().map(|entry| entry.identity().to_owned())
        };
        if self.question_moved_owner != owner {
            self.question_moved.get_mut().reset();
            self.question_moved_owner = owner;
        }
        seeddesk_core::clock::behaviour()
    }

    /// End a drag whose control the guard now holds back, once the frame's
    /// controls were observed at `now`.
    fn end_moved_question_drag(&mut self, now: std::time::Instant) {
        let moved_drag = match self.pointer_drag {
            Some(DragTarget::MessageFieldEdge(_)) => !self
                .question_moved
                .borrow()
                .enabled(&ClickTarget::MessageFieldEdge, now),
            Some(DragTarget::MessageField(_)) => !self
                .question_moved
                .borrow()
                .enabled(&ClickTarget::MessageField, now),
            Some(DragTarget::QuestionText(Some(choice))) => !self
                .question_moved
                .borrow()
                .enabled(&ClickTarget::Question(QuestionControl::Choice(choice)), now),
            _ => false,
        };
        if moved_drag {
            self.end_pointer_drag(false);
        }
    }

    /// Observe where the moved-control guard's controls stand, while the
    /// caller holds the plan card they are all measured under.
    fn observe_held_question_moved_controls(&self, now: std::time::Instant) {
        let questions = self.active_entry().map(|entry| {
            entry
                .shared
                .questions
                .iter()
                .filter(|card| card.state == QuestionState::Pending)
                .map(|card| card.key.as_str())
                .collect::<Vec<_>>()
                .join(":")
        });
        let cause = Some(format!("{:?}:{:?}", questions, self.notice));
        let mut controls = if self.content_panel_open() {
            self.content_surface_controls()
                .into_iter()
                .map(|control| (control.target, control.area, control.label))
                .collect()
        } else if self.questions_visible() {
            self.question_upper_controls()
        } else {
            Vec::new()
        };
        if let Some(layout) = self.question_viewport().filter(|layout| layout.extra > 0) {
            controls.push((
                ClickTarget::Scrollbar(ScrollBand::QuestionUpper),
                layout.scrollbar.grip_area(),
                String::new(),
            ));
        }
        if !self.content_panel_open() {
            let field = message_field_area(
                self.sidebar_width,
                self.width as i32,
                self.height as i32,
                self.field_rows(),
            );
            controls.push((ClickTarget::MessageField, field, String::new()));
            controls.push((
                ClickTarget::MessageFieldEdge,
                crate::message_field_edge_band(
                    self.sidebar_width,
                    self.width as i32,
                    self.height as i32,
                    self.field_rows(),
                    self.active_chat_is_mixed(),
                ),
                String::new(),
            ));
        }
        if let Some(layout) = self.content_viewport() {
            controls.retain(|(_, area, _)| layout.whole(*area));
            controls.push((
                ClickTarget::Scrollbar(ScrollBand::ContentSurface),
                layout.scrollbar.grip_area(),
                String::new(),
            ));
        }
        if let Some(layout) = self.question_viewport().filter(|layout| layout.extra > 0) {
            controls.retain(|(target, area, _)| {
                !matches!(target, ClickTarget::Question(_))
                    && !Self::question_header_target(*target)
                    || layout.whole(*area)
            });
        }
        self.question_moved.borrow_mut().observe(
            cause,
            controls.into_iter().map(|(key, area, _)| (key, area)),
            now,
        );
    }

    pub(crate) fn question_pointer_blocked(&self, position: (f64, f64)) -> bool {
        self.question_moved
            .borrow()
            .blocked_at(seeddesk_core::clock::behaviour(), |area| {
                area.contains(position.0, position.1)
            })
    }

    pub(super) fn render_question_moved_controls(&self, canvas: &mut Canvas<'_>) {
        for area in self
            .question_moved
            .borrow()
            .inactive_rects(seeddesk_core::clock::behaviour())
        {
            crate::shade_rect(
                canvas,
                area.x,
                area.y,
                area.width,
                area.height,
                themed(|palette| palette.transcript.message_field_band),
                115,
            );
        }
    }

    pub(crate) fn field_row_limit(&self) -> i32 {
        self.field_row_limit_below(header_height(self.sidebar_width, self.width))
    }

    pub(super) fn field_row_limit_below(&self, header: i32) -> i32 {
        let room = self.field_room_below(header);
        if !self.question_ui_present() {
            return room;
        }
        self.questions_viewport(self.transcript_top(), room)
            .field_limit
    }

    pub(crate) fn scroll_question_upper(&mut self, pixels: i32) {
        if let Some(layout) = self.question_viewport().filter(|layout| layout.extra > 0) {
            self.question_upper_scroll = (layout.scrollbar.offset as i32)
                .saturating_add(pixels)
                .clamp(0, layout.extra);
            self.frames.invalidate();
        }
    }

    pub(crate) fn question_screen_area(&self, area: Area) -> Area {
        self.question_screen_area_in(area, self.question_viewport())
    }

    pub(super) fn question_screen_area_in(
        &self,
        area: Area,
        viewport: Option<QuestionViewport>,
    ) -> Area {
        crate::upper_screen_area(area, self.content_viewport(), viewport)
    }

    pub(crate) fn question_logical_position(&self, position: (f64, f64)) -> (f64, f64) {
        self.question_logical_position_in(position, self.question_viewport())
    }

    pub(super) fn question_logical_position_in(
        &self,
        position: (f64, f64),
        viewport: Option<QuestionViewport>,
    ) -> (f64, f64) {
        if let Some(layout) = self.content_viewport() {
            return if layout.viewport.contains(position.0, position.1) {
                (position.0, position.1 - f64::from(layout.origin))
            } else {
                (f64::NAN, f64::NAN)
            };
        }
        match viewport.filter(|layout| layout.extra > 0) {
            Some(layout) if layout.viewport.contains(position.0, position.1) => {
                (position.0, position.1 - f64::from(layout.origin))
            }
            Some(_) => (f64::NAN, f64::NAN),
            None => position,
        }
    }

    /// A window coordinate as the conversation's own, which a window too
    /// short for the conversation scrolls.
    pub(super) fn plain_transcript_position_in(
        &self,
        position: (f64, f64),
        measured: &ConversationGeometry,
    ) -> (f64, f64) {
        if measured.viewport.is_some_and(|layout| layout.plain) {
            self.question_logical_position_in(position, measured.viewport)
        } else {
            position
        }
    }

    pub(crate) fn plain_transcript_position(&self, position: (f64, f64)) -> (f64, f64) {
        match self.question_viewport() {
            viewport @ Some(QuestionViewport { plain: true, .. }) => {
                self.question_logical_position_in(position, viewport)
            }
            _ => position,
        }
    }

    pub(crate) fn transcript_width(&self) -> i32 {
        self.width as i32 - crate::TRANSCRIPT_SURFACE_GUTTER
    }

    pub(crate) fn plain_transcript_band(&self) -> Option<Area> {
        let viewport = self.question_viewport().filter(|layout| layout.plain)?;
        let (top, bottom) = viewport.band(
            self.height as i32,
            self.transcript_top(),
            self.active_chat_is_mixed(),
            self.field_rows(),
        );
        let area = viewport.screen(Area {
            x: self.sidebar_width,
            y: top,
            width: viewport.viewport.width,
            height: bottom - top,
        });
        let top = area.y.max(viewport.viewport.y);
        let bottom = (area.y + area.height).min(viewport.viewport.y + viewport.viewport.height);
        (bottom > top).then_some(Area {
            y: top,
            height: bottom - top,
            ..area
        })
    }
}

pub(crate) struct QuestionSheet {
    recovery: bool,
    pub(crate) area: Area,
    /// The rows the question and its choices scroll in.
    body: Area,
    /// How far the body is scrolled, already held inside what it holds.
    scroll: i32,
    content: i32,
    inner_x: i32,
    inner_width: i32,
    title_top: i32,
    /// Whether the card folded its title row into its row of actions.
    compact: bool,
    title: String,
    /// One tab per question, while the card asks more than one.
    tabs: Vec<(usize, Area, String)>,
    close: Area,
    /// Card text lines in reading order (question, each choice's label and description, then
    /// routing notes); text selection addresses lines by their index here.
    text: Vec<SheetLine>,
    /// Which of `text` are the question's own lines, drawn as a message's
    /// lines are, and which are what was said about it.
    question_lines: Range<usize>,
    note_lines: Range<usize>,
    choices: Vec<SheetChoice>,
    status: Area,
    decline: Area,
    send: Area,
    wishlist: Option<Area>,
}

impl QuestionSheet {
    pub(crate) fn new(
        font: &Font,
        panel: &QuestionPanel,
        sidebar: i32,
        width: i32,
        band: (i32, i32),
    ) -> Self {
        let theme = mutator_theme();
        let spacing = &theme.spacing().questions;
        let typography = &theme.typography().questions;
        let title_height = theme.metric(spacing.sheet_title_height);
        let action_row_height = theme.metric(spacing.sheet_action_height);
        let small_size = theme.text(typography.sheet_small);
        let small_line = theme.metric(spacing.sheet_small_line);
        let choice_label_size = theme.text(typography.choice_label);
        let choice_label_line = theme.metric(spacing.choice_label_line);
        let x = sidebar + 28;
        let sheet_width = width.saturating_sub(sidebar + 56).max(1);
        let inner_x = x + SHEET_PADDING;
        let inner_width = (sheet_width - SHEET_PADDING * 2).max(1);
        let question = &panel.card.questions[panel.page];
        // The widest a question's text is set, which keeps a line one can read on
        // a very wide window.
        let text_room = inner_width
            .min(theme.metric(spacing.sheet_text_room))
            .max(1);

        let advance = |character: char, size: f32| font.metrics(character, size).advance_width;
        let code_advance =
            |character: char, size: f32| font.code().metrics(character, size).advance_width;
        let metrics = crate::markdown::Metrics {
            size: theme.text(typography.question),
            advance: &advance,
            code_advance: &code_advance,
            line_box: &crate::message_line_box,
            fences: Default::default(),
            captions: crate::markdown_captions(),
        };
        let lines = crate::markdown::layout(
            &question.text,
            crate::markdown::Room {
                text: text_room,
                table: text_room,
            },
            &metrics,
        );
        let mut text = Vec::new();
        let mut content = 0;
        place(&mut text, lines, &mut content, 0);
        let question_lines = 0..text.len();
        let choice_room = (inner_width - CHOICE_TEXT_LEFT - 16).max(1);
        let mut choices = Vec::new();
        // A wishlist card's one choice is its Accept button: the card takes
        // that or Decline, and nothing written.
        let options = if panel.card.wishlist.is_some() {
            &[][..]
        } else {
            &question.options[..]
        };
        if !options.is_empty() {
            content += 14;
        }
        for (index, option) in options.iter().enumerate() {
            let top = content;
            let mut row = top + CHOICE_PADDING;
            let first = text.len();
            let lines = plain_lines(
                font,
                &option.label,
                choice_room,
                choice_label_size,
                (choice_label_line, metric(15)),
            );
            place(&mut text, lines, &mut row, CHOICE_TEXT_LEFT);
            let label = first..text.len();
            if !option.description.trim().is_empty() {
                // The description's first baseline stands one of its own rows
                // under the label's last.
                let lines = plain_lines(
                    font,
                    &option.description,
                    choice_room,
                    small_size,
                    (small_line, metric(15) + small_line - choice_label_line),
                );
                place(&mut text, lines, &mut row, CHOICE_TEXT_LEFT);
            }
            let description = label.end..text.len();
            let height = row + CHOICE_PADDING - top;
            choices.push(SheetChoice {
                index,
                top,
                height,
                name: option
                    .label
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                label,
                description,
            });
            content += height + CHOICE_GAP;
        }
        if !choices.is_empty() {
            content -= CHOICE_GAP;
        }

        let note_start = text.len();
        for note in &panel.notes {
            content += 6;
            let lines = plain_lines(
                font,
                note,
                text_room,
                small_size,
                (small_line, small_line - 4),
            );
            place(&mut text, lines, &mut content, 0);
        }
        let note_lines = note_start..text.len();

        let (send_width, decline_width, wishlist_width, pair_wraps, full_rows, compact_rows) =
            question_action_geometry(font, panel, inner_width);
        let full_chrome = SHEET_TOP
            + title_height
            + SHEET_TITLE_GAP
            + SHEET_ACTION_GAP
            + full_rows * action_row_height
            + SHEET_BOTTOM;
        // Card takes up to 7/10 of conversation room, overlapping the conversation top (never the
        // window header) if needed for title, actions, and partial question; shorter windows fold
        // the title into the action row.
        let room = (band.1 - band.0 - SHEET_GAP - SHEET_FOOT_GAP).max(0);
        let reach = (band.1 - SHEET_FOOT_GAP - header_height(sidebar, width as u32)).max(1);
        let compact = reach < full_chrome + metric(24);
        let action_height = if compact { compact_rows } else { full_rows } * action_row_height;
        let chrome = if compact {
            SHEET_COMPACT_PADDING * 2 + 4 + action_height
        } else {
            full_chrome
        };
        let most = (room * 7 / 10).max((chrome + metric(48)).min(reach));
        // Reserve the card's viewport before routing notes or recommendations
        // arrive. They follow the original choices and cannot move its top.
        let height = most.max(1);
        let area = Area {
            x,
            y: band.1 - SHEET_FOOT_GAP - height,
            width: sheet_width,
            height,
        };
        let title_top = area.y + SHEET_TOP;
        let body = Area {
            x: inner_x,
            y: if compact {
                area.y + SHEET_COMPACT_PADDING
            } else {
                title_top + title_height + SHEET_TITLE_GAP
            },
            width: inner_width,
            height: (height - chrome).max(0),
        };
        let scroll = panel.scroll.clamp(0, (content - body.height).max(0));
        let actions_top = area.y + height
            - if compact {
                SHEET_COMPACT_PADDING
            } else {
                SHEET_BOTTOM
            }
            - action_height;

        let close_size = metric(28);
        let close = if compact {
            Area {
                x: inner_x,
                y: actions_top + (action_row_height - close_size) / 2,
                width: close_size,
                height: close_size,
            }
        } else {
            Area {
                x: inner_x + inner_width - close_size,
                y: title_top,
                width: close_size,
                height: close_size,
            }
        };
        let mut title = if compact {
            String::new()
        } else {
            sheet_title(panel)
        };
        let mut tabs = Vec::new();
        if panel.card.questions.len() > 1 && !compact {
            let tab_height = metric(24);
            let tab_y = title_top + (title_height - tab_height) / 2;
            let limit = close.x - 8;
            // Room for the mark an answered question carries is kept whether
            // or not it is answered yet, so answering one never moves the
            // tabs beside it.
            let tab_width =
                |label: &str| crate::text_width(font, label, small_size).ceil() as i32 + 30;
            let labels = |wide: bool| {
                panel
                    .card
                    .questions
                    .iter()
                    .enumerate()
                    .map(|(page, question)| tab_label(page, question, wide))
                    .collect::<Vec<_>>()
            };
            let end = |start: i32, labels: &[String]| {
                labels
                    .iter()
                    .fold(start, |x, label| x + tab_width(label) + 6)
                    - 6
            };
            let after_title = inner_x
                + 16
                + crate::text_width(font, &title, theme.text(typography.sheet_title)).ceil() as i32
                + 14;
            // The tabs keep their titles while there is room, then only their
            // numbers, and on a card too narrow even for those they take the
            // title's place.
            let (mut tab_x, chosen) = if end(after_title, &labels(true)) <= limit {
                (after_title, labels(true))
            } else if end(after_title, &labels(false)) <= limit {
                (after_title, labels(false))
            } else {
                title.clear();
                (inner_x + 16, labels(false))
            };
            for (page, label) in chosen.into_iter().enumerate() {
                let width = tab_width(&label);
                tabs.push((
                    page,
                    Area {
                        x: tab_x,
                        y: tab_y,
                        width,
                        height: tab_height,
                    },
                    label,
                ));
                tab_x += width + 6;
            }
        }

        let button_height = metric(30);
        let bottom_top = actions_top + action_height - action_row_height;
        let row_top = |top| top + (action_row_height - button_height) / 2;
        let send = Area {
            x: inner_x + inner_width - send_width,
            y: row_top(bottom_top),
            width: send_width,
            height: button_height,
        };
        let decline = Area {
            x: if pair_wraps {
                inner_x + inner_width - decline_width
            } else {
                send.x - 10 - decline_width
            },
            y: row_top(bottom_top - if pair_wraps { action_row_height } else { 0 }),
            width: decline_width,
            height: button_height,
        };
        let separate_left =
            (if compact { compact_rows } else { full_rows }) > 1 + i32::from(pair_wraps);
        let left_top = if separate_left {
            actions_top
        } else {
            bottom_top
        };
        let close = if compact {
            Area {
                x: inner_x,
                y: left_top + (action_row_height - close_size) / 2,
                width: close_size,
                height: close_size,
            }
        } else {
            close
        };
        let wishlist = wishlist_width.map(|width| {
            let wraps = compact && close_size + 10 + width > inner_width;
            Area {
                x: if compact && !wraps {
                    close.x + close.width + 10
                } else {
                    inner_x
                },
                y: row_top(left_top + if wraps { action_row_height } else { 0 }),
                width,
                height: button_height,
            }
        });
        let status_left = if separate_left {
            inner_x
        } else {
            wishlist.map_or_else(
                || {
                    if compact {
                        close.x + close.width + 10
                    } else {
                        inner_x
                    }
                },
                |area| area.x + area.width + 10,
            )
        };
        let status_end = if pair_wraps { send.x } else { decline.x };
        let status = Area {
            x: status_left,
            y: bottom_top,
            width: (status_end - status_left - 12).max(0),
            height: action_row_height,
        };
        Self {
            recovery: panel.inactive_recovery,
            area,
            body,
            scroll,
            content,
            inner_x,
            inner_width,
            title_top,
            compact,
            title,
            tabs,
            close,
            text,
            question_lines,
            note_lines,
            choices,
            status,
            decline,
            send,
            wishlist,
        }
    }

    /// How much of the transcript's foot the card takes: the card and the
    /// room kept on either side of it.
    pub(crate) fn dock_height(&self) -> i32 {
        self.area.height + SHEET_GAP + SHEET_FOOT_GAP
    }

    pub(crate) fn scrolls(&self) -> bool {
        self.content > self.body.height
    }

    /// The body's scrollbar, in pixels, where the card is drawn before the
    /// content column's own scrolling moves it. The renderer and click
    /// routing share it, so a press takes hold of exactly the thumb drawn.
    pub(crate) fn scrollbar(&self) -> crate::Scrollbar {
        crate::Scrollbar {
            x: self.area.x + self.area.width - crate::scrollbar_width() - 4,
            track_top: self.body.y,
            track_height: self.body.height,
            total: i64::from(self.content),
            visible: i64::from(self.body.height),
            offset: i64::from(self.scroll),
        }
    }

    /// Where choice `choice` stands on screen this frame, before it is cut
    /// to the body.
    fn choice_area(&self, choice: &SheetChoice) -> Area {
        Area {
            x: self.inner_x,
            y: self.body.y + choice.top - self.scroll,
            width: self.inner_width,
            height: choice.height,
        }
    }

    /// Every control on the card, where a press on it lands. A choice is cut
    /// to the part of it the body shows, so a press where it is scrolled away
    /// lands on nothing.
    pub(crate) fn controls(&self) -> Vec<(QuestionControl, Area, String)> {
        let mut controls = vec![(
            QuestionControl::Close,
            self.close,
            panel_text("question.close").to_owned(),
        )];
        for (page, area, label) in &self.tabs {
            controls.push((QuestionControl::Page(*page), *area, label.clone()));
        }
        for choice in &self.choices {
            let area = self.choice_area(choice);
            let top = area.y.max(self.body.y);
            let bottom = (area.y + area.height).min(self.body.y + self.body.height);
            if bottom > top {
                controls.push((
                    QuestionControl::Choice(choice.index),
                    Area {
                        y: top,
                        height: bottom - top,
                        ..area
                    },
                    choice.name.clone(),
                ));
            }
        }
        if let Some(area) = self.wishlist {
            controls.push((
                QuestionControl::OpenWishlist,
                area,
                open_wishlist_label().to_owned(),
            ));
        }
        if self.recovery {
            controls.push((
                QuestionControl::DiscardRecovery,
                self.send,
                panel_text("question.discard").to_owned(),
            ));
        } else {
            controls.push((
                QuestionControl::Decline,
                self.decline,
                panel_text("question.decline").to_owned(),
            ));
            controls.push((
                QuestionControl::Send,
                self.send,
                panel_text("question.send").to_owned(),
            ));
        }
        controls
    }

    fn control_at(&self, position: (f64, f64)) -> QuestionControl {
        self.controls()
            .into_iter()
            .find(|(_, area, _)| area.contains(position.0, position.1))
            .map_or(QuestionControl::Inert, |(control, _, _)| control)
    }

    /// The window row the top of text line `line` stands at this frame,
    /// before it is cut to the body.
    fn line_top(&self, line: &SheetLine) -> i32 {
        self.body.y - self.scroll + line.top
    }

    /// Find only the visible glyphs of a link, using the same placement and
    /// font measurements as the question's Markdown renderer.
    fn link_at(&self, font: &Font, position: (f64, f64)) -> Option<crate::markdown::Link> {
        if !self.body.contains(position.0, position.1) {
            return None;
        }
        let row = position.1.floor() as i32;
        let index = self.question_lines.clone().find(|&index| {
            let placed = &self.text[index];
            let top = self.line_top(placed);
            row >= top && row < top + placed.line.height
        })?;
        let placed = &self.text[index];
        let lines = [crate::PlacedLine {
            index,
            line: &placed.line,
            inlays: &[],
            left: self.inner_x + placed.indent,
            top: self.line_top(placed),
        }];
        placed_link_at(&lines, position.0 as f32, row, |_, text, size| {
            crate::text_width(font, text, size)
        })
        .cloned()
    }

    /// Map window coordinates to card text: rows above the first line or below the last clamp to
    /// start/end for drag-selection, and inter-line gaps (around choices) resolve to the line
    /// above, matching transcript selection.
    fn text_position_at(&self, font: &Font, position: (f64, f64)) -> Option<TextPosition> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let first = self.text.first()?;
        let last = self.text.last()?;
        let row = (y.floor() as i32)
            .saturating_sub(self.body.y)
            .saturating_add(self.scroll);
        if row < first.top {
            return Some(TextPosition { line: 0, byte: 0 });
        }
        if row >= last.top.saturating_add(last.line.height) {
            return Some(TextPosition {
                line: self.text.len() - 1,
                byte: last.line.text.len(),
            });
        }
        let (index, placed) = self
            .text
            .iter()
            .enumerate()
            .rev()
            .find(|(_, line)| line.top <= row)?;
        let column = (x - f64::from(self.inner_x + placed.indent)) as f32;
        Some(TextPosition {
            line: index,
            byte: placed.line.byte_at_column(column, |character| {
                font.for_line(&placed.line)
                    .metrics(character, placed.line.size)
                    .advance_width
            }),
        })
    }

    /// The text `selection` covers, as the asker wrote it, in one bounded
    /// allocation: lines a wrap broke apart are joined with nothing, and
    /// every other break between two lines is copied as a line break.
    fn try_selected_text(&self, selection: LineSelection, limit: usize) -> Result<String> {
        let mut selected = String::new();
        let mut appended = false;
        for (index, placed) in self.text.iter().enumerate() {
            let Some(range) = selection.line_range(index, &placed.line.text) else {
                continue;
            };
            if appended && !placed.line.continuation {
                try_push_bounded_text(&mut selected, "\n", limit)?;
            }
            appended = true;
            try_push_bounded_text(
                &mut selected,
                placed.line.text.get(range).unwrap_or_default(),
                limit,
            )?;
        }
        Ok(selected)
    }
}

/// Paint the part of the card's text line `index` that `selection` covers,
/// under the glyphs it covers.
fn draw_sheet_selection(
    canvas: &mut Canvas<'_>,
    font: &Font,
    sheet: &QuestionSheet,
    selection: Option<LineSelection>,
    index: usize,
    clip: (i32, i32),
) {
    let Some(placed) = sheet.text.get(index) else {
        return;
    };
    let line = &placed.line;
    let Some(range) = selection
        .and_then(|selection| selection.line_range(index, &line.text))
        .filter(|range| !range.is_empty())
    else {
        return;
    };
    let measure = |text: &str| crate::text_width(font.for_line(line), text, line.size);
    let start = line.column_at(range.start, measure);
    let end = line.column_at(range.end, measure);
    let x = sheet.inner_x + placed.indent + start.round() as i32;
    let width = (end - start).round() as i32;
    crate::rounded_rect_clipped(
        canvas,
        x,
        sheet.line_top(placed),
        width,
        line.height,
        0,
        selection_color(),
        clip.0,
        clip.1,
    );
    // The edge along the selection's foot, which marks it wherever its band
    // cannot stand apart from the sheet.
    let edge = crate::SELECTION_EDGE.min(line.height);
    crate::rounded_rect_clipped(
        canvas,
        x,
        sheet.line_top(placed) + line.height - edge,
        width,
        edge,
        0,
        crate::selection_edge_color(),
        clip.0,
        clip.1,
    );
}

fn sheet_title(panel: &QuestionPanel) -> String {
    if panel.card.wishlist.is_some() {
        return panel_text("question.ask_wishlist").to_owned();
    }
    let asker = if !panel.card.origin.provider_owned() {
        panel_text("question.ask_agent")
    } else if panel.card.delegated {
        panel_text("question.ask_delegated")
    } else {
        panel_text("question.ask_codex")
    };
    match panel.card.questions.as_slice() {
        [question] if !question.header.trim().is_empty() => panel_format(
            "question.title_header",
            &[("asker", asker), ("header", question.header.trim())],
        ),
        _ => asker.to_owned(),
    }
}

fn tab_label(page: usize, question: &Question, wide: bool) -> String {
    let header = question.header.trim();
    if wide && !header.is_empty() {
        format!("{} {header}", page + 1)
    } else {
        (page + 1).to_string()
    }
}

pub(crate) struct QuestionSheetLook<'a> {
    /// Whether its controls take presses yet; until the card has been seen
    /// for a moment they are drawn quiet.
    pub(crate) ready: bool,
    pub(crate) takes_answers: bool,
    pub(crate) hovered: Option<QuestionControl>,
    pub(crate) status: &'a str,
    pub(crate) failed: bool,
}

const SEND_LABEL_KEYS: [&str; 4] = [
    "question.send_one",
    "question.send_many",
    "question.next",
    "question.accept",
];

fn open_wishlist_label() -> &'static str {
    panel_text("question.wishlist")
}

fn send_label(panel: &QuestionPanel) -> &'static str {
    if panel.card.wishlist.is_some() {
        panel_text("question.accept")
    } else if panel.all_given() {
        if panel.answers.len() > 1 {
            panel_text("question.send_many")
        } else {
            panel_text("question.send_one")
        }
    } else if panel.answers[panel.page].given() {
        panel_text("question.next")
    } else if panel.answers.len() > 1 {
        panel_text("question.send_many")
    } else {
        panel_text("question.send_one")
    }
}

pub(crate) fn question_field_placeholder(panel: &QuestionPanel) -> &'static str {
    if panel.card.wishlist.is_some() {
        return panel_text("question.placeholder_wishlist");
    }
    let question = &panel.card.questions[panel.page];
    match panel.answers[panel.page].choice {
        Some(_) => panel_text("question.placeholder_add"),
        None if question.options.is_empty() => panel_text("question.placeholder_write"),
        None => panel_text("question.placeholder_pick"),
    }
}

pub(crate) fn render_question_sheet(
    canvas: &mut Canvas<'_>,
    font: &Font,
    sheet: &QuestionSheet,
    panel: &QuestionPanel,
    look: QuestionSheetLook<'_>,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().questions;
    let typography = &theme.typography().questions;
    let shape = &theme.shape().questions;
    let spacing = &theme.spacing().questions;
    // The card's mark, its picked choice, and the ring around the field
    // that writes its answer share one colour.
    let accent = theme.color(theme.palette().transcript.answer_field_ring);
    let sheet_fill = theme.color(palette.sheet_fill);
    let sheet_text = theme.color(palette.sheet_text);
    let sheet_muted = theme.color(palette.sheet_muted);
    let sheet_faint = theme.color(palette.sheet_faint);
    let small_size = theme.text(typography.sheet_small);
    let choice_label_size = theme.text(typography.choice_label);
    let choice_label_line = theme.metric(spacing.choice_label_line);
    let button_size = theme.text(typography.button);
    let area = sheet.area;
    skins::on(canvas).dialog(area, &looks::questions::sheet());
    let quiet = !look.ready;
    let lit = |control: QuestionControl| look.ready && look.hovered == Some(control);

    let middle = sheet.title_top + theme.metric(spacing.sheet_title_height) / 2;
    if !sheet.compact {
        rounded_rect(canvas, sheet.inner_x, middle - 4, 8, 8, shape.mark, accent);
    }
    draw_text(
        canvas,
        font,
        sheet.inner_x + 16,
        middle + metric(5),
        &sheet.title,
        theme.text(typography.sheet_title),
        theme.color(palette.sheet_title),
    );
    for (page, tab, label) in &sheet.tabs {
        let current = *page == panel.page;
        let answered = panel.answers[*page].given();
        skins::on(canvas).tab(
            *tab,
            &looks::questions::tab(),
            State::REST
                .selected(current)
                .hovered(lit(QuestionControl::Page(*page))),
        );
        let baseline = tab.y + tab.height / 2 + metric(5);
        if answered {
            draw_text(
                canvas,
                font,
                tab.x + 9,
                baseline,
                "✓",
                small_size,
                theme.color(palette.answered),
            );
        }
        draw_text(
            canvas,
            font,
            tab.x + 22,
            baseline,
            label,
            small_size,
            if current { sheet_text } else { sheet_muted },
        );
    }
    skins::on(canvas).button(
        sheet.close,
        &looks::questions::close(),
        State::REST.hovered(lit(QuestionControl::Close)),
    );
    crate::draw_centered_text(
        canvas,
        font,
        sheet.close.x + sheet.close.width / 2,
        sheet.close.y + sheet.close.height / 2 + metric(5),
        "✕",
        theme.text(typography.close),
        if quiet { sheet_faint } else { sheet_muted },
    );

    let (clip_top, clip_bottom) = (sheet.body.y, sheet.body.y + sheet.body.height);
    let clip = (clip_top, clip_bottom);
    let plain = |canvas: &mut Canvas<'_>, index: usize, color: Color| {
        let placed = &sheet.text[index];
        let top = sheet.line_top(placed);
        if top + placed.line.height <= clip_top || top >= clip_bottom {
            return;
        }
        draw_sheet_selection(canvas, font, sheet, panel.selection, index, clip);
        crate::draw_text_clipped(
            canvas,
            font,
            sheet.inner_x + placed.indent,
            top + placed.line.baseline,
            &placed.line.text,
            placed.line.size,
            color,
            clip_top,
            clip_bottom,
        );
    };
    for index in sheet.question_lines.clone() {
        let placed = &sheet.text[index];
        let (line, top) = (&placed.line, sheet.line_top(placed));
        if top + line.height > clip_top && top < clip_bottom {
            crate::draw_line_background(
                canvas,
                font,
                line,
                &[],
                sheet.inner_x,
                top,
                sheet_fill,
                clip_top,
                clip_bottom,
            );
            draw_sheet_selection(canvas, font, sheet, panel.selection, index, clip);
            for run in &line.runs {
                crate::draw_message_run(
                    canvas,
                    font,
                    sheet.inner_x + run.x,
                    top,
                    line,
                    run,
                    sheet_fill,
                    0.0,
                    clip_top,
                    clip_bottom,
                    None,
                );
            }
        }
    }
    for index in sheet.note_lines.clone() {
        plain(canvas, index, sheet_muted);
    }
    let picked = panel.answers[panel.page].choice;
    for choice in &sheet.choices {
        let area = sheet.choice_area(choice);
        if area.y + area.height <= clip_top || area.y >= clip_bottom {
            continue;
        }
        let chosen = picked == Some(choice.index);
        let fill = theme.color(if chosen {
            palette.choice_picked
        } else if look.takes_answers && lit(QuestionControl::Choice(choice.index)) {
            palette.choice_hover
        } else {
            palette.choice_fill
        });
        if chosen {
            crate::rounded_rect_clipped(
                canvas,
                area.x,
                area.y,
                area.width,
                area.height,
                shape.choice,
                accent,
                clip_top,
                clip_bottom,
            );
            crate::rounded_rect_clipped(
                canvas,
                area.x + 2,
                area.y + 2,
                area.width - 4,
                area.height - 4,
                shape.choice - 2,
                fill,
                clip_top,
                clip_bottom,
            );
        } else {
            crate::rounded_rect_clipped(
                canvas,
                area.x,
                area.y,
                area.width,
                area.height,
                shape.choice,
                fill,
                clip_top,
                clip_bottom,
            );
        }
        let radio_x = area.x + (CHOICE_TEXT_LEFT - CHOICE_RADIO) / 2;
        let radio_y = area.y + CHOICE_PADDING + (choice_label_line - CHOICE_RADIO) / 2;
        crate::rounded_rect_clipped(
            canvas,
            radio_x,
            radio_y,
            CHOICE_RADIO,
            CHOICE_RADIO,
            CHOICE_RADIO / 2,
            if chosen {
                accent
            } else {
                theme.color(palette.radio)
            },
            clip_top,
            clip_bottom,
        );
        crate::rounded_rect_clipped(
            canvas,
            radio_x + 2,
            radio_y + 2,
            CHOICE_RADIO - 4,
            CHOICE_RADIO - 4,
            CHOICE_RADIO / 2 - 2,
            fill,
            clip_top,
            clip_bottom,
        );
        if chosen {
            crate::rounded_rect_clipped(
                canvas,
                radio_x + 5,
                radio_y + 5,
                CHOICE_RADIO - 10,
                CHOICE_RADIO - 10,
                CHOICE_RADIO / 2 - 5,
                accent,
                clip_top,
                clip_bottom,
            );
        }
        let text_x = area.x + CHOICE_TEXT_LEFT;
        for index in choice.label.clone() {
            plain(
                canvas,
                index,
                if look.takes_answers || chosen {
                    sheet_text
                } else {
                    sheet_muted
                },
            );
        }
        for index in choice.description.clone() {
            plain(canvas, index, sheet_muted);
        }
        if choice.index < 9 && look.takes_answers {
            let hint = format!("Alt+{}", choice.index + 1);
            let hint_width = crate::text_width(font, &hint, small_size).ceil() as i32;
            let widest = sheet.text[choice.label.clone()]
                .iter()
                .map(|placed| {
                    crate::text_width(font, placed.line.text.trim_end(), choice_label_size).ceil()
                        as i32
                })
                .max()
                .unwrap_or(0);
            if text_x + widest + 24 + hint_width < area.x + area.width - 12 {
                crate::draw_text_clipped(
                    canvas,
                    font,
                    area.x + area.width - 12 - hint_width,
                    area.y + CHOICE_PADDING + metric(15),
                    &hint,
                    small_size,
                    sheet_faint,
                    clip_top,
                    clip_bottom,
                );
            }
        }
    }
    if sheet.scrolls() {
        crate::draw_scrollbar(canvas, sheet.scrollbar());
    }

    let button = |canvas: &mut Canvas<'_>, area: Area, label: &str, primary: bool, on: bool| {
        // The main button stands out even before it can act, so it reads as
        // waiting for an answer rather than as broken.
        let ink = match (primary, on) {
            (_, true) => sheet_text,
            (true, false) => theme.color(palette.primary_inactive_label),
            (false, false) => sheet_faint,
        };
        skins::on(canvas).button(
            area,
            &looks::questions::button(primary, on),
            State::REST.disabled(!on),
        );
        crate::draw_centered_text(
            canvas,
            font,
            area.x + area.width / 2,
            area.y + area.height / 2 + metric(5),
            label,
            button_size,
            ink,
        );
    };
    let enabled = look.ready && look.takes_answers;
    button(
        canvas,
        sheet.send,
        if panel.inactive_recovery {
            panel_text("question.discard")
        } else {
            send_label(panel)
        },
        true,
        (panel.inactive_recovery && look.ready)
            || enabled
                && (panel.card.wishlist.is_some()
                    || panel.answers[panel.page].given()
                    || panel.all_given()),
    );
    if !panel.inactive_recovery {
        button(
            canvas,
            sheet.decline,
            panel_text("question.decline"),
            false,
            enabled,
        );
    }
    if enabled {
        for control in [QuestionControl::Send, QuestionControl::Decline] {
            if lit(control) {
                let area = if control == QuestionControl::Send {
                    sheet.send
                } else {
                    sheet.decline
                };
                crate::tint_rounded_area(canvas, area, shape.button, area);
            }
        }
    }
    // Opening the entry is reading it, which a card that no longer takes
    // an answer still allows.
    if let Some(area) = sheet.wishlist {
        button(canvas, area, open_wishlist_label(), false, look.ready);
        if lit(QuestionControl::OpenWishlist) {
            crate::tint_rounded_area(canvas, area, shape.button, area);
        }
    }
    draw_text(
        canvas,
        font,
        sheet.status.x,
        sheet.status.y + sheet.status.height / 2 + metric(5),
        &fit_text_prefix(font, look.status, sheet.status.width, small_size),
        small_size,
        if look.failed {
            theme.color(palette.sheet_failure)
        } else {
            sheet_muted
        },
    );
}

/// What the keyboard does on the shown question, the keys that pick one of
/// its choices first while none is picked.
fn sheet_hint(panel: &QuestionPanel) -> String {
    let keys = panel_text(sheet_hint_key(panel));
    let choices = panel.card.questions[panel.page].options.len().min(9);
    if panel.card.wishlist.is_some() || choices == 0 || panel.answers[panel.page].choice.is_some() {
        return keys.to_owned();
    }
    let picks = if choices == 1 {
        "Alt+1".to_owned()
    } else {
        format!("Alt+1–{choices}")
    };
    panel_format("question.hint_pick", &[("keys", &picks), ("rest", keys)])
}

fn sheet_hint_key(panel: &QuestionPanel) -> &'static str {
    if panel.card.wishlist.is_some() {
        "question.hint_accept"
    } else if panel.all_given() || panel.answers.len() == 1 {
        "question.hint_send"
    } else if panel.answers[panel.page].given() {
        "question.hint_next"
    } else {
        "question.hint_tabs"
    }
}

pub(crate) struct QuestionFieldView<'a> {
    pub(crate) draft: &'a Chat,
    pub(crate) placeholder: &'static str,
    pub(crate) dock: i32,
}

impl Mutator {
    fn question_footer(&self) -> QuestionFooter {
        self.question_footer_in(&self.conversation_geometry())
    }

    fn question_footer_in(&self, measured: &ConversationGeometry) -> QuestionFooter {
        let cards = self
            .active_entry()
            .map_or(&[][..], |e| e.shared.questions.as_slice());
        let first = self
            .active_entry()
            .filter(|e| e.identity() == self.question_footer_scroll.chat)
            .map_or(0, |_| self.question_footer_scroll.first);
        let mut footer = QuestionFooter::below(
            measured.header.bottom,
            cards,
            (self.sidebar_width, self.width as i32),
            self.question_band(measured),
            first,
        );
        if measured.viewport.is_some_and(|layout| layout.extra > 0) {
            footer.area.width = (self.width as i32 - self.sidebar_width - 44).max(1);
        }
        let chat = self.active_entry().map(|entry| entry.identity());
        footer.add_recoveries(
            self.question_panels
                .iter()
                .enumerate()
                .filter(|(_, panel)| {
                    Some(panel.chat.as_str()) == chat
                        && panel.inactive_recovery
                        && panel.has_recovery_content()
                })
                .map(|(index, panel)| (index, panel.card.questions[panel.page].text.clone()))
                .collect(),
        );
        footer
    }

    fn question_band(&self, measured: &ConversationGeometry) -> (i32, i32) {
        let (height, top, mixed, rows) = (
            self.height as i32,
            measured.top,
            measured.mixed,
            measured.field_rows,
        );
        measured.viewport.map_or_else(
            || transcript_band(height, top, mixed, rows),
            |layout| layout.band(height, top, mixed, rows),
        )
    }

    pub(super) fn question_sheet(&self) -> Option<Rc<QuestionSheet>> {
        self.active_question_panel()?;
        let _appearance = self.card_appearance();
        self.question_sheet_in(&self.conversation_geometry())
    }

    pub(super) fn question_sheet_in(
        &self,
        measured: &ConversationGeometry,
    ) -> Option<Rc<QuestionSheet>> {
        let panel = self.active_question_panel()?;
        let _appearance = self.card_appearance();
        let band = self.question_band(measured);
        let preferences = seeddesk_ui::appearance::current().preferences;
        let key = format!(
            "{}:{}:{}:{}:{}:{}:{:?}:{}:{}:{:?}:{:?}:{:?}:{}:{}:{}:{}",
            panel.chat,
            panel.card.key,
            panel.page,
            panel.scroll,
            self.sidebar_width,
            self.width,
            band,
            panel.notes.len(),
            panel.card.questions[panel.page].options.len(),
            seeddesk_ui::appearance::interface_font(),
            seeddesk_ui::appearance::monospace_font(),
            preferences.text_size,
            preferences.theme.as_str(),
            panel.recovery_id,
            panel.inactive_recovery,
            panel.opens_wishlist,
        );
        if let Some((cached, sheet)) = self.question_sheet_cache.borrow().as_ref() {
            if *cached == key {
                return Some(Rc::clone(sheet));
            }
        }
        let sheet = Rc::new(QuestionSheet::new(
            &self.font,
            panel,
            self.sidebar_width,
            self.width as i32,
            band,
        ));
        *self.question_sheet_cache.borrow_mut() = Some((key, Rc::clone(&sheet)));
        Some(sheet)
    }

    fn question_dock_height(&self, measured: &ConversationGeometry) -> i32 {
        match self.question_sheet_in(measured) {
            Some(sheet) => sheet.dock_height(),
            None => self.question_footer_in(measured).area.height,
        }
    }

    /// Only the transcript gives up space; the draft and model handover stay put.
    pub(super) fn question_transcript_height(&self) -> i32 {
        self.question_transcript_height_in(&self.conversation_geometry())
    }

    pub(super) fn question_transcript_height_in(&self, measured: &ConversationGeometry) -> i32 {
        if let Some(layout) = measured.viewport.filter(|layout| layout.plain) {
            return self.height as i32 + layout.extra - layout.viewport.y;
        }
        self.height as i32 - self.question_dock_height(measured)
    }

    pub(crate) fn question_field_view(&self) -> Option<QuestionFieldView<'_>> {
        let panel = self.active_question_panel()?;
        Some(QuestionFieldView {
            draft: panel.field(),
            placeholder: question_field_placeholder(panel),
            dock: self.question_dock_height(&self.conversation_geometry()),
        })
    }

    pub(super) fn question_footer_at(&self, position: (f64, f64)) -> bool {
        self.questions_visible()
            && self.active_question_panel().is_none()
            && self
                .question_screen_area(self.question_footer().area)
                .contains(position.0, position.1)
    }

    pub(super) fn question_sheet_at(&self, position: (f64, f64)) -> bool {
        self.question_sheet().is_some_and(|sheet| {
            self.question_screen_area(sheet.area)
                .contains(position.0, position.1)
        })
    }

    pub(super) fn scroll_question_footer(&mut self, rows: i32) {
        let footer = self.question_footer();
        let Some(entry) = self.active_entry() else {
            return;
        };
        self.question_footer_scroll = QuestionFooterScroll {
            chat: entry.identity().to_owned(),
            first: footer
                .first
                .saturating_add_signed(rows as isize)
                .min(footer.len().saturating_sub(footer.capacity)),
        };
        self.prepare_question_frame();
        self.frames.invalidate();
    }

    fn render_question_footer(&self, canvas: &mut Canvas<'_>) {
        let Some(entry) = self.active_entry() else {
            return;
        };
        self.question_footer().render(
            canvas,
            &self.font,
            &entry.shared.questions,
            self.question_presentation.ready,
            self.hovered_question_control(),
        );
    }

    /// The question control drawn lit, read from the hover marks so that the
    /// look and the decision to repaint it always come from the same place.
    fn hovered_question_control(&self) -> Option<QuestionControl> {
        match self.hovered.button {
            Some(ClickTarget::Question(control)) => Some(control),
            _ => self.hovered.question_choice.map(QuestionControl::Choice),
        }
    }

    pub(super) fn prepare_question_frame(&mut self) {
        if self.active_question_panel().is_none() {
            *self.question_sheet_cache.borrow_mut() = None;
        }
        let now = self.begin_question_moved_observation();
        // The moved-control guard, the footer and the sheet are all measured
        // from where the open chat's plan card ends, so they build it once.
        let card = self.hold_plan_card();
        self.observe_held_question_moved_controls(now);
        let key = self.questions_visible().then(|| {
            let entry = self.active_entry().unwrap();
            if let Some(sheet) = self.question_sheet() {
                // New arrivals must not disturb the card being answered.
                let panel = self.active_question_panel().unwrap();
                format!(
                    "{}:{}:{}:{}:{}:{:?}",
                    entry.identity(),
                    panel.card.key,
                    panel.recovery_id,
                    panel.inactive_recovery,
                    panel.page,
                    sheet.area,
                )
            } else {
                let footer = self.question_footer();
                let questions = footer
                    .pending
                    .iter()
                    .map(|&(card, page)| (card, entry.shared.questions[card].key.as_str(), page))
                    .collect::<Vec<_>>();
                format!(
                    "{}:{questions:?}:{}:{:?}:{:?}",
                    entry.identity(),
                    footer.first,
                    footer.area,
                    footer.recoveries,
                )
            }
        });
        drop(card);
        self.end_moved_question_drag(now);
        self.question_presentation.observe(key);
        self.report_observed_questions();
    }

    /// Keeps the answer on a dismissed card `key` for `chat` (`why`) instead of reclaiming the
    /// field from current typing; attach owned UI provenance only after the reply failure path
    /// records canonical text.
    pub(super) fn retain_owned_question_error(
        &mut self,
        chat: &str,
        key: &str,
        message: seeddesk_locale::messages::OwnedMessage,
    ) {
        match Notice::owned(message) {
            Ok(error) => {
                for panel in &mut self.question_panels {
                    if panel.chat == chat && panel.card.key == key {
                        panel.error = Some(error.clone());
                    }
                }
            }
            Err(error) => self.set_raw_notice(error),
        }
    }

    pub(super) fn question_reply_not_taken(&mut self, chat: &str, key: &str, why: &str) {
        let mut put_away = false;
        let mut opened = false;
        for panel in &mut self.question_panels {
            if panel.reply_not_taken(chat, key, why) {
                opened = true;
                put_away |= !panel.shown;
            }
        }
        // A wishlist card is also answered from the entry, where no card was
        // opened to say so: the failure is the chat's to show.
        if !opened {
            put_away |= self.chats.iter().any(|entry| {
                entry.identity() == chat
                    && entry
                        .shared
                        .questions
                        .iter()
                        .any(|card| card.key == key && card.wishlist.is_some())
            });
        }
        if put_away {
            if let Some(index) = self.chats.iter().position(|entry| entry.identity() == chat) {
                self.report_chat_failure(
                    index,
                    format!(
                        "{why} Open the question under the conversation to send your answer again."
                    ),
                );
            }
        }
        self.frames.invalidate();
    }

    /// Reconciles open cards with chat questions: answered cards close (even from other windows);
    /// unanswered closed cards stay open if shown so typed text is not lost unread, or are
    /// forgotten if hidden.
    pub(super) fn reconcile_question_panel(&mut self) {
        let panels = std::mem::take(&mut self.question_panels);
        let mut kept = Vec::with_capacity(panels.len());
        let mut closed = false;
        for mut panel in panels {
            let current = self
                .chats
                .iter()
                .find(|e| e.identity() == panel.chat)
                .and_then(|e| e.shared.questions.iter().find(|c| c.key == panel.card.key));
            let matched = current.filter(|card| panel.same_binding(card));
            let accepted = matched.is_some_and(|card| {
                (panel.submitted || panel.recovery_unconfirmed)
                    && card
                        .reply
                        .as_ref()
                        .is_some_and(|reply| panel.replies().is_ok_and(|written| &written == reply))
            });
            let pending = matched.is_some_and(|card| card.state == QuestionState::Pending);
            let answered = matched.is_some_and(|card| card.reply.is_some());
            if !accepted {
                if matched.is_none() && panel.has_recovery_content() {
                    panel.inactive_recovery = true;
                    panel.error = Some(crate::ui::view::panels_localization::notice(
                        "question.error.unavailable",
                        &[],
                        None,
                    ));
                }
                panel.reconcile(current);
            }
            if !accepted
                && (panel.has_recovery_content()
                    || pending
                    || (current.is_some() && panel.shown && !panel.submitted && !answered))
            {
                kept.push(panel);
            } else {
                closed |= panel.shown;
            }
        }
        self.question_panels = kept;
        if closed {
            self.restart_caret();
            self.frames.invalidate();
        }
        self.prepare_question_frame();
    }

    /// Reports this window's polled question snapshot: host writes cards to disk before polling
    /// delivers them and opening latches the visible card, so checks must wait on this signal
    /// rather than the file.
    fn report_observed_questions(&mut self) {
        let card = self.hold_plan_card();
        let summary = self.active_entry().map(|entry| {
            let cards = &entry.shared.questions;
            let footer = self
                .question_footer()
                .controls(cards)
                .into_iter()
                .find_map(|(control, area, _)| match control {
                    QuestionControl::Open(card, page) => Some(format!(
                        "{card}:{page}@{},{}",
                        area.x + area.width / 2,
                        area.y + area.height / 2
                    )),
                    _ => None,
                })
                .unwrap_or_else(|| "none".into());
            let panel = self
                .question_sheet()
                .map_or_else(|| "none".to_owned(), |sheet| {
                    format!("{},{}", sheet.area.x, sheet.area.y)
                });
            format!(
                "mutator_questions_observed cards={} pending={} newest={} footer={footer} panel={panel}\n",
                cards.len(),
                cards
                    .iter()
                    .filter(|c| c.state == QuestionState::Pending)
                    .count(),
                cards.last().map_or("-", |c| c.key.as_str()),
            )
        });
        // The worktree link is located under the same card, and reported the
        // same way, the once it moved.
        let link = self.worktree_link_report();
        drop(card);
        if self.questions_observed != summary {
            if let Some(line) = summary.clone() {
                let _ = crate::diagnostic_line(line);
            }
            self.questions_observed = summary;
        }
        self.record_worktree_link(link, |line| {
            let _ = crate::diagnostic_line(line);
        });
    }

    pub(super) fn advance_question_presentation(&mut self) {
        if self
            .question_moved
            .get_mut()
            .expire(seeddesk_core::clock::behaviour())
        {
            self.frames.invalidate();
        }
        if self
            .question_presentation
            .advance(seeddesk_core::clock::behaviour())
        {
            self.frames.invalidate();
        }
    }
    /// Complete the existing presentation transition after a real harness
    /// draw. Tests use the same barrier without depending on wall-clock time.
    #[cfg(test)]
    pub(crate) fn settle_question_presentation(&mut self) {
        let presented = self
            .question_presentation
            .presented
            .expect("question UI was presented");
        self.question_presentation
            .advance(seeddesk_core::clock::behaviour().max(presented + Duration::from_millis(500)));
        self.advance_question_presentation();
    }

    pub(super) fn questions_visible(&self) -> bool {
        self.active_chat.is_some()
            && !self.content_panel_open()
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && self.chat_menu.is_none()
            && self.active_picture_menu().is_none()
            && self.active_handover_menu().is_none()
            && self.active_usage_menu().is_none()
            && self.active_account_menu().is_none()
            && !self.changed_files_open()
            && !self.plan_view_open()
            && self.active_flake_gate().is_none()
            && !self.picture_viewer_open()
            && !self.window_control_panel_is_open()
            && self.active_pending_diagnostic().is_none()
            && self.active_pending_prepared_chat().is_none()
            && self.active_pending_soak().is_none()
    }

    pub(super) fn active_question_panel(&self) -> Option<&QuestionPanel> {
        if !self.questions_visible() || self.multi_selection_shown() {
            return None;
        }
        let chat = self.active_entry()?.identity();
        self.question_panels
            .iter()
            .find(|panel| panel.shown && panel.chat == chat)
    }

    pub(super) fn active_question_panel_mut(&mut self) -> Option<&mut QuestionPanel> {
        self.active_question_panel()?;
        let chat = self.active_entry()?.identity().to_owned();
        self.question_panels
            .iter_mut()
            .find(|panel| panel.shown && panel.chat == chat)
    }

    #[cfg(test)]
    pub(super) fn shown_question_panel(&self) -> Option<&QuestionPanel> {
        self.question_panels.iter().find(|panel| panel.shown)
    }

    pub(super) fn question_takes_answers(&self) -> bool {
        let Some(panel) = self.active_question_panel() else {
            return false;
        };
        !panel.submitted
            && !panel.inactive_recovery
            && self.active_entry().is_some_and(|entry| {
                matches!(entry.shared.liveness, SharedLiveness::Live { .. })
                    && entry
                        .shared
                        .questions
                        .iter()
                        .any(|c| c.key == panel.card.key && c.state == QuestionState::Pending)
            })
    }

    pub(super) fn question_target(&self, position: (f64, f64)) -> Option<ClickTarget> {
        if !self.questions_visible() {
            return None;
        }
        self.question_target_in(position, &self.conversation_geometry())
    }

    pub(super) fn question_target_in(
        &self,
        position: (f64, f64),
        measured: &ConversationGeometry,
    ) -> Option<ClickTarget> {
        if !self.questions_visible() {
            return None;
        }
        let position = self.question_logical_position_in(position, measured.viewport);
        let Some(sheet) = self.question_sheet_in(measured) else {
            if self.multi_selection_shown() {
                return None;
            }
            let footer = self.question_footer_in(measured);
            if !footer.area.contains(position.0, position.1) {
                return None;
            }
            let control = footer
                .controls(&self.active_entry()?.shared.questions)
                .into_iter()
                .find(|(_, area, _)| area.contains(position.0, position.1))
                .map_or(QuestionControl::Inert, |(control, _, _)| control);
            return Some(ClickTarget::Question(if self.question_presentation.ready {
                control
            } else {
                QuestionControl::Inert
            }));
        };
        if !sheet.area.contains(position.0, position.1) {
            return None;
        }
        if !self.question_presentation.ready {
            return Some(ClickTarget::Question(QuestionControl::Inert));
        }
        // The body's scrollbar stands over its rows' right edge, so it is
        // asked before the choice or text a press there would otherwise take.
        if sheet.scrolls() && sheet.scrollbar().press(position).is_some() {
            return Some(ClickTarget::Scrollbar(ScrollBand::QuestionSheet));
        }
        if let Some(link) = sheet.link_at(&self.font, position) {
            return Some(ClickTarget::TranscriptLink(link.kind));
        }
        let control = sheet.control_at(position);
        if matches!(
            control,
            QuestionControl::Choice(_) | QuestionControl::Send | QuestionControl::Decline
        ) && !self.question_takes_answers()
        {
            return Some(ClickTarget::Question(QuestionControl::Inert));
        }
        Some(ClickTarget::Question(control))
    }

    pub(super) fn question_link_at(&self, position: (f64, f64)) -> Option<crate::markdown::Link> {
        if !self.question_presentation.ready {
            return None;
        }
        self.question_sheet()?
            .link_at(&self.font, self.question_logical_position(position))
    }

    pub(super) fn question_geometry(
        &self,
        control: QuestionControl,
    ) -> (String, &'static str, Area) {
        if matches!(
            control,
            QuestionControl::Open(..)
                | QuestionControl::OpenRecovery(_)
                | QuestionControl::MoreUnanswered
                | QuestionControl::FewerUnanswered
        ) {
            if let Some(entry) = self.active_entry() {
                if let Some((_, area, label)) = self
                    .question_footer()
                    .controls(&entry.shared.questions)
                    .into_iter()
                    .find(|(target, _, _)| *target == control)
                {
                    return (label, "button", self.question_screen_area(area));
                }
            }
        }
        let Some(sheet) = self.question_sheet() else {
            return (
                panel_text("question.unanswered_plural").into(),
                "panel",
                self.question_footer().area,
            );
        };
        if control == QuestionControl::Field {
            return (
                panel_text("question.answer_field").into(),
                "text_field",
                message_field_area(
                    self.sidebar_width,
                    self.width as i32,
                    self.height as i32,
                    self.field_rows(),
                ),
            );
        }
        if let Some((_, area, label)) = sheet
            .controls()
            .into_iter()
            .find(|(candidate, _, _)| *candidate == control)
        {
            return (label, "button", self.question_screen_area(area));
        }
        (
            panel_text("question.agent_question").into(),
            "panel",
            self.question_screen_area(sheet.area),
        )
    }

    pub(super) fn act_on_question(&mut self, control: QuestionControl) {
        if !self.questions_visible() || !self.question_presentation.ready {
            return;
        }
        match control {
            QuestionControl::Open(card, page) => self.open_question(card, page),
            QuestionControl::OpenRecovery(index) => {
                let Some(chat) = self.active_entry().map(|entry| entry.identity().to_owned())
                else {
                    return;
                };
                if !self
                    .question_panels
                    .get(index)
                    .is_some_and(|panel| panel.chat == chat && panel.inactive_recovery)
                {
                    return;
                }
                for (position, panel) in self.question_panels.iter_mut().enumerate() {
                    if panel.chat == chat {
                        panel.shown = position == index;
                    }
                }
                self.question_sheet_cache.borrow_mut().take();
                self.prepare_question_frame();
                self.restart_caret();
            }
            QuestionControl::DiscardRecovery => {
                let key = self
                    .active_question_panel()
                    .filter(|panel| panel.inactive_recovery)
                    .map(QuestionPanel::recovery_key);
                if let Some(key) = key {
                    self.question_panels
                        .retain(|panel| panel.recovery_key() != key);
                }
                self.question_sheet_cache.borrow_mut().take();
                self.prepare_question_frame();
            }
            QuestionControl::MoreUnanswered | QuestionControl::FewerUnanswered => {
                let step = self.question_footer().capacity as i32;
                self.scroll_question_footer(if control == QuestionControl::MoreUnanswered {
                    step
                } else {
                    -step
                });
            }
            QuestionControl::Close => self.close_question(),
            QuestionControl::Page(page) => self.show_question_page(page),
            QuestionControl::Choice(choice) if self.question_takes_answers() => {
                self.pick_question_choice(choice);
            }
            QuestionControl::Send if self.question_takes_answers() => {
                self.send_question_answers(false);
            }
            QuestionControl::Decline if self.question_takes_answers() => {
                self.reply_to_question(None);
            }
            QuestionControl::OpenWishlist => {
                if let Some(entry) = self
                    .active_question_panel()
                    .and_then(|panel| panel.card.wishlist.as_ref())
                    .map(|request| request.entry.clone())
                {
                    self.open_wishlist_entry(&entry);
                }
            }
            _ => {}
        }
        self.frames.invalidate();
    }

    fn open_question(&mut self, card: usize, page: usize) {
        self.reset_composition();
        let Some(entry) = self.active_entry() else {
            return;
        };
        let Some(card) = entry
            .shared
            .questions
            .get(card)
            .filter(|card| card.state == QuestionState::Pending && page < card.questions.len())
            .cloned()
        else {
            return;
        };
        let chat = entry.identity().to_owned();
        let agent = entry.chat.agent;
        for panel in &mut self.question_panels {
            if panel.chat == chat {
                panel.shown = false;
            }
        }
        if let Some(panel) = self
            .question_panels
            .iter_mut()
            .find(|panel| panel.chat == chat && panel.same_binding(&card))
        {
            panel.inactive_recovery = false;
            panel.error = panel.recovery_unconfirmed.then(|| {
                crate::ui::view::panels_localization::notice(
                    "question.error.unconfirmed",
                    &[],
                    None,
                )
            });
            panel.shown = true;
            panel.page = page;
            panel.scroll = 0;
            panel.selection = None;
        } else {
            let mut panel = QuestionPanel::new(chat, card, agent);
            panel.opens_wishlist = self.settings.maintainer_mode;
            panel.page = page;
            self.question_panels.push(panel);
        }
        // Whatever was selected in the transcript stays selected; the caret
        // goes to the answer.
        self.restart_caret();
        self.prepare_question_frame();
        self.frames.invalidate();
    }

    pub(super) fn close_question(&mut self) {
        self.reset_composition();
        let Some(panel) = self.active_question_panel_mut() else {
            return;
        };
        panel.shown = false;
        panel.error = None;
        panel.selection = None;
        self.reconcile_question_panel();
        self.restart_caret();
        self.frames.invalidate();
    }

    fn show_question_page(&mut self, page: usize) {
        let Some(panel) = self.active_question_panel_mut() else {
            return;
        };
        if page >= panel.answers.len() || page == panel.page {
            return;
        }
        panel.page = page;
        panel.scroll = 0;
        panel.error = None;
        panel.selection = None;
        self.restart_caret();
        self.prepare_question_frame();
        self.frames.invalidate();
    }

    fn step_question_page(&mut self, back: bool) {
        let Some(panel) = self.active_question_panel() else {
            return;
        };
        let count = panel.answers.len();
        if count < 2 {
            return;
        }
        let page = if back {
            (panel.page + count - 1) % count
        } else {
            (panel.page + 1) % count
        };
        self.show_question_page(page);
    }

    fn pick_question_choice(&mut self, choice: usize) {
        let Some(panel) = self.active_question_panel_mut() else {
            return;
        };
        if choice >= panel.card.questions[panel.page].options.len() {
            return;
        }
        let answer = &mut panel.answers[panel.page];
        answer.choice = (answer.choice != Some(choice)).then_some(choice);
        panel.error = None;
        self.restart_caret();
        self.frames.invalidate();
    }

    /// Begins text selection on the card without picking `choice` on press, because the same press
    /// may become a drag; `choice` is only picked on release if nothing was swept.
    pub(super) fn begin_question_text_selection(
        &mut self,
        position: (f64, f64),
        choice: Option<usize>,
    ) {
        let Some(sheet) = self.question_sheet() else {
            return;
        };
        let at = sheet.text_position_at(&self.font, position);
        // At most one selection stands at a time: the sweep takes it over
        // from the conversation and from the answer being written, whose
        // caret stays where it is.
        if let Some(index) = self.active_chat {
            self.chats[index].chat.selection = None;
            self.chats[index].chat.plan_selection = None;
        }
        let Some(panel) = self.active_question_panel_mut() else {
            return;
        };
        panel.field_mut().input.collapse_selection();
        panel.selection = at.map(LineSelection::begin);
        self.pointer_drag = Some(DragTarget::QuestionText(choice));
        self.frames.invalidate();
    }

    pub(super) fn drag_question_text_selection(&mut self, position: (f64, f64)) {
        let Some(at) = self
            .question_sheet()
            .and_then(|sheet| sheet.text_position_at(&self.font, position))
        else {
            return;
        };
        let Some(panel) = self.active_question_panel_mut() else {
            return;
        };
        if let Some(selection) = panel.selection.as_mut() {
            if selection.drag_to(at) {
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn end_question_text_selection(&mut self, choice: Option<usize>, released: bool) {
        let swept = self
            .active_question_panel()
            .and_then(|panel| panel.selection)
            .is_some_and(|selection| !selection.is_empty());
        if !swept {
            if let Some(panel) = self.active_question_panel_mut() {
                panel.selection = None;
            }
        }
        let Some(choice) = choice.filter(|_| released && !swept) else {
            return;
        };
        let still_over = self
            .pointer_position
            .and_then(|position| self.question_target(position))
            .is_some_and(|target| target == ClickTarget::Question(QuestionControl::Choice(choice)));
        if still_over {
            self.act_on_question(QuestionControl::Choice(choice));
        }
    }

    fn copy_question_text_selection(&mut self) {
        let Some(sheet) = self.question_sheet() else {
            return;
        };
        let Some(selection) = self
            .active_question_panel()
            .and_then(|panel| panel.selection)
        else {
            return;
        };
        match sheet.try_selected_text(selection, usize::MAX) {
            Ok(text) => {
                self.set_clipboard(text);
            }
            Err(error) => {
                if let Some(panel) = self.active_question_panel_mut() {
                    panel.error = Some(crate::ui::view::panels_localization::notice(
                        "question.error.copy",
                        &[],
                        Some(format!("{error:#}")),
                    ));
                }
                self.frames.invalidate();
            }
        }
    }

    /// What Enter and the card's main button do: go on to the next question
    /// still unanswered, or send the answers once every question has one.
    /// `now` sends whatever stands, as Ctrl+Enter does.
    fn send_question_answers(&mut self, now: bool) {
        let Some(panel) = self.active_question_panel() else {
            return;
        };
        // A wishlist card's main button is its Accept, whatever the field
        // holds: the card takes no written answer.
        if panel.card.wishlist.is_some() {
            self.reply_to_question(Some(vec![WISHLIST_ACCEPT.to_owned()]));
            return;
        }
        if !now && panel.answers[panel.page].given() && !panel.all_given() {
            if let Some(page) = panel.next_unanswered() {
                self.show_question_page(page);
                return;
            }
        }
        let Some(index) = self.active_chat else {
            return;
        };
        let identity = self.chats[index].identity().to_owned();
        let panel = self.active_question_panel().unwrap();
        let missing = panel.answers.iter().position(|answer| !answer.given());
        if let Some(page) = missing {
            let several = panel.answers.len() > 1;
            self.show_question_page(page);
            if let Some(panel) = self.active_question_panel_mut() {
                panel.error = Some(crate::ui::view::panels_localization::notice(
                    if several {
                        "question.error.no_answer"
                    } else {
                        "question.error.pick_first"
                    },
                    &[],
                    None,
                ));
            }
            self.frames.invalidate();
            return;
        }
        // A picture still being written into the chat's store is not there
        // for the asker to open yet.
        if self.pending_attachment_chats.contains(&identity) {
            if let Some(panel) = self.active_question_panel_mut() {
                panel.error = Some(crate::ui::view::panels_localization::notice(
                    "question.error.picture_pending",
                    &[],
                    None,
                ));
            }
            self.frames.invalidate();
            return;
        }
        match self.active_question_panel().unwrap().replies() {
            Ok(replies) => self.reply_to_question(Some(replies)),
            Err(error) => {
                self.active_question_panel_mut().unwrap().error =
                    Some((format!("{error:#}")).into());
                self.frames.invalidate();
            }
        }
    }

    /// Sends `answers` (or `None` to decline) to card `key` without opening it (used by wishlist
    /// requests), closing any already-open panel for that card.
    pub(super) fn answer_question_card(
        &mut self,
        chat: &str,
        key: &str,
        answers: Option<Vec<String>>,
    ) -> Result<()> {
        let index = self
            .chats
            .iter()
            .position(|entry| entry.identity() == chat)
            .context("the chat that asked is no longer in this window")?;
        let card = self.chats[index]
            .shared
            .questions
            .iter()
            .find(|card| card.key == key && card.state == QuestionState::Pending)
            .context("that request was already answered")?;
        if let Some(answers) = &answers {
            card.validate_reply(answers)?;
        }
        let command = ChatHostWireCommand::QuestionReply {
            key: key.to_owned(),
            answers,
        };
        self.note_person_wrote_to_chat(index);
        self.request_private_chat_host(index, command)?;
        for panel in &mut self.question_panels {
            if panel.chat == chat && panel.card.key == key {
                panel.submitted = true;
                panel.shown = false;
                panel.error = None;
            }
        }
        self.restart_caret();
        self.prepare_question_frame();
        Ok(())
    }

    fn reply_to_question(&mut self, answers: Option<Vec<String>>) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(panel) = self.active_question_panel_mut() else {
            return;
        };
        if let Some(answers) = &answers {
            if let Err(error) = panel.card.validate_reply(answers) {
                panel.error = Some((error.to_string()).into());
                self.frames.invalidate();
                return;
            }
        }
        let command = ChatHostWireCommand::QuestionReply {
            key: panel.card.key.clone(),
            answers,
        };
        panel.submitted = true;
        panel.error = None;
        // Answering a repair chat's question is writing to it.
        self.note_person_wrote_to_chat(index);
        match self.request_private_chat_host(index, command) {
            // Hides the card immediately on send so further typing goes to the chat draft instead
            // of a locked card, while keeping the panel's answer until the chat accepts it.
            Ok(_) => {
                if let Some(panel) = self.active_question_panel_mut() {
                    panel.shown = false;
                }
                self.restart_caret();
                self.prepare_question_frame();
            }
            Err(error) => {
                if let Some(panel) = self.active_question_panel_mut() {
                    panel.submitted = false;
                    panel.error = Some(crate::ui::view::panels_localization::notice(
                        "question.error.send",
                        &[],
                        Some(format!("{error:#}")),
                    ));
                }
            }
        }
        self.frames.invalidate();
    }

    pub(super) fn scroll_questions(&mut self, rows: i32) {
        self.scroll_question_sheet(rows.saturating_mul(metric(24)));
    }

    pub(super) fn scroll_question_sheet(&mut self, pixels: i32) {
        let Some(sheet) = self.question_sheet() else {
            return;
        };
        let most = (sheet.content - sheet.body.height).max(0);
        let Some(panel) = self.active_question_panel_mut() else {
            return;
        };
        let scrolled = sheet.scroll.saturating_add(pixels).clamp(0, most);
        if scrolled != panel.scroll {
            panel.scroll = scrolled;
            self.prepare_question_frame();
            self.frames.invalidate();
        }
    }

    pub(super) fn edit_answer(&mut self, edit: impl FnOnce(&mut Chat) -> Result<bool>) {
        if !self.question_takes_answers() {
            return;
        }
        let Some(panel) = self.active_question_panel_mut() else {
            return;
        };
        panel.field_mut().invalidate_draft_layout();
        match edit(panel.field_mut()) {
            Ok(_) => panel.error = None,
            Err(error) => {
                panel.error = Some(crate::ui::view::panels_localization::notice(
                    "question.error.edit",
                    &[],
                    Some(format!("{error:#}")),
                ));
            }
        }
        self.reveal_message_field_caret();
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn insert_question_text(&mut self, text: &str) {
        let text = sanitize_pasted_message(text);
        if text.is_empty() {
            return;
        }
        self.edit_answer(|chat| chat.input_history.try_paste(&mut chat.input, &text));
    }

    pub(super) fn handle_question_key(&mut self, event: KeyEvent) {
        let alt_shortcut = self.modifiers.alt && !self.modifiers.ctrl && !self.modifiers.logo;
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        let pages = self
            .active_question_panel()
            .map_or(0, |panel| panel.answers.len());
        match event.keysym {
            Keysym::Escape => self.close_question(),
            Keysym::Return | Keysym::KP_Enter if self.modifiers.shift => {
                self.edit_answer(|chat| chat.input_history.try_insert(&mut chat.input, '\n'));
            }
            Keysym::Return | Keysym::KP_Enter => {
                if self.question_takes_answers() {
                    self.send_question_answers(self.modifiers.ctrl);
                }
            }
            Keysym::F2 => self.begin_chat_rename(),
            Keysym::Tab | Keysym::ISO_Left_Tab if pages > 1 => self
                .step_question_page(self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab),
            Keysym::Up | Keysym::Down if alt_shortcut => {
                self.step_chat_selection(event.keysym == Keysym::Down)
            }
            Keysym::Up | Keysym::Down => {
                self.move_input_caret_by_line(event.keysym == Keysym::Up, self.modifiers.shift)
            }
            Keysym::Page_Up | Keysym::Page_Down => {
                let back = event.keysym == Keysym::Page_Up;
                if self.question_sheet().is_some_and(|sheet| sheet.scrolls()) {
                    self.scroll_questions(if back { -8 } else { 8 });
                } else {
                    let page = transcript_page(
                        self.question_transcript_height(),
                        self.transcript_top(),
                        self.active_chat_is_mixed(),
                        self.field_rows(),
                    );
                    self.scroll_transcript(if back { -page } else { page });
                }
            }
            Keysym::Home | Keysym::End => {
                let extend = self.modifiers.shift;
                let start = event.keysym == Keysym::Home;
                let whole_draft = self.modifiers.ctrl;
                let line = self.caret_line_bounds();
                if let Some(panel) = self.active_question_panel_mut() {
                    let draft = &mut panel.field_mut().input;
                    match (start, whole_draft) {
                        (true, true) => draft.move_to_start(extend),
                        (false, true) => draft.move_to_end(extend),
                        (true, false) => draft.place_caret_position(
                            seeddesk_ui::text_layout::Caret {
                                byte: line.start,
                                affinity: seeddesk_ui::text_layout::Affinity::Leading,
                            },
                            extend,
                        ),
                        (false, false) => draft.place_caret_position(
                            seeddesk_ui::text_layout::Caret {
                                byte: line.end,
                                affinity: seeddesk_ui::text_layout::Affinity::Trailing,
                            },
                            extend,
                        ),
                    }
                }
                self.restart_caret();
            }
            _ if alt_shortcut && (0x31..=0x39).contains(&event.keysym.raw()) => {
                let choice = (event.keysym.raw() - 0x31) as usize;
                if self.question_takes_answers() {
                    self.pick_question_choice(choice);
                }
            }
            _ if matches!(
                command,
                Some(TextFieldCommand::Edit(edit)) if edit.changes_text()
            ) =>
            {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                self.edit_answer(|chat| chat.input_history.try_apply(&mut chat.input, edit));
            }
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if let Some(panel) = self.active_question_panel_mut() {
                    panel.field_mut().input.apply(edit);
                }
                self.restart_caret();
            }
            _ if command == Some(TextFieldCommand::Copy) => {
                let answer_selected = self
                    .active_question_panel()
                    .is_some_and(|panel| panel.field().input.selection().is_some());
                let card_selected = self
                    .active_question_panel()
                    .and_then(|panel| panel.selection)
                    .is_some_and(|selection| !selection.is_empty());
                let transcript_selected = self
                    .worktree_path_selection
                    .is_some_and(|selection| !selection.is_empty())
                    || self.active_entry().is_some_and(|entry| {
                        entry
                            .chat
                            .selection
                            .or(entry.chat.plan_selection)
                            .is_some_and(|selection| !selection.is_empty())
                    });
                if answer_selected {
                    self.copy_answer_selection(false);
                } else if card_selected {
                    self.copy_question_text_selection();
                } else if transcript_selected {
                    self.copy_selection();
                }
            }
            _ if command == Some(TextFieldCommand::Cut) => self.copy_answer_selection(true),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_into_answer(),
            _ if command == Some(TextFieldCommand::Undo) => {
                self.edit_answer(|chat| chat.input_history.try_undo(&mut chat.input));
            }
            _ if command == Some(TextFieldCommand::Redo) => {
                self.edit_answer(|chat| chat.input_history.try_redo(&mut chat.input));
            }
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                self.edit_answer(|chat| {
                    let mut changed = false;
                    for character in text.chars().filter(|character| !character.is_control()) {
                        changed |= chat.input_history.try_insert(&mut chat.input, character)?;
                    }
                    Ok(changed)
                });
            }
            _ => {}
        }
        self.frames.invalidate();
    }

    /// Copy the answer field's selection to the clipboard, and take it out of
    /// the field as well when `cut`. A picture copied out is its path.
    fn copy_answer_selection(&mut self, cut: bool) {
        let Some(panel) = self.active_question_panel() else {
            return;
        };
        let field = panel.field();
        let Some(text) = field
            .input
            .selected_text()
            .map(|text| try_resolve_pictures_bounded(text, &field.pictures, usize::MAX))
        else {
            return;
        };
        let text = match text {
            Ok(text) => text,
            Err(error) => {
                if let Some(panel) = self.active_question_panel_mut() {
                    panel.error = Some(crate::ui::view::panels_localization::notice(
                        "question.error.copy",
                        &[],
                        Some(format!("{error:#}")),
                    ));
                }
                self.frames.invalidate();
                return;
            }
        };
        if !self.set_clipboard(text) {
            return;
        }
        if cut {
            self.edit_answer(|chat| chat.input_history.try_take_selection(&mut chat.input));
        }
    }

    /// The mark the open answer gives the next rich item written into it — a
    /// chat link dragged in, a widget pointed at — while a card stands open
    /// over the field; `Some(None)` once the answer has run out of marks.
    pub(super) fn next_answer_mark(&self) -> Option<Option<char>> {
        self.active_question_panel()
            .map(|panel| next_picture_mark(&panel.field().pictures))
    }

    pub(super) fn attach_to_answer(&mut self, item: DraftPicture) {
        let mark = item.mark;
        self.edit_answer(|chat| {
            let named = try_attachment_message_text(&chat.input, &mark.to_string())?;
            chat.pictures.try_reserve(1)?;
            anyhow::ensure!(
                chat.input_history.try_paste(&mut chat.input, &named)?,
                "the answer has no room for it"
            );
            chat.pictures.push(item);
            Ok(true)
        });
    }

    fn paste_into_answer(&mut self) {
        if !self.question_takes_answers() {
            return;
        }
        let Some(target) = self
            .active_question_panel()
            .map(QuestionPanel::paste_target)
        else {
            return;
        };
        self.paste_clipboard_to(Some(target));
    }

    /// Finish a paste into the open answer, as long as it is still the very
    /// question the paste was asked for.
    pub(super) fn apply_question_paste(
        &mut self,
        target: &str,
        content: io::Result<PastedContent>,
    ) {
        let Some(panel) = self
            .active_question_panel()
            .filter(|panel| panel.paste_target() == target)
        else {
            return;
        };
        let destination = QuestionAttachment {
            nonce: panel.nonce.clone(),
            card: panel.card.key.clone(),
            page: panel.page,
        };
        let chat = panel.chat.clone();
        match content {
            Ok(PastedContent::Text(text)) => self.insert_question_text(&text),
            Ok(PastedContent::Image { kind, bytes, drawn }) => {
                if self.question_takes_answers() {
                    self.deliver_attachment(&chat, kind, bytes, drawn, Some(destination));
                }
            }
            Err(error) => {
                if let Some(panel) = self.active_question_panel_mut() {
                    panel.error = Some(crate::ui::view::panels_localization::notice(
                        "question.error.clipboard",
                        &[],
                        Some(format!("{error:#}")),
                    ));
                }
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn question_attachment_destination(
        &self,
        identity: &str,
    ) -> Option<QuestionAttachment> {
        self.active_question_panel()
            .filter(|panel| panel.chat == identity)
            .map(|panel| QuestionAttachment {
                nonce: panel.nonce.clone(),
                card: panel.card.key.clone(),
                page: panel.page,
            })
    }

    pub(super) fn question_attachment_draft(
        &mut self,
        identity: &str,
        destination: &QuestionAttachment,
    ) -> Option<&mut Chat> {
        self.question_panels
            .iter_mut()
            .find(|panel| {
                panel.chat == identity
                    && panel.card.key == destination.card
                    && panel.nonce == destination.nonce
            })
            .and_then(|panel| panel.answers.get_mut(destination.page))
            .map(|answer| &mut answer.draft)
    }

    pub(super) fn question_answers_hold_attachment(
        &self,
        identity: &str,
        leaf: &str,
        path: &str,
    ) -> bool {
        self.question_panels
            .iter()
            .any(|panel| panel.holds_attachment(identity, leaf, path))
    }

    pub(super) fn retained_question_answer_bytes(&self) -> usize {
        self.question_panels.iter().fold(0usize, |bytes, panel| {
            bytes.saturating_add(panel.retained_bytes())
        })
    }

    pub(super) fn render_questions(&self, canvas: &mut Canvas<'_>) {
        if let Some(layout) = self.question_viewport().filter(|layout| layout.extra > 0) {
            canvas.clipped(layout.viewport, |canvas| {
                canvas.translated(layout.origin, |canvas| self.render_questions_body(canvas))
            });
            draw_scrollbar(canvas, layout.scrollbar);
        } else {
            self.render_questions_body(canvas);
        }
    }

    fn render_questions_body(&self, canvas: &mut Canvas<'_>) {
        if !self.questions_visible() {
            return;
        }
        let Some(sheet) = self.question_sheet() else {
            self.render_question_footer(canvas);
            return;
        };
        let panel = self.active_question_panel().unwrap();
        let current = self
            .active_entry()
            .and_then(|e| e.shared.questions.iter().find(|c| c.key == panel.card.key));
        let state = current.map_or(&QuestionState::Disconnected, |c| &c.state);
        let hint = sheet_hint(panel);
        let status = match (&panel.error, current) {
            (Some(error), _) => error.as_str(),
            (None, Some(card)) if panel.submitted && *state == QuestionState::Pending => {
                if card.origin.provider_owned() {
                    question_state_caption(&QuestionState::Sending)
                } else {
                    panel_text("question.sending")
                }
            }
            (None, Some(card))
                if *state == QuestionState::Pending && !card.routing.with_person() =>
            {
                question_card_caption(card)
            }
            (None, Some(_)) if *state == QuestionState::Pending => &hint,
            (None, Some(card)) => question_card_caption(card),
            (None, None) => question_state_caption(state),
        };
        render_question_sheet(
            canvas,
            &self.font,
            &sheet,
            panel,
            QuestionSheetLook {
                ready: self.question_presentation.ready,
                takes_answers: self.question_takes_answers(),
                hovered: self.hovered_question_control(),
                status,
                failed: panel.error.is_some(),
            },
        );
    }
}

fn question_footer_route_key(routing: &crate::questions::QuestionRouting) -> &'static str {
    let chat = routing.holder.as_deref().unwrap_or_default();
    if routing.addressed.as_deref() == Some(chat) {
        return "question.footer.addressed";
    }
    let parent = routing
        .escalations
        .iter()
        .map(|escalation| escalation.by.as_str())
        .chain(routing.holder.as_deref())
        .nth(usize::from(routing.addressed.is_some()));
    if parent == Some(chat) {
        "question.footer.parent"
    } else {
        "question.footer.ancestor"
    }
}

fn question_state_caption(state: &QuestionState) -> &'static str {
    panel_text(match state {
        QuestionState::Pending => "question.state.pending",
        QuestionState::Sending => "question.state.sending",
        QuestionState::Answered => "question.state.answered",
        QuestionState::Cancelled => "question.state.cancelled",
        QuestionState::Withdrawn => "question.state.withdrawn",
        QuestionState::Disconnected => "question.state.disconnected",
        QuestionState::Unconfirmed => "question.state.unconfirmed",
    })
}
fn question_card_caption(card: &QuestionCard) -> &'static str {
    if card.origin.provider_owned() {
        return question_state_caption(&card.state);
    }
    let key = if let Some(request) = &card.wishlist {
        match (&card.state, &request.outcome) {
            (QuestionState::Pending, _) => "question.wishlist.pending",
            (_, Some(crate::questions::WishlistOutcome::Adopted)) => "question.wishlist.adopted",
            (_, Some(crate::questions::WishlistOutcome::Refused { .. })) => {
                "question.wishlist.refused"
            }
            (QuestionState::Cancelled, _) => "question.wishlist.declined",
            (QuestionState::Answered | QuestionState::Sending, None) => {
                "question.wishlist.recording"
            }
            _ => "question.card.closed",
        }
    } else {
        match card.state {
            QuestionState::Pending if card.routing.with_person() => {
                return question_state_caption(&card.state)
            }
            QuestionState::Pending if card.routing.addressed.is_some() => "question.card.addressed",
            QuestionState::Pending => "question.card.parent",
            QuestionState::Answered if card.routing.answered_by.is_some() => {
                "question.card.agent_answered"
            }
            QuestionState::Answered | QuestionState::Sending | QuestionState::Unconfirmed => {
                "question.card.answered"
            }
            QuestionState::Cancelled => "question.card.cancelled",
            QuestionState::Withdrawn | QuestionState::Disconnected => "question.card.closed",
        }
    };
    panel_text(key)
}
#[cfg(test)]
impl super::headless::HeadlessMutator {
    pub(crate) fn present_questions(&mut self) {
        self.mutator.prepare_question_frame();
        self.draw();
        // Use the production presentation clock transition after an actual draw,
        // without spending half a second waiting for every handler combination.
        let presented = self
            .mutator
            .question_presentation
            .presented
            .expect("draw presents the card");
        self.advance(Duration::from_millis(500));
        self.mutator
            .question_presentation
            .advance(seeddesk_core::clock::behaviour().max(presented + Duration::from_millis(500)));
        self.mutator.advance_question_presentation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_attention_state;
    use crate::frontend::headless::{area_center, HeadlessMutator, RestoreAppearance};
    use crate::questions::{Question, QuestionOption, QuestionOrigin};
    use crate::tests_prelude::test_font;
    use crate::{content_top, handover_row_top, message_field_top, INPUT_MAX_ROWS};
    use crate::{ChatMessage, Speaker, MIN_SIDEBAR_WIDTH};

    fn card() -> QuestionCard {
        QuestionCard {
            key: uuid::Uuid::new_v4().to_string(),
            connection: "connection".into(),
            thread: "root".into(),
            turn: "turn".into(),
            item: "ask".into(),
            delegated: false,
            origin: QuestionOrigin::AsyncMessage,
            state: QuestionState::Pending,
            reply: None,
            replied_at_unix_ms: None,
            routing: Default::default(),
            wishlist: None,
            dependency_approval: None,
            questions: vec![Question {
                id: "q".into(),
                header: "Direction".into(),
                text: "Which direction?".into(),
                options: vec![QuestionOption {
                    label: "Left".into(),
                    description: "Keep it beside the list".into(),
                }],
            }],
        }
    }

    /// A choice is selectable text rather than a button, so crossing from
    /// one choice to the next must still owe a frame, and that frame must
    /// light the choice the pointer now rests on and no other.
    #[test]
    fn crossing_between_question_choices_repaints_the_lit_choice() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000141");
        let mut asked = card();
        asked.questions[0].options = ["Left", "Right"]
            .into_iter()
            .map(|label| QuestionOption {
                label: label.into(),
                description: "What this choice means for you".into(),
            })
            .collect();
        window.snapshot_questions(index, vec![asked]);
        window.click_question(QuestionControl::Open(0, 0));
        window.present_questions();
        window.draw();
        let theme = mutator_theme();
        let palette = &theme.palette().questions;
        let (hover, fill) = (
            theme.color(palette.choice_hover),
            theme.color(palette.choice_fill),
        );
        assert_ne!(hover, fill, "a lit choice must look different");
        let area = |window: &HeadlessMutator, choice: usize| {
            window
                .mutator
                .question_geometry(QuestionControl::Choice(choice))
                .2
        };
        let (first, second) = (area(&window, 0), area(&window, 1));
        let owes = |window: &HeadlessMutator| {
            window
                .mutator
                .frames
                .should_draw(!window.mutator.first_configure)
        };
        let lit = |window: &HeadlessMutator, area: Area| {
            let frame = window.window_frame();
            (
                frame.count_color(Some(area), hover, 0) > 0,
                frame.count_color(Some(area), fill, 0) > 0,
            )
        };

        window.point_at(area_center(first));
        window.draw();
        assert_eq!(lit(&window, first), (true, false));
        assert_eq!(lit(&window, second), (false, true));
        assert!(!owes(&window), "a drawn frame leaves nothing owed");

        window.point_at(area_center(second));
        assert!(owes(&window), "crossing to another choice owes a frame");
        window.draw();
        assert_eq!(lit(&window, first), (false, true));
        assert_eq!(lit(&window, second), (true, false));

        let gap_top = first.y + first.height;
        assert!(second.y - gap_top >= 2, "the choices stand apart");
        let gap = (
            f64::from(second.x) + f64::from(second.width) / 2.0,
            f64::from(gap_top + second.y) / 2.0,
        );
        assert!(!matches!(
            window.mutator.click_target(gap),
            Some(ClickTarget::Question(QuestionControl::Choice(_)))
        ));
        window.point_at(gap);
        assert!(owes(&window), "leaving every choice owes a frame");
        window.draw();
        assert_eq!(lit(&window, first), (false, true));
        assert_eq!(lit(&window, second), (false, true));
    }

    #[test]
    fn large_question_answers_reach_the_host_and_survive_durable_reload() {
        seeddesk_test_seal::seal_test!();
        let identity = "00000000000000000000000000000137";
        let (mut window, index) = window_with_a_draft(identity);
        let asked = card();
        window.snapshot_questions(index, vec![asked.clone()]);
        window.click_question(QuestionControl::Open(0, 0));
        let text = format!("{}END", "answer ".repeat(128 * 1024));
        window.mutator.insert_question_text(&text);
        assert_eq!(
            window
                .mutator
                .active_question_panel()
                .unwrap()
                .field()
                .input
                .text(),
            text
        );
        window.mutator.send_question_answers(false);
        let ChatHostWireCommand::QuestionReply {
            answers: Some(answers),
            ..
        } = sent_reply(&mut window)
        else {
            panic!("the host receives an answer");
        };
        assert_eq!(answers.as_slice(), std::slice::from_ref(&text));
        let mut saved = asked;
        saved.origin = QuestionOrigin::Mutator;
        saved.reply = Some(answers);
        saved.state = QuestionState::Answered;
        let mut book =
            crate::questions::QuestionBook::open(&window.mutator.chat_store, identity).unwrap();
        book.insert(saved).unwrap();
        drop(book);
        let reopened =
            crate::questions::QuestionBook::open(&window.mutator.chat_store, identity).unwrap();
        assert_eq!(
            reopened.cards[0].reply.as_ref().unwrap().as_slice(),
            std::slice::from_ref(&text)
        );
        assert_eq!(
            window
                .mutator
                .chat_store
                .read_question_cards(identity)
                .unwrap()[0]
                .reply
                .as_ref()
                .unwrap(),
            &[text]
        );
    }

    fn two_questions() -> QuestionCard {
        let mut asked = card();
        asked.questions.push(Question {
            id: "when".into(),
            header: "Timing".into(),
            text: "When should it happen?".into(),
            options: Vec::new(),
        });
        asked
    }

    fn agent() -> ChatAgent {
        ChatAgent::chosen(AgentModel::ALL[0])
    }

    fn answered_card(mut card: QuestionCard, reply: Vec<String>) -> QuestionCard {
        card.state = QuestionState::Answered;
        card.reply = Some(reply);
        card
    }

    fn synthetic_wishlist_card() -> QuestionCard {
        let mut wishlist = card();
        wishlist.wishlist = Some(crate::questions::WishlistRequest {
            entry: "a".repeat(32),
            title: "A useful improvement".into(),
            plan: "Build it".into(),
            requested_unix_ms: 1,
            outcome: None,
        });
        wishlist
    }

    #[track_caller]
    fn wishlist_button_area(window: &HeadlessMutator, action: crate::WishlistAction) -> Area {
        window
            .mutator
            .wishlist_layout()
            .unwrap()
            .buttons
            .iter()
            .find(|(offered, _, _)| *offered == action)
            .unwrap()
            .1
    }

    #[track_caller]
    fn assert_upper_focus_ring_reaches_all(
        window: &mut HeadlessMutator,
        wanted: &[ClickTarget],
        check_question_card_bounds: bool,
    ) {
        let mut seen = Vec::new();
        window.press_key(Keysym::F6, None);
        let count = window.mutator.ring_controls().len();
        assert!(count <= 128, "the fixture's focus traversal is bounded");
        for _ in 0..=count {
            if let Some(control) = window
                .mutator
                .key_ring
                .as_ref()
                .and_then(|ring| ring.control.as_ref())
            {
                if wanted.contains(&control.target) {
                    let layout = window.mutator.question_viewport().unwrap();
                    assert!(
                        layout.whole(control.area),
                        "{:?} at {:?} leaves {:?}",
                        control.target,
                        control.area,
                        layout.viewport
                    );
                    assert_eq!(
                        window
                            .mutator
                            .resolve_click_target(area_center(control.area)),
                        Some(control.target)
                    );
                    if check_question_card_bounds
                        && matches!(control.target, ClickTarget::Question(_))
                    {
                        let card = window
                            .mutator
                            .question_screen_area(window.mutator.question_sheet().unwrap().area);
                        assert!(
                            control.area.y >= card.y
                                && control.area.y + control.area.height <= card.y + card.height
                        );
                    }
                    seen.push(control.target);
                }
            }
            window.press_key(Keysym::Tab, None);
        }
        for target in wanted {
            assert!(seen.contains(target), "{target:?} was never focused");
        }
    }

    #[track_caller]
    fn window_with_a_draft(identity: &str) -> (HeadlessMutator, usize) {
        let (mut window, index) = HeadlessMutator::open_live_chat(identity);
        window.press_key(Keysym::a, Some("Unrelated chat draft"));
        (window, index)
    }

    #[track_caller]
    fn sent_reply(window: &mut HeadlessMutator) -> ChatHostWireCommand {
        window
            .host_request()
            .expect("the answer goes to the chat's host")
            .command
    }

    #[track_caller]
    fn on_card_line(window: &HeadlessMutator, line: usize, x: f64) -> (f64, f64) {
        let sheet = window.mutator.question_sheet().expect("a card stands open");
        let placed = &sheet.text[line];
        (
            f64::from(sheet.inner_x + placed.indent) + x,
            f64::from(sheet.line_top(placed) + placed.line.height / 2),
        )
    }

    #[test]
    fn a_question_chat_link_opens_its_chat_and_preserves_the_unfinished_answer() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000139");
        let linked_identity = "00000000000000000000000000000140";
        let linked = window.store_chat(linked_identity);
        let mut asked = card();
        asked.questions[0].text =
            format!("See [the related chat](chat:{linked_identity}) before choosing.");
        window.snapshot_questions(index, vec![asked]);
        window.click_question(QuestionControl::Open(0, 0));
        window.press_key(Keysym::a, Some("My unfinished answer"));
        window.present_questions();
        let sheet = window.mutator.question_sheet().unwrap();
        let (line, run) = sheet
            .question_lines
            .clone()
            .find_map(|index| {
                sheet.text[index]
                    .line
                    .runs
                    .iter()
                    .find(|run| run.link.is_some())
                    .map(|run| (index, run))
            })
            .expect("the question renders a chat link");
        let logical = on_card_line(&window, line, f64::from(run.x) + 2.0);
        let screen = window.mutator.question_screen_area(Area {
            x: logical.0 as i32,
            y: logical.1 as i32,
            width: 1,
            height: 1,
        });
        let point = (f64::from(screen.x), f64::from(screen.y));
        assert_eq!(
            window.mutator.click_target(point),
            Some(ClickTarget::TranscriptLink(markdown::LinkKind::Chat))
        );
        window.click(point);
        assert_eq!(window.mutator.active_chat, Some(linked));
        assert!(
            window.host_request().is_none(),
            "following a link sends no answer"
        );
        window.mutator.select_chat(index);
        let panel = window.mutator.active_question_panel().unwrap();
        assert_eq!(panel.field().input.text(), "My unfinished answer");
        assert_eq!(panel.answers[0].choice, None);
        assert_eq!(
            window.mutator.chats[index].chat.input.text(),
            "Unrelated chat draft"
        );
    }

    #[test]
    fn question_links_only_respond_on_visible_link_text_after_scrolling() {
        let font = test_font();
        let mut asked = card();
        asked.questions[0].text = format!(
            "{}\n\nSee [the related chat](chat:00000000000000000000000000000140).",
            "A question that goes on and on. ".repeat(100)
        );
        let mut panel = QuestionPanel::new("chat".into(), asked, agent());
        let band = transcript_band(800, content_top(), false, 1);
        let top = QuestionSheet::new(&font, &panel, DEFAULT_SIDEBAR_WIDTH, 1200, band);
        let index = top
            .question_lines
            .clone()
            .find(|&index| {
                top.text[index]
                    .line
                    .runs
                    .iter()
                    .any(|run| run.link.is_some())
            })
            .unwrap();
        let placed = &top.text[index];
        let run = placed
            .line
            .runs
            .iter()
            .find(|run| run.link.is_some())
            .unwrap();
        let x = f64::from(top.inner_x + placed.indent + run.x) + 2.0;
        let y = f64::from(top.line_top(placed) + placed.line.height / 2);
        assert!(top.link_at(&font, (x, y)).is_none(), "hidden text is inert");
        panel.scroll = top.content - top.body.height;
        let bottom = QuestionSheet::new(&font, &panel, DEFAULT_SIDEBAR_WIDTH, 1200, band);
        let placed = &bottom.text[index];
        let y = f64::from(bottom.line_top(placed) + placed.line.height / 2);
        assert_eq!(bottom.link_at(&font, (x, y)), run.link);
        assert!(
            bottom
                .link_at(&font, (f64::from(bottom.inner_x), y))
                .is_none(),
            "plain text beside a link is inert"
        );
        let past = f64::from(bottom.inner_x + placed.indent + run.x)
            + f64::from(crate::text_width(
                &font,
                &placed.line.text[run.range.clone()],
                placed.line.size,
            ))
            + 2.0;
        assert!(
            bottom.link_at(&font, (past, y)).is_none(),
            "a link ends with its glyphs"
        );
        assert!(bottom
            .link_at(&font, (x, f64::from(bottom.body.y - 1)))
            .is_none());
    }

    /// Previously, a question too long for its card drew a scrollbar the
    /// wheel moved, but a press on it reached only the card's text.
    #[test]
    fn a_long_questions_scrollbar_pages_and_carries_its_thumb() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft(&"b".repeat(32));
        let mut asked = card();
        asked.questions[0].text = "A question that goes on and on. ".repeat(200);
        window.snapshot_questions(index, vec![asked]);
        window.click_question(QuestionControl::Open(0, 0));
        window.present_questions();
        let sheet = window.mutator.question_sheet().expect("the card opened");
        assert!(sheet.scrolls());
        let most = sheet.content - sheet.body.height;
        let scroll =
            |window: &HeadlessMutator| window.mutator.active_question_panel().unwrap().scroll;
        assert_eq!(scroll(&window), 0);

        let bar = window
            .mutator
            .scrollbar(ScrollBand::QuestionSheet)
            .expect("a long question gives its card a scrollbar");
        let (start, span) = bar.thumb().expect("the question overflows its card");
        let column = f64::from(bar.x + scrollbar_width() / 2);
        let below_thumb = bar.track_top + start + span + (bar.track_height - start - span) / 2;
        assert_eq!(
            window
                .mutator
                .click_target((column, f64::from(below_thumb))),
            Some(ClickTarget::Scrollbar(ScrollBand::QuestionSheet))
        );
        window.click((column, f64::from(below_thumb)));
        assert_eq!(
            i64::from(scroll(&window)),
            bar.visible.min(i64::from(most)),
            "a press on the track below the thumb turns one cardful"
        );

        let bar = window.mutator.scrollbar(ScrollBand::QuestionSheet).unwrap();
        let (start, span) = bar.thumb().unwrap();
        window.sweep(
            (column, f64::from(bar.track_top + start + span / 2)),
            (column, f64::from(bar.track_top + bar.track_height + 40)),
        );
        assert_eq!(
            scroll(&window),
            most,
            "the thumb carried past its track's end reaches the question's end"
        );
        let bar = window.mutator.scrollbar(ScrollBand::QuestionSheet).unwrap();
        let (start, span) = bar.thumb().unwrap();
        window.sweep(
            (column, f64::from(bar.track_top + start + span / 2)),
            (column, f64::from(bar.track_top - 40)),
        );
        assert_eq!(scroll(&window), 0, "and carried back, its start");
        assert!(
            window.mutator.question_sheet().is_some(),
            "the card stays open"
        );
    }

    fn wishlist_card(window: &HeadlessMutator) -> (QuestionCard, String) {
        let entry = crate::harness_wishlist::WishlistStore::open(
            &window.mutator.chat_store.shared_state_directory,
        )
        .unwrap()
        .add(
            crate::harness_wishlist::Contributor::chat(&"c".repeat(32)),
            "Inspect fixture setup",
            "Setup failed silently.",
            "Report each setup step.",
            "The failing step is named.",
        )
        .unwrap();
        let card =
            QuestionCard::asked_for_wishlist_entry(&entry, "Build the outcome table.", 1).unwrap();
        (card, entry.id)
    }

    #[test]
    fn a_wishlist_card_takes_only_accept_or_decline() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft(&"a".repeat(32));
        window.turn_on_maintainer_mode();
        let (accepted, _) = wishlist_card(&window);
        let (declined, _) = wishlist_card(&window);
        window.snapshot_questions(index, vec![accepted.clone(), declined.clone()]);
        let rows = window
            .mutator
            .question_footer()
            .controls(&window.mutator.chats[index].shared.questions);
        assert!(
            rows[0]
                .2
                .starts_with("Asks to implement a wishlist entry: Inspect fixture setup"),
            "{rows:?}"
        );
        window.click_question(QuestionControl::Open(0, 0));
        let sheet = window.mutator.question_sheet().expect("the card opened");
        assert!(
            sheet.choices.is_empty(),
            "Accept is the card's button, not a choice"
        );
        assert!(sheet.wishlist.is_some());
        assert_eq!(
            sheet_title(window.mutator.active_question_panel().unwrap()),
            "The agent asks to implement a wishlist entry"
        );
        assert_eq!(
            send_label(window.mutator.active_question_panel().unwrap()),
            "Accept"
        );
        window.press_key(Keysym::w, Some("words of my own"));
        window.click_question(QuestionControl::Send);
        let ChatHostWireCommand::QuestionReply { key, answers } = sent_reply(&mut window) else {
            panic!("Accept sends the card's reply");
        };
        assert_eq!(key, accepted.key);
        assert_eq!(answers, Some(vec![WISHLIST_ACCEPT.to_owned()]));

        let answered = answered_card(accepted.clone(), vec![WISHLIST_ACCEPT.to_owned()]);
        window.snapshot_questions(index, vec![answered, declined.clone()]);
        window.click_question(QuestionControl::Open(1, 0));
        window.click_question(QuestionControl::Decline);
        let ChatHostWireCommand::QuestionReply { key, answers } = sent_reply(&mut window) else {
            panic!("Decline sends the card's refusal");
        };
        assert_eq!(key, declined.key);
        assert_eq!(answers, None);
    }

    #[test]
    fn a_wishlist_card_opens_its_entry_which_answers_the_same_card() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft(&"a".repeat(32));
        window.turn_on_maintainer_mode();
        let (card, entry) = wishlist_card(&window);
        window.snapshot_questions(index, vec![card.clone()]);
        window.click_question(QuestionControl::Open(0, 0));
        window.click_question(QuestionControl::OpenWishlist);
        window.run_until("the entry to be read", |window| {
            window
                .mutator
                .wishlist
                .as_ref()
                .and_then(crate::WishlistPanel::selected_entry)
                .is_some_and(|opened| opened.id == entry)
        });
        window.settle_filesystem();
        let panel = window.mutator.wishlist.as_ref().unwrap();
        assert_eq!(panel.requests.len(), 1);
        assert_eq!(panel.requests[0].key, card.key);
        assert_eq!(panel.requests[0].plan, "Build the outcome table.");
        let layout = window.mutator.wishlist_layout().unwrap();
        let labels = layout
            .buttons
            .iter()
            .map(|(action, _, label)| (*action, label.as_str()))
            .collect::<Vec<_>>();
        assert!(
            labels.contains(&(crate::WishlistAction::AcceptRequest(0), "Accept")),
            "{labels:?}"
        );
        assert!(
            labels.contains(&(crate::WishlistAction::DeclineRequest(0), "Decline")),
            "{labels:?}"
        );
        assert!(
            labels.iter().any(|(action, label)| *action
                == crate::WishlistAction::OpenRequestingChat(0)
                && label.contains("asks to implement this")),
            "{labels:?}"
        );
        window
            .mutator
            .act_on_wishlist(crate::WishlistAction::AcceptRequest(0));
        let ChatHostWireCommand::QuestionReply { key, answers } = sent_reply(&mut window) else {
            panic!("the wishlist's Accept sends the card's reply");
        };
        assert_eq!(key, card.key);
        assert_eq!(answers, Some(vec![WISHLIST_ACCEPT.to_owned()]));
    }

    #[test]
    fn minimum_question_actions_fit_both_faces_and_keep_their_rectangles_across_labels_and_notes() {
        use seeddesk_ui::appearance::{self, InterfaceFont, TextSize};
        let _restore = RestoreAppearance::capture();
        let original = appearance::current();
        let font = test_font();
        for face in [InterfaceFont::Sans, InterfaceFont::Serif] {
            for size in [TextSize::default(), TextSize::LARGEST] {
                let mut snapshot = original.clone();
                snapshot.preferences.interface_font = face;
                snapshot.preferences.text_size = size;
                appearance::adopt(snapshot);
                let wishlist = synthetic_wishlist_card();
                for asked in [two_questions(), wishlist] {
                    let mut panel = QuestionPanel::new("layout".into(), asked, agent());
                    for mixed in [false, true] {
                        let top = header_height(280, 640);
                        let viewport = QuestionViewport::new(
                            (280, 640, 480, top),
                            mixed,
                            question_minimum_height(&font, Some(&panel), 280, 640),
                            0,
                            crate::message_field_room(280, 640, 480, mixed),
                        );
                        for band in [viewport.band(480, top, mixed, 1), (top, top + 600)] {
                            let before = QuestionSheet::new(&font, &panel, 280, 640, band);
                            let chrome = |sheet: &QuestionSheet| {
                                (
                                    sheet.area,
                                    sheet.body,
                                    sheet.close,
                                    sheet.send,
                                    sheet.decline,
                                    sheet.wishlist,
                                )
                            };
                            let expected = chrome(&before);
                            let mut buttons = vec![before.close, before.send, before.decline];
                            buttons.extend(before.wishlist);
                            for (index, area) in buttons.iter().enumerate() {
                                assert!(
                                    area.x >= before.area.x
                                        && area.x + area.width <= before.area.x + before.area.width
                                );
                                assert!(
                                    area.y >= before.area.y
                                        && area.y + area.height
                                            <= before.area.y + before.area.height
                                );
                                for other in buttons.iter().skip(index + 1) {
                                    assert!(area.x + area.width <= other.x || other.x + other.width <= area.x
                                        || area.y + area.height <= other.y || other.y + other.height <= area.y,
                                        "{face:?} {size:?} mixed={mixed}: {area:?} overlaps {other:?}");
                                }
                            }
                            let label_before = send_label(&panel);
                            panel.answers[0].choice = Some(0);
                            if panel.card.wishlist.is_none() && panel.answers.len() > 1 {
                                assert_ne!(send_label(&panel), label_before);
                            }
                            assert_eq!(
                                chrome(&QuestionSheet::new(&font, &panel, 280, 640, band)),
                                expected
                            );
                            panel.error =
                                Some(Notice::raw("The answer could not be sent".to_owned()));
                            assert_eq!(
                                chrome(&QuestionSheet::new(&font, &panel, 280, 640, band)),
                                expected
                            );
                            panel
                                .notes
                                .push("The coordinator recommends this direction. ".repeat(8));
                            assert_eq!(
                                chrome(&QuestionSheet::new(&font, &panel, 280, 640, band)),
                                expected
                            );
                            panel.answers[0].choice = None;
                            panel.error = None;
                            panel.notes.clear();
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn minimum_wishlist_cards_route_real_open_decline_accept_and_former_overlap_presses() {
        use seeddesk_ui::appearance::{self, InterfaceFont, TextSize};
        seeddesk_test_seal::seal_test!();
        let _restore = RestoreAppearance::capture();
        let original = appearance::current();
        for face in [InterfaceFont::Sans, InterfaceFont::Serif] {
            for size in [TextSize::default(), TextSize::LARGEST] {
                let mut snapshot = original.clone();
                snapshot.preferences.interface_font = face;
                snapshot.preferences.text_size = size;
                appearance::adopt(snapshot);
                for action in 0..4 {
                    let (mut window, index) = window_with_a_draft(&"b".repeat(32));
                    window.turn_on_maintainer_mode();
                    let (asked, entry) = wishlist_card(&window);
                    window.snapshot_questions(index, vec![asked.clone()]);
                    window.mutator.preferred_sidebar_width = 280;
                    window.resize(640, 480);
                    window.mutator.open_question(0, 0);
                    let control = match action {
                        0 => QuestionControl::OpenWishlist,
                        2 => QuestionControl::Send,
                        _ => QuestionControl::Decline,
                    };
                    window
                        .mutator
                        .reveal_question_upper_target(ClickTarget::Question(control));
                    window.present_questions();
                    let area = window.mutator.question_geometry(control).2;
                    assert!(area.y >= 0 && area.y + area.height <= 480);
                    let point = if action == 3 {
                        // Before wrapping, the wishlist occupied the decision
                        // row starting at inner_x and intercepted this part of Decline.
                        let sheet = window.mutator.question_sheet().unwrap();
                        let wishlist = sheet.wishlist.unwrap();
                        let old = Area {
                            x: wishlist.x,
                            y: sheet.decline.y,
                            ..wishlist
                        };
                        let overlap_left = old.x.max(sheet.decline.x);
                        let overlap_right =
                            (old.x + old.width).min(sheet.decline.x + sheet.decline.width);
                        assert!(overlap_right > overlap_left);
                        let logical = Area {
                            x: overlap_left,
                            y: sheet.decline.y,
                            width: overlap_right - overlap_left,
                            height: sheet.decline.height,
                        };
                        area_center(window.mutator.question_screen_area(logical))
                    } else {
                        area_center(area)
                    };
                    assert_eq!(
                        window.mutator.resolve_click_target(point),
                        Some(ClickTarget::Question(control))
                    );
                    window.click(point);
                    if action == 0 {
                        window.run_until("the requested wishlist entry is read", |window| {
                            window
                                .mutator
                                .wishlist
                                .as_ref()
                                .and_then(crate::WishlistPanel::selected_entry)
                                .is_some_and(|opened| opened.id == entry)
                        });
                        assert!(
                            window.host_request().is_none(),
                            "opening the entry answers nothing"
                        );
                    } else {
                        let ChatHostWireCommand::QuestionReply { key, answers } =
                            sent_reply(&mut window)
                        else {
                            panic!("the real press must answer its own wishlist card");
                        };
                        assert_eq!(key, asked.key);
                        assert_eq!(
                            answers,
                            if action == 2 {
                                Some(vec![WISHLIST_ACCEPT.to_owned()])
                            } else {
                                None
                            }
                        );
                        assert!(window.host_request().is_none(), "one press sends one reply");
                    }
                }
            }
        }
    }

    /// A vanished or changed request cannot donate its held button to another
    /// pending request on the same unowned entry, even with a non-UUID card key.
    #[test]
    fn wishlist_request_gestures_keep_their_identity_and_unavailable_slot() {
        seeddesk_test_seal::seal_test!();
        for kind in 0..3 {
            for change in 0..4 {
                let (mut window, index) = window_with_a_draft(&"a".repeat(32));
                let (mut first, entry) = wishlist_card(&window);
                first.key = "persisted-first-card".to_owned();
                let mut second = first.clone();
                second.key = "persisted-second-card".to_owned();
                window.snapshot_questions(index, vec![first.clone(), second.clone()]);
                window.mutator.open_wishlist_entry(&entry);
                window.settle_filesystem();
                let token = window.mutator.wishlist.as_ref().unwrap().requests[0].token;
                let action = match kind {
                    0 => crate::WishlistAction::AcceptRequest(token),
                    1 => crate::WishlistAction::DeclineRequest(token),
                    _ => crate::WishlistAction::OpenRequestingChat(token),
                };
                let area = wishlist_button_area(&window, action);
                let point = area_center(area);
                window.press_and_hold(point);
                let mut retired = first.clone();
                match change {
                    0 => retired.state = QuestionState::Answered,
                    1 => retired.state = QuestionState::Cancelled,
                    2 => {
                        retired.wishlist.as_mut().unwrap().plan = "A different agreement".to_owned()
                    }
                    _ => window.mutator.chats[index].chat.archived = true,
                }
                window.snapshot_questions(index, vec![retired, second.clone()]);
                window.mutator.reconcile_wishlist_requests();
                let shown = &window.mutator.wishlist.as_ref().unwrap().requests;
                assert_eq!(shown[0].token, token);
                assert!(!shown[0].available);
                assert_eq!(shown[0].key, first.key);
                assert_eq!(wishlist_button_area(&window, action), area);
                let inspection = window.mutator.widget_inspection_payload(point);
                let leaf = inspection.nodes.last().unwrap();
                assert!(!leaf.interactive);
                // A later transient arrival must not survive the newest reply.
                let mut transient = second.clone();
                transient.key = "transient-third-card".to_owned();
                window.snapshot_questions(index, vec![second.clone(), transient]);
                window.mutator.reconcile_wishlist_requests();
                window.snapshot_questions(index, vec![second.clone()]);
                window.mutator.reconcile_wishlist_requests();
                window.let_go(point);
                assert!(
                    window.mutator.wishlist.is_some(),
                    "a retired link cannot open a chat"
                );
                while let Some(request) = window.host_request() {
                    assert!(
                        !matches!(request.command, ChatHostWireCommand::QuestionReply { .. }),
                        "a replacement request never receives this gesture"
                    );
                }
                let store = crate::harness_wishlist::WishlistStore::open(
                    &window.mutator.chat_store.shared_state_directory,
                )
                .unwrap();
                assert!(store
                    .entries()
                    .unwrap()
                    .iter()
                    .find(|item| item.id == entry)
                    .unwrap()
                    .implementing_chat()
                    .is_none());
                assert_eq!(
                    window.mutator.wishlist.as_ref().unwrap().requests[0].token,
                    token,
                    "release over the panel keeps its unavailable slot"
                );
                window.point_at((10.0, 100.0));
                let panel = window.mutator.wishlist.as_ref().unwrap();
                assert!(!panel.requests.iter().any(|request| request.token == token));
                if change != 3 {
                    assert_eq!(panel.requests.len(), 1);
                    assert_eq!(panel.requests[0].key, second.key);
                }
            }
        }
    }

    #[test]
    fn an_unchanged_wishlist_request_keeps_its_token_and_acts_once() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft(&"a".repeat(32));
        let (card, entry) = wishlist_card(&window);
        window.snapshot_questions(index, vec![card.clone()]);
        window.mutator.open_wishlist_entry(&entry);
        window.settle_filesystem();
        window.draw(); // Present the new surface before starting its held gesture.
        let token = window.mutator.wishlist.as_ref().unwrap().requests[0].token;
        let action = crate::WishlistAction::AcceptRequest(token);
        let point = area_center(wishlist_button_area(&window, action));
        assert!(!window.mutator.question_pointer_blocked(point));
        window.press_and_hold(point);
        window.snapshot_questions(index, vec![card.clone()]);
        window.mutator.reconcile_wishlist_requests();
        assert!(!window.mutator.question_pointer_blocked(point));
        window.let_go(point);
        let ChatHostWireCommand::QuestionReply { key, answers } = sent_reply(&mut window) else {
            panic!("the original request receives its answer");
        };
        assert_eq!(key, card.key);
        assert_eq!(answers, Some(vec![WISHLIST_ACCEPT.to_owned()]));
        assert_eq!(
            window.mutator.wishlist.as_ref().unwrap().requests[0].token,
            token
        );
        window.mutator.open_wishlist_entry(&entry);
        window.settle_filesystem();
        assert!(
            window.mutator.wishlist.as_ref().unwrap().requests[0].token > token,
            "reopening never reuses an old window-local token"
        );
    }

    #[test]
    fn routing_notes_follow_choices_without_moving_ready_targets() {
        seeddesk_test_seal::seal_test!();
        let font = crate::tests_prelude::test_font();
        let mut panel = QuestionPanel::new(
            "fixture".to_owned(),
            card(),
            ChatAgent::chosen(AgentModel::ClaudeOpus),
        );
        for band in [(48, 440), (48, 900)] {
            let before = QuestionSheet::new(&font, &panel, 230, 980, band);
            let areas: Vec<_> = before
                .choices
                .iter()
                .map(|choice| before.choice_area(choice))
                .collect();
            panel
                .notes
                .push("Escalation recommendation and reason. ".repeat(100));
            let after = QuestionSheet::new(&font, &panel, 230, 980, band);
            assert_eq!(before.area, after.area);
            assert_eq!(
                areas,
                after
                    .choices
                    .iter()
                    .map(|choice| after.choice_area(choice))
                    .collect::<Vec<_>>()
            );
            assert!(after.note_lines.start >= after.choices.last().unwrap().description.end);
        }
    }

    #[test]
    fn a_sweep_across_a_choice_copies_its_words_and_only_a_click_picks_it() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000137");
        window.snapshot_questions(index, vec![card()]);
        window.click_question(QuestionControl::Open(0, 0));
        window.present_questions();
        let sheet = window.mutator.question_sheet().unwrap();
        let line = sheet.choices[0].description.start;
        let words = "Keep it beside the list";
        assert_eq!(sheet.text[line].line.text, words);
        let past = f64::from(crate::text_width(
            &window.mutator.font,
            words,
            themed_text(|typography| typography.questions.sheet_small),
        )) + 4.0;
        let (from, to) = (
            on_card_line(&window, line, 1.0),
            on_card_line(&window, line, past),
        );

        window.sweep(from, to);
        window.keep_frame("question-card-sweep");
        let panel = window.mutator.shown_question_panel().unwrap();
        assert!(
            panel
                .selection
                .is_some_and(|selection| !selection.is_empty()),
            "a press on a choice sweeps its words"
        );
        assert_eq!(
            panel.answers[0].choice, None,
            "a press that swept words picks nothing"
        );
        window.ctrl_key(Keysym::c);
        assert_eq!(window.copied_text().as_deref(), Some(words));

        window.click(from);
        let panel = window.mutator.shown_question_panel().unwrap();
        assert_eq!(panel.answers[0].choice, Some(0), "a click picks the choice");
        assert!(panel.selection.is_none());
    }

    /// A sweep down the whole card hands over what the asker wrote, exactly:
    /// the question, the choice's label and its description on lines of
    /// their own, and the description whole however the card wrapped it.
    #[test]
    fn a_sweep_down_the_whole_card_copies_what_the_asker_wrote() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000138");
        let description = "Keep it beside the list, where the reader already looks  while \
            the conversation scrolls past it, and never over the message field it answers \
            into, so that nothing the person is writing is covered while they decide. "
            .repeat(3);
        let mut asked = card();
        asked.questions[0].options[0].description = description.clone();
        window.snapshot_questions(index, vec![asked]);
        window.click_question(QuestionControl::Open(0, 0));
        window.present_questions();
        let sheet = window.mutator.question_sheet().unwrap();
        let wrapped = sheet.choices[0].description.clone();
        assert!(
            wrapped.len() > 1,
            "the fixture must wrap the description over several lines"
        );
        let last = &sheet.text[wrapped.end - 1];
        let below = (
            f64::from(sheet.inner_x + last.indent),
            f64::from(sheet.line_top(last) + last.line.height + 2),
        );

        window.sweep(on_card_line(&window, 0, -4.0), below);
        window.ctrl_key(Keysym::c);
        assert_eq!(
            window.copied_text(),
            Some(format!("Which direction?\nLeft\n{description}"))
        );
    }

    #[test]
    fn a_choice_own_words_or_both_send_one_exact_reply_and_leave_the_draft_alone() {
        seeddesk_test_seal::seal_test!();
        for (pick, words, expected) in [
            (true, None, "Left"),
            (
                false,
                Some("Beside the preview, please"),
                "Beside the preview, please",
            ),
            (
                true,
                Some("and keep its width"),
                "Left\n\nand keep its width",
            ),
        ] {
            let (mut window, index) = window_with_a_draft("00000000000000000000000000000130");
            let asked = card();
            window.snapshot_questions(index, vec![asked.clone()]);
            window.click_question(QuestionControl::Open(0, 0));
            window.click_question(QuestionControl::Send);
            assert!(
                window.host_request().is_none(),
                "nothing picked and nothing written is not an answer"
            );
            assert!(window
                .mutator
                .shown_question_panel()
                .unwrap()
                .error
                .is_some());
            if pick {
                window.click_question(QuestionControl::Choice(0));
            }
            if let Some(words) = words {
                window.press_key(Keysym::a, Some(words));
            }
            window.press_key(Keysym::Return, None);
            assert_eq!(
                sent_reply(&mut window),
                ChatHostWireCommand::QuestionReply {
                    key: asked.key.clone(),
                    answers: Some(vec![expected.to_owned()]),
                }
            );
            assert!(window.mutator.active_question_panel().is_none());
            window.press_key(Keysym::a, Some(" goes on"));
            assert_eq!(
                window.mutator.field_chat().unwrap().input.text(),
                "Unrelated chat draft goes on"
            );
            window.click_question(QuestionControl::Open(0, 0));
            window.click_question(QuestionControl::Send);
            assert!(
                window.host_request().is_none(),
                "a submitted card cannot submit twice"
            );
            let answered = answered_card(asked.clone(), vec![expected.to_owned()]);
            window.snapshot_questions(index, vec![answered]);
            assert!(
                window.mutator.question_panels.is_empty(),
                "a card whose answer was taken closes"
            );
            assert_eq!(
                window.mutator.field_chat().unwrap().input.text(),
                "Unrelated chat draft goes on",
                "the field writes the chat's own draft again"
            );
        }
    }

    #[test]
    fn a_card_whose_question_was_answered_closes_even_after_a_press_the_chat_refused() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000136");
        let identity = window.mutator.chats[index].identity().to_owned();
        let asked = card();
        window.snapshot_questions(index, vec![asked.clone()]);
        window.click_question(QuestionControl::Open(0, 0));
        window.click_question(QuestionControl::Choice(0));
        window.press_key(Keysym::Return, None);
        assert!(matches!(
            sent_reply(&mut window),
            ChatHostWireCommand::QuestionReply { .. }
        ));
        // The chat said it was too busy, and yet the answer is what it kept:
        // the card is forgotten all the same, and the band said where the
        // answer was kept while it looked refused.
        window.mutator.question_reply_not_taken(
            &identity,
            &asked.key,
            super::super::decisions::BUSY_QUESTION_REPLY,
        );
        assert!(window.mutator.question_panels[0].reply_unconfirmed());
        assert!(window.mutator.active_question_panel().is_none());
        let answered = answered_card(asked, vec!["Left".to_owned()]);
        window.snapshot_questions(index, vec![answered]);
        assert!(window.mutator.question_panels.is_empty());
        window.press_key(Keysym::a, Some(" goes on"));
        assert_eq!(
            window.mutator.chats[index].chat.input.text(),
            "Unrelated chat draft goes on"
        );
    }

    #[test]
    fn the_open_card_takes_the_message_field_and_escape_gives_it_back_with_both_drafts_kept() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000132");
        window.snapshot_questions(index, vec![card()]);
        window.click_question(QuestionControl::Open(0, 0));
        assert!(
            window.mutator.caret_field_open(),
            "the caret stands in the field that writes the answer"
        );
        window.press_key(Keysym::a, Some("First line"));
        window.shortcut_with(
            Keysym::Return,
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
        window.press_key(Keysym::a, Some("second line"));
        assert!(
            window.host_request().is_none(),
            "Shift+Enter only breaks the line"
        );
        assert_eq!(
            window.mutator.field_chat().unwrap().input.text(),
            "First line\nsecond line"
        );
        assert!(
            window.mutator.field_rows() >= 2,
            "the field grows with the answer exactly as with a message"
        );
        window.ctrl_key(Keysym::z);
        let undone = window.mutator.field_chat().unwrap().input.text().to_owned();
        assert!(
            undone.len() < "First line\nsecond line".len()
                && "First line\nsecond line".starts_with(&undone),
            "undo takes back the newest words of the answer: {undone:?}"
        );
        window.press_key(Keysym::Escape, None);
        assert!(window.mutator.active_question_panel().is_none());
        assert_eq!(
            window.mutator.chats[index].chat.input.text(),
            "Unrelated chat draft"
        );
        assert_eq!(
            window.mutator.field_chat().unwrap().input.text(),
            "Unrelated chat draft"
        );
        assert_eq!(
            window.mutator.question_footer().pending,
            vec![(0, 0)],
            "the question still waits under the transcript"
        );
        window.click_question(QuestionControl::Open(0, 0));
        assert_eq!(
            window.mutator.field_chat().unwrap().input.text(),
            undone,
            "the card comes back with what was written on it"
        );
        assert_eq!(
            window.mutator.chats[index].chat.input.text(),
            "Unrelated chat draft"
        );
    }

    /// Focus goes to the most recently activated input: renaming a chat row takes keys until saved
    /// or left, stays recoverable until save succeeds, and leaves the underlying card open with its
    /// answer untouched.
    #[test]
    fn a_rename_opened_over_an_open_card_takes_the_keys_until_it_is_left() {
        seeddesk_test_seal::seal_test!();
        let identity = "00000000000000000000000000000139";
        let (mut window, index) = window_with_a_draft(identity);
        window.snapshot_questions(index, vec![card()]);
        window.click_question(QuestionControl::Open(0, 0));
        window.press_key(Keysym::a, Some("Answer"));
        let (row, _) = window.chat_row_areas(identity);
        window.click(row);
        assert!(
            window.mutator.rename.is_some(),
            "the row opened for its name"
        );
        assert!(
            window.mutator.active_question_panel().is_some(),
            "the card stays open under the rename"
        );
        window.press_key(Keysym::a, Some("Renamed"));
        assert_eq!(
            window.mutator.rename.as_ref().unwrap().editor.text(),
            "Renamed",
            "the keys write the name the person reached for last"
        );
        assert_eq!(window.mutator.field_chat().unwrap().input.text(), "Answer");
        assert!(
            window.mutator.caret_field_open(),
            "the rename holds the caret"
        );
        window.press_key(Keysym::Return, None);
        assert!(
            window.host_request().is_none(),
            "Enter kept the name rather than sending the answer"
        );
        window.settle_filesystem();
        assert!(window.mutator.rename.is_none());
        assert_eq!(
            window.mutator.chats[index].chat.custom_name.as_deref(),
            Some("Renamed")
        );
        window.press_key(Keysym::End, None);
        window.press_key(Keysym::a, Some(" given"));
        assert_eq!(
            window.mutator.field_chat().unwrap().input.text(),
            "Answer given",
            "with the rename kept, the keys are the card's again"
        );

        window.press_key(Keysym::F2, None);
        assert!(window.mutator.rename.is_some());
        window.press_key(Keysym::a, Some("Other"));
        assert_eq!(
            window.mutator.field_chat().unwrap().input.text(),
            "Answer given"
        );
        window.click_question(QuestionControl::Field);
        assert_eq!(
            window.mutator.field_chat().unwrap().input.text(),
            "Answer given"
        );
        window.settle_filesystem();
        assert!(window.mutator.rename.is_none(), "the saved rename closed");
        assert_eq!(
            window.mutator.chats[index].chat.custom_name.as_deref(),
            Some("Other")
        );
        window.press_key(Keysym::End, None);
        window.press_key(Keysym::a, Some("!"));
        assert_eq!(
            window.mutator.field_chat().unwrap().input.text(),
            "Answer given!"
        );
        assert_eq!(
            window.mutator.chats[index].chat.input.text(),
            "Unrelated chat draft"
        );
    }

    #[test]
    fn the_card_says_which_keys_pick_its_choices_until_one_is_picked() {
        use seeddesk_locale::{presentation::with_preferences, Language, Preferences};
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000136");
        let mut asked = card();
        asked.questions[0].options = ["Left", "Right", "Ahead"]
            .map(|label| QuestionOption {
                label: label.into(),
                description: String::new(),
            })
            .to_vec();
        window.snapshot_questions(index, vec![asked]);
        window.click_question(QuestionControl::Open(0, 0));
        let hint =
            |window: &HeadlessMutator| sheet_hint(window.mutator.shown_question_panel().unwrap());
        assert_eq!(
            hint(&window),
            "Alt+1–3 picks a choice · \
             Enter sends · Shift+Enter adds a line · Esc keeps it for later"
        );
        with_preferences(
            &Preferences {
                language: Language::German,
                ..Preferences::default()
            },
            || {
                assert!(hint(&window).starts_with("Alt+1–3 wählt eine Antwort aus · Enter"));
            },
        );
        window.shortcut_with(
            Keysym::_2,
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
        );
        let panel = window.mutator.shown_question_panel().unwrap();
        assert_eq!(panel.answers[0].choice, Some(1));
        assert!(hint(&window).starts_with("Enter sends"));
    }

    #[test]
    fn several_questions_go_on_with_enter_and_are_sent_together() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000133");
        let asked = two_questions();
        window.snapshot_questions(index, vec![asked.clone()]);
        window.click_question(QuestionControl::Open(0, 0));
        window.hold_modifiers(Modifiers {
            alt: true,
            ..Modifiers::default()
        });
        window.press_key(Keysym::_1, Some("1"));
        window.hold_modifiers(Modifiers::default());
        assert_eq!(
            window.mutator.shown_question_panel().unwrap().answers[0].choice,
            Some(0)
        );
        window.press_key(Keysym::Return, None);
        assert!(
            window.host_request().is_none(),
            "one question is still open"
        );
        assert_eq!(window.mutator.shown_question_panel().unwrap().page, 1);
        window.press_key(Keysym::a, Some("Tomorrow morning"));
        window.press_key(Keysym::Return, None);
        assert_eq!(
            sent_reply(&mut window),
            ChatHostWireCommand::QuestionReply {
                key: asked.key,
                answers: Some(vec!["Left".to_owned(), "Tomorrow morning".to_owned()]),
            }
        );
    }

    #[test]
    fn an_unanswered_question_is_shown_rather_than_sent_and_tab_walks_the_questions() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000134");
        window.snapshot_questions(index, vec![two_questions()]);
        window.click_question(QuestionControl::Open(0, 1));
        assert_eq!(window.mutator.shown_question_panel().unwrap().page, 1);
        window.press_key(Keysym::a, Some("Soon"));
        window.ctrl_key(Keysym::Return);
        assert!(window.host_request().is_none());
        let panel = window.mutator.shown_question_panel().unwrap();
        assert_eq!(panel.page, 0, "the question without an answer is shown");
        assert!(panel.error.is_some());
        window.press_key(Keysym::Tab, None);
        assert_eq!(window.mutator.shown_question_panel().unwrap().page, 1);
        assert_eq!(window.mutator.field_chat().unwrap().input.text(), "Soon");
        window.click_question(QuestionControl::Page(0));
        assert_eq!(window.mutator.shown_question_panel().unwrap().page, 0);
        assert!(window.mutator.field_chat().unwrap().input.text().is_empty());
    }

    #[test]
    fn a_pasted_picture_is_written_into_the_answer_and_named_by_its_path_in_the_reply() {
        seeddesk_test_seal::seal_test!();
        // The chat's own draft is empty, so the checkpoint that retains the
        // private picture changes nothing about it: the answer alone names it.
        let (mut window, index) =
            HeadlessMutator::open_live_chat("00000000000000000000000000000135");
        let identity = window.mutator.chats[index].identity().to_owned();
        let mut asked = card();
        asked.questions[0].options.clear();
        window.snapshot_questions(index, vec![asked.clone()]);
        window.click_question(QuestionControl::Open(0, 0));
        window.press_key(Keysym::a, Some("Like this:"));
        let picture = seeddesk_core::png::encode_rgba(1, 1, &[10, 20, 30, 255]).unwrap();
        window.offer_selection(&[("image/png", &picture)]);
        window.ctrl_key(Keysym::v);
        window.finish(crate::frontend::headless::Lane::Pastes);
        assert!(
            window.mutator.pending_attachment_chats.contains(&identity),
            "the pasted picture reached the window: {}",
            window
                .mutator
                .shown_question_panel()
                .map_or_else(|| "no card".to_owned(), QuestionPanel::account)
        );
        window.finish(crate::frontend::headless::Lane::Drafts);
        assert!(window.mutator.pending_attachment_chats.is_empty());
        assert!(
            window
                .mutator
                .shown_question_panel()
                .is_some_and(|panel| !panel.field().pictures.is_empty()),
            "the staged picture reached the answer"
        );
        assert_eq!(window.selection_reads(), ["image/png"]);
        assert!(
            window.mutator.chats[index].chat.pictures.is_empty(),
            "the chat's own draft is not where the picture went"
        );
        let path = window
            .mutator
            .shown_question_panel()
            .unwrap()
            .field()
            .pictures[0]
            .path
            .clone();
        assert_eq!(
            path.parent(),
            Some(
                window
                    .mutator
                    .chat_store
                    .attachment_directory(&identity)
                    .unwrap()
                    .as_path()
            )
        );
        assert!(!path.exists(), "the unsent answer's picture stays private");
        assert_eq!(
            std::fs::read(crate::attachments::draft_attachment_source(&path).unwrap()).unwrap(),
            picture,
            "the window can read the checkpointed picture before Send"
        );
        window.press_key(Keysym::Return, None);
        assert_eq!(
            sent_reply(&mut window),
            ChatHostWireCommand::QuestionReply {
                key: asked.key,
                answers: Some(vec![format!("Like this: {}", path.display())]),
            }
        );
        assert!(window.mutator.chats[index].chat.input.text().is_empty());
    }

    #[test]
    fn a_closed_question_takes_nothing_and_arrivals_keep_the_open_card() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000131");
        let first = card();
        window.snapshot_questions(index, vec![first.clone()]);
        window.click_question(QuestionControl::Open(0, 0));
        let later = card();
        window.snapshot_questions(index, vec![first.clone(), later.clone()]);
        assert_eq!(
            window.mutator.shown_question_panel().unwrap().card.key,
            first.key
        );
        let mut withdrawn = first.clone();
        withdrawn.state = QuestionState::Withdrawn;
        window.snapshot_questions(index, vec![withdrawn.clone(), later.clone()]);
        assert!(
            window.mutator.active_question_panel().is_some(),
            "the card stays, saying its question closed, until it is put away"
        );
        for control in [
            QuestionControl::Choice(0),
            QuestionControl::Send,
            QuestionControl::Decline,
        ] {
            window.click_question(control);
            assert!(window.host_request().is_none());
        }
        window.press_key(Keysym::a, Some("must not edit"));
        window.press_key(Keysym::Return, None);
        assert!(window.host_request().is_none());
        let panel = window.mutator.shown_question_panel().unwrap();
        assert!(panel.answers[0].draft.input.text().is_empty());
        assert_eq!(panel.answers[0].choice, None);
        assert_eq!(
            window.mutator.chats[index].chat.input.text(),
            "Unrelated chat draft"
        );
        window.click_question(QuestionControl::Close);
        assert!(
            window.mutator.question_panels.is_empty(),
            "a card put away whose question closed is forgotten"
        );
        assert_eq!(window.mutator.question_footer().pending, vec![(1, 0)]);
        window.click_question(QuestionControl::Open(1, 0));
        window.click_question(QuestionControl::Decline);
        assert_eq!(
            sent_reply(&mut window),
            ChatHostWireCommand::QuestionReply {
                key: later.key.clone(),
                answers: None
            }
        );
        let mut cancelled = later;
        cancelled.state = QuestionState::Cancelled;
        window.snapshot_questions(index, vec![withdrawn, cancelled]);
        assert!(window.mutator.question_panels.is_empty());
        assert!(window.mutator.question_footer().pending.is_empty());
        assert_eq!(window.mutator.question_footer().area.height, 0);
    }

    #[test]
    fn the_open_card_stands_between_the_transcript_and_the_field_at_every_size() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        let _restore = RestoreAppearance::capture();
        let font = test_font();
        for size in TextSize::CHECKED {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.text_size = size;
            appearance::adopt(snapshot);
            let mut long = two_questions();
            long.questions[0].text = "Should the settings page keep its two columns? ".repeat(40);
            for option in 0..6 {
                long.questions[0].options.push(QuestionOption {
                    label: format!("Option {option} with a label long enough to wrap somewhere"),
                    description: "What choosing it would mean for the page".into(),
                });
            }
            let wishlist = synthetic_wishlist_card();
            for asked in [card(), two_questions(), long, wishlist] {
                for page in 0..asked.questions.len() {
                    let mut panel = QuestionPanel::new("chat".into(), asked.clone(), agent());
                    panel.page = page;
                    for (width, height) in [(640, 480), (1200, 800), (2400, 1400)] {
                        for mixed in [false, true] {
                            for sidebar in [MIN_SIDEBAR_WIDTH, DEFAULT_SIDEBAR_WIDTH, 280] {
                                let rows = 1;
                                let top = crate::content_column_top(sidebar, width as u32);
                                let viewport = QuestionViewport::new(
                                    (sidebar, width, height, top),
                                    mixed,
                                    question_minimum_height(&font, Some(&panel), sidebar, width),
                                    i32::MAX,
                                    crate::message_field_room(sidebar, width as u32, height, mixed),
                                );
                                let band = viewport.band(height, top, mixed, rows);
                                let sheet = QuestionSheet::new(&font, &panel, sidebar, width, band);
                                let screen = viewport.screen(sheet.area);
                                let field = message_field_area(sidebar, width, height, rows);
                                assert!(sheet.area.y >= top, "the card stays under the header");
                                assert!(
                                    screen.y + screen.height <= message_field_top(height, rows),
                                    "{width}x{height}, sidebar={sidebar}, text={}%, mixed={mixed}: {screen:?} leaves the fixed field at {} ({viewport:?})", size.percent(), message_field_top(height, rows)
                                );
                                if mixed {
                                    assert!(
                                        screen.y + screen.height <= handover_row_top(height, rows)
                                    );
                                }
                                assert_eq!(
                                    (sheet.area.x, sheet.area.width),
                                    (field.x, field.width),
                                    "the card and the field are one column"
                                );
                                let remaining =
                                    transcript_band(height - sheet.dock_height(), top, mixed, rows);
                                if viewport.extra == 0 && sheet.area.y >= band.0 {
                                    assert!(remaining.1 <= sheet.area.y);
                                }
                                let controls = sheet.controls();
                                for (control, area, _) in &controls {
                                    assert!(
                                        area.x >= sheet.area.x
                                            && area.x + area.width <= sheet.area.x + sheet.area.width
                                            && area.y >= sheet.area.y
                                            && area.y + area.height <= sheet.area.y + sheet.area.height,
                                        "{control:?} at {area:?} leaves the card at {:?} ({width}x{height})",
                                        sheet.area
                                    );
                                }
                                for required in [
                                    QuestionControl::Close,
                                    QuestionControl::Send,
                                    QuestionControl::Decline,
                                ] {
                                    assert!(controls
                                        .iter()
                                        .any(|(control, _, _)| *control == required));
                                }
                                let mut buttons = vec![sheet.close, sheet.decline, sheet.send];
                                buttons.extend(sheet.wishlist);
                                for (i, a) in buttons.iter().enumerate() {
                                    for b in buttons.iter().skip(i + 1) {
                                        assert!(
                                            a.x + a.width <= b.x
                                                || b.x + b.width <= a.x
                                                || a.y + a.height <= b.y
                                                || b.y + b.height <= a.y,
                                            "{a:?} and {b:?} overlap"
                                        );
                                    }
                                }
                                for (_, tab, _) in &sheet.tabs {
                                    assert!(tab.x + tab.width <= sheet.close.x);
                                }
                                for (control, area, _) in &controls {
                                    if matches!(control, QuestionControl::Choice(_)) {
                                        assert!(area.y >= sheet.body.y);
                                        assert!(
                                            area.y + area.height
                                                <= sheet.body.y + sheet.body.height
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_long_question_scrolls_under_a_title_and_actions_that_stay_put() {
        let font = test_font();
        let mut asked = card();
        asked.questions[0].text = "A question that goes on and on. ".repeat(200);
        let mut panel = QuestionPanel::new("chat".into(), asked, agent());
        let band = transcript_band(800, content_top(), false, 1);
        let top = QuestionSheet::new(&font, &panel, DEFAULT_SIDEBAR_WIDTH, 1200, band);
        assert!(top.scrolls());
        assert!(
            top.controls()
                .iter()
                .all(|(control, _, _)| *control != QuestionControl::Choice(0)),
            "a choice scrolled out of the body cannot be pressed"
        );
        panel.scroll = i32::MAX;
        let bottom = QuestionSheet::new(&font, &panel, DEFAULT_SIDEBAR_WIDTH, 1200, band);
        assert_eq!(bottom.scroll, bottom.content - bottom.body.height);
        assert!(bottom
            .controls()
            .iter()
            .any(|(control, _, _)| *control == QuestionControl::Choice(0)));
        assert_eq!(
            (top.area, top.close, top.send, top.decline),
            (bottom.area, bottom.close, bottom.send, bottom.decline)
        );
    }

    #[test]
    fn a_recommendation_from_up_the_chain_is_picked_and_a_saved_reply_comes_back_as_words() {
        let mut asked = card();
        asked.origin = QuestionOrigin::Mutator;
        asked.connection.clear();
        asked
            .routing
            .escalations
            .push(crate::questions::QuestionEscalation {
                by: "parent".into(),
                reason: "Only the person may decide this.".into(),
                recommendations: vec!["Right".into()],
                automatic: false,
            });
        let panel = QuestionPanel::new("chat".into(), asked.clone(), agent());
        assert_eq!(panel.answers[0].choice, Some(1));
        assert_eq!(panel.replies().unwrap(), ["Right"]);
        assert_eq!(panel.notes.len(), 1);
        assert!(panel.notes[0].contains("Only the person may decide this."));

        let mut saved = card();
        saved.reply = Some(vec!["My own answer".into()]);
        saved.state = QuestionState::Unconfirmed;
        let panel = QuestionPanel::new("chat".into(), saved.clone(), agent());
        assert_eq!(panel.answers[0].draft.input.text(), "My own answer");
        assert_eq!(panel.answers[0].choice, None);
        assert_ne!(
            panel.paste_target(),
            QuestionPanel::new("chat".into(), saved, agent()).paste_target()
        );
        assert!(QuestionState::Unconfirmed
            .label()
            .contains("will not be sent again automatically"));
    }

    #[test]
    fn a_reply_the_chat_did_not_take_keeps_the_answer_and_rearms_only_that_card() {
        let mut panel = QuestionPanel::new("chat".into(), card(), agent());
        panel.answers[0].draft.input = Editor::with_text("Keep my answer".into());
        panel.submitted = true;
        let key = panel.card.key.clone();
        assert!(!panel.reply_not_taken("another-chat", &key, UNCONFIRMED_QUESTION_REPLY));
        assert!(panel.submitted);
        assert!(panel.reply_not_taken("chat", &key, UNCONFIRMED_QUESTION_REPLY));
        assert!(!panel.submitted);
        assert_eq!(panel.replies().unwrap(), ["Keep my answer"]);
        assert!(panel.error.is_some());
        let mut current = panel.card.clone();
        current.state = QuestionState::Withdrawn;
        panel.reconcile(Some(&current));
        assert!(panel.inactive_recovery);
        assert!(panel.error.is_some());
        assert_eq!(panel.replies().unwrap(), ["Keep my answer"]);
    }

    #[test]
    fn an_arrival_does_not_move_the_open_card_and_another_windows_reply_is_shown() {
        let first = card();
        let font = test_font();
        let band = transcript_band(800, content_top(), false, 1);
        let mut panel = QuestionPanel::new("chat".into(), first.clone(), agent());
        let before = QuestionSheet::new(&font, &panel, 230, 1200, band).controls();
        panel.reconcile(Some(&card()));
        assert_eq!(panel.card.key, first.key);
        assert_eq!(
            before,
            QuestionSheet::new(&font, &panel, 230, 1200, band).controls()
        );
        let mut closed = first;
        closed.state = QuestionState::Answered;
        closed.reply = Some(vec!["Reply from another window".into()]);
        panel.reconcile(Some(&closed));
        assert_eq!(panel.replies().unwrap(), ["Reply from another window"]);
        assert_eq!(
            before,
            QuestionSheet::new(&font, &panel, 230, 1200, band).controls()
        );
    }

    /// Renders synthetic open-card previews using production painters into `SEEDDESK_APP_FRAME_DIR`
    /// (`frontend/headless/frames.rs`) without touching any display, store, or host.
    #[test]
    #[ignore = "manual question rendering diagnostic"]
    fn export_question_preview() {
        let font = test_font();
        let mut asked = two_questions();
        asked.origin = QuestionOrigin::Mutator;
        asked.questions[0].header = "Layout".into();
        asked.questions[0].text = "Should the settings page keep its **two columns**, or move to one long scrolling column with section headings? Two columns fit wide windows better; one column reads better on a narrow one, and `SettingsPanel` gets simpler.".into();
        asked.questions[0].options = vec![
            QuestionOption {
                label: "One column (recommended)".into(),
                description: "Section headings and one scroll; works at every window width".into(),
            },
            QuestionOption {
                label: "Two columns".into(),
                description: "Keep today's layout and only restyle it".into(),
            },
        ];
        asked.questions[1].header = "Accent".into();
        asked.questions[1].text = "Which accent colour should the active section use?".into();
        for (name, choose, written, width, height) in [
            ("question-card", None, "", 1100, 760),
            (
                "question-card-picked",
                Some(0),
                "Keep the search box pinned at the top.",
                1100,
                760,
            ),
            ("question-card-narrow", Some(0), "", 640, 520),
        ] {
            let mut panel = QuestionPanel::new("chat".into(), asked.clone(), agent());
            panel.answers[0].choice = choose;
            panel.answers[0].draft.input = Editor::with_text(written.to_owned());
            let mut chat = Chat::new(agent());
            chat.transcript_messages_total = 2;
            chat.messages.push(ChatMessage {
                speaker: Speaker::User,
                text: "Please redesign the settings page so it reads better.".into(),
                item_id: None,
                model: None,
                at_unix_ms: None,
            });
            chat.messages.push(ChatMessage {
                speaker: Speaker::Agent,
                text: "I looked at the settings page. Before I restyle it I need one decision from you.".into(),
                item_id: None,
                model: None,
                at_unix_ms: None,
            });
            let sidebar = 0;
            let rows = 1;
            let band = transcript_band(height, content_top(), false, rows);
            let sheet = QuestionSheet::new(&font, &panel, sidebar, width, band);
            let mut pixels = vec![0u8; (width * height * 4) as usize];
            let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
            crate::fill(&mut canvas, crate::window_background_color());
            crate::render_conversation(
                &mut canvas,
                sidebar,
                width,
                height,
                &font,
                &chat,
                Some((panel.field(), sheet.dock_height())),
                1,
                None,
                &[],
                question_field_placeholder(&panel),
                content_top(),
                true,
                true,
                None,
                None,
                false,
                &crate::handover_models(
                    &std::collections::BTreeSet::from(crate::Backend::ALL),
                    crate::SecurityOffer::default(),
                    None,
                ),
                None,
                None,
                None,
                crate::CodeCopyView::default(),
                None,
                &[],
                None,
            );
            render_question_sheet(
                &mut canvas,
                &font,
                &sheet,
                &panel,
                QuestionSheetLook {
                    ready: true,
                    takes_answers: true,
                    hovered: Some(QuestionControl::Choice(1)),
                    status: &sheet_hint(&panel),
                    failed: false,
                },
            );
            crate::frontend::headless::frames::keep(name, &pixels, width as u32, height as u32)
                .expect("name the directory for the pictures in SEEDDESK_APP_FRAME_DIR");
        }
    }

    #[test]
    fn pending_questions_raise_attention_while_agents_keep_working() {
        use crate::tests_prelude::{
            test_chat_store, test_created_record, test_host_descriptor, WAITING_CHAT,
        };
        use crate::{
            attention_level, chat_wants_attention, AttentionLevel, AttentionSign, AttentionSilence,
        };

        let (_temp, store) = test_chat_store();
        let identity = "00000000000000000000000000000074";
        drop(
            store
                .create_recorder(&test_created_record(identity, 1))
                .unwrap(),
        );
        let loaded = crate::open_chat_log(&store.log_path(identity))
            .unwrap()
            .unwrap();
        let mut entry = shared_entry_from_log(&store, loaded);
        entry.shared.host = Some(test_host_descriptor(identity, "i-1-questions.sock", 4242));
        entry.shared.host_revision = 1;
        entry.shared.liveness = SharedLiveness::Live {
            status: "streaming".to_owned(),
            accepts_handover: false,
            submission_fenced: false,
        };
        entry.chat.status = ChatStatus::Streaming;
        entry.chat.group = Some("00000000000000000000000000000051".into());
        entry.chat.input = Editor::with_text("An unrelated draft".into());
        let peer = ChatAttentionState {
            group: Some(0x51),
            working: true,
            ..WAITING_CHAT
        };
        for origin in [
            QuestionOrigin::AsyncMessage,
            QuestionOrigin::Request {
                request_id: serde_json::json!(1),
                blocking: false,
            },
            QuestionOrigin::Request {
                request_id: serde_json::json!(2),
                blocking: true,
            },
        ] {
            for delegated in [false, true] {
                let mut question = card();
                question.origin = origin.clone();
                question.delegated = delegated;
                entry.shared.questions = vec![question];
                let pending = chat_attention_state(&entry, None, false, false);
                assert!(pending.working);
                assert_eq!(
                    attention_sign_shown([pending, peer].into_iter(), AttentionSilence::Enabled),
                    Some(AttentionSign::Waiting)
                );
                assert_eq!(
                    chats_wanting_attention([peer, pending].into_iter()),
                    vec![1]
                );
                assert_eq!(
                    attention_level([pending, peer].into_iter()),
                    AttentionLevel::Some
                );
                assert!(!chat_wants_attention(ChatAttentionState {
                    excused: true,
                    ..pending
                }));
                assert!(!chat_wants_attention(ChatAttentionState {
                    archived: true,
                    ..pending
                }));
                assert!(!chat_wants_attention(ChatAttentionState {
                    deleting: true,
                    ..pending
                }));

                for state in [
                    QuestionState::Sending,
                    QuestionState::Answered,
                    QuestionState::Cancelled,
                    QuestionState::Withdrawn,
                    QuestionState::Disconnected,
                    QuestionState::Unconfirmed,
                ] {
                    entry.shared.questions[0].state = state;
                    let closed = chat_attention_state(&entry, None, false, false);
                    assert_eq!(
                        attention_sign_shown([closed, peer].into_iter(), AttentionSilence::Enabled),
                        Some(AttentionSign::Quiet)
                    );
                    assert_eq!(
                        attention_level([closed, peer].into_iter()),
                        AttentionLevel::Quiet
                    );
                }
            }
        }
    }
    #[test]
    fn unanswered_rows_keep_each_exact_question_until_it_closes() {
        let mut cards = vec![card(), card()];
        cards[0].questions.push(crate::questions::Question {
            id: "second".into(),
            header: "Timing".into(),
            text: "When should it happen?".into(),
            options: Vec::new(),
        });
        let footer = QuestionFooter::new(&cards, 230, 1200, (144, 1000), 0);
        let rows = footer.controls(&cards);
        assert_eq!(
            rows.iter()
                .map(|(control, _, _)| *control)
                .collect::<Vec<_>>(),
            vec![
                QuestionControl::Open(0, 0),
                QuestionControl::Open(0, 1),
                QuestionControl::Open(1, 0)
            ]
        );
        assert_eq!(rows[1].2, "Unanswered question: When should it happen?");
        for state in [
            QuestionState::Answered,
            QuestionState::Cancelled,
            QuestionState::Withdrawn,
            QuestionState::Disconnected,
            QuestionState::Unconfirmed,
        ] {
            cards[0].state = state;
            let footer = QuestionFooter::new(&cards, 230, 1200, (144, 1000), 0);
            assert_eq!(footer.pending, vec![(1, 0)]);
        }
        cards[1].state = QuestionState::Answered;
        let footer = QuestionFooter::new(&cards, 230, 1200, (144, 1000), 99);
        assert_eq!(
            footer.area.height, 0,
            "no empty Questions control or reserved space"
        );
        assert!(footer.controls(&cards).is_empty());
    }

    #[test]
    fn unanswered_rows_stay_above_the_draft_and_browse_every_waiting_question() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        let _restore = RestoreAppearance::capture();
        for size in TextSize::CHECKED {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.text_size = size;
            appearance::adopt(snapshot);

            let cards = (0..12).map(|_| card()).collect::<Vec<_>>();
            for (width, height) in [(640, 480), (1200, 800)] {
                for mixed in [false, true] {
                    for (requested, dragged) in [(1, 1), (INPUT_MAX_ROWS, 1), (1, i32::MAX)] {
                        let top = header_height(DEFAULT_SIDEBAR_WIDTH, width as u32);
                        let viewport = QuestionViewport::new(
                            (DEFAULT_SIDEBAR_WIDTH, width, height, top),
                            mixed,
                            question_minimum_height(
                                &test_font(),
                                None,
                                DEFAULT_SIDEBAR_WIDTH,
                                width,
                            ),
                            i32::MAX,
                            crate::message_field_room(
                                DEFAULT_SIDEBAR_WIDTH,
                                width as u32,
                                height,
                                mixed,
                            ),
                        );
                        let rows = crate::message_field_rows_for_height(
                            DEFAULT_SIDEBAR_WIDTH,
                            width as u32,
                            &vec![1; requested as usize],
                            dragged,
                            height,
                            mixed,
                        )
                        .min(viewport.field_limit);
                        let band = viewport.band(height, top, mixed, rows);
                        let first =
                            QuestionFooter::new(&cards, DEFAULT_SIDEBAR_WIDTH, width, band, 0);
                        assert!(first.area.y >= top, "questions stay out of the header");
                        assert!(
                            viewport.screen(first.area).y + first.area.height
                                <= message_field_top(height, rows),
                            "{width}x{height}, text={}%, mixed={mixed}: {:?} leaves the fixed field ({viewport:?})", size.percent(), viewport.screen(first.area)
                        );
                        if mixed {
                            assert!(
                                viewport.screen(first.area).y + first.area.height
                                    <= handover_row_top(height, rows)
                            );
                        }
                        let remaining =
                            transcript_band(height - first.area.height, content_top(), mixed, rows);
                        if viewport.extra == 0 && first.area.y >= content_top() {
                            assert_eq!(remaining.1, first.area.y);
                        }
                        let mut seen = std::collections::BTreeSet::new();
                        for offset in 0..cards.len() {
                            let footer = QuestionFooter::new(
                                &cards,
                                DEFAULT_SIDEBAR_WIDTH,
                                width,
                                band,
                                offset,
                            );
                            assert_eq!(
                                first.area, footer.area,
                                "browsing never moves the draft or footer"
                            );
                            for (control, area, _) in footer.controls(&cards) {
                                assert!(
                                    area.x >= footer.area.x
                                        && area.x + area.width <= footer.area.x + footer.area.width
                                );
                                assert!(
                                    area.y >= footer.area.y
                                        && area.y + area.height
                                            <= footer.area.y + footer.area.height
                                );
                                if let QuestionControl::Open(card, page) = control {
                                    seen.insert((card, page));
                                }
                            }
                        }
                        assert_eq!(
                            seen.len(),
                            cards.len(),
                            "every waiting question can be opened"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn question_controls_wait_for_presentation_and_cannot_fall_through() {
        let mut presentation = QuestionPresentation::default();
        let start = seeddesk_core::clock::behaviour();
        presentation.observe(Some("chat:question:page:geometry".into()));
        assert!(
            !presentation.advance(start + Duration::from_secs(1)),
            "a frame must actually be presented"
        );
        presentation.presented = Some(start);
        assert!(!presentation.advance(start + Duration::from_millis(499)));
        assert!(presentation.advance(start + Duration::from_millis(500)));
        presentation.observe(Some("chat:another-question:page:geometry".into()));
        assert!(!presentation.ready);
        assert!(!ClickTarget::Question(QuestionControl::Inert).is_button());
    }
    #[test]
    fn chat_settings_menus_follow_their_controls_in_question_and_plain_overflow() {
        seeddesk_test_seal::seal_test!();
        let _restore =
            RestoreAppearance::with_text_size(seeddesk_ui::appearance::TextSize::LARGEST);
        for question in [false, true] {
            let (mut window, index) = window_with_a_draft("00000000000000000000000000000197");
            window.focus();
            window.resize(640, 480);
            // The narrow header leaves the conversation room at this size; a
            // tall message field is what still overflows it.
            window.mutator.dragged_field_rows = 8;
            if question {
                window.snapshot_questions(index, vec![card()]);
                window.present_questions();
            }
            let viewport = window.mutator.question_viewport().unwrap();
            assert!(viewport.extra > 0);
            assert_eq!(viewport.plain, !question);
            // The narrow header keeps Settings in the panel its compact
            // control opens.
            window
                .mutator
                .reveal_question_upper_target(ClickTarget::HeaderActions);
            window.draw();
            window.click_area(window.mutator.header_toggle_area_now().unwrap());
            assert!(window.mutator.header_panel_shown());
            window
                .mutator
                .reveal_question_upper_target(ClickTarget::ChatSettings);
            window.draw();
            window.advance(Duration::from_millis(500));
            window.mutator.advance_question_presentation();
            let logical = window.mutator.chat_settings_control_area();
            let shown = window.mutator.question_screen_area(logical);
            assert_ne!(shown.y, logical.y);
            assert_eq!(
                window
                    .mutator
                    .resolve_click_target(crate::frontend::headless::area_center(shown)),
                Some(ClickTarget::ChatSettings),
                "question={question}"
            );
            window.click_area(shown);
            let menu = window.mutator.active_chat_settings_menu().unwrap();
            assert_eq!(menu.at, (shown.x, shown.y + shown.height));
            let layout = crate::chat_settings_menu_layout(&menu, 640, 480);
            assert!(layout.card.y >= 0 && layout.card.y + layout.card.height <= 480);
        }
    }

    #[test]
    fn narrow_question_viewport_reveals_controls_and_keeps_the_dragged_field_and_long_draft() {
        seeddesk_test_seal::seal_test!();
        let _restore =
            RestoreAppearance::with_text_size(seeddesk_ui::appearance::TextSize::LARGEST);
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000196");
        window.focus();
        window.resize(640, 480);
        let saved_height = 12;
        window.mutator.dragged_field_rows = saved_height;
        let long = "first line\n".repeat(80) + "last line";
        window.mutator.chats[index].chat.input = Editor::with_text(long.clone());
        window.mutator.reveal_message_field_caret();
        let before = window.mutator.field_rows();
        window.draw();
        let asked = card();
        window.snapshot_questions(index, vec![asked.clone()]);
        window.present_questions();
        assert_eq!(window.mutator.dragged_field_rows, saved_height);
        assert_eq!(window.mutator.field_rows(), 1);
        let viewport = window.mutator.question_viewport().unwrap();
        assert!(viewport.extra > 0 && viewport.scrollbar.thumb().is_some());
        let notches = viewport.extra / metric(36) + 2;
        assert!(
            notches <= 64,
            "the fixed minimum-size fixture needs bounded input"
        );
        window.wheel(
            (
                f64::from(viewport.viewport.x + 10),
                f64::from(viewport.viewport.y + 10),
            ),
            notches,
        );
        assert_eq!(window.mutator.question_upper_scroll, viewport.extra);
        window
            .mutator
            .reveal_question_upper_target(ClickTarget::Question(QuestionControl::Open(0, 0)));
        window.click_question(QuestionControl::Open(0, 0));
        assert!(window.mutator.active_question_panel().is_some());
        window.present_questions();
        window.mutator.open_find();
        let wanted = window
            .mutator
            .question_upper_controls()
            .into_iter()
            .map(|(target, _, _)| target)
            .collect::<Vec<_>>();
        assert!(wanted.contains(&ClickTarget::Question(QuestionControl::Close)));
        assert_upper_focus_ring_reaches_all(&mut window, &wanted, true);
        window.press_key(Keysym::Escape, None); // Return the keyboard from its ring to the answer.
        window.mutator.close_find();
        window.mutator.insert_question_text(&long);
        window.ctrl_key(Keysym::End);
        let answer = window.mutator.field_chat().unwrap();
        assert_eq!(answer.input.text(), long);
        assert_eq!(answer.input.caret(), long.len());
        assert!(answer.input_scroll > 0);
        window.ctrl_key(Keysym::Home);
        assert_eq!(window.mutator.field_chat().unwrap().input_scroll, 0);
        window.mutator.send_question_answers(true);
        let ChatHostWireCommand::QuestionReply {
            answers: Some(answers),
            ..
        } = sent_reply(&mut window)
        else {
            panic!("the host receives the complete submitted answer");
        };
        assert_eq!(answers.len(), 1);
        assert!(answers[0].contains(&long));
        let answered = answered_card(asked, answers);
        window.snapshot_questions(index, vec![answered]);
        assert!(window
            .mutator
            .question_viewport()
            .is_some_and(|layout| layout.plain));
        assert_eq!(window.mutator.dragged_field_rows, saved_height);
        assert_eq!(window.mutator.field_rows(), before);
        assert_eq!(window.mutator.chats[index].chat.input.text(), long);
    }
    #[test]
    fn an_arriving_question_caps_only_the_field_viewport_and_never_blocks_its_keyboard() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000197");
        window.focus();
        window.resize(1200, 800);
        let picked = crate::message_field_room(window.mutator.sidebar_width, 1200, 800, false);
        window.mutator.dragged_field_rows = picked;
        window.draw();
        let before = window.mutator.field_rows();
        assert_eq!(before, picked);
        let edge =
            crate::message_field_edge_band(window.mutator.sidebar_width, 1200, 800, before, false);
        window.press_and_hold((f64::from(edge.x + 10), f64::from(edge.y + 1)));
        assert!(matches!(
            window.mutator.pointer_drag,
            Some(DragTarget::MessageFieldEdge(_))
        ));
        let asked = card();
        window.snapshot_questions(index, vec![asked.clone()]);
        let after = window.mutator.field_rows();
        assert!(after < before && after >= 1);
        assert!(
            window.mutator.pointer_drag.is_none(),
            "the displaced held edge is cancelled"
        );
        assert_eq!(window.mutator.dragged_field_rows, picked);
        let field = message_field_area(window.mutator.sidebar_width, 1200, 800, after);
        let point = (f64::from(field.x + 10), f64::from(field.y + 10));
        assert!(window.mutator.question_pointer_blocked(point));
        window.press_key(Keysym::End, None);
        window.press_key(Keysym::a, Some(" still typing"));
        assert!(window.mutator.chats[index]
            .chat
            .input
            .text()
            .ends_with(" still typing"));
        window.advance(Duration::from_millis(499));
        assert!(window.mutator.question_pointer_blocked(point));
        window.advance(Duration::from_millis(1));
        window.mutator.advance_question_presentation();
        assert!(!window.mutator.question_pointer_blocked(point));
        window.let_go(point);
        assert_eq!(window.mutator.dragged_field_rows, picked);
        let answered = answered_card(asked, vec!["Left".into()]);
        window.snapshot_questions(index, vec![answered]);
        assert_eq!(window.mutator.dragged_field_rows, picked);
        assert_eq!(window.mutator.field_rows(), before);
    }

    #[test]
    fn all_question_pages_and_choices_recover_without_reply_or_reassignment() {
        seeddesk_test_seal::seal_test!();
        use crate::frontend::headless::ManualDraftWorker;
        for origin in [QuestionOrigin::Mutator, QuestionOrigin::AsyncMessage] {
            let identity = "00000000000000000000000000000614";
            let (mut window, index) = window_with_a_draft(identity);
            let mut asked = two_questions();
            asked.origin = origin;
            window.snapshot_questions(index, vec![asked.clone()]);
            window.click_question(QuestionControl::Open(0, 0));
            window.mutator.insert_question_text("é first answer");
            window.click_question(QuestionControl::Choice(0));
            window.click_question(QuestionControl::Page(1));
            window.mutator.insert_question_text("second\nanswer");
            let destination = window
                .mutator
                .question_attachment_destination(identity)
                .unwrap();
            let worker = ManualDraftWorker::install(&mut window);
            window.mutator.close_question();
            worker.finish_all(&mut window);
            assert_eq!(window.mutator.draft_checkpoint.questions.len(), 1);
            window.mutator.close_window();
            worker.finish_all(&mut window);
            assert!(window.mutator.exit);
            let mut recovered = window.reopen_recovery();
            assert_eq!(recovered.mutator.question_panels.len(), 1);
            let panel = &recovered.mutator.question_panels[0];
            assert_eq!(panel.page, 1);
            assert_eq!(panel.answers[0].choice, Some(0));
            assert_eq!(panel.answers[0].draft.input.text(), "é first answer");
            assert_eq!(panel.answers[1].draft.input.text(), "second\nanswer");
            assert!(panel.inactive_recovery);
            assert!(
                recovered
                    .mutator
                    .question_attachment_draft(identity, &destination)
                    .is_none(),
                "a late old-window stage cannot attach to its replacement"
            );
            assert!(recovered.host_request().is_none());
            // Confirming a matching card restores editability only; it sends nothing.
            if !recovered
                .mutator
                .chats
                .iter()
                .any(|entry| entry.identity() == identity)
            {
                let loaded = crate::open_chat_log(&recovered.mutator.chat_store.log_path(identity))
                    .unwrap()
                    .unwrap();
                let entry = crate::shared_entry_from_log(&recovered.mutator.chat_store, loaded);
                recovered.mutator.adopt_discovered_chat(identity, entry);
            }
            let restored_index = recovered.chat_index_of(identity);
            recovered.mutator.select_chat(restored_index);
            recovered.mutator.chats[restored_index].shared.questions = vec![asked.clone()];
            recovered.mutator.reconcile_question_panel();
            recovered.mutator.open_question(0, 1);
            assert!(!recovered.mutator.question_panels[0].inactive_recovery);
            let mut changed = asked.clone();
            changed.questions[1].text.push_str(" changed");
            recovered.mutator.chats[restored_index].shared.questions = vec![changed];
            recovered.mutator.reconcile_question_panel();
            assert!(recovered.mutator.question_panels[0].inactive_recovery);
            assert_eq!(
                recovered.mutator.question_panels[0].answers[1]
                    .draft
                    .input
                    .text(),
                "second\nanswer"
            );
            assert!(!recovered.mutator.question_takes_answers());
            assert!(recovered.host_request().is_none());
        }
    }

    #[test]
    fn an_answer_accepted_elsewhere_keeps_local_words_as_inactive_recovery() {
        let asked = card();
        let mut panel = QuestionPanel::new("a".repeat(32), asked.clone(), agent());
        panel.answers[0].draft.input = Editor::with_text("my local words".to_owned());
        let mut current = asked;
        current.state = QuestionState::Answered;
        current.reply = Some(vec!["another window's words".to_owned()]);
        panel.reconcile(Some(&current));
        assert!(panel.inactive_recovery);
        assert_eq!(panel.answers[0].draft.input.text(), "my local words");
        assert!(panel.has_recovery_content());
    }

    #[test]
    fn hidden_question_pages_keep_staged_pictures_and_plain_file_paths_through_recovery() {
        seeddesk_test_seal::seal_test!();
        use crate::frontend::headless::ManualDraftWorker;
        let identity = "00000000000000000000000000000615";
        let (mut window, index) = window_with_a_draft(identity);
        let asked = two_questions();
        window.snapshot_questions(index, vec![asked]);
        window.click_question(QuestionControl::Open(0, 0));
        let worker = ManualDraftWorker::install(&mut window);
        let kind = crate::CLIPBOARD_IMAGE_KINDS
            .iter()
            .find(|kind| kind.extension == "png")
            .unwrap();
        let picture = seeddesk_core::png::encode_rgba(1, 1, &[10, 20, 30, 255]).unwrap();
        let drawn = crate::picture_thumbnail(kind, &picture).unwrap();
        let destination = window
            .mutator
            .question_attachment_destination(identity)
            .unwrap();
        window.mutator.deliver_attachment(
            identity,
            kind,
            picture.clone(),
            Some(drawn),
            Some(destination),
        );
        let staged = worker.execute_next(&window).unwrap();
        worker.deliver(&mut window, staged);
        let path = window.mutator.question_panels[0].answers[0].draft.pictures[0]
            .path
            .clone();
        assert!(
            !path.exists(),
            "the presentation is still staged before its checkpoint commits"
        );
        let saved = worker.execute_next(&window).unwrap();
        assert!(
            !path.exists(),
            "saving the complete projection keeps the unsent picture private"
        );
        assert_eq!(
            std::fs::read(crate::attachments::draft_attachment_source(&path).unwrap()).unwrap(),
            picture
        );
        worker.deliver(&mut window, saved);
        worker.finish_all(&mut window);
        window.click_question(QuestionControl::Page(1));
        let source = window.mutator.project_root.join("notes-é.txt");
        seeddesk_atomic_file::write(&source, b"complete file payload").unwrap();
        let destination = window
            .mutator
            .question_attachment_destination(identity)
            .unwrap();
        window
            .mutator
            .question_attachments
            .insert(identity.to_owned(), destination);
        window
            .mutator
            .pending_attachment_chats
            .insert(identity.to_owned());
        window
            .mutator
            .workers
            .draft_operation_sender
            .try_send(FrontendDraftOperation::StageDroppedFile {
                chat_identity: identity.to_owned(),
                source,
                appearance: WindowAppearance::of_this_thread(),
            })
            .unwrap();
        let staged = worker.execute_next(&window).unwrap();
        worker.deliver(&mut window, staged);
        let saved_plain = window.mutator.question_panels[0].answers[1]
            .draft
            .input
            .text()
            .trim()
            .to_owned();
        assert!(!saved_plain.is_empty());
        window.mutator.close_question();
        worker.finish_all(&mut window);
        window.mutator.close_window();
        worker.finish_all(&mut window);
        assert!(window.mutator.exit);
        let recovered = window.reopen_recovery();
        let panel = &recovered.mutator.question_panels[0];
        let recovered_picture = &panel.answers[0].draft.pictures[0].path;
        assert_eq!(recovered_picture, &path);
        assert!(!recovered_picture.exists());
        assert_eq!(
            std::fs::read(crate::attachments::draft_attachment_source(recovered_picture).unwrap())
                .unwrap(),
            picture
        );
        let plain = panel.answers[1].draft.input.text().trim();
        assert_eq!(plain, saved_plain);
        let plain_path = std::path::Path::new(plain);
        assert!(!plain_path.exists());
        assert_eq!(
            std::fs::read(crate::attachments::draft_attachment_source(plain_path).unwrap())
                .unwrap(),
            b"complete file payload"
        );
        assert_eq!(
            recovered.mutator.restored_drafts[identity].input.text(),
            "Unrelated chat draft"
        );
    }
    #[test]
    fn recovered_question_footers_reserve_room_without_losing_the_dragged_field_height() {
        seeddesk_test_seal::seal_test!();
        let _restore =
            RestoreAppearance::with_text_size(seeddesk_ui::appearance::TextSize::LARGEST);
        let (mut window, index) = window_with_a_draft("00000000000000000000000000000732");
        window.focus();
        let asked = two_questions();
        window.snapshot_questions(index, vec![asked]);
        window.click_question(QuestionControl::Open(0, 0));
        window
            .mutator
            .insert_question_text("retained recovery text");
        window.mutator.question_panels[0].shown = false;
        window.mutator.question_panels[0].inactive_recovery = true;
        window.mutator.chats[index].shared.questions.clear();
        window.resize(640, 480);
        let chosen = 12;
        window.mutator.dragged_field_rows = chosen;
        let text = "retained chat draft\n".repeat(80);
        window.mutator.chats[index].chat.input = Editor::with_text(text.clone());
        assert!(window.mutator.question_viewport().is_some());
        assert_eq!(window.mutator.field_rows(), 1);
        let target = ClickTarget::Question(QuestionControl::OpenRecovery(0));
        window.mutator.reveal_question_upper_target(target);
        window.present_questions();
        let (_, _, area) = window
            .mutator
            .widget_target_geometry(target, (0.0, 0.0), 640, 480);
        assert!(window.mutator.question_viewport().unwrap().whole(area));
        assert_eq!(
            window.mutator.resolve_click_target(area_center(area)),
            Some(target)
        );
        window.mutator.question_panels[0].inactive_recovery = false;
        assert_eq!(window.mutator.dragged_field_rows, chosen);
        assert_eq!(
            window.mutator.field_row_limit(),
            crate::message_field_room(window.mutator.sidebar_width, 640, 480, false,)
        );
        assert_eq!(window.mutator.chats[index].chat.input.text(), text);
    }
    #[test]
    fn a_plain_chat_scrolls_its_upper_surface_without_capping_the_chosen_field() {
        seeddesk_test_seal::seal_test!();
        let _restore =
            RestoreAppearance::with_text_size(seeddesk_ui::appearance::TextSize::LARGEST);
        for mixed in [false, true] {
            let identity = if mixed {
                "00000000000000000000000000000734"
            } else {
                "00000000000000000000000000000733"
            };
            let (mut window, index) = window_with_a_draft(identity);
            if mixed {
                window.mutator.chats[index].chat.agent = ChatAgent::Mixed;
            }
            window.mutator.chats[index].chat.messages =
                crate::tests_prelude::searchable_chat().messages.clone();
            window.mutator.preferred_sidebar_width = 280;
            window.resize(640, 480);
            window.mutator.dragged_field_rows = 12;
            let text = "retained plain draft\n".repeat(20);
            window.mutator.chats[index].chat.input = Editor::with_text(text.clone());
            let rows = window.mutator.field_rows();
            assert_eq!(
                window.mutator.field_row_limit(),
                crate::message_field_room(280, 640, 480, mixed)
            );
            assert_eq!(
                rows,
                12.min(crate::message_field_room(280, 640, 480, mixed)),
                "plain chats keep the person's ordinary field budget"
            );
            let layout = window.mutator.question_viewport().unwrap();
            assert!(layout.plain && layout.extra > 0 && layout.scrollbar.thumb().is_some());
            assert!(window.mutator.question_sheet().is_none());
            let field = crate::message_field_area(280, 640, 480, rows);
            assert!(layout.viewport.y + layout.viewport.height <= field.y);
            window.mutator.open_find();
            let wanted = window
                .mutator
                .question_upper_controls()
                .into_iter()
                .map(|(target, _, _)| target)
                .collect::<Vec<_>>();
            assert!(wanted.contains(&ClickTarget::FindField));
            assert_upper_focus_ring_reaches_all(&mut window, &wanted, false);
            window.press_key(Keysym::Escape, None);
            window.mutator.close_find();
            window.mutator.scroll_question_upper(-i32::MAX);
            let layout = window.mutator.question_viewport().unwrap();
            let notches = layout.extra / metric(36) + 2;
            assert!(
                notches <= 64,
                "input count follows this fixture's finite scroll distance"
            );
            window.wheel(
                (
                    f64::from(layout.viewport.x + 10),
                    f64::from(layout.viewport.y + 10),
                ),
                notches,
            );
            assert_eq!(window.mutator.question_upper_scroll, layout.extra);
            let band = window.mutator.plain_transcript_band().unwrap();
            assert!(band.height >= crate::message_line_height());
            let point = area_center(band);
            let held_surface = window.mutator.question_upper_scroll;
            window.wheel(point, -1);
            assert_ne!(
                window.mutator.chats[index].chat.scroll,
                TranscriptScroll::Newest
            );
            window.wheel(point, 1);
            assert_eq!(
                window.mutator.chats[index].chat.scroll,
                TranscriptScroll::Newest
            );
            window.wheel(point, 1);
            assert_eq!(window.mutator.question_upper_scroll, held_surface);
            window.mutator.find = None;
            window.press_key(Keysym::Page_Up, None);
            assert_ne!(
                window.mutator.chats[index].chat.scroll,
                TranscriptScroll::Newest
            );
            window.press_key(Keysym::Page_Down, None);
            assert_eq!(
                window.mutator.chats[index].chat.scroll,
                TranscriptScroll::Newest
            );
            assert_eq!(window.mutator.question_upper_scroll, held_surface);
            let nodes = window.mutator.transcript_widget_nodes(point);
            assert!(!nodes.is_empty());
            let viewport = window.mutator.question_viewport().unwrap().viewport;
            let unit = seeddesk_core::desktop_protocol::SCENE_UNITS_PER_PIXEL;
            for node in nodes {
                for span in node.region.spans {
                    let rectangle = span.rectangle;
                    assert!(rectangle.y >= viewport.y * unit);
                    assert!(
                        rectangle.y + rectangle.height <= (viewport.y + viewport.height) * unit
                    );
                }
            }
            assert_eq!(window.mutator.field_rows(), rows);
            assert_eq!(window.mutator.dragged_field_rows, 12);
            assert_eq!(window.mutator.chats[index].chat.input.text(), text);
            window.draw();
            window.resize(1800, 1000);
            assert!(
                window.mutator.question_viewport().is_none(),
                "fitting geometry stays pinned"
            );
            assert_eq!(window.mutator.dragged_field_rows, 12);
            assert_eq!(window.mutator.chats[index].chat.input.text(), text);
        }
    }
}

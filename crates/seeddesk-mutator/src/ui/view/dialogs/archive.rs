use super::*;
use crate::ui::view::panels_localization::{
    count as panel_count, format as panel_format, text as panel_text,
};
use crate::SCROLLBAR_GRIP;
use std::path::PathBuf;

const ARCHIVE_CONFIRMATION_CARD_MAX_WIDTH: i32 = 560;
const ARCHIVE_CONFIRMATION_MARGIN: i32 = 24;
const ARCHIVE_CONFIRMATION_PADDING: i32 = 24;
const ARCHIVE_CONFIRMATION_BUTTON_GAP: i32 = 10;

/// Concerns that trigger an Archive confirmation card; quiet chats archive on click so routine
/// prompts do not teach users to dismiss cards unread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArchiveConcern {
    /// An agent is working in this chat right now.
    Working,
    /// The authoritative gate is running on this chat's commit.
    Building,
    /// The chat's private checkout holds work no commit has, and reclaiming
    /// that checkout is what archiving eventually does, unless the person
    /// keeps the chat's worktree on Archive.
    Uncommitted,
    /// The merge manager gave this chat's proposal back to be repaired, and
    /// this chat is where that repair has to be made.
    Conflict,
    /// The chat is offering an accepted change nothing has merged.
    Unmerged,
    /// The chat has committed a change no build has accepted, so nothing can
    /// have merged it yet either.
    Unaccepted,
}

impl ArchiveConcern {
    /// Card text for this reason; never promises more than archiving does (e.g., archiving a
    /// working chat only hides it while work finishes on its own).
    pub(crate) fn sentence(self) -> &'static str {
        match self {
            Self::Working => panel_text("p0674"),
            Self::Building => panel_text("p0675"),
            Self::Uncommitted => panel_text("p0676"),
            Self::Conflict => panel_text("p0677"),
            Self::Unmerged => panel_text("p0678"),
            Self::Unaccepted => panel_text("p0679"),
        }
    }

    /// What the diagnostic stream calls this reason, which is also how a
    /// check names the reason it expects a raised card to carry.
    pub(crate) const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Building => "building",
            Self::Uncommitted => "uncommitted",
            Self::Conflict => "conflict",
            Self::Unmerged => "unmerged",
            Self::Unaccepted => "unaccepted",
        }
    }
}

/// The plain facts about one chat that decide whether archiving it is asked
/// about, read from the same projection its row is drawn from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ArchiveState {
    /// An attached host says an agent turn or a parked gate is running.
    pub(crate) agent_running: bool,
    /// That host says a classified authoritative gate is running.
    pub(crate) gate_running: bool,
    /// That host's last look at the worktree found something no commit has.
    pub(crate) uncommitted: bool,
    /// The person keeps this chat's worktree on Archive, so archiving
    /// reclaims nothing from its checkout.
    pub(crate) keeps_worktree: bool,
    /// The merge manager returned this chat's proposal for repair.
    pub(crate) conflict: bool,
    /// The chat's own header offer, as its host published it. A proposal the
    /// manager has already taken up leaves no offer here, which is exactly
    /// right: that work is no longer this chat's to lose.
    pub(crate) offer: Option<CandidateAction>,
    /// The host published a reason why Try is worth showing but cannot act,
    /// which it does only for a committed change no build has accepted.
    pub(crate) unaccepted: bool,
}

/// Every reason the archive control has to ask before it acts, in the order
/// the card lists them: what archiving would leave running, then what it
/// would destroy, then what it would leave unfinished.
pub(crate) fn archive_concerns(state: ArchiveState) -> Vec<ArchiveConcern> {
    let mut concerns = Vec::new();
    if state.agent_running {
        concerns.push(ArchiveConcern::Working);
    }
    if state.gate_running {
        concerns.push(ArchiveConcern::Building);
    }
    if state.uncommitted && !state.keeps_worktree {
        concerns.push(ArchiveConcern::Uncommitted);
    }
    if state.conflict {
        concerns.push(ArchiveConcern::Conflict);
    }
    // Offer and blocked-offer explanation are mutually exclusive answers; showing both would claim
    // one change is simultaneously accepted and unaccepted.
    if state
        .offer
        .is_some_and(candidate_action_holds_unmerged_work)
    {
        concerns.push(ArchiveConcern::Unmerged);
    } else if state.unaccepted {
        concerns.push(ArchiveConcern::Unaccepted);
    }
    concerns
}

/// Whether an offered header action represents work still held by this chat; CancelMerge is false
/// because the merge manager already owns that proposal.
const fn candidate_action_holds_unmerged_work(action: CandidateAction) -> bool {
    match action {
        CandidateAction::Try
        | CandidateAction::Approve
        | CandidateAction::MergeDocumentation
        | CandidateAction::MergeUnreviewed
        | CandidateAction::UseAsMergeRepair => true,
        // The Merge Manager already holds the submitted commit, as for Cancel
        // merge; the chat's later work is what Archive would leave behind,
        // and the card names that through its other reasons.
        CandidateAction::CancelMerge | CandidateAction::MergeSubmitted => false,
    }
}

/// One chat an archive question is about, keyed by identity so store-driven list rebuilds cannot
/// retarget another row. Title and concerns are snapshotted on open so unseen later reasons are
/// never confirmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConcernedChat {
    pub(crate) chat: String,
    pub(crate) title: String,
    pub(crate) concerns: Vec<ArchiveConcern>,
    pub(crate) keeps_worktree: bool,
}

/// Pending archive prompt: one card for every chat of one press that is worth asking about, so
/// archiving a selection never asks more than once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArchiveConfirmation {
    /// Never empty.
    pub(crate) chats: Vec<ConcernedChat>,
    pub(crate) scroll: i32,
}

impl ArchiveConfirmation {
    /// The card asking about `chats`, or nothing when there is nothing to ask.
    pub(crate) fn about(chats: Vec<ConcernedChat>) -> Option<Self> {
        (!chats.is_empty()).then_some(Self { chats, scroll: 0 })
    }

    fn several(&self) -> bool {
        self.chats.len() > 1
    }

    pub(crate) fn outcome(&self) -> &'static str {
        if self.several() {
            panel_text("archive.several.outcome")
        } else if self.chats.iter().all(|chat| chat.keeps_worktree) {
            panel_text("p0673")
        } else {
            panel_text("p0672")
        }
    }
}

impl ConcernedChat {
    pub(crate) fn diagnostic_reasons(&self) -> String {
        self.concerns
            .iter()
            .map(|concern| concern.diagnostic_name())
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// The question raised when switching a chat's path entry to Read & write
/// touches a hidden place, a setup-named place, or a settings link target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WriteConfirmation {
    pub(crate) chat: String,
    pub(crate) title: String,
    pub(crate) path: PathBuf,
    pub(crate) link: Option<PathBuf>,
    /// Transient reading position, discarded with this captured question.
    pub(crate) scroll: i32,
}

/// A protected two-answer confirmation card standing over the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WindowQuestion {
    Archive(ArchiveConfirmation),
    LetWrite(WriteConfirmation),
}

impl WindowQuestion {
    /// The chats the question is about.
    pub(crate) fn chats(&self) -> Vec<&str> {
        match self {
            Self::Archive(confirmation) => confirmation
                .chats
                .iter()
                .map(|chat| chat.chat.as_str())
                .collect(),
            Self::LetWrite(confirmation) => vec![&confirmation.chat],
        }
    }

    pub(crate) fn title(&self) -> String {
        match self {
            Self::Archive(confirmation) => match confirmation.chats.as_slice() {
                [only] => only.title.clone(),
                chats => panel_count("archive.several.title", chats.len() as u64),
            },
            Self::LetWrite(confirmation) => confirmation.title.clone(),
        }
    }

    fn asks_about_several(&self) -> bool {
        matches!(self, Self::Archive(confirmation) if confirmation.several())
    }

    pub(crate) fn scroll(&self) -> i32 {
        match self {
            Self::Archive(confirmation) => confirmation.scroll,
            Self::LetWrite(confirmation) => confirmation.scroll,
        }
    }

    pub(crate) fn scroll_mut(&mut self) -> &mut i32 {
        match self {
            Self::Archive(confirmation) => &mut confirmation.scroll,
            Self::LetWrite(confirmation) => &mut confirmation.scroll,
        }
    }

    pub(crate) fn heading(&self) -> &'static str {
        match self {
            Self::Archive(_) if self.asks_about_several() => panel_text("archive.several.heading"),
            Self::Archive(_) => panel_text("p0670"),
            Self::LetWrite(_) => panel_text("path_access.question.heading"),
        }
    }

    pub(crate) fn body_paragraphs(&self) -> Vec<String> {
        match self {
            // Among several chats each one's reasons stand under its title.
            Self::Archive(confirmation) => confirmation
                .chats
                .iter()
                .flat_map(|chat| {
                    let title = confirmation.several().then(|| chat.title.clone());
                    let concerns = chat.concerns.iter();
                    title
                        .into_iter()
                        .chain(concerns.map(|concern| concern.sentence().to_owned()))
                        .chain([String::new()])
                })
                .chain([confirmation.outcome().to_owned()])
                .collect(),
            Self::LetWrite(confirmation) => {
                let second = match &confirmation.link {
                    Some(link) => {
                        let link_text = link.display().to_string();
                        panel_format("path_access.question.body_link", &[("link", &link_text)])
                    }
                    None => panel_text("path_access.question.body_direct").to_owned(),
                };
                vec![
                    confirmation.path.display().to_string(),
                    String::new(),
                    second,
                    String::new(),
                    panel_text("path_access.question.body_risk").to_owned(),
                    String::new(),
                    panel_text("path_access.question.body_scope").to_owned(),
                ]
            }
        }
    }

    pub(crate) fn hint(&self) -> &'static str {
        match self {
            Self::Archive(_) if self.asks_about_several() => panel_text("archive.several.hint"),
            Self::Archive(_) => panel_text("p0671"),
            Self::LetWrite(_) => panel_text("path_access.question.hint"),
        }
    }

    pub(crate) fn button_label(&self, affirmative: bool) -> &'static str {
        match self {
            Self::Archive(_) => panel_text(match (affirmative, self.asks_about_several()) {
                (true, false) => "p0685",
                (false, false) => "p0686",
                (true, true) => "archive.several.archive",
                (false, true) => "archive.several.keep",
            }),
            Self::LetWrite(_) => {
                if affirmative {
                    panel_text("path_access.question.allow")
                } else {
                    panel_text("path_access.question.keep_read_only")
                }
            }
        }
    }

    pub(crate) fn confirm_target(&self) -> ClickTarget {
        match self {
            Self::Archive(_) => ClickTarget::ConfirmArchive,
            Self::LetWrite(_) => ClickTarget::AllowPathWriting,
        }
    }
}

/// Where the card stands and where each of its two answers sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ArchiveConfirmationLayout {
    pub(crate) card: Area,
    pub(crate) archive: Area,
    pub(crate) cancel: Area,
    pub(crate) body: Area,
    pub(crate) scrollbar: Scrollbar,
}

/// How wide the card is drawn in a window this wide. The body is wrapped to
/// it, so it is settled before any text is measured.
fn archive_confirmation_card_width(width: i32) -> i32 {
    width.saturating_sub(ARCHIVE_CONFIRMATION_MARGIN * 2).clamp(
        ARCHIVE_CONFIRMATION_PADDING * 2 + 2,
        ARCHIVE_CONFIRMATION_CARD_MAX_WIDTH,
    )
}

/// Every line the card draws between the chat it names and its answers.
pub(crate) fn archive_confirmation_reason_lines(
    font: &Font,
    question: &WindowQuestion,
    width: u32,
) -> Vec<String> {
    let theme = mutator_theme();
    let text_size = theme.text(theme.typography().dialogs.archive_text);
    let card_width = archive_confirmation_card_width(i32::try_from(width).unwrap_or(i32::MAX));
    let text_width = (card_width
        - ARCHIVE_CONFIRMATION_PADDING * 2
        - scrollbar_width()
        - SCROLLBAR_GRIP * 2
        - 8)
    .max(1);
    question
        .body_paragraphs()
        .into_iter()
        .flat_map(|line| {
            if line.is_empty() {
                // A blank line is room the card keeps, not a line it draws,
                // and `wrap_text` has nothing to answer for it.
                vec![String::new()]
            } else {
                wrap_text(font, &line, text_width, text_size)
            }
        })
        .collect()
}

pub(crate) fn archive_confirmation_layout(
    font: &Font,
    question: &WindowQuestion,
    width: u32,
    height: u32,
) -> ArchiveConfirmationLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().dialogs;
    let button_height = theme.metric(spacing.archive_confirmation_button_height);
    let reasons_top = theme.metric(spacing.archive_confirmation_reasons_top);
    let reason_line_height = theme.metric(spacing.archive_confirmation_reason_line_height);
    let hint_height = theme.metric(spacing.archive_confirmation_hint_height);
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    let card_width = archive_confirmation_card_width(pixel_width);
    let lines = i32::try_from(archive_confirmation_reason_lines(font, question, width).len())
        .unwrap_or(i32::MAX)
        .max(1);
    let wanted_height = reasons_top
        .saturating_add(lines.saturating_mul(reason_line_height))
        .saturating_add(hint_height)
        .saturating_add(button_height)
        .saturating_add(ARCHIVE_CONFIRMATION_PADDING);
    // The answers stay at the bottom while every captured paragraph stays
    // reachable in one scrollable body.
    let card_height = wanted_height.min(
        pixel_height
            .saturating_sub(ARCHIVE_CONFIRMATION_MARGIN * 2)
            .max(button_height + ARCHIVE_CONFIRMATION_PADDING * 2),
    );
    let card = Area {
        x: (pixel_width.saturating_sub(card_width)) / 2,
        y: (pixel_height.saturating_sub(card_height)) / 2,
        width: card_width,
        height: card_height,
    };
    let button_y = card.y + card.height - ARCHIVE_CONFIRMATION_PADDING - button_height;
    let room = card
        .width
        .saturating_sub(ARCHIVE_CONFIRMATION_PADDING * 2)
        .saturating_sub(ARCHIVE_CONFIRMATION_BUTTON_GAP);
    let archive = Area {
        x: card.x + ARCHIVE_CONFIRMATION_PADDING,
        y: button_y,
        width: (room / 2).max(1),
        height: button_height,
    };
    let cancel_x = archive.x + archive.width + ARCHIVE_CONFIRMATION_BUTTON_GAP;
    let body = Area {
        x: card.x + ARCHIVE_CONFIRMATION_PADDING,
        y: card.y + reasons_top - reason_line_height,
        width: (card.width
            - ARCHIVE_CONFIRMATION_PADDING * 2
            - scrollbar_width()
            - SCROLLBAR_GRIP * 2
            - 8)
        .max(1),
        height: (button_y - hint_height - (card.y + reasons_top - reason_line_height)).max(0),
    };
    let total = lines.saturating_add(1).saturating_mul(reason_line_height);
    let scrollbar = Scrollbar {
        x: card.x + card.width - ARCHIVE_CONFIRMATION_PADDING - scrollbar_width() - SCROLLBAR_GRIP,
        track_top: body.y,
        track_height: body.height,
        total: i64::from(total),
        visible: i64::from(body.height),
        offset: i64::from(question.scroll().clamp(0, (total - body.height).max(0))),
    };
    ArchiveConfirmationLayout {
        card,
        archive,
        body,
        scrollbar,
        cancel: Area {
            x: cancel_x,
            width: (card.x + card.width - ARCHIVE_CONFIRMATION_PADDING - cancel_x).max(1),
            ..archive
        },
    }
}

/// What a press does while the card stands.
///
/// The card owns the whole window for as long as the question is open: its
/// two answers act, its own text keeps the press and does nothing, and a
/// press anywhere else takes the safe answer.
pub(crate) fn archive_confirmation_press(
    font: &Font,
    question: &WindowQuestion,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> ClickTarget {
    let (x, y) = position;
    if !x.is_finite() || !y.is_finite() {
        return ClickTarget::DismissWindowQuestion;
    }
    let layout = archive_confirmation_layout(font, question, width, height);
    if layout.archive.contains(x, y) {
        question.confirm_target()
    } else if layout.cancel.contains(x, y) {
        ClickTarget::DeclineWindowQuestion
    } else if layout.card.contains(x, y) {
        ClickTarget::WindowQuestionCard
    } else {
        ClickTarget::DismissWindowQuestion
    }
}

pub(crate) fn render_archive_confirmation(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    question: &WindowQuestion,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().dialogs;
    let typography = &theme.typography().dialogs;
    let text_size = theme.text(typography.archive_text);
    let reason_line_height = theme.metric(
        theme
            .spacing()
            .dialogs
            .archive_confirmation_reason_line_height,
    );
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    veil_rect(
        canvas,
        0,
        0,
        pixel_width,
        pixel_height,
        theme.veil(palette.archive_veil),
    );
    let layout = archive_confirmation_layout(font, question, width, height);
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::dialogs::archive_card());
    let left = card.x + ARCHIVE_CONFIRMATION_PADDING;
    let text_width = (card.width - ARCHIVE_CONFIRMATION_PADDING * 2).max(1);
    draw_text(
        canvas,
        font,
        left,
        card.y + 36,
        question.heading(),
        theme.text(typography.archive_heading),
        theme.color(palette.archive_heading),
    );
    draw_fitted_text(
        canvas,
        font,
        left,
        card.y + 60,
        &question.title(),
        text_width,
        text_size,
        theme.color(palette.archive_title),
    );
    let scroll = layout.scrollbar.offset as i32;
    let reason_color = theme.color(palette.archive_reason);
    canvas.clipped(layout.body, |canvas| {
        for (index, line) in archive_confirmation_reason_lines(font, question, width)
            .iter()
            .enumerate()
        {
            let baseline =
                layout.body.y + reason_line_height + index as i32 * reason_line_height - scroll;
            draw_text(
                canvas,
                font,
                layout.body.x,
                baseline,
                line,
                text_size,
                reason_color,
            );
        }
    });
    draw_scrollbar(canvas, layout.scrollbar);
    draw_text(
        canvas,
        font,
        left,
        layout.archive.y - 14,
        question.hint(),
        theme.text(typography.archive_hint),
        theme.color(palette.archive_hint),
    );
    let button_label_color = theme.color(palette.archive_button_label);
    for (area, affirmative) in [(layout.archive, true), (layout.cancel, false)] {
        draw_skinned_button(
            canvas,
            font,
            area,
            &looks::dialogs::archive_answer(affirmative),
            State::REST,
            area.y + 25,
            question.button_label(affirmative),
            text_size,
            button_label_color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    const QUIET: ArchiveState = ArchiveState {
        agent_running: false,
        gate_running: false,
        uncommitted: false,
        keeps_worktree: false,
        conflict: false,
        offer: None,
        unaccepted: false,
    };

    fn confirmation(concerns: &[ArchiveConcern]) -> ArchiveConfirmation {
        ArchiveConfirmation::about(vec![concerned(
            "A chat with a name long enough to need cutting to the card",
            concerns,
        )])
        .unwrap()
    }

    fn concerned(title: &str, concerns: &[ArchiveConcern]) -> ConcernedChat {
        ConcernedChat {
            chat: "0".repeat(32),
            title: title.to_owned(),
            concerns: concerns.to_vec(),
            keeps_worktree: false,
        }
    }

    #[test]
    fn a_chat_with_nothing_to_report_is_archived_without_a_question() {
        assert!(archive_concerns(QUIET).is_empty());
    }

    #[test]
    fn each_fact_the_row_cannot_show_raises_its_own_reason() {
        for (state, expected) in [
            (
                ArchiveState {
                    agent_running: true,
                    ..QUIET
                },
                ArchiveConcern::Working,
            ),
            (
                ArchiveState {
                    gate_running: true,
                    ..QUIET
                },
                ArchiveConcern::Building,
            ),
            (
                ArchiveState {
                    uncommitted: true,
                    ..QUIET
                },
                ArchiveConcern::Uncommitted,
            ),
            (
                ArchiveState {
                    conflict: true,
                    ..QUIET
                },
                ArchiveConcern::Conflict,
            ),
            (
                ArchiveState {
                    offer: Some(CandidateAction::Try),
                    ..QUIET
                },
                ArchiveConcern::Unmerged,
            ),
            (
                ArchiveState {
                    unaccepted: true,
                    ..QUIET
                },
                ArchiveConcern::Unaccepted,
            ),
        ] {
            assert_eq!(
                archive_concerns(state),
                vec![expected],
                "{state:?} must ask about exactly {expected:?}"
            );
        }
    }

    #[test]
    fn a_queued_proposal_is_the_one_offer_that_asks_nothing() {
        for action in [
            CandidateAction::Try,
            CandidateAction::Approve,
            CandidateAction::MergeDocumentation,
            CandidateAction::MergeUnreviewed,
            CandidateAction::UseAsMergeRepair,
        ] {
            assert_eq!(
                archive_concerns(ArchiveState {
                    offer: Some(action),
                    ..QUIET
                }),
                vec![ArchiveConcern::Unmerged],
                "{} stands for a change nothing has merged",
                action.label()
            );
        }
        assert!(
            archive_concerns(ArchiveState {
                offer: Some(CandidateAction::CancelMerge),
                ..QUIET
            })
            .is_empty(),
            "a proposal already with the manager survives archiving the chat that made it"
        );
    }

    #[test]
    fn an_offer_and_a_blocked_explanation_never_stand_together() {
        assert_eq!(
            archive_concerns(ArchiveState {
                offer: Some(CandidateAction::Try),
                unaccepted: true,
                ..QUIET
            }),
            vec![ArchiveConcern::Unmerged]
        );
    }

    #[test]
    fn every_reason_that_holds_is_listed_in_the_cards_order() {
        assert_eq!(
            archive_concerns(ArchiveState {
                agent_running: true,
                gate_running: true,
                uncommitted: true,
                keeps_worktree: false,
                conflict: true,
                offer: Some(CandidateAction::Approve),
                unaccepted: false,
            }),
            vec![
                ArchiveConcern::Working,
                ArchiveConcern::Building,
                ArchiveConcern::Uncommitted,
                ArchiveConcern::Conflict,
                ArchiveConcern::Unmerged,
            ],
            "what archiving leaves running, then what it destroys, then what it leaves unfinished"
        );
    }

    #[test]
    fn the_diagnostic_record_names_every_reason_the_card_carries() {
        assert_eq!(
            concerned("", &[ArchiveConcern::Working, ArchiveConcern::Uncommitted])
                .diagnostic_reasons(),
            "working,uncommitted"
        );
        assert_eq!(concerned("", &[]).diagnostic_reasons(), "");
    }

    #[test]
    fn the_card_says_which_chat_and_why_before_it_offers_an_answer() {
        let font = test_font();
        let card = WindowQuestion::Archive(confirmation(&[
            ArchiveConcern::Working,
            ArchiveConcern::Uncommitted,
        ]));
        let drawn = archive_confirmation_reason_lines(&font, &card, INITIAL_WIDTH);
        let lines: Vec<&String> = drawn.iter().filter(|line| !line.is_empty()).collect();
        for concern in &[ArchiveConcern::Working, ArchiveConcern::Uncommitted] {
            assert!(
                lines
                    .iter()
                    .any(|line| concern.sentence().starts_with(line.as_str())),
                "the card lost the line for {concern:?}"
            );
        }
        assert!(
            lines
                .iter()
                .any(|line| panel_text("p0672").starts_with(line.as_str())),
            "the card must say what archiving does, not only that it is being asked"
        );
        assert!(
            drawn.iter().any(|line| line.is_empty()),
            "what archiving does must not read as one more reason for asking"
        );
    }

    #[test]
    fn a_card_about_several_chats_lists_each_under_its_title_and_scrolls() {
        let font = test_font();
        let chats = (0..12)
            .map(|number| {
                concerned(
                    &format!("Chat number {number}"),
                    &[ArchiveConcern::Working, ArchiveConcern::Uncommitted],
                )
            })
            .collect::<Vec<_>>();
        let card = WindowQuestion::Archive(ArchiveConfirmation::about(chats).unwrap());
        assert_eq!(card.heading(), "Archive these chats?");
        assert_eq!(card.title(), "12 chats have something unfinished");
        assert_eq!(card.button_label(true), "Archive chats");
        let body = card.body_paragraphs();
        for number in 0..12 {
            let title = format!("Chat number {number}");
            let at = body.iter().position(|line| *line == title).unwrap();
            assert_eq!(body[at + 1], ArchiveConcern::Working.sentence());
            assert_eq!(body[at + 2], ArchiveConcern::Uncommitted.sentence());
        }
        let layout = archive_confirmation_layout(&font, &card, INITIAL_WIDTH, INITIAL_HEIGHT);
        assert!(layout.scrollbar.thumb().is_some());
        assert!(layout.archive.y + layout.archive.height <= INITIAL_HEIGHT as i32);
        assert!(ArchiveConfirmation::about(Vec::new()).is_none());
    }

    #[test]
    fn a_kept_worktree_raises_no_question_about_its_edits_and_the_card_says_it_stays() {
        let kept = ArchiveState {
            keeps_worktree: true,
            ..QUIET
        };
        assert!(archive_concerns(ArchiveState {
            uncommitted: true,
            ..kept
        })
        .is_empty());
        assert_eq!(
            archive_concerns(ArchiveState {
                agent_running: true,
                uncommitted: true,
                ..kept
            }),
            vec![ArchiveConcern::Working]
        );

        let font = test_font();
        let mut kept = confirmation(&[ArchiveConcern::Working]);
        kept.chats[0].keeps_worktree = true;
        let card = WindowQuestion::Archive(kept);
        let drawn = archive_confirmation_reason_lines(&font, &card, INITIAL_WIDTH);
        assert!(drawn
            .iter()
            .filter(|line| !line.is_empty())
            .any(|line| panel_text("p0673").starts_with(line.as_str())));
        assert!(
            !drawn
                .iter()
                .any(|line| line.contains("gives its private checkout up")),
            "a kept checkout is never said to be given up"
        );
    }

    #[test]
    fn both_answers_stand_inside_the_card_without_touching() {
        let font = test_font();
        for concerns in [
            vec![],
            vec![ArchiveConcern::Working],
            vec![
                ArchiveConcern::Working,
                ArchiveConcern::Building,
                ArchiveConcern::Uncommitted,
                ArchiveConcern::Conflict,
                ArchiveConcern::Unmerged,
            ],
        ] {
            let card = WindowQuestion::Archive(confirmation(&concerns));
            let layout = archive_confirmation_layout(&font, &card, INITIAL_WIDTH, INITIAL_HEIGHT);
            for button in [layout.archive, layout.cancel] {
                assert!(
                    button.x >= layout.card.x + ARCHIVE_CONFIRMATION_PADDING
                        && button.x + button.width
                            <= layout.card.x + layout.card.width - ARCHIVE_CONFIRMATION_PADDING
                        && button.y >= layout.card.y
                        && button.y + button.height <= layout.card.y + layout.card.height,
                    "an answer left the card with {} reasons",
                    concerns.len()
                );
            }
            assert!(
                layout.archive.x + layout.archive.width < layout.cancel.x,
                "the two answers must not touch"
            );
        }
    }

    #[test]
    fn a_window_too_small_for_the_reasons_still_shows_both_answers() {
        let font = test_font();
        let card = WindowQuestion::Archive(confirmation(&[
            ArchiveConcern::Working,
            ArchiveConcern::Building,
            ArchiveConcern::Uncommitted,
            ArchiveConcern::Conflict,
            ArchiveConcern::Unaccepted,
        ]));
        for (width, height) in [(320, 200), (640, 240), (200, 160)] {
            let layout = archive_confirmation_layout(&font, &card, width, height);
            for button in [layout.archive, layout.cancel] {
                assert!(
                    button.width > 0 && button.height > 0,
                    "an answer vanished at {width}x{height}"
                );
                assert!(
                    button.y >= 0 && button.y + button.height <= i32::try_from(height).unwrap(),
                    "an answer left the window at {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn every_captured_reason_and_outcome_stays_reachable_at_large_text() {
        let font = test_font();
        let mut card = WindowQuestion::Archive(confirmation(&[
            ArchiveConcern::Working,
            ArchiveConcern::Building,
            ArchiveConcern::Uncommitted,
            ArchiveConcern::Conflict,
            ArchiveConcern::Unaccepted,
        ]));
        let original = seeddesk_ui::appearance::current();
        let mut overflowed = false;
        for size in seeddesk_ui::appearance::TextSize::CHECKED {
            let mut snapshot = original.clone();
            snapshot.preferences.text_size = size;
            seeddesk_ui::appearance::adopt(snapshot);
            for (width, height) in [(INITIAL_WIDTH, INITIAL_HEIGHT), (640, 480)] {
                let theme = mutator_theme();
                let hint_height =
                    theme.metric(theme.spacing().dialogs.archive_confirmation_hint_height);
                let line_height = theme.metric(
                    theme
                        .spacing()
                        .dialogs
                        .archive_confirmation_reason_line_height,
                );
                let text_size = theme.text(theme.typography().dialogs.archive_text);
                *card.scroll_mut() = 0;
                let first = archive_confirmation_layout(&font, &card, width, height);
                overflowed |= first.scrollbar.total > first.scrollbar.visible;
                assert!(first.body.height > 0);
                assert!(first.scrollbar.x >= first.card.x);
                assert!(
                    first.scrollbar.x + scrollbar_width() + SCROLLBAR_GRIP
                        <= first.card.x + first.card.width
                );
                assert!(first.body.y + first.body.height <= first.archive.y - hint_height);
                assert_eq!(
                    first.scrollbar.thumb().is_some(),
                    first.scrollbar.total > first.scrollbar.visible
                );
                *card.scroll_mut() = i32::MAX;
                let last = archive_confirmation_layout(&font, &card, width, height);
                assert_eq!(first.archive, last.archive);
                assert_eq!(first.cancel, last.cancel);
                assert_eq!(
                    last.scrollbar.offset,
                    (last.scrollbar.total - last.scrollbar.visible).max(0)
                );
                let lines = archive_confirmation_reason_lines(&font, &card, width);
                let baseline =
                    last.body.y + lines.len() as i32 * line_height - last.scrollbar.offset as i32;
                let descent = lines
                    .last()
                    .unwrap()
                    .chars()
                    .map(|ch| (-font.metrics(ch, text_size).ymin).max(0))
                    .max()
                    .unwrap_or(0);
                assert!(
                    baseline + descent <= last.body.y + last.body.height,
                    "the last baseline and descenders stay inside the body at maximum offset"
                );
                *card.scroll_mut() = 0;
            }
        }
        assert!(
            overflowed,
            "large type needs scrolling for the full captured explanation"
        );
        seeddesk_ui::appearance::adopt(original);
    }

    #[test]
    fn only_the_archive_answer_archives_and_every_miss_keeps_the_chat() {
        let font = test_font();
        let card = WindowQuestion::Archive(confirmation(&[ArchiveConcern::Working]));
        let layout = archive_confirmation_layout(&font, &card, INITIAL_WIDTH, INITIAL_HEIGHT);
        let press = |position| {
            archive_confirmation_press(&font, &card, position, INITIAL_WIDTH, INITIAL_HEIGHT)
        };
        let center = |area: Area| {
            (
                f64::from(area.x + area.width / 2),
                f64::from(area.y + area.height / 2),
            )
        };
        assert_eq!(press(center(layout.archive)), ClickTarget::ConfirmArchive);
        assert_eq!(
            press(center(layout.cancel)),
            ClickTarget::DeclineWindowQuestion
        );
        assert_eq!(
            press((
                f64::from(layout.card.x + layout.card.width / 2),
                f64::from(layout.card.y + 8)
            )),
            ClickTarget::WindowQuestionCard,
            "the card's own text keeps the press without answering"
        );
        for outside in [
            (4.0, 4.0),
            (f64::from(INITIAL_WIDTH - 1), f64::from(INITIAL_HEIGHT - 1)),
            (f64::from(layout.card.x - 2), f64::from(layout.card.y + 20)),
            (f64::NAN, 10.0),
        ] {
            assert_eq!(
                press(outside),
                ClickTarget::DismissWindowQuestion,
                "a press at {outside:?} must keep the chat"
            );
        }
    }

    /// Every point that reaches an answer lies inside the box that answer is
    /// drawn in, so the source inspector can report the region it acted for.
    #[test]
    fn every_point_of_an_answer_presses_that_answer() {
        let font = test_font();
        let card = WindowQuestion::Archive(confirmation(&[ArchiveConcern::Unmerged]));
        let layout = archive_confirmation_layout(&font, &card, INITIAL_WIDTH, INITIAL_HEIGHT);
        for (area, expected) in [
            (layout.archive, ClickTarget::ConfirmArchive),
            (layout.cancel, ClickTarget::DeclineWindowQuestion),
        ] {
            for x in [area.x, area.x + area.width / 2, area.x + area.width - 1] {
                for y in [area.y, area.y + area.height / 2, area.y + area.height - 1] {
                    let position = (f64::from(x), f64::from(y));
                    assert_eq!(
                        archive_confirmation_press(
                            &font,
                            &card,
                            position,
                            INITIAL_WIDTH,
                            INITIAL_HEIGHT
                        ),
                        expected,
                        "the answer did not take its own pixel at {position:?}"
                    );
                    assert!(area.contains(position.0, position.1));
                }
            }
        }
    }

    /// Both answers are release-activated buttons, so they light under the
    /// pointer and a press that slides off them does nothing.
    #[test]
    fn both_answers_are_buttons_and_the_shade_is_not() {
        for target in [
            ClickTarget::ConfirmArchive,
            ClickTarget::AllowPathWriting,
            ClickTarget::DeclineWindowQuestion,
        ] {
            assert!(
                target.is_button(),
                "{target:?} must light under the pointer"
            );
        }
        for target in [
            ClickTarget::WindowQuestionCard,
            ClickTarget::DismissWindowQuestion,
        ] {
            assert!(!target.is_button(), "{target:?} is not a control");
        }
    }
}

//! QR review modal opened only via Read QR codes; payloads are inert text shown whole with
//! invisible/bidi characters escaped via [`seeddesk_app_widgets::hidden_characters`].
//! Copy places the exact payload (including empty) on the clipboard without auto-opening/copying;
//! unreadable codes offer no Copy and empty codes are distinguished from none.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::keys::Key;
use seeddesk_app_widgets::scroll_view::{ScrollView, Wheel};
use seeddesk_app_window::shell::{self, PointerEventKind};
use seeddesk_ui::{ButtonInteraction, ButtonState};

use crate::app::qr_review::{CopyState, RequestError};
use crate::app::App;
use crate::messages;
use crate::qr::{Code, CopyTarget, Failure, Results, State};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Close,
    Cancel,
    Previous,
    Next,
    Copy,
}

impl Answer {
    pub fn label(self) -> &'static str {
        messages::text(match self {
            Self::Close => "Close",
            Self::Cancel => "Cancel",
            Self::Previous => "Previous code",
            Self::Next => "Next code",
            Self::Copy => "Copy",
        })
    }
}

#[derive(Default)]
pub struct QrPanel {
    shown: usize,
    scroll: ScrollView,
    buttons: ButtonInteraction<Answer>,
    hover: Option<Answer>,
    focus: Option<usize>,
    /// What a press on **Copy** took hold of when it started: that exact
    /// code of that exact result, kept until the press is let go.
    pressed: Option<CopyTarget>,
}

/// The panel as laid out: the shared dialog in the window's logical pixels,
/// which painting, pointer input and inspection all use, and which answer each
/// button is.
pub struct Placed {
    pub frame: dialog::Placed,
    pub answers: Vec<Answer>,
}

fn results(state: &State) -> Option<&Results> {
    match state {
        State::Single(results) | State::Multiple(results) => Some(results),
        _ => None,
    }
}

/// Escape bidi overrides and invisible characters to prevent text spoofing or hidden content.
/// The two characters that end a line in a contact card or a payment end it as one.
fn visible(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' if characters.peek() == Some(&'\n') => {}
            '\n' => shown.push_str("↵\n"),
            '\t' => shown.push('⇥'),
            '\0' => shown.push('␀'),
            c if c.is_control() || seeddesk_app_widgets::hidden_characters::is_hidden(c) => {
                shown.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
            }
            c => shown.push(c),
        }
    }
    shown
}

impl QrPanel {
    /// Turn to another code, from its beginning and with Enter giving that code's own answer.
    fn show(&mut self, index: usize) {
        self.shown = index;
        self.scroll.reset();
        self.focus = None;
    }

    pub fn is_open(state: &State) -> bool {
        !matches!(state, State::Idle | State::Cancelled)
    }

    /// The answers offered now, in the order they stand.
    pub fn answers(&self, state: &State) -> Vec<Answer> {
        match state {
            State::Idle | State::Cancelled => Vec::new(),
            State::Loading { .. } | State::Pending { .. } => vec![Answer::Cancel],
            State::NoneFound { .. } | State::Failed { .. } => vec![Answer::Close],
            State::Single(results) | State::Multiple(results) => {
                let mut answers = vec![Answer::Close];
                if results.codes().len() > 1 {
                    answers.extend([Answer::Previous, Answer::Next]);
                }
                if results.copy_target(self.index(results)).is_some() {
                    answers.push(Answer::Copy);
                }
                answers
            }
        }
    }

    /// The answer Enter gives: the last one, or where that cannot be given, as on the last code
    /// when it cannot be read, the first, which closes the panel.
    fn primary(&self, state: &State, answers: &[Answer]) -> usize {
        let last = answers.len().saturating_sub(1);
        match answers.get(last) {
            Some(answer) if self.answer_enabled(state, *answer) => last,
            _ => 0,
        }
    }

    fn index(&self, results: &Results) -> usize {
        self.shown.min(results.codes().len().saturating_sub(1))
    }

    pub fn answer_enabled(&self, state: &State, answer: Answer) -> bool {
        match (answer, results(state)) {
            (Answer::Previous, Some(results)) => self.index(results) > 0,
            (Answer::Next, Some(results)) => self.index(results) + 1 < results.codes().len(),
            _ => true,
        }
    }

    pub fn words(&self, app: &App) -> (String, String) {
        let text = |key| crate::messages::text(key).to_owned();
        match app.qr_state() {
            State::Idle | State::Cancelled => (String::new(), String::new()),
            State::Loading { .. } | State::Pending { .. } => (
                text("Reading QR codes…"),
                text("Paint reads the selection, or the whole picture when nothing is selected. The picture is not changed."),
            ),
            State::NoneFound { .. } => (
                text("No QR code found"),
                text("Nothing in the picture or the selection was recognised as a QR code."),
            ),
            State::Failed { reason, .. } => {
                let heading = match reason {
                    Failure::InvalidSnapshot => text("This picture cannot be read for QR codes."),
                    Failure::NoMemory => text("There is not enough memory to read QR codes in this picture."),
                    Failure::Cancelled => text("Reading QR codes was cancelled."),
                    Failure::WorkerStopped => text("The QR reader stopped before it finished."),
                    Failure::Provider(_) => text("The QR reader reported a problem."),
                };
                let detail = match reason {
                    Failure::Provider(detail) => format!("{heading}\n{detail}"),
                    _ => heading,
                };
                (text("QR codes could not be read"), detail)
            }
            State::Single(results) | State::Multiple(results) => {
                let index = self.index(results);
                let count = results.codes().len();
                let title = if count > 1 {
                    crate::messages::format(
                        "QR code {number} of {count}",
                        &[
                            ("number", &seeddesk_app_services::regional::integer(index + 1)),
                            ("count", &seeddesk_app_services::regional::integer(count)),
                        ],
                    )
                } else {
                    text("QR code")
                };
                let mut body = match results.codes().get(index) {
                    Some(Code::Text(content)) if content.is_empty() => {
                        text("This code holds empty text.")
                    }
                    Some(Code::Text(content)) => visible(content),
                    Some(Code::Unreadable) | None => {
                        text("This code was found but could not be read as text.")
                    }
                };
                let copied = results.copy_target(index);
                let receipt = match app.qr_copy_state() {
                    CopyState::Pending(target) if Some(target) == copied.as_ref() => {
                        Some(text("Copying…"))
                    }
                    CopyState::Copied(target) if Some(target) == copied.as_ref() => {
                        let marked = matches!(
                            results.codes().get(index),
                            Some(Code::Text(content)) if visible(content) != *content
                        );
                        Some(text(if marked {
                            "Copied the original text, including the marked characters."
                        } else {
                            "Copied to the clipboard."
                        }))
                    }
                    CopyState::Failed(target) if Some(target) == copied.as_ref() => Some(text(
                        "The clipboard did not take this text. Copy again to retry; the picture is unchanged.",
                    )),
                    _ => None,
                };
                if let Some(receipt) = receipt {
                    body.push_str("\n\n");
                    body.push_str(&receipt);
                }
                (title, body)
            }
        }
    }

    fn dialog_spec<'a>(
        &self,
        title: &'a str,
        message: &'a str,
        buttons: &'a [dialog::Button<'a>],
        with_focus: bool,
    ) -> dialog::Spec<'a> {
        let spec = dialog::Spec::new(title, message, buttons)
            .scrollable()
            .scrolled(self.scroll.offset());
        if with_focus {
            spec.focused(self.focus)
        } else {
            spec
        }
    }

    pub fn layout(&self, app: &App, text: &Text, window: Rect) -> Option<Placed> {
        if !Self::is_open(app.qr_state()) {
            return None;
        }
        let answers = self.answers(app.qr_state());
        let buttons = buttons(&answers, self.primary(app.qr_state(), &answers));
        let (title, message) = self.words(app);
        let frame = dialog::layout(
            window,
            text,
            &self.dialog_spec(&title, &message, &buttons, true),
            &dialog::DialogStyle::standard(),
        );
        Some(Placed { frame, answers })
    }

    pub fn paint(
        &self,
        app: &App,
        canvas: &mut seeddesk_app_drawing::canvas::Canvas,
        text: &Text,
        placed: &Placed,
        state: impl Fn(Answer) -> ButtonState,
    ) {
        let buttons = buttons(
            &placed.answers,
            self.primary(app.qr_state(), &placed.answers),
        );
        let (title, message) = self.words(app);
        dialog::paint(
            canvas,
            text,
            &placed.frame,
            &self.dialog_spec(&title, &message, &buttons, true),
            &dialog::DialogStyle::standard(),
            |index| {
                placed
                    .answers
                    .get(index)
                    .map_or(ButtonState::Idle, |answer| {
                        if self.answer_enabled(app.qr_state(), *answer) {
                            state(*answer)
                        } else {
                            ButtonState::Disabled
                        }
                    })
            },
        );
    }

    /// The answer at a point of the window, in logical pixels.
    pub fn answer_at(placed: &Placed, x: f64, y: f64) -> Option<Answer> {
        placed
            .frame
            .buttons
            .iter()
            .zip(&placed.answers)
            .find(|(rect, _)| rect.holds(x, y))
            .map(|(_, answer)| *answer)
    }
}

fn buttons(answers: &[Answer], primary: usize) -> Vec<dialog::Button<'static>> {
    answers
        .iter()
        .enumerate()
        .map(|(index, answer)| {
            if index == primary {
                dialog::Button::primary(answer.label())
            } else {
                dialog::Button::plain(answer.label())
            }
        })
        .collect()
}

impl App {
    /// **Read QR codes**: a deliberate decode of the selection or the whole
    /// picture. Unsettled drafts refuse it with a reason and change nothing.
    pub fn read_qr_codes(&mut self) {
        self.qr_panel = QrPanel::default();
        match self.qr_request() {
            Ok(_) => {}
            Err(RequestError::PendingEdits) => self.report_trouble(messages::plain(
                "Put down or finish what you are drawing or moving, then read QR codes again.",
            )),
            Err(RequestError::Snapshot(_)) => {
                self.report_trouble(messages::plain("This picture cannot be read for QR codes."))
            }
        }
    }

    pub fn qr_answer_pressed(&mut self, answer: Answer) {
        self.qr_panel.pressed = match (answer, results(self.qr_state())) {
            (Answer::Copy, Some(results)) => results.copy_target(self.qr_panel.index(results)),
            _ => None,
        };
    }

    pub fn qr_answer(&mut self, answer: Answer) {
        let pressed = self.qr_panel.pressed.take();
        match answer {
            Answer::Close | Answer::Cancel => {
                self.qr_cancel();
                self.qr_panel = QrPanel::default();
            }
            Answer::Previous => {
                self.qr_panel.show(self.qr_panel.shown.saturating_sub(1));
            }
            Answer::Next => {
                let count = results(self.qr_state()).map_or(0, |results| results.codes().len());
                if self.qr_panel.shown + 1 < count {
                    self.qr_panel.show(self.qr_panel.shown + 1);
                }
            }
            Answer::Copy => {
                // A key gives Copy without a press: it takes the code on
                // show at that moment.
                let target = pressed.or_else(|| {
                    results(self.qr_state())
                        .and_then(|results| results.copy_target(self.qr_panel.index(results)))
                });
                if let Some(target) = target {
                    self.qr_copy(target);
                }
            }
        }
    }
}

const ANSWER_START: u32 = 0x2000_0000;
const ANSWERS: [Answer; 5] = [
    Answer::Close,
    Answer::Cancel,
    Answer::Previous,
    Answer::Next,
    Answer::Copy,
];

impl QrPanel {
    pub fn hovered_state(&self, app: &App) -> Option<ButtonState> {
        self.hover.map(|answer| {
            self.buttons.state(
                &answer,
                self.hover.as_ref(),
                self.answer_enabled(app.qr_state(), answer),
            )
        })
    }

    pub fn inspect(
        &self,
        app: &App,
        text: &Text,
        hierarchy: &mut seeddesk_app_drawing::widget::Hierarchy,
        x: f64,
        y: f64,
    ) -> bool {
        let Some(placed) = app.qr_panel_layout(text) else {
            return false;
        };
        let mut buttons = buttons(
            &placed.answers,
            self.primary(app.qr_state(), &placed.answers),
        );
        for (button, answer) in buttons.iter_mut().zip(&placed.answers) {
            button.enabled = self.answer_enabled(app.qr_state(), *answer);
        }
        let (title, message) = self.words(app);
        let source = seeddesk_app_drawing::widget_source!(Definition);
        let action = seeddesk_app_drawing::widget_source!(Action);
        dialog::inspect(
            hierarchy,
            &placed.frame,
            &self.dialog_spec(&title, &message, &buttons, false),
            x,
            y,
            &[source],
            &[action],
        );
        true
    }
}

impl App {
    pub fn qr_panel_layout(&self, text: &Text) -> Option<Placed> {
        self.qr_panel.layout(self, text, self.layout().window)
    }

    pub fn paint_qr_panel(&self, text: &Text, canvas: &mut seeddesk_app_drawing::canvas::Canvas) {
        if let Some(placed) = self.qr_panel_layout(text) {
            self.qr_panel.paint(self, canvas, text, &placed, |answer| {
                self.qr_panel
                    .buttons
                    .state(&answer, self.qr_panel.hover.as_ref(), true)
            });
        }
    }

    pub fn qr_panel_commands(&self) -> seeddesk_app_documents::commands::Table<u32> {
        use seeddesk_app_documents::commands::{Command, Shortcut, Table};
        use seeddesk_app_drawing::icon::Common;
        Table::new(
            self.qr_panel
                .answers(self.qr_state())
                .into_iter()
                .map(|answer| {
                    let index = ANSWERS
                        .iter()
                        .position(|candidate| *candidate == answer)
                        .unwrap();
                    let command = Command::new(
                        ANSWER_START + index as u32,
                        answer.label(),
                        if answer == Answer::Copy {
                            Common::Copy
                        } else {
                            Common::Close
                        },
                    )
                    .enabled(self.qr_panel.answer_enabled(self.qr_state(), answer));
                    if answer == Answer::Copy {
                        command
                            .shortcut(Shortcut::letter('c').ctrl())
                            .shortcut(Shortcut::letter('c').ctrl().shift())
                    } else {
                        command
                    }
                }),
        )
    }

    pub fn qr_panel_command(&mut self, action: u32) -> bool {
        let Some(answer) = action
            .checked_sub(ANSWER_START)
            .and_then(|index| ANSWERS.get(index as usize))
            .copied()
        else {
            return false;
        };
        if !self.qr_panel.answers(self.qr_state()).contains(&answer)
            || !self.qr_panel.answer_enabled(self.qr_state(), answer)
        {
            return false;
        }
        self.qr_answer_pressed(answer);
        self.qr_answer(answer);
        self.repaint.whole();
        true
    }

    pub fn qr_panel_key(&mut self, key: &shell::Key<'_>, text: &Text) {
        let Some(placed) = self.qr_panel_layout(text) else {
            return;
        };
        let press = key.press();
        // Ctrl+C copies the code on show wherever the keyboard is.
        let command = self
            .qr_panel_commands()
            .matching(&press, key.keysym())
            .map(|command| command.action);
        if let Some(command) = command {
            if !key.repeat {
                self.qr_panel_command(command);
            }
            return;
        }
        let answer = match press.named {
            Some(Key::Escape) => Some(Answer::Cancel),
            Some(Key::Enter) if !key.repeat => self
                .qr_panel
                .focus
                .and_then(|index| placed.answers.get(index).copied())
                .or_else(|| {
                    let primary = self.qr_panel.primary(self.qr_state(), &placed.answers);
                    placed.answers.get(primary).copied()
                }),
            Some(Key::Left) if !key.repeat => Some(Answer::Previous),
            Some(Key::Right) if !key.repeat => Some(Answer::Next),
            Some(Key::Tab) => {
                let count = placed.answers.len();
                if count > 0 {
                    let next = match self.qr_panel.focus {
                        Some(index) if press.modifiers.shift => (index + count - 1) % count,
                        Some(index) => (index + 1) % count,
                        None if press.modifiers.shift => count - 1,
                        None => 0,
                    };
                    self.qr_panel.focus = Some(next);
                }
                None
            }
            Some(named) => {
                self.qr_panel.scroll.key(
                    named,
                    placed.frame.message_line_height,
                    placed.frame.message_extent,
                );
                None
            }
            _ => None,
        };
        if let Some(answer) = answer.filter(|a| {
            *a == Answer::Cancel
                || (placed.answers.contains(a) && self.qr_panel.answer_enabled(self.qr_state(), *a))
        }) {
            self.qr_answer_pressed(answer);
            self.qr_answer(answer);
        }
        self.repaint.whole();
    }

    pub fn qr_panel_pointer(&mut self, event: &shell::PointerEvent, text: &Text) {
        let Some(placed) = self.qr_panel_layout(text) else {
            return;
        };
        let (x, y) = event.position;
        let target = QrPanel::answer_at(&placed, x, y)
            .filter(|answer| self.qr_panel.answer_enabled(self.qr_state(), *answer));
        self.qr_panel.scroll.clamp(placed.frame.message_extent);
        self.qr_panel.hover = target;
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.qr_panel.scroll.drag(
                    placed.frame.message_bar,
                    x,
                    y,
                    placed.frame.message_extent,
                );
            }
            PointerEventKind::Leave { .. } => {
                self.qr_panel.buttons.cancel();
                self.qr_panel.pressed = None;
                self.qr_panel.hover = None;
                self.qr_panel.scroll.release();
            }
            PointerEventKind::Axis { vertical, .. } => {
                self.qr_panel.scroll.wheel(
                    Wheel::of(vertical),
                    placed.frame.message_line_height.saturating_mul(3),
                    1.0,
                    placed.frame.message_extent,
                );
            }
            PointerEventKind::Press { button, .. } if *button == shell::BTN_LEFT => {
                self.qr_panel.scroll.press(
                    placed.frame.message_bar,
                    x,
                    y,
                    placed.frame.message_extent,
                );
                self.qr_panel.buttons.press(target);
                self.qr_panel.focus = target
                    .and_then(|a| placed.answers.iter().position(|candidate| *candidate == a));
                self.qr_panel.pressed = None;
                if let Some(answer) = target {
                    self.qr_answer_pressed(answer);
                }
            }
            PointerEventKind::Release { button, .. } if *button == shell::BTN_LEFT => {
                self.qr_panel.scroll.release();
                if let Some(answer) = self.qr_panel.buttons.release(target.as_ref()) {
                    // A pointer Copy must retain the exact press token; only a
                    // keyboard activation is allowed to capture a new target.
                    if answer != Answer::Copy || self.qr_panel.pressed.is_some() {
                        self.qr_answer(answer);
                    }
                }
                self.qr_panel.pressed = None;
            }
            _ => {}
        }
        self.repaint.whole();
    }
}

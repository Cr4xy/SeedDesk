//! Single-purpose dialog for one desktop ticket; never alters resource bytes, opens a browser,
//! watches dirs, or handles file-manager requests. Closes on cancel or confirmed handoff unless a
//! save warning remains to be read.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use seeddesk_app_file_browser::canvas::Canvas;
use seeddesk_app_file_browser::controls::{self, CheckBoxStyle};
use seeddesk_app_file_browser::geom::Rect;
use seeddesk_app_file_browser::owned_work::RunWorkers;
use seeddesk_app_file_browser::resource_choice::{Handler, Question, Remember, Resource};
use seeddesk_app_file_browser::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_app_file_browser::shell::{
    self, calloop::channel, Application, CursorShape, Desk, Frame, Key, NoFields, PointerEvent,
    PointerEventKind, Shell, WindowId, BTN_LEFT,
};
use seeddesk_app_file_browser::text::Text;
use seeddesk_app_file_browser::widget::{Hierarchy, WidgetInspectionPayload, WidgetSource};
use seeddesk_app_file_browser::{
    choice, dialog, hidden_characters,
    scrollbar::{self, Scrollbar},
    theme, widget_source,
};
use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_ui::ButtonState;

use crate::chooser_locale as locale;
use crate::resource_choice_backend::{Backend, Command, State};

#[cfg(test)]
#[path = "resource_choice_window_tests.rs"]
mod tests;

const WIDTH: i32 = 560;
const HEIGHT: i32 = 480;
const MINIMUM_WIDTH: u32 = 400;
const MINIMUM_HEIGHT: u32 = 320;
const DOUBLE_PRESS_MS: u32 = 400;
const PATH_START_SHOWN: usize = 60;
const PATH_END_SHOWN: usize = 160;

const DEFINITION: WidgetSource = widget_source!(Definition);
const ACTION: WidgetSource = widget_source!(Action);

pub fn run(ticket: &str) -> Result<(), Box<dyn std::error::Error>> {
    let workers = RunWorkers::default();
    let window = shell::Window::new(locale::text("Open with"), WIDTH, HEIGHT)
        .minimum(MINIMUM_WIDTH, MINIMUM_HEIGHT);
    let ticket = ticket.to_owned();
    let owned = workers.clone();
    let result = shell::run(
        seeddesk_app_ui::this_application!(),
        window,
        move |desk: &mut Desk<ChoiceWindow>, window| {
            ChoiceWindow::open(desk, window, &ticket, owned)
        },
    );
    // The window is gone before the last exchange — a cancel, an
    // acknowledgement — is waited for.
    workers.finish();
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Cancel,
    Open,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Programs,
    Remember,
    Answer(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Program(usize),
    Remember,
    Answer(usize),
}

struct Words {
    title: &'static str,
    message: String,
    note: Option<String>,
    complaint: Option<String>,
    answers: Vec<(Answer, dialog::Button<'static>)>,
}

pub struct ChoiceWindow {
    backend: Backend,
    window: WindowId,
    text: Text,
    size: (i32, i32),
    remember: bool,
    focus: Focus,
    hovered: Option<Hit>,
    pressed: Option<Hit>,
    programs: ScrollView,
    message: ScrollView,
    /// Whether a program was ever asked for, so a later cancel cannot
    /// promise that nothing was opened.
    handed_off: bool,
    last_release: Option<(usize, u32)>,
    refused: Option<String>,
    acknowledged: bool,
    closing: bool,
    preselected: bool,
}

impl ChoiceWindow {
    fn open(
        desk: &mut Desk<Self>,
        window: WindowId,
        ticket: &str,
        workers: RunWorkers,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        // The worker's answers arrive on the loop; the turn they wake ends
        // in `poll`, which reads them.
        let (ring, rung) = channel::channel::<()>();
        desk.handle()
            .insert_source(rung, |_, _, _: &mut Shell<Self>| {})
            .map_err(|error| format!("cannot listen for the application choice: {error}"))?;
        let ring = Mutex::new(ring);
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Ok(ring) = ring.lock() {
                let _ = ring.send(());
            }
        });
        let mut backend = Backend::new(ticket, workers, wake)?;
        let refused = backend.command(Command::Claim).err();
        Ok(Self {
            backend,
            window,
            text: Text::new()?,
            size: (WIDTH, HEIGHT),
            remember: false,
            focus: Focus::Programs,
            hovered: None,
            pressed: None,
            programs: ScrollView::new(),
            message: ScrollView::new(),
            handed_off: false,
            last_release: None,
            refused,
            acknowledged: false,
            closing: false,
            preselected: false,
        })
    }

    fn question(&self) -> Option<&Question> {
        match &self.backend.state {
            State::Choosing { question, .. } | State::HandingOff { question } => Some(question),
            _ => None,
        }
    }

    fn selected(&self) -> Option<usize> {
        match &self.backend.state {
            State::Choosing { selected, .. } => *selected,
            _ => None,
        }
    }

    fn choosing(&self) -> bool {
        matches!(self.backend.state, State::Choosing { .. }) && !self.backend.busy()
    }

    fn finished(&self) -> bool {
        matches!(
            self.backend.state,
            State::Completed { .. } | State::Failed { .. } | State::Cancelled
        )
    }

    fn words(&self) -> Words {
        let open = |enabled| {
            (
                Answer::Open,
                dialog::Button::primary(locale::text("Open")).enabled(enabled),
            )
        };
        let cancel = (
            Answer::Cancel,
            dialog::Button::plain(locale::text("Cancel")),
        );
        let close = vec![(
            Answer::Close,
            dialog::Button::primary(locale::text("Close")),
        )];
        let said = |key| locale::text(key).to_owned();
        let (title, message, note, complaint, answers) = match &self.backend.state {
            State::Loading => (
                "Open with",
                said("Reading what is to be opened…"),
                None,
                None,
                vec![cancel, open(false)],
            ),
            State::Choosing {
                question, selected, ..
            } => (
                "Open with",
                describe(question),
                if question.handlers.is_empty() {
                    Some(said("No installed program says it can open this."))
                } else {
                    left_out(question)
                },
                None,
                vec![cancel, open(selected.is_some() && !self.backend.busy())],
            ),
            State::HandingOff { question } => (
                "Opening…",
                describe(question),
                Some(said("Handing it to the program you chose…")),
                None,
                vec![cancel, open(false)],
            ),
            State::Completed {
                application,
                saved,
                warning,
            } => (
                "Handed over",
                locale::format(
                    if *saved {
                        "SeedDesk handed it to {application}. Your choice is saved for these from now on."
                    } else {
                        "SeedDesk handed it to {application}."
                    },
                    &[("application", application)],
                ),
                None,
                warning.clone(),
                close,
            ),
            State::Cancelled => (
                "Cancelled",
                said(if self.handed_off {
                    "Cancelled. The program may already have been handed it, and may still open it."
                } else {
                    "Nothing was handed to a program."
                }),
                None,
                None,
                close,
            ),
            State::Failed { reason } => (
                "Open with",
                said("This did not finish as asked:"),
                None,
                Some(reason.clone()),
                close,
            ),
        };
        Words {
            title: locale::text(title),
            message,
            note,
            complaint: self.refused.clone().or(complaint),
            answers,
        }
    }

    fn content(&self) -> dialog::Content {
        let Some(question) = self.question().filter(|q| !q.handlers.is_empty()) else {
            return dialog::Content::NONE;
        };
        let row = theme::row_height();
        let count = i32::try_from(question.handlers.len()).unwrap_or(i32::MAX / row.max(1));
        let check = self.remember_room();
        dialog::Content::between(
            row * count.min(3) + check,
            row.saturating_mul(count) + check,
        )
    }

    fn with_layout<R>(
        &self,
        body: impl FnOnce(&Words, &dialog::Spec<'_>, &dialog::Placed) -> R,
    ) -> R {
        let words = self.words();
        let buttons: Vec<_> = words.answers.iter().map(|(_, button)| *button).collect();
        let spec = dialog::Spec::new(words.title, &words.message, &buttons)
            .width((self.size.0 - 24).max(1))
            .scrollable()
            .scrolled(self.message.offset())
            .note(words.note.as_deref())
            .complaint(words.complaint.as_deref())
            .steady(1)
            .content(self.content())
            .focused(match self.focus {
                Focus::Answer(index) => Some(index),
                _ => None,
            });
        let placed = dialog::layout(
            Rect::new(0, 0, self.size.0, self.size.1),
            &self.text,
            &spec,
            &dialog::DialogStyle::standard(),
        );
        body(&words, &spec, &placed)
    }

    /// What the box under the programs takes, which is nothing where it is not offered.
    fn remember_room(&self) -> i32 {
        if self.offers_remember() {
            theme::row_height() + theme::role_gap()
        } else {
            0
        }
    }

    /// The programs, and the room beside them for the scrollbar, which is kept either way.
    fn list(&self, content: Rect) -> (Rect, Rect) {
        let (list, _) = content.split_bottom(self.remember_room());
        list.split_right(theme::role_scrollbar_width())
    }

    fn extent(&self, content: Rect) -> Extent {
        let shown = self.list(content).0.height / theme::row_height().max(1);
        Extent::new(
            self.question()
                .map_or(0, |question| question.handlers.len()),
            usize::try_from(shown).unwrap_or(0).max(1),
        )
    }

    fn program_bar(&self, content: Rect) -> Scrollbar {
        let extent = self.extent(content);
        if extent.scrolls() {
            self.programs.bar(self.list(content).1, extent).inset(2)
        } else {
            Scrollbar::NONE
        }
    }

    fn program_rows(&self, content: Rect) -> Vec<(usize, Rect)> {
        let row = theme::row_height();
        let list = self.list(content).0;
        let extent = self.extent(content);
        let first = self.programs.within(extent);
        (first..extent.content)
            .take(extent.viewport)
            .zip(0..)
            .map(|(index, line)| {
                (
                    index,
                    Rect::new(list.x, list.y + line * row, list.width, row),
                )
            })
            .collect()
    }

    fn offers_remember(&self) -> bool {
        self.question()
            .is_some_and(|q| !q.handlers.is_empty() && q.remember.offers_always())
    }

    fn remember_row(&self, content: Rect) -> Option<Rect> {
        let row = theme::row_height();
        (self.offers_remember() && !content.is_empty()).then_some(Rect::new(
            content.x,
            content.bottom() - row,
            content.width,
            row,
        ))
    }

    fn hit(&self, x: f64, y: f64) -> Option<Hit> {
        self.with_layout(|_, _, placed| {
            if let Some(index) = placed.button_at(x, y) {
                return Some(Hit::Answer(index));
            }
            if self
                .remember_row(placed.content)
                .is_some_and(|row| row.holds(x, y))
            {
                return Some(Hit::Remember);
            }
            self.program_rows(placed.content)
                .into_iter()
                .find(|(_, row)| row.holds(x, y))
                .map(|(index, _)| Hit::Program(index))
        })
    }

    fn enabled(&self, hit: Hit) -> bool {
        match hit {
            Hit::Program(_) | Hit::Remember => self.choosing(),
            Hit::Answer(index) => self
                .words()
                .answers
                .get(index)
                .is_some_and(|(_, button)| button.enabled),
        }
    }

    fn state_of(&self, hit: Hit) -> ButtonState {
        ButtonState::from_pointer(
            self.enabled(hit),
            self.hovered == Some(hit),
            self.pressed == Some(hit),
        )
    }

    fn highlight(&mut self, index: usize) {
        match self
            .backend
            .select(index, self.remember && self.offers_remember())
        {
            Ok(()) => {
                self.refused = None;
                self.keep_in_view(index);
            }
            Err(reason) => self.refused = Some(reason),
        }
    }

    fn keep_in_view(&mut self, index: usize) {
        let extent = self.with_layout(|_, _, placed| self.extent(placed.content));
        self.programs.reveal(index, 1, extent);
    }

    fn toggle_remember(&mut self) {
        if !self.choosing() || !self.offers_remember() {
            return;
        }
        self.remember = !self.remember;
        if let Some(index) = self.selected() {
            self.highlight(index);
        }
    }

    /// Call only from the confirming input event so the compositor issues a launch token.
    fn confirm(&mut self, desk: &mut Desk<Self>) {
        let Some(index) = self.selected() else {
            return;
        };
        match self.backend.confirm_from_input(
            desk,
            self.window,
            index,
            self.remember && self.offers_remember(),
        ) {
            Ok(()) => {
                self.refused = None;
                self.handed_off = true;
            }
            Err(reason) => self.refused = Some(reason),
        }
    }

    fn answer(&mut self, desk: &mut Desk<Self>, answer: Answer) {
        match answer {
            Answer::Open => self.confirm(desk),
            Answer::Cancel | Answer::Close => self.leave(desk),
        }
    }

    fn leave(&mut self, desk: &mut Desk<Self>) {
        self.settle();
        if !self.closing {
            self.closing = true;
            desk.close(self.window);
        }
    }

    fn settle(&mut self) {
        match self.backend.state {
            State::Completed { .. } | State::Failed { .. } => {
                if !self.acknowledged {
                    self.acknowledged = true;
                    let _ = self.backend.command(Command::Acknowledge);
                }
            }
            State::Cancelled => {}
            State::Loading | State::Choosing { .. } | State::HandingOff { .. } => {
                let _ = self.backend.command(Command::Cancel);
            }
        }
    }

    fn ring(&self) -> Vec<Focus> {
        let mut ring = Vec::new();
        if self.choosing() && self.question().is_some_and(|q| !q.handlers.is_empty()) {
            ring.push(Focus::Programs);
            if self.offers_remember() {
                ring.push(Focus::Remember);
            }
        }
        for (index, (_, button)) in self.words().answers.iter().enumerate() {
            if button.enabled {
                ring.push(Focus::Answer(index));
            }
        }
        ring
    }

    fn step_focus(&mut self, backwards: bool) {
        let ring = self.ring();
        if ring.is_empty() {
            return;
        }
        let at = ring.iter().position(|focus| *focus == self.focus);
        let next = match (at, backwards) {
            (None, _) => 0,
            (Some(at), false) => (at + 1) % ring.len(),
            (Some(at), true) => (at + ring.len() - 1) % ring.len(),
        };
        self.focus = ring[next];
    }

    fn move_highlight(&mut self, by: isize) {
        let Some(count) = self.question().map(|q| q.handlers.len()) else {
            return;
        };
        if count == 0 || !self.choosing() {
            return;
        }
        let index = match self.selected() {
            None if by < 0 => count - 1,
            None => 0,
            Some(at) => at.saturating_add_signed(by).min(count - 1),
        };
        self.focus = Focus::Programs;
        self.highlight(index);
    }

    fn paint_content(&self, canvas: &mut Canvas, content: Rect) {
        let Some(question) = self.question() else {
            return;
        };
        let selected = self.selected();
        for (index, area) in self.program_rows(content) {
            let Some(handler) = question.handlers.get(index) else {
                continue;
            };
            let chosen = selected == Some(index);
            choice::radio(
                canvas,
                &self.text,
                area,
                &program_label(handler),
                chosen,
                self.state_of(Hit::Program(index)),
                &choice::RadioStyle::standard().focused(self.focus == Focus::Programs && chosen),
            );
        }
        let bar = self.program_bar(content);
        let style = scrollbar::Look::standard();
        bar.paint(
            canvas,
            if self.programs.held() {
                style.lit()
            } else {
                style
            },
        );
        if let Some(area) = self.remember_row(content) {
            controls::styled_check_box(
                canvas,
                &self.text,
                area,
                &remember_label(question),
                self.remember,
                self.state_of(Hit::Remember),
                &CheckBoxStyle::standard().focused(self.focus == Focus::Remember),
            );
        }
    }

    fn at(&self, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
        let mut hierarchy = Hierarchy::new();
        self.with_layout(|words, spec, placed| {
            hierarchy.push_rect(
                words.title,
                "window",
                false,
                Rect::new(0, 0, self.size.0, self.size.1),
                &[DEFINITION],
            );
            if dialog::inspect(&mut hierarchy, placed, spec, x, y, &[DEFINITION], &[ACTION]) {
                return;
            }
            let Some(question) = self.question() else {
                return;
            };
            if let Some(row) = self
                .remember_row(placed.content)
                .filter(|row| row.holds(x, y))
            {
                hierarchy.push_rect(
                    remember_label(question),
                    "checkbox",
                    self.choosing(),
                    row,
                    &[DEFINITION, ACTION],
                );
                return;
            }
            if let Some((index, row)) = self
                .program_rows(placed.content)
                .into_iter()
                .find(|(_, row)| row.holds(x, y))
            {
                if let Some(handler) = question.handlers.get(index) {
                    hierarchy.push_rect(
                        program_label(handler),
                        choice::ROLE,
                        self.choosing(),
                        row,
                        &[DEFINITION, choice::DRAW, ACTION],
                    );
                }
            }
        });
        hierarchy.finish(x, y)
    }
}

impl Application for ChoiceWindow {
    type Fields<'a> = NoFields;
    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        let mut canvas = frame.canvas();
        self.size = canvas.size();
        self.text.set_scale(canvas.scale());
        let (extent, programs) =
            self.with_layout(|_, _, placed| (placed.message_extent, self.extent(placed.content)));
        self.message.clamp(extent);
        self.programs.clamp(programs);
        canvas.fill(
            Rect::new(0, 0, self.size.0, self.size.1),
            theme::role_background(),
        );
        self.with_layout(|words, spec, placed| {
            dialog::paint(
                &mut canvas,
                &self.text,
                placed,
                spec,
                &dialog::DialogStyle::standard(),
                |index| {
                    ButtonState::from_pointer(
                        words
                            .answers
                            .get(index)
                            .is_some_and(|(_, button)| button.enabled),
                        self.hovered == Some(Hit::Answer(index)),
                        self.pressed == Some(Hit::Answer(index)),
                    )
                },
            );
            self.paint_content(&mut canvas, placed.content);
        });
    }

    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        self.size = (width, height);
    }

    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        desk.set_title(self.window, locale::text("Open with"));
        if layout_changed {
            // Whatever the pointer was over or held may have moved from under it.
            self.hovered = None;
            self.pressed = None;
            self.message.release();
            self.programs.release();
            if let Some(index) = self.selected() {
                self.keep_in_view(index);
            }
        }
        desk.redraw(self.window);
    }

    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.text.set_scale(scale);
    }

    fn key(&mut self, desk: &mut Desk<Self>, window: WindowId, key: &Key<'_>) -> bool {
        const TAB: u32 = 0xff09;
        const BACK_TAB: u32 = 0xfe20;
        const RETURN: u32 = 0xff0d;
        const KEYPAD_ENTER: u32 = 0xff8d;
        const ESCAPE: u32 = 0xff1b;
        const SPACE: u32 = 0x20;
        const HOME: u32 = 0xff50;
        const UP: u32 = 0xff52;
        const DOWN: u32 = 0xff54;
        const PAGE_UP: u32 = 0xff55;
        const PAGE_DOWN: u32 = 0xff56;
        const END: u32 = 0xff57;
        let page = self.with_layout(|_, _, placed| self.extent(placed.content).viewport);
        let page = isize::try_from(page).unwrap_or(1);
        match key.keysym() {
            TAB | BACK_TAB => {
                self.step_focus(key.modifiers.shift || key.keysym() == BACK_TAB);
            }
            ESCAPE if !key.repeat => self.leave(desk),
            RETURN | KEYPAD_ENTER | SPACE
                if !key.repeat && matches!(self.focus, Focus::Answer(_)) =>
            {
                if let Focus::Answer(index) = self.focus {
                    if let Some((answer, button)) = self.words().answers.get(index).copied() {
                        if button.enabled {
                            self.answer(desk, answer);
                        }
                    }
                }
            }
            RETURN | KEYPAD_ENTER if !key.repeat => match self.focus {
                Focus::Answer(_) => {}
                Focus::Remember => self.toggle_remember(),
                Focus::Programs if self.finished() => self.leave(desk),
                Focus::Programs => self.confirm(desk),
            },
            SPACE if !key.repeat && self.focus == Focus::Remember => self.toggle_remember(),
            UP => self.move_highlight(-1),
            DOWN => self.move_highlight(1),
            PAGE_UP => self.move_highlight(-page),
            PAGE_DOWN => self.move_highlight(page),
            HOME => self.move_highlight(isize::MIN),
            END => self.move_highlight(isize::MAX),
            _ => return false,
        }
        desk.redraw(window);
        true
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, window: WindowId, event: &PointerEvent) -> bool {
        let (x, y) = event.position;
        let hit = self.hit(x, y);
        let (programs_bar, programs) = self.with_layout(|_, _, placed| {
            (
                self.program_bar(placed.content),
                self.extent(placed.content),
            )
        });
        let (message, bar, extent, line) = self.with_layout(|_, _, placed| {
            (
                placed.message,
                placed.message_bar,
                placed.message_extent,
                placed.message_line_height,
            )
        });
        match &event.kind {
            PointerEventKind::Press { button, .. }
                if *button == BTN_LEFT && self.message.press(bar, x, y, extent) =>
            {
                self.pressed = None;
            }
            PointerEventKind::Press { button, .. }
                if *button == BTN_LEFT && self.programs.press(programs_bar, x, y, programs) =>
            {
                self.pressed = None;
            }
            PointerEventKind::Motion { .. } if self.message.held() => {
                self.message.drag(bar, x, y, extent);
            }
            PointerEventKind::Motion { .. } if self.programs.held() => {
                self.programs.drag(programs_bar, x, y, programs);
            }
            PointerEventKind::Release { button, .. }
                if *button == BTN_LEFT && (self.message.release() || self.programs.release()) => {}
            PointerEventKind::Leave { .. } => {
                self.message.release();
                self.programs.release();
                self.hovered = None;
                self.pressed = None;
            }
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.hovered = hit;
            }
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.hovered = hit;
                self.pressed = hit.filter(|hit| self.enabled(*hit));
                if let Some(Hit::Program(index)) = self.pressed {
                    self.focus = Focus::Programs;
                    self.highlight(index);
                }
            }
            PointerEventKind::Release { button, time, .. } if *button == BTN_LEFT => {
                let pressed = self.pressed.take();
                self.hovered = hit;
                if pressed.is_some() && pressed == hit {
                    match hit {
                        Some(Hit::Answer(index)) => {
                            if let Some((answer, _)) = self.words().answers.get(index).copied() {
                                self.answer(desk, answer);
                            }
                        }
                        Some(Hit::Remember) => {
                            self.focus = Focus::Remember;
                            self.toggle_remember();
                        }
                        Some(Hit::Program(index)) => {
                            let again = self.last_release.is_some_and(|(last, at)| {
                                last == index && time.wrapping_sub(at) <= DOUBLE_PRESS_MS
                            });
                            self.last_release = Some((index, *time));
                            if again {
                                self.last_release = None;
                                self.confirm(desk);
                            }
                        }
                        None => {}
                    }
                }
            }
            PointerEventKind::Axis { vertical, .. }
                if message.holds(x, y) || bar.track.holds(x, y) =>
            {
                self.message
                    .wheel_lines(Wheel::of(vertical), 3, line, extent);
            }
            PointerEventKind::Axis { vertical, .. } => {
                self.programs.wheel(
                    Wheel::of(vertical),
                    1,
                    f64::from(theme::row_height().max(1)),
                    programs,
                );
            }
            _ => return false,
        }
        desk.redraw(window);
        true
    }

    fn cursor(&self, _: WindowId) -> CursorShape {
        CursorShape::for_button(self.hovered.map(|hit| self.state_of(hit)))
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        self.backend.wait(now)
    }

    fn poll(&mut self, desk: &mut Desk<Self>, now: Instant) {
        if self.backend.poll_at(now) {
            self.handed_off |= matches!(self.backend.state, State::HandingOff { .. });
            self.refused = None;
            desk.redraw(self.window);
        }
        if !self.preselected {
            if let Some(index) = self
                .question()
                .and_then(|question| question.handlers.iter().position(|handler| handler.default))
            {
                self.preselected = true;
                self.highlight(index);
            } else if self.question().is_some() {
                self.preselected = true;
            }
        }
        let over = matches!(
            self.backend.state,
            State::Cancelled | State::Completed { warning: None, .. }
        );
        if over {
            self.leave(desk);
        }
    }

    fn close_requested(&mut self, desk: &mut Desk<Self>, _: WindowId) {
        self.leave(desk);
    }

    fn closing(&mut self, _: &mut Desk<Self>) {
        self.settle();
    }

    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        self.at(x, y)
    }

    fn inventory(&mut self, _: &Desk<Self>, _: WindowId, max_nodes: u32) -> impl InventoryAnswer {
        let areas = self.with_layout(|_, _, placed| {
            let mut areas: Vec<Rect> = placed.areas().collect();
            areas.extend(
                self.program_rows(placed.content)
                    .into_iter()
                    .map(|(_, row)| row),
            );
            areas.extend(self.remember_row(placed.content));
            areas
        });
        seeddesk_app_ui::inventory::collect(
            seeddesk_app_file_browser::widget::build_id(),
            max_nodes,
            std::iter::once(Rect::new(0, 0, self.size.0, self.size.1))
                .chain(areas)
                .map(Rect::middle),
            |x, y| self.at(x, y),
            &[],
            |node| seeddesk_app_ui::inventory::Interaction {
                interactive: node.interactive,
                enabled: node.interactive,
                supports_press: node.interactive,
                ..Default::default()
            },
        )
    }
}

/// Formats prompt with caller and warnings before the resource so a long name cannot push them out
/// of view. Displays resource single-line with hidden characters named (and middle-elided paths)
/// while keeping exact bytes in `question`.
fn describe(question: &Question) -> String {
    let (opened, label, shown, file) = match &question.resource {
        // A link is shown whole: its start is what it is judged by, and its
        // end may be the end of a long host name.
        Resource::Uri { uri } => {
            let uri = String::from_utf8_lossy(uri);
            let shown = hidden_characters::on_one_line(&uri).into_owned();
            (
                [
                    "The sandboxed program {application} asked to open this link.",
                    "You opened this link.",
                    "A program asked to open this link.",
                ],
                "Link:",
                shown,
                false,
            )
        }
        Resource::File { path, directory } => {
            let shown = shown_keeping_end(&String::from_utf8_lossy(path));
            if *directory {
                (
                    [
                        "The sandboxed program {application} asked to open this folder.",
                        "You opened this folder.",
                        "A program asked to open this folder.",
                    ],
                    "Folder:",
                    shown,
                    false,
                )
            } else {
                (
                    [
                        "The sandboxed program {application} asked to open this file.",
                        "You opened this file.",
                        "A program asked to open this file.",
                    ],
                    "File:",
                    shown,
                    true,
                )
            }
        }
    };
    let mut lines = vec![match &question.remember {
        Remember::Caller { application } => {
            locale::format(opened[0], &[("application", application)])
        }
        Remember::ThisFile => locale::text(opened[1]).to_owned(),
        Remember::Default | Remember::Never => locale::text(opened[2]).to_owned(),
    }];
    match question.remember {
        Remember::Never => lines.push(
            locale::text("Opening this file can run it as a program, so SeedDesk asks every time a program wants a file of this kind opened.")
                .to_owned(),
        ),
        Remember::ThisFile => lines.push(
            locale::text("The program that opens a file of this kind runs it, so SeedDesk asks which one to use. The program you pick opens this same file next time without asking, until the file is moved, copied, replaced or changed.")
                .to_owned(),
        ),
        Remember::Default | Remember::Caller { .. } => {}
    }
    if file {
        lines.push(format!("{} {}", locale::text("Kind:"), question.mime_type));
        if question.writable {
            lines.push(locale::text("The program you choose may change this file.").to_owned());
        }
    }
    lines.push(format!("{} {shown}", locale::text(label)));
    lines.join("\n")
}

/// Renders `path` single-line with hidden characters named, middle-eliding long paths by cutting
/// between `path`'s original chars so named hidden-char tokens stay whole.
fn shown_keeping_end(path: &str) -> String {
    let whole = hidden_characters::on_one_line(path);
    if whole.chars().count() <= PATH_START_SHOWN + 1 + PATH_END_SHOWN {
        return whole.into_owned();
    }
    let shown_length = |c: char| {
        if c.is_control() || hidden_characters::is_hidden(c) {
            c.escape_unicode().count()
        } else {
            1
        }
    };
    let fitting = |characters: &mut dyn Iterator<Item = char>, mut room: usize| {
        let mut bytes = 0;
        for c in characters {
            let Some(left) = room.checked_sub(shown_length(c)) else {
                break;
            };
            room = left;
            bytes += c.len_utf8();
        }
        bytes
    };
    let start = fitting(&mut path.chars(), PATH_START_SHOWN);
    let end = path.len() - fitting(&mut path.chars().rev(), PATH_END_SHOWN);
    format!(
        "{}…{}",
        hidden_characters::on_one_line(&path[..start]),
        hidden_characters::on_one_line(&path[end..])
    )
}

fn left_out(question: &Question) -> Option<String> {
    (question.omitted > 0).then(|| locale::plural("choice.omitted", question.omitted))
}

/// One program as the list offers it: its name, and its exact identity,
/// which tells two programs of the same name apart.
fn program_label(handler: &Handler) -> String {
    let mut label = handler.name.clone();
    if !handler.detail.trim().is_empty() {
        label.push_str(" — ");
        label.push_str(handler.detail.trim());
    }
    let mut notes = vec![handler.association_id()];
    if handler.default {
        notes.push(locale::text("set to open these now").to_owned());
    }
    if !handler.claims {
        notes.push(locale::text("does not say it opens these").to_owned());
    }
    if handler.sandbox.is_some() {
        notes.push(locale::text("runs in a sandbox").to_owned());
    }
    label.push_str(&format!(" ({})", notes.join(", ")));
    label
}

fn remember_label(question: &Question) -> String {
    let kind = question.mime_type.as_str();
    match &question.resource {
        Resource::Uri { .. } => match kind.strip_prefix("x-scheme-handler/") {
            Some(scheme) => locale::format(
                "Always open {scheme}: links with this program",
                &[("scheme", scheme)],
            ),
            None => locale::text("Always open links like this with this program").to_owned(),
        },
        Resource::File {
            directory: true, ..
        } => locale::text("Always open folders with this program").to_owned(),
        Resource::File { .. } => match &question.remember {
            Remember::Caller { application } => locale::format(
                "Always open {kind} files from {application} with this program",
                &[("kind", kind), ("application", application)],
            ),
            Remember::Default | Remember::Never | Remember::ThisFile => locale::format(
                "Always open {kind} files with this program",
                &[("kind", kind)],
            ),
        },
    }
}

//! The question about a name that is taken at the destination of a copy, a move or an extraction.
//! The worker waits for the answer on its own thread; this window only shows the question and
//! sends one answer back. Giving the question up, in whichever way, stops the operation.

use super::*;
use crate::conflict::{Answer, Choice, Conflict, Kind, Operation, Replacement, Side};
use crate::explorer_locale as ui;
use std::sync::mpsc::{Receiver, Sender};

static NEXT_QUESTION: AtomicU64 = AtomicU64::new(1);

/// One question on its way to the window, and the way its answer goes back. The worker hears the
/// end of it as well when every copy is dropped, so that a window that closed never holds it.
#[derive(Clone, Debug)]
pub struct Question {
    identity: u64,
    pub conflict: Conflict,
    reply: Sender<Option<Answer>>,
}

impl PartialEq for Question {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}
impl Eq for Question {}

impl Question {
    pub fn new(conflict: Conflict) -> (Self, Receiver<Option<Answer>>) {
        let (reply, answer) = std::sync::mpsc::channel();
        let identity = next_checked_id(&NEXT_QUESTION, "conflict question identity exhausted");
        (
            Self {
                identity,
                conflict,
                reply,
            },
            answer,
        )
    }

    /// Nobody is left to hear it when the worker ended meanwhile.
    pub fn answer(&self, answer: Option<Answer>) {
        let _ = self.reply.send(answer);
    }

    /// The answers this question offers, in the order they are drawn.
    pub(crate) fn choices(&self) -> Vec<Choice> {
        let mut choices = vec![Choice::Skip, Choice::KeepBoth];
        if self.conflict.can_merge {
            choices.push(Choice::Merge);
        }
        choices.push(Choice::Replace);
        choices
    }
}

pub(crate) fn choice_label(choice: Choice) -> &'static str {
    ui::text(match choice {
        Choice::Skip => "conflict.skip",
        Choice::KeepBoth => "conflict.keep_both",
        Choice::Merge => "conflict.merge",
        Choice::Replace => "conflict.replace",
    })
}

/// The busy line as it was, for when the operation goes on.
pub(super) struct Interrupted {
    busy: Option<String>,
    message: Option<crate::regional::OwnedMessage>,
    detail: Option<String>,
    parts: Vec<ui::MessagePart>,
}

impl App {
    pub const CONFLICT_ACTION: WidgetSource = widget_source!(Action);

    /// The running operation `identity` met a taken name.
    pub(super) fn conflict_question(&mut self, identity: u64, question: Question) -> bool {
        if self.pending_file_identity() != Some(identity)
            || self.file_close_waiting == Some(identity)
            || self.transfer_cancel_requested
        {
            question.answer(None);
            return true;
        }
        self.foreground_work = Some((identity, WorkState::NeedsInput));
        self.busy_before_question = Some(Interrupted {
            busy: self.busy.take(),
            message: self.busy_message.take(),
            detail: self.busy_detail.take(),
            parts: std::mem::take(&mut self.busy_parts),
        });
        self.set_busy_owned(ui::key("conflict.waiting"));
        let conflict = &question.conflict;
        let name =
            crate::hidden_characters::on_one_line(&files::display_name(&conflict.existing.path))
                .into_owned();
        let title = ui::format_presented(
            "conflict.title",
            &[("name", &name)],
            "conflict.title.detail",
            name.clone(),
        );
        let message = self.conflict_message(conflict);
        let mut dialog = Dialog::new(
            DialogKind::Conflict {
                question: Box::new(question),
            },
            title,
            message,
        )
        .cancelling(ui::key("conflict.stop"));
        dialog.clear_label(2);
        dialog.key_focus = Some(DialogStop::Choice(Choice::Skip));
        self.cancel_press();
        // Another dialog the person is in stays theirs; this question follows it.
        if self.dialog.is_some() && !self.properties_dialog_open() {
            self.waiting_questions.push_back(dialog);
        } else {
            self.raise_question(dialog);
            self.guard_conflict();
        }
        true
    }

    /// Questions follow one another as fast as files do. No answer is taken from a press that was
    /// meant for the question before, or for what the dialog covers.
    pub(super) fn guard_conflict(&mut self) {
        let Some(owner) = self
            .dialog
            .as_ref()
            .filter(|dialog| dialog.conflict().is_some())
            .map(Dialog::identity)
        else {
            return;
        };
        let Some(placed) = layout::compute(self).dialog else {
            return;
        };
        let controls = placed
            .frame
            .buttons
            .iter()
            .enumerate()
            .map(|(index, area)| (Target::DialogButton(index), *area))
            .chain(
                (!placed.checkbox.is_empty())
                    .then(|| (Target::DialogCheckbox, placed.checkbox_union())),
            )
            .collect();
        self.observe_dialog_controls(owner, Vec::new(), controls);
    }

    fn conflict_message(&self, conflict: &Conflict) -> ui::Presented {
        let source = ui::key(match conflict.operation {
            Operation::Copy => "conflict.source.copy",
            Operation::Move => "conflict.source.move",
            Operation::Extract => "conflict.source.extract",
        });
        let mut message = ui::combine(
            self.conflict_side(source, &conflict.source),
            self.conflict_side(ui::key("conflict.existing"), &conflict.existing),
        );
        if conflict.can_merge {
            message = ui::combine(message, ui::key("conflict.note.merge").into());
        }
        ui::combine(
            message,
            ui::key(match conflict.replacement {
                Replacement::ToTrash => "conflict.note.trash",
                Replacement::NoTrash => "conflict.note.no_trash",
                Replacement::HoldsSource => "conflict.note.holds_source",
            })
            .into(),
        )
    }

    /// One of the two items: what it is, how large, how old, and where.
    fn conflict_side(&self, heading: crate::regional::OwnedMessage, side: &Side) -> ui::Presented {
        let kind = ui::text(match side.kind {
            Kind::File => "properties.kind.file",
            Kind::Directory => "properties.kind.folder",
            Kind::Link => "properties.kind.link",
            Kind::Other => "conflict.kind.other",
        });
        let facts = std::iter::once(kind.to_owned())
            .chain(side.size.map(files::format_size))
            .chain(side.modified.map(|at| {
                ui::format(
                    "conflict.modified",
                    &[("when", &crate::localtime::format(at, &self.zone))],
                )
            }))
            .collect::<Vec<_>>()
            .join(" · ");
        ui::Presented::with_detail(
            heading,
            format!(
                "{facts}\n{}\n",
                super::cross_volume_flow::path_words(&side.path)
            ),
        )
    }

    /// Send `choice` back and let the operation go on.
    pub(super) fn answer_conflict(&mut self, choice: Choice) {
        let allowed = self
            .dialog
            .as_ref()
            .and_then(Dialog::conflict)
            .is_some_and(|question| question.conflict.allows(choice));
        if !allowed {
            return;
        }
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let DialogKind::Conflict { question } = &dialog.kind else {
            return;
        };
        question.answer(Some(Answer {
            choice,
            all: dialog.apply_all,
        }));
        self.name_controls = None;
        self.resume_after_question();
        if let Some((identity, WorkState::NeedsInput)) = self.foreground_work {
            self.foreground_work = Some((identity, WorkState::Pending));
        }
        self.raise_waiting_question();
    }

    fn resume_after_question(&mut self) {
        if let Some(before) = self.busy_before_question.take() {
            self.busy = before.busy;
            self.busy_message = before.message;
            self.busy_detail = before.detail;
            self.busy_parts = before.parts;
        }
        // The time somebody took to answer is no part of how fast the files go.
        self.transfer_shown.paused();
    }

    /// Stop the operation whose question is open or still waiting to be shown. Answers whether
    /// there was one.
    pub(super) fn withdraw_conflict(&mut self) -> bool {
        let mut withdrawn = false;
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.conflict().is_some())
        {
            if let Some(question) = self.dialog.as_ref().and_then(Dialog::conflict) {
                question.answer(None);
            }
            self.dialog = None;
            self.name_controls = None;
            withdrawn = true;
        }
        self.waiting_questions.retain(|dialog| {
            let Some(question) = dialog.conflict() else {
                return true;
            };
            question.answer(None);
            withdrawn = true;
            false
        });
        if withdrawn {
            self.resume_after_question();
            if let Some((identity, WorkState::NeedsInput)) = self.foreground_work {
                self.foreground_work = Some((identity, WorkState::Pending));
            }
        }
        withdrawn
    }

    /// The person gave up at the question: what is done stays, and nothing more is.
    pub(super) fn stop_at_conflict(&mut self) {
        let stopping = crate::paint::stopping_key(self.file_operation_kind());
        self.stopped_at_question = self.pending_file_identity();
        self.withdraw_conflict();
        self.cancel_file_operation();
        self.set_busy_owned(ui::key(stopping));
    }

    /// Left and Right go from answer to answer.
    pub(super) fn conflict_key(&mut self, key: Key) -> bool {
        let Some(dialog) = self
            .dialog
            .as_mut()
            .filter(|dialog| dialog.conflict().is_some())
        else {
            return false;
        };
        if !matches!(key, Key::Left | Key::Right) {
            return false;
        }
        let stops: Vec<DialogStop> = dialog
            .key_stops()
            .into_iter()
            .filter(|stop| *stop != DialogStop::Checkbox)
            .collect();
        let at = dialog
            .key_stop()
            .and_then(|stop| stops.iter().position(|other| *other == stop));
        let next = match (at, key) {
            (Some(at), Key::Left) => at.saturating_sub(1),
            (Some(at), _) => (at + 1).min(stops.len() - 1),
            (None, _) => 0,
        };
        dialog.key_focus = stops.get(next).copied();
        true
    }
}

impl Dialog {
    pub(crate) fn conflict(&self) -> Option<&Question> {
        match &self.kind {
            DialogKind::Conflict { question } => Some(question),
            _ => None,
        }
    }

    /// What ticking the box of this dialog keeps the answer for, when more can follow.
    pub(crate) fn apply_all_label(&self) -> Option<&'static str> {
        let conflict = &self.conflict()?.conflict;
        let folder = |side: &Side| side.kind == Kind::Directory;
        // What a folder holds can meet names as well, so one folder alone can still go on.
        (conflict.more || conflict.can_merge).then(|| {
            ui::text(
                match (folder(&conflict.source), folder(&conflict.existing)) {
                    (true, true) => "conflict.all.folders",
                    (false, false) => "conflict.all.files",
                    _ => "conflict.all.mixed",
                },
            )
        })
    }
}

#[cfg(test)]
#[path = "conflict_flow_tests.rs"]
mod tests;

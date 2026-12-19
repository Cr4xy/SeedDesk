//! Unlock SIM sheet for PIN or PUK+new PIN: codes are masked, omitted from sheet descriptions, sent
//! once per deliberate Unlock and never retried, requiring a deliberate Read after a finished
//! attempt.
//! Typed codes remain after refusal for correction but clear on close, confirmed unlock, or
//! modem/SIM replacement.

use crate::service_locale as loc;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_widgets::field::Field;

use super::app::App;
use super::geom::Rect;
use super::model::Kind as DeviceKind;
use super::sheets::{push_rows, Control, Kind, Layout, Tone};
use super::sim::{Credentials, Failure, Lock, Outcome, Phase, Reply, Secret, Snapshot};
use super::{theme, ui};

/// The fields' slots, kept whichever lock is asked for so nothing moves when
/// the reading arrives.
pub const FIELDS: usize = 3;

pub struct SimForm {
    pub fields: [Field; FIELDS],
    /// Why reading the SIM could not even start.
    pub refused: Option<Failure>,
    /// Why the last Unlock was not sent.
    pub failure: Option<Failure>,
}

impl Default for SimForm {
    fn default() -> Self {
        Self {
            fields: [Field::secret(), Field::secret(), Field::secret()],
            refused: None,
            failure: None,
        }
    }
}

impl SimForm {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

const fn needed(lock: Lock) -> usize {
    match lock {
        Lock::Pin => 1,
        Lock::Puk => 3,
        Lock::Unknown | Lock::None | Lock::Unsupported(_) => 0,
    }
}

fn shown(phase: &Phase) -> Option<&Snapshot> {
    match phase {
        Phase::Ready(snapshot) | Phase::Pending(snapshot) => Some(snapshot),
        Phase::Finished(outcome) => outcome.snapshot(),
        Phase::Closed | Phase::Loading | Phase::Cancelled { .. } => None,
    }
}

fn field_labels(lock: Option<Lock>) -> [&'static str; FIELDS] {
    match lock {
        Some(Lock::Puk) => [
            loc::text("PUK"),
            loc::text("New PIN"),
            loc::text("Confirm new PIN"),
        ],
        _ => [loc::text("PIN"), "", ""],
    }
}

fn lock_label(lock: Lock) -> &'static str {
    loc::text(match lock {
        Lock::Pin => "SIM PIN",
        Lock::Puk => "SIM PUK",
        Lock::None => "Unlocked",
        Lock::Unknown => "Not reported",
        Lock::Unsupported(_) => "Another lock, not handled here",
    })
}

fn row_height() -> i32 {
    theme::line_height() + seeddesk_ui::appearance::metric(4)
}

pub fn content_height() -> i32 {
    row_height() * 3
        + theme::role_gap()
        + (theme::field_height() + theme::role_gap()) * FIELDS as i32
}

pub fn words(app: &App, laid: &mut Layout) {
    let form = &app.sheets.sim;
    laid.title = loc::text("Unlock SIM").to_owned();
    laid.message = loc::text("Each code is sent once and never retried. A SIM allows only a few wrong codes, so check the attempts left before you send one.");
    let say = |words: &'static str| loc::text(words).to_owned();
    let (note, complaint) = match &app.sim.phase {
        _ if form.refused.is_some() => (String::new(), String::new()),
        Phase::Closed => (String::new(), String::new()),
        Phase::Loading => (say("Reading the SIM state…"), String::new()),
        Phase::Ready(snapshot) => match snapshot.can_submit() {
            Ok(()) if snapshot.lock == Lock::Puk => (
                say("Enter the PUK from your SIM provider and choose a new PIN of 4 to 8 digits."),
                String::new(),
            ),
            Ok(()) => (say("Enter the SIM PIN."), String::new()),
            Err(Failure::AlreadyUnlocked) => {
                (say(Failure::AlreadyUnlocked.message()), String::new())
            }
            Err(reason) => (String::new(), say(reason.message())),
        },
        Phase::Pending(_) => (say("Sending the code to the modem, once…"), String::new()),
        Phase::Finished(outcome) => finished(outcome),
        Phase::Cancelled {
            submission_was_pending: true,
        } => (
            String::new(),
            say("The code may already have been sent; cancelling could not take it back. Read the SIM state before trying again."),
        ),
        Phase::Cancelled {
            submission_was_pending: false,
        } => (say(Failure::Cancelled.message()), String::new()),
    };
    laid.note = note;
    laid.complaint = form
        .refused
        .or(form.failure)
        .map_or(complaint, |reason| say(reason.message()));
}

/// What a request that ended says: success in the quiet note, everything
/// else as a complaint, and an unlock only where the reading confirms it.
fn finished(outcome: &Outcome) -> (String, String) {
    let say = |words: &'static str| loc::text(words).to_owned();
    match outcome {
        _ if outcome.reports_unlocked() => (say("The SIM is unlocked."), String::new()),
        Outcome::Read(Ok(_)) => (String::new(), String::new()),
        Outcome::Read(Err(reason)) | Outcome::NotSent { reason, .. } => {
            (String::new(), say(reason.message()))
        }
        Outcome::Attempted { reply, current } => {
            let (mut note, mut complaint) = match reply {
                Reply::Accepted => (say(reply.message()), String::new()),
                Reply::Rejected(_) | Reply::Uncertain => (String::new(), say(reply.message())),
            };
            if let Err(reason) = current {
                if !complaint.is_empty() {
                    complaint.push(' ');
                }
                complaint.push_str(loc::text(reason.message()));
                note.clear();
            }
            (note, complaint)
        }
    }
}

pub fn place(app: &App, laid: &mut Layout, area: Rect) {
    let snapshot = shown(&app.sim.phase);
    let lock = snapshot.map(|s| s.lock);
    let attempts = match snapshot {
        Some(s) if s.lock != Lock::None => match s.remaining() {
            Some(0) => (loc::text("None left").to_owned(), Tone::Trouble),
            Some(n) => (
                seeddesk_app_services::regional::integer(n as usize),
                if n == 1 { Tone::Attention } else { Tone::Plain },
            ),
            None => (loc::text("Not reported").to_owned(), Tone::Attention),
        },
        _ => ("—".to_owned(), Tone::Plain),
    };
    let device = app
        .selected_device()
        .filter(|d| d.kind == DeviceKind::Modem && !d.interface.is_empty())
        .map_or_else(|| "—".to_owned(), |d| d.interface.clone());
    let lock_tone = if matches!(lock, Some(Lock::Pin | Lock::Puk | Lock::None) | None) {
        Tone::Plain
    } else {
        Tone::Attention
    };
    let facts = [
        (loc::text("Device"), device, Tone::Plain),
        (
            loc::text("Lock"),
            lock.map_or_else(|| "—".to_owned(), |l| lock_label(l).to_owned()),
            lock_tone,
        ),
        (loc::text("Attempts left"), attempts.0, attempts.1),
    ];
    let widest = facts
        .iter()
        .map(|(label, ..)| *label)
        .chain(field_labels(Some(Lock::Puk)))
        .map(|label| app.text.measure(label, theme::small_size()))
        .max()
        .unwrap_or(0);
    let label_width = (widest + theme::role_gap() * 2).min(area.width / 2);
    let rest = push_rows(
        &mut laid.rows,
        area,
        label_width,
        facts
            .into_iter()
            .map(|(label, value, tone)| (label.to_owned(), value, tone, 1)),
    );
    let (_, mut rest) = rest.split_top(theme::role_gap().min(rest.height));
    for (index, label_text) in field_labels(lock).iter().enumerate() {
        let (row, below) = rest.split_top(theme::field_height().min(rest.height));
        rest = below.split_top(theme::role_gap().min(below.height)).1;
        if label_text.is_empty() || row.is_empty() {
            continue;
        }
        let (caption, field) = row.split_left(label_width.min(row.width));
        laid.fields
            .push((index, caption, field, (*label_text).to_owned()));
    }
}

pub fn paint_fields(canvas: &mut Canvas, app: &App, laid: &Layout) {
    let mut d = ui::Draw(canvas, &app.text);
    for (index, caption, area, label) in &laid.fields {
        d.text(*caption, label, theme::small_size(), theme::role_text());
        let c = Control::Field(*index);
        d.field(
            *area,
            &app.sheets.sim.fields[*index],
            laid.focused == Some(c),
            app.panel_enabled(c),
        );
    }
}

impl App {
    fn sim_ready_lock(&self) -> Option<Lock> {
        if self.sheets.sim.refused.is_some() {
            return None;
        }
        match &self.sim.phase {
            Phase::Ready(snapshot) if snapshot.can_submit().is_ok() => Some(snapshot.lock),
            _ => None,
        }
    }

    pub(super) fn open_sim(&mut self) {
        self.sheets.sim.clear();
        self.sheets.sim.refused = self.begin_sim_read().err();
    }

    /// Close the sheet: forget what was typed and stop the conversation. A
    /// code already on its way cannot be taken back, and the status line
    /// says so where the person will be looking.
    pub(super) fn close_sim(&mut self) {
        let sending = matches!(self.sim.phase, Phase::Pending(_));
        self.sim.cancel();
        self.sheets.sim.clear();
        if sending {
            self.refused(loc::deferred(
                "The SIM code may already have been sent; closing could not take it back. Read the SIM state before trying again.",
                &[],
            ));
        }
    }

    /// A SIM request ended or its target went away: once the SIM is
    /// confirmed unlocked, or the modem or SIM was replaced, nothing typed
    /// for it is kept.
    pub(super) fn sim_settled(&mut self) {
        let settled = match &self.sim.phase {
            Phase::Ready(snapshot) => snapshot.lock == Lock::None,
            Phase::Finished(outcome) => {
                outcome.reports_unlocked()
                    || matches!(
                        outcome,
                        Outcome::NotSent {
                            reason: Failure::TargetChanged,
                            ..
                        } | Outcome::Attempted {
                            current: Err(Failure::TargetChanged),
                            ..
                        }
                    )
            }
            Phase::Cancelled { .. } => true,
            Phase::Closed | Phase::Loading | Phase::Pending(_) => false,
        };
        if settled {
            let refused = self.sheets.sim.refused;
            self.sheets.sim.clear();
            self.sheets.sim.refused = refused;
            self.dirty = true;
        }
    }

    pub(super) fn sim_enabled(&self, control: Control) -> bool {
        match control {
            Control::SimRead => !matches!(self.sim.phase, Phase::Loading | Phase::Pending(_)),
            Control::SimSubmit => self.sim_ready_lock().is_some_and(|lock| {
                self.sheets.sim.fields[..needed(lock)]
                    .iter()
                    .all(|field| !field.is_empty())
            }),
            Control::Field(index) => self
                .sim_ready_lock()
                .is_some_and(|lock| index < needed(lock)),
            _ => false,
        }
    }

    /// Carry out one of the sheet's own controls. Enter in a field sends.
    pub(super) fn sim_activate(&mut self, control: Control) {
        match control {
            Control::SimRead => {
                self.sheets.sim.failure = None;
                self.sheets.sim.refused = self.begin_sim_read().err();
            }
            Control::SimSubmit | Control::Field(_) => {
                let Some(lock) = self
                    .sim_ready_lock()
                    .filter(|_| self.sim_enabled(Control::SimSubmit))
                else {
                    return;
                };
                let typed =
                    |index: usize| Secret::new(self.sheets.sim.fields[index].text().to_owned());
                let credentials = if lock == Lock::Puk {
                    Credentials::Puk {
                        puk: typed(0),
                        new_pin: typed(1),
                        confirmation: typed(2),
                    }
                } else {
                    Credentials::Pin(typed(0))
                };
                // The fields keep the draft: a refusal leaves it to correct.
                self.sheets.sim.failure =
                    self.submit_sim(credentials).err().map(|(reason, _)| reason);
                if let Some(open) = &mut self.sheets.open {
                    open.focused = None;
                }
            }
            _ => {}
        }
    }

    #[must_use]
    pub fn sim_field_focus(&self) -> Option<(usize, Rect)> {
        let open = self.sheets.open.as_ref().filter(|o| o.kind == Kind::Sim)?;
        let Control::Field(index) = open.focused? else {
            return None;
        };
        if !self.sim_enabled(Control::Field(index)) {
            return None;
        }
        super::layout::compute(self)
            .panel?
            .fields
            .iter()
            .find(|(at, ..)| *at == index)
            .map(|(_, _, area, _)| (index, area.inset_xy(7, 0)))
    }

    pub fn sim_focus_at(&mut self, x: f64, y: f64) -> bool {
        let Some(index) = super::layout::compute(self).panel.and_then(|laid| {
            laid.fields
                .iter()
                .find(|(_, _, area, _)| area.holds(x, y))
                .map(|(index, ..)| *index)
        }) else {
            return false;
        };
        if !self.sim_enabled(Control::Field(index)) {
            return false;
        }
        if let Some(open) = &mut self.sheets.open {
            open.focused = Some(Control::Field(index));
        }
        true
    }

    #[must_use]
    pub fn sim_field(&mut self, index: usize) -> Option<&mut Field> {
        self.sheets.sim.fields.get_mut(index)
    }
}

//! Sheets (Connectivity, Airplane mode—radios only, never wired—and WPA2 Share) share one
//! [`layout`] for painting, pointer hit-testing, and inspection, reading only [`App`] state with no
//! bus calls.
//! The revealed passphrase never leaves its secret: it is shaped into uncached per-frame lines
//! dropped after painting and omitted from sheet descriptions.

use std::time::Instant;

use crate::service_locale::{self as loc, MessagePresentation as _};
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::{wrap_lines, Align, Ink, Text};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::controls::{field_frame, Look};
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_ui::{ButtonState, TextFieldModifiers};

use super::app::{self, App, Key, Target};
use super::client::{Command, Profile};
use super::geom::Rect;
use super::model::{Reach, ReachPresentation as _, SecurityPresentation as _};
use super::widget::{Hierarchy, WidgetSource};
use super::{captive, radio, sharing, sim_ui, theme, ui};

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const DRAW: WidgetSource = widget_source!(Draw);
pub const ACTION: WidgetSource = widget_source!(Action);
/// Where the shared passphrase is drawn, line by line, outside the text cache.
pub const SECRET_DRAW: WidgetSource = widget_source!(Draw);

/// Lines of note and complaint every sheet keeps room for, so a sheet that
/// changes as its work goes on keeps its size and its answers their places.
const STEADY: usize = 3;
const RADIO_ROWS: i32 = 5;
/// Lines the passphrase box keeps, enough for 64 characters at large text.
const SECRET_LINES: i32 = 3;

fn sheet_width() -> i32 {
    seeddesk_ui::appearance::metric(520)
}
fn row_height() -> i32 {
    theme::line_height() + seeddesk_ui::appearance::metric(4)
}
fn action_height() -> i32 {
    theme::button_height() + theme::role_gap()
}
/// A passphrase is read to be typed elsewhere, so it is lettered larger.
fn secret_size() -> f32 {
    theme::title_size()
}
fn secret_line() -> i32 {
    (secret_size() * 1.4).ceil() as i32
}
fn secret_box() -> i32 {
    secret_line() * SECRET_LINES + theme::role_gap() * 2
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Connectivity,
    Radios,
    Sharing,
    Sim,
    /// Asks before a saved network is deleted ([`Sheets::forget`]).
    Forget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Close,
    Check,
    SignIn,
    RadiosOff,
    Restore,
    RadiosOn,
    Reread,
    Stop,
    Reveal,
    StopSharing,
    SimRead,
    SimSubmit,
    /// One of Unlock SIM's masked fields, by its slot.
    Field(usize),
    /// Closes a question without doing what it asks about.
    Cancel,
    Forget,
}

impl Control {
    #[must_use]
    pub fn label(self) -> &'static str {
        loc::text(match self {
            Self::Close => "Close",
            Self::Check => "Check now",
            Self::SignIn => "Sign in…",
            Self::RadiosOff => "Turn radios off",
            Self::Restore => "Restore previous radios",
            Self::RadiosOn => "Turn current radios on",
            Self::Reread => "Refresh",
            Self::Stop => "Stop",
            Self::Reveal => "Reveal passphrase",
            Self::StopSharing => "Stop sharing",
            Self::SimRead => "Read again",
            Self::SimSubmit => "Unlock",
            Self::Field(_) => "SIM code",
            Self::Cancel => "Cancel",
            Self::Forget => "Forget",
        })
    }
}

#[derive(Default)]
pub struct Sheets {
    pub open: Option<Open>,
    /// What the open question is about, as it was when it was asked: its name and the profile.
    forget: Option<(String, Profile)>,
    radio_scroll: ScrollView,
    /// What is typed into Unlock SIM, kept only while it is open.
    pub sim: sim_ui::SimForm,
    /// Preserves an in-flight or unseen radio receipt across close/reopen instead of starting a
    /// fresh read.
    radio_unseen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
    pub kind: Kind,
    /// Starts None until Tab is pressed so reflexive Enter cannot reveal or open; a question
    /// starts on the answer that changes nothing.
    pub focused: Option<Control>,
    pub refused: Option<sharing::Failure>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Attention,
    Trouble,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub area: Rect,
    pub label: Rect,
    pub value: Rect,
    pub label_text: String,
    pub value_text: String,
    pub tone: Tone,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub kind: Kind,
    pub title: String,
    pub message: &'static str,
    pub note: String,
    pub complaint: String,
    pub answers: Vec<Control>,
    pub buttons: Vec<dialog::Button<'static>>,
    pub focused: Option<Control>,
    pub frame: dialog::Placed,
    pub actions: Vec<(Control, Rect)>,
    /// Unlock SIM's fields: slot, caption, box and what the caption says.
    pub fields: Vec<(usize, Rect, Rect, String)>,
    pub hints: Vec<(Rect, String)>,
    pub heading: Rect,
    pub heading_text: String,
    pub rows: Vec<Row>,
    pub radio_extent: Extent,
    pub secret: Rect,
    pub secret_note: String,
}

impl Layout {
    #[must_use]
    pub fn spec(&self) -> dialog::Spec<'_> {
        dialog::Spec::new(&self.title, self.message, &self.buttons)
            .note(Some(self.note.as_str()).filter(|n| !n.is_empty()))
            .complaint(Some(self.complaint.as_str()).filter(|w| !w.is_empty()))
            .steady(if self.kind == Kind::Forget { 0 } else { STEADY })
            .content(content(self.kind))
            .width(sheet_width())
            .focused(
                self.focused
                    .and_then(|f| self.answers.iter().position(|a| *a == f)),
            )
    }

    #[must_use]
    pub fn control_at(&self, x: f64, y: f64) -> Option<Control> {
        self.actions
            .iter()
            .find(|(_, area)| area.holds(x, y))
            .map(|(control, _)| *control)
            .or_else(|| {
                self.frame
                    .button_at(x, y)
                    .and_then(|index| self.answers.get(index).copied())
            })
    }

    /// Every field and button, in the order Tab walks them.
    pub fn controls(&self) -> impl Iterator<Item = Control> + '_ {
        self.fields
            .iter()
            .map(|(index, ..)| Control::Field(*index))
            .chain(self.commands())
    }

    pub fn commands(&self) -> impl Iterator<Item = Control> + '_ {
        self.actions
            .iter()
            .map(|(control, _)| *control)
            .chain(self.answers.iter().copied())
    }
}

/// How much of the sheet its own rows take. It depends on the window alone,
/// never on what the sheet is saying, so nothing on it moves as work goes on.
fn content(kind: Kind) -> dialog::Content {
    let row = row_height();
    match kind {
        Kind::Connectivity => dialog::Content::exactly(row * 4),
        Kind::Radios => {
            let actions = action_height() * 3;
            dialog::Content::between(actions + row * 3, actions + row * (1 + RADIO_ROWS))
        }
        Kind::Sharing => dialog::Content::exactly(row * 3 + theme::role_gap() + secret_box()),
        Kind::Sim => dialog::Content::exactly(sim_ui::content_height()),
        Kind::Forget => dialog::Content::NONE,
    }
}

#[must_use]
pub fn layout(app: &App, window: Rect) -> Option<Layout> {
    let open = app.sheets.open.as_ref()?;
    let answers = match open.kind {
        Kind::Connectivity => vec![Control::Close, Control::Check, Control::SignIn],
        Kind::Radios => vec![Control::Reread, Control::Stop, Control::Close],
        Kind::Sharing => vec![Control::Close, Control::StopSharing, Control::Reveal],
        Kind::Sim => vec![Control::Close, Control::SimRead, Control::SimSubmit],
        Kind::Forget => vec![Control::Cancel, Control::Forget],
    };
    let buttons = answers
        .iter()
        .map(|&control| {
            let look = if matches!(
                control,
                Control::SignIn | Control::Reveal | Control::SimSubmit
            ) {
                dialog::Button::primary(control.label())
            } else if control == Control::Forget {
                dialog::Button::danger(control.label())
            } else {
                dialog::Button::plain(control.label())
            };
            look.enabled(app.panel_enabled(control))
        })
        .collect();
    let mut laid = Layout {
        kind: open.kind,
        title: String::new(),
        message: "",
        note: String::new(),
        complaint: String::new(),
        answers,
        buttons,
        focused: open.focused,
        frame: dialog::Placed::default(),
        actions: Vec::new(),
        fields: Vec::new(),
        hints: Vec::new(),
        heading: Rect::EMPTY,
        heading_text: String::new(),
        rows: Vec::new(),
        radio_extent: Extent::default(),
        secret: Rect::EMPTY,
        secret_note: String::new(),
    };
    match open.kind {
        Kind::Connectivity => connectivity(app, &mut laid),
        Kind::Radios => radios_words(app, &mut laid),
        Kind::Sharing => sharing_words(app, open, &mut laid),
        Kind::Sim => sim_ui::words(app, &mut laid),
        Kind::Forget => {
            let name = app.sheets.forget.as_ref().map_or("", |(name, _)| name);
            laid.title = loc::format("Forget {value}?", &[("value", name)]);
            laid.message = loc::text("This deletes the saved network from this computer, with any password, sign-in and address settings kept for it. To use it again, you set it up again.");
        }
    }
    laid.frame = dialog::layout(
        window,
        &app.text,
        &laid.spec(),
        &dialog::DialogStyle::standard(),
    );
    let area = laid.frame.content;
    match open.kind {
        Kind::Connectivity => {
            rows(&app.text, area, &mut laid.rows, connectivity_rows(app));
        }
        Kind::Radios => radios_rows(app, &mut laid, area),
        Kind::Sharing => {
            let rest = rows(&app.text, area, &mut laid.rows, sharing_rows(app, open));
            let (_, rest) = rest.split_top(theme::role_gap().min(rest.height));
            laid.secret = rest.split_top(secret_box().min(rest.height)).0;
        }
        Kind::Sim => sim_ui::place(app, &mut laid, area),
        Kind::Forget => {}
    }
    Some(laid)
}

pub(super) fn push_rows(
    out: &mut Vec<Row>,
    area: Rect,
    label_width: i32,
    entries: impl IntoIterator<Item = (String, String, Tone, i32)>,
) -> Rect {
    let mut rest = area;
    for (label_text, value_text, tone, lines) in entries {
        let (row, below) = rest.split_top((row_height() * lines).min(rest.height));
        rest = below;
        let (label, value) = row.split_left(label_width.min(row.width));
        out.push(Row {
            area: row,
            label: Rect::new(
                label.x,
                label.y,
                label.width,
                row_height().min(label.height),
            ),
            value,
            label_text,
            value_text,
            tone,
        });
    }
    rest
}

fn rows(
    text: &Text,
    area: Rect,
    out: &mut Vec<Row>,
    entries: Vec<(String, String, Tone, i32)>,
) -> Rect {
    let widest = entries
        .iter()
        .map(|(label, ..)| text.measure(label, theme::small_size()))
        .max()
        .unwrap_or(0);
    let label_width = (widest + theme::role_gap() * 2).min(area.width / 2);
    push_rows(out, area, label_width, entries)
}

fn checking(status: &captive::Status) -> &'static str {
    loc::text(match (status.available, status.enabled) {
        (Some(false), _) => "Not available",
        (Some(true), Some(true)) => "On",
        (Some(true), Some(false)) => "Switched off",
        _ => "Unknown",
    })
}

fn connectivity_reason(status: &captive::Status) -> &'static str {
    loc::text(match (status.available, status.enabled) {
        (Some(false), _) => "NetworkManager has no connectivity check here, so this sheet cannot check or open a sign-in page.",
        (Some(true), Some(false)) => "Connectivity checking is switched off in NetworkManager. This sheet does not switch it on, so it cannot check or open a sign-in page.",
        (Some(true), Some(true)) if status.reach != Reach::Portal => {
            "This network has not asked for a sign-in."
        }
        (Some(true), Some(true)) if !status.can_sign_in() => {
            "NetworkManager did not give a usable web address for signing in."
        }
        (Some(true), Some(true)) => {
            "This network asks you to sign in. Sign in opens its page in your browser."
        }
        _ => "NetworkManager has not said whether connectivity checking is on, so this sheet cannot check or open a sign-in page.",
    })
}

fn connectivity(app: &App, laid: &mut Layout) {
    let status = &app.machine.captive;
    laid.title = loc::text("Connectivity").to_owned();
    laid.message = loc::text("NetworkManager checks whether this machine reaches the internet through its own check page. Nothing is checked or opened here until you press a button.");
    let language = seeddesk_app_services::regional::preferences().language;
    laid.note = match (app.captive.pending, &app.captive.result) {
        (Some((_, captive::Action::SignIn)), _) => {
            loc::text("Opening the check page in your browser…").to_owned()
        }
        (Some((_, captive::Action::Check)), _) => {
            loc::text("Asking NetworkManager to check now…").to_owned()
        }
        (None, Some(Ok(captive::Outcome::Opened))) => {
            loc::text("The check page opened in your browser. Sign in there, then press Check now.")
                .to_owned()
        }
        (None, Some(Ok(captive::Outcome::Checked(reach)))) => {
            loc::format("Checked just now: {value}", &[("value", reach.label())])
        }
        _ => connectivity_reason(status).to_owned(),
    };
    if let (None, Some(Err(reason))) = (app.captive.pending, &app.captive.result) {
        laid.complaint = reason.for_language(language);
    }
}

fn connectivity_rows(app: &App) -> Vec<(String, String, Tone, i32)> {
    let status = &app.machine.captive;
    let reach_tone = match status.reach {
        Reach::Full | Reach::Unknown => Tone::Plain,
        Reach::Portal | Reach::Limited | Reach::None => Tone::Attention,
    };
    let check_tone = if status.can_check() {
        Tone::Plain
    } else {
        Tone::Attention
    };
    let page = if status.uri.is_empty() {
        loc::text("Not set").to_owned()
    } else {
        status.uri.clone()
    };
    vec![
        (
            loc::text("Internet access").to_owned(),
            status.reach.label().to_owned(),
            reach_tone,
            1,
        ),
        (
            loc::text("Connectivity checking").to_owned(),
            checking(status).to_owned(),
            check_tone,
            1,
        ),
        (loc::text("Check page").to_owned(), page, Tone::Plain, 2),
    ]
}

fn radios_words(app: &App, laid: &mut Layout) {
    let radios = &app.radios;
    laid.title = loc::text("Airplane mode").to_owned();
    laid.message = loc::text("Turns off Wi-Fi, mobile broadband and Bluetooth radios only. Wired connections stay connected. Restore turns back on only the radios this window turned off.");
    if let Some((_, action)) = &radios.pending {
        laid.note = loc::text(if radios.cancelled {
            "Stopping. The radio being changed now finishes first."
        } else {
            match action {
                radio::Action::Read => "Reading the radios…",
                radio::Action::Disable { .. } => "Turning radios off…",
                radio::Action::Enable { .. } => "Turning current radios on…",
                radio::Action::Restore { .. } => "Restoring previous radios…",
            }
        })
        .to_owned();
        return;
    }
    if let Some(report) = &radios.report {
        let (quiet, words) = match report.completion() {
            radio::Completion::Empty => (true, "There was nothing to change."),
            radio::Completion::Complete if report.restoring => {
                (true, "Done. The chosen radios are on.")
            }
            radio::Completion::Complete => (
                true,
                "Done. The radios are off; wired connections were not touched.",
            ),
            radio::Completion::Pending => (
                true,
                "Sent. Some radios have not confirmed the change yet; their rows say which.",
            ),
            radio::Completion::Partial => {
                (false, "Some radios did not change. Their rows say why.")
            }
            radio::Completion::Failed => (false, "No radio changed. Their rows say why."),
            radio::Completion::Cancelled => (true, radio::Failure::Cancelled.message()),
        };
        let said = loc::text(words).to_owned();
        if quiet {
            laid.note = said;
        } else {
            laid.complaint = said;
        }
    }
    if let Some(snapshot) = &radios.snapshot {
        let mut reasons: Vec<&'static str> = Vec::new();
        for (_, failure) in &snapshot.issues {
            let reason = loc::text(failure.message());
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }
        if !reasons.is_empty() && laid.complaint.is_empty() {
            laid.complaint = reasons.join(" ");
        }
    }
}

fn kind_label(kind: radio::Kind) -> &'static str {
    loc::text(match kind {
        radio::Kind::Wifi => "Wi-Fi",
        radio::Kind::Wwan => "Mobile broadband",
        radio::Kind::Bluetooth => "Bluetooth",
    })
}

fn radio_name(identity: &radio::Identity) -> String {
    let parts: Vec<&str> = identity
        .devices
        .iter()
        .filter_map(|(path, facts)| match identity.kind {
            // NetworkManager's devices are named "udi|interface|address".
            radio::Kind::Wifi | radio::Kind::Wwan => facts.split('|').nth(1),
            radio::Kind::Bluetooth => path.rsplit('/').next(),
        })
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        kind_label(identity.kind).to_owned()
    } else {
        format!("{} · {}", kind_label(identity.kind), parts.join(", "))
    }
}

fn radio_state(radio: &radio::Radio) -> (&'static str, Tone) {
    let (words, tone) = match (radio.enabled, radio.hardware_enabled) {
        (_, Some(false)) => ("Blocked by a switch", Tone::Attention),
        (Some(true), _) => ("On", Tone::Plain),
        (Some(false), _) => ("Off", Tone::Plain),
        (None, _) => ("Unknown", Tone::Attention),
    };
    (loc::text(words), tone)
}

fn radio_result(result: &radio::RadioResult) -> (&'static str, Tone) {
    let (words, tone) = match &result.result {
        radio::ResultState::Applied if result.requested => ("turned on", Tone::Plain),
        radio::ResultState::Applied => ("turned off", Tone::Plain),
        radio::ResultState::Unchanged if result.requested => ("already on", Tone::Plain),
        radio::ResultState::Unchanged => ("already off", Tone::Plain),
        radio::ResultState::Pending => ("not confirmed yet", Tone::Attention),
        radio::ResultState::Failed(failure) => (
            match failure {
                radio::Failure::Unavailable => "not changed: service unavailable",
                radio::Failure::Unknown => "not changed: state unknown",
                radio::Failure::Changed => "not changed: it changed meanwhile",
                radio::Failure::Blocked => "not changed: blocked",
                radio::Failure::Refused => "not changed: refused",
                radio::Failure::Cancelled => "not changed: stopped",
            },
            Tone::Trouble,
        ),
    };
    (loc::text(words), tone)
}

fn radios_rows(app: &App, laid: &mut Layout, area: Rect) {
    let radios = &app.radios;
    let controls = [Control::RadiosOff, Control::Restore, Control::RadiosOn];
    let widest = controls
        .iter()
        .map(|c| ui::button_width(&app.text, c.label()))
        .max()
        .unwrap_or(0);
    let mut rest = area;
    for control in controls {
        let (row, below) = rest.split_top(action_height().min(rest.height));
        rest = below;
        let pressed = Rect::new(
            row.x,
            row.y,
            widest.min(row.width),
            theme::button_height().min(row.height),
        );
        laid.actions.push((control, pressed));
        let hint = match control {
            Control::Restore => match radios.restore.as_ref().filter(|r| !r.radios.is_empty()) {
                Some(saved) => {
                    let mut kinds = Vec::new();
                    for identity in &saved.radios {
                        let kind = kind_label(identity.kind);
                        if !kinds.contains(&kind) {
                            kinds.push(kind);
                        }
                    }
                    loc::format("Turns back on: {value}", &[("value", &kinds.join(", "))])
                }
                None => loc::text("Nothing this window turned off").to_owned(),
            },
            Control::RadiosOn => loc::text("Every radio present now").to_owned(),
            _ => loc::text("Wired connections stay connected").to_owned(),
        };
        let beside = pressed.right() + theme::role_gap();
        laid.hints.push((
            Rect::new(
                beside,
                pressed.y,
                (row.right() - beside).max(0),
                pressed.height,
            ),
            hint,
        ));
    }
    let (heading, list) = rest.split_top(row_height().min(rest.height));
    laid.heading = heading;
    laid.heading_text = loc::text(match &radios.snapshot {
        None => "Reading the radios…",
        Some(snapshot) => match snapshot.state() {
            radio::State::NoRadios => "This machine has no radios",
            radio::State::Off => "All radios are off",
            radio::State::On => "All radios are on",
            radio::State::Mixed => "Some radios are on",
            radio::State::Blocked => "Radios are blocked by a switch or the system",
            radio::State::Unknown => "Not every radio said what it is doing",
        },
    })
    .to_owned();
    let mut lines: Vec<(String, String, Tone)> = Vec::new();
    let report = radios.report.as_ref();
    if let Some(snapshot) = &radios.snapshot {
        for one in &snapshot.radios {
            let (state, mut tone) = radio_state(one);
            let mut value = state.to_owned();
            if let Some(result) =
                report.and_then(|r| r.results.iter().find(|x| x.identity == one.identity))
            {
                let (done, said) = radio_result(result);
                value = format!("{value} · {done}");
                if said != Tone::Plain {
                    tone = said;
                }
            }
            lines.push((radio_name(&one.identity), value, tone));
        }
        if let Some(report) = report {
            for result in &report.results {
                if snapshot
                    .radios
                    .iter()
                    .any(|one| one.identity == result.identity)
                {
                    continue;
                }
                let (done, tone) = radio_result(result);
                let tone = if tone == Tone::Plain {
                    Tone::Attention
                } else {
                    tone
                };
                lines.push((
                    radio_name(&result.identity),
                    format!("{} · {done}", loc::text("Gone")),
                    tone,
                ));
            }
        }
        for (kind, _) in &snapshot.issues {
            lines.push((
                kind_label(*kind).to_owned(),
                loc::text("Could not be read").to_owned(),
                Tone::Trouble,
            ));
        }
    }
    let fits = usize::try_from(list.height / row_height().max(1)).unwrap_or(0);
    let scrolling = lines.len() > fits && fits > 1;
    let viewport = fits.saturating_sub(usize::from(scrolling));
    laid.radio_extent = Extent::new(lines.len(), viewport);
    let start = app.sheets.radio_scroll.within(laid.radio_extent);
    let end = start.saturating_add(viewport).min(lines.len());
    let position = scrolling.then(|| {
        let int = seeddesk_app_services::regional::integer;
        loc::format(
            "Radios {first}–{last} of {count}; scroll or use Page Up/Down",
            &[
                ("first", &int(start + 1)),
                ("last", &int(end)),
                ("count", &int(lines.len())),
            ],
        )
    });
    let list = push_rows(
        &mut laid.rows,
        list,
        list.width * 3 / 5,
        lines
            .into_iter()
            .skip(start)
            .take(viewport)
            .map(|(name, value, tone)| (name, value, tone, 1)),
    );
    if let Some(position) = position {
        let (area, _) = list.split_top(row_height().min(list.height));
        laid.rows.push(Row {
            area,
            label: area,
            value: Rect::EMPTY,
            label_text: position,
            value_text: String::new(),
            tone: Tone::Plain,
        });
    }
}

fn sharing_network(app: &App, open: &Open) -> Option<String> {
    if let Some(candidate) = app
        .sharing
        .candidate
        .as_ref()
        .filter(|_| open.refused.is_none())
    {
        return Some(candidate.ssid.clone());
    }
    if let Some((_, sharing::Action::Prepare { target, .. })) = &app.sharing.pending {
        if let Some(name) = sharing::simple_ssid(&target.ssid) {
            return Some(name.to_owned());
        }
    }
    app.selected_device()
        .and_then(|device| device.joined())
        .map(|network| network.name.clone())
        .filter(|name| !name.is_empty())
}

fn sharing_words(app: &App, open: &Open, laid: &mut Layout) {
    use sharing::Phase;
    laid.title = sharing_network(app, open).map_or_else(
        || loc::text("Share Wi-Fi").to_owned(),
        |name| loc::format("Share {value}", &[("value", &name)]),
    );
    laid.message = loc::text("Shows the saved passphrase of the network this device is on, so someone can type it on their own device. This sheet offers no copy or export, and the passphrase hides by itself after 90 seconds or when you close this.");
    if let Some(failure) = open.refused.or_else(|| {
        (app.sharing.phase == Phase::Refused)
            .then_some(app.sharing.failure)
            .flatten()
    }) {
        laid.complaint = loc::text(failure.message()).to_owned();
        laid.secret_note = loc::text("Not available").to_owned();
        return;
    }
    if app.sharing.phase == Phase::Refused {
        laid.secret_note = loc::text("Not available").to_owned();
        return;
    }
    let (note, secret) = match app.sharing.phase {
        Phase::Empty | Phase::Loading => (
            "Reading this connection's saved profile. The passphrase is not read yet.",
            "Not read yet",
        ),
        Phase::Ready => (
            "Press Reveal passphrase when the other person is ready to type it.",
            "Hidden",
        ),
        Phase::Pending => (
            "Asking NetworkManager for the saved passphrase…",
            "Waiting for NetworkManager…",
        ),
        Phase::Revealed => (
            "Shown. It hides by itself after 90 seconds, or when you close this.",
            "Hidden",
        ),
        Phase::Cancelled => ("Sharing stopped. The passphrase is hidden.", "Hidden"),
        Phase::Expired | Phase::Refused => (sharing::Failure::Expired.message(), "Hidden"),
    };
    laid.note = loc::text(note).to_owned();
    laid.secret_note = loc::text(secret).to_owned();
}

fn sharing_rows(app: &App, open: &Open) -> Vec<(String, String, Tone, i32)> {
    let pinned = app
        .sharing
        .candidate
        .as_ref()
        .filter(|_| open.refused.is_none());
    let device = app.selected_device();
    let security = if pinned.is_some() {
        "WPA2-Personal".to_owned()
    } else {
        device
            .and_then(|d| d.joined())
            .map_or_else(|| "—".to_owned(), |n| n.security.label().to_owned())
    };
    let interface = pinned
        .map(|c| c.target.interface.clone())
        .or_else(|| device.map(|d| d.interface.clone()))
        .filter(|i| !i.is_empty())
        .unwrap_or_else(|| "—".to_owned());
    vec![
        (
            loc::text("Network").to_owned(),
            sharing_network(app, open).unwrap_or_else(|| "—".to_owned()),
            Tone::Plain,
            1,
        ),
        (loc::text("Security").to_owned(), security, Tone::Plain, 1),
        (loc::text("Device").to_owned(), interface, Tone::Plain, 1),
    ]
}

impl App {
    /// Opens a sheet: Airplane mode reads radios once unless an in-flight or unseen closed-time
    /// request receipt exists; Share reads connection metadata only (never the passphrase).
    /// Connectivity triggers no work until a button is pressed.
    pub(super) fn open_panel(&mut self, kind: Kind) {
        if self.sheets.open.is_some() || self.sheet.is_some() || self.enterprise.is_some() {
            return;
        }
        let mut refused = None;
        match kind {
            Kind::Connectivity => {}
            Kind::Radios => {
                let unseen = std::mem::take(&mut self.sheets.radio_unseen);
                if self.radios.pending.is_none() && !unseen {
                    self.begin_radio(radio::Action::Read);
                }
            }
            Kind::Sharing => refused = self.prepare_sharing().err(),
            Kind::Sim => self.open_sim(),
            Kind::Forget => {}
        }
        self.sheets.open = Some(Open {
            kind,
            focused: (kind == Kind::Forget).then_some(Control::Cancel),
            refused,
        });
        self.buttons.cancel();
        self.dirty = true;
    }

    /// Ask before a saved network is deleted. What the list knows of it does not say whether it
    /// holds an account, certificates or addresses typed by hand, so every one is asked about.
    pub(super) fn ask_forget(&mut self, name: String, profile: Profile) {
        if self.sheets.open.is_none() {
            self.sheets.forget = Some((name, profile));
        }
        self.open_panel(Kind::Forget);
        if self.sheets.open.is_none() {
            self.sheets.forget = None;
        }
    }

    /// Close the open sheet. Closing Share stops it and hides the passphrase
    /// at once; closing Airplane mode leaves a running request to finish, and
    /// its receipt waits for the next opening.
    pub(super) fn close_panel(&mut self) {
        let Some(open) = self.sheets.open.take() else {
            return;
        };
        match open.kind {
            Kind::Sharing => self.sharing.cancel(),
            Kind::Radios => self.sheets.radio_unseen = self.radios.pending.is_some(),
            Kind::Sim => self.close_sim(),
            Kind::Forget => self.sheets.forget = None,
            Kind::Connectivity => {}
        }
        self.buttons.cancel();
        self.moved_controls.get_mut().reset();
        self.dirty = true;
    }

    /// The page stopped being shown. Share and Unlock SIM close, hiding the
    /// passphrase and forgetting typed codes at once, as closing them would, and
    /// so does a question; the other sheets stay open. Every secret shown
    /// while it was typed is hidden again.
    pub fn page_hidden(&mut self) {
        self.configuration_hidden();
        if let Some(editor) = &mut self.enterprise {
            editor.hide_secret();
        }
        if self
            .sheets
            .open
            .as_ref()
            .is_some_and(|open| matches!(open.kind, Kind::Sharing | Kind::Sim | Kind::Forget))
        {
            self.close_panel();
        }
    }

    pub(super) fn panel_wheel(&mut self, wheel: Wheel) {
        let Some(laid) = super::layout::compute(self).panel else {
            return;
        };
        if laid.kind == Kind::Radios {
            self.dirty |= self.sheets.radio_scroll.clamp(laid.radio_extent)
                | self.sheets.radio_scroll.wheel(
                    wheel,
                    3,
                    f64::from(row_height().max(1)),
                    laid.radio_extent,
                );
        }
    }

    #[must_use]
    pub fn panel_enabled(&self, control: Control) -> bool {
        let Some(open) = &self.sheets.open else {
            return false;
        };
        let radios = &self.radios;
        let idle = radios.pending.is_none();
        let shown = &self.sharing;
        match (open.kind, control) {
            (_, Control::Close | Control::Cancel) => true,
            // A restarted manager may give the same path to another profile.
            (Kind::Forget, Control::Forget) => {
                self.authoritative()
                    && self
                        .sheets
                        .forget
                        .as_ref()
                        .is_some_and(|(_, profile)| profile.owner == self.machine.manager_owner)
            }
            (Kind::Connectivity, Control::Check) => self
                .captive
                .can_begin(captive::Action::Check, &self.machine.captive),
            (Kind::Connectivity, Control::SignIn) => self
                .captive
                .can_begin(captive::Action::SignIn, &self.machine.captive),
            (Kind::Radios, Control::RadiosOff | Control::RadiosOn) => {
                idle && radios
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| !s.radios.is_empty())
            }
            (Kind::Radios, Control::Restore) => {
                idle && radios
                    .restore
                    .as_ref()
                    .is_some_and(|s| !s.radios.is_empty())
            }
            (Kind::Radios, Control::Reread) => idle,
            (Kind::Sim, Control::SimRead | Control::SimSubmit | Control::Field(_)) => {
                self.sim_enabled(control)
            }
            (Kind::Radios, Control::Stop) => {
                !radios.cancelled
                    && radios
                        .pending
                        .as_ref()
                        .is_some_and(|(_, a)| !matches!(a, radio::Action::Read))
            }
            (Kind::Sharing, Control::Reveal) => {
                open.refused.is_none()
                    && shown.pending.is_none()
                    && shown.candidate.is_some()
                    && shown.phase != sharing::Phase::Revealed
            }
            (Kind::Sharing, Control::StopSharing) => {
                open.refused.is_none()
                    && matches!(
                        shown.phase,
                        sharing::Phase::Loading
                            | sharing::Phase::Pending
                            | sharing::Phase::Revealed
                    )
            }
            _ => false,
        }
    }

    pub(super) fn panel_activate(&mut self, control: Control) {
        if !self.panel_enabled(control) {
            return;
        }
        match control {
            Control::Close | Control::Cancel => self.close_panel(),
            Control::Forget => {
                let asked = self.sheets.forget.take();
                self.close_panel();
                if let Some((_, profile)) = asked {
                    self.ask(Command::Forget { profile });
                }
            }
            Control::Check => {
                self.begin_captive(captive::Action::Check);
            }
            Control::SignIn => {
                self.begin_captive(captive::Action::SignIn);
            }
            Control::RadiosOff => {
                if let Some(action) = self.radios.disable() {
                    self.begin_radio(action);
                }
            }
            Control::Restore => {
                if let Some(action) = self.radios.restore_action() {
                    self.begin_radio(action);
                }
            }
            Control::RadiosOn => {
                if let Some(action) = self.radios.enable_current_action() {
                    self.begin_radio(action);
                }
            }
            Control::Reread => {
                self.begin_radio(radio::Action::Read);
            }
            Control::Stop => self.radios.cancel(),
            Control::Reveal => {
                self.reveal_sharing();
            }
            Control::StopSharing => self.sharing.cancel(),
            Control::SimRead | Control::SimSubmit | Control::Field(_) => self.sim_activate(control),
        }
        self.dirty = true;
    }

    /// One key while a sheet is open: Tab and Shift+Tab walk its buttons,
    /// Enter and Space press the one the keys are on, Escape closes it, and
    /// nothing reaches the page behind it.
    pub(super) fn panel_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) -> bool {
        let Some(laid) = super::layout::compute(self).panel else {
            return false;
        };
        if laid.kind == Kind::Radios {
            if let Some(changed) = self.sheets.radio_scroll.key(key, 1, laid.radio_extent) {
                self.dirty |= changed;
                return true;
            }
        }
        let focused = self.sheets.open.as_ref().and_then(|open| open.focused);
        match key {
            Key::Escape => {
                self.close_panel();
                true
            }
            Key::Tab => {
                let controls: Vec<Control> = laid.controls().collect();
                let start = focused.and_then(|c| controls.iter().position(|x| *x == c));
                let next = ui::cycle_index(controls.len(), start, modifiers.shift, |i| {
                    self.panel_enabled(controls[i])
                })
                .map(|i| controls[i]);
                if let Some(open) = &mut self.sheets.open {
                    open.focused = next;
                }
                self.dirty = true;
                true
            }
            Key::Enter | Key::Space => {
                if let Some(control) = focused {
                    self.panel_activate(control);
                }
                true
            }
            Key::Character if typed == Some(" ") => {
                if let Some(control) = focused {
                    self.panel_activate(control);
                }
                true
            }
            _ => false,
        }
    }
}

fn tone_colour(tone: Tone) -> u32 {
    match tone {
        Tone::Plain => theme::role_text(),
        Tone::Attention => theme::role_limited(),
        Tone::Trouble => theme::role_failed(),
    }
}

pub fn paint(canvas: &mut Canvas, app: &App, laid: &Layout) {
    dialog::paint(
        canvas,
        &app.text,
        &laid.frame,
        &laid.spec(),
        &dialog::DialogStyle::standard(),
        |index| {
            laid.answers.get(index).map_or(ButtonState::Disabled, |&c| {
                app.button_state(Target::Panel(c))
            })
        },
    );
    let mut d = ui::Draw(canvas, &app.text);
    for &(c, area) in &laid.actions {
        let state = app.button_state(Target::Panel(c));
        d.button(area, c.label(), Look::Plain, laid.focused == Some(c), state);
    }
    for (area, hint) in &laid.hints {
        d.text(*area, hint, theme::small_size(), theme::role_text_muted());
    }
    d.text(
        laid.heading,
        &laid.heading_text,
        theme::small_size(),
        theme::role_text_strong(),
    );
    for row in &laid.rows {
        d.text(
            row.label,
            &row.label_text,
            theme::small_size(),
            theme::role_text_muted(),
        );
        let lines = usize::try_from(row.value.height / row_height().max(1))
            .unwrap_or(1)
            .max(1);
        let wrapped = wrap_lines(
            d.1,
            &row.value_text,
            row.value.width,
            theme::small_size(),
            lines,
        );
        d.lines(
            row.value,
            row_height(),
            &wrapped,
            theme::small_size(),
            tone_colour(row.tone),
        );
    }
    if laid.kind == Kind::Sharing {
        paint_secret(d.0, app, laid);
    }
    if laid.kind == Kind::Sim {
        sim_ui::paint_fields(d.0, app, laid);
    }
}

fn paint_secret(canvas: &mut Canvas, app: &App, laid: &Layout) {
    let _unrecorded = seeddesk_app_drawing::shown_text::unrecorded();
    if laid.secret.is_empty() {
        return;
    }
    field_frame(canvas, laid.secret, &theme::field(), false, false, 1.0);
    let inner = laid.secret.inset_xy(theme::margin(), theme::role_gap());
    let shown = app
        .sharing
        .details
        .as_ref()
        .filter(|_| app.sharing.phase == sharing::Phase::Revealed)
        .and_then(|details| {
            details.secret.with_text(Instant::now(), |passphrase| {
                draw_passphrase(canvas, &app.text, inner, passphrase);
            })
        });
    if shown.is_none() {
        ui::Draw(canvas, &app.text).aligned(
            inner,
            Align::Centre,
            &laid.secret_note,
            theme::text_size(),
            theme::role_text_muted(),
        );
    }
}

/// Shape without text cache and never copy the passphrase; track only char-boundary offsets.
fn draw_passphrase(canvas: &mut Canvas, text: &Text, area: Rect, passphrase: &str) {
    let size = secret_size();
    let line = secret_line();
    let width = area.width.max(1) as f32;
    canvas.clipped(area, |canvas| {
        let mut rest = passphrase;
        let mut top = area.y;
        while !rest.is_empty() && top < area.bottom() {
            let cut = fitting(text, rest, size, width);
            let (shown, after) = rest.split_at(cut);
            let shaped = text.layout_uncached_line(shown, size);
            let baseline = text.centred_baseline(Rect::new(area.x, top, area.width, line), size);
            text.draw_layout(
                canvas,
                (f64::from(area.x), f64::from(baseline)),
                &shaped,
                size,
                Ink::solid(theme::role_text_strong()),
            );
            rest = after;
            top += line;
        }
    });
}

/// How many bytes of the start of `rest` fit `width`: the longest run of
/// whole characters that does, and at least one character.
fn fitting(text: &Text, rest: &str, size: f32, width: f32) -> usize {
    let ends: Vec<usize> = rest
        .char_indices()
        .map(|(at, c)| at + c.len_utf8())
        .collect();
    let fits = |end: usize| text.layout_uncached_line(&rest[..end], size).width <= width;
    let (mut low, mut high) = (0, ends.len() - 1);
    if fits(ends[high]) {
        return ends[high];
    }
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(ends[middle]) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    ends[low]
}

/// What **Point at...** says about the open sheet at one point. The
/// passphrase box is named and said to be protected; its value never is.
pub fn inspect(app: &App, laid: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    if dialog::inspect(
        nodes,
        &laid.frame,
        &laid.spec(),
        x,
        y,
        &[DEFINITION, DRAW],
        &[DRAW, app::HIT_TEST, ACTION],
    ) {
        return;
    }
    let mut hit = ui::Hit::new(nodes, x, y);
    for &(c, area) in &laid.actions {
        let on = app.enabled(Target::Panel(c));
        if hit.button(
            area,
            c.label(),
            on,
            &[DRAW, app::HIT_TEST, ACTION, DEFINITION],
        ) {
            return;
        }
    }
    for (area, hint) in &laid.hints {
        if hit.text(*area, hint.as_str(), &[DRAW, DEFINITION]) {
            return;
        }
    }
    // A field is named by its caption alone: what is typed is never reported.
    for &(index, caption, area, ref label) in &laid.fields {
        let on_field = hit.holds(area);
        if on_field || hit.holds(caption) {
            hit.push(
                label.as_str(),
                if on_field { "text-field" } else { "text" },
                on_field && app.panel_enabled(Control::Field(index)),
                if on_field { area } else { caption },
                &[DRAW, app::HIT_TEST, app::TYPING, DEFINITION],
            );
            return;
        }
    }
    if hit.text(
        laid.heading,
        laid.heading_text.as_str(),
        &[DRAW, DEFINITION],
    ) {
        return;
    }
    for row in &laid.rows {
        if hit.holds(row.area) {
            let label = if row.value_text.is_empty() {
                row.label_text.clone()
            } else {
                loc::format(
                    "{value}: {value2}",
                    &[("value", &row.label_text), ("value2", &row.value_text)],
                )
            };
            hit.push(label, "text", false, row.area, &[DRAW, DEFINITION]);
            return;
        }
    }
    if hit.holds(laid.secret) {
        let shown = app.sharing.phase == sharing::Phase::Revealed
            && app
                .sharing
                .details
                .as_ref()
                .is_some_and(|d| d.secret.is_live(Instant::now()));
        let text = loc::text(if shown {
            "Wi-Fi passphrase, shown. Its value is protected and not reported."
        } else {
            "Wi-Fi passphrase, hidden"
        });
        hit.push(text, "text", false, laid.secret, &[SECRET_DRAW, DEFINITION]);
    }
}

pub fn areas(laid: &Layout) -> Vec<Rect> {
    let mut areas: Vec<Rect> = laid.frame.areas().collect();
    areas.extend(laid.actions.iter().map(|(_, area)| *area));
    areas.extend(laid.hints.iter().map(|(area, _)| *area));
    for (_, caption, area, _) in &laid.fields {
        areas.push(*caption);
        areas.push(*area);
    }
    areas.push(laid.heading);
    areas.extend(laid.rows.iter().map(|row| row.area));
    areas.push(laid.secret);
    areas
}

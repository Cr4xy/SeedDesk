//! A three-page setup sheet, asked as the shared question page by page, with
//! the ordinary shared fields on it. Which certificate or key file is asked of
//! File Explorer, which answers in its own window.

use std::time::{Duration, Instant};

use crate::service_locale as loc;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::file_question::{Answer, Asked};
use seeddesk_app_widgets::controls::Look;
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::field::Field;
use seeddesk_ui::ButtonState;

use super::app::{self, App, Effect, Key};
use super::client::Command;
use super::configuration_locale::said;
use super::enterprise::{Config, Method, MethodPresentation as _, Secret, Trust};
use super::enterprise_client::{self, SavedEdit};
use super::enterprise_custody::{self, Outcome};
use super::model::{Machine, Network, Security, State};
use super::widget::{Hierarchy, WidgetSource};
use super::{nm, theme, ui};

pub const SOURCE: WidgetSource = widget_source!(Definition);
const DRAW: WidgetSource = widget_source!(Draw);

const GUIDE: &str =
    "Use your organisation's settings. Click options to change them; Tab moves between controls.";
/// How many pages the sheet has, the most rows any one of them holds, and the
/// lines of note it keeps room for, so it keeps one size on every page and its
/// answers stay under the pointer.
const PAGES: usize = 3;
const MOST_ROWS: i32 = 5;
const NOTE_LINES: usize = 3;

fn sheet_width() -> i32 {
    seeddesk_ui::appearance::metric(640)
}
fn row_height() -> i32 {
    theme::field_height()
}
fn caption_width() -> i32 {
    seeddesk_ui::appearance::metric(205)
}
fn rows_height() -> i32 {
    MOST_ROWS * (row_height() + theme::role_gap()) - theme::role_gap()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Method,
    Inner,
    Identity,
    Anonymous,
    Trust,
    Ca,
    DomainKind,
    Domain,
    ClientCert,
    PrivateKey,
    KeyKind,
    Password,
    /// Shows or hides what is typed into [`Control::Password`].
    Reveal,
    Remember,
    Back,
    Next,
    Submit,
    Cancel,
}

impl Control {
    pub const fn field(self) -> Option<usize> {
        match self {
            Self::Identity => Some(0),
            Self::Anonymous => Some(1),
            Self::Domain => Some(2),
            Self::Password => Some(3),
            _ => None,
        }
    }
}

pub struct Editor {
    pub token: u64,
    /// The service incarnation the form was opened in.
    pub owner: String,
    pub device: String,
    pub network: Network,
    pub config: Config,
    pub fields: [Field; 4],
    pub saved: Option<SavedEdit>,
    pub page: usize,
    pub focused: Option<Control>,
    pub pending: bool,
    pub blocked: bool,
    pub submitted: Option<Instant>,
    pub active: Option<String>,
    pub note: loc::DeferredText,
    /// File Explorer asked which file, for the row in `choosing`. The sheet
    /// waits for the answer meanwhile, as a window behind any file dialog
    /// does.
    asked: Option<Asked>,
    choosing: Option<Control>,
    pub available_at: Instant,
    pub cooling: bool,
    /// The settings as they were last stored, or as a new form starts. What
    /// differs from them, and any credential typed, is unsaved.
    pub baseline: Config,
}

pub struct Row {
    pub control: Control,
    pub label: String,
    pub value: String,
    pub area: Rect,
    /// Empty for the button beside a field, which its own words name.
    pub caption: Rect,
}

pub struct Layout {
    pub title: String,
    pub answers: [Control; 3],
    pub buttons: [dialog::Button<'static>; 3],
    pub frame: dialog::Placed,
    pub rows: Vec<Row>,
}

impl Layout {
    pub fn answer_at(&self, x: f64, y: f64) -> Option<Control> {
        self.frame
            .button_at(x, y)
            .and_then(|index| self.answers.get(index).copied())
    }
}

impl Editor {
    pub fn new(token: u64, device: String, network: Network) -> Self {
        Self {
            token,
            owner: String::new(),
            device,
            network,
            config: Config::default(),
            fields: [
                Field::default(),
                Field::default(),
                Field::default(),
                Field::secret(),
            ],
            saved: None,
            page: 0,
            focused: None,
            pending: false,
            blocked: false,
            submitted: None,
            active: None,
            note: Default::default(),
            asked: None,
            choosing: None,
            available_at: Instant::now(),
            cooling: false,
            baseline: Config::default(),
        }
    }

    /// Whether the form holds anything not stored: a changed setting or a
    /// typed credential.
    #[must_use]
    pub fn dirty(&self) -> bool {
        self.configuration() != self.baseline || !self.fields[3].is_empty()
    }

    pub fn load(&mut self, config: Config, saved: SavedEdit) {
        self.fields[0].set(&config.identity);
        self.fields[1].set(&config.anonymous);
        self.fields[2].set(&config.domain);
        self.config = config;
        self.baseline = self.configuration();
        self.saved = Some(saved);
        self.pending = false;
        self.available_at = Instant::now() + Duration::from_millis(500);
        self.cooling = true;
        let name = self
            .saved
            .as_ref()
            .and_then(|s| s.settings.entry("connection"))
            .map(|s| nm::text(s, "id"))
            .unwrap_or_default();
        self.note = loc::deferred(
            "Editing saved profile {name}. Re-enter credentials to save changes. Other profile settings are preserved.",
            &[("name", &name)],
        );
    }

    pub fn configuration(&self) -> Config {
        let mut config = self.config.clone();
        config.identity = self.fields[0].text().into();
        config.anonymous = self.fields[1].text().into();
        config.domain = self.fields[2].text().into();
        config
    }

    /// Empty the credential and cover whatever is typed next.
    fn clear_secret(&mut self) {
        self.fields[3].set("");
        self.hide_secret();
    }

    pub fn hide_secret(&mut self) {
        if !self.fields[3].is_secret() {
            self.fields[3].set_secret(true);
        }
    }

    pub fn secret(&self) -> Secret {
        Secret(self.fields[3].text().into())
    }

    pub fn enabled(&self, control: Control) -> bool {
        self.enabled_at(control, Instant::now())
    }

    pub(crate) fn enabled_at(&self, control: Control, now: Instant) -> bool {
        control == Control::Cancel
            || (!self.pending
                && !self.blocked
                && now >= self.available_at
                && (control != Control::Back || self.page > 0))
    }

    pub fn finish(&mut self, note: impl Into<loc::DeferredText>) {
        self.finish_at(note, Instant::now());
    }

    pub(crate) fn finish_at(&mut self, note: impl Into<loc::DeferredText>, now: Instant) {
        self.pending = false;
        self.submitted = None;
        self.note = note.into();
        self.note.refresh();
        self.available_at = now + Duration::from_millis(500);
        self.cooling = true;
    }

    fn entries(&self) -> Vec<(Control, &'static str, String)> {
        let mut entries = Vec::new();
        let mut row = |control, caption, value: String| {
            entries.push((control, loc::text(caption), value));
        };
        let tls = self.config.method == Some(Method::Tls);
        match self.page {
            0 => {
                row(
                    Control::Method,
                    "EAP method",
                    self.config
                        .method
                        .map_or(loc::text("Choose method"), Method::label)
                        .into(),
                );
                if let Some(method @ (Method::Peap | Method::Ttls)) = self.config.method {
                    row(
                        Control::Inner,
                        "Inner authentication",
                        self.config
                            .inner
                            .and_then(|i| method.inners().get(i).copied())
                            .unwrap_or(loc::text("Choose inner method"))
                            .into(),
                    );
                }
                row(Control::Identity, "Account identity", String::new());
                if !tls {
                    row(
                        Control::Anonymous,
                        "Anonymous identity (optional)",
                        String::new(),
                    );
                }
            }
            1 => {
                let trust = match self.config.trust {
                    Trust::Unspecified => "Choose trust source",
                    Trust::System => "System trusted CAs",
                    Trust::File => "Organisation CA file",
                };
                row(Control::Trust, "Trust source", loc::text(trust).into());
                if self.config.trust == Trust::File {
                    row(Control::Ca, "CA certificate", file_label(&self.config.ca));
                }
                let domain_kind = if self.config.suffix {
                    "Domain and its subdomains"
                } else {
                    "Exact server DNS names"
                };
                row(
                    Control::DomainKind,
                    "Server name matching",
                    loc::text(domain_kind).into(),
                );
                row(Control::Domain, "Server names / domain", String::new());
            }
            _ => {
                if tls {
                    row(
                        Control::ClientCert,
                        "Client certificate",
                        file_label(&self.config.client_cert),
                    );
                    row(
                        Control::PrivateKey,
                        "Private key",
                        file_label(&self.config.private_key),
                    );
                    let protection = if self.config.unencrypted_key {
                        "Unencrypted key (no passphrase)"
                    } else {
                        "Encrypted key (passphrase required)"
                    };
                    row(
                        Control::KeyKind,
                        "Private key protection",
                        loc::text(protection).into(),
                    );
                }
                if !self.config.unencrypted_key {
                    let caption = if tls {
                        "Private key passphrase"
                    } else {
                        "Account password"
                    };
                    row(Control::Password, caption, String::new());
                }
                let storage = if self.config.remember {
                    "Remember in NetworkManager"
                } else {
                    "This connection only (ask next time)"
                };
                row(
                    Control::Remember,
                    "Credential storage",
                    loc::text(storage).into(),
                );
            }
        }
        entries
    }

    fn answers(&self) -> ([Control; 3], [dialog::Button<'static>; 3]) {
        let last = self.page + 1 == PAGES;
        let answers = [
            Control::Cancel,
            Control::Back,
            if last { Control::Submit } else { Control::Next },
        ];
        let cancel_label = if self.pending || self.submitted.is_some() {
            "Cancel connection"
        } else {
            "Close"
        };
        let next_label = if last { "Save and connect" } else { "Next" };
        let buttons = [
            dialog::Button::plain(loc::text(cancel_label)).room_for(loc::text("Cancel connection")),
            dialog::Button::plain(loc::text("Back")),
            dialog::Button::primary(loc::text(next_label)).room_for(loc::text("Save and connect")),
        ];
        (
            answers,
            std::array::from_fn(|i| buttons[i].enabled(self.enabled(answers[i]))),
        )
    }

    pub fn spec<'a>(&'a self, layout: &'a Layout) -> dialog::Spec<'a> {
        dialog::Spec::new(&layout.title, loc::text(GUIDE), &layout.buttons)
            .page(self.page, PAGES)
            .note(Some(self.note.as_str()).filter(|n| !n.is_empty()))
            .steady(NOTE_LINES)
            .content(dialog::Content::exactly(rows_height()))
            .width(sheet_width())
            .focused(
                self.focused
                    .and_then(|f| layout.answers.iter().position(|a| *a == f)),
            )
    }

    pub fn layout(&self, text: &Text, window: Rect) -> Layout {
        let (answers, buttons) = self.answers();
        let mut layout = Layout {
            title: loc::format(
                "Enterprise Wi-Fi · {value}",
                &[("value", &self.network.name)],
            ),
            answers,
            buttons,
            frame: dialog::Placed::default(),
            rows: Vec::new(),
        };
        layout.frame = dialog::layout(
            window,
            text,
            &self.spec(&layout),
            &dialog::DialogStyle::standard(),
        );
        let mut rest = layout.frame.content;
        for (control, label, value) in self.entries() {
            let (row, below) = rest.split_top(row_height());
            rest = below.split_top(theme::role_gap()).1;
            let (caption, area) = row.split_left(caption_width().min(row.width));
            let mut area = area.split_left(theme::role_gap().min(area.width)).1;
            let mut reveal = None;
            if control == Control::Password {
                let faces = [loc::text("Show"), loc::text("Hide")];
                let widest = faces.map(|face| ui::button_width(text, face));
                let (field, button) =
                    area.split_right(widest[0].max(widest[1]).min(area.width / 2));
                area = field.split_right(theme::role_gap().min(field.width)).0;
                let face = faces[usize::from(!self.fields[3].is_secret())];
                reveal = Some(Row {
                    control: Control::Reveal,
                    label: format!("{face} · {label}"),
                    value: face.into(),
                    area: button,
                    caption: Rect::EMPTY,
                });
            }
            layout.rows.push(Row {
                control,
                label: label.into(),
                value,
                caption,
                area,
            });
            layout.rows.extend(reveal);
        }
        layout
    }

    pub fn target(&self, text: &Text, window: Rect, x: f64, y: f64) -> Option<Control> {
        if self.asking() {
            return None;
        }
        let layout = self.layout(text, window);
        layout
            .rows
            .iter()
            .find(|r| r.area.holds(x, y))
            .map(|r| r.control)
            .or_else(|| layout.answer_at(x, y))
    }

    #[must_use]
    pub fn asking(&self) -> bool {
        self.asked.is_some()
    }

    pub fn act(&mut self, control: Control) {
        if !self.enabled(control) {
            return;
        }
        if control.field().is_some() {
            self.focused = Some(control);
            return;
        }
        self.focused = None;
        match control {
            Control::Method => {
                self.config.method = Some(match self.config.method {
                    None | Some(Method::Tls) => Method::Peap,
                    Some(Method::Peap) => Method::Ttls,
                    Some(Method::Ttls) => Method::Tls,
                });
                self.config.inner = None;
                self.config.client_cert.clear();
                self.config.private_key.clear();
                self.config.unencrypted_key = false;
                self.clear_secret();
                if self.config.method == Some(Method::Tls) {
                    self.fields[1].set("");
                }
            }
            Control::Inner => {
                if let Some(method) = self.config.method {
                    self.config.inner = Some(
                        self.config
                            .inner
                            .map_or(0, |i| (i + 1) % method.inners().len()),
                    );
                }
            }
            Control::Trust => {
                self.config.trust = match self.config.trust {
                    Trust::Unspecified | Trust::System => Trust::File,
                    Trust::File => Trust::System,
                };
                self.config.ca.clear();
            }
            Control::DomainKind => self.config.suffix = !self.config.suffix,
            Control::KeyKind => {
                self.config.unencrypted_key = !self.config.unencrypted_key;
                self.clear_secret();
            }
            Control::Remember => self.config.remember = !self.config.remember,
            Control::Reveal => {
                let shown = !self.fields[3].is_secret();
                self.fields[3].set_secret(shown);
                self.focused = Some(Control::Reveal);
            }
            Control::Back => self.page = self.page.saturating_sub(1),
            Control::Next => self.page = (self.page + 1).min(2),
            Control::Ca | Control::ClientCert | Control::PrivateKey => {
                if self.asking() {
                    self.note = loc::deferred(
                        "File Explorer is already asking which file. Answer or close it first.",
                        &[],
                    );
                    return;
                }
                let heading = loc::text(match control {
                    Control::Ca => "Choose the organisation's CA certificate",
                    Control::ClientCert => "Choose the client certificate",
                    _ => "Choose the private key",
                });
                self.choosing = Some(control);
                self.asked = Some(ui::ask_open_file(heading, loc::text("Use this file")));
            }
            _ => {}
        }
    }

    pub fn chosen(&mut self, answer: Answer) {
        self.asked = None;
        let choosing = self.choosing.take();
        match answer {
            Answer::Files { files, .. } => {
                let Some(path) = files.first() else {
                    return;
                };
                match path.to_str() {
                    None => {
                        self.note =
                            loc::deferred("Choose a file whose path is valid UTF-8 text.", &[]);
                    }
                    Some(path) => match choosing {
                        Some(Control::Ca) => self.config.ca = path.into(),
                        Some(Control::ClientCert) => self.config.client_cert = path.into(),
                        Some(Control::PrivateKey) => self.config.private_key = path.into(),
                        _ => {}
                    },
                }
            }
            Answer::Unavailable(reason) => self.note = reason.into(),
            Answer::Item { .. } | Answer::Cancelled => {}
        }
    }

    pub fn paint(&self, canvas: &mut Canvas, text: &Text, window: Rect, hovered: Option<Control>) {
        let layout = self.layout(text, window);
        dialog::paint(
            canvas,
            text,
            &layout.frame,
            &self.spec(&layout),
            &dialog::DialogStyle::standard(),
            |index| self.button_state(layout.answers[index], hovered),
        );
        let mut d = ui::Draw(canvas, text);
        for row in &layout.rows {
            if !row.caption.is_empty() {
                d.text(
                    row.caption,
                    &row.label,
                    theme::small_size(),
                    theme::role_text(),
                );
            }
            let focused = self.focused == Some(row.control);
            if let Some(i) = row.control.field() {
                d.field(
                    row.area,
                    &self.fields[i],
                    focused,
                    self.enabled(row.control),
                );
            } else {
                d.button(
                    row.area,
                    &row.value,
                    Look::Plain,
                    focused,
                    self.button_state(row.control, hovered),
                );
            }
        }
    }

    fn button_state(&self, control: Control, hovered: Option<Control>) -> ButtonState {
        if !self.enabled(control) {
            ButtonState::Disabled
        } else if hovered == Some(control) {
            ButtonState::Hovered
        } else {
            ButtonState::Idle
        }
    }

    pub fn inspect(&self, nodes: &mut Hierarchy, text: &Text, window: Rect, x: f64, y: f64) {
        let layout = self.layout(text, window);
        if dialog::inspect(
            nodes,
            &layout.frame,
            &self.spec(&layout),
            x,
            y,
            &[SOURCE, DRAW],
            &[SOURCE, DRAW],
        ) {
            return;
        }
        let mut hit = ui::Hit::new(nodes, x, y);
        for row in &layout.rows {
            let on_area = hit.holds(row.area);
            let on_caption = hit.holds(row.caption);
            if on_area || on_caption {
                // Field contents, including all secret text, are absent from inspection.
                let label = if row.control.field().is_some() || row.caption.is_empty() {
                    row.label.clone()
                } else {
                    loc::format(
                        "{value}: {value2}",
                        &[("value", &row.label), ("value2", &row.value)],
                    )
                };
                let role = if on_caption {
                    "text"
                } else if row.control.field().is_some() {
                    "text-field"
                } else {
                    "button"
                };
                hit.push(
                    label,
                    role,
                    self.enabled(row.control) && on_area,
                    if on_area { row.area } else { row.caption },
                    &[SOURCE, DRAW],
                );
                return;
            }
        }
    }
}

fn file_label(path: &str) -> String {
    if path.is_empty() {
        loc::text("Choose file…").into()
    } else {
        path.into()
    }
}

impl App {
    pub(super) fn open_enterprise(&mut self, index: usize, edit: bool) {
        let Some(device) = self.selected_device() else {
            return;
        };
        let Some(network) = device
            .networks
            .get(index)
            .filter(|n| n.security == Security::Enterprise)
            .cloned()
        else {
            return;
        };
        if network.enterprise_suite_b_only && !edit {
            self.refused(loc::deferred("This network requires WPA3 Enterprise 192-bit setup, which this editor does not support. An existing profile can still be connected unchanged.", &[]));
            return;
        }
        let device = device.path.clone();
        self.enterprise_custody_poll();
        self.enterprise_sequence += 1;
        let token = self.enterprise_sequence;
        let owner = self.machine.manager_owner.clone();
        let mut editor = Editor::new(token, device, network);
        editor.owner = owner.clone();
        // A profile an earlier setup of this network stored is edited, never
        // stored again beside it.
        let retained = self
            .last_enterprise
            .as_ref()
            .filter(|r| !edit && r.owner == owner && r.ssid == editor.network.raw_name);
        let known = retained.and_then(|r| r.receipt.as_ref().map(|receipt| receipt.path.clone()));
        let uncertain = retained
            .is_some_and(|r| r.receipt.is_none() && matches!(r.outcome, Outcome::Uncertain(_)));
        let connection = if edit {
            let Some(saved) = &editor.network.saved else {
                return;
            };
            Some(saved.path.clone())
        } else {
            known
        };
        if let Some(connection) = connection {
            editor.pending = true;
            editor.note = loc::deferred("Reading the saved enterprise settings…", &[]);
            self.ask(Command::LoadEnterprise {
                token,
                owner,
                connection,
            });
        } else if uncertain {
            editor.note = said("An earlier setup of this network may have saved a profile. Check Profiles and settings before saving another one here.");
        } else if self
            .configuration
            .profiles
            .inventory
            .as_ref()
            .is_some_and(|inv| inv.profiles.iter().any(|p| p.unreadable.is_some()))
        {
            editor.note = said("Some saved profiles could not be read, so this list may not show them all. Saving here can add another profile.");
        }
        self.enterprise = Some(editor);
        self.dirty = true;
    }

    /// Take in how an admitted enterprise save is doing. Its receipt reaches
    /// its form as soon as the network thread has it; once it is settled it is
    /// let go, keeping only what a later setup of the same network needs.
    pub(crate) fn enterprise_custody_poll(&mut self) {
        let Some(operation) = self.enterprise_operation.clone() else {
            return;
        };
        let outcome = operation.outcome();
        if let Some(editor) = self
            .enterprise
            .as_mut()
            .filter(|editor| editor.token == operation.token)
        {
            if let Some(receipt) = operation.receipt() {
                if editor.saved.as_ref() != Some(&receipt) {
                    editor.saved = Some(receipt);
                    self.dirty = true;
                }
            }
            if editor.pending || editor.submitted.is_some() {
                match &outcome {
                    Some(Outcome::Failed(note)) => {
                        editor.finish(note.clone());
                        self.dirty = true;
                    }
                    Some(Outcome::Uncertain(note)) => {
                        editor.finish(note.clone());
                        editor.blocked = true;
                        self.dirty = true;
                    }
                    _ => {}
                }
            }
        }
        let Some(outcome) = outcome else {
            return;
        };
        self.enterprise_operation = None;
        let form = self
            .enterprise
            .as_ref()
            .is_some_and(|editor| editor.token == operation.token);
        if !form && matches!(outcome, Outcome::Failed(_) | Outcome::Uncertain(_)) {
            self.refused(said("An enterprise network setup that was closed did not finish. Check Profiles and settings before setting that network up again."));
        }
        self.last_enterprise = Some(app::Retained {
            owner: operation.owner.clone(),
            ssid: operation.ssid.clone(),
            receipt: operation.receipt(),
            outcome,
        });
        self.dirty = true;
    }

    pub(crate) fn enterprise_tick_at(&mut self, now: Instant) {
        let Some(editor) = &mut self.enterprise else {
            return;
        };
        if let Some(answer) = editor.asked.as_mut().and_then(Asked::poll) {
            editor.chosen(answer);
            self.dirty = true;
        }
        if editor.cooling && now >= editor.available_at {
            editor.cooling = false;
            self.dirty = true;
        }
        if editor
            .submitted
            .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(90))
        {
            let token = editor.token;
            editor.finish_at(
                loc::deferred(
                    "The connection timed out. Check the supplied settings and retry.",
                    &[],
                ),
                now,
            );
            self.ask(Command::CancelEnterprise { token });
        }
    }

    pub fn enterprise_event(&mut self, event: enterprise_client::Event) {
        use enterprise_client::Event;
        if let Event::CredentialsNeeded(path) = &event {
            let mut cancel_token = None;
            if let Some(editor) = self
                .enterprise
                .as_mut()
                .filter(|e| e.saved.as_ref().is_some_and(|s| &s.path == path))
            {
                editor.finish(loc::deferred("NetworkManager needs new credentials. Check the password or key passphrase and server certificate settings, then save and connect again.", &[]));
                cancel_token = Some(editor.token);
            }
            if let Some(token) = cancel_token {
                self.ask(Command::CancelEnterprise { token });
            }
            self.refused(loc::deferred("NetworkManager needs new enterprise credentials. Choose Edit beside that saved network, enter credentials, and save and connect again.", &[]));
            return;
        }
        let Some(editor) = &mut self.enterprise else {
            return;
        };
        match event {
            Event::Loaded { token, result } if token == editor.token => match result {
                Ok((config, saved)) => editor.load(*config, saved),
                Err(note) => {
                    editor.finish(note);
                    editor.blocked = true;
                }
            },
            Event::Saved { token, saved } if token == editor.token => editor.saved = Some(saved),
            Event::Finished { token, result } if token == editor.token => match result {
                Ok(active) => {
                    editor.active = Some(active);
                    editor.clear_secret();
                    editor.baseline = editor.configuration();
                    editor.note = loc::deferred(
                        "Connecting… NetworkManager is verifying the server and credentials.",
                        &[],
                    );
                    editor.submitted = Some(seeddesk_ui::clock::behaviour());
                }
                Err(note) => {
                    editor.blocked = enterprise_client::is_interrupted(&note)
                        || editor.saved.as_ref().is_some_and(|s| s.version == 0);
                    editor.finish(note);
                }
            },
            _ => {}
        }
        self.dirty = true;
    }

    /// Settle immediately even if hover pauses the list; Finished arrives from the same thread
    /// before any later description.
    pub(super) fn enterprise_described(&mut self, machine: &Machine, now: Instant) {
        let Some(editor) = &mut self.enterprise else {
            return;
        };
        let Some(start) = editor.submitted else {
            return;
        };
        let device = machine.devices.iter().find(|d| d.path == editor.device);
        // Settling clears `submitted`, so a settled attempt's deadline is
        // never looked at again.
        if device.is_some_and(|d| {
            d.state == State::Connected
                && d.active
                    .as_ref()
                    .is_some_and(|a| Some(&a.path) == editor.active.as_ref())
        }) {
            editor.finish_at(
                loc::deferred("Connected. You can close this setup window.", &[]),
                now,
            );
        } else if device.is_none_or(|d| matches!(d.state, State::Failed | State::Unavailable)) {
            editor.finish_at(loc::deferred("The enterprise connection failed. Check the credentials, CA certificate, server domain and client key. Correct the supplied settings and retry.", &[]), now);
        } else if now.saturating_duration_since(start) >= Duration::from_secs(90) {
            let token = editor.token;
            editor.finish_at(
                loc::deferred(
                    "The connection timed out. Check the supplied settings and retry.",
                    &[],
                ),
                now,
            );
            self.ask(Command::CancelEnterprise { token });
        }
    }

    pub(super) fn enterprise_activate(&mut self, control: Control) {
        let Some(editor) = &mut self.enterprise else {
            return;
        };
        if !editor.enabled(control) {
            return;
        }
        match control {
            Control::Cancel => {
                let token = editor.token;
                let pending = editor.pending || editor.submitted.is_some();
                self.enterprise = None;
                if pending {
                    // The admitted save is still kept to its end: cancelling
                    // stops its connection, never what was stored.
                    if let Some(op) = self
                        .enterprise_operation
                        .as_ref()
                        .filter(|op| op.token == token)
                    {
                        op.cancel();
                    }
                    self.ask(Command::CancelEnterprise { token });
                }
            }
            Control::Submit => {
                let config = editor.configuration();
                let secret = editor.secret();
                if let Err(note) = config.validate_submission(&secret) {
                    editor.note = note.into();
                    self.dirty = true;
                    return;
                }
                if self
                    .enterprise_operation
                    .as_ref()
                    .is_some_and(|op| !op.settled())
                {
                    editor.note = said("The previous enterprise setup is still finishing. Wait for it, then save and connect again.");
                    self.dirty = true;
                    return;
                }
                // Every attempt is its own: a late receipt of an earlier
                // one, even from this same form, cannot touch it.
                self.enterprise_sequence += 1;
                let editor = self.enterprise.as_mut().expect("the submitting form");
                editor.token = self.enterprise_sequence;
                editor.active = None;
                editor.submitted = None;
                let operation = enterprise_custody::Operation::new(
                    editor.token,
                    editor.owner.clone(),
                    editor.network.raw_name.clone(),
                );
                let command = Command::Enterprise {
                    token: editor.token,
                    device: editor.device.clone(),
                    access_point: editor.network.path.clone(),
                    name: editor.network.name.clone(),
                    ssid: editor.network.raw_name.clone(),
                    config: Box::new(config),
                    secret,
                    saved: editor.saved.clone(),
                    custody: Some(enterprise_custody::Envelope::new(operation.clone())),
                };
                editor.pending = true;
                editor.note = loc::deferred(
                    "Saving the profile and asking NetworkManager to connect…",
                    &[],
                );
                self.enterprise_operation = Some(operation);
                self.ask(command);
            }
            _ => editor.act(control),
        }
        self.dirty = true;
    }

    pub(super) fn enterprise_key(
        &mut self,
        key: Key,
        modifiers: seeddesk_ui::TextFieldModifiers,
        typed: Option<&str>,
    ) -> bool {
        let (width, height) = self.size();
        let window = Rect::new(0, 0, width, height);
        let text = &self.text;
        let Some(editor) = &mut self.enterprise else {
            return false;
        };
        // While File Explorer asks which file, the sheet waits for it.
        if editor.asking() {
            return true;
        }
        if key == Key::Escape {
            self.enterprise_activate(Control::Cancel);
            return true;
        }
        if key == Key::Tab {
            let layout = editor.layout(text, window);
            let controls: Vec<_> = layout
                .rows
                .iter()
                .map(|r| r.control)
                .chain(layout.answers)
                .collect();
            let next = editor
                .focused
                .and_then(|c| controls.iter().position(|x| *x == c))
                .map_or(0, |i| {
                    let delta = if modifiers.shift {
                        controls.len() - 1
                    } else {
                        1
                    };
                    (i + delta) % controls.len()
                });
            editor.focused = controls.get(next).copied();
            self.dirty = true;
            return true;
        }
        let Some(control) = editor.focused.filter(|&c| editor.enabled(c)) else {
            return false;
        };
        if control.field().is_none() && (key == Key::Enter || typed == Some(" ")) {
            self.enterprise_activate(control);
            return true;
        }
        let Some(index) = control.field() else {
            return false;
        };
        if let Some(field_key) = app::text_field_key(key, typed, modifiers) {
            if let seeddesk_app_widgets::field::Outcome::Command(
                seeddesk_ui::TextFieldCommand::Paste,
            ) = editor.fields[index].key(field_key, modifiers)
            {
                self.effects.push(Effect::RequestPaste);
            }
        } else if key == Key::Character && !modifiers.control && !modifiers.logo {
            if let Some(typed) = typed {
                editor.fields[index].insert(typed);
            }
        }
        self.dirty = true;
        true
    }
}

#[cfg(test)]
mod submission_tests {
    use super::{Control, Editor};
    use crate::pages::network::{
        app::App,
        client::Command,
        enterprise::{Method, Trust},
        enterprise_client::{enterprise_refusal, Event},
        fixture,
    };
    use seeddesk_locale::Language;

    #[test]
    fn the_pending_note_is_true_with_system_trust_and_with_certificate_files() {
        for method in [Method::Peap, Method::Ttls, Method::Tls] {
            for trust in [Trust::System, Trust::File] {
                let mut app = App::for_test();
                let machine = fixture::described();
                let device = &machine.devices[0];
                let mut editor = Editor::new(1, device.path.clone(), device.networks[1].clone());
                editor.config.method = Some(method);
                editor.config.inner = (method != Method::Tls).then_some(0);
                editor.config.trust = trust;
                if trust == Trust::File {
                    editor.config.ca = "/not-present/ca.pem".into();
                }
                if method == Method::Tls {
                    editor.config.client_cert = "/not-present/client.pem".into();
                    editor.config.private_key = "/not-present/key.pem".into();
                }
                editor.fields[0].set("person");
                editor.fields[2].set("auth.example");
                editor.fields[3].set("password");
                app.enterprise = Some(editor);
                app.enterprise_activate(Control::Submit);
                let editor = app.enterprise.as_ref().unwrap();
                assert!(editor.pending);
                assert_eq!(
                    editor.note,
                    "Saving the profile and asking NetworkManager to connect…"
                );
                assert!(
                    matches!(app.asked().as_slice(), [Command::Enterprise { config, .. }]
                    if config.method == Some(method) && config.trust == trust)
                );
            }
        }
    }

    #[test]
    fn german_transport_failure_blocks_enterprise_without_changing_credentials() {
        let mut app = App::for_test();
        let machine = fixture::described();
        let device = &machine.devices[0];
        let mut editor = Editor::new(1, device.path.clone(), device.networks[1].clone());
        editor.fields[0].set("Save {identity} ä");
        editor.fields[3].set("secret 🦀 {reason}");
        editor.pending = true;
        app.enterprise = Some(editor);
        let failure = crate::service_locale::in_language(Language::English, || {
            enterprise_refusal(&seeddesk_app_services::dbus::Error::Transport(
                "external detail".into(),
            ))
        });
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            app.enterprise_event(Event::Finished {
                token: 1,
                result: Err(failure),
            });
            let editor = app.enterprise.as_ref().unwrap();
            assert!(editor.blocked);
            assert!(!editor.pending);
            assert_eq!(
                editor.fields[0].text().as_bytes(),
                "Save {identity} ä".as_bytes()
            );
            assert_eq!(
                editor.fields[3].text().as_bytes(),
                "secret 🦀 {reason}".as_bytes()
            );
            assert_eq!(editor.note.as_str(), "Die Verbindung zu NetworkManager wurde unterbrochen. Schließen Sie dieses Formular und prüfen Sie das gespeicherte Netzwerk, bevor Sie es erneut versuchen.");
            assert!(app.outbox.is_empty());
        });
        crate::service_locale::in_language(Language::English, || {
            app.appearance_changed();
            let editor = app.enterprise.as_ref().unwrap();
            assert!(editor.blocked);
            assert_eq!(
                editor.fields[3].text().as_bytes(),
                "secret 🦀 {reason}".as_bytes()
            );
        });
    }
}

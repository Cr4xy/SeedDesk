//! FormPage adapter for model::Model: displays only the worker's last reading, never optimistic
//! press intent.
//! A press or the first reading only hands the worker its request: the form looks for the answer a
//! few times a second until it is there, and takes typing meanwhile.

pub mod model;

use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use seeddesk_app_services::default_applications::{
    Choice, Command, DefaultStatus, Selection, TypeState,
};
use seeddesk_app_services::open_with::Program;
use seeddesk_control_ui::{Action, DropdownOption, Model as Form, Row, UnsavedForm, View};

use crate::service_locale as loc;
use model::{default_summary, ActionError, DefaultSummary, Freshness, Model, SaveState, Worker};
use seeddesk_app_services::default_applications::Backend;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod view_tests;

const TITLE: &str = "Default Applications";

/// How soon the form looks again for an answer still on its way.
const ANSWER_LOOK: Duration = Duration::from_millis(50);

/// How long closing Settings waits for a save that is still running, once the person asked for it
/// to be kept. Past that the window stays open and the page goes on saying it is saving.
const CLOSING_WAIT: Duration = Duration::from_secs(5);

/// How many matching types the type dropdown offers before asking for a
/// narrower search: more than anybody scrolls through, and few enough that
/// the form's view stays small.
const SHOWN_TYPES: usize = 300;

/// The longest identity an answer may carry with its prefix, within the
/// form's bound on an answer's identity.
const LONGEST_ANSWER: usize = 240;

const SEARCH: &str = "search";
const TYPE_ROW: &str = "type";
const OPENS_ROW: &str = "opens";
const REFRESH: &str = "refresh";
/// What the close question's **Save** presses. No row offers it.
const FINISH_SAVING: &str = "finish-saving";
const ROLE: &str = "role:";
const ROLE_RESET: &str = "role-reset:";
const TYPE: &str = "type:";
const PROGRAM: &str = "program:";
const TYPE_RESET: &str = "type-reset";

const ROLES: [(&str, Selection, &str, &str); 3] = [
    ("browser", Selection::Browser, "Web browser", "web links"),
    ("mail", Selection::Mailer, "Email", "email addresses"),
    (
        "file-manager",
        Selection::FileManager,
        "File manager",
        "folders",
    ),
];

/// Every sentence SeedDesk's own worker gives as a reason. Any other reason is
/// shown as it came.
const OWN_REASONS: [&str; 12] = [
    "That setting names no file type or address scheme.",
    "That program has no identity your settings can record.",
    "That application is no longer available for every selected type. Refresh the list and choose an available application.",
    "The application list could not be requested.",
    "Settings and the desktop do not agree about default applications. Close and reopen Settings.",
    "The desktop could not provide the application types. Refresh the list.",
    "The desktop could not provide the application choices. Refresh the list.",
    "The application setting is still being read or saved.",
    "Close and reopen Settings before changing another application.",
    "The application settings worker is unavailable. Close and reopen Settings.",
    "The application list could not be refreshed.",
    "The application settings worker stopped before confirming the result. Refresh your settings before trying again.",
];

pub struct DefaultApplications<W = Backend> {
    /// `None` when the worker could not be started; `stopped` says why.
    model: Option<Model<W>>,
    stopped: Option<String>,
    /// Rings when the worker has answered. Only closing the window waits for it.
    woken: Receiver<()>,
    entered: bool,
    /// Why the last press did nothing, until the next press.
    refused: Option<ActionError>,
}

impl DefaultApplications<Backend> {
    pub fn new() -> Self {
        let (ring, woken) = mpsc::channel();
        let (model, stopped) = match Model::launch_backend(move || {
            let _ = ring.send(());
        }) {
            Ok(model) => (Some(model), None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self {
            model,
            stopped,
            woken,
            entered: false,
            refused: None,
        }
    }
}

impl<W: Worker> DefaultApplications<W> {
    /// Take what the worker answered, if it has.
    fn collect(&mut self) {
        // The bell only says to look; the worker's own queue holds the answer.
        while self.woken.try_recv().is_ok() {}
        if let Some(model) = self.model.as_mut().filter(|model| model.busy()) {
            model.poll();
        }
    }

    /// The window is closing and the person wants this saved: the worker ends with the process,
    /// so here, and only here, the form waits for it.
    fn finish_saving(&mut self) {
        let deadline = Instant::now() + CLOSING_WAIT;
        loop {
            self.collect();
            let left = deadline.saturating_duration_since(Instant::now());
            if !self.model.as_ref().is_some_and(Model::saving)
                || left.is_zero()
                || self.woken.recv_timeout(left) == Err(RecvTimeoutError::Disconnected)
            {
                return;
            }
        }
    }

    fn press(&mut self, id: &str) {
        let Some(model) = self.model.as_mut() else {
            return;
        };
        let inspected = model.kind().map(|kind| Selection::Type(kind.to_owned()));
        let asked = if let Some(rest) = id.strip_prefix(ROLE) {
            rest.split_once(':').and_then(|(name, program)| {
                let selection = role(name)?;
                Some(model.choose(selection, program).map(Some))
            })
        } else if let Some(name) = id.strip_prefix(ROLE_RESET) {
            role(name).map(|selection| model.reset(selection).map(Some))
        } else if let Some(kind) = id.strip_prefix(TYPE) {
            Some(model.select_type(kind))
        } else if let Some(program) = id.strip_prefix(PROGRAM) {
            inspected.map(|selection| model.choose(selection, program).map(Some))
        } else {
            match id {
                TYPE_RESET => inspected.map(|selection| model.reset(selection).map(Some)),
                REFRESH => Some(model.refresh().map(Some)),
                _ => None,
            }
        };
        match asked {
            Some(Ok(_)) => self.refused = None,
            Some(Err(error)) => self.refused = Some(error),
            None => {}
        }
    }
}

impl<W: Worker + Send + 'static> Form for DefaultApplications<W> {
    fn view(&self) -> View {
        let mut rows = vec![Row::text(
            "about",
            loc::text("Choose the programs that open web links, email addresses, folders and each kind of file. Each list offers the programs that say they can open it."),
        )];
        let notice = self.notice();
        let view = |rows| View {
            title: crate::localization::text(TITLE).into(),
            rows,
            notice,
        };
        let Some(model) = self.model.as_ref() else {
            return view(rows);
        };
        if model.snapshot().is_none() && self.entered && !model.busy() {
            rows.push(Row::button(REFRESH, loc::text("Read again"), true));
            return view(rows);
        }
        rows.push(Row::heading("roles", loc::text("Links, email and folders")));
        if model.snapshot().is_none() {
            // The settings stand in their places while they are read, so that a search can show
            // one at once and nothing moves when the answer is there.
            rows.extend(ROLES.iter().map(|(name, _, label, _)| {
                Row::dropdown(
                    &format!("{ROLE}{name}"),
                    loc::text(label),
                    Vec::new(),
                    None,
                    false,
                )
                .with_placeholder(loc::text("Reading…"))
            }));
        }
        for (name, selection, label, opens) in &ROLES {
            let Some(choice) = model.choice(selection) else {
                continue;
            };
            let (row, note) = setting(
                &format!("{ROLE}{name}"),
                loc::text(label),
                choice,
                &|program| format!("{ROLE}{name}:{program}"),
                &format!("{ROLE_RESET}{name}"),
                model.can_change(selection),
                opens,
            );
            rows.push(row);
            rows.extend(note.map(|note| Row::text(&format!("note:{name}"), note)));
        }
        rows.push(Row::heading("types", loc::text("File types and links")));
        rows.push(Row::field(
            SEARCH,
            loc::text("Find a file type or kind of link"),
            model.search(),
        ));
        let unread = type_rows(model, &mut rows);
        if let Some(status) = status(model) {
            rows.push(Row::text("status", status));
        }
        if !model.busy() && (unread || model.freshness() == Freshness::Retained) {
            rows.push(Row::button(REFRESH, loc::text("Read again"), true));
        }
        view(rows)
    }

    fn action(&mut self, action: Action) {
        match action {
            Action::Edit { id, value } if id == SEARCH => {
                if let Some(model) = self.model.as_mut() {
                    model.set_search(value);
                }
            }
            Action::Edit { .. } => {}
            Action::Activate { id, fields } => {
                if let (Some(model), Some(search)) = (self.model.as_mut(), fields.get(SEARCH)) {
                    model.set_search(search.clone());
                }
                if id == FINISH_SAVING {
                    self.finish_saving();
                } else {
                    self.press(&id);
                }
            }
        }
    }

    /// The form calls this as the page opens and, while an answer is due, on its timer. Only the
    /// first call asks for a reading; later ones collect what came in. **Read again** reads anew.
    fn refresh(&mut self) {
        let Some(model) = self.model.as_mut() else {
            return;
        };
        if !self.entered {
            self.entered = true;
            if let Err(error) = model.refresh() {
                self.refused = Some(error);
            }
        } else {
            self.collect();
        }
    }

    /// A choice still on its way to the settings: closing the window now could end it.
    fn unsaved(&self) -> Option<UnsavedForm> {
        self.model
            .as_ref()
            .is_some_and(Model::saving)
            .then(|| UnsavedForm {
                what: loc::text("the default applications").into(),
                save: FINISH_SAVING.into(),
            })
    }

    /// Only an answer still on its way is worth looking for.
    fn refresh_within(&self) -> Option<Duration> {
        self.model
            .as_ref()
            .is_some_and(Model::busy)
            .then_some(ANSWER_LOOK)
    }
}

impl<W: Worker> DefaultApplications<W> {
    fn notice(&self) -> Option<String> {
        if let Some(stopped) = &self.stopped {
            return Some(explained(
                "The default applications could not be read, because their worker did not start:",
                stopped,
            ));
        }
        if let Some(refused) = &self.refused {
            return Some(refusal(refused));
        }
        let completion = self.model.as_ref()?.completion()?;
        let save = match &completion.save {
            SaveState::NotRequested | SaveState::Confirmed => None,
            SaveState::Failed(reason) => Some(explained(
                "Your choice could not be saved. The page shows what your settings say now.",
                reason,
            )),
            SaveState::Disagrees => Some(loc::text("Your choice was written, but reading your settings back shows something else. The page shows what they say now.").to_owned()),
            SaveState::Unconfirmed => Some(loc::text("SeedDesk could not read your settings back, so it cannot say whether your choice was saved. Press Read again to look.").to_owned()),
        };
        let read = completion.read_error.as_ref().map(|error| {
            let shown = self.model.as_ref().is_some_and(|model| model.snapshot().is_some());
            explained(
                if shown {
                    "The default applications could not be read. What the page shows is from the last time they could be."
                } else {
                    "The default applications could not be read."
                },
                error,
            )
        });
        match (save, read) {
            (Some(save), Some(read)) => Some(format!("{save}\n{read}")),
            (save, read) => save.or(read),
        }
    }
}

fn role(name: &str) -> Option<Selection> {
    ROLES
        .iter()
        .find(|(role, ..)| *role == name)
        .map(|(_, selection, ..)| selection.clone())
}

/// The dropdown of the types the search finds, and the inspected type's own
/// setting below it. Answers whether the inspected type is still unread.
fn type_rows<W: Worker>(model: &Model<W>, rows: &mut Vec<Row>) -> bool {
    let chosen = model.kind();
    let mut matching = model
        .visible_types()
        .filter(|kind| kind.len() + TYPE.len() <= LONGEST_ANSWER);
    let mut kinds: Vec<&str> = matching.by_ref().take(SHOWN_TYPES).collect();
    let more = matching.count();
    // The inspected type stays on offer whatever the search finds, so the
    // dropdown always says which type the setting below it belongs to.
    if let Some(kind) = chosen.filter(|kind| !kinds.contains(kind)) {
        kinds.insert(0, kind);
    }
    let options: Vec<_> = kinds
        .iter()
        .map(|kind| DropdownOption::new(format!("{TYPE}{kind}"), type_label(kind)))
        .collect();
    let placeholder = if !options.is_empty() {
        loc::text("Choose one").to_owned()
    } else if model.snapshot().is_none() {
        loc::text("Reading…").to_owned()
    } else if model.search().trim().is_empty() {
        loc::text("This computer lists none").to_owned()
    } else {
        nothing_matches(model.search().trim())
    };
    let index = chosen.and_then(|kind| kinds.iter().position(|shown| *shown == kind));
    let enabled = !model.busy() && !options.is_empty();
    if more > 0 {
        rows.push(Row::text(
            "types-more",
            loc::plural(
                "default.types.more",
                more as u64,
                &[("count", &seeddesk_app_services::regional::integer(more))],
            ),
        ));
    }
    if model.omitted_types() > 0 {
        rows.push(Row::text(
            "types-omitted",
            loc::plural(
                "default.types.omitted",
                model.omitted_types() as u64,
                &[(
                    "count",
                    &seeddesk_app_services::regional::integer(model.omitted_types()),
                )],
            ),
        ));
    }
    rows.push(
        Row::dropdown(
            TYPE_ROW,
            loc::text("File type or kind of link"),
            options,
            index,
            enabled,
        )
        .with_placeholder(placeholder),
    );
    let (Some(kind), Some(choice)) = (chosen, model.type_choice()) else {
        let unread = chosen.is_some() && !model.busy();
        if unread {
            rows.push(Row::text(
                "unread",
                loc::text("This type has not been read yet. Press Read again to read it."),
            ));
        }
        return unread;
    };
    let selection = Selection::Type(kind.to_owned());
    let (row, note) = setting(
        OPENS_ROW,
        loc::text("Opens with"),
        choice,
        &|program| format!("{PROGRAM}{program}"),
        TYPE_RESET,
        model.can_change(&selection),
        if kind.starts_with("x-scheme-handler/") {
            "these links"
        } else {
            "these files"
        },
    );
    rows.push(row);
    rows.extend(note.map(|note| Row::text("note:type", note)));
    false
}

fn setting(
    id: &str,
    label: &str,
    choice: &Choice,
    answer: &dyn Fn(&str) -> String,
    reset: &str,
    enabled: bool,
    opens: &'static str,
) -> (Row, Option<String>) {
    let mut options = Vec::new();
    let mut offered: Vec<String> = Vec::new();
    for program in &choice.candidates {
        let Some(identity) = program.association_id() else {
            continue;
        };
        if offered.contains(&identity) || answer(&identity).len() > LONGEST_ANSWER {
            continue;
        }
        options.push(DropdownOption::new(
            answer(&identity),
            program_label(program, &identity, &choice.candidates),
        ));
        offered.push(identity);
    }
    let summary = default_summary(choice);
    let chosen = match summary {
        DefaultSummary::Shared(id) => offered.iter().position(|offer| offer == id),
        _ => None,
    };
    if choice.can_reset {
        options.push(DropdownOption::new(
            reset,
            loc::text("Use the system's choice"),
        ));
    }
    let (placeholder, note) = attention(choice, summary, opens);
    let placeholder = if options.is_empty() {
        loc::text("No installed program can open these").to_owned()
    } else {
        placeholder
    };
    (
        Row::dropdown(id, label, options, chosen, enabled)
            .with_placeholder(placeholder)
            .repeating_chosen(choice.default_records_short_name()),
        note,
    )
}

fn attention(
    choice: &Choice,
    summary: DefaultSummary<'_>,
    opens: &'static str,
) -> (String, Option<String>) {
    let opens = loc::text(opens);
    if choice
        .types
        .iter()
        .any(|state| state.resolution.user_choice.as_deref() == Some(""))
    {
        return (
            loc::text("No program").to_owned(),
            Some(loc::format(
                "Your settings say no program opens {opens}. Choose one to open them.",
                &[("opens", opens)],
            )),
        );
    }
    match summary {
        DefaultSummary::NoDefault => (loc::text("None chosen").to_owned(), None),
        DefaultSummary::Different => (
            loc::text("Different programs").to_owned(),
            Some(loc::format(
                "Different programs open {opens} now. Choosing one here makes it open all of them.",
                &[("opens", opens)],
            )),
        ),
        DefaultSummary::Shared(id) => {
            let name = name_of(id, choice).unwrap_or_else(|| plain_id(id));
            let status = choice
                .types
                .iter()
                .find_map(|state| match state.default_status {
                    Some(status @ (DefaultStatus::Missing | DefaultStatus::Unsupported)) => {
                        Some(status)
                    }
                    _ => None,
                });
            let (shown, note) = match status {
                Some(DefaultStatus::Missing) => (
                    "{name} (not installed)",
                    "{name} is set to open {opens}, but it is no longer installed. Choose another program.",
                ),
                Some(_) => (
                    "{name} (cannot open these)",
                    "{name} is set to open {opens}, but it no longer says it can. Choose another program.",
                ),
                None => return (name, None),
            };
            (
                loc::format(shown, &[("name", &name)]),
                Some(loc::format(note, &[("name", &name), ("opens", opens)])),
            )
        }
    }
}

fn status<W: Worker>(model: &Model<W>) -> Option<&'static str> {
    let pending = model.pending()?;
    Some(loc::text(match &pending.command {
        Command::Refresh { .. } if model.snapshot().is_none() => {
            "Reading which programs open what…"
        }
        Command::Refresh { .. } if pending.follow_up => "Reading the file type again…",
        Command::Refresh { .. } => "Reading again…",
        Command::Choose { .. } => "Saving your choice…",
        Command::Reset { .. } => "Going back to the system's choice…",
    }))
}

fn program_label(program: &Program, id: &str, offered: &[Program]) -> String {
    let namesakes = offered
        .iter()
        .filter(|other| other.name == program.name)
        .count();
    if namesakes < 2 {
        return program.name.clone();
    }
    let detail = program.detail.trim();
    if detail.is_empty() {
        format!("{} ({})", program.name, plain_id(id))
    } else {
        format!("{} — {detail} ({})", program.name, plain_id(id))
    }
}

fn name_of(id: &str, choice: &Choice) -> Option<String> {
    choice
        .candidates
        .iter()
        .chain(
            choice
                .types
                .iter()
                .flat_map(|state: &TypeState| &state.candidates),
        )
        .find(|program| program.association_id().as_deref() == Some(id))
        .map(|program| program.name.clone())
}

fn plain_id(id: &str) -> String {
    id.strip_suffix(".desktop").unwrap_or(id).to_owned()
}

/// A type as the list shows it: an address scheme says so, and keeps the
/// exact name a search matches.
fn type_label(kind: &str) -> String {
    match kind.strip_prefix("x-scheme-handler/") {
        Some(scheme) => loc::format(
            "{scheme}: links ({kind})",
            &[("scheme", scheme), ("kind", kind)],
        ),
        None => kind.to_owned(),
    }
}

fn refusal(error: &ActionError) -> String {
    loc::text(match error {
        ActionError::Busy => "The page is still busy with the last change. Try again in a moment.",
        ActionError::NotCurrent => {
            "Read the settings again before changing them: what the page shows may be out of date."
        }
        ActionError::InvalidType(reason) => return reason_text(reason),
        ActionError::IneligibleCandidate => {
            "That program cannot open everything this setting covers."
        }
        ActionError::NothingToReset => "Your settings already leave this to the system.",
        ActionError::Worker(reason) => {
            return explained("The default applications worker stopped.", reason)
        }
    })
    .to_owned()
}

/// What happened, in a sentence of the page's own, and then why.
fn explained(happened: &'static str, reason: &str) -> String {
    format!("{} {}", loc::text(happened), reason_text(reason))
}

fn reason_text(reason: &str) -> String {
    OWN_REASONS
        .iter()
        .find(|own| **own == reason)
        .map_or_else(|| reason.to_owned(), |own| loc::text(own).to_owned())
}

/// A search may be longer than one message can carry.
fn nothing_matches(search: &str) -> String {
    if search.len() > 1024 {
        loc::text("Nothing matches").to_owned()
    } else {
        loc::format("Nothing matches “{search}”", &[("search", search)])
    }
}

//! Applies rules once on first window map via the authenticated application-service relay (no local
//! copy of open programs or displays).
//! Runs on the form's own actor, never the window thread, so slow desktop replies never stall UI
//! input.

use crate::localization::{message, text as t, Failure, Failures};
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_control_ui::dropdown::MAX_OPTIONS;
use seeddesk_control_ui::{Action, DropdownOption, Model, Row, UnsavedForm, View};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const SERVICE: &str = "window_rules";
const SERVICE_VERSION: u32 = 1;
/// The desktops a rule can name, counted from 1 as the person counts them:
/// as many as a person may keep. A rule naming a desktop the person has not
/// added leaves the window where it would have opened.
const DESKTOPS: u8 = 10;
/// The longest identity a press may send: the form's bound on an action's
/// identity and a dropdown answer's.
const LONGEST_ACTION: usize = 256;

/// A program a rule is for: by the identity its windows declare (a Wayland
/// application identity or an X11 window class), or one of SeedDesk's own
/// applications whose windows declare none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Program {
    Declared(String),
    Own(String),
}

impl Program {
    fn identity(&self) -> &str {
        match self {
            Program::Declared(identity) | Program::Own(identity) => identity,
        }
    }

    /// The program written into a press's identity, which
    /// [`Program::from_key`] reads back.
    fn key(&self) -> String {
        match self {
            Program::Declared(identity) => format!("declared:{identity}"),
            Program::Own(identity) => format!("own:{identity}"),
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        if let Some(identity) = key.strip_prefix("declared:") {
            return Some(Program::Declared(identity.to_owned()));
        }
        key.strip_prefix("own:")
            .map(|identity| Program::Own(identity.to_owned()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Placement {
    #[default]
    Usual,
    Floating,
    Maximized,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Placement {
    /// Every placement, in the order the page offers them.
    const ALL: [Placement; 9] = [
        Placement::Usual,
        Placement::Floating,
        Placement::Maximized,
        Placement::Left,
        Placement::Right,
        Placement::TopLeft,
        Placement::TopRight,
        Placement::BottomLeft,
        Placement::BottomRight,
    ];

    fn is_usual(&self) -> bool {
        *self == Placement::Usual
    }

    /// The word the desktop knows the placement by, which a dropdown answer
    /// carries.
    const fn token(self) -> &'static str {
        match self {
            Placement::Usual => "usual",
            Placement::Floating => "floating",
            Placement::Maximized => "maximized",
            Placement::Left => "left",
            Placement::Right => "right",
            Placement::TopLeft => "top-left",
            Placement::TopRight => "top-right",
            Placement::BottomLeft => "bottom-left",
            Placement::BottomRight => "bottom-right",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Placement::Usual => t("Where the desktop puts it"),
            Placement::Floating => t("Floating, never tiled"),
            Placement::Maximized => t("Maximized"),
            Placement::Left => t("Left half"),
            Placement::Right => t("Right half"),
            Placement::TopLeft => t("Top left quarter"),
            Placement::TopRight => t("Top right quarter"),
            Placement::BottomLeft => t("Bottom left quarter"),
            Placement::BottomRight => t("Bottom right quarter"),
        }
    }

    /// The placement as a rule's summary line says it, or nothing for the
    /// usual one, which a summary leaves out.
    fn phrase(self) -> Option<&'static str> {
        Some(match self {
            Placement::Usual => return None,
            Placement::Floating => t("floating, never tiled"),
            Placement::Maximized => t("maximized"),
            Placement::Left => t("left half"),
            Placement::Right => t("right half"),
            Placement::TopLeft => t("top left quarter"),
            Placement::TopRight => t("top right quarter"),
            Placement::BottomLeft => t("bottom left quarter"),
            Placement::BottomRight => t("bottom right quarter"),
        })
    }
}

/// One program's rule, exactly as the desktop reads and writes it: a field
/// left at its default is left out, and the desktop accepts it either way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    program: Program,
    /// The desktop its windows open on, from 1; none leaves them where they
    /// would have opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    desktop: Option<u8>,
    /// The display its windows open on, by the desktop's stable display
    /// name such as `card0-DP-1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display: Option<String>,
    #[serde(default, skip_serializing_if = "Placement::is_usual")]
    placement: Placement,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    keep_above: bool,
}

impl Rule {
    /// Whether the rule asks for anything at all: the desktop refuses one
    /// that does not.
    fn changes_something(&self) -> bool {
        self.desktop.is_some()
            || self.display.is_some()
            || !self.placement.is_usual()
            || self.keep_above
    }
}

/// A program the desktop offers a rule for: every one with a window open now
/// and every one a rule names.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfferedProgram {
    program: Program,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    open: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Display {
    /// The stable name a rule holds: `card0-DP-1`.
    name: String,
    /// The part of the name a person can find on the machine: `DP-1`.
    connector: String,
    #[serde(default)]
    primary: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request<'a> {
    Query {
        service: &'static str,
        version: u32,
    },
    /// The whole list, in order, replacing what the desktop keeps.
    Set {
        service: &'static str,
        version: u32,
        rules: &'a [Rule],
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    WindowRules {
        version: u32,
        rules: Vec<Rule>,
        maximum: u32,
        #[serde(default)]
        programs: Vec<OfferedProgram>,
        #[serde(default)]
        displays: Vec<Display>,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Standing {
    rules: Vec<Rule>,
    maximum: usize,
    programs: Vec<OfferedProgram>,
    displays: Vec<Display>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Draft {
    /// The program whose rule is being changed; none while writing a new one.
    editing: Option<Program>,
    chosen: Option<Program>,
    typed: String,
    desktop: Option<u8>,
    display: Option<String>,
    placement: Placement,
    keep_above: bool,
}

impl Draft {
    fn of(rule: &Rule) -> Self {
        Self {
            editing: Some(rule.program.clone()),
            chosen: Some(rule.program.clone()),
            typed: String::new(),
            desktop: rule.desktop,
            display: rule.display.clone(),
            placement: rule.placement,
            keep_above: rule.keep_above,
        }
    }

    /// The program the rule is for: the one typed, which is always one that
    /// declares its identity, or else the one chosen.
    fn program(&self) -> Option<Program> {
        let typed = self.typed.trim();
        if typed.is_empty() {
            self.chosen.clone()
        } else {
            Some(Program::Declared(typed.to_owned()))
        }
    }

    fn rule(&self) -> Option<Rule> {
        Some(Rule {
            program: self.program()?,
            desktop: self.desktop,
            display: self.display.clone(),
            placement: self.placement,
            keep_above: self.keep_above,
        })
    }

    fn type_program(&mut self, value: String) {
        if !value.trim().is_empty() {
            self.chosen = None;
        }
        self.typed = value;
    }
}

type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

#[cfg(not(test))]
fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    seeddesk_app_services::desktop_service::call_for_answer(body)
}

/// Under test no request reaches the desktop running the tests: changing it
/// would change where the windows of whoever ran them open.
#[cfg(test)]
fn relay(_: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    Err(NoAnswer::Unreachable(
        "Tests cannot reach the live desktop".into(),
    ))
}

const EXPLAINED: &str = "window-rules-explained";
const NONE: &str = "window-rules-none";
const FULL: &str = "window-rules-full";
const SUMMARY: &str = "window-rules-rule#";
/// Each Edit and Remove button's press names the program whose rule it acts
/// on after one of these, so a press acts on the rule its button named even if
/// the list changed between the press and the answer.
const EDIT: &str = "window-rules-edit:";
const REMOVE: &str = "window-rules-remove:";
const EDITOR: &str = "window-rules-editor";
const PROGRAM: &str = "window-rules-program";
const PROGRAM_CHOICE: &str = "window-rules-program:";
const NAME_EXPLAINED: &str = "window-rules-name-explained";
const TYPED: &str = "window-rules-typed";
const DESKTOP: &str = "window-rules-desktop";
/// Followed by the desktop's number, or 0 for wherever it would open.
const DESKTOP_CHOICE: &str = "window-rules-desktop:";
const DISPLAY: &str = "window-rules-display";
/// Followed by the display's name, or nothing for wherever it would open.
const DISPLAY_CHOICE: &str = "window-rules-display:";
const PLACEMENT: &str = "window-rules-placement";
const PLACEMENT_CHOICE: &str = "window-rules-placement:";
const ABOVE: &str = "window-rules-above";
const NOT_ABOVE: &str = "window-rules-not-above";
const SAVE: &str = "window-rules-save";
const CANCEL: &str = "window-rules-cancel";
const REFRESH: &str = "window-rules-refresh";

/// The identity a press on the `index`th row of a list sends: `prefix` and
/// the program it acts on, when that fits the form's bound, or else `prefix`
/// and the row's place, for a program whose identity is too long to carry.
fn target(prefix: &str, program: &Program, index: usize) -> String {
    let named = format!("{prefix}{}", program.key());
    if named.len() <= LONGEST_ACTION {
        named
    } else {
        format!("{prefix}#{index}")
    }
}

fn targeted(rest: &str, list: &[Program]) -> Option<Program> {
    match rest.strip_prefix('#') {
        Some(index) => index
            .parse::<usize>()
            .ok()
            .and_then(|index| list.get(index).cloned()),
        None => Program::from_key(rest),
    }
}

/// The connector part of a display's stable name, `DP-1` for `card0-DP-1`,
/// for a display the desktop no longer lists.
fn connector_of(name: &str) -> &str {
    match name.split_once('-') {
        Some((card, connector)) if card.starts_with("card") && !connector.is_empty() => connector,
        _ => name,
    }
}

pub struct WindowRules {
    relay: Relay,
    standing: Option<Standing>,
    draft: Draft,
    failures: Failures,
}

impl Default for WindowRules {
    fn default() -> Self {
        Self::with_relay(Box::new(relay))
    }
}

impl WindowRules {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn with_relay(relay: Relay) -> Self {
        Self {
            relay,
            standing: None,
            draft: Draft::default(),
            failures: Failures::default(),
        }
    }

    fn call(&mut self, request: &Request<'_>) -> bool {
        let changes = matches!(request, Request::Set { .. });
        match self.answer(request, changes) {
            Ok(standing) => {
                self.standing = Some(standing);
                self.failures.read(Ok(()));
                if changes {
                    self.failures.acted();
                }
                true
            }
            Err(failure) if changes => {
                self.failures.refuse(failure);
                false
            }
            // The rules read last stay in view beside the notice: a desktop
            // that did not answer once has not lost them.
            Err(failure) => {
                self.failures.read(Err(failure));
                false
            }
        }
    }

    fn answer(&mut self, request: &Request<'_>, changes: bool) -> Result<Standing, Failure> {
        let body = serde_json::to_vec(request).expect("serialize a window rules request");
        let answer = (self.relay)(&body).map_err(|failure| match failure {
            NoAnswer::StillWorking(reason) if changes => {
                eprintln!("settings: window rules change unconfirmed: {reason}");
                Failure::owned(
                    "SeedDesk did not confirm this change in time. Press Refresh to see what is in use.",
                    &[],
                )
            }
            NoAnswer::StillWorking(reason) | NoAnswer::Unreachable(reason) => {
                eprintln!("settings: window rules request failed: {reason}");
                Failure::owned(
                    "SeedDesk could not be reached to change window rules. Press Refresh to try again.",
                    &[],
                )
            }
        })?;
        match serde_json::from_slice::<Reply>(&answer) {
            Ok(Reply::WindowRules {
                version: SERVICE_VERSION,
                rules,
                maximum,
                programs,
                displays,
            }) => Ok(Standing {
                rules,
                maximum: usize::try_from(maximum).unwrap_or(usize::MAX),
                programs,
                displays,
            }),
            Ok(Reply::Unavailable {
                version: SERVICE_VERSION,
                reason,
            }) => Err(Failure::External(reason)),
            Ok(Reply::WindowRules { version, .. } | Reply::Unavailable { version, .. }) => {
                eprintln!("settings: window rules service answered at version {version}");
                Err(Self::unknown())
            }
            Err(error) => {
                eprintln!("settings: cannot read window rules answer: {error}");
                Err(Self::unknown())
            }
        }
    }

    fn unknown() -> Failure {
        Failure::owned(
            "This desktop does not offer window rules yet. Restart SeedDesk to use them.",
            &[],
        )
    }

    fn set(&mut self, rules: &[Rule]) -> bool {
        self.call(&Request::Set {
            service: SERVICE,
            version: SERVICE_VERSION,
            rules,
        })
    }

    fn rule_programs(&self) -> Vec<Program> {
        self.standing.as_ref().map_or_else(Vec::new, |standing| {
            standing
                .rules
                .iter()
                .map(|rule| rule.program.clone())
                .collect()
        })
    }

    fn name(&self, program: &Program) -> String {
        self.standing
            .as_ref()
            .and_then(|standing| {
                standing
                    .programs
                    .iter()
                    .find(|offered| offered.program == *program)
            })
            .and_then(|offered| offered.name.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| program.identity())
            .to_owned()
    }

    /// The programs the dropdown offers, each with the words it is listed
    /// by: those the desktop offers that no other rule is for yet, and the
    /// ones the editor holds, by name, those with a window open first.
    fn offered(&self) -> Vec<(Program, String)> {
        let Some(standing) = &self.standing else {
            return Vec::new();
        };
        let editing = self.draft.editing.as_ref();
        let mut programs: Vec<Program> = Vec::new();
        let held = [self.draft.editing.clone(), self.draft.chosen.clone()];
        for program in standing
            .programs
            .iter()
            .map(|offered| &offered.program)
            .filter(|program| {
                Some(*program) == editing
                    || !standing.rules.iter().any(|rule| rule.program == **program)
            })
            .chain(held.iter().flatten())
        {
            if !programs.contains(program) {
                programs.push(program.clone());
            }
        }
        let names: Vec<String> = programs.iter().map(|program| self.name(program)).collect();
        let mut offered: Vec<(Program, String)> = programs
            .into_iter()
            .zip(&names)
            .map(|(program, name)| {
                // Two programs called the same are told apart by identity.
                let label = if names.iter().filter(|other| *other == name).count() > 1
                    && program.identity() != name
                {
                    message(
                        "window-rules-program-with-identity",
                        &[("program", name), ("identity", program.identity())],
                    )
                } else {
                    name.clone()
                };
                (program, label)
            })
            .collect();
        let open = |program: &Program| {
            standing
                .programs
                .iter()
                .any(|offered| offered.open && offered.program == *program)
        };
        offered.sort_by_cached_key(|(program, label)| (!open(program), label.to_lowercase()));
        offered.truncate(MAX_OPTIONS);
        offered
    }

    fn editing_index(&self, standing: &Standing) -> Option<usize> {
        let editing = self.draft.editing.as_ref()?;
        standing
            .rules
            .iter()
            .position(|rule| rule.program == *editing)
    }

    /// Whether **Save rule** would ask for something: a program is chosen,
    /// the rule changes where its windows open, it differs from the rule it
    /// replaces, and a new one still fits.
    fn can_save(&self) -> bool {
        let (Some(standing), Some(rule)) = (&self.standing, self.draft.rule()) else {
            return false;
        };
        if !rule.changes_something() {
            return false;
        }
        match self.editing_index(standing) {
            Some(index) => standing.rules[index] != rule,
            None => standing.rules.len() < standing.maximum,
        }
    }

    /// Take what the program field holds as a button is pressed, should it
    /// say something its edits have not yet.
    fn take_typed(&mut self, fields: &BTreeMap<String, String>) {
        if let Some(value) = fields
            .get(TYPED)
            .filter(|value| **value != self.draft.typed)
        {
            self.draft.type_program(value.clone());
        }
    }

    fn save(&mut self) {
        let Some(standing) = self.standing.clone() else {
            return;
        };
        if !self.can_save() {
            return;
        }
        let Some(rule) = self.draft.rule() else {
            return;
        };
        let editing = self.editing_index(&standing);
        let mut rules = standing.rules;
        let taken = rules
            .iter()
            .enumerate()
            .any(|(index, held)| held.program == rule.program && Some(index) != editing);
        if taken {
            let refusal = Failure::owned(
                "window-rules-already-ruled",
                &[("program", &self.name(&rule.program))],
            );
            self.failures.refuse(refusal);
            return;
        }
        match editing {
            Some(index) => rules[index] = rule,
            None => rules.push(rule),
        }
        if self.set(&rules) {
            self.draft = Draft::default();
        }
    }

    fn remove(&mut self, program: &Program) {
        let Some(standing) = &self.standing else {
            return;
        };
        let mut rules = standing.rules.clone();
        rules.retain(|rule| rule.program != *program);
        if rules.len() == standing.rules.len() {
            return;
        }
        if self.set(&rules) && self.draft.editing.as_ref() == Some(program) {
            self.draft = Draft::default();
        }
    }

    fn edit(&mut self, program: &Program) {
        let Some(rule) = self
            .standing
            .as_ref()
            .and_then(|standing| standing.rules.iter().find(|rule| rule.program == *program))
        else {
            return;
        };
        self.draft = Draft::of(rule);
    }

    fn summary(&self, rule: &Rule, displays: &[Display]) -> String {
        let mut settings: Vec<String> = Vec::new();
        if let Some(desktop) = rule.desktop {
            settings.push(message(
                "window-rules-summary-desktop",
                &[("number", &desktop.to_string())],
            ));
        }
        settings.extend(rule.placement.phrase().map(str::to_owned));
        if rule.keep_above {
            settings.push(t("stays on top").to_owned());
        }
        if let Some(name) = &rule.display {
            settings.push(
                match displays.iter().find(|display| display.name == *name) {
                    Some(display) => message(
                        "window-rules-summary-display",
                        &[("display", &display.connector)],
                    ),
                    None => message(
                        "window-rules-summary-missing-display",
                        &[("display", connector_of(name))],
                    ),
                },
            );
        }
        message(
            "window-rules-summary",
            &[
                ("program", &self.name(&rule.program)),
                ("settings", &settings.join(", ")),
            ],
        )
    }

    fn rule_rows(&self, standing: &Standing, rows: &mut Vec<Row>) {
        if standing.rules.is_empty() {
            rows.push(Row::text(NONE, t("You have not made any rules.")));
        }
        for (index, rule) in standing.rules.iter().enumerate() {
            let name = self.name(&rule.program);
            rows.push(Row::text(
                &format!("{SUMMARY}{index}"),
                self.summary(rule, &standing.displays),
            ));
            rows.push(
                Row::button(
                    format!("{EDIT}#{index}"),
                    message("window-rules-edit", &[("program", &name)]),
                    true,
                )
                .with_action(target(EDIT, &rule.program, index)),
            );
            rows.push(
                Row::button(
                    format!("{REMOVE}#{index}"),
                    message("window-rules-remove", &[("program", &name)]),
                    true,
                )
                .with_action(target(REMOVE, &rule.program, index)),
            );
        }
        if standing.rules.len() >= standing.maximum {
            rows.push(Row::text(
                FULL,
                message(
                    "window-rules-full",
                    &[("count", &standing.maximum.to_string())],
                ),
            ));
        }
    }

    fn editor_rows(&self, rows: &mut Vec<Row>) {
        let loaded = self.standing.is_some();
        let draft = &self.draft;
        rows.push(Row::heading(
            EDITOR,
            if draft.editing.is_some() {
                t("Change rule")
            } else {
                t("New rule")
            },
        ));

        let offered = self.offered();
        let program = draft.program();
        let chosen = offered
            .iter()
            .position(|(offer, _)| Some(offer) == program.as_ref());
        let placeholder = if offered.is_empty() {
            t("No program has a window open")
        } else {
            t("Choose a program")
        };
        let options = offered
            .iter()
            .enumerate()
            .map(|(index, (offer, label))| {
                DropdownOption::new(target(PROGRAM_CHOICE, offer, index), label.clone())
            })
            .collect();
        rows.push(
            Row::dropdown(
                PROGRAM,
                t("Program"),
                options,
                chosen,
                loaded && !offered.is_empty(),
            )
            .with_placeholder(placeholder),
        );
        rows.push(Row::text(
            NAME_EXPLAINED,
            t("Or name a program the way it names its windows, for example org.gnome.Calculator."),
        ));
        let mut typed = Row::field(TYPED, t("Program by name"), &draft.typed);
        typed.enabled = loaded;
        rows.push(typed);

        let mut desktops = vec![DropdownOption::new(
            format!("{DESKTOP_CHOICE}0"),
            t("Where it would open"),
        )];
        desktops.extend((1..=DESKTOPS).map(|number| {
            DropdownOption::new(
                format!("{DESKTOP_CHOICE}{number}"),
                message(
                    "window-rules-desktop-number",
                    &[("number", &number.to_string())],
                ),
            )
        }));
        let desktop = match draft.desktop {
            None => Some(0),
            Some(number) => (1..=DESKTOPS)
                .contains(&number)
                .then_some(usize::from(number)),
        };
        rows.push(Row::dropdown(
            DESKTOP,
            t("Open on desktop"),
            desktops,
            desktop,
            loaded,
        ));

        let connected = self
            .standing
            .as_ref()
            .map_or(&[][..], |standing| &standing.displays);
        let mut displays = vec![DropdownOption::new(
            DISPLAY_CHOICE,
            t("Where it would open"),
        )];
        for (index, display) in connected.iter().enumerate() {
            displays.push(DropdownOption::new(
                format!("{DISPLAY_CHOICE}{}", display.name),
                message(
                    if display.primary {
                        "window-rules-display-main"
                    } else {
                        "window-rules-display-number"
                    },
                    &[
                        ("number", &(index + 1).to_string()),
                        ("connector", &display.connector),
                    ],
                ),
            ));
        }
        if let Some(name) = draft
            .display
            .as_ref()
            .filter(|name| !connected.iter().any(|display| display.name == **name))
        {
            displays.push(DropdownOption::new(
                format!("{DISPLAY_CHOICE}{name}"),
                message(
                    "window-rules-display-missing",
                    &[("connector", connector_of(name))],
                ),
            ));
        }
        let wanted = format!("{DISPLAY_CHOICE}{}", draft.display.as_deref().unwrap_or(""));
        let display = displays.iter().position(|option| option.id == wanted);
        rows.push(Row::dropdown(
            DISPLAY,
            t("Open on display"),
            displays,
            display,
            loaded,
        ));

        let placements = Placement::ALL
            .iter()
            .map(|placement| {
                DropdownOption::new(
                    format!("{PLACEMENT_CHOICE}{}", placement.token()),
                    placement.label(),
                )
            })
            .collect();
        rows.push(Row::dropdown(
            PLACEMENT,
            t("Where on the screen"),
            placements,
            Placement::ALL
                .iter()
                .position(|placement| *placement == draft.placement),
            loaded,
        ));
        rows.push(Row::choice(
            ABOVE,
            t("Keep it above other windows"),
            loaded && draft.keep_above,
            loaded,
        ));
        rows.push(Row::choice(
            NOT_ABOVE,
            t("Let other windows cover it"),
            loaded && !draft.keep_above,
            loaded,
        ));
        rows.push(Row::button(SAVE, t("Save rule"), self.can_save()));
        rows.push(Row::button(CANCEL, t("Cancel"), *draft != Draft::default()));
    }

    fn choose(&mut self, id: &str) {
        if let Some(rest) = id.strip_prefix(EDIT) {
            if let Some(program) = targeted(rest, &self.rule_programs()) {
                self.failures.acted();
                self.edit(&program);
            }
        } else if let Some(rest) = id.strip_prefix(REMOVE) {
            if let Some(program) = targeted(rest, &self.rule_programs()) {
                self.failures.acted();
                self.remove(&program);
            }
        } else if let Some(rest) = id.strip_prefix(PROGRAM_CHOICE) {
            let offered: Vec<Program> = self
                .offered()
                .into_iter()
                .map(|(program, _)| program)
                .collect();
            if let Some(program) = targeted(rest, &offered) {
                self.draft.chosen = Some(program);
                self.draft.typed.clear();
            }
        } else if let Some(number) = id.strip_prefix(DESKTOP_CHOICE) {
            if let Ok(number) = number.parse::<u8>() {
                self.draft.desktop = (1..=DESKTOPS).contains(&number).then_some(number);
            }
        } else if let Some(name) = id.strip_prefix(DISPLAY_CHOICE) {
            self.draft.display = (!name.is_empty()).then(|| name.to_owned());
        } else if let Some(token) = id.strip_prefix(PLACEMENT_CHOICE) {
            if let Some(placement) = Placement::ALL
                .into_iter()
                .find(|placement| placement.token() == token)
            {
                self.draft.placement = placement;
            }
        }
    }
}

impl Model for WindowRules {
    fn view(&self) -> View {
        let mut rows = vec![Row::text(
            EXPLAINED,
            t("A rule decides where a program's new windows open. Windows already open stay where they are."),
        )];
        if let Some(standing) = &self.standing {
            self.rule_rows(standing, &mut rows);
        }
        self.editor_rows(&mut rows);
        rows.push(Row::button(REFRESH, t("Refresh"), true));
        View {
            title: t("Window Rules").into(),
            rows,
            notice: self.failures.notice(),
        }
    }

    fn action(&mut self, action: Action) {
        match action {
            Action::Edit { id, value } => {
                if id == TYPED {
                    self.draft.type_program(value);
                }
            }
            Action::Activate { id, fields } => match id.as_str() {
                REFRESH => {
                    self.failures.acted();
                    self.refresh();
                }
                SAVE => {
                    self.take_typed(&fields);
                    self.save();
                }
                CANCEL => {
                    self.failures.acted();
                    self.draft = Draft::default();
                }
                ABOVE => self.draft.keep_above = true,
                NOT_ABOVE => self.draft.keep_above = false,
                chosen => self.choose(chosen),
            },
        }
    }

    fn refresh(&mut self) {
        self.call(&Request::Query {
            service: SERVICE,
            version: SERVICE_VERSION,
        });
    }

    /// Read as the page opens or comes back into view, by its own changes and by Refresh.
    fn refresh_within(&self) -> Option<std::time::Duration> {
        None
    }

    /// A rule written but not saved is asked about before the window closes
    /// over it, and saved by the same **Save rule** the page offers.
    fn unsaved(&self) -> Option<UnsavedForm> {
        self.can_save().then(|| UnsavedForm {
            what: t("the window rule").into(),
            save: SAVE.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_control_ui::RowKind;
    use seeddesk_settings_ui::test_support::{form_helpers, relay};
    use std::sync::{Arc, Mutex};

    fn standing() -> serde_json::Value {
        serde_json::json!({
            "result": "window_rules",
            "version": 1,
            "rules": [
                {"program": {"declared": "org.gnome.Nautilus"}, "desktop": 3, "placement": "maximized"},
            ],
            "maximum": 32,
            "programs": [
                {"program": {"declared": "org.gnome.Calculator"}, "name": "Calculator", "open": true},
                {"program": {"own": "seedterm"}, "name": "SeedTerm", "open": true},
                {"program": {"declared": "org.gnome.Nautilus"}, "name": "Files", "open": false},
            ],
            "displays": [
                {"name": "card0-DP-1", "connector": "DP-1", "primary": true},
                {"name": "card0-HDMI-A-1", "connector": "HDMI-A-1", "primary": false},
            ],
        })
    }

    fn desktop_answering(mut kept: serde_json::Value) -> (WindowRules, Arc<Mutex<Vec<String>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let page = WindowRules::with_relay(Box::new(move |body| {
            seen.lock()
                .unwrap()
                .push(String::from_utf8(body.to_vec()).unwrap());
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            if request["operation"] == "set" {
                kept["rules"] = request["rules"].clone();
            }
            Ok(serde_json::to_vec(&kept).unwrap())
        }));
        (page, sent)
    }

    fn desktop() -> (WindowRules, Arc<Mutex<Vec<String>>>) {
        desktop_answering(standing())
    }

    fn answering(answer: &'static [u8]) -> WindowRules {
        WindowRules::with_relay(relay::static_reply(answer))
    }

    #[track_caller]
    fn row(page: &WindowRules, id: &str) -> Row {
        form_helpers::require_row(&page.view(), id).clone()
    }

    #[track_caller]
    fn press_row(page: &mut WindowRules, id: &str) {
        let row = row(page, id);
        assert!(row.enabled, "{id} is not enabled");
        form_helpers::press(page, &row.action_id.unwrap_or(row.id));
    }

    #[track_caller]
    fn choose(page: &mut WindowRules, id: &str, label: &str) {
        let view = page.view();
        let dropdown = form_helpers::dropdown(&view, id);
        let option = dropdown
            .options
            .iter()
            .find(|option| option.label == label)
            .unwrap_or_else(|| panic!("{id} offers no {label}: {:?}", dropdown.options));
        form_helpers::press(page, &option.id);
    }

    #[track_caller]
    fn labels(page: &WindowRules, id: &str) -> Vec<String> {
        form_helpers::dropdown_labels(&page.view(), id)
    }

    #[track_caller]
    fn shown(page: &WindowRules, id: &str) -> String {
        form_helpers::dropdown(&page.view(), id)
            .shown()
            .0
            .to_owned()
    }

    fn last(sent: &Arc<Mutex<Vec<String>>>) -> String {
        sent.lock().unwrap().last().unwrap().clone()
    }

    #[test]
    fn opening_asks_the_desktop_and_lists_each_rule_by_name() {
        let (mut page, sent) = desktop();
        page.refresh();
        assert_eq!(
            *sent.lock().unwrap(),
            [r#"{"operation":"query","service":"window_rules","version":1}"#]
        );
        let view = page.view();
        assert_eq!(view.title, "Window Rules");
        assert_eq!(
            view.rows[0].id, EXPLAINED,
            "the window's header names the page already"
        );
        crate::test_support::keep_form_at_every_size(&view);
        assert_eq!(
            row(&page, "window-rules-rule#0").label,
            "Files: desktop 3, maximized"
        );
        let edit = row(&page, "window-rules-edit:#0");
        assert_eq!(edit.label, "Edit rule for Files");
        assert_eq!(
            edit.action_id.as_deref(),
            Some("window-rules-edit:declared:org.gnome.Nautilus")
        );
        assert_eq!(
            row(&page, "window-rules-remove:#0").label,
            "Remove rule for Files"
        );
        assert_eq!(row(&page, EDITOR).label, "New rule");
        assert_eq!(
            labels(&page, PROGRAM),
            ["Calculator", "SeedTerm"],
            "a program that has a rule is changed through it, not offered again"
        );
        assert_eq!(
            labels(&page, DISPLAY),
            [
                "Where it would open",
                "Display 1 · DP-1 (main)",
                "Display 2 · HDMI-A-1"
            ]
        );
        assert_eq!(
            labels(&page, DESKTOP),
            [
                "Where it would open",
                "Desktop 1",
                "Desktop 2",
                "Desktop 3",
                "Desktop 4",
                "Desktop 5",
                "Desktop 6",
                "Desktop 7",
                "Desktop 8",
                "Desktop 9",
                "Desktop 10"
            ]
        );
        assert_eq!(shown(&page, PLACEMENT), "Where the desktop puts it");
        assert!(page.view().notice.is_none());
    }

    #[test]
    fn a_new_rule_sends_the_whole_list_with_defaults_left_out() {
        let (mut page, sent) = desktop();
        page.refresh();
        assert!(!row(&page, SAVE).enabled, "no program is chosen");
        choose(&mut page, PROGRAM, "Calculator");
        assert!(
            !row(&page, SAVE).enabled,
            "a rule that changes nothing cannot be saved"
        );
        assert!(page.unsaved().is_none());
        choose(&mut page, DESKTOP, "Desktop 2");
        choose(&mut page, PLACEMENT, "Left half");
        press_row(&mut page, ABOVE);
        assert!(row(&page, SAVE).enabled);
        assert_eq!(
            page.unsaved().map(|unsaved| unsaved.save),
            Some(SAVE.into())
        );
        press_row(&mut page, SAVE);
        assert_eq!(
            last(&sent),
            r#"{"operation":"set","service":"window_rules","version":1,"rules":[{"program":{"declared":"org.gnome.Nautilus"},"desktop":3,"placement":"maximized"},{"program":{"declared":"org.gnome.Calculator"},"desktop":2,"placement":"left","keep_above":true}]}"#
        );
        assert_eq!(
            row(&page, "window-rules-rule#1").label,
            "Calculator: desktop 2, left half, stays on top"
        );
        assert_eq!(row(&page, EDITOR).label, "New rule", "the editor empties");
        assert!(!row(&page, SAVE).enabled);
        assert!(!row(&page, CANCEL).enabled);

        choose(&mut page, PROGRAM, "SeedTerm");
        choose(&mut page, DISPLAY, "Display 2 · HDMI-A-1");
        press_row(&mut page, SAVE);
        assert!(
            last(&sent).ends_with(r#"{"program":{"own":"seedterm"},"display":"card0-HDMI-A-1"}]}"#)
        );
        assert_eq!(
            row(&page, "window-rules-rule#2").label,
            "SeedTerm: on HDMI-A-1"
        );
    }

    #[test]
    fn a_program_named_by_hand_is_one_that_declares_its_identity() {
        let (mut page, sent) = desktop();
        page.refresh();
        form_helpers::edit(&mut page, TYPED, "  org.example.Editor ");
        choose(&mut page, PLACEMENT, "Floating, never tiled");
        assert_eq!(shown(&page, PROGRAM), "Choose a program");
        form_helpers::press_with(&mut page, SAVE, &[(TYPED, "  org.example.Editor ")]);
        assert!(last(&sent).ends_with(
            r#"{"program":{"declared":"org.example.Editor"},"placement":"floating"}]}"#
        ));
        assert_eq!(row(&page, TYPED).kind, RowKind::Field(String::new()));
        assert_eq!(
            row(&page, "window-rules-rule#1").label,
            "org.example.Editor: floating, never tiled"
        );

        // A typed program that already has a rule is not sent twice.
        let before = sent.lock().unwrap().len();
        form_helpers::edit(&mut page, TYPED, "org.gnome.Nautilus");
        press_row(&mut page, ABOVE);
        press_row(&mut page, SAVE);
        assert_eq!(sent.lock().unwrap().len(), before);
        assert_eq!(
            page.view().notice.as_deref(),
            Some("There is already a rule for Files. Edit that rule instead.")
        );
        assert_eq!(
            row(&page, TYPED).kind,
            RowKind::Field("org.gnome.Nautilus".into())
        );
    }

    #[test]
    fn editing_replaces_only_that_rule_and_keeps_its_place() {
        let mut kept = standing();
        kept["rules"] = serde_json::json!([
            {"program": {"declared": "org.gnome.Nautilus"}, "desktop": 3, "placement": "maximized"},
            {"program": {"declared": "org.gnome.Calculator"}, "desktop": null, "placement": "usual", "keep_above": true},
        ]);
        let (mut page, sent) = desktop_answering(kept);
        page.refresh();
        assert_eq!(
            row(&page, "window-rules-rule#1").label,
            "Calculator: stays on top",
            "an answer spelling out defaults reads the same"
        );
        press_row(&mut page, "window-rules-edit:#0");
        assert_eq!(row(&page, EDITOR).label, "Change rule");
        assert_eq!(shown(&page, PROGRAM), "Files");
        assert_eq!(shown(&page, DESKTOP), "Desktop 3");
        assert_eq!(shown(&page, PLACEMENT), "Maximized");
        assert_eq!(row(&page, NOT_ABOVE).kind, RowKind::Choice(true));
        assert!(!row(&page, SAVE).enabled, "nothing is changed yet");
        assert!(row(&page, CANCEL).enabled);

        choose(&mut page, DESKTOP, "Where it would open");
        assert!(row(&page, SAVE).enabled);
        press_row(&mut page, SAVE);
        assert_eq!(
            last(&sent),
            r#"{"operation":"set","service":"window_rules","version":1,"rules":[{"program":{"declared":"org.gnome.Nautilus"},"placement":"maximized"},{"program":{"declared":"org.gnome.Calculator"},"keep_above":true}]}"#
        );
        assert_eq!(row(&page, "window-rules-rule#0").label, "Files: maximized");
        assert_eq!(row(&page, EDITOR).label, "New rule");

        // Cancel leaves an edit without sending anything.
        let before = sent.lock().unwrap().len();
        press_row(&mut page, "window-rules-edit:#1");
        press_row(&mut page, ABOVE);
        choose(&mut page, PLACEMENT, "Right half");
        press_row(&mut page, CANCEL);
        assert_eq!(sent.lock().unwrap().len(), before);
        assert_eq!(row(&page, EDITOR).label, "New rule");
        assert_eq!(shown(&page, PLACEMENT), "Where the desktop puts it");
    }

    #[test]
    fn removing_sends_the_list_without_that_rule() {
        let (mut page, sent) = desktop();
        page.refresh();
        press_row(&mut page, "window-rules-edit:#0");
        press_row(&mut page, "window-rules-remove:#0");
        assert_eq!(
            last(&sent),
            r#"{"operation":"set","service":"window_rules","version":1,"rules":[]}"#
        );
        assert_eq!(row(&page, NONE).label, "You have not made any rules.");
        assert_eq!(
            row(&page, EDITOR).label,
            "New rule",
            "the rule being changed is gone"
        );
        assert!(labels(&page, PROGRAM).contains(&"Files".to_owned()));
    }

    #[test]
    fn a_press_acts_on_the_rule_its_button_named() {
        let (mut page, sent) = desktop();
        page.refresh();
        // The list changed after the person saw it: the press still names
        // Files, not whatever rule stands first now.
        form_helpers::press(&mut page, "window-rules-remove:declared:org.example.Gone");
        assert_eq!(sent.lock().unwrap().len(), 1, "no rule names that program");
        form_helpers::press(&mut page, "window-rules-remove:declared:org.gnome.Nautilus");
        assert!(last(&sent).ends_with(r#""rules":[]}"#));
    }

    #[test]
    fn a_refusal_is_shown_in_the_desktops_words_and_the_draft_is_kept() {
        let answered = Arc::new(Mutex::new(false));
        let first = answered.clone();
        let mut page = WindowRules::with_relay(Box::new(move |body| {
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            if request["operation"] == "set" {
                *first.lock().unwrap() = true;
                return Ok(br#"{"result":"unavailable","version":1,"reason":"Rules cannot be saved now."}"#.to_vec());
            }
            Ok(serde_json::to_vec(&standing()).unwrap())
        }));
        page.refresh();
        choose(&mut page, PROGRAM, "Calculator");
        choose(&mut page, DESKTOP, "Desktop 4");
        press_row(&mut page, SAVE);
        assert!(*answered.lock().unwrap());
        assert_eq!(
            page.view().notice.as_deref(),
            Some("Rules cannot be saved now.")
        );
        assert_eq!(shown(&page, PROGRAM), "Calculator");
        assert_eq!(shown(&page, DESKTOP), "Desktop 4");
        assert!(row(&page, SAVE).enabled, "the draft can be sent again");
        assert_eq!(
            row(&page, "window-rules-rule#0").label,
            "Files: desktop 3, maximized",
            "nothing changed"
        );

        // The form's timed re-reading leaves the reason standing; the
        // person's own Refresh clears it.
        page.refresh();
        assert_eq!(
            page.view().notice.as_deref(),
            Some("Rules cannot be saved now.")
        );
        press_row(&mut page, REFRESH);
        assert!(page.view().notice.is_none());
        assert_eq!(shown(&page, DESKTOP), "Desktop 4");
    }

    #[test]
    fn a_display_that_is_not_connected_is_named_as_such() {
        let mut kept = standing();
        kept["rules"] = serde_json::json!([
            {"program": {"declared": "org.gnome.Nautilus"}, "display": "card1-DP-2", "placement": "left"},
        ]);
        let (mut page, _) = desktop_answering(kept);
        page.refresh();
        assert_eq!(
            row(&page, "window-rules-rule#0").label,
            "Files: left half, on DP-2, which is not connected"
        );
        press_row(&mut page, "window-rules-edit:#0");
        assert_eq!(shown(&page, DISPLAY), "DP-2 (not connected)");
        assert_eq!(
            labels(&page, DISPLAY).last().map(String::as_str),
            Some("DP-2 (not connected)")
        );
        choose(&mut page, DISPLAY, "Display 1 · DP-1 (main)");
        assert!(!labels(&page, DISPLAY).contains(&"DP-2 (not connected)".to_owned()));
    }

    #[test]
    fn save_waits_for_room_and_the_page_lists_the_most_rules_the_desktop_keeps() {
        let mut kept = standing();
        let rules: Vec<_> = (0..32)
            .map(|index| {
                serde_json::json!({
                    "program": {"declared": format!("org.example.App{index}")},
                    "desktop": 1,
                })
            })
            .collect();
        kept["rules"] = rules.into();
        let (mut page, _) = desktop_answering(kept);
        page.refresh();
        let view = page.view();
        let rules = view.rows.iter().filter(|row| row.id.starts_with(SUMMARY));
        assert_eq!(rules.count(), 32);
        assert_eq!(
            row(&page, FULL).label,
            "The desktop keeps at most 32 rules. Remove one to add another."
        );
        choose(&mut page, PROGRAM, "Calculator");
        choose(&mut page, DESKTOP, "Desktop 2");
        assert!(!row(&page, SAVE).enabled, "a new rule does not fit");
        press_row(&mut page, "window-rules-edit:#5");
        choose(&mut page, DESKTOP, "Desktop 2");
        assert!(row(&page, SAVE).enabled, "a changed rule still fits");
    }

    #[test]
    fn a_program_too_long_to_name_in_a_press_is_pressed_by_its_place() {
        let long = format!("org.example.{}", "x".repeat(250));
        let mut kept = standing();
        kept["rules"] = serde_json::json!([
            {"program": {"declared": long}, "keep_above": true},
        ]);
        let (mut page, sent) = desktop_answering(kept);
        page.refresh();
        let edit = row(&page, "window-rules-edit:#0");
        assert_eq!(edit.action_id.as_deref(), Some("window-rules-edit:#0"));
        press_row(&mut page, "window-rules-remove:#0");
        assert!(last(&sent).ends_with(r#""rules":[]}"#));
    }

    #[test]
    fn an_older_or_unreachable_desktop_offers_nothing_to_change() {
        let mut page = answering(br#"{"error":"unknown service"}"#);
        page.refresh();
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("Restart SeedDesk")));

        let mut page = answering(
            br#"{"result":"window_rules","version":2,"rules":[],"maximum":32,"programs":[],"displays":[]}"#,
        );
        page.refresh();
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("Restart SeedDesk")));

        let mut page = WindowRules::new();
        page.refresh();
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("could not be reached")));
        assert!(!row(&page, PROGRAM).enabled);
        assert!(!row(&page, DESKTOP).enabled);
        assert!(!row(&page, SAVE).enabled);
        assert!(row(&page, REFRESH).enabled);
    }

    #[test]
    fn an_unconfirmed_change_keeps_what_was_shown_and_says_to_refresh() {
        let mut page = WindowRules::with_relay(relay::first_then_still_working(
            serde_json::to_vec(&standing()).unwrap(),
            "slow",
        ));
        page.refresh();
        press_row(&mut page, "window-rules-remove:#0");
        assert_eq!(
            row(&page, "window-rules-rule#0").label,
            "Files: desktop 3, maximized"
        );
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("did not confirm")));
    }

    #[test]
    fn every_placement_is_named_as_the_desktop_names_it() {
        for placement in Placement::ALL {
            assert_eq!(
                serde_json::to_value(placement).unwrap(),
                serde_json::Value::from(placement.token())
            );
            assert_eq!(placement.phrase().is_none(), placement.is_usual());
        }
        assert_eq!(connector_of("card0-DP-1"), "DP-1");
        assert_eq!(connector_of("card12-HDMI-A-1"), "HDMI-A-1");
        assert_eq!(connector_of("virtual"), "virtual");
    }

    #[test]
    fn a_desktop_that_misses_one_reading_keeps_its_rules_in_view() {
        let mut readings = 0;
        let mut page = WindowRules::with_relay(Box::new(move |_| {
            readings += 1;
            if readings == 2 {
                return Err(NoAnswer::Unreachable("reloading".into()));
            }
            Ok(serde_json::to_vec(&standing()).unwrap())
        }));
        page.refresh();
        assert_eq!(page.refresh_within(), None);
        let rules = page.view().rows;
        page.refresh();
        assert_eq!(page.view().rows, rules);
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("could not be reached")));
        page.refresh();
        assert!(page.view().notice.is_none());
    }
}

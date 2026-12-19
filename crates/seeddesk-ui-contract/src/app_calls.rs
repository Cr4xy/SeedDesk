//! App calls: the typed function interface between a Mutator chat and an
//! application window the person shared with it through Take Over.
//!
//! Every participating window answers four calls. `describe` lists its
//! command-table entries, the functions it declares and its pressable
//! controls; `command` runs one command-table entry by its stable action
//! number; `press` presses one control by its inventory identity after the
//! window revalidates it; `function` calls a declared function with typed
//! arguments. Replies report what the application actually did, unlike an
//! input receipt, which proves only dispatch.
//!
//! These are the bounded JSON shapes the compositor relays over the widget
//! inspector protocol (`protocols/seeddesk-widget-inspector-v1.xml`, edition
//! 7, and edition 8 for files) and the Mutator presents. The compositor
//! validates bounds and shape and never interprets a function; the
//! application's shell validates arguments against its own declarations, and
//! the Mutator validates them before sending. A picture result travels beside
//! the reply as a sealed memory file, never inside this JSON.
//!
//! A file argument never travels as bytes either. The agent names a file by
//! the path it sees in its sandbox; the Mutator opens it read-only beneath
//! the roots that sandbox was given and replaces the path with the file's
//! index among the call's files. The compositor hands each descriptor to the
//! window before the call, and the shell checks the delivered files against
//! the declaration ([`FunctionInfo::check_delivered`]).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The widget inspector edition this contract speaks: app calls with files.
pub const PROTOCOL_EDITION: u32 = 8;
/// The first widget inspector edition that answers app calls. A provider of
/// this edition receives calls without files.
pub const FIRST_EDITION: u32 = 7;
/// A complete encoded request, arguments included.
pub const MAX_REQUEST_BYTES: usize = 16 * 1024;
/// A complete encoded reply, description or value included.
pub const MAX_REPLY_BYTES: usize = 256 * 1024;
/// One returned PNG. Its Base64 form, with the reply, fits the window-control
/// response budget.
pub const MAX_PICTURE_BYTES: usize = 12 * 1024 * 1024;
/// One returned picture's pixels; the same bound as a window snapshot.
pub const MAX_PICTURE_PIXELS: u64 = 4 * 1024 * 1024;
pub const MAX_PICTURE_SIDE: u32 = 8192;
pub const MAX_COMMANDS: usize = 256;
pub const MAX_FUNCTIONS: usize = 64;
pub const MAX_CONTROLS: usize = 128;
pub const MAX_PARAMETERS: usize = 16;
pub const MAX_RECORD_FIELDS: usize = 32;
pub const MAX_CHOICES: usize = 64;
pub const MAX_LIST_ITEMS: u32 = 4096;
pub const MAX_TEXT_CHARS: u32 = 64 * 1024;
/// Text arguments must fit inside one request.
pub const MAX_ARGUMENT_TEXT_CHARS: u32 = 8 * 1024;
pub const MAX_NAME_BYTES: usize = 64;
pub const MAX_LABEL_CHARS: usize = 256;
pub const MAX_DESCRIPTION_CHARS: usize = 1024;
pub const MAX_MESSAGE_CHARS: usize = 2048;
pub const MAX_IDENTITY_BYTES: usize = 128;
pub const MAX_BUILD_ID_BYTES: usize = 128;
/// Nesting of list and record types, counting the outermost.
pub const MAX_TYPE_DEPTH: usize = 4;
/// A file argument as the agent passes it: a path in its sandbox.
pub const MAX_FILE_PATH_CHARS: u32 = 4096;
pub const MAX_FILE_KINDS: usize = 16;
/// A delivered file's own name, without its directory.
pub const MAX_FILE_NAME_BYTES: usize = 255;
/// Files one call carries: each comes from its own file parameter.
pub const MAX_CALL_FILES: usize = MAX_PARAMETERS;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// List commands, functions and pressable controls with current state.
    Describe,
    /// Run one enabled command-table entry, exactly as its menu item would.
    Command { command: u32 },
    /// Press one control. `revision` must be the one `describe` reported:
    /// a control that moved, changed or was replaced is refused.
    Press { control: String, revision: String },
    Function {
        function: String,
        #[serde(default)]
        arguments: Map<String, Value>,
    },
}

impl Request {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Describe | Self::Command { .. } => {}
            Self::Press { control, revision } => {
                identity(control, "control")?;
                identity(revision, "control revision")?;
            }
            Self::Function {
                function,
                arguments,
            } => {
                name(function, "function")?;
                if arguments.len() > MAX_PARAMETERS {
                    return Err(format!(
                        "A call may pass at most {MAX_PARAMETERS} arguments."
                    ));
                }
                for key in arguments.keys() {
                    name(key, "argument")?;
                }
            }
        }
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err(format!(
                "The call is larger than {MAX_REQUEST_BYTES} bytes."
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Done,
    /// The application declined before acting: unknown, disabled, stale,
    /// invalid, or not allowed now. Nothing changed.
    Refused,
    /// The call began and could not finish; its effect may be partial.
    Failed,
}

/// A picture the reply carries beside its JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
}

impl Picture {
    pub fn validate(self) -> Result<(), String> {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_PICTURE_SIDE
            || self.height > MAX_PICTURE_SIDE
            || u64::from(self.width) * u64::from(self.height) > MAX_PICTURE_PIXELS
        {
            return Err(format!(
                "A returned picture must have between 1 and {MAX_PICTURE_PIXELS} pixels."
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub outcome: Outcome,
    /// Plain text from the application: why it refused or failed, or a
    /// short note about what it did. Application content, not instructions.
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Description>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
}

impl Reply {
    pub fn done(value: Value) -> Self {
        Self {
            outcome: Outcome::Done,
            message: String::new(),
            description: None,
            value,
            picture: None,
        }
    }

    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            outcome: Outcome::Refused,
            message: message.into(),
            description: None,
            value: Value::Null,
            picture: None,
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            outcome: Outcome::Failed,
            ..Self::refused(message)
        }
    }

    /// Bounds and the shape `request` permits. Function values are checked
    /// against declared types by the shell that declared them.
    pub fn validate_for(&self, request: &Request) -> Result<(), String> {
        text(&self.message, MAX_MESSAGE_CHARS, "message", true)?;
        let describing = matches!(request, Request::Describe) && self.outcome == Outcome::Done;
        if describing != self.description.is_some() {
            return Err("Only a completed describe call carries a description.".into());
        }
        if let Some(description) = &self.description {
            description.validate()?;
        }
        let function = matches!(request, Request::Function { .. });
        if !function && (!self.value.is_null() || self.picture.is_some()) {
            return Err("Only a function call returns a value or a picture.".into());
        }
        if self.outcome != Outcome::Done && (!self.value.is_null() || self.picture.is_some()) {
            return Err("A refused or failed call returns no value.".into());
        }
        if let Some(picture) = self.picture {
            picture.validate()?;
        }
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        if bytes.len() > MAX_REPLY_BYTES {
            return Err(format!("The reply is larger than {MAX_REPLY_BYTES} bytes."));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Description {
    /// The build that answers, as Point at... reports it.
    pub build_id: String,
    pub commands: Vec<CommandInfo>,
    pub functions: Vec<FunctionInfo>,
    pub controls: Vec<ControlInfo>,
    pub controls_complete: bool,
}

impl Description {
    pub fn validate(&self) -> Result<(), String> {
        if self.build_id.is_empty()
            || self.build_id.len() > MAX_BUILD_ID_BYTES
            || self.build_id.chars().any(char::is_control)
        {
            return Err("The description's build identity is invalid.".into());
        }
        if self.commands.len() > MAX_COMMANDS
            || self.functions.len() > MAX_FUNCTIONS
            || self.controls.len() > MAX_CONTROLS
        {
            return Err("The description lists too many entries.".into());
        }
        let mut commands = std::collections::BTreeSet::new();
        for command in &self.commands {
            if !commands.insert(command.command) {
                return Err("A command number is listed twice.".into());
            }
            command.validate()?;
        }
        let mut functions = std::collections::BTreeSet::new();
        for function in &self.functions {
            if !functions.insert(function.name.as_str()) {
                return Err(format!("The function {} is declared twice.", function.name));
            }
            function.validate()?;
        }
        let mut controls = std::collections::BTreeSet::new();
        for control in &self.controls {
            if !controls.insert(control.control.as_str()) {
                return Err("A control identity is listed twice.".into());
            }
            control.validate()?;
        }
        Ok(())
    }

    pub fn function(&self, name: &str) -> Option<&FunctionInfo> {
        self.functions.iter().find(|function| function.name == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandInfo {
    /// The stable wire action number the window dispatches.
    pub command: u32,
    pub name: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub detail: String,
    /// The first shortcut, as the shortcut sheet writes it.
    #[serde(default)]
    pub shortcut: String,
    pub enabled: bool,
    pub checked: bool,
}

impl CommandInfo {
    fn validate(&self) -> Result<(), String> {
        text(&self.name, MAX_LABEL_CHARS, "command name", false)?;
        text(&self.group, MAX_LABEL_CHARS, "command group", true)?;
        text(&self.detail, MAX_DESCRIPTION_CHARS, "command detail", true)?;
        text(&self.shortcut, MAX_LABEL_CHARS, "command shortcut", true)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlInfo {
    /// The inventory's stable control identity, or a positional one the
    /// revision fences.
    pub control: String,
    /// Changes whenever the control's label, role, place or source does.
    pub revision: String,
    pub label: String,
    pub role: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<bool>,
}

impl ControlInfo {
    fn validate(&self) -> Result<(), String> {
        identity(&self.control, "control")?;
        identity(&self.revision, "control revision")?;
        text(&self.label, MAX_LABEL_CHARS, "control label", false)?;
        text(&self.role, MAX_NAME_BYTES, "control role", false)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionInfo {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub parameters: Vec<Parameter>,
    pub result: Type,
    /// Calling it changes or discards the person's work in a way they may
    /// not want undone silently. The Mutator requires explicit confirmation.
    #[serde(default)]
    pub destructive: bool,
}

impl FunctionInfo {
    fn validate(&self) -> Result<(), String> {
        name(&self.name, "function")?;
        text(
            &self.description,
            MAX_DESCRIPTION_CHARS,
            "function description",
            false,
        )?;
        if self.parameters.len() > MAX_PARAMETERS {
            return Err(format!(
                "The function {} declares more than {MAX_PARAMETERS} parameters.",
                self.name
            ));
        }
        let mut names = std::collections::BTreeSet::new();
        for parameter in &self.parameters {
            name(&parameter.name, "parameter")?;
            if !names.insert(parameter.name.as_str()) {
                return Err(format!(
                    "The parameter {} is declared twice.",
                    parameter.name
                ));
            }
            text(
                &parameter.description,
                MAX_DESCRIPTION_CHARS,
                "parameter description",
                false,
            )?;
            parameter.kind.validate(1, Role::Parameter)?;
        }
        self.result.validate(1, Role::Result)
    }

    /// Check a call's arguments, as the agent passes them, against these
    /// parameters. A file argument is still the path the agent named.
    pub fn check_arguments(&self, arguments: &Map<String, Value>) -> Result<(), String> {
        for key in arguments.keys() {
            if !self
                .parameters
                .iter()
                .any(|parameter| &parameter.name == key)
            {
                return Err(format!("{} has no parameter named {key}.", self.name));
            }
        }
        for parameter in &self.parameters {
            match arguments.get(&parameter.name) {
                Some(value) => parameter
                    .kind
                    .check(value)
                    .map_err(|error| format!("{}: {error}", parameter.name))?,
                None if parameter.required => {
                    return Err(format!(
                        "{} needs the argument {}.",
                        self.name, parameter.name
                    ))
                }
                None => {}
            }
        }
        Ok(())
    }

    pub fn file_parameters(&self) -> impl Iterator<Item = &Parameter> {
        self.parameters
            .iter()
            .filter(|parameter| matches!(parameter.kind, Type::File { .. }))
    }

    /// Check a call's arguments as the window receives them: each file
    /// argument is the index of one of `files`, each file is used by exactly
    /// one argument, and each is a kind and size its parameter accepts.
    pub fn check_delivered(
        &self,
        arguments: &Map<String, Value>,
        files: &[DeliveredFile],
    ) -> Result<(), String> {
        let mut used = vec![false; files.len()];
        let mut plain = arguments.clone();
        for parameter in self.file_parameters() {
            let Some(value) = plain.remove(&parameter.name) else {
                if parameter.required {
                    return Err(format!(
                        "{} needs the argument {}.",
                        self.name, parameter.name
                    ));
                }
                continue;
            };
            let index = value
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .filter(|index| *index < files.len())
                .ok_or_else(|| format!("{}: no file arrived for it", parameter.name))?;
            if std::mem::replace(&mut used[index], true) {
                return Err(format!("{}: its file is passed twice", parameter.name));
            }
            parameter
                .kind
                .check_file(&files[index])
                .map_err(|error| format!("{}: {error}", parameter.name))?;
        }
        if used.contains(&false) {
            return Err("A file arrived that no argument names.".into());
        }
        let others = Self {
            parameters: self
                .parameters
                .iter()
                .filter(|parameter| !matches!(parameter.kind, Type::File { .. }))
                .cloned()
                .collect(),
            ..self.clone()
        };
        others.check_arguments(&plain)
    }

    pub fn check_result(&self, reply: &Reply) -> Result<(), String> {
        if reply.outcome != Outcome::Done {
            return Ok(());
        }
        match &self.result {
            Type::Picture => match (reply.picture, reply.value.is_null()) {
                (Some(_), true) => Ok(()),
                _ => Err(format!("{} must return exactly one picture.", self.name)),
            },
            kind => {
                if reply.picture.is_some() {
                    return Err(format!("{} returns no picture.", self.name));
                }
                kind.check(&reply.value)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    pub name: String,
    pub description: String,
    #[serde(rename = "type")]
    pub kind: Type,
    #[serde(default = "required")]
    pub required: bool,
}

const fn required() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "type")]
    pub kind: Type,
    /// An optional field may be absent or null.
    #[serde(default)]
    pub optional: bool,
}

/// A bounded value type. Parameters take scalars and files; results may also
/// be lists, records or a picture.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Type {
    Nothing,
    Boolean,
    Integer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minimum: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        maximum: Option<i64>,
    },
    Number {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minimum: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        maximum: Option<f64>,
    },
    Text {
        max_chars: u32,
    },
    Choice {
        options: Vec<String>,
    },
    List {
        items: Box<Type>,
        max_items: u32,
    },
    Record {
        fields: Vec<Field>,
    },
    /// A PNG carried beside the reply.
    Picture,
    /// Parameter-only file: agent passes its sandbox path, window receives an open read-only file.
    /// `kinds` are MIME patterns matched by extension ([`file_kind`]); `max_bytes` is a
    /// plausibility bound, not a limit on the person's content.
    File {
        kinds: Vec<String>,
        max_bytes: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveredFile {
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Parameter,
    Result,
}

impl Type {
    pub const fn text(max_chars: u32) -> Self {
        Self::Text { max_chars }
    }

    pub const fn integer(minimum: Option<i64>, maximum: Option<i64>) -> Self {
        Self::Integer { minimum, maximum }
    }

    pub const fn number(minimum: Option<f64>, maximum: Option<f64>) -> Self {
        Self::Number { minimum, maximum }
    }

    pub fn file(kinds: &[&str], max_bytes: u64) -> Self {
        Self::File {
            kinds: kinds.iter().map(|kind| (*kind).to_owned()).collect(),
            max_bytes,
        }
    }

    pub fn list(items: Self, max_items: u32) -> Self {
        Self::List {
            items: Box::new(items),
            max_items,
        }
    }

    fn validate(&self, depth: usize, role: Role) -> Result<(), String> {
        if depth > MAX_TYPE_DEPTH {
            return Err(format!("Types nest at most {MAX_TYPE_DEPTH} levels deep."));
        }
        match self {
            Self::Boolean => Ok(()),
            Self::Nothing | Self::Picture if role == Role::Result && depth == 1 => Ok(()),
            Self::Nothing | Self::Picture => {
                Err("Only a function's whole result may be nothing or a picture.".into())
            }
            Self::File { kinds, max_bytes } => {
                if role != Role::Parameter || depth != 1 {
                    return Err("Only a function's parameter may be a file.".into());
                }
                if kinds.is_empty() || kinds.len() > MAX_FILE_KINDS {
                    return Err(format!(
                        "A file parameter accepts between 1 and {MAX_FILE_KINDS} kinds."
                    ));
                }
                if let Some(kind) = kinds.iter().find(|kind| !valid_kind_pattern(kind)) {
                    return Err(format!(
                        "The file kind {kind:?} must be a MIME pattern such as audio/* or video/mp4."
                    ));
                }
                if *max_bytes == 0 {
                    return Err("A file parameter must accept at least one byte.".into());
                }
                Ok(())
            }
            Self::Integer { minimum, maximum } => match (minimum, maximum) {
                (Some(minimum), Some(maximum)) if minimum > maximum => {
                    Err("An integer's minimum is above its maximum.".into())
                }
                _ => Ok(()),
            },
            Self::Number { minimum, maximum } => {
                if minimum.is_some_and(|value| !value.is_finite())
                    || maximum.is_some_and(|value| !value.is_finite())
                    || matches!((minimum, maximum), (Some(minimum), Some(maximum)) if minimum > maximum)
                {
                    return Err("A number's bounds are invalid.".into());
                }
                Ok(())
            }
            Self::Text { max_chars } => {
                let limit = if role == Role::Parameter {
                    MAX_ARGUMENT_TEXT_CHARS
                } else {
                    MAX_TEXT_CHARS
                };
                if (1..=limit).contains(max_chars) {
                    Ok(())
                } else {
                    Err(format!("Text may hold between 1 and {limit} characters."))
                }
            }
            Self::Choice { options } => {
                if options.is_empty() || options.len() > MAX_CHOICES {
                    return Err(format!(
                        "A choice offers between 1 and {MAX_CHOICES} options."
                    ));
                }
                let mut seen = std::collections::BTreeSet::new();
                for option in options {
                    text(option, MAX_LABEL_CHARS, "choice", false)?;
                    if !seen.insert(option.as_str()) {
                        return Err("A choice offers the same option twice.".into());
                    }
                }
                Ok(())
            }
            Self::List { .. } | Self::Record { .. } if role == Role::Parameter => {
                Err("Parameters take booleans, numbers, text, choices or files.".into())
            }
            Self::List { items, max_items } => {
                if !(1..=MAX_LIST_ITEMS).contains(max_items) {
                    return Err(format!(
                        "A list holds between 1 and {MAX_LIST_ITEMS} items."
                    ));
                }
                items.validate(depth + 1, role)
            }
            Self::Record { fields } => {
                if fields.is_empty() || fields.len() > MAX_RECORD_FIELDS {
                    return Err(format!(
                        "A record has between 1 and {MAX_RECORD_FIELDS} fields."
                    ));
                }
                let mut seen = std::collections::BTreeSet::new();
                for field in fields {
                    name(&field.name, "field")?;
                    if !seen.insert(field.name.as_str()) {
                        return Err(format!("The field {} is declared twice.", field.name));
                    }
                    text(
                        &field.description,
                        MAX_DESCRIPTION_CHARS,
                        "field description",
                        true,
                    )?;
                    field.kind.validate(depth + 1, role)?;
                }
                Ok(())
            }
        }
    }

    /// Whether `value` is one of this type's values, as the agent passes
    /// it: a file is the absolute path the agent reads it at.
    pub fn check(&self, value: &Value) -> Result<(), String> {
        match self {
            Self::File { .. } => {
                let path = value.as_str().ok_or("expected the path of a file")?;
                if !path.starts_with('/')
                    || path.chars().count() > MAX_FILE_PATH_CHARS as usize
                    || path.contains('\0')
                {
                    return Err(format!(
                        "expected an absolute path of at most {MAX_FILE_PATH_CHARS} characters"
                    ));
                }
                Ok(())
            }
            Self::Nothing => value
                .is_null()
                .then_some(())
                .ok_or_else(|| "expected no value".into()),
            Self::Picture => Err("a picture is not a JSON value".into()),
            Self::Boolean => value
                .is_boolean()
                .then_some(())
                .ok_or_else(|| "expected true or false".into()),
            Self::Integer { minimum, maximum } => {
                let number = value.as_i64().ok_or("expected a whole number")?;
                if minimum.is_some_and(|minimum| number < minimum)
                    || maximum.is_some_and(|maximum| number > maximum)
                {
                    return Err(format!("{number} is outside {}", bounds(minimum, maximum)));
                }
                Ok(())
            }
            Self::Number { minimum, maximum } => {
                let number = value
                    .as_f64()
                    .filter(|number| number.is_finite())
                    .ok_or("expected a number")?;
                if minimum.is_some_and(|minimum| number < minimum)
                    || maximum.is_some_and(|maximum| number > maximum)
                {
                    return Err(format!("{number} is outside {}", bounds(minimum, maximum)));
                }
                Ok(())
            }
            Self::Text { max_chars } => {
                let text = value.as_str().ok_or("expected text")?;
                if text.chars().count() > *max_chars as usize || text.contains('\0') {
                    return Err(format!(
                        "expected at most {max_chars} characters and no NUL"
                    ));
                }
                Ok(())
            }
            Self::Choice { options } => {
                let choice = value.as_str().ok_or("expected one of the options")?;
                if options.iter().any(|option| option == choice) {
                    Ok(())
                } else {
                    Err(format!("expected one of: {}", options.join(", ")))
                }
            }
            Self::List { items, max_items } => {
                let list = value.as_array().ok_or("expected a list")?;
                if list.len() > *max_items as usize {
                    return Err(format!("expected at most {max_items} items"));
                }
                for (index, item) in list.iter().enumerate() {
                    items
                        .check(item)
                        .map_err(|error| format!("item {index}: {error}"))?;
                }
                Ok(())
            }
            Self::Record { fields } => {
                let record = value.as_object().ok_or("expected a record")?;
                for key in record.keys() {
                    if !fields.iter().any(|field| &field.name == key) {
                        return Err(format!("unexpected field {key}"));
                    }
                }
                for field in fields {
                    match record.get(&field.name) {
                        Some(Value::Null) | None if field.optional => {}
                        Some(value) => field
                            .kind
                            .check(value)
                            .map_err(|error| format!("{}: {error}", field.name))?,
                        None => return Err(format!("missing field {}", field.name)),
                    }
                }
                Ok(())
            }
        }
    }
}

impl Type {
    pub fn check_file(&self, file: &DeliveredFile) -> Result<(), String> {
        let Self::File { kinds, max_bytes } = self else {
            return Err("expected no file".into());
        };
        if !valid_file_name(&file.name) {
            return Err("the file's name is not a plain file name".into());
        }
        if file.size > *max_bytes {
            return Err(format!(
                "{} is {} bytes; this accepts at most {max_bytes}",
                file.name, file.size
            ));
        }
        let kind = file_kind(&file.name);
        if !kinds.iter().any(|pattern| kind_matches(pattern, kind)) {
            return Err(format!(
                "{} is {kind}; this accepts {}",
                file.name,
                kinds.join(", ")
            ));
        }
        Ok(())
    }
}

/// A MIME pattern: `type/subtype`, `type/*` or `*/*`, in lowercase letters,
/// digits and `.+-`.
fn valid_kind_pattern(pattern: &str) -> bool {
    let part = |part: &str| {
        !part.is_empty()
            && part.len() <= MAX_NAME_BYTES
            && part.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".+-".contains(&byte)
            })
    };
    match pattern.split_once('/') {
        Some(("*", "*")) => true,
        Some((major, "*")) => part(major),
        Some((major, minor)) => part(major) && part(minor),
        None => false,
    }
}

pub fn kind_matches(pattern: &str, kind: &str) -> bool {
    match pattern.split_once('/') {
        Some(("*", "*")) => true,
        Some((major, "*")) => kind
            .split_once('/')
            .is_some_and(|(kind_major, _)| kind_major == major),
        _ => pattern == kind,
    }
}

pub fn valid_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_FILE_NAME_BYTES
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.chars().any(char::is_control)
}

/// Case-insensitive MIME kind by extension; unknown names yield `application/octet-stream`, which
/// only parameters accepting `application/octet-stream`, `application/*`, or `*/*` match.
pub fn file_kind(name: &str) -> &'static str {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "mp3" => "audio/mpeg",
        "oga" | "ogg" => "audio/ogg",
        "opus" => "audio/opus",
        "wav" => "audio/wav",
        "weba" => "audio/webm",
        "avi" => "video/x-msvideo",
        "m4v" | "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "ogv" => "video/ogg",
        "webm" => "video/webm",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "gif" => "image/gif",
        "jpeg" | "jpg" => "image/jpeg",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "csv" => "text/csv",
        "md" => "text/markdown",
        "srt" => "application/x-subrip",
        "txt" => "text/plain",
        "vtt" => "text/vtt",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn bounds<T: std::fmt::Display>(minimum: &Option<T>, maximum: &Option<T>) -> String {
    match (minimum, maximum) {
        (Some(minimum), Some(maximum)) => format!("{minimum} to {maximum}"),
        (Some(minimum), None) => format!("at least {minimum}"),
        (None, Some(maximum)) => format!("at most {maximum}"),
        (None, None) => "its range".into(),
    }
}

/// A machine name: a lowercase letter, then lowercase letters, digits and
/// underscores, at most 64 bytes.
pub fn valid_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= MAX_NAME_BYTES
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn name(value: &str, what: &str) -> Result<(), String> {
    if valid_name(value) {
        Ok(())
    } else {
        Err(format!(
            "The {what} name {value:?} must be lowercase letters, digits and underscores, starting with a letter, at most {MAX_NAME_BYTES} bytes."
        ))
    }
}

fn identity(value: &str, what: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > MAX_IDENTITY_BYTES || value.chars().any(char::is_control) {
        return Err(format!(
            "The {what} identity is empty, too long or invalid."
        ));
    }
    Ok(())
}

fn text(value: &str, limit: usize, what: &str, empty: bool) -> Result<(), String> {
    if (!empty && value.trim().is_empty())
        || value.chars().count() > limit
        || value
            .chars()
            .any(|character| character.is_control() && character != '\n' && character != '\t')
    {
        return Err(format!(
            "The {what} must be {}plain text of at most {limit} characters.",
            if empty { "" } else { "nonempty " }
        ));
    }
    Ok(())
}

/// The width and height a PNG's header declares, when `bytes` starts with a
/// well-formed PNG signature and header chunk. Pixels are not decoded.
pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    let header = bytes.get(..33)?;
    if &header[..8] != SIGNATURE
        || u32::from_be_bytes(header[8..12].try_into().ok()?) != 13
        || &header[12..16] != b"IHDR"
    {
        return None;
    }
    let width = u32::from_be_bytes(header[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(header[20..24].try_into().ok()?);
    Some((width, height))
}

#[cfg(test)]
#[path = "app_calls_tests.rs"]
mod tests;

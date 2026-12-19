//! Functions a window offers to a Mutator chat the person shared it with.
//!
//! Every window already answers app calls for its command table and its
//! pressable controls; the shell does that from the same table and inventory
//! the menus, palette and **Point at...** read. A window adds functions of its
//! own by returning them from [`Application::functions`] and running them in
//! [`Application::call_function`]:
//!
//! ```ignore
//! fn functions(&self, _window: WindowId) -> Vec<app_calls::Function> {
//!     vec![app_calls::Function::new("evaluate", "Calculate an expression and show its result.")
//!         .parameter("expression", "What to calculate, as it would be typed.", Type::text(256))
//!         .returns(Type::number(None, None))]
//! }
//!
//! fn call_function(&mut self, desk: &mut Desk<Self>, window: WindowId, call: &app_calls::Call) -> app_calls::Answer {
//!     match call.name() {
//!         "evaluate" => app_calls::Answer::value(self.evaluate(call.text("expression").unwrap())),
//!         _ => app_calls::Answer::unknown(call),
//!     }
//! }
//! ```
//!
//! The shell checks every argument against its declared type before
//! `call_function` runs, and checks the answer against the declared result before it leaves.
//! A function that needs longer than one dispatch keeps [`Call::pending`],
//! returns [`Answer::later`] and answers through [`Desk::answer`]. A picture
//! is returned as pixels or a PNG and travels as a sealed memory file. A
//! message longer than a reply may carry is cut short and says how much more
//! there was and which function tells the rest ([`Answer::rest_from`]),
//! rather than the whole answer being lost.
//!
//! A function takes a file the chat can read with a [`Type::file`]
//! parameter, which names the kinds it accepts and the size it considers
//! plausible. The chat passes a path; the window never sees it, nor opens
//! anything: it receives the file already open for reading, through
//! [`Call::file`], after the shell checked its kind and size:
//!
//! ```ignore
//! app_calls::Function::new("import_file", "Bring an audio file into the library.")
//!     .parameter("audio", "The file to bring in.", Type::file(&["audio/*"], 4 << 30))
//!
//! // in call_function:
//! let Some(audio) = call.file("audio") else { return app_calls::Answer::unknown(call) };
//! self.library.import(audio.file, &audio.name, audio.size)
//! ```
//!
//! A file the function does not take closes when the call is dropped.
//!
//! [`Application::functions`]: crate::shell::Application::functions
//! [`Application::call_function`]: crate::shell::Application::call_function
//! [`Desk::answer`]: crate::shell::Desk::answer

use seeddesk_ui::app_calls::{self as wire, Parameter, Picture};
pub use seeddesk_ui::app_calls::{
    DeliveredFile, Description, Field, FunctionInfo, Outcome, Reply, Request, Type,
};
use serde_json::{Map, Value};

use crate::shell::WindowId;

#[derive(Clone, Debug, PartialEq)]
pub struct Function(pub(crate) FunctionInfo);

impl Function {
    /// A function named `name` (lowercase letters, digits and underscores)
    /// that takes nothing and returns nothing until told otherwise.
    #[must_use]
    pub fn new(name: &str, description: impl Into<String>) -> Self {
        Self(FunctionInfo {
            name: name.to_owned(),
            description: description.into(),
            parameters: Vec::new(),
            result: Type::Nothing,
            destructive: false,
        })
    }

    #[must_use]
    pub fn parameter(mut self, name: &str, description: impl Into<String>, kind: Type) -> Self {
        self.0.parameters.push(Parameter {
            name: name.to_owned(),
            description: description.into(),
            kind,
            required: true,
        });
        self
    }

    #[must_use]
    pub fn optional(mut self, name: &str, description: impl Into<String>, kind: Type) -> Self {
        self.0.parameters.push(Parameter {
            name: name.to_owned(),
            description: description.into(),
            kind,
            required: false,
        });
        self
    }

    #[must_use]
    pub fn returns(mut self, kind: Type) -> Self {
        self.0.result = kind;
        self
    }

    /// Calling it changes or discards the person's work in a way they may
    /// not want done silently. The Mutator asks its agent to confirm.
    #[must_use]
    pub const fn destructive(mut self) -> Self {
        self.0.destructive = true;
        self
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }

    pub fn info(&self) -> &FunctionInfo {
        &self.0
    }
}

/// One call of a declared function, its arguments already checked against
/// the declaration.
#[derive(Clone, Debug)]
pub struct Call {
    pub(crate) pending: Pending,
    pub(crate) arguments: Map<String, Value>,
    /// The files passed to its file parameters, by parameter, until taken.
    /// Shared by the call's clones; what nobody takes closes with the last.
    pub(crate) files:
        std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, CallFile>>>,
}

/// Read-only passed file with basename only (no directory) and byte size captured at pass time.
/// Reading is up to the handler; read large files off the UI draw thread.
#[derive(Debug)]
pub struct CallFile {
    pub file: std::fs::File,
    pub name: String,
    pub size: u64,
}

#[derive(Debug)]
pub(crate) struct PassedFile {
    pub(crate) index: u32,
    pub(crate) file: std::fs::File,
    pub(crate) size: u64,
    pub(crate) name: String,
}

impl Call {
    pub fn name(&self) -> &str {
        &self.pending.function.name
    }

    pub fn boolean(&self, name: &str) -> Option<bool> {
        self.arguments.get(name).and_then(Value::as_bool)
    }

    pub fn integer(&self, name: &str) -> Option<i64> {
        self.arguments.get(name).and_then(Value::as_i64)
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        self.arguments.get(name).and_then(Value::as_f64)
    }

    /// A text or choice argument.
    pub fn text(&self, name: &str) -> Option<&str> {
        self.arguments.get(name).and_then(Value::as_str)
    }

    /// Take the file passed to the file parameter `name`. None when the
    /// call left that optional parameter out, or the file was taken before.
    pub fn file(&self, name: &str) -> Option<CallFile> {
        self.files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(name)
    }

    /// What answers this call later, through [`crate::shell::Desk::answer`],
    /// when it returns [`Answer::later`].
    pub fn pending(&self) -> Pending {
        self.pending.clone()
    }
}

#[derive(Clone, Debug)]
pub struct Pending {
    pub(crate) window: WindowId,
    pub(crate) query: u32,
    pub(crate) function: FunctionInfo,
}

impl Pending {
    pub fn window(&self) -> WindowId {
        self.window
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Answer(pub(crate) Kind, Option<String>);

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    Reply(Reply),
    Picture(Reply, Vec<u8>),
    Later,
}

impl Answer {
    const fn of(kind: Kind) -> Self {
        Self(kind, None)
    }

    pub fn done() -> Self {
        Self::of(Kind::Reply(Reply::done(Value::Null)))
    }

    pub fn value(value: impl serde::Serialize) -> Self {
        match serde_json::to_value(value) {
            Ok(value) => Self::of(Kind::Reply(Reply::done(value))),
            Err(error) => Self::failed(format!("The result could not be encoded: {error}")),
        }
    }

    pub fn png(png: Vec<u8>) -> Self {
        match wire::png_dimensions(&png) {
            Some((width, height)) => {
                let mut reply = Reply::done(Value::Null);
                reply.picture = Some(Picture { width, height });
                Self::of(Kind::Picture(reply, png))
            }
            None => Self::failed("The picture is not a PNG."),
        }
    }

    pub fn picture(width: u32, height: u32, rgba: &[u8]) -> Self {
        match crate::png::encode(width, height, rgba) {
            Ok(png) => Self::png(png),
            Err(error) => Self::failed(format!("The picture could not be encoded: {error}")),
        }
    }

    /// The function declined before acting; nothing changed.
    pub fn refused(message: impl Into<String>) -> Self {
        Self::of(Kind::Reply(Reply::refused(message)))
    }

    /// The function began and could not finish.
    pub fn failed(message: impl Into<String>) -> Self {
        Self::of(Kind::Reply(Reply::failed(message)))
    }

    /// A function the window declares but this `call` does not handle.
    pub fn unknown(call: &Call) -> Self {
        Self::refused(format!("This window cannot run {} now.", call.name()))
    }

    /// Answered later through [`crate::shell::Desk::answer`] with the
    /// call's [`Call::pending`].
    pub const fn later() -> Self {
        Self::of(Kind::Later)
    }

    /// The function whose answer tells everything a cut-short message left
    /// out, which the cut message names. Without one it names the window's
    /// diagnostics function in general words.
    #[must_use]
    pub fn rest_from(mut self, function: &str) -> Self {
        self.1 = Some(function.to_owned());
        self
    }

    #[must_use]
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        match &mut self.0 {
            Kind::Reply(reply) | Kind::Picture(reply, _) => reply.message = message.into(),
            Kind::Later => {}
        }
        self
    }

    /// The reply and picture to send for `function`, checked against its
    /// declaration. None while it is still to be answered.
    pub(crate) fn settle(self, function: &FunctionInfo) -> Option<(Reply, Option<Vec<u8>>)> {
        let (mut reply, picture) = match self.0 {
            Kind::Later => return None,
            Kind::Reply(reply) => (reply, None),
            Kind::Picture(reply, png) => (reply, Some(png)),
        };
        reply.message = shortened(reply.message, self.1.as_deref());
        if let Err(error) = function.check_result(&reply) {
            let message = format!(
                "{} ran, but its result does not match its declaration: {error}",
                function.name
            );
            return Some((Reply::failed(shortened(message, None)), None));
        }
        if picture
            .as_ref()
            .is_some_and(|png| png.len() > wire::MAX_PICTURE_BYTES)
        {
            return Some((Reply::failed("The picture is too large to return."), None));
        }
        Some((reply, picture))
    }
}

fn shortened(message: String, rest_from: Option<&str>) -> String {
    let length = message.chars().count();
    if length <= wire::MAX_MESSAGE_CHARS {
        return message;
    }
    let source = rest_from.map_or_else(
        || "the window's diagnostics function".to_owned(),
        |function| format!("`{function}`"),
    );
    // The note's own length depends on the count it states, which depends on
    // how much is kept; the longest count bounds it.
    let note = |more: usize| format!("… ({more} more characters; call {source} for all of them)");
    let room = wire::MAX_MESSAGE_CHARS.saturating_sub(note(length).chars().count());
    let kept: String = message.chars().take(room).collect();
    let more = length - room;
    format!("{kept}{}", note(more))
}

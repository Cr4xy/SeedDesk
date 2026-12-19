//! Shell side of app calls: serves describe/command/press from the command table and inventory, and
//! validates declared function calls. Grants no input serials, activation, or clipboard; press uses
//! the same revalidated path as a screen reader.

use super::{Application, Desk, Shell, Shown, WindowId};
use crate::accessibility::{Action, Target};
use crate::app_calls::{Answer, Call, CallFile, PassedFile, Pending};
use seeddesk_ui::accessibility::{Region, Source};
use seeddesk_ui::app_calls::{self as wire, CommandInfo, ControlInfo, Description, Reply, Request};
use serde::Deserialize;

/// One inventory node as the semantic collector reports it, read only for
/// what a press is checked against.
#[derive(Clone, Deserialize)]
struct Node {
    #[serde(default)]
    control_id: Option<String>,
    label: String,
    role: String,
    interaction: Interaction,
    region: Region,
    sources: Vec<Source>,
}

#[derive(Clone, Deserialize)]
struct Interaction {
    interactive: bool,
    enabled: bool,
    supports_press: bool,
    focused: Option<bool>,
    checked: Option<bool>,
    selected: Option<bool>,
    expanded: Option<bool>,
}

#[derive(Deserialize)]
struct Inventory {
    nodes: Vec<Node>,
    nodes_complete: bool,
}

impl Node {
    /// The identity an agent presses it by: its stable control identity, or
    /// its place in the inventory, which the revision fences.
    fn identity(&self, index: usize) -> String {
        self.control_id
            .clone()
            .unwrap_or_else(|| format!("#{index}"))
    }

    fn revision(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        serde_json::to_string(&(
            &self.label,
            &self.role,
            &self.region,
            &self.sources,
            self.interaction.checked,
            self.interaction.selected,
            self.interaction.expanded,
            self.interaction.focused,
        ))
        .unwrap_or_default()
        .hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }

    fn pressable(&self) -> bool {
        self.interaction.interactive && self.interaction.supports_press
    }
}

fn plain(text: &str, limit: usize) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(limit)
        .collect()
}

fn label(text: &str) -> String {
    let text = plain(text, wire::MAX_LABEL_CHARS);
    if text.trim().is_empty() {
        "Unnamed control".into()
    } else {
        text
    }
}

impl<A: Application> Shell<A> {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn app_call(&mut self, window: WindowId, query: u32, request: &str) {
        self.app_call_with_files(window, query, request, Vec::new());
    }

    /// Answer one call that passed `files`, now or later. Files the call
    /// does not take close with it.
    pub(super) fn app_call_with_files(
        &mut self,
        window: WindowId,
        query: u32,
        request: &str,
        files: Vec<PassedFile>,
    ) {
        let request = match serde_json::from_str::<Request>(request)
            .map_err(|error| error.to_string())
            .and_then(|request| request.validate().map(|()| request))
        {
            Ok(request) => request,
            Err(error) => {
                let reply = Reply::refused(format!(
                    "The call is not one this window understands: {error}"
                ));
                self.desk
                    .deliver_call(window, query, &Request::Describe, reply, None);
                return;
            }
        };
        let answer = match &request {
            _ if !files.is_empty() && !matches!(request, Request::Function { .. }) => {
                Some((Reply::refused("Only a function call passes files."), None))
            }
            Request::Describe => Some((self.describe(window), None)),
            Request::Command { command } => Some((self.call_command(window, *command), None)),
            Request::Press { control, revision } => {
                Some((self.call_press(window, control, revision), None))
            }
            Request::Function {
                function,
                arguments,
            } => self.call_function(window, query, function, arguments, files),
        };
        if let Some((reply, picture)) = answer {
            self.desk
                .deliver_call(window, query, &request, reply, picture);
        }
    }

    fn inventory(&mut self, window: WindowId) -> Option<Inventory> {
        let state = self.desk.state(window)?;
        let answer = seeddesk_app_ui::inventory::semantic(|| {
            crate::commands::inventory::for_window(
                &mut self.app,
                &self.desk,
                window,
                &state.commands,
                state.size,
                u32::MAX,
            )
        })?;
        serde_json::from_value(answer).ok()
    }

    fn describe(&mut self, window: WindowId) -> Reply {
        let table = crate::commands::for_window(&self.app, window);
        let commands = table
            .commands
            .iter()
            .filter(|command| !command.name.trim().is_empty())
            .take(wire::MAX_COMMANDS)
            .map(|command| CommandInfo {
                command: command.action,
                name: label(&command.name),
                group: plain(&command.group, wire::MAX_LABEL_CHARS),
                detail: plain(&command.detail, wire::MAX_DESCRIPTION_CHARS),
                shortcut: command
                    .shortcuts
                    .first()
                    .map(|shortcut| shortcut.label())
                    .unwrap_or_default(),
                enabled: command.enabled,
                checked: command.checked,
            })
            .collect::<Vec<_>>();
        let functions = self
            .app
            .functions(window)
            .into_iter()
            .map(|function| function.0)
            .collect();
        let (controls, controls_complete) = match self.inventory(window) {
            Some(inventory) => {
                let pressable = inventory
                    .nodes
                    .iter()
                    .enumerate()
                    .filter(|(_, node)| node.pressable())
                    .collect::<Vec<_>>();
                let complete = inventory.nodes_complete && pressable.len() <= wire::MAX_CONTROLS;
                let controls = pressable
                    .into_iter()
                    .take(wire::MAX_CONTROLS)
                    .map(|(index, node)| ControlInfo {
                        control: node.identity(index),
                        revision: node.revision(),
                        label: label(&node.label),
                        role: node.role.chars().take(wire::MAX_NAME_BYTES).collect(),
                        enabled: node.interaction.enabled,
                        checked: node.interaction.checked,
                        selected: node.interaction.selected,
                        expanded: node.interaction.expanded,
                        focused: node.interaction.focused,
                    })
                    .collect();
                (controls, complete)
            }
            None => (Vec::new(), false),
        };
        let description = Description {
            build_id: seeddesk_app_ui::build_identity::build_id().to_owned(),
            commands,
            functions,
            controls,
            controls_complete,
        };
        if let Err(error) = description.validate() {
            return Reply::failed(format!(
                "This window describes itself in a way app calls cannot carry: {error}"
            ));
        }
        let mut reply = Reply::done(serde_json::Value::Null);
        reply.description = Some(description);
        reply
    }

    fn call_command(&mut self, window: WindowId, command: u32) -> Reply {
        let table = crate::commands::for_window(&self.app, window);
        let Some(entry) = table.get(command) else {
            return Reply::refused(format!("This window has no command {command}."));
        };
        let name = entry.name.clone();
        if !entry.enabled {
            return Reply::refused(format!("{name} is not available right now."));
        }
        if self.desk.press_serial.is_some() || self.desk.held_window().is_some() {
            return Reply::refused(
                "The person is pressing in this window. Try again when they let go.",
            );
        }
        if self.table_command(window, command) {
            self.desk.redraw(window);
            let mut reply = Reply::done(serde_json::Value::Null);
            reply.message = format!("Ran {name}.");
            reply
        } else {
            Reply::refused(format!("{name} is not available right now."))
        }
    }

    fn call_press(&mut self, window: WindowId, control: &str, revision: &str) -> Reply {
        let Some(inventory) = self.inventory(window) else {
            return Reply::refused("This window describes no controls right now.");
        };
        let Some((_, node)) = inventory
            .nodes
            .iter()
            .enumerate()
            .find(|(index, node)| node.identity(*index) == control)
        else {
            return Reply::refused("That control is no longer in this window. Describe it again.");
        };
        if node.revision() != revision {
            return Reply::refused(
                "That control changed since it was described. Describe the window again before pressing it.",
            );
        }
        if !node.pressable() || !node.interaction.enabled {
            return Reply::refused(format!(
                "{} cannot be pressed right now.",
                label(&node.label)
            ));
        }
        let target = Target {
            window: window.serial(),
            control_id: node.control_id.clone(),
            role: node.role.clone(),
            label: node.label.clone(),
            region: node.region.clone(),
            sources: node.sources.clone(),
        };
        if super::accessibility::act_if(self, &target, &Action::Press, || true) {
            let mut reply = Reply::done(serde_json::Value::Null);
            reply.message = format!("Pressed {}.", label(&node.label));
            reply
        } else {
            Reply::refused(format!(
                "{} could not be pressed: it is covered, held, or no longer where it was described.",
                label(&node.label)
            ))
        }
    }

    fn call_function(
        &mut self,
        window: WindowId,
        query: u32,
        name: &str,
        arguments: &serde_json::Map<String, serde_json::Value>,
        files: Vec<PassedFile>,
    ) -> Option<(Reply, Option<Vec<u8>>)> {
        let Some(function) = self
            .app
            .functions(window)
            .into_iter()
            .map(|function| function.0)
            .find(|function| function.name == name)
        else {
            return Some((
                Reply::refused(format!("This window offers no function named {name}.")),
                None,
            ));
        };
        let files = match delivered_files(&function, arguments, files) {
            Ok(files) => files,
            Err(error) => return Some((Reply::refused(error), None)),
        };
        let call = Call {
            pending: Pending {
                window,
                query,
                function: function.clone(),
            },
            arguments: arguments.clone(),
            files: std::sync::Arc::new(std::sync::Mutex::new(files)),
        };
        let answer = self.app.call_function(&mut self.desk, window, &call);
        self.desk.redraw(window);
        answer.settle(&function)
    }
}

/// Validates function arguments and passed files against `function`'s declaration, mapping each
/// file by parameter name. Precondition: files arrive in index order matching their declared sizes.
fn delivered_files(
    function: &wire::FunctionInfo,
    arguments: &serde_json::Map<String, serde_json::Value>,
    files: Vec<PassedFile>,
) -> Result<std::collections::BTreeMap<String, CallFile>, String> {
    let mut delivered = Vec::with_capacity(files.len());
    for (position, file) in files.iter().enumerate() {
        let size = file
            .file
            .metadata()
            .ok()
            .filter(|metadata| metadata.is_file());
        if file.index as usize != position || size.map(|metadata| metadata.len()) != Some(file.size)
        {
            return Err("The files passed with this call did not arrive as it names them.".into());
        }
        delivered.push(wire::DeliveredFile {
            name: file.name.clone(),
            size: file.size,
        });
    }
    function.check_delivered(arguments, &delivered)?;
    let mut files = files.into_iter().map(Some).collect::<Vec<_>>();
    Ok(function
        .file_parameters()
        .filter_map(|parameter| {
            let index = arguments.get(&parameter.name)?.as_u64()?;
            let passed = files.get_mut(usize::try_from(index).ok()?)?.take()?;
            Some((
                parameter.name.clone(),
                CallFile {
                    file: passed.file,
                    name: passed.name,
                    size: passed.size,
                },
            ))
        })
        .collect())
}

impl<A: Application> Desk<A> {
    /// Answer a call that [`Answer::later`] left pending. A window that has
    /// closed since, or a call its shell already answered, takes nothing.
    pub fn answer(&mut self, pending: Pending, answer: Answer) {
        let reply = answer.settle(&pending.function).unwrap_or_else(|| {
            (
                Reply::failed("The call was answered with another postponement."),
                None,
            )
        });
        let request = Request::Function {
            function: pending.function.name.clone(),
            arguments: serde_json::Map::new(),
        };
        self.deliver_call(pending.window, pending.query, &request, reply.0, reply.1);
    }

    fn deliver_call(
        &mut self,
        window: WindowId,
        query: u32,
        request: &Request,
        reply: Reply,
        picture: Option<Vec<u8>>,
    ) {
        let (reply, picture) = match reply.validate_for(request) {
            Ok(()) => (reply, picture),
            Err(error) => (
                Reply::failed(format!("The answer could not be sent: {error}")),
                None,
            ),
        };
        let Some(state) = self.state_mut(window) else {
            return;
        };
        match &mut state.shown {
            Shown::Surface(surface) => {
                if let Some(inspector) = surface.inspector.as_ref() {
                    super::wayland::send_call_reply(inspector, query, &reply, picture.as_deref());
                }
            }
            #[cfg(any(test, feature = "test-support"))]
            Shown::Kept(kept) => kept.answered_calls.push((query, reply, picture)),
            _ => {}
        }
    }
}

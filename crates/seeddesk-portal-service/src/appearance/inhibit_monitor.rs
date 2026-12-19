//! Portal-owned monitoring sessions. The command and participant publication
//! are the same transaction used by the direct session-manager API.

use super::*;
use seeddesk_core::session_control::{
    self, EndSessionPhase, ParticipantState, PublishedParticipant, MAX_END_SESSION_PARTICIPANTS,
};

pub const SESSION_INTERFACE: &str = "org.freedesktop.portal.Session";

#[derive(Clone, Debug)]
pub struct Monitor {
    sender: String,
    handle: String,
    participant: PublishedParticipant,
}

impl Monitor {
    fn state_changed(&self, locked: Option<bool>) -> Message {
        let session_state = match self.participant.state {
            ParticipantState::Registered => 1,
            ParticipantState::QueryPending
            | ParticipantState::QueryApproved
            | ParticipantState::QueryRejected => 2,
            _ => 3,
        };
        let mut values = vec![entry("session-state", Value::Uint32(session_state))];
        if let Some(locked) = locked {
            values.push(entry("screensaver-active", Value::Bool(locked)));
        }
        directed(
            Message::signal(PORTAL_PATH, INHIBIT_INTERFACE, "StateChanged").with_body(vec![
                Value::ObjectPath(self.handle.clone()),
                Value::Array {
                    element: "{sv}".into(),
                    items: values,
                },
            ]),
            &self.sender,
        )
    }
}

fn entry(key: &str, value: Value) -> Value {
    crate::dbus_endpoint::dict_entry(key, value)
}

fn directed(mut message: Message, sender: &str) -> Message {
    message.destination = Some(sender.into());
    message
}

impl PortalState {
    pub fn monitor_senders(&self) -> impl Iterator<Item = &str> {
        self.monitors.iter().map(|monitor| monitor.sender.as_str())
    }

    pub fn remove_monitor_sender(&mut self, sender: &str) {
        self.monitors.retain(|monitor| monitor.sender != sender);
        self.monitor_messages
            .retain(|message| message.destination.as_deref() != Some(sender));
    }
    pub fn monitor_participants(&self) -> Vec<PublishedParticipant> {
        self.monitors
            .iter()
            .map(|monitor| monitor.participant)
            .collect()
    }

    pub fn sync_monitor_command(&mut self) -> Result<()> {
        let command = session_control::read_end_session_command(&self.runtime)?;
        if command == self.command {
            return Ok(());
        }
        self.command = command;
        let Some(command) = command else {
            return Ok(());
        };
        for monitor in &mut self.monitors {
            let participant = &mut monitor.participant;
            match command.phase {
                EndSessionPhase::Query => {
                    participant.transaction = Some(command.transaction);
                    participant.state = ParticipantState::QueryPending;
                }
                EndSessionPhase::End
                    if participant.transaction == Some(command.transaction)
                        && participant.state == ParticipantState::QueryApproved =>
                {
                    // The portal has no End response. Keep this pending until
                    // Ending has actually left our D-Bus connection.
                    participant.state = ParticipantState::EndPending;
                }
                EndSessionPhase::Cancel if participant.transaction == Some(command.transaction) => {
                    participant.transaction = None;
                    participant.state = ParticipantState::Registered;
                }
                _ => continue,
            }
            self.monitor_messages
                .push(monitor.state_changed(self.locked));
        }
        self.publish()
    }

    pub fn monitor_messages_flushed(&mut self) -> Result<()> {
        if !self.monitor_messages.is_empty() {
            return Ok(());
        }
        let mut changed = false;
        for monitor in &mut self.monitors {
            if monitor.participant.state == ParticipantState::EndPending {
                monitor.participant.state = ParticipantState::EndApproved;
                changed = true;
            }
        }
        if changed {
            if let Err(error) = self.publish() {
                for monitor in &mut self.monitors {
                    if monitor.participant.state == ParticipantState::EndApproved {
                        monitor.participant.state = ParticipantState::EndPending;
                    }
                }
                return Err(error);
            }
        }
        Ok(())
    }

    pub fn set_monitor_lock(&mut self, locked: bool) {
        if self.locked == Some(locked) {
            return;
        }
        self.locked = Some(locked);
        self.monitor_messages
            .extend(self.monitors.iter().map(|monitor| {
                directed(
                    Message::signal(PORTAL_PATH, INHIBIT_INTERFACE, "StateChanged").with_body(
                        vec![
                            Value::ObjectPath(monitor.handle.clone()),
                            Value::Array {
                                element: "{sv}".into(),
                                items: vec![entry("screensaver-active", Value::Bool(locked))],
                            },
                        ],
                    ),
                    &monitor.sender,
                )
            }));
    }

    pub fn owns_monitor(&self, path: Option<&str>) -> bool {
        path.is_some_and(|path| self.monitors.iter().any(|monitor| monitor.handle == path))
    }
}

pub fn create(call: &Message, state: &mut PortalState, portal: Option<&PortalService>) -> Message {
    let Some(sender) = unique_sender(call) else {
        return invalid_args(call, "CreateMonitor requires a unique D-Bus sender");
    };
    let [Value::Str(window), options] = call.body.as_slice() else {
        return invalid_args(call, "CreateMonitor expects a window and options");
    };
    let Some(options) = portal_options(options) else {
        return invalid_portal_argument(call, "CreateMonitor options are invalid");
    };
    if window.len() > MAX_WINDOW_IDENTIFIER_BYTES {
        return invalid_portal_argument(call, "the monitor window identifier is too large");
    }
    for name in ["handle_token", "session_handle_token"] {
        if portal_option(options, name)
            .is_some_and(|value| !matches!(value, Value::Str(token) if valid_handle_token(token)))
        {
            return invalid_portal_argument(call, "the monitor handle token is invalid");
        }
    }
    // Read before admission, rather than trusting the last notification. A
    // monitor cannot join between Query and End without first being queried.
    match session_control::read_end_session_command(&state.runtime) {
        Ok(Some(command)) if command.phase != EndSessionPhase::Cancel => {
            return failed(call, "the session is already ending")
        }
        Ok(_) => {}
        Err(_) => return failed(call, "the session state could not be read"),
    }
    if state.monitors.len() >= MAX_END_SESSION_PARTICIPANTS
        || state.used_monitor_paths.len() + 2 > MAX_DBUS_REQUESTS * 2
    {
        return failed(call, "this private bus has reached its monitor limit");
    }
    let callers = state
        .monitors
        .iter()
        .map(|monitor| monitor.sender.as_str())
        .chain(
            state
                .inhibitors
                .iter()
                .map(|inhibitor| inhibitor.sender.as_str()),
        )
        .collect::<BTreeSet<_>>();
    if !callers.contains(sender) && callers.len() >= MAX_DBUS_CALLERS {
        return failed(call, "this private bus has reached its caller limit");
    }
    let next = state.next_handle;
    state.next_handle = state.next_handle.saturating_add(1);
    let token = portal_option(options, "handle_token")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("seeddesk_monitor_{next}"));
    let session_token = portal_option(options, "session_handle_token")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("seeddesk_monitor_{next}"));
    let request = sender_handle(sender, &token);
    let handle = sender_handle(sender, &session_token).replacen("/request/", "/session/", 1);
    if [&request, &handle].into_iter().any(|path| {
        state.used_monitor_paths.contains(path)
            || state.owns_request(Some(path))
            || portal.is_some_and(|portal| portal.handle_path_was_used(path))
    }) {
        return Message::error_to(
            call,
            "org.freedesktop.portal.Error.Exists",
            "that monitor handle was already used",
        );
    }
    state.monitors.push(Monitor {
        sender: sender.into(),
        handle: handle.clone(),
        participant: PublishedParticipant {
            transaction: None,
            state: ParticipantState::Registered,
        },
    });
    if let Err(error) = state.publish() {
        state.monitors.pop();
        return failed(
            call,
            &format!("the session monitor could not be published: {error:#}"),
        );
    }
    state
        .used_monitor_paths
        .extend([request.clone(), handle.clone()]);
    state.monitor_messages.push(directed(
        Message::signal(&request, REQUEST_INTERFACE, "Response").with_body(vec![
            Value::Uint32(0),
            Value::Array {
                element: "{sv}".into(),
                items: vec![entry("session_handle", Value::Str(handle))],
            },
        ]),
        sender,
    ));
    state.monitor_messages.push(
        state
            .monitors
            .last()
            .expect("admitted monitor")
            .state_changed(state.locked),
    );
    Message::reply_to(call, vec![Value::ObjectPath(request)])
}

pub fn query_response(call: &Message, state: &mut PortalState) -> Message {
    let [Value::ObjectPath(handle)] = call.body.as_slice() else {
        return invalid_args(call, "QueryEndResponse expects a session handle");
    };
    if let Err(error) = state.sync_monitor_command() {
        return failed(
            call,
            &format!("the session state could not be read: {error:#}"),
        );
    }
    let Some(monitor) = state
        .monitors
        .iter_mut()
        .find(|monitor| &monitor.handle == handle)
    else {
        return failed(call, "that session monitor is no longer active");
    };
    if call.sender.as_deref() != Some(monitor.sender.as_str()) {
        return Message::error_to(
            call,
            "org.freedesktop.DBus.Error.AccessDenied",
            "only the monitor owner may answer its query",
        );
    }
    if monitor.participant.state != ParticipantState::QueryPending {
        return failed(call, "that session monitor has no pending query");
    }
    monitor.participant.state = ParticipantState::QueryApproved;
    if let Err(error) = state.publish() {
        state
            .monitors
            .iter_mut()
            .find(|monitor| &monitor.handle == handle)
            .expect("the responding monitor remains owned")
            .participant
            .state = ParticipantState::QueryPending;
        return failed(
            call,
            &format!("the query response could not be published: {error:#}"),
        );
    }
    Message::reply_to(call, Vec::new())
}

pub fn close(call: &Message, state: &mut PortalState) -> Message {
    if !call.body.is_empty() {
        return invalid_args(call, "Session.Close takes no arguments");
    }
    let Some(index) = state
        .monitors
        .iter()
        .position(|monitor| Some(monitor.handle.as_str()) == call.path.as_deref())
    else {
        return failed(call, "that session monitor is no longer active");
    };
    if call.sender.as_deref() != Some(state.monitors[index].sender.as_str()) {
        return Message::error_to(
            call,
            "org.freedesktop.DBus.Error.AccessDenied",
            "only the monitor owner may close it",
        );
    }
    let monitor = state.monitors.remove(index);
    state.monitor_messages.retain(|message| {
        !(message.is(INHIBIT_INTERFACE, "StateChanged")
            && message.body.first().and_then(Value::as_str) == Some(monitor.handle.as_str()))
    });
    if let Err(error) = state.publish() {
        eprintln!("portal_monitor_publication_failed error={error:#}");
    }
    state.monitor_messages.push(directed(
        Message::signal(&monitor.handle, SESSION_INTERFACE, "Closed").with_body(vec![
            Value::Array {
                element: "{sv}".into(),
                items: Vec::new(),
            },
        ]),
        &monitor.sender,
    ));
    Message::reply_to(call, Vec::new())
}

fn failed(call: &Message, message: &str) -> Message {
    Message::error_to(call, "org.freedesktop.portal.Error.Failed", message)
}

pub const SESSION_INTROSPECTION: &str = "<node><interface name=\"org.freedesktop.portal.Session\"><property name=\"version\" type=\"u\" access=\"read\"/><method name=\"Close\"/><signal name=\"Closed\"><arg type=\"a{sv}\"/></signal></interface></node>";

#[cfg(test)]
#[path = "inhibit_monitor_tests.rs"]
mod tests;

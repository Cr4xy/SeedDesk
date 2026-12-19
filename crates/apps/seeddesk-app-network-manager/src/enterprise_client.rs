//! Enterprise profile transactions and a narrowly scoped, non-storing secret agent.
use crate::{
    client::{Client, Command},
    dbus_util,
    enterprise::{self, Config, Method, Secret},
    nm,
};
use seeddesk_app_services::dbus::{CallHandler, Error, Message, Value, MESSAGE_TYPE_METHOD_CALL};
use std::time::Duration;

use super::enterprise_custody::{Custody, Outcome};

/// How long one admitted attempt may take to connect once NetworkManager has
/// started it.
const ATTEMPT: Duration = Duration::from_secs(90);

const AGENT_PATH: &str = "/org/freedesktop/NetworkManager/SecretAgent";
const AGENT_INTERFACE: &str = "org.freedesktop.NetworkManager.SecretAgent";

#[derive(Clone, Debug, PartialEq)]
pub struct SavedEdit {
    pub path: String,
    pub version: u64,
    pub settings: Value,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Loaded {
        token: u64,
        result: Result<(Box<Config>, SavedEdit), crate::service_locale::DeferredText>,
    },
    Saved {
        token: u64,
        saved: SavedEdit,
    },
    Finished {
        token: u64,
        result: Result<String, crate::service_locale::DeferredText>,
    },
    CredentialsNeeded(String),
}
#[derive(Default)]
pub struct Agent {
    pub owner: String,
    pub uuid: String,
    pub path: String,
    pub key: String,
    pub secret: Secret,
    pub notice: Option<String>,
    pub supplied_at: Option<std::time::Instant>,
}
impl Agent {
    fn expire_if_stale(&mut self) {
        if self.supplied_at.is_some_and(|at| at.elapsed() >= ATTEMPT) {
            self.secret.0.clear();
        }
    }
}
impl CallHandler for Agent {
    fn handle(&mut self, request: &Message) -> Option<Message> {
        self.expire_if_stale();
        if request.path.as_deref() != Some(AGENT_PATH)
            || request.interface.as_deref() != Some(AGENT_INTERFACE)
        {
            return None;
        }
        if self.owner.is_empty() || request.sender.as_deref() != Some(&self.owner) {
            return Some(Message::error_to(
                request,
                "org.freedesktop.DBus.Error.AccessDenied",
                "Only NetworkManager may request network credentials.",
            ));
        }
        let fail = |name: &str| {
            Message::error_to(
                request,
                &format!("org.freedesktop.NetworkManager.SecretAgent.Error.{name}"),
                "Open the enterprise settings and enter credentials to retry.",
            )
        };
        match request.member.as_deref()? {
            "GetSecrets" => {
                let uuid = request
                    .body
                    .first()
                    .map(|v| dbus_util::section_text(v, "connection", "uuid"))
                    .unwrap_or_default();
                let path = request
                    .body
                    .get(1)
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let setting = request.body.get(2).and_then(Value::as_str);
                let flags = request.body.get(4).and_then(Value::as_u64).unwrap_or(0);
                if self.uuid.is_empty()
                    || uuid != self.uuid
                    || path != self.path
                    || setting != Some("802-1x")
                {
                    return Some(fail("NoSecrets"));
                }
                if flags & 2 != 0 || self.secret.0.is_empty() {
                    self.secret.0.clear();
                    if flags & 1 != 0 {
                        self.notice = Some(self.path.clone());
                    }
                    return Some(fail("NoSecrets"));
                }
                let mut reply = Message::reply_to(request);
                reply.body.push(dbus_util::sections([(
                    "802-1x",
                    dbus_util::props([
                        ("name", Value::Str("802-1x".into())),
                        (
                            self.key.as_str(),
                            Value::Str(std::mem::take(&mut self.secret.0)),
                        ),
                    ]),
                )]));
                Some(reply)
            }
            "CancelGetSecrets" => {
                if request.body.first().and_then(Value::as_str) == Some(&self.path)
                    && request.body.get(1).and_then(Value::as_str) == Some("802-1x")
                {
                    self.secret.0.clear();
                    self.notice = None;
                }
                Some(Message::reply_to(request))
            }
            // This agent never owns stored secrets. Flag 0 is NM-owned; flag 2 is not saved.
            "SaveSecrets" => Some(fail("NotSupported")),
            "DeleteSecrets" => {
                if request.body.get(1).and_then(Value::as_str) == Some(&self.path) {
                    self.secret.0.clear();
                }
                Some(Message::reply_to(request))
            }
            _ => None,
        }
    }
}

impl Client {
    pub fn network_manager_owner(&mut self) -> Result<String, Error> {
        if let Some(owner) = &self.pinned_owner {
            return Ok(owner.clone());
        }
        let reply = self.call(dbus_util::name_owner_msg(nm::SERVICE))?;
        dbus_util::reply_unique_owner(&reply).ok_or_else(|| {
            Error::Protocol("NetworkManager did not identify its running service.".into())
        })
    }
    pub fn prepare_agent(
        &mut self,
        path: &str,
        settings: &Value,
        secret: Secret,
    ) -> Result<(), Error> {
        let owner = self.network_manager_owner()?;
        if self.agent.owner != owner {
            self.agent = Agent {
                owner,
                ..Default::default()
            };
            let registered = self.nm_call(
                "/org/freedesktop/NetworkManager/AgentManager",
                "org.freedesktop.NetworkManager.AgentManager",
                "Register",
                vec![Value::Str(format!(
                    "org.seeddesk.NetworkControl.p{}",
                    std::process::id()
                ))],
            );
            if let Err(error) = registered {
                self.agent.owner.clear();
                return Err(error);
            }
        }
        self.agent.path = path.into();
        self.agent.uuid = dbus_util::section_text(settings, "connection", "uuid");
        self.agent.key = (if settings
            .entry("802-1x")
            .is_some_and(|s| nm::strings(s, "eap") == ["tls"])
        {
            Method::Tls
        } else {
            Method::Peap
        })
        .secret_key()
        .into();
        self.agent.secret = secret;
        self.agent.supplied_at = Some(std::time::Instant::now());
        Ok(())
    }
    pub fn poll_enterprise(&mut self) -> Result<Vec<Event>, Error> {
        self.agent.expire_if_stale();
        if !self.agent.owner.is_empty() {
            if let Some(request) = self.connection.wait_for_message(Duration::from_millis(1))? {
                if request.kind == MESSAGE_TYPE_METHOD_CALL {
                    let answer = self.agent.handle(&request).unwrap_or_else(|| {
                        Message::error_to(
                            &request,
                            "org.freedesktop.DBus.Error.UnknownMethod",
                            "This method is not supported.",
                        )
                    });
                    self.connection.send(answer)?;
                }
            }
        }
        if let Some(path) = self.agent.notice.take() {
            if let Some(token) = self
                .enterprise_custody
                .as_ref()
                .filter(|c| c.operation.receipt().is_some_and(|r| r.path == path))
                .map(|c| c.operation.token)
            {
                let outcome = Outcome::Failed(crate::service_locale::deferred("NetworkManager needs new enterprise credentials. Choose Edit beside that saved network, enter credentials, and save and connect again.", &[]));
                let _ = self.finish_enterprise(token, outcome);
            }
            self.enterprise_events.push(Event::CredentialsNeeded(path));
        }
        self.keep_custody();
        Ok(std::mem::take(&mut self.enterprise_events))
    }
    fn settings_at(&mut self, path: &str) -> Result<SavedEdit, Error> {
        // Version first: a concurrent edit during GetSettings makes Update2 fail closed.
        let version = self.nm_version_id(path)?;
        if version == 0 {
            return Err(Error::Protocol("Editing enterprise profiles requires NetworkManager 1.44 or newer with profile version checks.".into()));
        }
        let settings = self.nm_get_settings(path)?;
        Ok(SavedEdit {
            path: path.into(),
            version,
            settings,
        })
    }
    pub fn load_enterprise(&mut self, token: u64, owner: &str, path: &str) {
        let result = self.with_owner(owner, |client| client.settings_at(path));
        let result = result
            .map_err(|e| enterprise_refusal(&e))
            .and_then(|saved| {
                Config::from_settings(&saved.settings).map(|config| (Box::new(config), saved))
            });
        self.enterprise_events.push(Event::Loaded { token, result });
    }
    pub fn save_enterprise(&mut self, command: &Command) {
        let Command::Enterprise {
            token,
            device,
            custody,
            ..
        } = command
        else {
            return;
        };
        // An earlier hold cannot still be here: saves are admitted one at a
        // time. Replacing one would settle it as uncertain.
        self.enterprise_custody = custody
            .as_ref()
            .map(|envelope| Custody::new(envelope, device.clone()));
        // Every mutation and activation in this transaction addresses one service incarnation.
        // A restart therefore fails the attempt rather than reinterpreting its object paths.
        let owner = match &self.enterprise_custody {
            Some(custody) => Ok(custody.operation.owner.clone()),
            None => self.network_manager_owner(),
        };
        let result = owner
            .and_then(|owner| self.with_owner(&owner, |client| client.save_and_activate(command)));
        match &result {
            Ok(active) => {
                if let Some(custody) = &mut self.enterprise_custody {
                    custody.active = Some(active.clone());
                    custody.deadline = Some(std::time::Instant::now() + ATTEMPT);
                }
            }
            Err(error) => {
                if let Some(custody) = self.enterprise_custody.take() {
                    custody.operation.settle(if custody.operation.cancelled() {
                        Outcome::Cancelled
                    } else if matches!(error, Error::Transport(_)) {
                        Outcome::Uncertain(enterprise_refusal(error))
                    } else {
                        Outcome::Failed(enterprise_refusal(error))
                    });
                }
            }
        }
        let result = result.map_err(|e| enterprise_refusal(&e));
        if result.is_err() {
            self.agent.secret.0.clear();
        }
        self.enterprise_events.push(Event::Finished {
            token: *token,
            result,
        });
        // A form cancelled while the manager was busy stops the attempt now.
        self.keep_custody();
    }

    /// Keep an admitted save's attempt to its rules: a cancelled form or a
    /// passed deadline stops exactly that attempt, on exactly its manager.
    fn keep_custody(&mut self) {
        let Some(custody) = &self.enterprise_custody else {
            return;
        };
        if custody.active.is_none() {
            return;
        }
        let token = custody.operation.token;
        let outcome = if custody
            .deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            Outcome::Failed(crate::service_locale::deferred(
                "The connection timed out. Check the supplied settings and retry.",
                &[],
            ))
        } else if custody.operation.cancelled() {
            Outcome::Cancelled
        } else {
            return;
        };
        let _ = self.finish_enterprise(token, outcome);
    }

    pub fn settle_custody(&mut self, machine: &crate::model::Machine) {
        let Some(custody) = &self.enterprise_custody else {
            return;
        };
        let Some(active) = &custody.active else {
            return;
        };
        let device = machine.devices.iter().find(|d| d.path == custody.device);
        let outcome = if device.is_some_and(|d| {
            d.state == crate::model::State::Connected
                && d.active.as_ref().is_some_and(|a| &a.path == active)
        }) {
            Outcome::Connected
        } else if !machine.activations.contains(active) {
            Outcome::Failed(crate::service_locale::deferred("The enterprise connection failed. Check the credentials, CA certificate, server domain and client key. Correct the supplied settings and retry.", &[]))
        } else {
            return;
        };
        if let Some(custody) = self.enterprise_custody.take() {
            custody.operation.settle(outcome);
        }
    }
    fn save_and_activate(&mut self, command: &Command) -> Result<String, Error> {
        let Command::Enterprise {
            token,
            device,
            access_point,
            name,
            ssid,
            config,
            secret,
            saved,
            ..
        } = command
        else {
            unreachable!()
        };
        let section = config
            .section(secret)
            .map_err(|error| Error::Protocol(error.to_string()))?;
        let mut current = if let Some(saved) = saved {
            let current = self.settings_at(&saved.path)?;
            if current.version != saved.version || current.settings != saved.settings {
                return Err(Error::Protocol(
                    "This saved profile changed elsewhere. Close this form and choose Edit again."
                        .into(),
                ));
            }
            if current
                .settings
                .entry("802-11-wireless")
                .map(|s| nm::bytes(s, "ssid"))
                .as_deref()
                != Some(ssid)
                || dbus_util::section_text(
                    &current.settings,
                    "802-11-wireless-security",
                    "key-mgmt",
                ) != "wpa-eap"
            {
                return Err(Error::Protocol("The selected profile is not this enterprise network. Close the form and select it again.".into()));
            }
            Config::from_settings(&current.settings)
                .map_err(|error| Error::Protocol(error.to_string()))?;
            let mut settings = current.settings.clone();
            enterprise::replace(&mut settings, "802-1x", section, false);
            // Changing credential retention is deliberate; preserve unrelated connection policy.
            if !config.remember {
                assert!(settings.entry("connection").is_some(), "profile connection");
                dbus_util::update_section_props(
                    &mut settings,
                    "connection",
                    [("autoconnect", Value::Bool(false))],
                );
            }
            self.prepare_agent(&current.path, &current.settings, secret.clone())?;
            self.nm_update2(&current.path, settings, 1 | 0x20 | 0x40, current.version)?;
            current
        } else {
            // Register before creating a profile, so an agent refusal cannot leave a partial setup.
            self.prepare_agent("", &Value::empty_options(), Secret::default())?;
            let settings = enterprise::profile(name, ssid, config, secret)
                .map_err(|error| Error::Protocol(error.to_string()))?;
            let reply = self.nm_call(
                dbus_util::SETTINGS_PATH,
                dbus_util::SETTINGS_INTERFACE,
                "AddConnection2",
                vec![settings, Value::U32(1 | 0x20), Value::empty_options()],
            )?;
            let path = reply
                .body
                .first()
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    Error::Protocol(
                        "The network manager did not identify the saved profile.".into(),
                    )
                })?
                .to_owned();
            // Publish the path even if a subsequent read fails: retry must never create duplicates.
            SavedEdit {
                path,
                version: 0,
                settings: Value::empty_options(),
            }
        };
        self.received(*token, &current);
        current = self.settings_at(&current.path)?;
        self.received(*token, &current);
        if self
            .enterprise_custody
            .as_ref()
            .is_some_and(|c| c.operation.cancelled())
        {
            return Err(Error::Protocol(
                "Connecting was cancelled. The saved profile was kept.".into(),
            ));
        }
        self.prepare_agent(&current.path, &current.settings, secret.clone())?;
        let reply = self.nm_activate(&current.path, device, access_point)?;
        let active = dbus_util::reply_object_path(&reply, 0).ok_or_else(|| {
            Error::Protocol("The network manager did not identify the connection attempt.".into())
        })?;
        self.enterprise_active = Some((*token, active.clone(), self.agent.owner.clone()));
        Ok(active)
    }
    /// One saved-profile receipt: kept with the admitted save at once, and
    /// told to the window with the next events.
    fn received(&mut self, token: u64, saved: &SavedEdit) {
        if let Some(custody) = &self.enterprise_custody {
            custody.operation.record(saved.clone());
        }
        self.enterprise_events.push(Event::Saved {
            token,
            saved: saved.clone(),
        });
    }

    pub fn cancel_enterprise(&mut self, token: u64) -> Result<(), Error> {
        self.finish_enterprise(token, Outcome::Cancelled)
    }

    /// Keep the operation unfinished until stopping its exact attempt has
    /// answered. A failed stop leaves the result uncertain, even when the
    /// reason for stopping was already known.
    fn finish_enterprise(&mut self, token: u64, outcome: Outcome) -> Result<(), Error> {
        let result = self.stop_enterprise(token);
        if let Some(custody) = self
            .enterprise_custody
            .take_if(|c| c.operation.token == token)
        {
            custody.operation.settle(match &result {
                Ok(true) => outcome,
                Ok(false) => {
                    Outcome::Uncertain(enterprise_refusal(&Error::Transport(String::new())))
                }
                Err(error) => Outcome::Uncertain(enterprise_refusal(error)),
            });
        }
        result.map(|_| ())
    }

    /// Whether this exact attempt is known stopped. Losing its service
    /// incarnation removes our authority without proving what became of it.
    fn stop_enterprise(&mut self, token: u64) -> Result<bool, Error> {
        if self
            .enterprise_active
            .as_ref()
            .is_some_and(|(id, _, _)| *id == token)
        {
            self.agent.secret.0.clear();
            let (_, path, owner) = self.enterprise_active.take().expect("matched attempt");
            if self.network_manager_owner()? != owner {
                return Ok(false);
            }
            // Address the exact manager incarnation, so a restarted service cannot reuse the path.
            self.nm_deactivate(&owner, &path)?;
        }
        Ok(true)
    }
}
const INTERRUPTED_MESSAGE: &str = "The connection to NetworkManager was interrupted. Close this form and check the saved network before retrying.";

/// The transport producer supplies this explicit descriptor; opaque service
/// text with the same words never controls whether a form is blocked.
pub fn is_interrupted(message: &crate::service_locale::DeferredText) -> bool {
    message.disposition == crate::service_locale::RetryDisposition::Interrupted
}
/// NM may echo an invalid property value. Never surface arbitrary remote detail from a secret-bearing call.
pub fn enterprise_refusal(error: &Error) -> crate::service_locale::DeferredText {
    match error {
        Error::Protocol(message) => message.clone().into(),
        Error::Remote { name, .. } if dbus_util::is_permission_denied(name) => crate::service_locale::deferred("This session is not allowed to save or activate that profile. Complete the system authorization prompt and retry.", &[]),
        Error::Remote { name, .. } if dbus_util::is_service_absent(name) => crate::service_locale::deferred("NetworkManager is unavailable. Retry when the network service is running.", &[]),
        Error::Transport(_) => crate::service_locale::deferred(INTERRUPTED_MESSAGE, &[]).with_disposition(crate::service_locale::RetryDisposition::Interrupted),
        _ => crate::service_locale::deferred("NetworkManager refused the enterprise connection. Check the method, credentials, certificate files and server domain, then retry. If the profile changed elsewhere, close this form and choose Edit again.", &[]),
    }
}

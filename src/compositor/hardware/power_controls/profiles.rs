//! Only the declared PowerProfiles interface is understood. No alternate
//! daemon, policy override, profile hold or CPU sysfs route is attempted.
use super::{Command, Desired};
use crate::{
    dbus::{
        Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
        PROPERTIES_INTERFACE,
    },
    desktop_protocol::{
        PowerOperation, PowerOutcome, PowerProfile, PowerProfileHold, PowerProfiles, PowerResult,
    },
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub(super) const SERVICE: &str = "org.freedesktop.UPower.PowerProfiles";
pub(super) const PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
pub(super) const INTERFACE: &str = SERVICE;
pub(super) const RETRY: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const CALL: crate::clock::Watchdog = crate::clock::Watchdog::named("broker.power_profile_call");

#[derive(Clone, Copy)]
enum Query {
    Match,
    Owner,
    Read { revision: u64 },
    Set { request: u64 },
}

struct Pending {
    query: Query,
    sender: String,
    deadline: Instant,
}

struct Selection {
    command: Command,
    profile: PowerProfile,
    deadline: Instant,
    verifying: bool,
}

pub(super) struct ProfileWait {
    call: Option<crate::clock::Until>,
    recovery: Option<crate::clock::Until>,
}

impl seeddesk_wait::Bound for ProfileWait {
    fn remaining(&self) -> Option<Duration> {
        let call = match &self.call {
            Some(bound) => seeddesk_wait::Bound::remaining(bound)?,
            None => Duration::MAX,
        };
        let recovery = match &self.recovery {
            Some(bound) => seeddesk_wait::Bound::remaining(bound)?,
            None => Duration::MAX,
        };
        Some(call.min(recovery))
    }

    fn moved(&self) -> Option<&seeddesk_wait::Wake> {
        self.call
            .as_ref()
            .and_then(seeddesk_wait::Bound::moved)
            .or_else(|| self.recovery.as_ref().and_then(seeddesk_wait::Bound::moved))
    }
}

/// The same state machine is stepped synchronously over an isolated socket
/// pair in tests. Production supplies the watchdog reading at each iteration.
pub(super) struct ProfileClient {
    pub(super) profiles: Option<PowerProfiles>,
    pub(super) result: Option<PowerResult>,
    results: Vec<PowerResult>,
    owner: Option<String>,
    pending: BTreeMap<u32, Pending>,
    revision: u64,
    dirty: bool,
    selection: Option<Selection>,
    recovery_due: Option<Instant>,
    recovery_used: bool,
}

impl ProfileClient {
    pub(super) fn take_results(&mut self) -> Vec<PowerResult> {
        std::mem::take(&mut self.results)
    }

    fn record(&mut self, result: PowerResult) {
        self.result = Some(result);
        // Production admission reserves at most 128 undelivered requests.
        self.results.push(result);
    }
    pub(super) fn wait_bound(&self) -> ProfileWait {
        let deadline = self
            .pending
            .values()
            .map(|p| p.deadline)
            .chain(self.selection.as_ref().map(|s| s.deadline))
            .min();
        ProfileWait {
            call: deadline.map(|deadline| CALL.until(deadline)),
            recovery: self.recovery_due.map(crate::clock::behaviour_until),
        }
    }
    pub(super) fn start(bus: &mut Connection) -> Result<Self> {
        Self::start_at(bus, CALL.now())
    }

    pub(super) fn start_at(bus: &mut Connection, now: Instant) -> Result<Self> {
        let mut client = Self {
            profiles: None,
            result: None,
            results: Vec::new(),
            owner: None,
            pending: BTreeMap::new(),
            revision: 0,
            dirty: false,
            selection: None,
            recovery_due: None,
            recovery_used: false,
        };
        for rule in [
            format!("type='signal',sender='{BUS_SERVICE}',path='{BUS_PATH}',interface='{BUS_INTERFACE}',member='NameOwnerChanged',arg0='{SERVICE}'"),
            format!("type='signal',sender='{SERVICE}',path='{PATH}',interface='{PROPERTIES_INTERFACE}',member='PropertiesChanged'"),
        ] {
            client.send(bus, Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                .with_body(vec![Value::Str(rule)]), Query::Match, BUS_SERVICE, now)?;
        }
        Ok(client)
    }

    fn send(
        &mut self,
        bus: &mut Connection,
        message: Message,
        query: Query,
        sender: &str,
        now: Instant,
    ) -> Result<()> {
        let serial = bus.send(message)?;
        self.pending.insert(
            serial,
            Pending {
                query,
                sender: sender.into(),
                deadline: now + CALL_TIMEOUT,
            },
        );
        Ok(())
    }

    fn finish(&mut self, outcome: PowerOutcome) {
        if let Some(selection) = self.selection.take() {
            if let Some(request) = selection.command.operation.request() {
                self.record(PowerResult { request, outcome });
            }
        }
        self.pending
            .retain(|_, pending| !matches!(pending.query, Query::Set { .. }));
    }

    pub(super) fn disconnected(&mut self) {
        self.profiles = None;
        self.owner = None;
        self.pending.clear();
        self.finish(PowerOutcome::Failed);
    }

    fn owner(&mut self, owner: Option<String>) {
        self.finish(PowerOutcome::DeviceChanged);
        self.owner = owner;
        self.profiles = None;
        self.revision = self.revision.wrapping_add(1);
        self.pending
            .retain(|_, pending| matches!(pending.query, Query::Match));
        self.dirty = self.owner.is_some();
        self.recovery_due = None;
        self.recovery_used = false;
    }

    fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.pending
            .retain(|_, pending| !matches!(pending.query, Query::Read { .. }));
        // Hide a stale inventory before admitting another explicit selection.
        self.profiles = None;
        self.dirty = true;
        self.recovery_due = None;
        self.recovery_used = false;
    }

    pub(super) fn submit(
        &mut self,
        bus: &mut Connection,
        command: Command,
        desired: &Desired,
    ) -> Result<()> {
        self.submit_at(bus, command, desired, CALL.now())
    }

    pub(super) fn submit_at(
        &mut self,
        bus: &mut Connection,
        command: Command,
        desired: &Desired,
        now: Instant,
    ) -> Result<()> {
        let PowerOperation::Profile { request, profile } = command.operation else {
            return Ok(());
        };
        let available = self
            .profiles
            .as_ref()
            .is_some_and(|state| state.available.contains(&profile));
        let outcome = if !desired.admits(&command) || self.owner.is_none() || !available {
            Some(PowerOutcome::Unavailable)
        } else if self.selection.is_some() {
            Some(PowerOutcome::Busy)
        } else {
            None
        };
        if let Some(outcome) = outcome {
            self.record(PowerResult { request, outcome });
            return Ok(());
        }
        let owner = self.owner.clone().unwrap();
        self.selection = Some(Selection {
            command,
            profile,
            deadline: now + CALL_TIMEOUT,
            verifying: false,
        });
        self.send(
            bus,
            Message::call(&owner, PATH, PROPERTIES_INTERFACE, "Set").with_body(vec![
                Value::Str(INTERFACE.into()),
                Value::Str("ActiveProfile".into()),
                Value::Variant(Box::new(Value::Str(profile.service_name().into()))),
            ]),
            Query::Set { request },
            &owner,
            now,
        )
    }

    pub(super) fn step(&mut self, bus: &mut Connection, desired: &Desired) -> Result<()> {
        self.step_at(bus, desired, CALL.now(), crate::clock::behaviour())
    }

    pub(super) fn step_at(
        &mut self,
        bus: &mut Connection,
        desired: &Desired,
        now: Instant,
        behaviour_now: Instant,
    ) -> Result<()> {
        if self.recovery_due.is_some_and(|due| behaviour_now >= due) {
            self.recovery_due = None;
            self.dirty = self.owner.is_some();
        }
        if self
            .selection
            .as_ref()
            .is_some_and(|s| !desired.admits(&s.command))
        {
            self.finish(PowerOutcome::Unavailable);
        }
        if self.selection.as_ref().is_some_and(|s| now >= s.deadline) {
            self.finish(PowerOutcome::Failed);
            // Timed-out Set may still apply on the daemon, so invalidate cached state.
            self.invalidate();
        }
        if self.pending.values().any(|p| now >= p.deadline) {
            self.disconnected();
            bail!("the power-profile service did not answer");
        }
        bus.flush()?;
        for message in bus.receive()? {
            self.message(bus, message, now, behaviour_now)?;
        }
        if self.dirty
            && self.owner.is_some()
            && !self
                .pending
                .values()
                .any(|p| matches!(p.query, Query::Read { .. }))
        {
            self.dirty = false;
            let owner = self.owner.clone().unwrap();
            self.send(
                bus,
                Message::call(&owner, PATH, PROPERTIES_INTERFACE, "GetAll")
                    .with_body(vec![Value::Str(INTERFACE.into())]),
                Query::Read {
                    revision: self.revision,
                },
                &owner,
                now,
            )?;
        }
        Ok(())
    }

    /// Unit fixtures supply daemon-stamped decoded messages. Account-side
    /// encoding intentionally omits Sender, which only a real bus may stamp;
    /// the headless session exercises that authenticated wire path separately.
    #[cfg(test)]
    pub(super) fn inject_message(
        &mut self,
        bus: &mut Connection,
        message: Message,
        now: Instant,
        behaviour_now: Instant,
    ) -> Result<()> {
        self.message(bus, message, now, behaviour_now)
    }

    fn message(
        &mut self,
        bus: &mut Connection,
        message: Message,
        now: Instant,
        behaviour_now: Instant,
    ) -> Result<()> {
        if message.kind == MessageKind::Signal {
            if message.sender.as_deref() == Some(BUS_SERVICE)
                && message.path.as_deref() == Some(BUS_PATH)
                && message.is(BUS_INTERFACE, "NameOwnerChanged")
            {
                if let [Value::Str(service), Value::Str(_old), Value::Str(new)] =
                    message.body.as_slice()
                {
                    if service == SERVICE && (new.is_empty() || unique_owner(new)) {
                        self.owner(if new.is_empty() {
                            None
                        } else {
                            Some(new.clone())
                        });
                    }
                }
            } else if message.sender.as_deref() == self.owner.as_deref()
                && self.owner.is_some()
                && message.path.as_deref() == Some(PATH)
                && message.is(PROPERTIES_INTERFACE, "PropertiesChanged")
            {
                if let [Value::Str(interface), changed, Value::Array { element, items }] =
                    message.body.as_slice()
                {
                    if interface == INTERFACE
                        && element == "s"
                        && dictionary(changed).is_ok()
                        && items.iter().all(|item| matches!(item, Value::Str(_)))
                    {
                        self.invalidate();
                    }
                }
            }
            return Ok(());
        }
        if !matches!(message.kind, MessageKind::MethodReturn | MessageKind::Error) {
            return Ok(());
        }
        let Some(serial) = message.reply_serial else {
            return Ok(());
        };
        let Some(pending) = self.pending.get(&serial) else {
            return Ok(());
        };
        if message.sender.as_deref() != Some(&pending.sender) {
            return Ok(()); // A foreign reply cannot retire a legitimate call.
        }
        let pending = self.pending.remove(&serial).unwrap();
        match pending.query {
            Query::Match => {
                ensure!(
                    message.kind == MessageKind::MethodReturn && message.body.is_empty(),
                    "power-profile signal subscription refused"
                );
                if !self
                    .pending
                    .values()
                    .any(|p| matches!(p.query, Query::Match))
                    && self.owner.is_none()
                {
                    self.send(
                        bus,
                        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                            .with_body(vec![Value::Str(SERVICE.into())]),
                        Query::Owner,
                        BUS_SERVICE,
                        now,
                    )?;
                }
            }
            Query::Owner => {
                if message.kind == MessageKind::Error {
                    ensure!(
                        matches!(
                            message.error_name.as_deref(),
                            Some(
                                "org.freedesktop.DBus.Error.NameHasNoOwner"
                                    | "org.freedesktop.DBus.Error.ServiceUnknown"
                            )
                        ),
                        "power-profile owner lookup failed"
                    );
                    self.owner(None);
                } else {
                    let [Value::Str(owner)] = message.body.as_slice() else {
                        bail!("invalid power-profile owner");
                    };
                    ensure!(unique_owner(owner), "invalid power-profile owner");
                    self.owner(Some(owner.clone()));
                }
            }
            Query::Read { revision } if revision == self.revision => {
                self.profiles = if message.kind == MessageKind::MethodReturn {
                    parse(&message.body).ok()
                } else {
                    None
                };
                if self.profiles.is_none() && !self.recovery_used {
                    self.recovery_used = true;
                    self.recovery_due = Some(behaviour_now + RETRY);
                }
                if self.selection.as_ref().is_some_and(|s| s.verifying) {
                    let selected = self.selection.as_ref().unwrap().profile;
                    let outcome = if self.profiles.as_ref().is_some_and(|p| p.active == selected) {
                        PowerOutcome::Accepted
                    } else {
                        PowerOutcome::Failed
                    };
                    self.finish(outcome);
                }
            }
            Query::Set { request }
                if self
                    .selection
                    .as_ref()
                    .is_some_and(|s| s.command.operation.request() == Some(request)) =>
            {
                if message.kind == MessageKind::MethodReturn && message.body.is_empty() {
                    self.selection.as_mut().unwrap().verifying = true;
                    self.invalidate();
                } else {
                    self.finish(PowerOutcome::Failed);
                    self.invalidate();
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn unique_owner(value: &str) -> bool {
    value.len() <= 128
        && value.strip_prefix(':').is_some_and(|name| {
            name.split_once('.').is_some_and(|(a, b)| {
                !a.is_empty()
                    && !b.is_empty()
                    && a.bytes().chain(b.bytes()).all(|b| b.is_ascii_digit())
            })
        })
}

fn dictionary(value: &Value) -> Result<BTreeMap<&str, &Value>> {
    let Value::Array { element, items } = value else {
        bail!("not a property dictionary");
    };
    ensure!(
        element == "{sv}" && items.len() <= 64,
        "invalid property dictionary"
    );
    let mut values = BTreeMap::new();
    for item in items {
        let Value::DictEntry(key, variant) = item else {
            bail!("invalid property row");
        };
        let (Value::Str(key), Value::Variant(value)) = (key.as_ref(), variant.as_ref()) else {
            bail!("invalid property types");
        };
        ensure!(
            values.insert(key.as_str(), value.as_ref()).is_none(),
            "duplicate property"
        );
    }
    Ok(values)
}

fn rows(value: &Value, maximum: usize) -> Result<Vec<BTreeMap<&str, &Value>>> {
    let Value::Array { element, items } = value else {
        bail!("not a property inventory");
    };
    ensure!(
        element == "a{sv}" && items.len() <= maximum,
        "invalid property inventory"
    );
    items.iter().map(dictionary).collect()
}

fn text<'a>(values: &BTreeMap<&str, &'a Value>, key: &str) -> Result<&'a str> {
    let Some(Value::Str(value)) = values.get(key).copied() else {
        bail!("missing string property");
    };
    ensure!(
        value.len() <= 256 && !value.chars().any(char::is_control),
        "invalid property text"
    );
    Ok(value)
}

pub(super) fn parse(body: &[Value]) -> Result<PowerProfiles> {
    let [value] = body else {
        bail!("invalid profile response");
    };
    let values = dictionary(value)?;
    let mut available = Vec::new();
    for row in rows(
        values
            .get("Profiles")
            .context("missing profile inventory")?,
        3,
    )? {
        let profile =
            PowerProfile::from_service_name(text(&row, "Profile")?).context("unknown profile")?;
        ensure!(!available.contains(&profile), "duplicate profile");
        available.push(profile);
    }
    let active = PowerProfile::from_service_name(text(&values, "ActiveProfile")?)
        .context("unknown active profile")?;
    ensure!(available.contains(&active), "active profile is unavailable");
    let reason = text(&values, "PerformanceDegraded")?;
    let mut holds = Vec::new();
    for row in rows(
        values
            .get("ActiveProfileHolds")
            .context("missing profile holds")?,
        64,
    )? {
        let profile = PowerProfile::from_service_name(text(&row, "Profile")?)
            .context("unknown held profile")?;
        ensure!(available.contains(&profile), "held profile is unavailable");
        holds.push(PowerProfileHold {
            profile,
            application: text(&row, "ApplicationId")?.into(),
            reason: text(&row, "Reason")?.into(),
        });
    }
    Ok(PowerProfiles {
        available,
        active,
        performance_degraded: (!reason.is_empty()).then(|| reason.into()),
        holds,
    })
}

//! The login a SeedDesk session runs inside.
//!
//! SeedDesk never makes a login by itself. Something whose job that is opens
//! one for the desktop user through the machine's own PAM stack — today the
//! console login `make run` opens on VT9, and the same holds for a display
//! manager — and the broker is started into it. Its fixed opener names the session,
//! the process the machine holds that session for, and the virtual terminal
//! the session is on; the broker drives exactly that terminal, places every
//! program it starts in that session's control group, and treats the session
//! ending as the desktop's logout.
//!
//! Keeping the login outside the broker is what lets the broker be replaced
//! underneath it: a restart stops one broker and starts the next inside the
//! same login, so nothing that opened the login sees the desktop end.

pub mod agent;

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};

use crate::dbus::{
    Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE, PROPERTIES_INTERFACE,
};

use crate::launcher::parse_proc_stat;

pub const LOGIN_SESSION_ID_ENV: &str = "SEEDDESK_LOGIN_SESSION_ID";
pub const LOGIN_SESSION_LEADER_ENV: &str = "SEEDDESK_LOGIN_SESSION_LEADER";
/// When that leader started, so a later process given the same PID is never
/// mistaken for it.
pub const LOGIN_SESSION_LEADER_START_ENV: &str = "SEEDDESK_LOGIN_SESSION_LEADER_START";
pub const SESSION_VT_ENV: &str = "SEEDDESK_SESSION_VT";
/// libseat's logind backend selects this exact session rather than the
/// broker's own cgroup or another graphical login of the same account.
pub const LIBSEAT_SESSION_ENV: &str = "XDG_SESSION_ID";
const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER: &str = "org.freedesktop.login1.Manager";
const LOGIND_SESSION: &str = "org.freedesktop.login1.Session";
/// The seat of the display manager that opened the login, when that display
/// manager can show a greeter for switching users. LightDM states it to every
/// session it starts as `XDG_SEAT_PATH`.
pub const DISPLAY_MANAGER_SEAT_ENV: &str = "SEEDDESK_DISPLAY_MANAGER_SEAT";
pub const DISPLAY_MANAGER_SEAT_SOURCE_ENV: &str = "XDG_SEAT_PATH";
/// Where LightDM keeps its seat objects.
const DISPLAY_MANAGER_SEAT_PREFIX: &str = "/org/freedesktop/DisplayManager/Seat";
pub const CONTROL_GROUP_ROOT: &str = "/sys/fs/cgroup";
/// The highest virtual terminal Linux numbers.
pub const MAX_VT: u8 = 63;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginSession {
    pub id: String,
    pub leader: u32,
    pub leader_start_ticks: u64,
    pub vt: u8,
    pub greeter_seat: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionPlacement {
    pub id: String,
    pub scope: PathBuf,
}

impl SessionPlacement {
    #[must_use]
    pub fn cgroup_procs(&self) -> PathBuf {
        self.scope.join("cgroup.procs")
    }

    /// Whether this is a session of `uid`'s: logind keeps every session of a
    /// user below that user's own slice.
    #[must_use]
    pub fn belongs_to(&self, uid: u32) -> bool {
        self.scope
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            == Some(format!("user-{uid}.slice").as_str())
    }
}

impl LoginSession {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let value = |name: &str| {
            lookup(name).with_context(|| format!("{name} is missing from the SeedDesk service"))
        };
        let session = Self {
            id: value(LOGIN_SESSION_ID_ENV)?,
            leader: value(LOGIN_SESSION_LEADER_ENV)?
                .parse()
                .with_context(|| format!("{LOGIN_SESSION_LEADER_ENV} is not a process"))?,
            leader_start_ticks: value(LOGIN_SESSION_LEADER_START_ENV)?
                .parse()
                .with_context(|| format!("{LOGIN_SESSION_LEADER_START_ENV} is not a start time"))?,
            vt: value(SESSION_VT_ENV)?
                .parse()
                .with_context(|| format!("{SESSION_VT_ENV} is not a virtual terminal"))?,
            greeter_seat: lookup(DISPLAY_MANAGER_SEAT_ENV),
        };
        session.validate()?;
        Ok(session)
    }

    pub fn from_process_environment() -> Result<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn validate(&self) -> Result<()> {
        if !valid_session_id(&self.id) {
            bail!("the login session identity {:?} is invalid", self.id);
        }
        if self.leader <= 1 || self.leader_start_ticks == 0 {
            bail!("the login session has no stable leader process");
        }
        if !valid_vt(self.vt) {
            bail!(
                "the login session's virtual terminal {} does not exist",
                self.vt
            );
        }
        if self
            .greeter_seat
            .as_deref()
            .is_some_and(|seat| !valid_display_manager_seat(seat))
        {
            bail!("the login names a display manager seat SeedDesk does not ask for a greeter");
        }
        Ok(())
    }

    #[must_use]
    pub fn unit_environment(&self) -> String {
        let seat = self
            .greeter_seat
            .as_deref()
            .map_or_else(String::new, |seat| {
                format!("Environment={DISPLAY_MANAGER_SEAT_ENV}={seat}\n")
            });
        format!(
            "Environment={LOGIN_SESSION_ID_ENV}={}\nEnvironment={LOGIN_SESSION_LEADER_ENV}={}\nEnvironment={LOGIN_SESSION_LEADER_START_ENV}={}\nEnvironment={SESSION_VT_ENV}={}\nEnvironment={LIBSEAT_SESSION_ENV}={}\nEnvironment=XDG_SESSION_TYPE=wayland\n{seat}",
            self.id, self.leader, self.leader_start_ticks, self.vt, self.id
        )
    }

    /// Refuses seat discovery: libseat must use logind and the very login
    /// this broker adopted. In libseat's logind backend a present but invalid
    /// XDG_SESSION_ID fails; only an absent one permits session discovery.
    pub fn check_seat_environment(&self, lookup: impl Fn(&str) -> Option<String>) -> Result<()> {
        self.validate()?;
        ensure!(
            lookup("LIBSEAT_BACKEND").as_deref() == Some("logind"),
            "SeedDesk requires exactly LIBSEAT_BACKEND=logind"
        );
        ensure!(
            lookup(LIBSEAT_SESSION_ENV).as_deref() == Some(self.id.as_str()),
            "libseat must select login session {} through {LIBSEAT_SESSION_ENV}",
            self.id
        );
        ensure!(
            lookup("XDG_SESSION_TYPE").as_deref() == Some("wayland"),
            "SeedDesk requires XDG_SESSION_TYPE=wayland"
        );
        Ok(())
    }

    /// Confirms logind still knows the adopted login as this user's local
    /// session on SeedDesk's seat and terminal, before libseat takes control.
    pub fn verify_logind(&self, uid: u32) -> Result<()> {
        let mut bus = system_bus()?;
        self.checked_logind_path(&mut bus, uid)?;
        Ok(())
    }

    /// Recovery is allowed only while the exact login is live and both host
    /// managers still report that the machine is running.
    pub fn broker_recovery_allowed(&self, uid: u32) -> Result<bool> {
        let mut bus = system_bus()?;
        let preparing = bus_call(
            &mut bus,
            Message::call(LOGIND, LOGIND_PATH, PROPERTIES_INTERFACE, "Get").with_body(vec![
                Value::Str(LOGIND_MANAGER.into()),
                Value::Str("PreparingForShutdown".into()),
            ]),
        )?;
        let state = bus_call(
            &mut bus,
            Message::call(
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                PROPERTIES_INTERFACE,
                "Get",
            )
            .with_body(vec![
                Value::Str("org.freedesktop.systemd1.Manager".into()),
                Value::Str("SystemState".into()),
            ]),
        )?;
        if !host_allows_broker_recovery(&preparing.body, &state.body)? {
            return Ok(false);
        }
        // A closing login is an end, never a crash to replace. Invalid or
        // unavailable logind facts likewise authorize no replacement.
        self.checked_logind_path(&mut bus, uid)?;
        Ok(true)
    }

    /// Activates this login's VT directly via logind (no tty/VT ioctl or password prompt), which
    /// the host permits for local logins before the broker acquires DRM access.
    pub fn activate(&self, uid: u32) -> Result<()> {
        let mut bus = system_bus()?;
        let path = self.checked_logind_path(&mut bus, uid)?;
        bus_call(
            &mut bus,
            Message::call(LOGIND, &path, LOGIND_SESSION, "Activate"),
        )
        .context("put the login's terminal on screen through logind")?;
        Ok(())
    }

    /// Waits for logind Active before returning: libseat reads Active once on seat open and misses
    /// activation if DRM devices are taken mid-switch.
    pub fn activate_and_await_active(
        &self,
        uid: u32,
        remaining: impl Fn() -> Option<Duration>,
    ) -> Result<bool> {
        let mut bus = system_bus()?;
        let path = self.checked_logind_path(&mut bus, uid)?;
        let owner = bus_call(
            &mut bus,
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                .with_body(vec![Value::Str(LOGIND.into())]),
        )?;
        let [Value::Str(owner)] = owner.body.as_slice() else {
            bail!("the system bus did not name logind");
        };
        ensure!(
            owner.starts_with(':') && !owner.contains('\'') && !path.contains('\''),
            "logind has no valid bus identity"
        );
        bus_call(
            &mut bus,
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(vec![
                Value::Str(format!(
                    "type='signal',sender='{owner}',path='{path}',\
                     interface='{PROPERTIES_INTERFACE}',member='PropertiesChanged'"
                )),
            ]),
        )
        .context("watch the login's activation")?;
        let bus = std::cell::RefCell::new(bus);
        await_login_active(
            || logind_session_active(&mut bus.borrow_mut(), &path),
            || {
                bus_call(
                    &mut bus.borrow_mut(),
                    Message::call(LOGIND, &path, LOGIND_SESSION, "Activate"),
                )
                .context("put the login's terminal on screen through logind")
                .map(drop)
            },
            || {
                let Some(left) = remaining() else {
                    return Ok(false);
                };
                let mut bus = bus.borrow_mut();
                bus.wait(Some(left));
                // Whatever arrived is only a reason to read `Active` again.
                bus.receive()?;
                Ok(true)
            },
        )
    }

    fn checked_logind_path(&self, bus: &mut Connection, uid: u32) -> Result<String> {
        self.validate()?;
        ensure!(
            self.placement()
                .is_some_and(|placement| placement.belongs_to(uid)),
            "login session {} has ended or is no longer a login of user {uid}",
            self.id
        );
        let reply = bus_call(
            bus,
            Message::call(LOGIND, LOGIND_PATH, LOGIND_MANAGER, "GetSession")
                .with_body(vec![Value::Str(self.id.clone())]),
        )?;
        let path = match reply.body.as_slice() {
            [Value::ObjectPath(path)] if path.starts_with("/org/freedesktop/login1/session/") => {
                path
            }
            _ => bail!("logind did not name the adopted login's session object"),
        };
        let properties = bus_call(
            bus,
            Message::call(LOGIND, path, PROPERTIES_INTERFACE, "GetAll")
                .with_body(vec![Value::Str(LOGIND_SESSION.to_owned())]),
        )?;
        check_logind_properties(self, uid, &properties.body)?;
        // Re-check leader_alive after logind reply in case the leader exited while logind answered.
        ensure!(
            self.leader_alive(),
            "the adopted login ended while logind was answering"
        );
        Ok(path.clone())
    }

    #[must_use]
    pub fn tty_path(&self) -> String {
        tty_path(self.vt)
    }

    /// Whether the process the session was opened for still runs. The
    /// machine holds a session for exactly as long as its leader lives, so a
    /// leader that is gone is a login that ended.
    #[must_use]
    pub fn leader_alive(&self) -> bool {
        process_start_ticks(self.leader) == Some(self.leader_start_ticks)
    }

    /// Uses session_containing_process because cgroup v2 memory control moves the leader into a
    /// login-leader subgroup.
    #[must_use]
    pub fn placement(&self) -> Option<SessionPlacement> {
        let placement = session_containing_process(self.leader)?;
        (placement.id == self.id && self.leader_alive()).then_some(placement)
    }
}

fn system_bus() -> Result<Connection> {
    // SAFETY: geteuid has no arguments or memory effects.
    Connection::open(Path::new("/run/dbus/system_bus_socket"), unsafe {
        libc::geteuid()
    })
    .context("connect to logind on the system message bus")
}

fn bus_call(bus: &mut Connection, message: Message) -> Result<Message> {
    let serial = bus.send(message)?;
    bus.await_reply(serial)
}

fn logind_session_active(bus: &mut Connection, path: &str) -> Result<bool> {
    let reply = bus_call(
        bus,
        Message::call(LOGIND, path, PROPERTIES_INTERFACE, "Get").with_body(vec![
            Value::Str(LOGIND_SESSION.into()),
            Value::Str("Active".into()),
        ]),
    )?;
    match reply.body.as_slice() {
        [Value::Variant(active)] => match active.as_ref() {
            Value::Bool(active) => Ok(*active),
            _ => bail!("logind returned an invalid activity for the login"),
        },
        _ => bail!("logind returned no activity for the login"),
    }
}

/// Requests activation if inactive, then re-reads `active()` after each notification until true or
/// `news()` times out; notifications only signal that some login property changed.
fn await_login_active(
    mut active: impl FnMut() -> Result<bool>,
    activate: impl FnOnce() -> Result<()>,
    mut news: impl FnMut() -> Result<bool>,
) -> Result<bool> {
    if active()? {
        return Ok(true);
    }
    activate()?;
    loop {
        if active()? {
            return Ok(true);
        }
        if !news()? {
            return Ok(false);
        }
    }
}

fn host_allows_broker_recovery(preparing: &[Value], state: &[Value]) -> Result<bool> {
    let [Value::Variant(preparing)] = preparing else {
        bail!("logind returned no shutdown state");
    };
    let Value::Bool(preparing) = preparing.as_ref() else {
        bail!("logind returned an invalid shutdown state");
    };
    let [Value::Variant(state)] = state else {
        bail!("systemd returned no machine state");
    };
    let state = state
        .as_str()
        .context("systemd returned an invalid machine state")?;
    Ok(!preparing
        && matches!(
            state,
            "initializing" | "starting" | "running" | "degraded" | "maintenance"
        ))
}

/// The machine's properties must agree with the login the controller handed
/// over. A matching environment alone cannot prove its user, seat or VT.
fn check_logind_properties(login: &LoginSession, uid: u32, body: &[Value]) -> Result<()> {
    let [properties] = body else {
        bail!("logind did not return the adopted login's properties");
    };
    let property = |name: &str| properties.entry(name);
    let user = match property("User").and_then(Value::as_struct) {
        Some([Value::Uint32(uid), Value::ObjectPath(_)]) => Some(*uid),
        _ => None,
    };
    let seat = match property("Seat").and_then(Value::as_struct) {
        Some([Value::Str(seat), Value::ObjectPath(_)]) => Some(seat.as_str()),
        _ => None,
    };
    ensure!(
        property("Id").and_then(Value::as_str) == Some(login.id.as_str())
            && user == Some(uid)
            && seat == Some(crate::system::SEAT_NAME)
            && property("VTNr").and_then(Value::as_i64) == Some(i64::from(login.vt))
            && property("Leader").and_then(Value::as_i64) == Some(i64::from(login.leader))
            && property("Remote").is_some_and(|value| matches!(value, Value::Bool(false)))
            && property("Class").and_then(Value::as_str) == Some("user")
            && matches!(
                property("State").and_then(Value::as_str),
                Some("active" | "online")
            ),
        "logind no longer records login session {} as user {uid}'s local login on {} and VT{}",
        login.id,
        crate::system::SEAT_NAME,
        login.vt
    );
    Ok(())
}

/// The session `pid` is placed in, read from its control group: that is what
/// polkit resolves a caller's session from, so it is the answer that counts.
#[must_use]
pub fn session_of_process(pid: u32) -> Option<SessionPlacement> {
    let recorded = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let (id, path) = parse_session_control_group(&recorded)?;
    Some(SessionPlacement {
        id,
        scope: Path::new(CONTROL_GROUP_ROOT).join(path),
    })
}

/// Finds the enclosing session scope at any cgroup depth (for processes launched in sub-groups
/// under the login scope); answers ownership, whereas [`session_of_process`] answers where a launch
/// is written.
#[must_use]
pub fn session_containing_process(pid: u32) -> Option<SessionPlacement> {
    session_containing_control_group(&fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?)
}

#[must_use]
pub fn session_containing_control_group(recorded: &str) -> Option<SessionPlacement> {
    let (id, path) = parse_containing_session_control_group(recorded)?;
    Some(SessionPlacement {
        id,
        scope: Path::new(CONTROL_GROUP_ROOT).join(path),
    })
}

/// When `pid` started, in clock ticks after boot, or nothing for a process
/// that does not exist.
#[must_use]
pub fn process_start_ticks(pid: u32) -> Option<u64> {
    let pid = i32::try_from(pid).ok()?;
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_proc_stat(pid, &stat)
        .ok()
        .map(|process| process.start_time)
}

/// Reads only the unified (`0::`) cgroup line and requires a direct `session-*.scope`; a process
/// still in a service cgroup has not joined a session yet, so launching into it would stay in that
/// service.
#[must_use]
pub fn parse_session_control_group(recorded: &str) -> Option<(String, String)> {
    let path = unified_control_group(recorded)?;
    let id = session_scope_id(path.rsplit('/').next()?)?;
    Some((id.to_owned(), path.trim_start_matches('/').to_owned()))
}

/// Matches logind's resolution: below leading `.slice` components, the first unit must be
/// `session-*.scope`; a session-named group nested under a service or user manager belongs to that
/// unit, not a session.
fn parse_containing_session_control_group(recorded: &str) -> Option<(String, String)> {
    let path = unified_control_group(recorded)?;
    let mut scope = Vec::new();
    for component in path.split('/').skip(1) {
        scope.push(component);
        if !component.ends_with(".slice") {
            let id = session_scope_id(component)?;
            return Some((id.to_owned(), scope.join("/")));
        }
    }
    None
}

/// The unified hierarchy's group in a `/proc/<pid>/cgroup` file, refused when
/// it is not absolute or traverses upwards: such a path names a group the
/// machine never placed anything in.
fn unified_control_group(recorded: &str) -> Option<&str> {
    let path = recorded
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?
        .trim();
    (path.starts_with('/') && !path.split('/').any(|component| component == "..")).then_some(path)
}

fn session_scope_id(name: &str) -> Option<&str> {
    let id = name.strip_prefix("session-")?.strip_suffix(".scope")?;
    valid_session_id(id).then_some(id)
}

/// A logind session identity as this desktop accepts one: letters and digits
/// only, which is every identity logind gives a login.
#[must_use]
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

#[must_use]
pub fn valid_display_manager_seat(path: &str) -> bool {
    path.strip_prefix(DISPLAY_MANAGER_SEAT_PREFIX)
        .is_some_and(|number| {
            !number.is_empty()
                && number.len() <= 4
                && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

#[must_use]
pub fn valid_vt(vt: u8) -> bool {
    (1..=MAX_VT).contains(&vt)
}

#[must_use]
pub fn tty_path(vt: u8) -> String {
    format!("/dev/tty{vt}")
}

/// The desktop logind records for login `id`, as its display manager or
/// opener declared it; `SeedDesk` names a SeedDesk login.
pub fn session_desktop(id: &str) -> Result<String> {
    ensure!(valid_session_id(id), "invalid login session identity");
    let mut bus = system_bus()?;
    let reply = bus_call(
        &mut bus,
        Message::call(LOGIND, LOGIND_PATH, LOGIND_MANAGER, "GetSession")
            .with_body(vec![Value::Str(id.to_owned())]),
    )?;
    let path = match reply.body.as_slice() {
        [Value::ObjectPath(path)] if path.starts_with("/org/freedesktop/login1/session/") => {
            path.clone()
        }
        _ => bail!("logind did not name login session {id}'s object"),
    };
    let desktop = bus_call(
        &mut bus,
        Message::call(LOGIND, &path, PROPERTIES_INTERFACE, "Get").with_body(vec![
            Value::Str(LOGIND_SESSION.into()),
            Value::Str("Desktop".into()),
        ]),
    )?;
    match desktop.body.as_slice() {
        [Value::Variant(value)] => value
            .as_str()
            .map(str::to_owned)
            .context("logind returned an invalid desktop for the login"),
        _ => bail!("logind returned no desktop for the login"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn await_login(readings: &[bool], news: usize) -> (usize, bool, usize, bool) {
        let read = std::cell::Cell::new(0);
        let activated = std::cell::Cell::new(false);
        let waited = std::cell::Cell::new(0);
        let answer = await_login_active(
            || {
                let reading = readings[read.get()];
                read.set(read.get() + 1);
                Ok(reading)
            },
            || {
                activated.set(true);
                Ok(())
            },
            || {
                waited.set(waited.get() + 1);
                Ok(waited.get() <= news)
            },
        )
        .unwrap();
        (read.get(), activated.get(), waited.get(), answer)
    }

    /// Guards seat-opening sequencing: libseat enables the seat only once logind reports the login
    /// active, while an already-active login must not trigger another activate call.
    #[test]
    fn the_seat_waits_for_logind_to_report_the_login_active() {
        assert_eq!(await_login(&[true], 0), (1, false, 0, true));
        assert_eq!(await_login(&[false, true], 0), (2, true, 0, true));
        assert_eq!(
            await_login(&[false, false, false, true], 5),
            (4, true, 2, true)
        );
        assert_eq!(await_login(&[false, false, false], 1), (3, true, 2, false));
    }

    #[test]
    fn shutdown_and_a_stopping_manager_never_allow_broker_replacement() {
        for preparing in [false, true] {
            for state in [
                "initializing",
                "starting",
                "running",
                "degraded",
                "maintenance",
                "stopping",
                "offline",
                "unknown",
            ] {
                assert_eq!(
                    host_allows_broker_recovery(
                        &[Value::Variant(Box::new(Value::Bool(preparing)))],
                        &[Value::Variant(Box::new(Value::Str(state.into())))]
                    )
                    .unwrap(),
                    !preparing
                        && matches!(
                            state,
                            "initializing" | "starting" | "running" | "degraded" | "maintenance"
                        )
                );
            }
        }
        assert!(host_allows_broker_recovery(&[], &[]).is_err());
    }
    use std::collections::BTreeMap;

    fn login() -> BTreeMap<&'static str, &'static str> {
        BTreeMap::from([
            (LOGIN_SESSION_ID_ENV, "7"),
            (LOGIN_SESSION_LEADER_ENV, "4242"),
            (LOGIN_SESSION_LEADER_START_ENV, "99"),
            (SESSION_VT_ENV, "9"),
        ])
    }

    fn read(values: &BTreeMap<&'static str, &'static str>) -> Result<LoginSession> {
        LoginSession::from_lookup(|name| values.get(name).map(|value| (*value).to_owned()))
    }

    #[test]
    fn a_unit_names_one_whole_login_and_reads_back_as_it() {
        let session = read(&login()).unwrap();
        assert_eq!(
            session,
            LoginSession {
                id: "7".to_owned(),
                leader: 4242,
                leader_start_ticks: 99,
                vt: 9,
                greeter_seat: None,
            }
        );
        let environment = session.unit_environment();
        let assignments: BTreeMap<_, _> = environment
            .lines()
            .map(|line| {
                line.strip_prefix("Environment=")
                    .and_then(|line| line.split_once('='))
                    .unwrap()
            })
            .collect();
        assert_eq!(
            LoginSession::from_lookup(|name| assignments
                .get(name)
                .map(|value| (*value).to_owned()))
            .unwrap(),
            session,
            "what a unit states is exactly what the broker reads back"
        );
        assert_eq!(session.tty_path(), "/dev/tty9");
    }

    #[test]
    fn seat_discovery_and_a_different_login_or_backend_are_refused() {
        let session = read(&login()).unwrap();
        let selected = BTreeMap::from([
            ("LIBSEAT_BACKEND", "logind"),
            (LIBSEAT_SESSION_ENV, "7"),
            ("XDG_SESSION_TYPE", "wayland"),
        ]);
        let check = |values: &BTreeMap<&str, &str>| {
            session.check_seat_environment(|name| values.get(name).map(|value| (*value).to_owned()))
        };
        assert!(check(&selected).is_ok());
        for missing in selected.keys() {
            let mut values = selected.clone();
            values.remove(missing);
            assert!(
                check(&values).is_err(),
                "seat discovery allowed without {missing}"
            );
        }
        for (name, value) in [
            ("LIBSEAT_BACKEND", "builtin"),
            ("LIBSEAT_BACKEND", "seatd"),
            ("LIBSEAT_BACKEND", ""),
            (LIBSEAT_SESSION_ENV, "c2"),
            (LIBSEAT_SESSION_ENV, ""),
            ("XDG_SESSION_TYPE", "x11"),
        ] {
            let mut values = selected.clone();
            values.insert(name, value);
            assert!(check(&values).is_err(), "accepted {name}={value}");
        }
    }

    fn logind_properties() -> BTreeMap<&'static str, Value> {
        BTreeMap::from([
            ("Id", Value::Str("7".into())),
            (
                "User",
                Value::Struct(vec![
                    Value::Uint32(1000),
                    Value::ObjectPath("/org/freedesktop/login1/user/_1000".into()),
                ]),
            ),
            (
                "Seat",
                Value::Struct(vec![
                    Value::Str("seat0".into()),
                    Value::ObjectPath("/org/freedesktop/login1/seat/seat0".into()),
                ]),
            ),
            ("VTNr", Value::Uint32(9)),
            ("Leader", Value::Uint32(4242)),
            ("Remote", Value::Bool(false)),
            ("Class", Value::Str("user".into())),
            ("State", Value::Str("active".into())),
        ])
    }

    fn check_properties(properties: BTreeMap<&str, Value>) -> Result<()> {
        let properties = Value::Array {
            element: "{sv}".into(),
            items: properties
                .into_iter()
                .map(|(name, value)| {
                    Value::DictEntry(
                        Box::new(Value::Str(name.into())),
                        Box::new(Value::Variant(Box::new(value))),
                    )
                })
                .collect(),
        };
        check_logind_properties(&read(&login()).unwrap(), 1000, &[properties])
    }

    #[test]
    fn only_the_adopted_users_local_logind_session_on_its_seat_and_vt_is_accepted() {
        let properties = logind_properties();
        assert!(check_properties(properties.clone()).is_ok());
        let mut inactive = properties.clone();
        inactive.insert("State", Value::Str("online".into()));
        assert!(
            check_properties(inactive).is_ok(),
            "the controller must activate its inactive login"
        );
        for missing in properties.keys() {
            let mut values = properties.clone();
            values.remove(missing);
            assert!(
                check_properties(values).is_err(),
                "did not require {missing}"
            );
        }
        for (name, value) in [
            ("Id", Value::Str("c2".into())),
            (
                "User",
                Value::Struct(vec![
                    Value::Uint32(1001),
                    Value::ObjectPath("/org/freedesktop/login1/user/_1001".into()),
                ]),
            ),
            (
                "Seat",
                Value::Struct(vec![
                    Value::Str("seat1".into()),
                    Value::ObjectPath("/org/freedesktop/login1/seat/seat1".into()),
                ]),
            ),
            ("VTNr", Value::Uint32(7)),
            ("Leader", Value::Uint32(4243)),
            ("Remote", Value::Bool(true)),
            ("Class", Value::Str("greeter".into())),
            ("State", Value::Str("closing".into())),
            ("User", Value::Struct(vec![Value::Uint32(1000)])),
            ("Seat", Value::Str("seat0".into())),
            ("Remote", Value::Uint32(0)),
        ] {
            let mut values = properties.clone();
            values.insert(name, value);
            assert!(
                check_properties(values).is_err(),
                "accepted mismatched {name}"
            );
        }
        assert!(check_logind_properties(&read(&login()).unwrap(), 1000, &[]).is_err());
    }

    #[test]
    fn a_login_a_display_manager_opened_names_the_seat_that_shows_its_greeter() {
        let mut values = login();
        values.insert(
            DISPLAY_MANAGER_SEAT_ENV,
            "/org/freedesktop/DisplayManager/Seat0",
        );
        let session = read(&values).unwrap();
        assert_eq!(
            session.greeter_seat.as_deref(),
            Some("/org/freedesktop/DisplayManager/Seat0")
        );
        assert!(session.unit_environment().lines().any(|line| line
            == "Environment=SEEDDESK_DISPLAY_MANAGER_SEAT=/org/freedesktop/DisplayManager/Seat0"));
        values.insert(
            DISPLAY_MANAGER_SEAT_ENV,
            "/org/freedesktop/login1/seat/seat0",
        );
        assert!(
            read(&values).is_err(),
            "a seat SeedDesk never asks for a greeter"
        );
        assert!(!read(&login())
            .unwrap()
            .unit_environment()
            .contains(DISPLAY_MANAGER_SEAT_ENV));
    }

    #[test]
    fn a_login_missing_anything_or_naming_the_impossible_is_refused() {
        for missing in login().keys() {
            let mut values = login();
            values.remove(missing);
            assert!(read(&values).is_err(), "{missing} was not required");
        }
        for (name, value) in [
            (LOGIN_SESSION_ID_ENV, ""),
            (LOGIN_SESSION_ID_ENV, "7/../1"),
            (LOGIN_SESSION_LEADER_ENV, "1"),
            (LOGIN_SESSION_LEADER_ENV, "-3"),
            (LOGIN_SESSION_LEADER_START_ENV, "0"),
            (SESSION_VT_ENV, "0"),
            (SESSION_VT_ENV, "64"),
        ] {
            let mut values = login();
            values.insert(name, value);
            assert!(read(&values).is_err(), "{name}={value:?} was accepted");
        }
    }

    #[test]
    fn only_a_recorded_session_control_group_is_one_a_launch_joins() {
        assert_eq!(
            parse_session_control_group("0::/user.slice/user-1000.slice/session-3.scope\n"),
            Some((
                "3".to_owned(),
                "user.slice/user-1000.slice/session-3.scope".to_owned()
            ))
        );
        assert_eq!(
            parse_session_control_group("0::/user.slice/user-1000.slice/session-c2.scope"),
            Some((
                "c2".to_owned(),
                "user.slice/user-1000.slice/session-c2.scope".to_owned()
            ))
        );
        assert_eq!(
            parse_session_control_group("0::/system.slice/seeddesk.service\n"),
            None,
            "the service's own group is where the leader starts, not a session"
        );
        assert_eq!(
            parse_session_control_group("0::/user.slice/user-1000.slice/user@1000.service\n"),
            None
        );
        assert_eq!(parse_session_control_group("0::/\n"), None);
        assert_eq!(
            parse_session_control_group("1:name=systemd:/user.slice/session-3.scope\n"),
            None,
            "only the unified hierarchy names the group a process is resolved through"
        );
        assert_eq!(
            parse_session_control_group("0::/../session-3.scope\n"),
            None,
            "a traversal would name a group the machine never placed anything in"
        );
        assert_eq!(
            parse_session_control_group("0::/user.slice/session-.scope\n"),
            None
        );
        assert_eq!(
            parse_session_control_group("0::/user.slice/session-3 4.scope\n"),
            None
        );
        assert_eq!(parse_session_control_group(""), None);
    }

    /// Guards launched-app ownership (e.g. `sudo` in a terminal) by returning the enclosing login
    /// scope, while rejecting session-named groups nested inside non-session units.
    #[test]
    fn a_launch_below_a_login_scope_belongs_to_that_login() {
        let scope = Some((
            "c3".to_owned(),
            "user.slice/user-1000.slice/session-c3.scope".to_owned(),
        ));
        for recorded in [
            "0::/user.slice/user-1000.slice/session-c3.scope\n",
            "0::/user.slice/user-1000.slice/session-c3.scope/seeddesk-applications/launch-7\n",
            "0::/user.slice/user-1000.slice/session-c3.scope/a/b/c/\n",
            // A protected login's leader, which `placement` reads.
            "0::/user.slice/user-1000.slice/session-c3.scope/login-leader\n",
        ] {
            assert_eq!(
                parse_containing_session_control_group(recorded),
                scope,
                "{recorded:?}"
            );
        }
        assert_eq!(
            parse_session_control_group(
                "0::/user.slice/user-1000.slice/session-c3.scope/seeddesk-applications/launch-7\n"
            ),
            None,
            "a launch group is not a place to write another launch into"
        );
        for recorded in [
            "0::/system.slice/seeddesk.service\n",
            "0::/system.slice/seeddesk.service/session-3.scope\n",
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/session-3.scope\n",
            "0::/user.slice/user-1000.slice\n",
            "0::/user.slice//session-3.scope\n",
            "0::/user.slice/user-1000.slice/session-3.scope/../../session-4.scope\n",
            "0::user.slice/session-3.scope\n",
            "1:name=systemd:/user.slice/user-1000.slice/session-3.scope/launch-1\n",
            "0::/user.slice/session-.scope/launch-1\n",
            "0::/\n",
            "",
        ] {
            assert_eq!(
                parse_containing_session_control_group(recorded),
                None,
                "{recorded:?}"
            );
        }
    }

    #[test]
    fn only_a_numbered_display_manager_seat_is_asked_for_its_greeter() {
        assert!(valid_display_manager_seat(
            "/org/freedesktop/DisplayManager/Seat0"
        ));
        assert!(valid_display_manager_seat(
            "/org/freedesktop/DisplayManager/Seat12"
        ));
        for path in [
            "",
            "/org/freedesktop/DisplayManager/Seat",
            "/org/freedesktop/DisplayManager/Seat0/x",
            "/org/freedesktop/DisplayManager/Session0",
            "/org/freedesktop/login1/seat/seat0",
            "/org/freedesktop/DisplayManager/Seat99999",
        ] {
            assert!(!valid_display_manager_seat(path), "{path}");
        }
    }

    #[test]
    fn a_placement_belongs_to_the_user_whose_slice_holds_it() {
        let placement = SessionPlacement {
            id: "7".to_owned(),
            scope: PathBuf::from("/sys/fs/cgroup/user.slice/user-1000.slice/session-7.scope"),
        };
        assert!(placement.belongs_to(1000));
        assert!(!placement.belongs_to(1001));
        assert!(!placement.belongs_to(100));
        assert_eq!(
            placement.cgroup_procs(),
            Path::new("/sys/fs/cgroup/user.slice/user-1000.slice/session-7.scope/cgroup.procs")
        );
    }

    #[test]
    fn a_leader_that_is_gone_or_was_replaced_is_a_login_that_ended() {
        let own = std::process::id();
        let started = process_start_ticks(own).expect("this process has a start time");
        let alive = LoginSession {
            id: "7".to_owned(),
            leader: own,
            leader_start_ticks: started,
            vt: 9,
            greeter_seat: None,
        };
        assert!(alive.leader_alive());
        let replaced = LoginSession {
            leader_start_ticks: started + 1,
            ..alive.clone()
        };
        assert!(
            !replaced.leader_alive(),
            "a process given the same PID later is not the leader"
        );
    }
}

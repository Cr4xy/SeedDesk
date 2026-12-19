//! Global MPRIS media-key controller on a dedicated non-blocking thread for lock-screen/headset
//! presses and Wayland browsers that ignore typed Play keys, scanning per-app session bus sockets.
//! Play/Pause toggles only playing/remembered players (never Stopped ones, unlike explicit Play on
//! a uniquely recalled Stopped owner) and triggers crate::cue only on actual actions.
use std::{
    os::fd::RawFd,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    cue::Cue,
    dbus::{
        Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE, PROPERTIES_INTERFACE,
    },
};

pub const NAME_PREFIX: &str = crate::media_relay_names::NAME_PREFIX;
const PLAYER_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";
const STATUS_PROPERTY: &str = "PlaybackStatus";

/// Debounce window for duplicate presses of the same key: Bluetooth headsets often emit one button
/// press as two complete events tens of ms apart, which would immediately toggle playback back.
pub const REPEATED_PRESS_WINDOW: Duration = Duration::from_millis(500);
/// Max queued presses: a hung player stalls the worker thread for a call timeout, so key presses
/// must not pile up and fire in a burst when it unblocks.
const MAX_PENDING: usize = 8;
const MAX_PLAYERS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
}

impl Transport {
    /// This transport as the journal names it.
    pub fn name(self) -> &'static str {
        match self {
            Transport::PlayPause => "play_pause",
            Transport::Play => "play",
            Transport::Pause => "pause",
            Transport::Stop => "stop",
            Transport::Next => "next",
            Transport::Previous => "previous",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Playing,
    Paused,
    Stopped,
    /// A player that answered with something else, or did not answer. It is
    /// left exactly as it is: a press must not start or stop a player whose
    /// state this desktop could not read.
    Unknown,
}

impl Status {
    fn parse(text: &str) -> Self {
        match text {
            "Playing" => Status::Playing,
            "Paused" => Status::Paused,
            "Stopped" => Status::Stopped,
            _ => Status::Unknown,
        }
    }
}

/// One exact player owner on one bus incarnation. Neither a replacement bus
/// at the same socket nor a replacement owner of the same service inherits a
/// previous player's pause selection.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PlayerId {
    pub socket: PathBuf,
    pub bus_id: String,
    pub name: String,
    pub owner: String,
}

/// Only the last selected pause group and a uniquely stopped recipient cross
/// a healthy generation reload. This is never a history of old players.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransportRecall {
    paused: Vec<PlayerId>,
    stopped: Option<PlayerId>,
}

impl TransportRecall {
    pub fn validate(&self) -> Result<()> {
        if self.paused.len() > MAX_PLAYERS {
            bail!("the media pause group has too many players");
        }
        for player in self.paused.iter().chain(self.stopped.iter()) {
            if !player.socket.is_absolute()
                || player.bus_id.len() != 32
                || !player.bus_id.bytes().all(|byte| byte.is_ascii_hexdigit())
                || !player.name.starts_with(NAME_PREFIX)
                || player.name.len() > 255
                || !player.owner.starts_with(':')
                || player.owner.len() > 255
            {
                bail!("the media pause group has an invalid player identity");
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
    pub player: PlayerId,
    pub method: &'static str,
}

/// Decides player orders for a press and updates remembered: overwritten only when a press actually
/// pauses players (no-op presses preserve it), and spent when resuming or starting another player.
pub fn decide(
    transport: Transport,
    players: &[(PlayerId, Status)],
    remembered: &mut Vec<PlayerId>,
) -> Vec<Order> {
    let with = |wanted: Status| -> Vec<PlayerId> {
        players
            .iter()
            .filter(|(_, status)| *status == wanted)
            .map(|(player, _)| player.clone())
            .collect()
    };
    let orders = |ids: &[PlayerId], method: &'static str| -> Vec<Order> {
        ids.iter()
            .map(|player| Order {
                player: player.clone(),
                method,
            })
            .collect()
    };
    let playing = with(Status::Playing);
    let paused = with(Status::Paused);
    let recalled: Vec<PlayerId> = paused
        .iter()
        .filter(|player| remembered.contains(player))
        .cloned()
        .collect();
    let resume = |remembered: &mut Vec<PlayerId>| -> Vec<Order> {
        let selected = !remembered.is_empty();
        remembered.clear();
        if selected {
            orders(&recalled, "Play")
        } else {
            orders(&paused, "Play")
        }
    };
    match transport {
        Transport::PlayPause if playing.is_empty() => resume(remembered),
        Transport::PlayPause | Transport::Pause => {
            if !playing.is_empty() {
                remembered.clone_from(&playing);
            }
            orders(&playing, "Pause")
        }
        Transport::Play => resume(remembered),
        Transport::Stop => {
            remembered.clear();
            let mut going = playing;
            going.extend(paused);
            orders(&going, "Stop")
        }
        Transport::Next | Transport::Previous => {
            let method = if transport == Transport::Next {
                "Next"
            } else {
                "Previous"
            };
            if playing.is_empty() {
                orders(&recalled, method)
            } else {
                orders(&playing, method)
            }
        }
    }
}

#[derive(Default)]
struct Shared {
    directory: Option<PathBuf>,
    requests: Vec<Transport>,
    last: Option<(Transport, Instant)>,
    remembered: TransportRecall,
    /// Set under lock before releasing an admitted press so snapshot() won't export a stale group
    /// mid-batch.
    executing: bool,
}

struct Work {
    #[cfg_attr(test, allow(dead_code))]
    directory: Option<PathBuf>,
    requests: Vec<Transport>,
    remembered: TransportRecall,
}

impl Shared {
    fn begin(&mut self) -> Option<Work> {
        if self.executing || self.requests.is_empty() {
            return None;
        }
        self.executing = true;
        Some(Work {
            directory: self.directory.clone(),
            requests: std::mem::take(&mut self.requests),
            remembered: std::mem::take(&mut self.remembered),
        })
    }

    fn complete(&mut self, work: Work) {
        self.remembered = work.remembered;
        self.executing = false;
    }

    fn snapshot(&self) -> Result<TransportRecall> {
        if self.executing || !self.requests.is_empty() {
            bail!("a media key is still being answered; try reloading again after it finishes");
        }
        Ok(self.remembered.clone())
    }
}

struct Host {
    shared: Arc<Mutex<Shared>>,
    /// Self-pipe ends used by the shell to wake the host thread immediately; wake and the one-time
    /// start flag are #[cfg(not(test))] because tests never call adopt.
    nudge: RawFd,
    #[cfg(not(test))]
    wake: RawFd,
    #[cfg(not(test))]
    started: AtomicBool,
}

static HOST: OnceLock<Host> = OnceLock::new();

/// Starts the media host, once, for the session the broker dropped privileges
/// to. It has nothing to do until [`watch`] names the bus directory.
#[cfg(not(test))]
pub fn adopt(uid: u32) {
    let host = HOST.get_or_init(|| {
        let (wake, nudge) = pipe().unwrap_or_else(|error| {
            eprintln!("media_host_unavailable error={error:#}");
            (-1, -1)
        });
        Host {
            shared: Arc::new(Mutex::new(Shared::default())),
            nudge,
            wake,
            // Do not start the thread without a wake pipe, or presses could sit unanswered.
            started: AtomicBool::new(wake < 0),
        }
    });
    if host.started.swap(true, Ordering::SeqCst) {
        return;
    }
    let shared = Arc::clone(&host.shared);
    let wake = host.wake;
    match std::thread::Builder::new()
        .name("seeddesk-media".to_owned())
        .spawn(move || run(uid, &shared, wake))
    {
        Ok(_) => eprintln!("media_host_started"),
        Err(error) => eprintln!("media_host_unstartable error={error:#}"),
    }
}

/// A test never speaks to the running session's players: the one test that
/// speaks the protocol speaks it to a bus it started itself, and every other
/// is answered by [`stand_in`].
#[cfg(test)]
pub fn adopt(_uid: u32) {}

pub fn watch(directory: PathBuf) {
    let Some(host) = HOST.get() else {
        return;
    };
    with(&host.shared, |shared| shared.directory = Some(directory));
}

/// Enqueues a media-key press; returns false when deduplicated within REPEATED_PRESS_WINDOW or
/// dropped at MAX_PENDING (neither is an error—the desktop still consumes the key).
pub fn ask_for(transport: Transport) -> bool {
    ask_at(transport, seeddesk_core::clock::behaviour())
}

/// Exports only a completed group, without waiting for a player on the
/// generation thread. A busy result must reject the reload and leave this
/// generation active: losing an admitted press would lose its final group.
pub fn snapshot() -> Result<TransportRecall> {
    held(|shared| shared.snapshot()).unwrap_or_else(|| Ok(TransportRecall::default()))
}

/// Installs the migrated group before a new generation accepts any presses.
/// Current owner/status validation happens on the next press, off-thread.
pub fn restore(group: TransportRecall) -> Result<()> {
    group.validate()?;
    held(|shared| {
        if shared.executing || !shared.requests.is_empty() {
            bail!("the media host cannot restore over a pending key");
        }
        shared.remembered = group;
        Ok(())
    })
    .unwrap_or(Ok(()))
}

/// [`ask_for`], at a moment the caller names. The moment is what the repeated
/// report is measured against, and a test names it so the measurement does
/// not depend on how fast the test ran.
pub fn ask_at(transport: Transport, now: Instant) -> bool {
    let taken = held(|shared| {
        if let Some((last, at)) = shared.last {
            if last == transport && now.saturating_duration_since(at) < REPEATED_PRESS_WINDOW {
                return false;
            }
        }
        if shared.requests.len() >= MAX_PENDING {
            return false;
        }
        shared.last = Some((transport, now));
        shared.requests.push(transport);
        true
    })
    .unwrap_or(false);
    if taken {
        if let Some(host) = HOST.get() {
            nudge(host.nudge);
        }
    }
    taken
}

#[cfg(not(test))]
fn held<T>(act: impl FnOnce(&mut Shared) -> T) -> Option<T> {
    #[cfg(feature = "test-support")]
    if STAND_IN.with(|held| held.borrow().is_some()) {
        return STAND_IN.with(|held| held.borrow_mut().as_mut().map(act));
    }
    let host = HOST.get()?;
    Some(with(&host.shared, act))
}

/// Test held uses thread-local STAND_IN rather than process-global state so parallel tests cannot
/// observe each other's presses.
#[cfg(test)]
fn held<T>(act: impl FnOnce(&mut Shared) -> T) -> Option<T> {
    STAND_IN.with(|held| held.borrow_mut().as_mut().map(act))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static STAND_IN: std::cell::RefCell<Option<Shared>> =
        const { std::cell::RefCell::new(None) };
}

/// Puts a record of presses where the host would be, for the thread that
/// calls it. Nothing a test presses reaches a player.
#[cfg(any(test, feature = "test-support"))]
pub fn stand_in() {
    #[cfg(feature = "test-support")]
    crate::sound::record_playback_for_test();
    STAND_IN.with(|held| *held.borrow_mut() = Some(Shared::default()));
}

#[cfg(any(test, feature = "test-support"))]
pub fn asked_for() -> Vec<Transport> {
    STAND_IN.with(|held| {
        held.borrow()
            .as_ref()
            .map(|shared| shared.requests.clone())
            .unwrap_or_default()
    })
}

/// An admitted batch whose completion a deterministic test controls. Taking
/// it and completing it use the same queue transitions as the real host.
#[cfg(any(test, feature = "test-support"))]
pub struct PendingTest(Work);

#[cfg(any(test, feature = "test-support"))]
pub fn begin_for_test() -> Option<PendingTest> {
    held(Shared::begin).flatten().map(PendingTest)
}

#[cfg(any(test, feature = "test-support"))]
pub fn complete_for_test(
    pending: PendingTest,
    players: &[(PlayerId, Status)],
    send: impl FnMut(&Order) -> Result<()>,
) {
    complete_with_capabilities_for_test(pending, players, &[], send);
}

#[cfg(any(test, feature = "test-support"))]
pub fn complete_with_capabilities_for_test(
    pending: PendingTest,
    players: &[(PlayerId, Status)],
    playable: &[PlayerId],
    mut send: impl FnMut(&Order) -> Result<()>,
) {
    let mut work = pending.0;
    for &transport in &work.requests {
        let can_play = stopped_candidate(transport, players, &work.remembered)
            .is_some_and(|player| playable.contains(player));
        let _ = perform(
            transport,
            players,
            &mut work.remembered,
            can_play,
            &mut send,
        );
    }
    held(|shared| shared.complete(work)).expect("the test installed its media host");
}

#[cfg(not(test))]
fn run(uid: u32, shared: &Mutex<Shared>, wake: RawFd) {
    let mut appearance = seeddesk_ui::appearance::Client::for_session().ok();
    loop {
        let work = with(shared, Shared::begin);
        if let Some(appearance) = &mut appearance {
            appearance.poll(seeddesk_ui::clock::behaviour());
        }
        if let Some(mut work) = work {
            for &transport in &work.requests {
                match &work.directory {
                    Some(directory) => carry_out(directory, uid, transport, &mut work.remembered),
                    None => eprintln!(
                        "media_key transport={} buses=0 players=0 orders=0",
                        transport.name()
                    ),
                }
            }
            with(shared, |state| state.complete(work));
        }
        wait(wake);
    }
}

/// One bus this press found a player on, kept open for the orders that follow
/// the survey.
struct Bus {
    socket: PathBuf,
    id: String,
    connection: Connection,
}

pub fn carry_out(
    directory: &Path,
    uid: u32,
    transport: Transport,
    remembered: &mut TransportRecall,
) {
    let (mut buses, players) = survey(directory, uid);
    // Capability reads are needed only for the single explicitly recalled
    // stopped recipient of Play. Ordinary native keys keep their own survey.
    let can_play = stopped_candidate(transport, &players, remembered).is_some_and(|player| {
        buses
            .iter_mut()
            .find(|bus| bus.socket == player.socket && bus.id == player.bus_id)
            .is_some_and(|bus| {
                bool_property(&mut bus.connection, &player.owner, "CanControl").unwrap_or(false)
                    && bool_property(&mut bus.connection, &player.owner, "CanPlay").unwrap_or(false)
            })
    });
    let receipt = perform(transport, &players, remembered, can_play, |order| {
        let bus = buses
            .iter_mut()
            .find(|bus| bus.socket == order.player.socket && bus.id == order.player.bus_id)
            .context("the selected player's bus is no longer available")?;
        if name_owner(&mut bus.connection, &order.player.name)? != order.player.owner {
            bail!("the selected player's name has changed owners");
        }
        // A subsequent name handover can only make this exact owner fail;
        // it can never redirect the action to the replacement player.
        call(
            &mut bus.connection,
            Message::call(
                &order.player.owner,
                PLAYER_PATH,
                PLAYER_INTERFACE,
                order.method,
            ),
        )?;
        Ok(())
    });
    eprintln!(
        "media_key transport={} buses={} players={} orders={} told={} cue={}",
        transport.name(),
        buses.len(),
        players.len(),
        receipt.orders,
        receipt.told,
        receipt.cue.map_or("none", Cue::name)
    );
}

struct Receipt {
    orders: usize,
    told: usize,
    cue: Option<Cue>,
}

/// The same selection and completion path serves real and controlled player
/// transports. A successful send is an actual method reply, never dispatch
/// alone; only acknowledged Pause and Stop calls establish their selections.
fn perform(
    transport: Transport,
    players: &[(PlayerId, Status)],
    remembered: &mut TransportRecall,
    stopped_can_play: bool,
    mut send: impl FnMut(&Order) -> Result<()>,
) -> Receipt {
    let previous = remembered.paused.clone();
    let stopped = stopped_candidate(transport, players, remembered).cloned();
    remembered.stopped = remembered.stopped.take().filter(|player| {
        players
            .iter()
            .any(|(current, status)| current == player && *status == Status::Stopped)
    });
    let mut orders = decide(transport, players, &mut remembered.paused);
    if orders.is_empty() && stopped_can_play {
        if let Some(player) = stopped {
            orders.push(Order {
                player,
                method: "Play",
            });
        }
    }
    if transport == Transport::Play || transport == Transport::Stop {
        remembered.stopped = None;
    }
    let mut told = 0usize;
    let mut answered: Option<Cue> = None;
    let mut paused = Vec::new();
    let mut stopped = Vec::new();
    for order in &orders {
        match send(order) {
            Ok(_) => {
                told += 1;
                if order.method == "Pause" {
                    paused.push(order.player.clone());
                }
                if order.method == "Stop" {
                    stopped.push(order.player.clone());
                }
                if order.method == "Pause" || order.method == "Play" {
                    remembered.stopped = None;
                }
                // Plays the audio cue immediately on the first successful player reply rather than
                // waiting for all remaining players, keeping headset feedback responsive.
                if answered.is_none() {
                    answered = cue_for(order.method);
                    if let Some(cue) = answered {
                        crate::cue::play(cue);
                    }
                }
            }
            Err(error) => eprintln!(
                "media_player_refused method={} error={error:#}",
                order.method
            ),
        }
    }
    if orders.iter().any(|order| order.method == "Pause") {
        remembered.paused = if paused.is_empty() { previous } else { paused };
    }
    if transport == Transport::Stop && stopped.len() == 1 {
        remembered.stopped = stopped.pop();
    }
    Receipt {
        orders: orders.len(),
        told,
        cue: answered,
    }
}

fn stopped_candidate<'a>(
    transport: Transport,
    players: &[(PlayerId, Status)],
    remembered: &'a TransportRecall,
) -> Option<&'a PlayerId> {
    if transport != Transport::Play
        || !remembered.paused.is_empty()
        || players
            .iter()
            .any(|(_, status)| matches!(status, Status::Playing | Status::Paused))
    {
        return None;
    }
    remembered.stopped.as_ref().filter(|player| {
        players
            .iter()
            .any(|(current, status)| current == *player && *status == Status::Stopped)
    })
}

fn bool_property(connection: &mut Connection, owner: &str, property: &str) -> Result<bool> {
    let reply = call(
        connection,
        Message::call(owner, PLAYER_PATH, PROPERTIES_INTERFACE, "Get").with_body(vec![
            Value::Str(PLAYER_INTERFACE.to_owned()),
            Value::Str(property.to_owned()),
        ]),
    )?;
    match reply.body.as_slice() {
        [Value::Variant(value)] if matches!(value.as_ref(), Value::Bool(true)) => Ok(true),
        [Value::Variant(value)] if matches!(value.as_ref(), Value::Bool(false)) => Ok(false),
        _ => bail!("the selected player returned no boolean capability"),
    }
}

/// Maps only Pause and Play to audio cues; track skips, Stop, and unanswered presses stay silent.
fn cue_for(method: &str) -> Option<Cue> {
    match method {
        "Pause" => Some(Cue::Paused),
        "Play" => Some(Cue::Resumed),
        _ => None,
    }
}

/// Opens every bus in the directory and reads what every player on each is
/// doing. Oldest socket first, and names in order, so the same players are
/// told the same things in the same order every time.
fn survey(directory: &Path, uid: u32) -> (Vec<Bus>, Vec<(PlayerId, Status)>) {
    let mut sockets: Vec<PathBuf> = std::fs::read_dir(directory)
        .map(|listing| listing.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    sockets.sort();
    let mut buses = Vec::new();
    let mut players = Vec::new();
    for socket in sockets {
        // A socket that refuses is a bus still coming up or one its program
        // left behind. The tray reports and sweeps those; a press that could
        // not reach one has nobody to tell there.
        let Ok(mut connection) = Connection::open(&socket, uid) else {
            continue;
        };
        let Ok(id) = bus_id(&mut connection) else {
            continue;
        };
        let mut names: Vec<String> = call(
            &mut connection,
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "ListNames"),
        )
        .ok()
        .and_then(|reply| {
            reply.body.first().and_then(Value::as_array).map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
        })
        .unwrap_or_default();
        names.retain(|name| crate::media_relay_names::source_name(name));
        names.sort();
        for name in names {
            if players.len() >= MAX_PLAYERS {
                break;
            }
            let Ok(owner) = name_owner(&mut connection, &name) else {
                continue;
            };
            let status = call(
                &mut connection,
                Message::call(&owner, PLAYER_PATH, PROPERTIES_INTERFACE, "Get").with_body(vec![
                    Value::Str(PLAYER_INTERFACE.to_owned()),
                    Value::Str(STATUS_PROPERTY.to_owned()),
                ]),
            )
            .ok()
            .and_then(|reply| {
                reply
                    .body
                    .first()
                    .and_then(Value::as_str)
                    .map(Status::parse)
            })
            .unwrap_or(Status::Unknown);
            players.push((
                PlayerId {
                    socket: socket.clone(),
                    bus_id: id.clone(),
                    name,
                    owner,
                },
                status,
            ));
        }
        buses.push(Bus {
            socket,
            id,
            connection,
        });
    }
    (buses, players)
}

fn bus_id(connection: &mut Connection) -> Result<String> {
    let reply = call(
        connection,
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetId"),
    )?;
    match reply.body.as_slice() {
        [Value::Str(id)] if id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            Ok(id.clone())
        }
        _ => bail!("the media player's bus returned no valid instance identity"),
    }
}

fn name_owner(connection: &mut Connection, name: &str) -> Result<String> {
    let reply = call(
        connection,
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
            .with_body(vec![Value::Str(name.to_owned())]),
    )?;
    match reply.body.as_slice() {
        [Value::Str(owner)] if owner.starts_with(':') && owner.len() <= 255 => Ok(owner.clone()),
        _ => bail!("the media player's bus returned no valid name owner"),
    }
}

fn call(connection: &mut Connection, message: Message) -> Result<Message> {
    let serial = connection
        .send(message)
        .context("send a call to a player's bus")?;
    connection.await_reply(serial)
}

fn with<T>(shared: &Mutex<Shared>, act: impl FnOnce(&mut Shared) -> T) -> T {
    // A thread that panicked while holding this lock left a list of presses
    // behind, not the desktop's state. Reading it is better than taking the
    // whole shell down with it.
    let mut guard = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    act(&mut guard)
}

#[cfg(not(test))]
fn pipe() -> Result<(RawFd, RawFd)> {
    let mut ends = [0 as libc::c_int; 2];
    // SAFETY: `ends` is exactly the two-element array pipe2 fills, and the
    // flags are the two this file's own reads and writes rely on.
    let created = unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
    if created != 0 {
        return Err(std::io::Error::last_os_error()).context("open the media host's wake-up pipe");
    }
    Ok((ends[0], ends[1]))
}

fn nudge(write: RawFd) {
    if write < 0 {
        return;
    }
    let byte = 0u8;
    // SAFETY: one byte from a local this frame owns to a descriptor this
    // module opened. A full pipe means a wake-up is already pending, which is
    // the same outcome as writing another one.
    unsafe { libc::write(write, std::ptr::addr_of!(byte).cast(), 1) };
}

/// Sleeps until the desktop nudges the thread, then empties the nudges that
/// arrived so an answered wake-up stops waking it.
#[cfg(not(test))]
fn wait(wake: RawFd) {
    if wake < 0 {
        return;
    }
    let mut watched = [libc::pollfd {
        fd: wake,
        events: libc::POLLIN,
        revents: 0,
    }];
    // SAFETY: one descriptor this module opened, for the length of the call.
    unsafe { libc::poll(watched.as_mut_ptr(), 1, -1) };
    let mut drain = [0u8; 64];
    // SAFETY: a read of at most the buffer's length into a buffer this frame
    // owns, on a descriptor opened non-blocking, until it has nothing more.
    while unsafe { libc::read(wake, drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::MessageKind;
    use std::process::{Child, Command, Stdio};

    fn player(name: &str) -> PlayerId {
        PlayerId {
            socket: PathBuf::from("/bus"),
            bus_id: "1234567890abcdef1234567890abcdef".to_owned(),
            name: format!("{NAME_PREFIX}{name}"),
            owner: format!(":1.{name}"),
        }
    }

    fn told(orders: &[Order]) -> Vec<(&str, &str)> {
        orders
            .iter()
            .map(|order| (order.player.name.as_str(), order.method))
            .collect()
    }

    #[test]
    fn a_pause_group_contains_only_acknowledged_current_owners() {
        let film = player("film");
        let refused = player("refused");
        let mut remembered = TransportRecall::default();
        let receipt = perform(
            Transport::Pause,
            &[
                (film.clone(), Status::Playing),
                (refused.clone(), Status::Playing),
            ],
            &mut remembered,
            false,
            |order| {
                if order.player == refused {
                    bail!("the controlled player refused Pause");
                }
                Ok(())
            },
        );
        assert_eq!(receipt.orders, 2);
        assert_eq!(receipt.told, 1);
        assert_eq!(remembered.paused, vec![film]);
    }

    #[test]
    fn migrated_media_recall_is_bounded_and_old_empty_state_has_no_selection() {
        let empty: TransportRecall = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, TransportRecall::default());
        empty.validate().unwrap();
        let mut invalid = TransportRecall {
            paused: vec![player("film"); MAX_PLAYERS + 1],
            ..TransportRecall::default()
        };
        assert!(invalid.validate().is_err());
        invalid.paused.truncate(1);
        invalid.paused[0].owner.clear();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn stopped_recall_requires_one_successful_stop_and_explicit_play() {
        let film = player("film");
        let music = player("music");
        for successful in 0..=2 {
            let mut recall = TransportRecall::default();
            let mut stops = 0;
            perform(
                Transport::Stop,
                &[
                    (film.clone(), Status::Playing),
                    (music.clone(), Status::Paused),
                ],
                &mut recall,
                false,
                |_| {
                    stops += 1;
                    if stops > successful {
                        bail!("the controlled player refused Stop");
                    }
                    Ok(())
                },
            );
            assert_eq!(recall.stopped, (successful == 1).then_some(film.clone()));
            let stopped = [
                (film.clone(), Status::Stopped),
                (music.clone(), Status::Stopped),
            ];
            let mut toggle = recall.clone();
            let receipt = perform(Transport::PlayPause, &stopped, &mut toggle, true, |_| {
                panic!("PlayPause must not restart stopped media")
            });
            assert_eq!(receipt.told, 0);
            let mut played = Vec::new();
            perform(Transport::Play, &stopped, &mut recall, true, |order| {
                played.push(order.player.clone());
                Ok(())
            });
            assert_eq!(
                played,
                if successful == 1 {
                    vec![film.clone()]
                } else {
                    Vec::new()
                }
            );
            assert!(recall.stopped.is_none(), "Play spends its exact selection");
        }
        // Mere existence of a controllable stopped player is never a Stop receipt.
        let mut empty = TransportRecall::default();
        perform(
            Transport::Play,
            &[(film, Status::Stopped)],
            &mut empty,
            true,
            |_| panic!("an arbitrary stopped player must not receive Play"),
        );
    }

    #[test]
    fn stopped_recall_is_revoked_by_replacement_status_or_capability_changes() {
        let film = player("film");
        for change in 0..6 {
            let mut recall = TransportRecall {
                stopped: Some(film.clone()),
                ..TransportRecall::default()
            };
            let mut current = film.clone();
            let mut status = Status::Stopped;
            let mut playable = true;
            match change {
                0 => current.owner = ":1.replacement".to_owned(),
                1 => current.bus_id = "fedcba0987654321fedcba0987654321".to_owned(),
                2 => status = Status::Unknown,
                3 => playable = false,
                4 => status = Status::Playing,
                5 => current.socket = PathBuf::from("/another-bus"),
                _ => unreachable!(),
            }
            perform(
                Transport::Play,
                &[(current, status)],
                &mut recall,
                playable,
                |_| panic!("an invalid stopped recipient must not receive Play: {change}"),
            );
            assert!(recall.stopped.is_none());
        }
        for status in [Status::Playing, Status::Paused] {
            let other = player("other");
            let mut recall = TransportRecall {
                stopped: Some(film.clone()),
                ..TransportRecall::default()
            };
            let players = [(film.clone(), Status::Stopped), (other.clone(), status)];
            assert!(stopped_candidate(Transport::Play, &players, &recall).is_none());
            perform(Transport::Play, &players, &mut recall, true, |order| {
                assert_eq!(
                    order.player, other,
                    "ordinary paused policy takes precedence"
                );
                Ok(())
            });
            assert!(recall.stopped.is_none());
        }
    }

    #[test]
    fn play_pause_pauses_what_plays_and_leaves_what_is_already_paused_alone() {
        let mut remembered = Vec::new();
        let players = [
            (player("film"), Status::Playing),
            (player("music"), Status::Paused),
        ];
        let orders = decide(Transport::PlayPause, &players, &mut remembered);
        assert_eq!(
            told(&orders),
            vec![("org.mpris.MediaPlayer2.film", "Pause")],
            "the paused music is not started by the press that pauses the film"
        );
        assert_eq!(remembered, vec![player("film")]);
    }

    #[test]
    fn the_next_press_sets_going_exactly_what_the_last_one_paused() {
        let mut remembered = vec![player("film")];
        let players = [
            (player("film"), Status::Paused),
            (player("music"), Status::Paused),
        ];
        let orders = decide(Transport::PlayPause, &players, &mut remembered);
        assert_eq!(told(&orders), vec![("org.mpris.MediaPlayer2.film", "Play")]);
        assert!(
            remembered.is_empty(),
            "the memory is spent by the press that used it"
        );
    }

    #[test]
    fn with_nothing_remembered_a_press_sets_going_whatever_is_paused() {
        let mut remembered = Vec::new();
        let players = [
            (player("film"), Status::Paused),
            (player("music"), Status::Paused),
            (player("finished"), Status::Stopped),
            (player("silent"), Status::Unknown),
        ];
        let orders = decide(Transport::PlayPause, &players, &mut remembered);
        assert_eq!(
            told(&orders),
            vec![
                ("org.mpris.MediaPlayer2.film", "Play"),
                ("org.mpris.MediaPlayer2.music", "Play"),
            ],
            "a stopped player is not restarted and an unreadable one is left alone"
        );
    }

    #[test]
    fn a_remembered_player_that_went_away_or_was_started_by_hand_is_forgotten() {
        let mut remembered = vec![player("film"), player("gone")];
        let players = [(player("film"), Status::Playing)];
        let orders = decide(Transport::PlayPause, &players, &mut remembered);
        assert_eq!(
            told(&orders),
            vec![("org.mpris.MediaPlayer2.film", "Pause")]
        );
        assert_eq!(remembered, vec![player("film")]);
    }

    #[test]
    fn the_pause_key_with_nothing_playing_forgets_nothing() {
        let mut remembered = vec![player("film")];
        let players = [(player("film"), Status::Paused)];
        assert!(decide(Transport::Pause, &players, &mut remembered).is_empty());
        assert_eq!(remembered, vec![player("film")]);
        let orders = decide(Transport::Play, &players, &mut remembered);
        assert_eq!(told(&orders), vec![("org.mpris.MediaPlayer2.film", "Play")]);
    }

    #[test]
    fn the_track_keys_go_to_what_plays_or_else_to_what_was_paused() {
        let mut remembered = Vec::new();
        let players = [
            (player("film"), Status::Playing),
            (player("music"), Status::Paused),
        ];
        let orders = decide(Transport::Next, &players, &mut remembered);
        assert_eq!(told(&orders), vec![("org.mpris.MediaPlayer2.film", "Next")]);
        let mut remembered = vec![player("music")];
        let players = [(player("music"), Status::Paused)];
        let orders = decide(Transport::Previous, &players, &mut remembered);
        assert_eq!(
            told(&orders),
            vec![("org.mpris.MediaPlayer2.music", "Previous")]
        );
        let mut remembered = Vec::new();
        assert!(decide(Transport::Next, &players, &mut remembered).is_empty());
    }

    #[test]
    fn stop_stops_everything_that_is_playing_or_paused() {
        let mut remembered = vec![player("film")];
        let players = [
            (player("film"), Status::Playing),
            (player("music"), Status::Paused),
            (player("finished"), Status::Stopped),
        ];
        let orders = decide(Transport::Stop, &players, &mut remembered);
        assert_eq!(
            told(&orders),
            vec![
                ("org.mpris.MediaPlayer2.film", "Stop"),
                ("org.mpris.MediaPlayer2.music", "Stop"),
            ]
        );
        assert!(remembered.is_empty());
    }

    #[test]
    fn a_press_reported_twice_within_the_window_is_one_press() {
        stand_in();
        let first = seeddesk_core::clock::behaviour();
        assert!(ask_at(Transport::PlayPause, first));
        assert!(
            !ask_at(Transport::PlayPause, first + Duration::from_millis(31)),
            "the headset's second report of the same press is not a second press"
        );
        assert!(
            ask_at(Transport::Next, first + Duration::from_millis(31)),
            "a different key inside the window is its own press"
        );
        assert!(ask_at(Transport::PlayPause, first + REPEATED_PRESS_WINDOW));
        assert_eq!(
            asked_for(),
            vec![Transport::PlayPause, Transport::Next, Transport::PlayPause]
        );
    }

    #[test]
    fn presses_nobody_has_answered_yet_are_bounded() {
        stand_in();
        let start = seeddesk_core::clock::behaviour();
        for step in 0..MAX_PENDING {
            assert!(ask_at(
                Transport::PlayPause,
                start + Duration::from_secs(step as u64)
            ));
        }
        assert!(
            !ask_at(
                Transport::PlayPause,
                start + Duration::from_secs(MAX_PENDING as u64)
            ),
            "a press past the bound is dropped rather than queued"
        );
        assert_eq!(asked_for().len(), MAX_PENDING);
    }

    #[test]
    fn a_desktop_with_no_host_takes_no_press() {
        assert!(!ask_for(Transport::PlayPause));
        assert!(asked_for().is_empty());
    }

    /// Per-test session bus daemon whose temp directory holds only its socket, matching the
    /// desktop's one-socket-per-app bus directory.
    struct Bench {
        daemon: Child,
        directory: tempfile::TempDir,
    }

    impl Bench {
        fn start() -> (Self, PathBuf) {
            let directory = tempfile::tempdir().expect("a directory for the bus socket");
            let socket = directory
                .path()
                .join(crate::dbus::TEST_SESSION_BUS_SOCKET_NAME);
            let daemon = Command::new("/usr/bin/dbus-daemon")
                .args([
                    "--session",
                    "--nofork",
                    "--nopidfile",
                    &format!("--address=unix:path={}", socket.display()),
                ])
                .env("XDG_RUNTIME_DIR", directory.path())
                .stdout(Stdio::null())
                .spawn()
                .expect("SeedDesk requires dbus-daemon, and so does this test");
            assert!(
                Connection::wait_until_listening(&socket),
                "the session bus never answered on its socket"
            );
            (Bench { daemon, directory }, socket)
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
            let _ = &self.directory;
        }
    }

    #[derive(Default)]
    struct Played {
        status: &'static str,
        told: Vec<String>,
    }

    /// Wire-level test player owning an MPRIS name on its own thread so it can reply while the test
    /// thread runs synchronous carry_out calls without deadlocking.
    struct Probe {
        played: Arc<Mutex<Played>>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Probe {
        fn start(socket: &Path, uid: u32, suffix: &str, status: &'static str) -> (Self, PlayerId) {
            let mut connection = Connection::open(socket, uid).expect("join the session bus");
            let name = format!("{NAME_PREFIX}{suffix}");
            let serial = connection
                .send(
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                        .with_body(vec![Value::Str(name.clone()), Value::Uint32(0)]),
                )
                .expect("ask for a name of its own");
            let reply = connection.await_reply(serial).expect("the bus answers");
            assert_eq!(
                reply.body.first().and_then(Value::as_i64),
                Some(1),
                "the probe is the primary owner of its name"
            );
            let bus_id = bus_id(&mut connection).expect("the bus has an instance identity");
            let owner = connection.unique_name().to_owned();
            let played = Arc::new(Mutex::new(Played {
                status,
                told: Vec::new(),
            }));
            let stop = Arc::new(AtomicBool::new(false));
            let thread = {
                let played = Arc::clone(&played);
                let stop = Arc::clone(&stop);
                std::thread::spawn(move || {
                    while !stop.load(Ordering::SeqCst) {
                        connection.wait(Some(Duration::from_millis(20)));
                        for call in connection.receive().unwrap_or_default() {
                            if call.kind != MessageKind::MethodCall {
                                continue;
                            }
                            let reply = if call.is(PROPERTIES_INTERFACE, "Get")
                                && call.body.get(1).and_then(Value::as_str) == Some(STATUS_PROPERTY)
                            {
                                let status = played.lock().unwrap().status;
                                Message::reply_to(
                                    &call,
                                    vec![Value::Variant(Box::new(Value::Str(status.to_owned())))],
                                )
                            } else if call.interface.as_deref() == Some(PLAYER_INTERFACE) {
                                played
                                    .lock()
                                    .unwrap()
                                    .told
                                    .push(call.member.clone().unwrap_or_default());
                                Message::reply_to(&call, Vec::new())
                            } else {
                                Message::error_to(
                                    &call,
                                    "org.freedesktop.DBus.Error.UnknownMethod",
                                    "the probe answers nothing else",
                                )
                            };
                            connection.send(reply).expect("answer the desktop");
                        }
                        connection.flush().expect("write to the bus");
                    }
                })
            };
            (
                Probe {
                    played,
                    stop,
                    thread: Some(thread),
                },
                PlayerId {
                    socket: socket.to_path_buf(),
                    bus_id,
                    name,
                    owner,
                },
            )
        }

        fn now(&self, status: &'static str) {
            self.played.lock().unwrap().status = status;
        }

        fn told(&self) -> Vec<String> {
            self.played.lock().unwrap().told.clone()
        }
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    #[test]
    fn a_press_finds_the_players_on_a_bus_and_tells_them_what_it_decided() {
        // SAFETY: getuid always succeeds and reads nothing outside the caller.
        let uid = unsafe { libc::getuid() };
        let (bench, socket) = Bench::start();
        let directory = bench.directory.path().to_path_buf();
        let (film, film_id) = Probe::start(&socket, uid, "film", "Playing");
        let (music, _) = Probe::start(&socket, uid, "music", "Paused");
        let (synthetic, _) = Probe::start(&socket, uid, "seeddesk_relay.film.xinstance", "Playing");
        let mut remembered = TransportRecall::default();

        carry_out(&directory, uid, Transport::PlayPause, &mut remembered);
        assert_eq!(film.told(), vec!["Pause"]);
        assert!(music.told().is_empty(), "the paused music was left alone");
        assert!(
            synthetic.told().is_empty(),
            "native keys must not reach an exported alias"
        );
        assert_eq!(remembered.paused, vec![film_id.clone()]);

        film.now("Paused");
        carry_out(&directory, uid, Transport::PlayPause, &mut remembered);
        assert_eq!(film.told(), vec!["Pause", "Play"]);
        assert!(music.told().is_empty());
        assert!(remembered.paused.is_empty());

        film.now("Playing");
        carry_out(&directory, uid, Transport::Next, &mut remembered);
        assert_eq!(film.told(), vec!["Pause", "Play", "Next"]);
        assert!(synthetic.told().is_empty());
        drop(synthetic);
        drop(music);
        drop(film);
    }

    #[test]
    fn a_press_is_answered_with_the_cue_for_what_it_did() {
        // SAFETY: getuid always succeeds and reads nothing outside the caller.
        let uid = unsafe { libc::getuid() };
        let (bench, socket) = Bench::start();
        let directory = bench.directory.path().to_path_buf();
        let (film, _) = Probe::start(&socket, uid, "film", "Playing");
        let mut remembered = TransportRecall::default();

        carry_out(&directory, uid, Transport::PlayPause, &mut remembered);
        assert_eq!(crate::sound::played(), vec!["paused"]);

        film.now("Paused");
        carry_out(&directory, uid, Transport::PlayPause, &mut remembered);
        assert_eq!(crate::sound::played(), vec!["paused", "resumed"]);

        film.now("Playing");
        carry_out(&directory, uid, Transport::Next, &mut remembered);
        carry_out(&directory, uid, Transport::Stop, &mut remembered);
        assert_eq!(
            crate::sound::played(),
            vec!["paused", "resumed"],
            "a track key and a stop key say nothing the music does not say"
        );

        drop(film);
        carry_out(&directory, uid, Transport::Pause, &mut remembered);
        assert_eq!(
            crate::sound::played(),
            vec!["paused", "resumed"],
            "a press that reached no player announced something that never happened"
        );
    }

    /// A directory with no bus in it, and a bus with no player on it, are
    /// both a press with nobody to tell — not an error and not a wait.
    #[test]
    fn a_press_with_nobody_to_tell_tells_nobody() {
        // SAFETY: getuid always succeeds and reads nothing outside the caller.
        let uid = unsafe { libc::getuid() };
        let empty = tempfile::tempdir().expect("an empty bus directory");
        let mut remembered = TransportRecall {
            paused: vec![player("film")],
            ..TransportRecall::default()
        };
        carry_out(empty.path(), uid, Transport::PlayPause, &mut remembered);
        assert!(
            remembered.paused.is_empty(),
            "nothing paused is nothing remembered"
        );
        let (bench, _socket) = Bench::start();
        carry_out(
            bench.directory.path(),
            uid,
            Transport::Play,
            &mut remembered,
        );
        assert!(remembered.paused.is_empty());
    }
}

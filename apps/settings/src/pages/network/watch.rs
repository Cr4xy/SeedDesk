//! The network page's half of Settings' background half: the part that keeps
//! watching after the window is shut.
//!
//! A machine that has dropped off the network is off it whether or not
//! anybody left this window open, and the moment somebody wants to know is the
//! moment they are looking at something else. So SeedDesk keeps one of these
//! standing for the whole session — the same executable, started with
//! `--seeddesk-background` — and it does exactly one thing: it states on the
//! desktop's warning list what is still true about this machine's networking.
//!
//! It opens no window and reads no input. It follows the network manager the
//! same way the network page does, through the very same thread, and never
//! asks it to change anything.
//!
//! # Being stopped between two writes
//!
//! This process ends with the session, outright. Nothing here is held in
//! memory that the next half started could not work out again in a second: the
//! warnings are a reading of the machine as it stands, not a record of
//! anything. Being stopped costs at most the moment a disconnection started,
//! and the next half started dates it from itself.

#[allow(unused_imports)]
use crate::pages::network::enterprise::MethodPresentation as _;
#[allow(unused_imports)]
use crate::pages::network::model::{
    DevicePresentation as _, KindPresentation as _, NetworkPresentation as _,
    ReachPresentation as _, SecurityPresentation as _, StatePresentation as _,
};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use seeddesk_app_storage::homes::session_home;
use seeddesk_app_storage::homes::Home;
use seeddesk_app_storage::lock::{HeldLock, LockPurpose};

use seeddesk_app_window::shell::calloop::EventLoop;
use seeddesk_locale::Language;

use super::host::{self, Update};
use super::model::{Device, Kind, Machine, Reach};
use super::warn::Concerns;

/// Retry a failed publication while the home directory may be recovering.
const RETRY: Duration = Duration::from_secs(2);

/// Lock directory inside `XDG_STATE_HOME` (`DIRECTORY`). `XDG_STATE_HOME` is honored because only
/// this app reads the lock, unlike the warning document joined directly to session home.
const DIRECTORY: &str = crate::STATE_DIRECTORY;
const LOCK: &str = "half.lock";
const HALF: LockPurpose = LockPurpose::named("settings_background_half");

/// Runs the background watcher until session end. Exits 0 when another instance already holds the
/// session lock, or non-zero after logging to stderr on startup failure.
#[must_use]
pub fn run() -> i32 {
    let Some(home) = session_home() else {
        eprintln!("settings: this session has no home directory to write warnings in");
        return 1;
    };
    // Held for process lifetime so desktop-started and standalone-started watchers deduplicate to a
    // single instance per session.
    let _claim = match claim(&Home::State.below(&home).join(DIRECTORY)) {
        // One session has one of these. A second is not a fault and says
        // nothing at all: it simply is not needed.
        Ok(None) => return 0,
        Ok(Some(claim)) => claim,
        Err(reason) => {
            eprintln!("settings: {reason}");
            return 1;
        }
    };

    let mut events: EventLoop<'static, Vec<Update>> = match EventLoop::try_new() {
        Ok(events) => events,
        Err(error) => {
            eprintln!("settings: this half cannot wait for the network manager: {error}");
            return 1;
        }
    };
    let (ping, source) = match seeddesk_app_window::shell::calloop::ping::make_ping() {
        Ok(pair) => pair,
        Err(error) => {
            eprintln!("settings: this half cannot make its network wake: {error}");
            return 1;
        }
    };
    let (updates, received) =
        seeddesk_app_storage::wake_channel::channel(std::sync::Arc::new(move || ping.ping()));
    if let Err(error) =
        events
            .handle()
            .insert_source(source, move |(), (), arrived: &mut Vec<Update>| {
                arrived.extend(received.try_iter());
            })
    {
        eprintln!("settings: this half cannot listen to the network manager: {error}");
        return 1;
    }
    // Kept for as long as this process runs: letting go of it is what tells
    // the thread that nobody is following the machine any more.
    let _host = match host::start(&updates, host::WATCHING_SESSION) {
        Ok(host) => host,
        Err(error) => {
            eprintln!("settings: this half cannot follow the network manager: {error}");
            return 1;
        }
    };

    let mut presentation = seeddesk_app_services::regional::Session::on_loop(
        std::time::Instant::now(),
        &events.handle(),
    );
    let mut watch = Watch::default();
    let mut arrived = Vec::new();
    let mut retry_at: Option<std::time::Instant> = None;
    loop {
        let instant = std::time::Instant::now();
        let timeout = presentation
            .next_wait(instant)
            .into_iter()
            .chain(retry_at.map(|at| at.saturating_duration_since(instant)))
            .min();
        if let Err(error) = events.dispatch(timeout, &mut arrived) {
            eprintln!("settings: this half stopped waiting: {error}");
            return 1;
        }
        presentation.poll(std::time::Instant::now());
        for update in std::mem::take(&mut arrived) {
            watch.absorb(&update, now());
        }
        // Rows carry `show_after` timestamps so the desktop reveals them when grace periods elapse;
        // this watcher needs no timers and can sleep between updates.
        let language = seeddesk_app_services::regional::preferences().language;
        let stated = watch.publish(language, |concerns| super::warn::publish(&home, concerns));
        retry_at = (!stated).then(|| std::time::Instant::now() + RETRY);
    }
}

/// Active non-loopback carrier state used to detect connection rebuilds (e.g. VPN server switches),
/// because NetworkManager's last connectivity check may predate the rebuilt connections.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Carrying {
    interface: String,
    /// NetworkManager assigns a new active connection path on each activation, even when an
    /// interface name repeats.
    connection: String,
    default_route: bool,
}

impl Carrying {
    /// What the machine is currently carrying anything on. The loopback
    /// interface is the machine talking to itself: it is up on every machine
    /// that has ever run, and it says nothing about how far anything reaches.
    fn of(machine: &Machine) -> Vec<Self> {
        let mut carrying = machine
            .devices
            .iter()
            .filter(|device| device.state.is_up() && device.kind != Kind::Loopback)
            .map(Self::from)
            .collect::<Vec<_>>();
        carrying.sort_unstable();
        carrying
    }
}

impl From<&Device> for Carrying {
    fn from(device: &Device) -> Self {
        Self {
            interface: device.interface.clone(),
            connection: device
                .active
                .as_ref()
                .map_or_else(String::new, |active| active.path.clone()),
            default_route: device.is_default_route(),
        }
    }
}

#[derive(Debug, Default)]
struct Watch {
    concerns: Concerns,
    /// Last described carrier list, used to discard stale reachability checks from before a
    /// rebuild; `None` until the first description so startup is not treated as a rebuild.
    carrying: Option<Vec<Carrying>>,
    /// What it last said it could not write, so that it says it once rather
    /// than every two seconds for the life of the session.
    said: Option<String>,
    /// What the warning list is known to state, and the language it states it
    /// in. Only this half writes that document, so while neither changes
    /// there is nothing to read it again for.
    published: Option<(Concerns, Language)>,
}

impl Watch {
    /// State the concerns through `write` unless they already stand, and say
    /// whether they do now.
    fn publish(
        &mut self,
        language: Language,
        write: impl FnOnce(&Concerns) -> Result<bool, String>,
    ) -> bool {
        if self
            .published
            .as_ref()
            .is_some_and(|(concerns, said)| *said == language && *concerns == self.concerns)
        {
            return true;
        }
        match write(&self.concerns) {
            Ok(_) => {
                self.published = Some((self.concerns.clone(), language));
                true
            }
            Err(reason) => {
                // A home directory that has stopped being writable is not a
                // reason to stop watching: it is one this half says once and
                // keeps going through, because it may well be writable again
                // in a minute. What the document states is unknown until then.
                self.published = None;
                self.complain(&reason);
                false
            }
        }
    }

    fn absorb(&mut self, update: &Update, now: u64) {
        match update {
            Update::Described(machine, _) => {
                self.concerns.missing_since = None;
                self.follow(machine, now);
            }
            Update::Gone(_) => {
                self.concerns.missing_since.get_or_insert(now);
                // A machine with no network manager has nothing this half can
                // truthfully say about its networks, and saying both would be
                // saying the same thing twice.
                self.concerns.offline_since = None;
                self.concerns.portal_since = None;
                // Reset `carrying` to `None` while NetworkManager is gone so the next description
                // starts fresh instead of looking like a rebuild across the gap.
                self.carrying = None;
            }
            Update::Configuration(_)
            | Update::Refused(_)
            | Update::Enterprise(_)
            | Update::JoinFinished { .. }
            | Update::CaptiveFinished { .. } => {}
            Update::RadioFinished { .. }
            | Update::SharingFinished { .. }
            | Update::SimFinished { .. } => {}
        }
    }

    fn follow(&mut self, machine: &Machine, now: u64) {
        let online = machine.networking && machine.is_online();
        self.concerns.offline_since = match (online, self.concerns.offline_since) {
            (true, _) => None,
            (false, Some(since)) => Some(since),
            (false, None) => Some(now),
        };
        let carrying = Carrying::of(machine);
        let rebuilt = self
            .carrying
            .replace(carrying.clone())
            .is_some_and(|was| was != carrying);
        // Only a sign-in page is worth a row. A network the manager merely
        // found short of the internet is not: that reading is wrong too often
        // to put in front of anybody, as the warning module says.
        let portal = online && machine.reach == Reach::Portal;
        self.concerns.portal_since = match (portal, self.concerns.portal_since.take()) {
            // Keep `portal_since` only if connections were not rebuilt; a rebuild resets the timer
            // to `now` because prior NetworkManager checks belonged to replaced connections.
            (true, Some(since)) if !rebuilt => Some(since),
            (true, _) => Some(now),
            (false, _) => None,
        };
    }

    fn complain(&mut self, reason: &str) {
        if self.said.as_deref() == Some(reason) {
            return;
        }
        eprintln!("settings_network_warnings_unwritable reason={reason}");
        self.said = Some(reason.to_owned());
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[derive(Debug)]
struct Claim {
    _lock: HeldLock,
}

fn claim(root: &Path) -> Result<Option<Claim>, String> {
    std::fs::create_dir_all(root)
        .map_err(|error| format!("cannot make {}: {error}", root.display()))?;
    let path = root.join(LOCK);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    match HeldLock::try_exclusive_for(file, HALF) {
        Ok(Ok(lock)) => Ok(Some(Claim { _lock: lock })),
        Ok(Err(_held_elsewhere)) => Ok(None),
        Err(error) => Err(format!("cannot lock {}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::{claim, Carrying, Watch};
    use crate::pages::network::fixture;
    use crate::pages::network::host::Update;
    use crate::pages::network::model::{Active, Device, Kind, Machine, Reach, State};
    use crate::pages::network::warn::Concerns;
    use seeddesk_app_storage::test_support::Directory;
    use seeddesk_locale::Language;

    #[test]
    fn warnings_that_already_stand_are_not_looked_at_again() {
        let mut watch = Watch::default();
        let mut written = Vec::new();
        let mut state = |watch: &mut Watch, language, answer: Result<bool, String>| {
            let before = written.len();
            let stands = watch.publish(language, |concerns| {
                written.push(concerns.clone());
                answer
            });
            (stands, written.len() > before)
        };
        let english = Language::English;
        assert_eq!(state(&mut watch, english, Ok(true)), (true, true));
        // Every reading of a machine that stays as it was comes to the same.
        watch.absorb(&described(fixture::described()), 100);
        assert_eq!(state(&mut watch, english, Ok(true)), (true, false));
        assert_eq!(
            state(&mut watch, Language::German, Ok(true)),
            (true, true),
            "the same warnings are written again in another language"
        );
        watch.absorb(&described(offline()), 200);
        let refused = || Err("cannot write".to_owned());
        assert_eq!(
            state(&mut watch, Language::German, refused()),
            (false, true)
        );
        assert_eq!(
            state(&mut watch, Language::German, refused()),
            (false, true),
            "a refused write is tried again"
        );
        assert_eq!(state(&mut watch, Language::German, Ok(false)), (true, true));
        assert_eq!(state(&mut watch, Language::German, Ok(true)), (true, false));
        // A write that failed leaves the document unknown, so going back to
        // what stood before it is written too.
        watch.absorb(&described(fixture::described()), 300);
        assert_eq!(
            state(&mut watch, Language::German, refused()),
            (false, true)
        );
        watch.absorb(&described(offline()), 200);
        assert_eq!(state(&mut watch, Language::German, Ok(true)), (true, true));
    }

    fn described(machine: Machine) -> Update {
        Update::Described(Box::new(machine), 0)
    }

    fn offline() -> Machine {
        let mut machine = fixture::described();
        for device in &mut machine.devices {
            device.state = State::Disconnected;
            device.active = None;
        }
        machine
    }

    #[test]
    fn a_machine_on_a_network_that_works_is_warned_about_at_all() {
        let mut watch = Watch::default();
        watch.absorb(&described(fixture::described()), 100);
        assert_eq!(watch.concerns, Concerns::default());
    }

    #[test]
    fn a_disconnection_is_dated_from_when_it_started_rather_than_from_now() {
        let mut watch = Watch::default();
        watch.absorb(&described(offline()), 100);
        assert_eq!(watch.concerns.offline_since, Some(100));
        watch.absorb(&described(offline()), 160);
        assert_eq!(watch.concerns.offline_since, Some(100));
        watch.absorb(&described(fixture::described()), 200);
        assert_eq!(watch.concerns.offline_since, None);
    }

    #[test]
    fn networking_switched_off_by_hand_is_still_a_machine_that_is_not_on_a_network() {
        let mut watch = Watch::default();
        let mut machine = fixture::described();
        machine.networking = false;
        watch.absorb(&described(machine), 10);
        assert_eq!(watch.concerns.offline_since, Some(10));
    }

    #[test]
    fn a_network_that_seems_not_to_reach_the_internet_is_never_warned_about() {
        let mut watch = Watch::default();
        let mut machine = fixture::described();
        machine.reach = Reach::Limited;
        watch.absorb(&described(machine.clone()), 10);
        assert_eq!(watch.concerns, Concerns::default());
        watch.absorb(&described(machine), 10_000);
        assert_eq!(watch.concerns, Concerns::default());
    }

    #[test]
    fn a_network_that_wants_a_sign_in_is_its_own_row_and_keeps_its_own_moment() {
        let mut watch = Watch::default();
        let mut machine = fixture::described();
        machine.reach = Reach::Portal;
        watch.absorb(&described(machine.clone()), 10);
        assert_eq!(watch.concerns.portal_since, Some(10));
        assert_eq!(watch.concerns.offline_since, None);
        watch.absorb(&described(machine.clone()), 90);
        assert_eq!(watch.concerns.portal_since, Some(10));
        // Signing in leaves a network short of the internet at worst, and that
        // is no row at all.
        machine.reach = Reach::Limited;
        watch.absorb(&described(machine), 120);
        assert_eq!(watch.concerns.portal_since, None);
        watch.absorb(&described(fixture::described()), 200);
        assert_eq!(watch.concerns, Concerns::default());
    }

    fn tunnelled(connection: &str) -> Machine {
        let mut machine = fixture::described();
        machine.devices.push(Device {
            path: "/org/freedesktop/NetworkManager/Devices/9".to_owned(),
            interface: "tun0".to_owned(),
            kind: Kind::Tunnel,
            state: State::Connected,
            active: Some(Active {
                path: connection.to_owned(),
                id: "Work VPN".to_owned(),
                kind: "vpn".to_owned(),
                default4: true,
                default6: false,
            }),
            ..Device::default()
        });
        machine
    }

    #[test]
    fn changing_vpn_server_starts_the_wait_again_rather_than_counting_the_old_reading() {
        let mut watch = Watch::default();
        let mut machine = tunnelled("/org/freedesktop/NetworkManager/ActiveConnection/7");
        machine.reach = Reach::Portal;
        watch.absorb(&described(machine), 10);
        assert_eq!(watch.concerns.portal_since, Some(10));

        // The tunnel goes, which is a machine whose connections are being
        // rebuilt rather than one whose network has stopped working.
        let mut without = fixture::described();
        without.reach = Reach::Portal;
        watch.absorb(&described(without), 40);
        assert_eq!(watch.concerns.portal_since, Some(40));

        // And the new tunnel comes up under the same name, running a
        // connection the manager checked nothing about.
        let mut again = tunnelled("/org/freedesktop/NetworkManager/ActiveConnection/8");
        again.reach = Reach::Portal;
        watch.absorb(&described(again.clone()), 70);
        assert_eq!(watch.concerns.portal_since, Some(70));

        watch.absorb(&described(again), 200);
        assert_eq!(watch.concerns.portal_since, Some(70));
    }

    #[test]
    fn the_first_machine_a_half_is_told_about_is_not_a_rebuild_of_anything() {
        let mut watch = Watch::default();
        let mut machine = fixture::described();
        machine.reach = Reach::Portal;
        watch.absorb(&described(machine.clone()), 10);
        assert_eq!(watch.concerns.portal_since, Some(10));
        watch.absorb(&described(machine), 300);
        assert_eq!(watch.concerns.portal_since, Some(10));
    }

    #[test]
    fn a_manager_that_went_and_came_back_is_described_afresh_rather_than_compared() {
        let mut watch = Watch::default();
        let mut machine = fixture::described();
        machine.reach = Reach::Portal;
        watch.absorb(&described(machine.clone()), 10);
        watch.absorb(&Update::Gone("nothing is answering".to_owned()), 20);
        assert!(watch.carrying.is_none());
        watch.absorb(&described(machine.clone()), 30);
        assert_eq!(watch.concerns.portal_since, Some(30));
        watch.absorb(&described(machine), 300);
        assert_eq!(watch.concerns.portal_since, Some(30));
    }

    #[test]
    fn what_a_machine_is_carrying_leaves_out_everything_that_is_not_up() {
        let carrying = Carrying::of(&fixture::described());
        assert_eq!(carrying.len(), 1, "{carrying:?}");
        assert_eq!(carrying[0].interface, "wlp2s0");
        assert!(carrying[0].default_route);
        assert!(Carrying::of(&offline()).is_empty());
    }

    #[test]
    fn a_machine_on_no_network_is_not_also_said_to_reach_nothing() {
        let mut watch = Watch::default();
        let mut machine = offline();
        machine.reach = Reach::None;
        watch.absorb(&described(machine), 10);
        assert_eq!(watch.concerns.offline_since, Some(10));
        assert_eq!(watch.concerns.portal_since, None);
    }

    #[test]
    fn a_network_manager_that_goes_is_dated_from_when_it_went() {
        let mut watch = Watch::default();
        watch.absorb(&described(offline()), 10);
        watch.absorb(&Update::Gone("nothing is answering".to_owned()), 50);
        assert_eq!(watch.concerns.missing_since, Some(50));
        assert_eq!(
            watch.concerns.offline_since, None,
            "a machine with no network manager has no networks to be off"
        );
        watch.absorb(&Update::Gone("still nothing".to_owned()), 90);
        assert_eq!(watch.concerns.missing_since, Some(50));
        watch.absorb(&described(fixture::described()), 120);
        assert_eq!(watch.concerns.missing_since, None);
    }

    #[test]
    fn a_refusal_is_never_something_to_warn_about() {
        let mut watch = Watch::default();
        watch.absorb(&Update::Refused("could not join that".into()), 10);
        assert_eq!(watch.concerns, Concerns::default());
    }

    #[test]
    fn one_session_has_one_standing_half() {
        let home = Directory::new("sd-settings-watch-claim");
        let first = claim(&home.path).expect("a lock").expect("the first claim");
        assert!(
            claim(&home.path).expect("a lock").is_none(),
            "a second copy is not needed"
        );
        drop(first);
        assert!(
            claim(&home.path).expect("a lock").is_some(),
            "and one is taken again once the first has gone"
        );
    }

    #[test]
    fn what_cannot_be_written_is_said_once_rather_than_every_two_seconds() {
        let mut watch = Watch::default();
        watch.complain("cannot make /nowhere");
        assert_eq!(watch.said.as_deref(), Some("cannot make /nowhere"));
        watch.complain("cannot make /nowhere");
        watch.complain("something else");
        assert_eq!(watch.said.as_deref(), Some("something else"));
    }
}

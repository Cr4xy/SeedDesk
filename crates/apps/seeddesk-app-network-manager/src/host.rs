//! Bus worker bridging D-Bus and UI via Machine snapshots and Orders; each snapshot carries the
//! last handled order sequence so optimistic switch state reconciles once NM catches up.

use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use seeddesk_app_services::dbus::Error;
use seeddesk_app_storage::wake_channel::Sender as Wake;

use crate::client::{refusal, Client, Command, Joined};
use crate::model::Machine;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cadence {
    pub resting: Duration,
    pub settling: Duration,
}

impl Cadence {
    #[must_use]
    const fn of(self, settling: bool) -> Duration {
        if settling {
            self.settling
        } else {
            self.resting
        }
    }
}

/// An open window, whose throughput readout wants a reading every couple of
/// seconds and whose state has to keep up with a connection coming up.
pub const WATCHING_WINDOW: Cadence = Cadence {
    resting: Duration::from_millis(2_000),
    settling: Duration::from_millis(600),
};

/// The background half, which is only ever waiting for the machine to have
/// been offline for a while.
pub const WATCHING_SESSION: Cadence = Cadence {
    resting: Duration::from_millis(5_000),
    settling: Duration::from_millis(2_000),
};

const AFTER_A_CHANGE: Duration = Duration::from_millis(250);

/// How long this thread waits before looking for a network manager again. A
/// session may well start before its network manager does, and a manager may
/// be restarted under a running window, so this never gives up.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);

/// The longest this thread sleeps while NetworkManager may ask its credential
/// agent for a secret: that question arrives on the bus, which a wait for
/// orders does not see. An order always ends the wait at once.
const SLICE: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    Configuration(super::configuration::Event),
    /// The machine is answering, and here is the whole of what it says,
    /// together with the last order dealt with before it was asked. The
    /// description, rather than that number, is authoritative about real state.
    Described(Box<Machine>, u64),
    Refused(crate::service_locale::DeferredText),
    Gone(String),
    /// What became of one join order: the profile stored and the attempt
    /// started, which is not yet a joined network.
    JoinFinished {
        sequence: u64,
        result: Result<Joined, crate::service_locale::DeferredText>,
    },
    Enterprise(crate::enterprise_client::Event),
    CaptiveFinished {
        sequence: u64,
        result: Result<super::captive::Outcome, crate::service_locale::DeferredText>,
    },
    SimFinished {
        ticket: super::sim::Ticket,
        outcome: super::sim::Outcome,
    },
    RadioFinished {
        sequence: u64,
        outcome: super::radio::Outcome,
    },
    SharingFinished {
        sequence: u64,
        result: Result<Box<super::sharing::Outcome>, super::sharing::Failure>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub sequence: u64,
    pub command: Command,
}

#[derive(Debug)]
pub struct Host {
    orders: std::sync::mpsc::Sender<Order>,
}

impl Host {
    pub fn ask(&self, order: Order) -> bool {
        self.orders.send(order).is_ok()
    }

    /// Follow the machine, or leave it alone while nobody is looking at it.
    /// Orders are still carried out meanwhile, an admitted save is followed
    /// to its end, and following again asks for a description at once.
    pub fn watch(&self, on: bool) -> bool {
        self.ask(Order {
            sequence: 0,
            command: Command::Watch(on),
        })
    }

    /// A host whose orders go to whoever holds the other end, with no thread
    /// and no bus behind it.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn controlled(orders: std::sync::mpsc::Sender<Order>) -> Self {
        Self { orders }
    }

    #[must_use]
    pub fn orders(&self) -> std::sync::mpsc::Sender<Order> {
        self.orders.clone()
    }
}

/// Spawns a detached thread running until process exit that wakes updates on send; errors only if
/// thread creation fails.
pub fn start(updates: &Wake<Update>, cadence: Cadence) -> io::Result<Host> {
    let (sender, orders) = std::sync::mpsc::channel();
    let updates = updates.clone();
    std::thread::Builder::new()
        .name("settings-network-bus".to_owned())
        .spawn(move || follow_forever(cadence, &orders, &updates))?;
    Ok(Host { orders: sender })
}

#[derive(Debug)]
enum Ended {
    NobodyLeft,
    Lost(String),
}

/// How long to wait for an order. `None` is until one comes: nothing is
/// being watched, so nothing else is worth waking for.
fn rest(due: Option<Duration>, agent: bool) -> Option<Duration> {
    if agent {
        Some(due.map_or(SLICE, |due| due.min(SLICE)))
    } else {
        due
    }
}

fn next_order(orders: &Receiver<Order>, wait: Option<Duration>) -> Result<Order, RecvTimeoutError> {
    match wait {
        Some(wait) => orders.recv_timeout(wait),
        None => orders.recv().map_err(|_| RecvTimeoutError::Disconnected),
    }
}

fn follow_forever(cadence: Cadence, orders: &Receiver<Order>, updates: &Wake<Update>) {
    let mut applied = 0_u64;
    let mut watching = true;
    let mut said_it_was_gone = false;
    loop {
        match Client::open() {
            Ok(mut client) => match follow(
                &mut client,
                cadence,
                orders,
                updates,
                &mut applied,
                &mut watching,
            ) {
                Ended::NobodyLeft => return,
                Ended::Lost(reason) => {
                    if updates.send(Update::Gone(reason)).is_err() {
                        return;
                    }
                    said_it_was_gone = true;
                }
            },
            Err(error) => {
                if !said_it_was_gone {
                    if updates.send(Update::Gone(error.to_string())).is_err() {
                        return;
                    }
                    said_it_was_gone = true;
                }
            }
        }
        match next_order(orders, watching.then_some(RECONNECT_INTERVAL)) {
            Err(RecvTimeoutError::Disconnected) => return,
            Ok(Order {
                command: Command::Watch(on),
                ..
            }) => watching = on,
            Ok(order) => {
                // BlueZ remains independently usable when NetworkManager is down.
                // A deliberate radio read/change must still return those facts.
                let update = if let Command::Radios(action) = &order.command {
                    if let Ok(mut client) = Client::open() {
                        applied = applied.max(order.sequence);
                        Update::RadioFinished {
                            sequence: order.sequence,
                            outcome: client.radios(action),
                        }
                    } else {
                        unavailable(order, &mut applied)
                    }
                } else {
                    unavailable(order, &mut applied)
                };
                if updates.send(update).is_err() {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn join_result(order: &Order, result: &Result<Joined, Error>) -> Update {
    Update::JoinFinished {
        sequence: order.sequence,
        result: result.clone().map_err(|error| {
            if matches!(error, Error::Transport(_)) {
                crate::service_locale::deferred("NetworkManager stopped answering, so this network may or may not have been joined. Check the list before joining again.", &[])
            } else { refusal(&error, order.command.attempt()) }
        }),
    }
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Done,
    Refused(crate::service_locale::DeferredText),
    Lost(String),
}

fn dealt_with(order: &Order, result: Result<(), Error>, applied: &mut u64) -> Outcome {
    *applied = (*applied).max(order.sequence);
    match result {
        Ok(()) => Outcome::Done,
        Err(error @ Error::Transport(_)) => Outcome::Lost(error.to_string()),
        Err(error) => Outcome::Refused(refusal(&error, order.command.attempt())),
    }
}

pub fn unavailable(order: Order, applied: &mut u64) -> Update {
    *applied = (*applied).max(order.sequence);
    let message = crate::service_locale::deferred(
        "NetworkManager is unavailable. Retry when the service is running.",
        &[],
    );
    match order.command {
        Command::Sim(request) => Update::SimFinished {
            ticket: request.ticket,
            outcome: super::sim::Outcome::NotSent {
                reason: super::sim::Failure::MissingNetworkManager,
                current: None,
            },
        },
        Command::Radios(action) => {
            struct Unavailable;
            impl super::radio::Provider for Unavailable {
                fn snapshot(&mut self) -> super::radio::Snapshot {
                    use super::radio::{Failure, Kind, Snapshot};
                    Snapshot {
                        radios: vec![],
                        issues: vec![
                            (Kind::Wifi, Failure::Unavailable),
                            (Kind::Wwan, Failure::Unavailable),
                            (Kind::Bluetooth, Failure::Unavailable),
                        ],
                    }
                }
                fn set(
                    &mut self,
                    _: &super::radio::Identity,
                    _: bool,
                ) -> Result<(), super::radio::Failure> {
                    Err(super::radio::Failure::Unavailable)
                }
            }
            Update::RadioFinished {
                sequence: order.sequence,
                outcome: super::radio::perform(&mut Unavailable, &action),
            }
        }
        Command::Sharing(action) => Update::SharingFinished {
            sequence: order.sequence,
            result: Err(if action.cancellation().cancelled() {
                super::sharing::Failure::Cancelled
            } else {
                super::sharing::Failure::Unavailable
            }),
        },
        Command::Profile(command) | Command::GuardedProfile { command, .. } => {
            Update::Configuration(command.failed(super::configuration::Failure::Unavailable))
        }
        Command::Enterprise { token, .. } => {
            Update::Enterprise(crate::enterprise_client::Event::Finished {
                token,
                result: Err(message),
            })
        }
        Command::LoadEnterprise { token, .. } => {
            Update::Enterprise(crate::enterprise_client::Event::Loaded {
                token,
                result: Err(message),
            })
        }
        Command::SignIn | Command::CheckConnectivity => Update::CaptiveFinished {
            sequence: order.sequence,
            result: Err(message),
        },
        Command::Join { .. } | Command::Rejoin { .. } => Update::JoinFinished {
            sequence: order.sequence,
            result: Err(message),
        },
        _ => Update::Refused(message),
    }
}

/// Tell the window one thing, stopping if nobody is left to tell. While an
/// admitted save is still held, a window that has gone loses only what it
/// would have been shown: the save is kept to its end first.
fn send_update(client: &Client, updates: &Wake<Update>, update: Update) -> Result<(), Ended> {
    if updates.send(update).is_err() && !client.holds_custody() {
        Err(Ended::NobodyLeft)
    } else {
        Ok(())
    }
}

fn follow(
    client: &mut Client,
    cadence: Cadence,
    orders: &Receiver<Order>,
    updates: &Wake<Update>,
    applied: &mut u64,
    watching: &mut bool,
) -> Ended {
    follow_loop(client, cadence, orders, updates, applied, watching).unwrap_err()
}

fn follow_loop(
    client: &mut Client,
    cadence: Cadence,
    orders: &Receiver<Order>,
    updates: &Wake<Update>,
    applied: &mut u64,
    watching: &mut bool,
) -> Result<std::convert::Infallible, Ended> {
    client.set_for_window(cadence == WATCHING_WINDOW);
    let mut due = Instant::now();
    loop {
        let events = client
            .poll_enterprise()
            .map_err(|_| Ended::Lost("The connection to NetworkManager was interrupted.".into()))?;
        for event in events {
            send_update(client, updates, Update::Enterprise(event))?;
        }
        // An admitted save is settled by what the machine says next.
        let describing = *watching || client.holds_custody();
        if describing && Instant::now() >= due {
            let machine = client.describe().map_err(|error| match error {
                Error::Transport(reason) => Ended::Lost(reason),
                error => Ended::Lost(error.to_string()),
            })?;
            due = Instant::now() + cadence.of(machine.is_settling());
            send_update(
                client,
                updates,
                Update::Described(Box::new(machine), *applied),
            )?;
        }
        for event in client.take_configuration_events() {
            send_update(client, updates, Update::Configuration(event))?;
        }
        let describing = *watching || client.holds_custody();
        let wait = rest(
            describing.then(|| due.saturating_duration_since(Instant::now())),
            client.answers_for_secrets(),
        );
        match next_order(orders, wait) {
            Ok(Order {
                command: Command::Watch(on),
                ..
            }) => {
                if on && !*watching {
                    due = Instant::now();
                }
                *watching = on;
            }
            Ok(order) => {
                let changes = order.command.changes_the_machine();
                let result = match &order.command {
                    Command::Radios(action) => {
                        let outcome = client.radios(action);
                        send_update(
                            client,
                            updates,
                            Update::RadioFinished {
                                sequence: order.sequence,
                                outcome,
                            },
                        )?;
                        Ok(())
                    }
                    Command::Sim(request) => {
                        let outcome = client.sim_perform(request);
                        send_update(
                            client,
                            updates,
                            Update::SimFinished {
                                ticket: request.ticket,
                                outcome,
                            },
                        )?;
                        Ok(())
                    }
                    Command::Sharing(action) => {
                        let result = client.sharing(action).map(Box::new);
                        send_update(
                            client,
                            updates,
                            Update::SharingFinished {
                                sequence: order.sequence,
                                result,
                            },
                        )?;
                        Ok(())
                    }
                    Command::Join { .. } | Command::Rejoin { .. } => {
                        let result = client.join(&order.command);
                        send_update(client, updates, join_result(&order, &result))?;
                        result.map(drop)
                    }
                    Command::SignIn | Command::CheckConnectivity => {
                        let action = if matches!(order.command, Command::SignIn) {
                            super::captive::Action::SignIn
                        } else {
                            super::captive::Action::Check
                        };
                        let result = client.captive(action);
                        let update = Update::CaptiveFinished {
                            sequence: order.sequence,
                            result: result
                                .as_ref()
                                .copied()
                                .map_err(|error| refusal(error, order.command.attempt())),
                        };
                        send_update(client, updates, update)?;
                        result.map(|_| ())
                    }
                    _ => client.carry_out(&order.command),
                };
                for event in client.take_configuration_events() {
                    send_update(client, updates, Update::Configuration(event))?;
                }
                match dealt_with(&order, result, applied) {
                    Outcome::Done => {}
                    Outcome::Lost(reason) => return Err(Ended::Lost(reason)),
                    Outcome::Refused(reason) => {
                        if order.command.captive_action().is_none() {
                            send_update(client, updates, Update::Refused(reason))?;
                        }
                    }
                }
                // Whatever came of it, the machine is asked about again
                // straight away: a refusal changes the window's mind about
                // what it is showing just as much as a success does.
                due = Instant::now()
                    + if changes {
                        AFTER_A_CHANGE
                    } else {
                        Duration::ZERO
                    };
            }
            Err(RecvTimeoutError::Timeout) => {}
            // The waiter of an admitted save keeps a sender until the save is
            // settled, so the orders end only once nothing is held.
            Err(RecvTimeoutError::Disconnected) => return Err(Ended::NobodyLeft),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cadence, Order, Update, WATCHING_SESSION, WATCHING_WINDOW};
    use crate::client::Command;
    use crate::fixture;
    use crate::test_support::Fixture;
    use std::time::Duration;

    #[test]
    fn only_a_credential_agent_shortens_the_wait_for_the_next_description() {
        for cadence in [WATCHING_SESSION, WATCHING_WINDOW] {
            for settling in [false, true] {
                let whole = cadence.of(settling);
                assert_eq!(super::rest(Some(whole), false), Some(whole));
                assert_eq!(super::rest(Some(whole), true), Some(super::SLICE));
            }
        }
        let soon = Duration::from_millis(3);
        assert_eq!(super::rest(Some(soon), true), Some(soon));
        assert_eq!(super::rest(None, true), Some(super::SLICE));
        assert_eq!(
            super::rest(None, false),
            None,
            "nothing watched wakes for nothing but an order"
        );
    }

    /// How often the machine is described while these orders, all waiting
    /// from the start, are dealt with and then the window goes.
    fn descriptions(client: &mut crate::client::Client, commands: &[Command]) -> usize {
        let (sender, orders) = std::sync::mpsc::channel();
        for (at, command) in commands.iter().enumerate() {
            let sequence = at as u64 + 1;
            sender
                .send(Order {
                    sequence,
                    command: command.clone(),
                })
                .unwrap();
        }
        drop(sender);
        let (updates, received) =
            seeddesk_app_storage::wake_channel::channel(std::sync::Arc::new(|| {}));
        let mut watching = true;
        let ended = super::follow(
            client,
            WATCHING_WINDOW,
            &orders,
            &updates,
            &mut 0,
            &mut watching,
        );
        assert!(matches!(ended, super::Ended::NobodyLeft), "{ended:?}");
        received
            .try_iter()
            .filter(|update| matches!(update, Update::Described(..)))
            .count()
    }

    #[test]
    fn a_page_nobody_is_looking_at_asks_nothing_until_it_is_shown_again() {
        let mut fixture = Fixture::new();
        let client = &mut fixture.client;
        assert!(!client.answers_for_secrets());
        // A reading asked for is due at once, so each is a description unless
        // the machine is not being watched.
        assert_eq!(descriptions(client, &[Command::Reread]), 2);
        assert_eq!(
            descriptions(client, &[Command::Watch(false), Command::Reread]),
            1,
            "only the one from before it was hidden"
        );
        assert_eq!(
            descriptions(
                client,
                &[Command::Watch(false), Command::Reread, Command::Watch(true)]
            ),
            2,
            "shown again, it is described at once"
        );
        assert_eq!(
            descriptions(client, &[Command::Watch(true)]),
            1,
            "still shown is not a reason to ask early"
        );
    }

    #[test]
    fn captive_requests_keep_their_completion_identity_when_unavailable() {
        for command in [Command::SignIn, Command::CheckConnectivity] {
            let mut applied = 0;
            let update = super::unavailable(
                Order {
                    sequence: 81,
                    command,
                },
                &mut applied,
            );
            assert!(matches!(
                update,
                Update::CaptiveFinished {
                    sequence: 81,
                    result: Err(_)
                }
            ));
            assert_eq!(applied, 81);
        }
        assert!(!Command::Reread.changes_the_machine());
        assert!(Command::Reread.captive_action().is_none());
    }

    #[test]
    fn every_consumed_order_settles_its_sequence_even_after_loss() {
        let order = Order {
            sequence: 8,
            command: Command::Wireless(false),
        };
        let mut applied = 2;
        assert_eq!(
            super::dealt_with(
                &order,
                Err(seeddesk_app_services::dbus::Error::Transport("lost".into())),
                &mut applied
            ),
            super::Outcome::Lost("lost".into())
        );
        assert_eq!(applied, 8);
        let error = seeddesk_app_services::dbus::Error::Remote {
            name: "Denied".into(),
            text: "refused".into(),
        };
        assert!(matches!(
            super::dealt_with(&order, Err(error), &mut applied),
            super::Outcome::Refused(_)
        ));
        applied = 10;
        assert_eq!(
            super::dealt_with(&order, Ok(()), &mut applied),
            super::Outcome::Done
        );
        assert_eq!(applied, 10);
        applied = 0;
        assert!(matches!(
            super::unavailable(order, &mut applied),
            Update::Refused(_)
        ));
        assert_eq!(applied, 8);
        let order = Order {
            sequence: 12,
            command: Command::LoadEnterprise {
                token: 99,
                owner: ":1.1".into(),
                connection: "/connection".into(),
            },
        };
        assert!(matches!(
            super::unavailable(order, &mut applied),
            Update::Enterprise(crate::enterprise_client::Event::Loaded {
                token: 99,
                result: Err(_)
            })
        ));
        assert_eq!(applied, 12);
        let order = Order {
            sequence: 13,
            command: Command::Enterprise {
                token: 101,
                device: "/device".into(),
                access_point: "/ap".into(),
                name: "network".into(),
                ssid: b"network".to_vec(),
                config: Box::default(),
                secret: Default::default(),
                saved: None,
                custody: None,
            },
        };
        assert!(matches!(
            super::unavailable(order, &mut applied),
            Update::Enterprise(crate::enterprise_client::Event::Finished {
                token: 101,
                result: Err(_)
            })
        ));
        assert_eq!(applied, 13);
    }

    #[test]
    fn join_results_always_name_the_order_without_its_secret() {
        let order = Order {
            sequence: 42,
            command: Command::Join {
                owner: ":1.1".into(),
                device: "/device".into(),
                access_point: "/ap".into(),
                name: "network".into(),
                ssid: b"network".to_vec(),
                security: crate::model::Security::Wpa2,
                secret: "private passphrase".into(),
            },
        };
        let joined = crate::client::Joined {
            owner: ":1.1".into(),
            saved: "/saved".into(),
            active: "/active".into(),
        };
        assert_eq!(
            super::join_result(&order, &Ok(joined.clone())),
            Update::JoinFinished {
                sequence: 42,
                result: Ok(joined)
            }
        );
        let update = super::join_result(
            &order,
            &Err(seeddesk_app_services::dbus::Error::Transport("lost".into())),
        );
        assert!(
            matches!(&update, Update::JoinFinished { sequence: 42, result: Err(reason) } if reason.contains("may or may not"))
        );
        assert!(!format!("{update:?}").contains("private passphrase"));
        assert!(matches!(
            super::unavailable(order.clone(), &mut 0),
            Update::JoinFinished {
                sequence: 42,
                result: Err(_)
            }
        ));
        let (sender, receiver) = std::sync::mpsc::channel();
        drop(receiver);
        assert!(!super::Host { orders: sender }.ask(order));
    }

    #[test]
    fn a_machine_that_is_moving_is_asked_about_sooner() {
        assert_eq!(
            WATCHING_WINDOW.of(true),
            WATCHING_WINDOW.settling,
            "a connection coming up is watched"
        );
        assert_eq!(WATCHING_WINDOW.of(false), WATCHING_WINDOW.resting);
        assert!(WATCHING_WINDOW.settling < WATCHING_WINDOW.resting);
        assert!(
            WATCHING_SESSION.resting > WATCHING_WINDOW.resting,
            "a half nobody is looking at asks less often"
        );
        let never = Cadence {
            resting: Duration::from_secs(9),
            settling: Duration::from_secs(9),
        };
        assert_eq!(never.of(true), never.of(false));
    }

    #[test]
    fn an_update_carries_the_whole_machine_and_what_had_been_done_to_it() {
        let update = Update::Described(Box::new(fixture::described()), 7);
        let Update::Described(machine, applied) = update else {
            panic!("a description");
        };
        assert_eq!(applied, 7);
        assert!(machine.device("wlp2s0").is_some());
    }

    #[test]
    fn an_order_is_a_command_with_the_windows_own_number_on_it() {
        let order = Order {
            sequence: 3,
            command: Command::Networking(false),
        };
        assert_eq!(order.sequence, 3);
        assert!(order.command.changes_the_machine());
    }
}

//! **Power & Battery**: the battery, automatic locking, idle times, the lid and brightness, which
//! the desktop keeps and carries out (its `power_settings` service, [`wire`]). [`rows`] says what
//! the page shows for what the desktop reported, and which change each control asks for.
//!
//! The desktop answers a change before the hardware or the settings file has. The page reads again
//! until the desktop says that nothing is under way, and otherwise only when it is opened or
//! refreshed.

mod rows;
#[cfg(test)]
mod tests;
mod wire;

use crate::localization::{text as t, Failure, Failures};
use rows::Rows;
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_control_ui::{Action, Model, Row, View};
use std::time::Duration;
use wire::{Change, Reply, Request, Snapshot};

const REFRESH: &str = "power-refresh";
/// How soon to ask again about a change under way.
const SETTLING: Duration = Duration::from_secs(1);

type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

#[cfg(not(test))]
fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    seeddesk_app_services::desktop_service::call_for_answer(body)
}

/// Under test nothing changes the desktop running the tests.
#[cfg(test)]
fn relay(_: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    Err(NoAnswer::Unreachable(
        "Tests cannot reach the live desktop".into(),
    ))
}

pub struct Power {
    relay: Relay,
    snapshot: Option<Snapshot>,
    /// What was under way has ended. The hardware reports its new state a moment after that, so
    /// one more reading follows.
    ended: bool,
    failures: Failures,
}

impl Power {
    #[must_use]
    pub fn new() -> Self {
        Self::with_relay(Box::new(relay))
    }

    fn with_relay(relay: Relay) -> Self {
        Self {
            relay,
            snapshot: None,
            ended: false,
            failures: Failures::default(),
        }
    }

    fn settling(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.settling)
    }

    fn read(&mut self, measure: bool) {
        let was_settling = self.settling();
        let read = self.ask(
            &Request::Query {
                service: wire::SERVICE,
                version: wire::VERSION,
                measure,
            },
            "SeedDesk did not answer in time. Press Refresh to try again.",
        );
        let (snapshot, result) = match read {
            Ok(snapshot) => (Some(snapshot), Ok(())),
            Err(failure) => (None, Err(failure)),
        };
        self.snapshot = snapshot;
        self.failures.read(result);
        self.ended = was_settling && self.snapshot.is_some() && !self.settling();
    }

    /// Answers whether the desktop took the change.
    fn change(&mut self, change: &Change) -> bool {
        match self.ask(
            &Request::Set {
                service: wire::SERVICE,
                version: wire::VERSION,
                change,
            },
            "SeedDesk did not confirm this change in time. Press Refresh to see what is in use.",
        ) {
            Ok(snapshot) => {
                self.snapshot = Some(snapshot);
                self.failures.read(Ok(()));
                true
            }
            Err(failure) => {
                self.failures.refuse(failure);
                false
            }
        }
    }

    fn ask(
        &mut self,
        request: &Request<'_>,
        unconfirmed: &'static str,
    ) -> Result<Snapshot, Failure> {
        let body = serde_json::to_vec(request).expect("serialize a power settings request");
        let answer = (self.relay)(&body).map_err(|failure| {
            eprintln!(
                "settings: power settings request failed: {}",
                failure.reason()
            );
            Failure::owned(
                match failure {
                    NoAnswer::StillWorking(_) => unconfirmed,
                    NoAnswer::Unreachable(_) => {
                        "SeedDesk could not be reached. Refresh to try again."
                    }
                },
                &[],
            )
        })?;
        match serde_json::from_slice::<Reply>(&answer) {
            Ok(Reply::PowerSettings {
                version: wire::VERSION,
                snapshot,
            }) => Ok(*snapshot),
            Ok(Reply::Refused {
                version: wire::VERSION,
                reason,
            }) => Err(Failure::External(reason)),
            // A desktop from before this service answers in other words.
            Ok(_) | Err(_) => Err(Failure::owned(
                "Restart SeedDesk to change power settings here.",
                &[],
            )),
        }
    }
}

impl Model for Power {
    fn view(&self) -> View {
        let mut rows = match &self.snapshot {
            Some(snapshot) => Rows::of(snapshot).rows,
            None => vec![Row::text(
                "power-about",
                t("Battery, charge limit, sleep, lid actions, brightness and automatic screen lock"),
            )],
        };
        rows.push(Row::button(REFRESH, t("Refresh"), true));
        let problems = self
            .snapshot
            .iter()
            .flat_map(|snapshot| snapshot.problems.iter().cloned());
        let notices: Vec<_> = self.failures.notice().into_iter().chain(problems).collect();
        View {
            title: t("Power & Battery").into(),
            rows,
            notice: (!notices.is_empty()).then(|| notices.join("\n")),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        self.failures.acted();
        if id == REFRESH {
            self.read(true);
            return;
        }
        let changes = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| Rows::of(snapshot).changes.remove(&id))
            .unwrap_or_default();
        // A switch that first has to choose a display stops where that was refused.
        let _ = changes.iter().all(|change| self.change(change));
    }

    /// As the page opens or comes back into view, and while a change is under way. Only the
    /// former has the monitors and keyboard lights read anew.
    fn refresh(&mut self) {
        self.read(self.refresh_within().is_none());
    }

    fn refresh_within(&self) -> Option<Duration> {
        (self.settling() || self.ended).then_some(SETTLING)
    }
}

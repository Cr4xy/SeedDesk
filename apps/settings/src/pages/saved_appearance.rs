//! Optimistic-concurrency wrapper over the desktop appearance service (shared by Accessibility and
//! Pointer swing): reads the latest revision, changes one field, and saves over that exact revision
//! so concurrent edits are refused rather than overwritten.

use std::time::{Duration, Instant};

use crate::localization::Failure;
use seeddesk_ui::appearance::{
    service::{self as appearance_service, Operation, Reply, Request},
    Preferences, Snapshot,
};

pub type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, String> + Send>;

const SAVE_BUDGET: Duration = Duration::from_secs(10);
const UNREACHABLE: &str = "SeedDesk could not be reached. Refresh to try again.";

pub fn desktop() -> Relay {
    Box::new(live)
}

#[cfg(not(test))]
fn live(body: &[u8]) -> Result<Vec<u8>, String> {
    seeddesk_app_services::desktop_service::call(body)
}
#[cfg(test)]
fn live(_: &[u8]) -> Result<Vec<u8>, String> {
    Err("Tests cannot reach the live desktop".into())
}

pub fn call<T: serde::de::DeserializeOwned>(
    relay: &mut Relay,
    request: &impl serde::Serialize,
) -> Result<T, Failure> {
    let body = serde_json::to_vec(request).map_err(|error| Failure::External(error.to_string()))?;
    let answer = relay(&body).map_err(Failure::External)?;
    serde_json::from_slice(&answer).map_err(|_| {
        Failure::owned(
            "The desktop answered in a way this Settings could not read. Close and reopen Settings.",
            &[],
        )
    })
}

/// Runs an appearance service operation; the desktop holds each Poll until its job finishes so no
/// local timer is needed, bounded overall by SAVE_BUDGET.
fn exchange(relay: &mut Relay, operation: Operation) -> Result<Reply, Failure> {
    let until = Instant::now() + SAVE_BUDGET;
    appearance_service::exchange(
        operation,
        |operation| call(relay, &Request::new(operation)),
        || Instant::now() < until,
    )
}

/// Read the newest saved choices into `saved`, which holds nothing when they
/// could not be read.
pub fn read(relay: &mut Relay, saved: &mut Option<Snapshot>) -> Result<(), Failure> {
    let failure = match exchange(relay, Operation::Query) {
        Ok(Reply::Current { snapshot, .. }) => {
            *saved = Some(snapshot);
            return Ok(());
        }
        Ok(Reply::Unavailable { reason }) => Failure::appearance(reason),
        Err(reason) => reason,
        Ok(_) => Failure::owned(UNREACHABLE, &[]),
    };
    *saved = None;
    Err(failure)
}

/// Change appearance choices on top of the newest saved ones, and keep what
/// the desktop saved in `saved`.
pub fn change(
    relay: &mut Relay,
    saved: &mut Option<Snapshot>,
    change: impl FnOnce(&mut Preferences),
) -> Result<(), Failure> {
    read(relay, saved)?;
    let Some(newest) = saved.clone() else {
        return Ok(());
    };
    let mut preferences = newest.preferences.clone();
    change(&mut preferences);
    if preferences == newest.preferences {
        return Ok(());
    }
    let reply = exchange(
        relay,
        Operation::Apply {
            expected: newest.revision,
            preferences: preferences.clone(),
        },
    );
    match reply {
        Ok(Reply::Saved { snapshot }) => {
            let as_asked = snapshot.preferences == preferences;
            *saved = Some(snapshot);
            if as_asked {
                Ok(())
            } else {
                Err(Failure::owned("The desktop saved different appearance choices. Check them on this page and on Appearance.", &[]))
            }
        }
        Ok(Reply::Unavailable { reason }) => Err(Failure::appearance_save(reason)),
        Err(reason) => Err(reason),
        Ok(_) => Err(Failure::owned(
            "The desktop did not finish saving the change. Refresh to see where things stand.",
            &[],
        )),
    }
}

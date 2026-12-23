//! **Displays**: which displays are on and how they stand ([`arrangement`]), and their colors
//! ([`color`]). The desktop keeps and carries out both; its `display_settings` service ([`wire`])
//! says what is in use and what each display offers.
//!
//! The page stages what the person chooses until **Apply**. The desktop then tries it and asks,
//! over every display, whether to keep it. Until that is answered the page reads again; otherwise
//! only as it is opened or refreshed.

mod arrangement;
mod color;
#[cfg(test)]
mod tests;
mod wire;

use crate::form::FormPage;
use crate::localization::{text as t, Failure};
use crate::page::{entry, Page, PageId};
use crate::tabbed::Tabbed;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_control_ui::{Model, Row};
use std::time::Duration;
use wire::{Display, Outcome, Reply, Request, Snapshot, Staged};

/// The page, whose two tabs each keep what is chosen on them until it is applied.
pub fn open(text: Text, wake: impl Fn() -> Box<dyn Fn() + Send>) -> Tabbed {
    with_models(
        text,
        wake,
        arrangement::Arrangement::new(),
        color::Colors::new(),
    )
}

fn with_models(
    text: Text,
    wake: impl Fn() -> Box<dyn Fn() + Send>,
    arrangement: arrangement::Arrangement,
    colors: color::Colors,
) -> Tabbed {
    let entry = entry(PageId::Displays);
    let models: [Box<dyn Model>; 2] = [Box::new(arrangement), Box::new(colors)];
    let tabs = entry
        .tabs
        .iter()
        .zip(models)
        .map(|(tab, model)| -> Box<dyn Page> {
            Box::new(FormPage::new(
                Text::new().expect("the compiled-in typeface loads"),
                tab.title,
                model,
                wake(),
            ))
        })
        .collect();
    Tabbed::new(text, entry.tabbed(), tabs)
}

const APPLY: &str = "apply";
const DISCARD: &str = "discard";
const REFRESH: &str = "refresh";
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

/// What the desktop last said about the displays, and how to ask it.
struct Desktop {
    relay: Relay,
    snapshot: Option<Snapshot>,
    /// This page asked for a change and has not heard how it ended.
    watching: bool,
    /// What was under way has ended. The displays report their new state a moment after that, so
    /// one more reading follows.
    ended: bool,
}

impl Desktop {
    fn new(relay: Relay) -> Self {
        Self {
            relay,
            snapshot: None,
            watching: false,
            ended: false,
        }
    }

    fn settling(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.settling)
    }

    fn refresh_within(&self) -> Option<Duration> {
        (self.settling() || self.ended).then_some(SETTLING)
    }

    fn problems(&self) -> impl Iterator<Item = String> + '_ {
        self.snapshot
            .iter()
            .flat_map(|snapshot| snapshot.problems.iter().cloned())
    }

    /// Reads what is in use. `Ok` holds what became of a change this page asked for, where the
    /// desktop could not carry it out.
    fn read(&mut self) -> Result<Option<Failure>, Failure> {
        let was_settling = self.settling();
        let read = self.ask(
            &Request::query(),
            "SeedDesk did not answer in time. Press Refresh to try again.",
        );
        let read = match read {
            Ok(Reply::DisplaySettings { snapshot, .. }) => Ok(*snapshot),
            Ok(_) => Err(older_desktop()),
            Err(failure) => Err(failure),
        };
        self.snapshot = None;
        self.ended = false;
        let snapshot = read?;
        self.ended = was_settling && !snapshot.settling;
        let failed = !snapshot.settling
            && std::mem::take(&mut self.watching)
            && snapshot.outcome == Some(Outcome::ApplyFailed);
        self.watching |= snapshot.settling && was_settling;
        self.snapshot = Some(snapshot);
        Ok(failed.then(|| {
            Failure::owned(
                "The display did not accept these settings, so the earlier ones are back. Try something else.",
                &[],
            )
        }))
    }

    /// Has the desktop try a change.
    fn change(&mut self, request: &Request<'_>) -> Result<(), Failure> {
        match self.ask(
            request,
            "SeedDesk did not confirm this change in time. Press Refresh to see what is in use.",
        )? {
            Reply::DisplaySettings { snapshot, .. } => {
                self.watching = snapshot.settling;
                self.snapshot = Some(*snapshot);
                Ok(())
            }
            _ => Err(older_desktop()),
        }
    }

    fn stage(&mut self, request: &Request<'_>) -> Result<Staged, Failure> {
        match self.ask(
            request,
            "SeedDesk did not answer in time. Press Refresh to try again.",
        )? {
            Reply::Staged { staged, .. } => Ok(*staged),
            _ => Err(older_desktop()),
        }
    }

    fn ask(&mut self, request: &Request<'_>, unconfirmed: &'static str) -> Result<Reply, Failure> {
        let body = serde_json::to_vec(request).expect("serialize a display settings request");
        let answer = (self.relay)(&body).map_err(|failure| {
            eprintln!(
                "settings: display settings request failed: {}",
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
            Ok(Reply::Refused {
                version: wire::VERSION,
                reason,
            }) => Err(Failure::External(reason)),
            Ok(reply) if reply.version() == wire::VERSION => Ok(reply),
            Ok(_) | Err(_) => Err(older_desktop()),
        }
    }
}

/// A desktop from before this service answers in other words.
fn older_desktop() -> Failure {
    Failure::owned("Restart SeedDesk to change display settings here.", &[])
}

/// **Apply** and **Discard changes**, under words that say what trying a change means.
fn apply_rows(rows: &mut Vec<Row>, applicable: bool, changed: bool, settling: bool) {
    rows.push(Row::heading("apply-heading", t("Use your changes")));
    rows.push(Row::text(
        "apply-about",
        t(if settling {
            "SeedDesk is trying your changes. Press Keep in the question on your displays to keep them."
        } else {
            "SeedDesk first tries your changes and asks whether to keep them. Without an answer, the earlier settings return after 15 seconds."
        }),
    ));
    rows.push(Row::button(APPLY, t("Apply"), applicable));
    rows.push(Row::button(DISCARD, t("Discard changes"), changed));
}

/// What a display is called on this page: its number, which tells two alike apart, and what it is
/// or where it is plugged in.
fn display_label(displays: &[Display], connector: &str) -> String {
    let Some(index) = displays
        .iter()
        .position(|display| display.connector == connector)
    else {
        return connector_label(connector).to_owned();
    };
    let plug = connector_label(connector);
    let built_in = ["eDP", "LVDS", "DSI"]
        .iter()
        .any(|kind| plug.starts_with(kind));
    let name = match &displays[index].monitor {
        _ if built_in => format!("{} ({plug})", t("Built-in screen")),
        Some(monitor) => format!(
            "{plug} ({} {:04X})",
            monitor.manufacturer, monitor.product_code
        ),
        None => plug.to_owned(),
    };
    if displays.len() > 1 {
        format!("{} – {name}", index + 1)
    } else {
        name
    }
}

/// `card0-eDP-1` is `eDP-1` everywhere a person meets it.
pub fn connector_label(connector: &str) -> &str {
    match connector.split_once('-') {
        Some((card, name)) if card.starts_with("card") => name,
        _ => connector,
    }
}

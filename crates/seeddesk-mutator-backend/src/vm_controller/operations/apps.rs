//! Application launch and close operations.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use anyhow::{bail, Context, Result};
use serde_json::json;

use super::super::guest::Guest;
use super::super::guest::GUEST_COMMAND_TIMEOUT;
use super::super::input::InputDelivery;
use super::super::process::shell_quote;
use super::super::request::VmRequestStop;
use super::keyboard::{
    ensure_nothing_is_held, interruptible_input_wait, press_qcode, press_qcode_chord,
    typed_key_name,
};
use super::observation::launch_json;
use super::observation::observation_json;
use super::observation::read_desktop_observation;
use super::observation::window_json;
use super::observation::DESKTOP_OBSERVATION_POLL;
use super::observation::{waited_millis, GUEST_DESKTOP_WAIT};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};

pub(in super::super) const LAUNCH_WINDOW_TIMEOUT: Duration = Duration::from_secs(25);

fn wait_after_input(
    duration: Duration,
    stop: &VmRequestStop<'_>,
    delivery: InputDelivery,
) -> Result<()> {
    interruptible_input_wait(duration, Some(stop)).map_err(|error| delivery.cancelled(error))
}

/// Launch route matching desktop usage: built-in generation programs use keyboard shortcuts, while
/// catalog apps use Start-menu search to select by name rather than fragile list coordinates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in super::super) enum LaunchRoute {
    Shortcut(&'static str),
    MenuQuery(String),
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct GuestCatalogApplication {
    pub(in super::super) id: String,
    pub(in super::super) title: String,
    pub(in super::super) artifact: String,
    pub(in super::super) noninteractive: bool,
    pub(in super::super) unlisted: bool,
}

/// The identities the guest can launch, built from the exact runtime bundle
/// this guest booted rather than from anything the guest happens to have.
pub(in super::super) fn launchable_applications(
    catalog: &[GuestCatalogApplication],
    artifact_names: &[String],
) -> BTreeMap<String, LaunchRoute> {
    let mut applications = BTreeMap::new();
    let has = |artifact: &str| {
        artifact_names
            .iter()
            .any(|name| name == &format!("seeddesk-{artifact}"))
    };
    for app in catalog {
        if !has(&app.artifact) || app.noninteractive || app.unlisted {
            continue;
        }
        applications.insert(app.id.clone(), LaunchRoute::MenuQuery(app.title.clone()));
    }
    if has("mutator") {
        applications.insert("mutator".to_owned(), LaunchRoute::Shortcut("meta_l-a"));
    }
    applications.insert("terminal".to_owned(), LaunchRoute::Shortcut("meta_l-q"));
    if applications.contains_key("file-explorer") {
        applications.insert(
            "file-explorer".to_owned(),
            LaunchRoute::Shortcut("meta_l-e"),
        );
    }
    applications
}
pub(in super::super) fn launch_application(
    guest: &mut Guest,
    application_id: &str,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let Some(route) = guest.applications.get(application_id).cloned() else {
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Refused,
            format!(
                "{application_id:?} is not an application this guest's build can launch. \
                 Call vm_status for the identities it can."
            ),
            json!({"applications": guest.applications.keys().collect::<Vec<_>>()}),
        ));
    };
    ensure_nothing_is_held(guest)?;
    let before = read_desktop_observation(guest)?;
    let windows_before = before
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    let launches_before = before
        .launches
        .iter()
        .map(|launch| launch.serial)
        .collect::<BTreeSet<_>>();
    let windows_delta_complete = before.windows_complete;
    let launches_delta_complete = before.launches_complete;
    let mut delivery = InputDelivery::default();
    match &route {
        LaunchRoute::Shortcut(combination) => {
            press_qcode(
                guest,
                "esc",
                Duration::from_millis(20),
                Some(stop),
                &mut delivery,
            )?;
            wait_after_input(Duration::from_millis(120), stop, delivery)?;
            press_qcode_chord(
                guest,
                &combination.split('-').collect::<Vec<_>>(),
                Duration::from_millis(100),
                Some(stop),
                &mut delivery,
            )?;
        }
        LaunchRoute::MenuQuery(query) => {
            for _ in 0..2 {
                press_qcode(
                    guest,
                    "esc",
                    Duration::from_millis(20),
                    Some(stop),
                    &mut delivery,
                )?;
                wait_after_input(Duration::from_millis(120), stop, delivery)?;
            }
            press_qcode(
                guest,
                "meta_l",
                Duration::from_millis(60),
                Some(stop),
                &mut delivery,
            )?;
            wait_after_input(Duration::from_millis(500), stop, delivery)?;
            for character in query.chars() {
                let Some(keys) = typed_key_name(character) else {
                    continue;
                };
                for key in keys.split_whitespace() {
                    press_qcode_chord(
                        guest,
                        &key.split('-').collect::<Vec<_>>(),
                        Duration::from_millis(20),
                        Some(stop),
                        &mut delivery,
                    )?;
                    wait_after_input(Duration::from_millis(40), stop, delivery)?;
                }
            }
            wait_after_input(Duration::from_millis(400), stop, delivery)?;
            press_qcode(
                guest,
                "ret",
                Duration::from_millis(20),
                Some(stop),
                &mut delivery,
            )?;
        }
    }
    let started = GUEST_DESKTOP_WAIT.now();
    let deadline = started + LAUNCH_WINDOW_TIMEOUT;
    let mut observation =
        read_desktop_observation(guest).map_err(|error| delivery.downstream_failure(error))?;
    loop {
        stop.ensure_running("while the application launch was being observed")
            .map_err(|error| delivery.cancelled(error))?;
        if observation.session_id != before.session_id {
            break;
        }
        let mapped = observation.windows.iter().any(|window| {
            windows_delta_complete
                && !windows_before.contains(&window.id)
                && window.application_id.as_deref() == Some(application_id)
                && window.mapped
        });
        if mapped || GUEST_DESKTOP_WAIT.expired(deadline) {
            break;
        }
        wait_after_input(
            DESKTOP_OBSERVATION_POLL
                .min(deadline.saturating_duration_since(GUEST_DESKTOP_WAIT.now())),
            stop,
            delivery,
        )?;
        observation =
            read_desktop_observation(guest).map_err(|error| delivery.downstream_failure(error))?;
    }
    let same_broker_session = observation.session_id == before.session_id;
    let new_windows = observation
        .windows
        .iter()
        .filter(|window| {
            same_broker_session
                && windows_delta_complete
                && !windows_before.contains(&window.id)
                && window.application_id.as_deref() == Some(application_id)
        })
        .collect::<Vec<_>>();
    let linked_launches = new_windows
        .iter()
        .filter_map(|window| window.launch_serial)
        .chain(
            observation
                .launches
                .iter()
                .filter(|launch| {
                    same_broker_session
                        && launches_delta_complete
                        && !launches_before.contains(&launch.serial)
                        && launch.application_id == application_id
                })
                .map(|launch| launch.serial),
        )
        .collect::<BTreeSet<_>>();
    let mapped = new_windows.iter().any(|window| window.mapped);
    let route_description = match &route {
        LaunchRoute::Shortcut(combination) => format!("the {combination} shortcut"),
        LaunchRoute::MenuQuery(query) => format!("the Start menu, searched for {query:?}"),
    };
    Ok(VmPortalReply::new(
        if mapped {
            VmPortalOutcome::Ok
        } else if !same_broker_session {
            VmPortalOutcome::Refused
        } else {
            VmPortalOutcome::TimedOut
        },
        if mapped {
            format!(
                "{application_id} was launched through {route_description} and mapped a window."
            )
        } else if !same_broker_session {
            format!(
                "SeedDesk restarted after {application_id} was asked for through \
                 {route_description}, so the launch cannot be attributed across broker sessions. \
                 Call launch_app again."
            )
        } else {
            format!(
                "{application_id} was asked for through {route_description}, but no new canonical \
                window could be attributed to that launch within {} seconds. The last observation \
                and completeness evidence are included.",
                LAUNCH_WINDOW_TIMEOUT.as_secs()
            )
        },
        json!({
            "application_id": application_id,
            "route": route_description,
            "window_mapped": mapped,
            "waited_ms": waited_millis(GUEST_DESKTOP_WAIT, started),
            "delta_evidence": {
                "same_broker_session": same_broker_session,
                "windows_before_complete": windows_delta_complete,
                "launches_before_complete": launches_delta_complete,
            },
            "launches": observation.launches.iter().filter(|launch| linked_launches.contains(&launch.serial)).map(|launch| launch_json(guest, &observation, launch)).collect::<Vec<_>>(),
            "windows": new_windows.iter().map(|window| window_json(guest, &observation, window)).collect::<Vec<_>>(),
            "observation": observation_json(guest, &observation),
            "input_delivery": delivery.fields(),
        }),
    ))
}

pub(in super::super) fn close_application(
    guest: &Guest,
    application_id: &str,
) -> Result<VmPortalReply> {
    if !guest.applications.contains_key(application_id) {
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Refused,
            format!("{application_id:?} is not an application this guest can launch, so it has none to close."),
            json!({"applications": guest.applications.keys().collect::<Vec<_>>()}),
        ));
    }
    // Repo apps run from the activated generation while the terminal is a distro binary spawned via
    // session bus; select all processes of a launch via their shared `<serial>-<identity>` private
    // runtime dir env var (never touches the VM).
    let answer = guest
        .checked_ssh(
            &format!(
                "sudo sh -c {} close-application {}",
                shell_quote(CLOSE_APPLICATION_SCRIPT),
                shell_quote(application_id)
            ),
            GUEST_COMMAND_TIMEOUT,
            "Close the application",
        )
        .context("The app state was not verified")?;
    close_application_reply(application_id, &answer)
}

fn close_application_reply(application_id: &str, answer: &str) -> Result<VmPortalReply> {
    let answer = answer.trim();
    // `ended` is what the caller reads to decide whether a later launch starts
    // a fresh application, so it says the processes are gone rather than that
    // a signal was sent to them.
    let ended = answer == "ended";
    let message = match answer {
        "ended" => format!("Every process of {application_id} in the guest has ended."),
        "signalled" => format!(
            "{application_id} was asked to end, and some of its processes are still \
             running. Take a snapshot to see what it is standing on."
        ),
        "none" => format!("{application_id} had nothing running in the guest to close."),
        _ => {
            bail!("The app state was not verified: the close helper returned an unexpected answer.")
        }
    };
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        message,
        json!({"application_id": application_id, "ended": ended}),
    ))
}

/// End all processes of app `$1` via their `<serial>-<identity>` runtime dir env var (handles
/// distro-installed binaries and avoids substring collisions); signals then waits so `ended` means
/// none remain.
pub(in super::super) const CLOSE_APPLICATION_SCRIPT: &str = concat!(
    r#"
matching() {
    for environ in /proc/[0-9]*/environ; do
        pid=${environ#/proc/}
        pid=${pid%/environ}
        runtime=$(tr '\0' '\n' <"$environ" 2>/dev/null |
            sed -n 's/^XDG_RUNTIME_DIR=//p' | head -n 1)
        case $runtime in
        "#,
    seeddesk_core::seeddesk_location!(APPLICATION_RUNTIME_DIRECTORY),
    r#"/*) ;;
        *) continue ;;
        esac
        name=${runtime##*/}
        case ${name%%-*} in
        '' | *[!0-9]*) continue ;;
        esac
        [ "${name#*-}" = "$1" ] && echo "$pid"
    done
}
found=$(matching "$1")
if [ -z "$found" ]; then
    echo none
    exit 0
fi
kill $found 2>/dev/null
# Each signalled process announces its end on its pidfd; two seconds at most
# in all.
python3 -c 'import os, select, sys, time
end = time.monotonic() + 2
for pid in sys.argv[1:]:
    try:
        fd = os.pidfd_open(int(pid))
    except OSError:
        continue
    select.select([fd], [], [], max(0.0, end - time.monotonic()))' $found 2>/dev/null
if [ -z "$(matching "$1")" ]; then
    echo ended
    exit 0
fi
echo signalled
"#
);

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Vec<GuestCatalogApplication> {
        [
            ("notepad", "Notepad", "app-notepad"),
            ("file-explorer", "File Explorer", "app-file-explorer"),
            ("star-chart", "Star Chart", "app-star-chart"),
        ]
        .into_iter()
        .map(|(id, title, artifact)| GuestCatalogApplication {
            id: id.to_owned(),
            title: title.to_owned(),
            artifact: artifact.to_owned(),
            noninteractive: false,
            unlisted: false,
        })
        .collect()
    }

    #[test]
    fn the_reduced_catalog_requires_both_boolean_visibility_flags() {
        for (noninteractive, unlisted) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let value = serde_json::json!({"id":"fixture", "title":"Fixture", "artifact":"app-fixture", "noninteractive":noninteractive, "unlisted":unlisted});
            let app: GuestCatalogApplication = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(app.noninteractive, noninteractive);
            assert_eq!(app.unlisted, unlisted);
            for flag in ["noninteractive", "unlisted"] {
                let mut missing = value.clone();
                missing.as_object_mut().unwrap().remove(flag);
                assert!(serde_json::from_value::<GuestCatalogApplication>(missing).is_err());
                for bad in [
                    serde_json::json!(null),
                    serde_json::json!("false"),
                    serde_json::json!(0),
                ] {
                    let mut invalid = value.clone();
                    invalid[flag] = bad;
                    assert!(serde_json::from_value::<GuestCatalogApplication>(invalid).is_err());
                }
            }
            let routes = launchable_applications(&[app], &["seeddesk-app-fixture".to_owned()]);
            assert_eq!(routes.contains_key("fixture"), !noninteractive && !unlisted);
        }
        let mut apps = catalog();
        apps[1].unlisted = true;
        assert!(
            !launchable_applications(&apps, &["seeddesk-app-file-explorer".to_owned()])
                .contains_key("file-explorer")
        );
    }

    #[test]
    fn only_what_this_chats_own_build_produced_can_be_launched() {
        let names = [
            "seeddesk".to_owned(),
            "seeddeskctl".to_owned(),
            "seeddesk-desktop".to_owned(),
            "seeddesk-app-notepad".to_owned(),
            "seeddesk-app-file-explorer".to_owned(),
            "seeddesk-mutator".to_owned(),
        ];
        let applications = launchable_applications(&catalog(), &names);
        assert!(applications.contains_key("notepad"));
        assert!(applications.contains_key("file-explorer"));
        assert!(applications.contains_key("mutator"));
        assert!(applications.contains_key("terminal"));
        assert!(
            !applications.contains_key("star-chart"),
            "an application this build did not produce must not be launchable, however much \
             the guest catalog names it"
        );
        assert_eq!(
            applications.get("notepad"),
            Some(&LaunchRoute::MenuQuery("Notepad".to_owned()))
        );
        assert_eq!(
            applications.get("mutator"),
            Some(&LaunchRoute::Shortcut("meta_l-a"))
        );
        assert_eq!(
            applications.get("file-explorer"),
            Some(&LaunchRoute::Shortcut("meta_l-e")),
            "a program the desktop has its own combination for is reached that way"
        );
    }

    #[test]
    fn a_build_without_the_mutator_offers_no_way_to_launch_it() {
        let names = [
            "seeddesk-desktop".to_owned(),
            "seeddesk-app-notepad".to_owned(),
        ];
        assert!(!launchable_applications(&catalog(), &names).contains_key("mutator"));
    }

    #[test]
    fn one_launch_is_ended_without_ending_an_identity_that_merely_contains_it() {
        assert!(CLOSE_APPLICATION_SCRIPT.contains("/run/seeddesk/applications/*"));
        assert!(CLOSE_APPLICATION_SCRIPT.contains(r#"[ "${name#*-}" = "$1" ]"#));
        // A path under the activated generation is never named here: the
        // terminal's window belongs to a program the distribution installed.
        assert!(!CLOSE_APPLICATION_SCRIPT.contains("/opt/seeddesk"));
        assert!(!CLOSE_APPLICATION_SCRIPT.contains("pkill"));
    }
    #[test]
    fn closing_an_application_requires_one_of_the_helpers_exact_answers() {
        for (answer, ended) in [("none", false), ("ended", true), ("signalled", false)] {
            let reply = close_application_reply("demo", &format!("{answer}\n")).unwrap();
            assert_eq!(reply.outcome, VmPortalOutcome::Ok);
            assert_eq!(reply.data["ended"], ended);
        }
        for answer in [
            "",
            "unknown",
            "ended\nnone",
            "error: unavailable",
            "none extra",
        ] {
            let error = close_application_reply("demo", answer).unwrap_err();
            assert!(
                error.to_string().contains("app state was not verified"),
                "{answer:?}"
            );
        }
    }
}

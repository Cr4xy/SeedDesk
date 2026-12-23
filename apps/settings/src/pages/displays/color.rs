//! The **Color & Night Light** tab: warmer colors in the evening, and each display's color
//! profile.

use super::wire::{Color, NightLight, Operation, Profile, Request, Temporary};
use super::{display_label, Desktop, APPLY, DISCARD, REFRESH};
use crate::localization::{message, text as t, Failure, Failures};
use seeddesk_app_documents::document;
use seeddesk_app_services::file_chooser::Purpose;
use seeddesk_app_services::file_question::{Answer, Asked};
use seeddesk_app_services::files::Filter;
use seeddesk_app_storage::homes as places;
use seeddesk_app_widgets::date_picker::{Kind, Words};
use seeddesk_control_ui::{Action, DropdownOption, Model, Row, UnsavedForm, View};
use std::os::unix::ffi::OsStrExt;
use std::time::Duration;

const START: &str = "night-start";
const END: &str = "night-end";
/// The temperatures offered are this many kelvin apart.
const KELVIN_STEP: usize = 250;

/// Night Light as it is chosen here. The times are text, as they are typed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Draft {
    mode: NightLight,
    kelvin: u16,
    start: String,
    end: String,
    temporary: Temporary,
}

impl Draft {
    fn of(color: &Color) -> Self {
        Self {
            mode: color.mode,
            kelvin: color.kelvin,
            start: clock(color.start_minute),
            end: clock(color.end_minute),
            temporary: color.temporary,
        }
    }
}

pub struct Colors {
    desktop: Desktop,
    draft: Option<Draft>,
    /// The display a profile is being chosen for, in File Explorer.
    asked: Option<(String, Asked)>,
    failures: Failures,
}

impl Colors {
    #[must_use]
    pub fn new() -> Self {
        Self::with_relay(Box::new(super::relay))
    }

    pub(super) fn with_relay(relay: super::Relay) -> Self {
        Self {
            desktop: Desktop::new(relay),
            draft: None,
            asked: None,
            failures: Failures::default(),
        }
    }

    fn read(&mut self) {
        match self.desktop.read() {
            Ok(failed) => {
                self.failures.read(Ok(()));
                if let Some(failed) = failed {
                    self.failures.refuse(failed);
                }
            }
            Err(failure) => self.failures.read(Err(failure)),
        }
    }

    /// Makes a choice, and forgets the draft once it says what is in use.
    fn choose(&mut self, choose: impl FnOnce(&mut Draft)) {
        let Some(snapshot) = &self.desktop.snapshot else {
            return;
        };
        let in_use = Draft::of(&snapshot.color);
        let mut draft = self.draft.take().unwrap_or_else(|| in_use.clone());
        choose(&mut draft);
        self.draft = (draft != in_use).then_some(draft);
    }

    fn apply(&mut self) -> Result<(), Failure> {
        let Some(draft) = &self.draft else {
            return Ok(());
        };
        let (Some(start_minute), Some(end_minute)) = (minute(&draft.start), minute(&draft.end))
        else {
            return Err(Failure::owned(
                "Enter the start and end as hours and minutes, for example 20:00.",
                &[],
            ));
        };
        self.desktop.change(&Request::of(Operation::SetColor {
            mode: draft.mode,
            kelvin: draft.kelvin,
            start_minute,
            end_minute,
            temporary: draft.temporary,
        }))?;
        self.draft = None;
        Ok(())
    }

    fn ask_for_profile(&mut self, display: &str) {
        let question = document::file_question(
            Purpose::Open,
            &places::home(),
            vec![
                Filter::named(t("ICC color profiles"), ["icc", "icm"]),
                Filter::everything(),
            ],
            "",
        )
        .called(t("Choose a color profile"), t("Choose profile"));
        self.asked = Some((display.to_owned(), question.ask()));
        self.collect();
    }

    /// Takes the answer File Explorer gave, if it has one.
    fn collect(&mut self) {
        let Some((display, answer)) = self
            .asked
            .as_mut()
            .and_then(|(display, asked)| Some((display.clone(), asked.poll()?)))
        else {
            return;
        };
        self.asked = None;
        let imported = match &answer {
            Answer::Unavailable(reason) => Err(Failure::External(reason.clone())),
            answer => match answer.file() {
                Some(path) => self.desktop.change(&Request::of(Operation::ImportIcc {
                    display: &display,
                    path: path.as_os_str().as_bytes(),
                })),
                None => Ok(()),
            },
        };
        if let Err(failure) = imported {
            self.failures.refuse(failure);
        }
    }

    fn night_light(&self, rows: &mut Vec<Row>, color: &Color) {
        let usable = !self.desktop.settling();
        let in_use = Draft::of(color);
        let draft = self.draft.as_ref().unwrap_or(&in_use);
        rows.push(Row::group_heading("night-light-group", t("Night Light")));
        rows.push(Row::text(
            "night-light-about",
            t("Warmer colors in the evening are easier on the eyes."),
        ));
        for (id, label, mode) in [
            ("night-off", "Off", NightLight::Off),
            ("night-on", "On", NightLight::Manual),
            ("night-schedule", "On a schedule", NightLight::Scheduled),
        ] {
            rows.push(
                Row::choice(id, t(label), draft.mode == mode, usable).in_group("night-light"),
            );
        }
        rows.push(temperature(color, draft, usable));
        rows.push(Row::text(
            "temperature-about",
            t("The lower the number, the warmer the colors."),
        ));
        if draft.mode == NightLight::Scheduled {
            let words = Words::for_preferences(&seeddesk_app_services::regional::preferences());
            for (id, label, time) in [
                (START, "Starts at", &draft.start),
                (END, "Ends at", &draft.end),
            ] {
                rows.push(
                    Row::picker(id, t(label), time, Kind::Time { seconds: false })
                        .saying(words.clone()),
                );
            }
            let choices = [
                ("follow", "Follow the schedule", Temporary::Follow),
                ("on", "On", Temporary::On),
                ("off", "Off", Temporary::Off),
            ];
            let options = choices
                .iter()
                .map(|(id, label, _)| DropdownOption::new(format!("temporary:{id}"), t(label)))
                .collect();
            rows.push(Row::dropdown(
                "temporary",
                t("Until the next start or end"),
                options,
                choices
                    .iter()
                    .position(|(_, _, choice)| *choice == draft.temporary),
                usable,
            ));
        }
        if color.mode != NightLight::Off || color.warm {
            rows.push(Row::text(
                "night-light-status",
                t(if color.warm {
                    "Night Light is on at the moment."
                } else {
                    "Night Light is off at the moment."
                }),
            ));
        }
        super::apply_rows(
            rows,
            self.draft.is_some() && usable && color.importing.is_none(),
            self.draft.is_some(),
            self.desktop.settling() && color.importing.is_none(),
        );
    }

    fn profiles(&self, rows: &mut Vec<Row>) {
        let Some(snapshot) = &self.desktop.snapshot else {
            return;
        };
        rows.push(Row::group_heading("profiles-group", t("Color profiles")));
        rows.push(Row::text(
            "profiles-about",
            t("A color profile describes how a display shows colors. Its maker may offer one, and a measuring device can create one."),
        ));
        let usable = !self.desktop.settling() && self.asked.is_none();
        for profile in &snapshot.color.profiles {
            self.profile(
                rows,
                display_label(&snapshot.displays, &profile.display),
                profile,
                usable,
            );
        }
        if snapshot.color.profiles.is_empty() {
            rows.push(Row::text(
                "profiles-none",
                t("SeedDesk does not know enough about the connected displays to use a color profile."),
            ));
        }
    }

    fn profile(&self, rows: &mut Vec<Row>, name: String, profile: &Profile, usable: bool) {
        let display = &profile.display;
        let importing = self
            .desktop
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.color.importing.as_ref() == Some(display));
        let choosing = self
            .asked
            .as_ref()
            .is_some_and(|(asked, _)| asked == display);
        rows.push(Row::heading(&format!("profile-heading:{display}"), name));
        rows.push(Row::text(
            &format!("profile-name:{display}"),
            if importing {
                t("Reading the color profile…").to_owned()
            } else if choosing {
                t("Choose the color profile in File Explorer.").to_owned()
            } else {
                match &profile.name {
                    Some(profile) => message("display-profile", &[("profile", profile)]),
                    None => t("No color profile").to_owned(),
                }
            },
        ));
        rows.push(Row::text(
            &format!("profile-status:{display}"),
            profile.status.clone(),
        ));
        if profile.session_only {
            rows.push(Row::text(
                &format!("profile-session:{display}"),
                t("This display does not say which one it is, so a color profile lasts only until you log out."),
            ));
        }
        rows.push(Row::button(
            format!("choose-profile:{display}"),
            t("Choose ICC profile…"),
            usable,
        ));
        if profile.name.is_some() {
            rows.push(Row::button(
                format!("remove-profile:{display}"),
                t("Remove profile"),
                usable,
            ));
        }
    }
}

impl Model for Colors {
    fn view(&self) -> View {
        let mut rows = Vec::new();
        match &self.desktop.snapshot {
            Some(snapshot) => {
                self.night_light(&mut rows, &snapshot.color);
                self.profiles(&mut rows);
            }
            None => rows.push(Row::text(
                "color-about",
                t("Screens, resolution, scaling, refresh rate, night light and color profiles"),
            )),
        }
        rows.push(Row::button(REFRESH, t("Refresh"), true));
        let notices: Vec<_> = self
            .failures
            .notice()
            .into_iter()
            .chain(self.desktop.problems())
            .collect();
        View {
            title: t("Color & Night Light").into(),
            rows,
            notice: (!notices.is_empty()).then(|| notices.join("\n")),
        }
    }

    fn action(&mut self, action: Action) {
        let id = match action {
            Action::Edit { id, value } => {
                self.choose(|draft| match id.as_str() {
                    START => draft.start = value,
                    END => draft.end = value,
                    _ => {}
                });
                return;
            }
            Action::Activate { id, .. } => id,
        };
        self.failures.acted();
        if let Some(kelvin) = id.strip_prefix("temperature:") {
            if let Ok(kelvin) = kelvin.parse() {
                self.choose(|draft| draft.kelvin = kelvin);
            }
            return;
        }
        if let Some(display) = id.strip_prefix("choose-profile:") {
            self.ask_for_profile(display);
            return;
        }
        let done = if let Some(display) = id.strip_prefix("remove-profile:") {
            self.desktop
                .change(&Request::of(Operation::RemoveIcc { display }))
        } else {
            match id.as_str() {
                APPLY => self.apply(),
                DISCARD => {
                    self.draft = None;
                    Ok(())
                }
                REFRESH => {
                    self.read();
                    Ok(())
                }
                "night-off" => self.choose_mode(NightLight::Off),
                "night-on" => self.choose_mode(NightLight::Manual),
                "night-schedule" => self.choose_mode(NightLight::Scheduled),
                "temporary:follow" => self.choose_temporary(Temporary::Follow),
                "temporary:on" => self.choose_temporary(Temporary::On),
                "temporary:off" => self.choose_temporary(Temporary::Off),
                _ => Ok(()),
            }
        };
        if let Err(failure) = done {
            self.failures.refuse(failure);
        }
    }

    /// As the tab opens or comes back into view, while a change is under way, and while File
    /// Explorer asks for a profile. What was chosen here and not applied stays.
    fn refresh(&mut self) {
        if self.asked.is_some() && self.desktop.snapshot.is_some() {
            self.collect();
        } else {
            self.read();
        }
    }

    fn refresh_within(&self) -> Option<Duration> {
        if self.asked.is_some() {
            Some(Asked::POLL)
        } else {
            self.desktop.refresh_within()
        }
    }

    fn unsaved(&self) -> Option<UnsavedForm> {
        self.draft.as_ref().map(|_| UnsavedForm {
            what: t("the Night Light settings").into(),
            save: APPLY.into(),
        })
    }
}

impl Colors {
    /// A temporary choice was about the earlier mode, so it ends with it.
    fn choose_mode(&mut self, mode: NightLight) -> Result<(), Failure> {
        self.choose(|draft| {
            draft.mode = mode;
            draft.temporary = Temporary::Follow;
        });
        Ok(())
    }

    fn choose_temporary(&mut self, temporary: Temporary) -> Result<(), Failure> {
        self.choose(|draft| draft.temporary = temporary);
        Ok(())
    }
}

fn temperature(color: &Color, draft: &Draft, usable: bool) -> Row {
    let mut offered: Vec<u16> = (color.lowest_kelvin..=color.highest_kelvin)
        .step_by(KELVIN_STEP)
        .chain([draft.kelvin])
        .collect();
    offered.sort_unstable();
    offered.dedup();
    let options = offered
        .iter()
        .map(|kelvin| DropdownOption::new(format!("temperature:{kelvin}"), format!("{kelvin} K")))
        .collect();
    let chosen = offered.iter().position(|kelvin| *kelvin == draft.kelvin);
    Row::dropdown(
        "temperature",
        t("Color temperature"),
        options,
        chosen,
        usable,
    )
}

/// A time as its field writes it, which the person's clock does not change.
fn clock(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

fn minute(time: &str) -> Option<u16> {
    let (hours, minutes) = time.trim().split_once(':')?;
    let part = |text: &str, below: u16| {
        let digits =
            (1..=2).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit());
        text.parse::<u16>()
            .ok()
            .filter(|value| digits && *value < below)
    };
    Some(part(hours, 24)? * 60 + part(minutes, 60)?)
}

//! The clock's own meaning presented through the shared desktop clients.
use crate::{
    format,
    model::{Countdown, Moment, Session, Timer},
};
use seeddesk_app_services::localtime::TimeZone;
use seeddesk_app_services::regional;
use seeddesk_app_window::{
    notifications::{Notification, Urgency},
    tray::{self, Icon},
};

pub fn chime_label(session: &Session) -> &'static str {
    if session.muted {
        crate::locale::text(crate::app::CHIME_ON)
    } else {
        crate::locale::text(crate::app::CHIME_OFF)
    }
}

pub fn commands(session: &Session) -> seeddesk_app_widgets::commands::Table<u32> {
    use seeddesk_app_drawing::icon::{CommandIcon, Common};
    use seeddesk_app_widgets::commands::{Command, Table};
    let mut chime = Command::new(
        101,
        chime_label(session),
        Common::Command(CommandIcon::Clock),
    )
    .checked(!session.muted);
    chime.check_box = true;
    Table::new([
        chime,
        Command::new(
            304,
            crate::locale::text("Silence alarm"),
            Common::Command(CommandIcon::Stop),
        )
        .enabled(session.any_ringing()),
    ])
}

/// The most of a countdown's name a finished notification shows. The desktop
/// refuses a notification whose summary is longer than it shows, and the
/// clock keeps the whole name.
const NOTIFICATION_NAME_CHARS: usize = 200;

pub fn finished(timer: &Timer, zone: &TimeZone) -> (String, Notification) {
    let Countdown::Ringing(ran_out) = timer.countdown else {
        unreachable!("only a finished countdown notifies")
    };
    let mut note = Notification::new(
        crate::locale::message(
            "{name} finished",
            &[(
                "name",
                &seeddesk_app_documents::markup::shortened(timer.label(), NOTIFICATION_NAME_CHARS),
            )],
        ),
        crate::locale::message(
            "Countdown finished at {time}.",
            &[("time", &(format::time_of_day(ran_out.at, zone)).to_string())],
        ),
    )
    .action(
        "silence",
        commands(&Session::default()).get(304).unwrap().name.clone(),
    );
    note.icon = "alarm".into();
    note.urgency = Urgency::Critical;
    note.timeout_ms = 0;
    (slot(timer, ran_out.at), note)
}

pub fn slot(timer: &Timer, at: Moment) -> String {
    format!("{}:{at}", timer.label())
}

pub fn failed_alarm(timer: &Timer, zone: &TimeZone, reason: &str) -> (String, Notification) {
    let (slot, mut note) = finished(timer, zone);
    note.body.push('\n');
    note.body
        .push_str(crate::locale::text("The alarm could not sound."));
    note.body.push('\n');
    note.body.push_str(reason);
    (slot, note)
}

pub fn state(session: &Session, now: Moment) -> Option<tray::State> {
    let active: Vec<_> = session
        .countdowns
        .iter()
        .filter(|timer| timer.countdown.is_set())
        .collect();
    if active.is_empty() && !session.stopwatch.is_running() {
        return None;
    }
    let ringing = session.any_ringing();
    let nearest = active
        .iter()
        .filter(|timer| timer.countdown.is_running())
        .min_by_key(|timer| timer.countdown.remaining_at(now));
    let label = if ringing {
        "!".into()
    } else if let Some(timer) = nearest {
        let seconds = timer.countdown.remaining_at(now).div_ceil(1_000);
        if seconds < 60 {
            regional::integer(seconds)
        } else {
            format!("{}m", regional::integer(seconds.div_ceil(60)))
        }
    } else if session.stopwatch.is_running() {
        "S".into()
    } else {
        "Ⅱ".into()
    };
    let detail = if let Some(timer) = nearest {
        if timer.label().len() > 4096 {
            format!(
                "{}\n{}",
                crate::locale::message(
                    "{time} remaining.",
                    &[("time", &format::clock(timer.countdown.remaining_at(now)))]
                ),
                timer.label()
            )
        } else {
            crate::locale::message(
                "{name} · {time} remaining",
                &[
                    ("name", timer.label()),
                    (
                        "time",
                        &(format::clock(timer.countdown.remaining_at(now))).to_string(),
                    ),
                ],
            )
        }
    } else if ringing {
        crate::locale::text("Countdown finished").into()
    } else if session.stopwatch.is_running() {
        crate::locale::message(
            "Stopwatch · {detail}",
            &[(
                "detail",
                &(format::clock(session.stopwatch.elapsed_at(now))).to_string(),
            )],
        )
    } else {
        crate::locale::text("Countdown paused").into()
    };
    let mut state = tray::State::new(
        "stopwatch",
        if detail.len() > 4096 {
            format!("{}\n{detail}", crate::locale::text("Stopwatch status:"))
        } else {
            crate::locale::message("Stopwatch · {detail}", &[("detail", &detail)])
        },
        Icon::badge(
            &label,
            if ringing {
                seeddesk_ui::appearance::theme::with(|t| {
                    t.palette.widgets.app_stopwatch_tray_ringing.argb()
                })
            } else {
                seeddesk_ui::appearance::theme::with(|t| {
                    t.palette.widgets.app_stopwatch_tray_running.argb()
                })
            },
        ),
    );
    state.attention = ringing;
    state.tooltip = active
        .iter()
        .map(|timer| {
            format!(
                "{} · {}",
                timer.label(),
                if timer.countdown.is_ringing() {
                    crate::locale::text("Finished").into()
                } else {
                    format::clock(timer.countdown.remaining_at(now))
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    if state.tooltip.is_empty() {
        state.tooltip = detail;
    }
    state.menu = commands(session).tray_menu([(2, 304), (1, 101)]);
    Some(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changing_region_updates_the_tray_count_and_notification_clock_without_changing_the_timer() {
        let mut session = Session::default();
        session.countdowns[0].countdown = Countdown::started(60_000_000, 0);
        let mut preferences = regional::Preferences {
            region: Some(regional::Region::Germany),
            ..Default::default()
        };
        let german = regional::with_preferences(&preferences, || state(&session, 0).unwrap());
        preferences.region = Some(regional::Region::UnitedStates);
        let american = regional::with_preferences(&preferences, || state(&session, 0).unwrap());
        assert_ne!(german.icon, american.icon);
        assert_eq!(session.countdowns[0].countdown.remaining_at(0), 60_000_000);
        session.settle(60_000_000);
        let (slot, note) = regional::with_preferences(&preferences, || {
            finished(&session.countdowns[0], &TimeZone::utc())
        });
        assert!(slot.ends_with(":60000000"));
        assert!(note.body.contains("PM"));
    }
    #[test]
    fn finished_timer_keeps_its_name_and_deadline_in_the_notification() {
        let mut session = Session::default();
        session.countdowns[0].name = "Tea".into();
        session.countdowns[0].countdown = Countdown::started(30_000, 1_000);
        session.settle(32_000);
        let (slot, note) = finished(&session.countdowns[0], &TimeZone::utc());
        assert_eq!(slot, "Tea:31000");
        assert_eq!(note.summary, "Tea finished");
        assert_eq!(note.timeout_ms, 0);
        assert_eq!(note.actions[0].0, "silence");
    }
    #[test]
    fn a_running_timer_and_a_finished_timer_are_visible_and_an_idle_clock_is_absent() {
        let mut session = Session::default();
        assert!(state(&session, 1_000).is_none());
        session.countdowns[0].name = "Tea".into();
        session.countdowns[0].countdown = Countdown::started(30_000, 1_000);
        let running = state(&session, 2_000).unwrap();
        assert!(running.tooltip.contains("Tea · 00:29"));
        assert!(!running.attention);
        session.settle(32_000);
        assert!(state(&session, 32_000).unwrap().attention);
    }
}

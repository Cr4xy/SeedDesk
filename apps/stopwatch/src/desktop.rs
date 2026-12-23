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

pub fn chime_label() -> &'static str {
    crate::locale::text(crate::app::CHIME)
}

pub fn commands(session: &Session) -> seeddesk_app_widgets::commands::Table<u32> {
    use seeddesk_app_drawing::icon::{CommandIcon, Common};
    use seeddesk_app_widgets::commands::{Command, Table};
    let mut chime = Command::new(101, chime_label(), Common::Command(CommandIcon::Clock))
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
    )
    .action("extend", crate::locale::text(crate::app::EXTEND))
    .action("restart", crate::locale::text(crate::app::AGAIN));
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

/// Concrete target bound to one tray menu entry so an open menu never
/// retargets another countdown if order or state changes before click.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrayAction {
    ToggleChime,
    Silence,
    StopStopwatch,
    HoldTimer(u64),
    ResumeTimer(u64),
    ExtendRunning(u64),
    ExtendRinging { timer: u64, at: Moment },
    RestartRinging { timer: u64, at: Moment },
}

const TRAY_MENU_NAME_CHARS: usize = 32;
const MAX_TRAY_TIMERS: usize = 6;

pub struct TrayMenu {
    ids: std::collections::BTreeMap<TrayAction, i32>,
    actions: std::collections::BTreeMap<i32, TrayAction>,
    next_id: i32,
}

impl Default for TrayMenu {
    fn default() -> Self {
        Self::new()
    }
}

impl TrayMenu {
    #[must_use]
    pub fn new() -> Self {
        Self {
            ids: std::collections::BTreeMap::new(),
            actions: std::collections::BTreeMap::new(),
            next_id: 10,
        }
    }

    #[must_use]
    pub fn action(&self, id: i32) -> Option<TrayAction> {
        self.actions.get(&id).copied()
    }

    fn assign(
        &mut self,
        next_ids: &mut std::collections::BTreeMap<TrayAction, i32>,
        next_actions: &mut std::collections::BTreeMap<i32, TrayAction>,
        action: TrayAction,
    ) -> i32 {
        let id = match action {
            TrayAction::ToggleChime => 1,
            TrayAction::Silence => 2,
            TrayAction::StopStopwatch => 3,
            other => {
                if let Some(&existing) = self.ids.get(&other) {
                    existing
                } else {
                    let allocated = self.next_id;
                    self.next_id = self.next_id.saturating_add(1);
                    allocated
                }
            }
        };
        next_ids.insert(action, id);
        next_actions.insert(id, action);
        id
    }

    fn build(&mut self, session: &Session, timers: &[u64], now: Moment) -> Vec<tray::MenuEntry> {
        let mut next_ids = std::collections::BTreeMap::new();
        let mut next_actions = std::collections::BTreeMap::new();
        let mut entries = Vec::new();
        let mut push = |this: &mut Self,
                        action: TrayAction,
                        label: String,
                        enabled: bool,
                        checked: Option<bool>| {
            let id = this.assign(&mut next_ids, &mut next_actions, action);
            entries.push(tray::MenuEntry {
                id,
                label,
                enabled,
                checked,
                children: Vec::new(),
            });
        };

        if session.any_ringing() {
            push(
                self,
                TrayAction::Silence,
                crate::locale::text("Silence alarm").to_owned(),
                true,
                None,
            );
        }

        let mut active: Vec<(u64, &Timer)> = session
            .countdowns
            .iter()
            .zip(timers.iter().copied())
            .filter(|(timer, _)| timer.countdown.is_set())
            .map(|(timer, id)| (id, timer))
            .collect();
        active.sort_by_key(|(_, timer)| match timer.countdown {
            Countdown::Ringing(ran_out) => (0, ran_out.at),
            Countdown::Running(deadline) => (1, deadline.ends),
            Countdown::Held(rest) => (2, rest.left),
            Countdown::Idle => (3, 0),
        });
        for (id, timer) in active.into_iter().take(MAX_TRAY_TIMERS) {
            let name =
                seeddesk_app_documents::markup::shortened(timer.label(), TRAY_MENU_NAME_CHARS);
            match timer.countdown {
                Countdown::Ringing(ran_out) => {
                    push(
                        self,
                        TrayAction::RestartRinging {
                            timer: id,
                            at: ran_out.at,
                        },
                        crate::locale::message("Again: {name}", &[("name", &name)]),
                        true,
                        None,
                    );
                    push(
                        self,
                        TrayAction::ExtendRinging {
                            timer: id,
                            at: ran_out.at,
                        },
                        crate::locale::message("+1 min: {name}", &[("name", &name)]),
                        true,
                        None,
                    );
                }
                Countdown::Running(_) => {
                    let _ = now;
                    push(
                        self,
                        TrayAction::HoldTimer(id),
                        crate::locale::message("Hold: {name}", &[("name", &name)]),
                        true,
                        None,
                    );
                    push(
                        self,
                        TrayAction::ExtendRunning(id),
                        crate::locale::message("+1 min: {name}", &[("name", &name)]),
                        true,
                        None,
                    );
                }
                Countdown::Held(_) => {
                    push(
                        self,
                        TrayAction::ResumeTimer(id),
                        crate::locale::message("Go on: {name}", &[("name", &name)]),
                        true,
                        None,
                    );
                }
                Countdown::Idle => {}
            }
        }

        if session.stopwatch.is_running() {
            push(
                self,
                TrayAction::StopStopwatch,
                crate::locale::text("Stop stopwatch").to_owned(),
                true,
                None,
            );
        }

        push(
            self,
            TrayAction::ToggleChime,
            chime_label().to_owned(),
            true,
            Some(!session.muted),
        );

        self.ids = next_ids;
        self.actions = next_actions;
        entries
    }
}

#[cfg(test)]
pub fn state(session: &Session, now: Moment) -> Option<tray::State> {
    let timers: Vec<u64> = (0..session.countdowns.len() as u64).collect();
    let mut menu = TrayMenu::new();
    state_with_menu(session, &timers, now, &mut menu)
}

pub fn state_with_menu(
    session: &Session,
    timers: &[u64],
    now: Moment,
    menu: &mut TrayMenu,
) -> Option<tray::State> {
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
        } else if seconds < 3_600 {
            format!("{}m", regional::integer(seconds.div_ceil(60)))
        } else {
            format!("{}h", regional::integer(seconds.div_ceil(3_600)))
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
        format::clock(session.stopwatch.elapsed_at(now))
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
    state.item_is_menu = !ringing;
    let mut lines: Vec<String> = active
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
        .collect();
    if session.stopwatch.is_running() {
        lines.push(crate::locale::message(
            "Stopwatch · {detail}",
            &[("detail", &format::clock(session.stopwatch.elapsed_at(now)))],
        ));
    }
    state.tooltip = lines.join("\n");
    state.menu = menu.build(session, timers, now);
    Some(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changing_region_updates_the_tray_count_and_notification_clock_without_changing_the_timer() {
        let mut session = Session::default();
        session.countdowns[0].countdown = Countdown::started(1_000 * crate::format::HOUR, 0);
        let mut preferences = regional::Preferences {
            region: Some(regional::Region::Germany),
            ..Default::default()
        };
        let german = regional::with_preferences(&preferences, || state(&session, 0).unwrap());
        preferences.region = Some(regional::Region::UnitedStates);
        let american = regional::with_preferences(&preferences, || state(&session, 0).unwrap());
        assert_ne!(german.icon, american.icon);
        assert_eq!(
            session.countdowns[0].countdown.remaining_at(0),
            1_000 * crate::format::HOUR
        );
        session.countdowns[0].countdown = Countdown::started(60_000_000, 0);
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
        assert_eq!(
            note.actions
                .iter()
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>(),
            ["silence", "extend", "restart"]
        );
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
        assert!(running.item_is_menu);
        session.settle(32_000);
        let ringing = state(&session, 32_000).unwrap();
        assert!(ringing.attention);
        assert!(!ringing.item_is_menu);
    }
    #[test]
    fn tray_avoids_double_title_includes_stopwatch_uses_hours_and_binds_menu_identities() {
        let mut session = Session::default();
        session.stopwatch.start(1_000);
        let mut menu = TrayMenu::new();
        let watch_only = state_with_menu(&session, &[0], 13_000, &mut menu).unwrap();
        assert_eq!(watch_only.title, "Stopwatch · 00:12");
        assert!(watch_only.tooltip.contains("Stopwatch · 00:12"));
        assert!(watch_only.item_is_menu);
        assert!(watch_only.menu.iter().any(|e| e.label == "Stop stopwatch"));
        assert!(watch_only
            .menu
            .iter()
            .any(|e| e.label == "Chime" && e.checked == Some(true)));

        // Running countdown alongside running stopwatch keeps both in tooltip and uses hour badge.
        session.countdowns[0].name = "Bread".into();
        session.countdowns[0].countdown = Countdown::started(2 * crate::format::HOUR, 13_000);
        let both = state_with_menu(&session, &[10], 13_000, &mut menu).unwrap();
        assert!(both.tooltip.contains("Bread · 2:00:00"));
        assert!(both.tooltip.contains("Stopwatch · 00:12"));
        let hold_entry = both
            .menu
            .iter()
            .find(|e| e.label == "Hold: Bread")
            .expect("timer-named hold item");
        let hold_id = hold_entry.id;
        assert_eq!(menu.action(hold_id), Some(TrayAction::HoldTimer(10)));

        // Compare badge for 24h vs 59m: hour-scale badge is distinct from minute-scale.
        let mut day = Session::default();
        day.countdowns[0].countdown = Countdown::started(24 * crate::format::HOUR, 0);
        let mut hour_minus = Session::default();
        hour_minus.countdowns[0].countdown = Countdown::started(59 * crate::format::MINUTE, 0);
        assert_ne!(
            state(&day, 0).unwrap().icon,
            state(&hour_minus, 0).unwrap().icon
        );

        // Once Bread finishes, the stale Hold ID no longer resolves to anything.
        session.settle(13_000 + 2 * crate::format::HOUR);
        let after =
            state_with_menu(&session, &[10], 13_000 + 2 * crate::format::HOUR, &mut menu).unwrap();
        assert_eq!(menu.action(hold_id), None);
        let again_entry = after
            .menu
            .iter()
            .find(|e| e.label == "Again: Bread")
            .expect("ringing restart item");
        assert_eq!(
            menu.action(again_entry.id),
            Some(TrayAction::RestartRinging {
                timer: 10,
                at: 13_000 + 2 * crate::format::HOUR,
            })
        );
    }
}
